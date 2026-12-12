//! `NetManager` / `NetPeer` as a sans-IO state machine: feed it datagrams and time, take
//! datagrams to send and events back out.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::SocketAddr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sl_metrics::Metrics;

use crate::channel::{Channel, ChannelIo, Received};
use crate::packet::{
    CHANNELED_HEADER_SIZE, DeliveryMethod, FRAGMENT_HEADER_SIZE, MAX_CONNECTION_NUMBER,
    MAX_PACKET_SIZE, MTU, PROTOCOL_ID, Packet, Property, read_i32, read_i64, read_u16,
    relative_sequence, verify, write_i32, write_i64, write_u16,
};

/// `LiteNetLib.DisconnectReason`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisconnectReason {
    ConnectionFailed,
    Timeout,
    HostUnreachable,
    NetworkUnreachable,
    RemoteConnectionClose,
    DisconnectPeerCalled,
    ConnectionRejected,
    InvalidProtocol,
    UnknownHost,
    Reconnect,
    PeerToPeerConnection,
    PeerNotFound,
    /// Reliable backlog exceeded a configured limit.
    ReliableQueueOverflow,
}

/// Peer id (`NetPeer.Id`); Mirror's connection id is this plus one.
pub type PeerId = i32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// An incoming connection request; answer with [`Host::accept`] or [`Host::reject`].
    ConnectionRequest {
        addr: SocketAddr,
        data: Vec<u8>,
        request_id: (i64, u8, i32),
    },
    Connected {
        peer: PeerId,
        addr: SocketAddr,
    },
    Disconnected {
        peer: PeerId,
        reason: DisconnectReason,
        data: Vec<u8>,
    },
    Receive {
        peer: PeerId,
        channel: u8,
        delivery: DeliveryMethod,
        data: Vec<u8>,
    },
}

/// `NetManager` settings. Defaults are the ones SCP:SL sets on its transport.
#[derive(Clone, Debug)]
pub struct Config {
    /// Number of channel numbers (`ChannelsCount`); SCP:SL uses 6.
    pub channels: u8,
    pub ping_interval_ms: u32,
    pub disconnect_timeout_ms: u32,
    pub reconnect_delay_ms: u32,
    pub max_connect_attempts: u32,
    pub max_fragments: u16,
    /// Resource guards (see [`Limits`]); compatibility of every default under all legitimate
    /// client workloads has not been established.
    pub limits: Limits,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            channels: 6,
            ping_interval_ms: 1000,
            disconnect_timeout_ms: 5000,
            reconnect_delay_ms: 1200,
            max_connect_attempts: 22,
            max_fragments: u16::MAX,
            limits: Limits::default(),
        }
    }
}

/// Defensive resource limits the original transport does not enforce. Every default is far
/// above legitimate traffic (a full 60-slot server's join burst, the largest inventory or
/// SSS payload), so they only trip on abuse or a stuck peer. They are documented in
/// `docs/resource-limits.md`.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Largest reassembled reliable message accepted, bytes. The wire allows
    /// `max_fragments * (MTU - 10)` (~66 MB). The 8 MiB default is below that wire maximum;
    /// the largest legitimate message has not been established exhaustively.
    pub max_reassembled_size: usize,
    /// How long an incomplete fragment assembly may live before it is dropped. A reliable
    /// sender retries missing parts, but severe loss may delay assembly past this timeout.
    pub fragment_timeout_ms: u32,
    /// Most pending (unanswered) connection requests kept at once. Preauth answers each in
    /// well under a millisecond; 4096 covers a join storm far beyond the slot count.
    pub max_pending_requests: usize,
    /// How long a pending connection request may sit unanswered before it is dropped.
    pub pending_request_timeout_ms: u32,
    /// Most datagrams queued for the socket at once (per host). The send tick drains every
    /// frame; 65536 datagrams (~64 MB) is far beyond a full server's per-tick output.
    pub max_transmit_queue: usize,
    /// Most unreliable packets queued per peer before the oldest are dropped. Unreliable
    /// data (movement, voice) is superseded by the next packet, so dropping the backlog is
    /// safe; 4096 covers a long stall.
    pub max_unreliable_queue: usize,
    /// Maximum successful receives, connection resets and interrupted calls combined per
    /// [`UdpHost::poll`]. `WouldBlock` does not consume a slot. Bounds receive work under
    /// floods; 0 means unlimited. Defaults to 4096.
    pub max_receive_per_poll: usize,
    /// Maximum queued and in-flight reliable packet bytes per peer.
    pub max_reliable_bytes_per_peer: usize,
    /// Maximum queued and in-flight reliable packet bytes across the host.
    pub max_reliable_bytes_global: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_reassembled_size: 8 * 1024 * 1024,
            fragment_timeout_ms: 10_000,
            max_pending_requests: 4096,
            pending_request_timeout_ms: 10_000,
            max_transmit_queue: 65_536,
            max_unreliable_queue: 4096,
            max_receive_per_poll: 4096,
            max_reliable_bytes_per_peer: 8 * 1024 * 1024,
            max_reliable_bytes_global: 64 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    Outgoing,
    Connected,
    ShutdownRequested,
    Disconnected,
}

/// `ResendFixedDelay` / `ResendRttMultiplier`.
const RESEND_FIXED_DELAY: f32 = 25.0;
const RESEND_RTT_MULTIPLIER: f32 = 2.1;
const SHUTDOWN_RESEND_MS: f32 = 300.0;
/// Ticks of `DateTime` at the Unix epoch.
const UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;

fn utc_ticks() -> i64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    UNIX_EPOCH_TICKS + (since.as_nanos() / 100) as i64
}

struct IncomingFragments {
    /// Allocate storage only for fragments actually received, in part order.
    parts: BTreeMap<u16, Packet>,
    total: u16,
    total_size: usize,
    channel_id: u8,
    /// When the first part arrived, for the assembly timeout.
    started: Instant,
}

struct Peer {
    id: PeerId,
    addr: SocketAddr,
    state: ConnectionState,
    connect_time: i64,
    connection_number: u8,
    remote_id: i32,
    channels: Vec<Option<Channel>>,
    channel_active: Vec<bool>,
    unreliable: Vec<Packet>,
    merge: Vec<u8>,
    merge_pos: usize,
    merge_count: usize,
    ping_packet: Packet,
    pong_packet: Packet,
    ping_send_timer: f32,
    ping_started: Option<Instant>,
    rtt: i32,
    rtt_count: i32,
    avg_rtt: i32,
    rtt_reset_timer: f32,
    resend_delay: f32,
    time_since_last_packet: f32,
    connect_timer: f32,
    connect_attempts: u32,
    shutdown_timer: f32,
    connect_request: Option<Packet>,
    connect_accept: Option<Packet>,
    shutdown_packet: Option<Packet>,
    fragment_id: u16,
    fragments: HashMap<u16, IncomingFragments>,
    was_connected: bool,
}

