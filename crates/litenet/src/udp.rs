//! Drives a [`Host`] over a UDP socket.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, Socket, Type};

use crate::host::{Config, Event, Host};
use crate::packet::MAX_PACKET_SIZE;

/// `NetConstants.SocketBufferSize`. Small default UDP buffers (notably on Windows) drop bursts,
/// which loses unreliable packets for good.
const SOCKET_BUFFER_SIZE: usize = 1024 * 1024;

/// The socket operations `UdpHost` needs. Kept injectable so receive-error ordering can be
/// tested without real UDP timing.
#[doc(hidden)]
pub trait DatagramIo {
    fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)>;
    fn send_to(&mut self, buf: &[u8], to: SocketAddr) -> io::Result<usize>;
    fn local_addr(&self) -> io::Result<SocketAddr>;
}

impl DatagramIo for UdpSocket {
    fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        UdpSocket::recv_from(self, buf)
    }

    fn send_to(&mut self, buf: &[u8], to: SocketAddr) -> io::Result<usize> {
        UdpSocket::send_to(self, buf, to)
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        UdpSocket::local_addr(self)
    }
}

/// What one `UdpHost::poll` did, for local diagnostics. This is intentionally separate from
/// `sl_metrics`: it counts how the receive loop handled socket events, not wire traffic.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReceivePollStats {
    polls: u64,
    datagrams: u64,
    resets: u64,
    interrupted: u64,
    would_block: u64,
    hard_errors: u64,
    budget_exhausted: u64,
    updates: u64,
    flushes: u64,
    sent: u64,
    receive_ns_total: u128,
    receive_ns_last: u128,
}

impl ReceivePollStats {
    /// Number of `poll` calls.
    pub fn polls(&self) -> u64 {
        self.polls
    }
    /// Datagrams handed to `Host::receive`.
    pub fn datagrams(&self) -> u64 {
        self.datagrams
    }
    /// ICMP port-unreachable events (which consume a receive slot).
    pub fn resets(&self) -> u64 {
        self.resets
    }
    /// Interrupted system calls (which consume a receive slot).
    pub fn interrupted(&self) -> u64 {
        self.interrupted
    }
    /// Non-blocking drain completions (which do not consume a receive slot).
    pub fn would_block(&self) -> u64 {
        self.would_block
    }
    /// Socket errors that aborted the poll.
    pub fn hard_errors(&self) -> u64 {
        self.hard_errors
    }
    /// Polls that stopped because `max_receive_per_poll` was reached.
    pub fn budget_exhausted(&self) -> u64 {
        self.budget_exhausted
    }
    /// `Host::update` calls, including polls that hit an error later in `flush`.
    pub fn updates(&self) -> u64 {
        self.updates
    }
    /// `flush` calls.
    pub fn flushes(&self) -> u64 {
        self.flushes
    }
    /// Datagrams the socket accepted during those flushes.
    pub fn sent(&self) -> u64 {
        self.sent
    }
    /// Total time spent in the socket receive loop, nanoseconds.
    pub fn receive_ns_total(&self) -> u128 {
        self.receive_ns_total
    }
    /// Receive-loop time of the most recent poll, nanoseconds.
    pub fn receive_ns_last(&self) -> u128 {
        self.receive_ns_last
    }
}

pub struct UdpHost<I = UdpSocket> {
    pub host: Host,
    socket: I,
    buffer: Vec<u8>,
    stats: ReceivePollStats,
}

impl UdpHost {
    pub fn bind(addr: SocketAddr, config: Config) -> io::Result<Self> {
        let socket = Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP))?;
        socket.set_recv_buffer_size(SOCKET_BUFFER_SIZE)?;
        socket.set_send_buffer_size(SOCKET_BUFFER_SIZE)?;
        socket.set_nonblocking(true)?;
        socket.bind(&addr.into())?;
        let socket: UdpSocket = socket.into();
        Ok(Self::with_io(socket, config))
    }
}

impl<I: DatagramIo> UdpHost<I> {
    fn with_io(socket: I, config: Config) -> Self {
        Self {
            host: Host::new(config),
            socket,
            buffer: vec![0u8; MAX_PACKET_SIZE * 2],
            stats: ReceivePollStats::default(),
        }
    }

