//! Deterministic virtual-time regression for a capped receive loop. The cap lives in the
//! datagram-delivery layer (where `UdpHost::poll` applies it); the `Host` state machine stays
//! sans-IO, so reliable ordering, ACKs, retransmission and fragmentation can be exercised
//! without real socket timing.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use litenet::packet::{Packet, Property};
use litenet::{Config, DeliveryMethod, Event, Host, Limits, PeerId};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

struct Net {
    start: Instant,
    now_ms: u64,
    client: Host,
    server: Host,
    client_addr: SocketAddr,
    server_addr: SocketAddr,
    wire: VecDeque<(u64, bool, SocketAddr, Vec<u8>)>,
    rng: Rng,
    client_events: VecDeque<Event>,
    server_events: VecDeque<Event>,
    server_cap: usize,
    deferred: usize,
    acks_to_client: usize,
    client_data_sent: usize,
    fragments_sent: usize,
    drop_one_client_datagram: bool,
}

impl Net {
    fn new(server_cap: usize) -> Self {
        Self {
            start: Instant::now(),
            now_ms: 0,
            client: Host::new(Config::default()),
            server: Host::new(Config {
                limits: Limits {
                    max_receive_per_poll: server_cap,
                    ..Limits::default()
                },
                ..Config::default()
            }),
            client_addr: "10.0.0.2:50000".parse().unwrap(),
            server_addr: "10.0.0.1:7777".parse().unwrap(),
            wire: VecDeque::new(),
            rng: Rng(0x5A_17_ED),
            client_events: VecDeque::new(),
            server_events: VecDeque::new(),
            server_cap,
            deferred: 0,
            acks_to_client: 0,
            client_data_sent: 0,
            fragments_sent: 0,
            drop_one_client_datagram: false,
        }
    }

    fn now(&self) -> Instant {
        self.start + Duration::from_millis(self.now_ms)
    }

    fn enqueue(&mut self, to_server: bool, from: SocketAddr, data: Vec<u8>) {
        let packet = Packet(data.clone());
        let reliable = matches!(
            packet.property(),
            Some(Property::Channeled | Property::ReliableMerged)
        );
        if to_server && reliable {
            self.client_data_sent += 1;
            if packet.is_fragmented() {
                self.fragments_sent += 1;
            }
            if self.drop_one_client_datagram {
                self.drop_one_client_datagram = false;
                return;
            }
        }
        let delay = 10 + self.rng.next() % 30;
        self.wire
            .push_back((self.now_ms + delay, to_server, from, data));
    }

    fn deliver(&mut self, to_server: bool, from: SocketAddr, data: Vec<u8>, now: Instant) {
        if !to_server && Packet(data.clone()).property() == Some(Property::Ack) {
            self.acks_to_client += 1;
        }
        let (host, events) = if to_server {
            (&mut self.server, &mut self.server_events)
        } else {
            (&mut self.client, &mut self.client_events)
        };
        host.receive(from, &data, now);
        while let Some(event) = host.poll_event() {
            if let Event::ConnectionRequest { addr, .. } = &event {
                host.accept(*addr);
            }
            events.push_back(event);
        }
    }

    /// Advances virtual time in 5 ms steps and delivers at most `server_cap` datagrams to the
    /// server per step, holding the remainder for the next poll.
    fn run(&mut self, ms: u64) {
        let end = self.now_ms + ms;
        while self.now_ms < end {
            self.now_ms += 5;
            let now = self.now();
            self.client.update(now);
            self.server.update(now);
            while let Some((to, data)) = self.client.poll_transmit() {
                assert_eq!(to, self.server_addr);
                self.enqueue(true, self.client_addr, data);
            }
            while let Some((to, data)) = self.server.poll_transmit() {
                assert_eq!(to, self.client_addr);
                self.enqueue(false, self.server_addr, data);
            }
            let (due, rest): (Vec<_>, Vec<_>) =
                self.wire.drain(..).partition(|w| w.0 <= self.now_ms);
            self.wire.extend(rest);
            let mut held = 0usize;
            let mut overflow = Vec::new();
            for (_, to_server, from, data) in due {
                if to_server && self.server_cap != 0 && held >= self.server_cap {
                    self.deferred += 1;
                    overflow.push((self.now_ms, to_server, from, data));
                    held += 1;
                    continue;
                }
                if to_server {
                    held += 1;
                }
                self.deliver(to_server, from, data, now);
            }
            for item in overflow.into_iter().rev() {
                self.wire.push_front(item);
            }
        }
    }

    fn connect(&mut self) -> PeerId {
        let peer = self.client.connect(self.server_addr, b"hi").unwrap();
        self.run(500);
        assert_eq!(
            self.client.peer_state(peer),
            Some(litenet::ConnectionState::Connected)
        );
        peer
    }
}

fn received(events: &VecDeque<Event>, channel: u8) -> Vec<Vec<u8>> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Receive {
                channel: c,
                delivery: DeliveryMethod::ReliableOrdered,
                data,
                ..
            } if *c == channel => Some(data.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn capped_poll_preserves_reliable_order_acks_retransmission_and_fragments() {
    let cap = 2;
    let mut net = Net::new(cap);
    let peer = net.connect();

    // A burst larger than the cap is deferred, not lost: every small reliable message arrives
    // in sent order even though only `cap` datagrams enter the host per virtual poll.
    // Larger than the reliable-merge threshold but below MTU: one datagram per message, so the
    // burst really needs several capped polls.
    let burst: Vec<Vec<u8>> = (0..8u8).map(|i| vec![i; 512]).collect();
    for message in &burst {
        net.client
            .send(peer, 0, DeliveryMethod::ReliableOrdered, message)
            .unwrap();
    }
    net.run(1000);
    assert!(
        net.deferred > 0,
        "the burst must actually exercise the receive cap"
    );
    assert_eq!(received(&net.server_events, 0), burst);
    assert!(
        net.acks_to_client > 0,
        "ACK datagrams still reach the sender under the server backlog"
    );

    // Drop exactly one reliable datagram; the unacknowledged packet must be retransmitted.
    let data_sent = net.client_data_sent;
    net.drop_one_client_datagram = true;
    let marker = b"retransmitted".to_vec();
    net.client
        .send(peer, 1, DeliveryMethod::ReliableOrdered, &marker)
        .unwrap();
    net.run(2000);
    assert!(
        net.client_data_sent > data_sent + 1,
        "missing datagram retried"
    );
    assert_eq!(received(&net.server_events, 1), vec![marker]);

    // Fragmented reliable traffic also survives a sustained backlog.
    let fragments_sent = net.fragments_sent;
    let payload = vec![0xC7u8; 80 * 1024];
    net.client
        .send(peer, 2, DeliveryMethod::ReliableOrdered, &payload)
        .unwrap();
    net.run(4000);
    assert!(
        net.fragments_sent > fragments_sent + 1,
        "large message was fragmented"
    );
    assert_eq!(received(&net.server_events, 2), vec![payload]);
}