impl Peer {
    fn new(id: PeerId, addr: SocketAddr, state: ConnectionState, channels: u8) -> Self {
        let mut merge = vec![0u8; MAX_PACKET_SIZE];
        merge[0] = Property::Merged as u8;
        let mut ping_packet = Packet::new(Property::Ping, 0);
        ping_packet.set_sequence(1);
        Self {
            id,
            addr,
            state,
            connect_time: 0,
            connection_number: 0,
            remote_id: 0,
            channels: (0..channels as usize * 4).map(|_| None).collect(),
            channel_active: vec![false; channels as usize * 4],
            unreliable: Vec::new(),
            merge,
            merge_pos: 0,
            merge_count: 0,
            ping_packet,
            pong_packet: Packet::new(Property::Pong, 0),
            ping_send_timer: 0.0,
            ping_started: None,
            rtt: 0,
            rtt_count: 0,
            avg_rtt: 0,
            rtt_reset_timer: 0.0,
            resend_delay: 27.0,
            time_since_last_packet: 0.0,
            connect_timer: 0.0,
            connect_attempts: 0,
            shutdown_timer: 0.0,
            connect_request: None,
            connect_accept: None,
            shutdown_packet: None,
            fragment_id: 0,
            fragments: HashMap::new(),
            was_connected: false,
        }
    }

    fn reliable_bytes(&self) -> usize {
        self.channels
            .iter()
            .flatten()
            .map(Channel::reliable_bytes)
            .sum()
    }

    fn update_round_trip_time(&mut self, rtt: i32) {
        self.rtt += rtt;
        self.rtt_count += 1;
        self.avg_rtt = self.rtt / self.rtt_count;
        self.resend_delay = RESEND_FIXED_DELAY + self.avg_rtt as f32 * RESEND_RTT_MULTIPLIER;
    }

    /// `SendUserData`: small packets are merged into one datagram. `queue` enforces the
    /// host's transmit-queue bound on each datagram produced.
    fn send_user_data(&mut self, mut packet: Packet, queue: &mut impl FnMut(SocketAddr, Vec<u8>)) {
        packet.set_connection_number(self.connection_number);
        let needed = 1 + packet.len() + 2;
        if needed + 20 >= MTU {
            queue(self.addr, packet.0);
            return;
        }
        if self.merge_pos + needed > MTU {
            self.send_merged(queue);
        }
        write_u16(&mut self.merge, self.merge_pos + 1, packet.len() as u16);
        self.merge[self.merge_pos + 3..self.merge_pos + 3 + packet.len()]
            .copy_from_slice(&packet.0);
        self.merge_pos += packet.len() + 2;
        self.merge_count += 1;
    }

    fn send_merged(&mut self, queue: &mut impl FnMut(SocketAddr, Vec<u8>)) {
        if self.merge_count == 0 {
            return;
        }
        let data = if self.merge_count > 1 {
            // The outer datagram is validated before its inner packets. Reconnects
            // (including preauth challenge retries) can use a nonzero connection number.
            self.merge[0] = (self.merge[0] & 0x9F) | (self.connection_number << 5);
            self.merge[..1 + self.merge_pos].to_vec()
        } else {
            self.merge[3..3 + self.merge_pos - 2].to_vec()
        };
        queue(self.addr, data);
        self.merge_pos = 0;
        self.merge_count = 0;
    }

    fn channel(&mut self, idx: u8) -> &mut Channel {
        self.channels[idx as usize].get_or_insert_with(|| Channel::new(idx))
    }
}

/// A LiteNetLib host (server and/or client), sans IO.
pub struct Host {
    config: Config,
    start: Instant,
    last_update: Option<Instant>,
    peers: Vec<Option<Peer>>,
    by_addr: HashMap<SocketAddr, PeerId>,
    free_ids: VecDeque<PeerId>,
    next_id: PeerId,
    /// Pending connection requests (`_requestsDict`): addr -> (time, number, remote id, arrival).
    requests: HashMap<SocketAddr, (i64, u8, i32, Instant)>,
    transmit: VecDeque<(SocketAddr, Vec<u8>)>,
    /// Total bytes currently in `transmit`, maintained incrementally so the queue bound is
    /// O(1) to check (the queue can hold tens of thousands of datagrams).
    transmit_bytes: usize,
    reliable_bytes: usize,
    reliable_discarded_bytes: u64,
    effective_acks: u64,
    reliable_retransmits: u64,
    events: VecDeque<Event>,
    metrics: Option<std::sync::Arc<Metrics>>,
}