    /// Poll diagnostics since construction. Unlike `sl_metrics`, this is always available and
    /// does not depend on the metrics feature flag.
    pub fn receive_stats(&self) -> ReceivePollStats {
        self.stats
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// Receives pending datagrams (bounded per call by `limits.max_receive_per_poll`), updates
    /// timers and flushes outgoing datagrams. `WouldBlock` ends the drain without using a
    /// slot; resets and interrupted calls use one so neither can keep the loop open forever.
    pub fn poll(&mut self) -> io::Result<()> {
        let max = self.host.config().limits.max_receive_per_poll;
        let mut count = 0;
        let started = Instant::now();
        self.stats.polls += 1;
        loop {
            if max != 0 && count >= max {
                self.stats.budget_exhausted += 1;
                break;
            }
            match self.socket.recv_from(&mut self.buffer) {
                Ok((n, from)) => {
                    count += 1;
                    self.stats.datagrams += 1;
                    self.host.receive(from, &self.buffer[..n], Instant::now())
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    self.stats.would_block += 1;
                    break;
                }
                // ICMP port unreachable surfaces as a reset on Windows; the peer will time out.
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {
                    count += 1;
                    self.stats.resets += 1;
                }
                // A signal is not a datagram, but retrying still costs a receive slot.
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                    count += 1;
                    self.stats.interrupted += 1;
                }
                Err(e) => {
                    self.record_receive(started);
                    self.stats.hard_errors += 1;
                    return Err(e);
                }
            }
        }
        self.record_receive(started);
        self.host.update(Instant::now());
        self.stats.updates += 1;
        self.flush()
    }

    fn record_receive(&mut self, started: Instant) {
        let ns = started.elapsed().as_nanos();
        self.stats.receive_ns_total += ns;
        self.stats.receive_ns_last = ns;
    }

    /// Sends every queued datagram.
    pub fn flush(&mut self) -> io::Result<()> {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::NET_SEND);
        self.stats.flushes += 1;
        while let Some((to, data)) = self.host.poll_transmit() {
            match self.socket.send_to(&data, to) {
                Ok(_) => self.stats.sent += 1,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Polls every `interval` until `f` returns `Some` or `timeout` passes.
    pub fn run_until<T>(
        &mut self,
        timeout: Duration,
        interval: Duration,
        mut f: impl FnMut(&mut Host, Event) -> Option<T>,
    ) -> io::Result<Option<T>> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.poll()?;
            while let Some(event) = self.host.poll_event() {
                if let Some(result) = f(&mut self.host, event) {
                    self.flush()?;
                    return Ok(Some(result));
                }
            }
            self.flush()?;
            std::thread::sleep(interval);
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    use crate::packet::{Packet, Property};

    const PEER: SocketAddr =
        SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 1);

    #[derive(Clone)]
    enum Step {
        Data(Vec<u8>),
        WouldBlock,
        Reset,
        Interrupted,
        HardError,
    }

    struct FakeIo {
        steps: VecDeque<Step>,
        sent: Vec<(Vec<u8>, SocketAddr)>,
    }

    impl FakeIo {
        fn new(steps: impl IntoIterator<Item = Step>) -> Self {
            Self {
                steps: steps.into_iter().collect(),
                sent: Vec::new(),
            }
        }
    }

    impl DatagramIo for FakeIo {
        fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
            match self.steps.pop_front().unwrap_or(Step::WouldBlock) {
                Step::Data(data) => {
                    assert!(data.len() <= buf.len());
                    buf[..data.len()].copy_from_slice(&data);
                    Ok((data.len(), PEER))
                }
                Step::WouldBlock => Err(io::ErrorKind::WouldBlock.into()),
                Step::Reset => Err(io::ErrorKind::ConnectionReset.into()),
                Step::Interrupted => Err(io::ErrorKind::Interrupted.into()),
                Step::HardError => Err(io::ErrorKind::Other.into()),
            }
        }

        fn send_to(&mut self, buf: &[u8], to: SocketAddr) -> io::Result<usize> {
            self.sent.push((buf.to_vec(), to));
            Ok(buf.len())
        }

        fn local_addr(&self) -> io::Result<SocketAddr> {
            Ok(PEER)
        }
    }

    fn connect_request() -> Step {
        Step::Data(Packet::new(Property::ConnectRequest, 0).0)
    }

    fn fake_host(steps: impl IntoIterator<Item = Step>, max: usize) -> UdpHost<FakeIo> {
        UdpHost::with_io(
            FakeIo::new(steps),
            Config {
                limits: crate::host::Limits {
                    max_receive_per_poll: max,
                    ..crate::host::Limits::default()
                },
                ..Config::default()
            },
        )
    }

    #[test]
    fn reset_consumes_a_slot_and_does_not_skip_update_or_flush() {
        let mut udp = fake_host([Step::Reset, connect_request(), Step::WouldBlock], 1);
        udp.poll().unwrap();
        let stats = udp.receive_stats();
        assert_eq!(stats.resets(), 1);
        assert_eq!(stats.datagrams(), 0);
        assert_eq!(stats.budget_exhausted(), 1);
        assert_eq!(stats.updates(), 1);
        assert_eq!(stats.flushes(), 1);
        assert!(udp.socket.sent.is_empty());

        udp.poll().unwrap();
        let stats = udp.receive_stats();
        assert_eq!(stats.datagrams(), 1);
        assert_eq!(stats.updates(), 2);
        assert_eq!(stats.flushes(), 2);
        assert!(!udp.socket.sent.is_empty(), "reply flushed after reset");
    }

    #[test]
    fn would_block_does_not_consume_the_receive_budget() {
        // `WouldBlock` ends the drain; it is a drain completion, not a budget event. The next
        // poll still receives the queued datagram.
        let mut udp = fake_host([Step::WouldBlock, connect_request()], 0);
        udp.poll().unwrap();
        let stats = udp.receive_stats();
        assert_eq!(stats.datagrams(), 0);
        assert_eq!(stats.would_block(), 1);
        assert_eq!(stats.budget_exhausted(), 0);
        udp.poll().unwrap();
        let stats = udp.receive_stats();
        assert_eq!(stats.datagrams(), 1);
        assert_eq!(stats.updates(), 2);
        assert_eq!(stats.flushes(), 2);
    }

    #[test]
    fn interrupted_events_are_budgeted_and_still_update() {
        let steps = (0..4).map(|_| Step::Interrupted);
        let mut udp = fake_host(steps, 2);
        udp.poll().unwrap();
        let stats = udp.receive_stats();
        assert_eq!(stats.interrupted(), 2);
        assert_eq!(stats.budget_exhausted(), 1);
        assert_eq!(stats.updates(), 1);
        udp.poll().unwrap();
        assert_eq!(udp.receive_stats().interrupted(), 4);
        assert_eq!(udp.receive_stats().updates(), 2);
    }

    #[test]
    fn hard_socket_error_propagates_before_update_and_flush() {
        let mut udp = fake_host([Step::HardError], 2);
        assert_eq!(udp.poll().unwrap_err().kind(), io::ErrorKind::Other);
        let stats = udp.receive_stats();
        assert_eq!(stats.hard_errors(), 1);
        assert_eq!(stats.updates(), 0);
        assert_eq!(stats.flushes(), 0);
    }

    #[test]
    fn burst_is_drained_in_bounded_polls_with_remainder_on_later_polls() {
        let steps = [
            connect_request(),
            connect_request(),
            connect_request(),
            connect_request(),
            connect_request(),
        ];
        let mut udp = fake_host(steps, 2);
        let mut per_poll = Vec::new();
        for _ in 0..3 {
            let before = udp.receive_stats().datagrams();
            udp.poll().unwrap();
            per_poll.push(udp.receive_stats().datagrams() - before);
        }
        assert_eq!(per_poll, [2, 2, 1]);
        let stats = udp.receive_stats();
        assert_eq!(stats.datagrams(), 5);
        assert_eq!(stats.updates(), 3);
        assert_eq!(stats.flushes(), 3);
        assert_eq!(stats.sent(), 5, "each reply is flushed even under backlog");
    }
}