impl Host {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            start: Instant::now(),
            last_update: None,
            peers: Vec::new(),
            by_addr: HashMap::new(),
            free_ids: VecDeque::new(),
            next_id: 0,
            requests: HashMap::new(),
            transmit: VecDeque::new(),
            transmit_bytes: 0,
            reliable_bytes: 0,
            reliable_discarded_bytes: 0,
            effective_acks: 0,
            reliable_retransmits: 0,
            events: VecDeque::new(),
            metrics: None,
        }
    }

    /// Attaches the metric registry (transport counters; off unless the registry is enabled).
    pub fn set_metrics(&mut self, metrics: std::sync::Arc<Metrics>) {
        self.metrics = Some(metrics);
    }

    /// The host configuration (limits, channels, timeouts).
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Whether this exact request still occupies the address's pending slot.
    pub fn request_is_current(&self, addr: SocketAddr, request_id: (i64, u8, i32)) -> bool {
        self.requests
            .get(&addr)
            .is_some_and(|(time, number, remote, _)| (*time, *number, *remote) == request_id)
    }

    /// Remove an unanswered request so its sender can retry after replacement.
    pub fn discard_request(&mut self, addr: SocketAddr) {
        self.requests.remove(&addr);
    }
    /// Pending unanswered connection requests (`_requestsDict`).
    pub fn pending_requests(&self) -> usize {
        self.requests.len()
    }

    /// Datagrams queued for the socket, and their total size.
    pub fn transmit_queue(&self) -> (usize, usize) {
        (self.transmit.len(), self.transmit_bytes)
    }

    /// ACK packets that released reliable bytes and retries scheduled by the channel.
    /// Neither counter confirms delivery to the application or a successful socket write.
    pub fn reliable_activity(&self) -> (u64, u64) {
        (self.effective_acks, self.reliable_retransmits)
    }

    /// Queued and in-flight reliable bytes across all peers.
    pub fn reliable_bytes(&self) -> usize {
        self.reliable_bytes
    }

    /// Reliable queue charges discarded on peer teardown, including packet headers.
    pub fn reliable_discarded_bytes(&self) -> u64 {
        self.reliable_discarded_bytes
    }

    /// Queued and in-flight reliable bytes for a peer.
    pub fn peer_reliable_bytes(&self, peer: PeerId) -> Option<usize> {
        self.peer_ref(peer).map(Peer::reliable_bytes)
    }

    /// The largest per-peer reliable backlog (queued plus in flight). One pass over the peer
    /// slots; used by the Monitor gauge to expose a slow peer before it reaches the budget.
    pub fn max_peer_reliable_bytes(&self) -> usize {
        self.peers
            .iter()
            .flatten()
            .map(Peer::reliable_bytes)
            .max()
            .unwrap_or(0)
    }

    /// Next datagram to send.
    pub fn poll_transmit(&mut self) -> Option<(SocketAddr, Vec<u8>)> {
        let out = self.transmit.pop_front();
        if let Some((_, data)) = &out {
            self.transmit_bytes = self.transmit_bytes.saturating_sub(data.len());
            if let Some(m) = &self.metrics {
                m.datagrams_out.inc();
                m.bytes_out.add(data.len() as u64);
            }
        }
        out
    }

    /// Queues a datagram, enforcing the transmit-queue bound. Over the limit the datagram is
    /// dropped (counted) rather than growing the queue without bound; reliable data is resent
    /// by its channel, so a dropped batch recovers on the next resend.
    fn queue_transmit(&mut self, to: SocketAddr, data: Vec<u8>) {
        if self.transmit.len() >= self.config.limits.max_transmit_queue {
            if let Some(m) = &self.metrics {
                m.send_queue_drops.inc();
            }
            return;
        }
        self.transmit_bytes += data.len();
        self.transmit.push_back((to, data));
    }

    pub fn poll_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    pub fn peer_state(&self, peer: PeerId) -> Option<ConnectionState> {
        self.peer_ref(peer).map(|p| p.state)
    }

    pub fn peer_addr(&self, peer: PeerId) -> Option<SocketAddr> {
        self.peer_ref(peer).map(|p| p.addr)
    }

    /// Average round trip time in milliseconds.
    pub fn round_trip_time(&self, peer: PeerId) -> Option<i32> {
        self.peer_ref(peer).map(|p| p.avg_rtt)
    }

    fn peer_ref(&self, peer: PeerId) -> Option<&Peer> {
        self.peers.get(peer as usize).and_then(Option::as_ref)
    }

    fn ticks(&self, now: Instant) -> i64 {
        (now.saturating_duration_since(self.start).as_nanos() / 100) as i64
    }

    fn next_peer_id(&mut self) -> PeerId {
        self.free_ids.pop_front().unwrap_or_else(|| {
            self.next_id += 1;
            self.next_id - 1
        })
    }

    fn add_peer(&mut self, peer: Peer) {
        let id = peer.id as usize;
        if self.peers.len() <= id {
            self.peers.resize_with(id + 1, || None);
        }
        self.by_addr.insert(peer.addr, peer.id);
        self.peers[id] = Some(peer);
    }

    fn remove_peer(&mut self, id: PeerId) {
        if let Some(peer) = self.peers.get_mut(id as usize).and_then(Option::take) {
            self.reliable_discarded_bytes = self
                .reliable_discarded_bytes
                .saturating_add(peer.reliable_bytes() as u64);
            self.reliable_bytes -= peer.reliable_bytes();
            if self.by_addr.get(&peer.addr) == Some(&id) {
                self.by_addr.remove(&peer.addr);
            }
            self.free_ids.push_back(id);
        }
    }

    /// Starts connecting to `addr` with `data` as the connection request payload.
    pub fn connect(&mut self, addr: SocketAddr, data: &[u8]) -> Option<PeerId> {
        if self.requests.contains_key(&addr) {
            return None;
        }
        let mut connection_number = 0;
        if let Some(&id) = self.by_addr.get(&addr) {
            let existing = self.peers[id as usize].as_ref().unwrap();
            if matches!(
                existing.state,
                ConnectionState::Outgoing | ConnectionState::Connected
            ) {
                return Some(id);
            }
            connection_number = (existing.connection_number + 1) % MAX_CONNECTION_NUMBER;
            self.remove_peer(id);
        }
        let id = self.next_peer_id();
        let mut peer = Peer::new(id, addr, ConnectionState::Outgoing, self.config.channels);
        peer.connect_time = utc_ticks();
        peer.connection_number = connection_number;
        let address = socket_address_bytes(addr);
        let mut request = Packet::new(Property::ConnectRequest, data.len() + address.len());
        write_i32(&mut request.0, 1, PROTOCOL_ID);
        write_i64(&mut request.0, 5, peer.connect_time);
        write_i32(&mut request.0, 13, id);
        request.0[17] = address.len() as u8;
        request.0[18..18 + address.len()].copy_from_slice(&address);
        request.0[18 + address.len()..].copy_from_slice(data);
        request.set_connection_number(connection_number);
        self.queue_transmit(addr, request.0.clone());
        peer.connect_request = Some(request);
        self.add_peer(peer);
        Some(id)
    }

    /// Accepts a pending request from `addr` (`ConnectionRequest.Accept`).
    pub fn accept(&mut self, addr: SocketAddr) -> Option<PeerId> {
        let (time, number, remote_id, _) = self.requests.remove(&addr)?;
        if let Some(&id) = self.by_addr.get(&addr) {
            return Some(id);
        }
        let id = self.next_peer_id();
        let mut peer = Peer::new(id, addr, ConnectionState::Connected, self.config.channels);
        peer.connect_time = time;
        peer.connection_number = number;
        peer.remote_id = remote_id;
        peer.was_connected = true;
        let mut accept = Packet::new(Property::ConnectAccept, 0);
        write_i64(&mut accept.0, 1, time);
        accept.0[9] = number;
        write_i32(&mut accept.0, 11, id);
        self.queue_transmit(addr, accept.0.clone());
        peer.connect_accept = Some(accept);
        self.add_peer(peer);
        self.events.push_back(Event::Connected { peer: id, addr });
        Some(id)
    }

    /// Rejects a pending request. `force` sends a single Disconnect without keeping any state
    /// (`RejectForce`); otherwise a short-lived peer repeats it until acknowledged (`Reject`).
    pub fn reject(&mut self, addr: SocketAddr, data: &[u8], force: bool) {
        let Some((time, number, _, _)) = self.requests.remove(&addr) else {
            return;
        };
        if force {
            if !data.is_empty() {
                let mut p = Packet::new(Property::Disconnect, data.len());
                p.set_connection_number(number);
                write_i64(&mut p.0, 1, time);
                if p.len() < MTU {
                    p.0[9..].copy_from_slice(data);
                }
                self.queue_transmit(addr, p.0);
            }
            return;
        }
        if self.by_addr.contains_key(&addr) {
            return;
        }
        let id = self.next_peer_id();
        let mut peer = Peer::new(id, addr, ConnectionState::Connected, self.config.channels);
        peer.connect_time = time;
        peer.connection_number = number;
        self.add_peer(peer);
        self.shutdown(id, data, false);
    }

    /// Queues `data` to a connected peer.
    pub fn send(
        &mut self,
        peer: PeerId,
        channel: u8,
        delivery: DeliveryMethod,
        data: &[u8],
    ) -> Result<(), SendError> {
        let max_fragments = self.config.max_fragments;
        let channels = self.config.channels;
        let max_unreliable = self.config.limits.max_unreliable_queue;
        let peer_limit = self.config.limits.max_reliable_bytes_per_peer;
        let global_limit = self.config.limits.max_reliable_bytes_global;
        let peer_id = peer;
        let peer = self
            .peers
            .get_mut(peer as usize)
            .and_then(Option::as_mut)
            .ok_or(SendError::NotConnected)?;
        if peer.state != ConnectionState::Connected || channel >= channels {
            return Err(SendError::NotConnected);
        }
        if delivery == DeliveryMethod::Unreliable {
            if data.len() + 1 > MTU {
                return Err(SendError::TooBig);
            }
            // Unreliable data (movement, voice) is superseded by the next packet; over the
            // bound, drop the oldest backlog rather than grow it without limit.
            if max_unreliable == 0 {
                return Ok(());
            }
            while peer.unreliable.len() >= max_unreliable {
                peer.unreliable.remove(0);
                if let Some(m) = &self.metrics {
                    m.send_queue_drops.inc();
                }
            }
            let mut p = Packet::new(Property::Unreliable, data.len());
            p.0[1..].copy_from_slice(data);
            peer.unreliable.push(p);
            return Ok(());
        }
        let idx = channel * 4 + delivery as u8;
        let header = CHANNELED_HEADER_SIZE;
        let reliable = delivery != DeliveryMethod::Sequenced;
        let fragment_count = if data.len() > MTU - header {
            if !matches!(
                delivery,
                DeliveryMethod::ReliableOrdered | DeliveryMethod::ReliableUnordered
            ) {
                return Err(SendError::TooBig);
            }
            let count = data.len().div_ceil(MTU - header - FRAGMENT_HEADER_SIZE);
            if count > max_fragments as usize {
                return Err(SendError::TooBig);
            }
            count
        } else {
            1
        };
        let charge = data
            .len()
            .checked_add(fragment_count * header)
            .and_then(|n| {
                n.checked_add(if fragment_count > 1 {
                    fragment_count * FRAGMENT_HEADER_SIZE
                } else {
                    0
                })
            })
            .ok_or(SendError::TooBig)?;
        if reliable
            && (charge > peer_limit.saturating_sub(peer.reliable_bytes())
                || charge > global_limit.saturating_sub(self.reliable_bytes))
        {
            if let Some(metrics) = &self.metrics {
                metrics.reliable_queue_overflows.inc();
            }
            self.disconnect_peer(
                peer_id,
                DisconnectReason::ReliableQueueOverflow,
                false,
                &[],
                Vec::new(),
            );
            return Err(SendError::ReliableQueueFull);
        }
        if reliable {
            self.reliable_bytes += charge;
        }
        if fragment_count > 1 {
            let per_fragment = MTU - header - FRAGMENT_HEADER_SIZE;
            peer.fragment_id = peer.fragment_id.wrapping_add(1);
            let fragment_id = peer.fragment_id;
            for (part, chunk) in data.chunks(per_fragment).enumerate() {
                let mut p = Packet::new(Property::Channeled, FRAGMENT_HEADER_SIZE + chunk.len());
                p.set_fragment(fragment_id, part as u16, fragment_count as u16);
                p.0[header + FRAGMENT_HEADER_SIZE..].copy_from_slice(chunk);
                peer.channel(idx).add_to_queue(p);
            }
        } else {
            let mut p = Packet::new(Property::Channeled, data.len());
            p.0[header..].copy_from_slice(data);
            peer.channel(idx).add_to_queue(p);
        }
        peer.channel_active[idx as usize] = true;
        Ok(())
    }

    /// Gracefully disconnects a peer (`DisconnectPeer`), sending `data` with the Disconnect.
    pub fn disconnect(&mut self, peer: PeerId, data: &[u8]) {
        self.disconnect_peer(
            peer,
            DisconnectReason::DisconnectPeerCalled,
            false,
            data,
            Vec::new(),
        );
    }

    fn disconnect_peer(
        &mut self,
        id: PeerId,
        reason: DisconnectReason,
        force: bool,
        data: &[u8],
        event_data: Vec<u8>,
    ) {
        if !self.shutdown(id, data, force) {
            return;
        }
        self.events.push_back(Event::Disconnected {
            peer: id,
            reason,
            data: event_data,
        });
    }

    /// `LiteNetPeer.Shutdown`; returns false when the peer was already shut down.
    fn shutdown(&mut self, id: PeerId, data: &[u8], force: bool) -> bool {
        let Some(peer) = self.peers.get_mut(id as usize).and_then(Option::as_mut) else {
            return false;
        };
        if matches!(
            peer.state,
            ConnectionState::Disconnected | ConnectionState::ShutdownRequested
        ) {
            return false;
        }
        self.reliable_discarded_bytes = self
            .reliable_discarded_bytes
            .saturating_add(peer.reliable_bytes() as u64);
        self.reliable_bytes -= peer.reliable_bytes();
        peer.channels.iter_mut().for_each(|channel| *channel = None);
        peer.channel_active.fill(false);
        if force {
            peer.state = ConnectionState::Disconnected;
            return true;
        }
        peer.time_since_last_packet = 0.0;
        let mut p = Packet::new(Property::Disconnect, data.len());
        p.set_connection_number(peer.connection_number);
        write_i64(&mut p.0, 1, peer.connect_time);
        if p.len() < MTU {
            p.0[9..].copy_from_slice(data);
        }
        peer.state = ConnectionState::ShutdownRequested;
        let addr = peer.addr;
        peer.shutdown_packet = Some(p.clone());
        self.queue_transmit(addr, p.0);
        true
    }

    /// Handles one received datagram.
    pub fn receive(&mut self, from: SocketAddr, data: &[u8], now: Instant) {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::NET_RECEIVE);
        if let Some(m) = &self.metrics {
            m.datagrams_in.inc();
            m.bytes_in.add(data.len() as u64);
        }
        if data.is_empty() || !verify(data) {
            return;
        }
        let packet = Packet(data.to_vec());
        let property = packet.property().expect("verified");
        match property {
            Property::ConnectRequest => {
                if read_i32(data, 1) != PROTOCOL_ID {
                    self.queue_transmit(from, vec![Property::InvalidProtocol as u8]);
                    return;
                }
            }
            Property::Broadcast | Property::UnconnectedMessage | Property::NatMessage => return,
            _ => {}
        }
        let peer_id = self.by_addr.get(&from).copied();
        match property {
            Property::ConnectRequest => self.on_connect_request(from, peer_id, &packet, now),
            Property::PeerNotFound => {
                if let Some(id) = peer_id {
                    let peer = self.peers[id as usize].as_ref().unwrap();
                    if peer.state == ConnectionState::Connected
                        && packet.len() == 2
                        && packet.0[1] == 1
                    {
                        self.disconnect_peer(
                            id,
                            DisconnectReason::PeerNotFound,
                            true,
                            &[],
                            Vec::new(),
                        );
                    }
                } else if packet.len() > 1 {
                    self.queue_transmit(from, vec![Property::PeerNotFound as u8, 1]);
                }
            }
            Property::InvalidProtocol => {
                if let Some(id) = peer_id
                    && self.peers[id as usize].as_ref().unwrap().state == ConnectionState::Outgoing
                {
                    self.disconnect_peer(
                        id,
                        DisconnectReason::InvalidProtocol,
                        true,
                        &[],
                        Vec::new(),
                    );
                }
            }
            Property::Disconnect => {
                if let Some(id) = peer_id {
                    let peer = self.peers[id as usize].as_ref().unwrap();
                    let matches = matches!(
                        peer.state,
                        ConnectionState::Connected | ConnectionState::Outgoing
                    ) && packet.len() >= 9
                        && read_i64(data, 1) == peer.connect_time
                        && packet.connection_number() == peer.connection_number;
                    if matches {
                        let reason = if peer.state == ConnectionState::Connected {
                            DisconnectReason::RemoteConnectionClose
                        } else {
                            DisconnectReason::ConnectionRejected
                        };
                        self.disconnect_peer(id, reason, true, &[], data[9..].to_vec());
                    }
                }
                self.queue_transmit(from, vec![Property::ShutdownOk as u8]);
            }
            Property::ConnectAccept => {
                let Some(id) = peer_id else { return };
                if packet.len() != 15
                    || packet.0[9] >= MAX_CONNECTION_NUMBER
                    || packet.0[10] > 1
                    || read_i32(data, 11) < 0
                {
                    return;
                }
                let peer = self.peers[id as usize].as_mut().unwrap();
                if peer.state != ConnectionState::Outgoing || read_i64(data, 1) != peer.connect_time
                {
                    return;
                }
                peer.connection_number = packet.0[9];
                peer.remote_id = read_i32(data, 11);
                peer.time_since_last_packet = 0.0;
                peer.state = ConnectionState::Connected;
                peer.was_connected = true;
                let addr = peer.addr;
                self.events.push_back(Event::Connected { peer: id, addr });
            }
            _ => match peer_id {
                Some(id) => self.process_packet(id, packet, now),
                None => self.queue_transmit(from, vec![Property::PeerNotFound as u8]),
            },
        }
    }

    fn on_connect_request(
        &mut self,
        from: SocketAddr,
        peer_id: Option<PeerId>,
        packet: &Packet,
        now: Instant,
    ) {
        if packet.connection_number() >= MAX_CONNECTION_NUMBER {
            return;
        }
        let data = &packet.0;
        let time = read_i64(data, 5);
        let remote_id = read_i32(data, 13);
        let address_size = data[17] as usize;
        if address_size != 16 && address_size != 28 || data.len() < 18 + address_size {
            return;
        }
        let payload = data[18 + address_size..].to_vec();
        let mut number = packet.connection_number();
        if let Some(id) = peer_id {
            let peer = self.peers[id as usize].as_ref().unwrap();
            let result = match peer.state {
                ConnectionState::Outgoing => {
                    // Simultaneous connects only matter for peer to peer; a server never has this.
                    return;
                }
                ConnectionState::Connected => {
                    if time == peer.connect_time {
                        if let Some(accept) = &peer.connect_accept {
                            self.queue_transmit(from, accept.0.clone());
                        }
                        return;
                    } else if time > peer.connect_time {
                        DisconnectReason::Reconnect
                    } else {
                        return;
                    }
                }
                ConnectionState::ShutdownRequested | ConnectionState::Disconnected => {
                    if time < peer.connect_time {
                        return;
                    }
                    DisconnectReason::ConnectionFailed // new connection, no event
                }
            };
            number = (peer.connection_number + 1) % MAX_CONNECTION_NUMBER;
            if result == DisconnectReason::Reconnect {
                self.disconnect_peer(id, DisconnectReason::Reconnect, true, &[], Vec::new());
            }
            self.remove_peer(id);
        }
        if let Some(existing) = self.requests.get_mut(&from) {
            // ConnectionRequest.UpdateRequest
            if time >= existing.0 && (time != existing.0 || number != existing.1) {
                *existing = (time, number, remote_id, now);
            }
            return;
        }
        if self.requests.len() >= self.config.limits.max_pending_requests {
            // A request storm beyond any legitimate join burst: refuse the newcomer rather
            // than grow without bound. The sender retries (reconnect_delay) like any reject.
            if let Some(m) = &self.metrics {
                m.preauth_rejected.inc();
            }
            return;
        }
        self.requests.insert(from, (time, number, remote_id, now));
        self.events.push_back(Event::ConnectionRequest {
            addr: from,
            data: payload,
            request_id: (time, number, remote_id),
        });
    }

    fn process_packet(&mut self, id: PeerId, packet: Packet, now: Instant) {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::PACKET_PARSE);
        let ticks = self.ticks(now);
        let channels = self.config.channels;
        let max_fragments = self.config.max_fragments;
        let Some(peer) = self.peers[id as usize].as_mut() else {
            return;
        };
        if matches!(
            peer.state,
            ConnectionState::Outgoing | ConnectionState::Disconnected
        ) {
            return;
        }
        let property = packet.property().expect("verified");
        if property == Property::ShutdownOk {
            if peer.state == ConnectionState::ShutdownRequested {
                peer.state = ConnectionState::Disconnected;
            }
            return;
        }
        if packet.connection_number() != peer.connection_number {
            return;
        }
        peer.time_since_last_packet = 0.0;
        match property {
            Property::Merged => {
                let mut at = 1;
                let mut inner = Vec::new();
                while at < packet.len() {
                    if at + 2 > packet.len() {
                        break;
                    }
                    let size = read_u16(&packet.0, at) as usize;
                    if size == 0 {
                        break;
                    }
                    at += 2;
                    if packet.len() - at < size {
                        break;
                    }
                    let p = Packet(packet.0[at..at + size].to_vec());
                    if !p.verify() {
                        break;
                    }
                    at += size;
                    inner.push(p);
                }
                for p in inner {
                    self.process_packet(id, p, now);
                }
            }
            Property::Ping => {
                if relative_sequence(packet.sequence() as i32, peer.pong_packet.sequence() as i32)
                    > 0
                {
                    write_i64(&mut peer.pong_packet.0, 3, utc_ticks());
                    peer.pong_packet.set_sequence(packet.sequence());
                    let mut pong = peer.pong_packet.clone();
                    pong.set_connection_number(peer.connection_number);
                    let (addr, data) = (peer.addr, pong.0);
                    self.queue_transmit(addr, data);
                }
            }
            Property::Pong => {
                if packet.sequence() == peer.ping_packet.sequence()
                    && let Some(started) = peer.ping_started.take()
                {
                    let rtt = now.saturating_duration_since(started).as_millis() as i32;
                    peer.update_round_trip_time(rtt);
                }
            }
            Property::Channeled | Property::Ack | Property::ReliableMerged => {
                let idx = packet.channel_id();
                if idx as usize >= channels as usize * 4 {
                    return;
                }
                if peer.channels[idx as usize].is_none() && property == Property::Ack {
                    return;
                }
                let mtu = MTU;
                let resend_delay = peer.resend_delay;
                let mut send = Vec::new();
                let mut received = Vec::new();
                let before = peer.reliable_bytes();
                let active = {
                    let mut io = ChannelIo {
                        now_ticks: ticks,
                        resend_delay,
                        mtu,
                        send: &mut send,
                        received: &mut received,
                        retransmits: &mut 0,
                    };
                    peer.channel(idx).process_packet(packet, &mut io)
                };
                let released = before - peer.reliable_bytes();
                self.reliable_bytes -= released;
                if property == Property::Ack && released > 0 {
                    self.effective_acks += 1;
                    if let Some(metrics) = self.metrics.as_ref().filter(|m| m.enabled()) {
                        metrics.reliable_effective_acks.inc();
                    }
                }
                if active {
                    peer.channel_active[idx as usize] = true;
                }
                // The channel's replies are queued after the peer borrow ends (below), so
                // `queue_transmit` can take `&mut self`. Collect them with their destination.
                let mut outgoing = Vec::new();
                for p in send {
                    peer.send_user_data(p, &mut |to, data| outgoing.push((to, data)));
                }
                for r in received {
                    match r {
                        Received::Direct(p, method) => self.events.push_back(Event::Receive {
                            peer: id,
                            channel: p.channel_id() / 4,
                            delivery: method,
                            data: p.0[CHANNELED_HEADER_SIZE..].to_vec(),
                        }),
                        Received::Reliable(p, method) => {
                            let peer = self.peers[id as usize].as_mut().unwrap();
                            let mut dropped = 0;
                            let delivered = add_reliable_packet(
                                peer,
                                p,
                                channels,
                                max_fragments,
                                &self.config.limits,
                                now,
                                &mut dropped,
                            );
                            if dropped > 0
                                && let Some(m) = &self.metrics
                            {
                                m.fragments_dropped.add(dropped);
                            }
                            if let Some((channel, data)) = delivered {
                                self.events.push_back(Event::Receive {
                                    peer: id,
                                    channel,
                                    delivery: method,
                                    data,
                                });
                            }
                        }
                    }
                }
                for (to, data) in outgoing {
                    self.queue_transmit(to, data);
                }
            }
            Property::Unreliable => self.events.push_back(Event::Receive {
                peer: id,
                channel: 0,
                delivery: DeliveryMethod::Unreliable,
                data: packet.0[1..].to_vec(),
            }),
            Property::MtuCheck => {
                // MTU discovery is off on both sides in SCP:SL; answer checks anyway, like LiteNetLib.
                let size = packet.len();
                if size >= MTU
                    && read_i32(&packet.0, 1) as usize == size
                    && read_i32(&packet.0, size - 4) as usize == size
                {
                    let mut ok = packet;
                    ok.set_property(Property::MtuOk);
                    let addr = peer.addr;
                    self.queue_transmit(addr, ok.0);
                }
            }
            _ => {}
        }
    }

    /// Advances timers: pings, resends, timeouts, connection attempts. Call every few ms.
    pub fn update(&mut self, now: Instant) {
        let elapsed = match self.last_update.replace(now) {
            Some(last) => now.saturating_duration_since(last).as_secs_f32() * 1000.0,
            None => 0.0,
        };
        let delta = if elapsed <= 0.0 { 0.001 } else { elapsed };
        let ticks = self.ticks(now);
        let timeout = self.config.disconnect_timeout_ms as f32;
        // Resource guards: drop stale fragment assemblies and unanswered connection requests.
        let fragment_timeout = Duration::from_millis(self.config.limits.fragment_timeout_ms.into());
        let request_timeout =
            Duration::from_millis(self.config.limits.pending_request_timeout_ms.into());
        let mut expired_fragments = 0u64;
        for slot in self.peers.iter_mut() {
            let Some(peer) = slot.as_mut() else { continue };
            let before = peer.fragments.len();
            peer.fragments
                .retain(|_, f| now.saturating_duration_since(f.started) < fragment_timeout);
            expired_fragments += (before - peer.fragments.len()) as u64;
        }
        if expired_fragments > 0
            && let Some(m) = &self.metrics
        {
            m.fragment_timeouts.add(expired_fragments);
        }
        self.requests.retain(|_, (_, _, _, arrived)| {
            now.saturating_duration_since(*arrived) < request_timeout
        });
        let mut remove = Vec::new();
        let mut force_disconnect = Vec::new();
        let mut retransmits = 0;
        // Split borrows: the peer loop mutates `peers` while datagrams go to the transmit
        // queue, so the queue bound is checked against the disjoint queue fields directly.
        let peers = &mut self.peers;
        let reliable_bytes = &mut self.reliable_bytes;
        let transmit = &mut self.transmit;
        let transmit_bytes = &mut self.transmit_bytes;
        let max_transmit = self.config.limits.max_transmit_queue;
        let metrics = self.metrics.as_deref();
        let mut queue = |to: SocketAddr, data: Vec<u8>| {
            if transmit.len() >= max_transmit {
                if let Some(m) = metrics {
                    m.send_queue_drops.inc();
                }
                return;
            }
            *transmit_bytes += data.len();
            transmit.push_back((to, data));
        };
        for slot in peers.iter_mut() {
            let Some(peer) = slot.as_mut() else { continue };
            if peer.state == ConnectionState::Disconnected && peer.time_since_last_packet > timeout
            {
                remove.push(peer.id);
                continue;
            }
            peer.time_since_last_packet += delta;
            match peer.state {
                ConnectionState::Connected => {
                    if peer.time_since_last_packet > timeout {
                        force_disconnect.push((peer.id, DisconnectReason::Timeout));
                        continue;
                    }
                }
                ConnectionState::ShutdownRequested => {
                    if peer.time_since_last_packet > timeout {
                        peer.state = ConnectionState::Disconnected;
                    } else {
                        peer.shutdown_timer += delta;
                        if peer.shutdown_timer >= SHUTDOWN_RESEND_MS {
                            peer.shutdown_timer = 0.0;
                            if let Some(p) = &peer.shutdown_packet {
                                let (addr, data) = (peer.addr, p.0.clone());
                                queue(addr, data);
                            }
                        }
                    }
                    continue;
                }
                ConnectionState::Outgoing => {
                    peer.connect_timer += delta;
                    if peer.connect_timer > self.config.reconnect_delay_ms as f32 {
                        peer.connect_timer = 0.0;
                        peer.connect_attempts += 1;
                        if peer.connect_attempts > self.config.max_connect_attempts {
                            force_disconnect.push((peer.id, DisconnectReason::ConnectionFailed));
                        } else if let Some(p) = &peer.connect_request {
                            let (addr, data) = (peer.addr, p.0.clone());
                            queue(addr, data);
                        }
                    }
                    continue;
                }
                ConnectionState::Disconnected => continue,
            }
            // Connected: ping, channels, unreliable queue.
            peer.ping_send_timer += delta;
            if peer.ping_send_timer >= self.config.ping_interval_ms as f32 {
                peer.ping_send_timer = 0.0;
                let next = peer.ping_packet.sequence().wrapping_add(1);
                peer.ping_packet.set_sequence(next);
                if let Some(started) = peer.ping_started {
                    let rtt = now.saturating_duration_since(started).as_millis() as i32;
                    peer.update_round_trip_time(rtt);
                }
                peer.ping_started = Some(now);
                let mut ping = peer.ping_packet.clone();
                ping.set_connection_number(peer.connection_number);
                let addr = peer.addr;
                queue(addr, ping.0);
            }
            peer.rtt_reset_timer += delta;
            if peer.rtt_reset_timer >= self.config.ping_interval_ms as f32 * 3.0 {
                peer.rtt_reset_timer = 0.0;
                peer.rtt = peer.avg_rtt;
                peer.rtt_count = 1;
            }
            let resend_delay = peer.resend_delay;
            let mut send = Vec::new();
            for idx in 0..peer.channels.len() {
                if !peer.channel_active[idx] {
                    continue;
                }
                let Some(channel) = peer.channels[idx].as_mut() else {
                    continue;
                };
                let mut received = Vec::new();
                let mut io = ChannelIo {
                    now_ticks: ticks,
                    resend_delay,
                    mtu: MTU,
                    send: &mut send,
                    received: &mut received,
                    retransmits: &mut retransmits,
                };
                let before = channel.reliable_bytes();
                peer.channel_active[idx] = channel.send_next_packets(&mut io);
                *reliable_bytes -= before - channel.reliable_bytes();
            }
            for p in send {
                peer.send_user_data(p, &mut queue);
            }
            for p in std::mem::take(&mut peer.unreliable) {
                peer.send_user_data(p, &mut queue);
            }
            peer.send_merged(&mut queue);
        }
        drop(queue);
        self.reliable_retransmits += retransmits;
        if retransmits > 0
            && let Some(metrics) = metrics.filter(|m| m.enabled())
        {
            metrics.reliable_retransmits.add(retransmits);
        }
        for (id, reason) in force_disconnect {
            self.disconnect_peer(id, reason, true, &[], Vec::new());
        }
        for id in remove {
            self.remove_peer(id);
        }
        if let Some(metrics) = &self.metrics
            && metrics.enabled()
        {
            let assemblies = self
                .peers
                .iter()
                .flatten()
                .map(|peer| peer.fragments.len() as u64)
                .sum();
            metrics.fragment_assemblies.set(assemblies);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    #[error("peer is not connected (or the channel number is out of range)")]
    NotConnected,
    #[error("packet too big for its delivery method")]
    TooBig,
    #[error("reliable queue limit exceeded; peer disconnected")]
    ReliableQueueFull,
}

/// `AddReliablePacket`: delivers whole packets, reassembles fragments. Returns the delivered
/// message, or `None` when the packet was dropped (invalid, over a limit, or still incomplete).
/// `dropped` counts fragments refused by a resource limit (for metrics).
fn add_reliable_packet(
    peer: &mut Peer,
    packet: Packet,
    channels: u8,
    max_fragments: u16,
    limits: &Limits,
    now: Instant,
    dropped: &mut u64,
) -> Option<(u8, Vec<u8>)> {
    if !packet.is_fragmented() {
        return Some((
            packet.channel_id() / 4,
            packet.0[CHANNELED_HEADER_SIZE..].to_vec(),
        ));
    }
    let total = packet.fragments_total();
    if total > max_fragments {
        *dropped += 1;
        return None;
    }
    let fragment_id = packet.fragment_id();
    let part = packet.fragment_part();
    let channel_id = packet.channel_id();
    if !peer.fragments.contains_key(&fragment_id) {
        if total == 0 || part >= total {
            return None;
        }
        if peer.fragments.len() >= 32 * channels as usize * 2 {
            *dropped += 1;
            return None;
        }
        peer.fragments.insert(
            fragment_id,
            IncomingFragments {
                parts: BTreeMap::new(),
                total,
                total_size: 0,
                channel_id,
                started: now,
            },
        );
    }
    let entry = peer.fragments.get_mut(&fragment_id)?;
    if part >= entry.total || entry.parts.contains_key(&part) || channel_id != entry.channel_id {
        return None;
    }
    let part_size = packet.len() - CHANNELED_HEADER_SIZE - FRAGMENT_HEADER_SIZE;
    if entry.total_size + part_size > limits.max_reassembled_size {
        peer.fragments.remove(&fragment_id);
        *dropped += 1;
        return None;
    }
    entry.total_size += part_size;
    entry.parts.insert(part, packet);
    if entry.parts.len() != usize::from(entry.total) {
        return None;
    }
    let entry = peer.fragments.remove(&fragment_id)?;
    let mut data = Vec::with_capacity(entry.total_size);
    for p in entry.parts.into_values() {
        data.extend_from_slice(&p.0[CHANNELED_HEADER_SIZE + FRAGMENT_HEADER_SIZE..]);
    }
    Some((channel_id / 4, data))
}

/// `SocketAddress` bytes as .NET serializes an endpoint (16 bytes for IPv4, 28 for IPv6):
/// family (u16, Windows values), port (big-endian), then the address.
fn socket_address_bytes(addr: SocketAddr) -> Vec<u8> {
    match addr {
        SocketAddr::V4(a) => {
            let mut b = vec![0u8; 16];
            b[0..2].copy_from_slice(&2u16.to_le_bytes());
            b[2..4].copy_from_slice(&a.port().to_be_bytes());
            b[4..8].copy_from_slice(&a.ip().octets());
            b
        }
        SocketAddr::V6(a) => {
            let mut b = vec![0u8; 28];
            b[0..2].copy_from_slice(&23u16.to_le_bytes());
            b[2..4].copy_from_slice(&a.port().to_be_bytes());
            b[4..8].copy_from_slice(&a.flowinfo().to_be_bytes());
            b[8..24].copy_from_slice(&a.ip().octets());
            b[24..28].copy_from_slice(&a.scope_id().to_le_bytes());
            b
        }
    }
}

#[cfg(test)]
mod merged_tests {
    use super::*;

    #[test]
    fn merged_datagram_keeps_the_connection_number() {
        for number in 0..MAX_CONNECTION_NUMBER {
            let mut peer = Peer::new(
                0,
                "127.0.0.1:7777".parse().unwrap(),
                ConnectionState::Connected,
                1,
            );
            peer.connection_number = number;
            let mut out = VecDeque::new();
            let mut queue = |to, data| out.push_back((to, data));
            peer.send_user_data(Packet::new(Property::Unreliable, 1), &mut queue);
            peer.send_user_data(Packet::new(Property::Unreliable, 1), &mut queue);
            peer.send_merged(&mut queue);
            drop(queue);
            let (_, data) = out.pop_front().unwrap();
            let packet = Packet(data);
            assert_eq!(packet.property(), Some(Property::Merged));
            assert_eq!(packet.connection_number(), number);
            assert!(out.is_empty());
        }
    }
}

#[cfg(test)]
mod fragment_tests {
    use super::*;

    fn fragment(id: u16, part: u16, total: u16, payload: &[u8]) -> Packet {
        let mut packet = Packet::new(Property::Channeled, FRAGMENT_HEADER_SIZE + payload.len());
        packet.set_fragment(id, part, total);
        packet.0[CHANNELED_HEADER_SIZE + FRAGMENT_HEADER_SIZE..].copy_from_slice(payload);
        packet
    }

    fn peer() -> Peer {
        Peer::new(
            0,
            "127.0.0.1:7777".parse().unwrap(),
            ConnectionState::Connected,
            1,
        )
    }

    #[test]
    fn first_fragment_does_not_allocate_every_declared_slot() {
        let mut peer = peer();
        let mut dropped = 0;
        let packet = fragment(1, 0, u16::MAX, b"x");
        assert!(
            add_reliable_packet(
                &mut peer,
                packet,
                1,
                u16::MAX,
                &Limits::default(),
                Instant::now(),
                &mut dropped
            )
            .is_none()
        );
        assert_eq!(
            peer.fragments[&1].parts.len(),
            1,
            "store only received fragments"
        );
        assert_eq!(dropped, 0);
    }

    #[test]
    fn fragments_reassemble_in_order_and_ignore_duplicates() {
        let mut peer = peer();
        let mut dropped = 0;
        let now = Instant::now();
        let mut add = |part: u16, payload: &[u8]| {
            add_reliable_packet(
                &mut peer,
                fragment(1, part, 3, payload),
                1,
                u16::MAX,
                &Limits::default(),
                now,
                &mut dropped,
            )
        };
        assert!(add(2, b"c").is_none());
        assert!(add(2, b"duplicate").is_none());
        assert!(add(0, b"a").is_none());
        assert_eq!(add(1, b"b"), Some((0, b"abc".to_vec())));
        assert!(peer.fragments.is_empty());
        assert_eq!(dropped, 0);
    }

    #[test]
    fn invalid_first_fragment_does_not_retain_an_assembly() {
        let mut peer = peer();
        let mut dropped = 0;
        let now = Instant::now();
        for packet in [fragment(1, 0, 0, b"x"), fragment(2, 2, 2, b"x")] {
            assert!(
                add_reliable_packet(
                    &mut peer,
                    packet,
                    1,
                    u16::MAX,
                    &Limits::default(),
                    now,
                    &mut dropped
                )
                .is_none()
            );
        }
        assert!(peer.fragments.is_empty());
    }
}

#[cfg(test)]
mod reliable_admission_tests {
    use super::*;

    fn host(peer_limit: usize, global_limit: usize) -> Host {
        let mut config = Config::default();
        config.limits.max_reliable_bytes_per_peer = peer_limit;
        config.limits.max_reliable_bytes_global = global_limit;
        let mut host = Host::new(config);
        for id in 0..2 {
            host.add_peer(Peer::new(
                id,
                format!("127.0.0.1:{}", 7000 + id).parse().unwrap(),
                ConnectionState::Connected,
                6,
            ));
        }
        host
    }

    #[test]
    fn fragment_admission_is_atomic_and_overflow_disconnects() {
        let mut host = host(MTU, MTU * 10);
        assert_eq!(
            host.send(0, 0, DeliveryMethod::ReliableOrdered, &vec![0; MTU]),
            Err(SendError::ReliableQueueFull)
        );
        assert_eq!(host.reliable_bytes(), 0);
        assert_eq!(host.peer_reliable_bytes(0), Some(0));
        assert_eq!(host.peer_state(0), Some(ConnectionState::ShutdownRequested));
        assert!(matches!(
            host.poll_event(),
            Some(Event::Disconnected {
                reason: DisconnectReason::ReliableQueueOverflow,
                ..
            })
        ));
    }

    #[test]
    fn admitted_fragments_are_charged_until_each_ack() {
        let mut host = host(MTU * 4, MTU * 4);
        host.send(0, 0, DeliveryMethod::ReliableOrdered, &vec![0; MTU])
            .unwrap();
        let overhead = 2 * (CHANNELED_HEADER_SIZE + FRAGMENT_HEADER_SIZE);
        assert_eq!(host.reliable_bytes(), MTU + overhead);
        let now = Instant::now();
        host.update(now);
        let mut ack = Packet::new(Property::Ack, (crate::packet::WINDOW_SIZE - 1) / 8 + 2);
        ack.set_channel_id(DeliveryMethod::ReliableOrdered as u8);
        ack.0[4] = 1;
        host.process_packet(0, ack.clone(), now);
        assert_eq!(host.reliable_bytes(), overhead);
        ack.0[4] = 3;
        host.process_packet(0, ack, now);
        assert_eq!(host.reliable_bytes(), 0);
    }

    #[test]
    fn removing_peer_releases_queued_bytes() {
        let mut host = host(100, 100);
        host.send(0, 0, DeliveryMethod::ReliableOrdered, b"abc")
            .unwrap();
        host.remove_peer(0);
        assert_eq!(host.reliable_bytes(), 0);
    }

    #[test]
    fn global_limit_and_shutdown_release_accounting() {
        let mut host = host(100, 12);
        assert_eq!(
            host.send(0, 0, DeliveryMethod::ReliableOrdered, b"abc"),
            Ok(())
        );
        assert_eq!(host.reliable_bytes(), 7);
        assert_eq!(
            host.send(1, 0, DeliveryMethod::ReliableOrdered, b"ab"),
            Err(SendError::ReliableQueueFull)
        );
        assert_eq!(host.reliable_bytes(), 7);
        host.disconnect(0, &[]);
        assert_eq!(host.reliable_bytes(), 0);
        host.remove_peer(0);
        assert_eq!(host.reliable_bytes(), 0);
    }

    #[test]
    fn merged_pending_bytes_release_once_on_ack() {
        let mut host = host(100, 100);
        host.send(0, 0, DeliveryMethod::ReliableOrdered, b"abc")
            .unwrap();
        host.send(0, 0, DeliveryMethod::ReliableOrdered, b"de")
            .unwrap();
        assert_eq!(host.reliable_bytes(), 13);
        let now = Instant::now();
        host.update(now);
        assert_eq!(host.reliable_bytes(), 13);
        assert_eq!(host.reliable_activity(), (0, 0));
        let mut ack = Packet::new(Property::Ack, (crate::packet::WINDOW_SIZE - 1) / 8 + 2);
        ack.set_channel_id(DeliveryMethod::ReliableOrdered as u8);
        ack.0[4] = 1;
        host.process_packet(0, ack.clone(), now);
        assert_eq!(host.reliable_bytes(), 0);
        assert_eq!(host.reliable_activity(), (1, 0));
        host.process_packet(0, ack, now);
        assert_eq!(host.reliable_bytes(), 0);
        assert_eq!(host.reliable_activity(), (1, 0));
    }

    #[test]
    fn reliable_sequenced_replaces_pending_and_ack_releases() {
        let mut host = host(100, 100);
        let now = Instant::now();
        host.send(0, 0, DeliveryMethod::ReliableSequenced, b"abc")
            .unwrap();
        host.update(now);
        assert_eq!(host.reliable_bytes(), 7);
        host.send(0, 0, DeliveryMethod::ReliableSequenced, b"d")
            .unwrap();
        host.update(now);
        assert_eq!(host.reliable_bytes(), 5);
        let mut ack = Packet::new(Property::Ack, 0);
        ack.set_channel_id(DeliveryMethod::ReliableSequenced as u8);
        ack.set_sequence(2);
        host.process_packet(0, ack, now);
        assert_eq!(host.reliable_bytes(), 0);
    }
}
