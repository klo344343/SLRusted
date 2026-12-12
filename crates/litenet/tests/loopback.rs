//! Two hosts over a simulated lossy network with virtual time.

use std::collections::{BTreeSet, VecDeque};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use litenet::{Config, ConnectionState, DeliveryMethod, DisconnectReason, Event, Host, PeerId};
use proptest::prelude::*;
use proptest::test_runner::{Config as ProptestConfig, RngSeed};

/// Tiny deterministic PRNG (xorshift) for the network simulation.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

struct Net {
    start: Instant,
    now_ms: u64,
    client: Host,
    server: Host,
    client_addr: SocketAddr,
    server_addr: SocketAddr,
    /// In flight: (deliver at ms, to server?, from, bytes)
    wire: Vec<(u64, bool, SocketAddr, Vec<u8>)>,
    rng: Rng,
    loss: u64,
    client_events: VecDeque<Event>,
    server_events: VecDeque<Event>,
}

impl Net {
    fn new(loss: u64, seed: u64) -> Self {
        Self {
            start: Instant::now(),
            now_ms: 0,
            client: Host::new(Config::default()),
            server: Host::new(Config::default()),
            client_addr: "10.0.0.2:50000".parse().unwrap(),
            server_addr: "10.0.0.1:7777".parse().unwrap(),
            wire: Vec::new(),
            rng: Rng(seed),
            loss,
            client_events: VecDeque::new(),
            server_events: VecDeque::new(),
        }
    }

    fn now(&self) -> Instant {
        self.start + Duration::from_millis(self.now_ms)
    }

    /// Advances virtual time by `ms` in 5 ms steps (SCP:SL's UpdateTime).
    fn run(&mut self, ms: u64) {
        let end = self.now_ms + ms;
        while self.now_ms < end {
            self.now_ms += 5;
            let now = self.now();
            self.client.update(now);
            self.server.update(now);
            while let Some((to, data)) = self.client.poll_transmit() {
                assert_eq!(to, self.server_addr);
                self.send(true, self.client_addr, data);
            }
            while let Some((to, data)) = self.server.poll_transmit() {
                assert_eq!(to, self.client_addr);
                self.send(false, self.server_addr, data);
            }
            let due: Vec<_> = {
                let (due, rest): (Vec<_>, Vec<_>) =
                    self.wire.drain(..).partition(|w| w.0 <= self.now_ms);
                self.wire = rest;
                due
            };
            for (_, to_server, from, data) in due {
                if to_server {
                    self.server.receive(from, &data, now);
                } else {
                    self.client.receive(from, &data, now);
                }
            }
            while let Some(e) = self.client.poll_event() {
                self.client_events.push_back(e);
            }
            while let Some(e) = self.server.poll_event() {
                if let Event::ConnectionRequest { addr, data, .. } = &e {
                    match data.as_slice() {
                        b"accept" => {
                            self.server.accept(*addr);
                        }
                        b"reject" => self.server.reject(*addr, b"go away", false),
                        b"force" => self.server.reject(*addr, b"forced", true),
                        _ => {}
                    }
                }
                self.server_events.push_back(e);
            }
        }
    }

    fn send(&mut self, to_server: bool, from: SocketAddr, data: Vec<u8>) {
        if self.rng.chance(self.loss) {
            return;
        }
        let delay = 10 + self.rng.next() % 40; // jitter reorders packets
        if self.rng.chance(self.loss / 2) {
            self.wire
                .push((self.now_ms + delay + 7, to_server, from, data.clone())); // duplicate
        }
        self.wire.push((self.now_ms + delay, to_server, from, data));
    }

    fn connect(&mut self, data: &[u8]) -> PeerId {
        self.client
            .connect(self.server_addr, data)
            .expect("connect")
    }
}

fn received(events: &VecDeque<Event>, channel: u8, delivery: DeliveryMethod) -> Vec<Vec<u8>> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Receive {
                channel: c,
                delivery: d,
                data,
                ..
            } if *c == channel && *d == delivery => Some(data.clone()),
            _ => None,
        })
        .collect()
}

fn message(i: u32, len: usize) -> Vec<u8> {
    let mut m = i.to_le_bytes().to_vec();
    m.extend((0..len).map(|k| (k as u32 ^ i) as u8));
    m
}

fn fragmented_property_config() -> ProptestConfig {
    let mut config = ProptestConfig::default();
    if std::env::var_os("PROPTEST_CASES").is_none() {
        config.cases = 64;
    }
    if std::env::var_os("PROPTEST_RNG_SEED").is_none() {
        config.rng_seed = RngSeed::Fixed(0x534c_4652_4147_4d54);
    }
    config
}

proptest! {
    #![proptest_config(fragmented_property_config())]

    #[test]
    fn fragmented_messages_survive_loss_reorder_and_duplicates(
        seed in 1u64..=u64::MAX,
        loss in 0u64..=25,
        channel in 0u8..Config::default().channels,
        ordered in any::<bool>(),
        client_to_server in any::<bool>(),
        payload in proptest::collection::vec(any::<u8>(), (litenet::packet::MTU + 1)..(32 * 1024 + 1)),
    ) {
        // Establish a real transport peer before impairing the simulated wire.
        let mut net = Net::new(0, seed);
        let peer = net.connect(b"accept");
        net.run(1000);
        prop_assert_eq!(net.client.peer_state(peer), Some(ConnectionState::Connected));
        let server_peer = net.server_events.iter().find_map(|event| match event {
            Event::Connected { peer, .. } => Some(*peer),
            _ => None,
        }).expect("server accepted connection");
        let delivery = if ordered { DeliveryMethod::ReliableOrdered } else { DeliveryMethod::ReliableUnordered };
        let mut second = payload.clone();
        second.push(1);
        let mut first = payload;
        first.push(0);
        if client_to_server {
            net.client.send(peer, channel, delivery, &first).unwrap();
            net.client.send(peer, channel, delivery, &second).unwrap();
        } else {
            net.server.send(server_peer, channel, delivery, &first).unwrap();
            net.server.send(server_peer, channel, delivery, &second).unwrap();
        }
        net.loss = loss;
        net.run(4000);
        // A recovery window makes the result deterministic even after losses near the end.
        net.loss = 0;
        net.run(3000);
        let events = if client_to_server { &net.server_events } else { &net.client_events };
        let mut got = received(events, channel, delivery);
        let mut expected = vec![first, second];
        if !ordered {
            got.sort();
            expected.sort();
        }
        prop_assert!(got == expected, "seed {seed}, loss {loss}%, channel {channel}, ordered {ordered}, client_to_server {client_to_server}");
    }
}

#[test]
fn delivery_guarantees_under_loss() {
    for seed in [1u64, 7, 42, 1337] {
        let mut net = Net::new(20, seed);
        let peer = net.connect(b"accept");
        net.run(3000);
        assert_eq!(
            net.client.peer_state(peer),
            Some(ConnectionState::Connected),
            "seed {seed}: connected"
        );
        let server_peer = net
            .server_events
            .iter()
            .find_map(|e| {
                if let Event::Connected { peer, .. } = e {
                    Some(*peer)
                } else {
                    None
                }
            })
            .expect("server saw the connection");

        let n = 300u32;
        for i in 0..n {
            let small = message(i, (i % 50) as usize);
            net.client
                .send(peer, 0, DeliveryMethod::ReliableOrdered, &small)
                .unwrap();
            net.client
                .send(peer, 4, DeliveryMethod::ReliableUnordered, &small)
                .unwrap();
            net.client
                .send(peer, 2, DeliveryMethod::Sequenced, &small)
                .unwrap();
            net.client
                .send(peer, 3, DeliveryMethod::ReliableSequenced, &small)
                .unwrap();
            net.client
                .send(peer, 1, DeliveryMethod::Unreliable, &small)
                .unwrap();
            if i % 30 == 0 {
                // Fragmented: several MTUs.
                net.client
                    .send(
                        peer,
                        5,
                        DeliveryMethod::ReliableOrdered,
                        &message(i, 5000 + i as usize * 50),
                    )
                    .unwrap();
            }
            net.run(5);
        }
        net.server
            .send(
                server_peer,
                0,
                DeliveryMethod::ReliableOrdered,
                &message(9999, 20000),
            )
            .unwrap();
        net.run(15_000);

        let ordered = received(&net.server_events, 0, DeliveryMethod::ReliableOrdered);
        assert_eq!(
            ordered,
            (0..n)
                .map(|i| message(i, (i % 50) as usize))
                .collect::<Vec<_>>(),
            "seed {seed}: reliable ordered"
        );

        let big = received(&net.server_events, 5, DeliveryMethod::ReliableOrdered);
        let expected_big: Vec<_> = (0..n)
            .filter(|i| i % 30 == 0)
            .map(|i| message(i, 5000 + i as usize * 50))
            .collect();
        assert_eq!(
            big, expected_big,
            "seed {seed}: fragmented reliable ordered"
        );

        let unordered: BTreeSet<_> =
            received(&net.server_events, 4, DeliveryMethod::ReliableUnordered)
                .into_iter()
                .collect();
        assert_eq!(
            unordered.len(),
            n as usize,
            "seed {seed}: reliable unordered complete"
        );

        for (channel, delivery) in [
            (2, DeliveryMethod::Sequenced),
            (3, DeliveryMethod::ReliableSequenced),
        ] {
            let ids: Vec<u32> = received(&net.server_events, channel, delivery)
                .iter()
                .map(|m| u32::from_le_bytes(m[..4].try_into().unwrap()))
                .collect();
            assert!(
                ids.windows(2).all(|w| w[0] < w[1]),
                "seed {seed}: {delivery:?} strictly increasing"
            );
            if delivery == DeliveryMethod::ReliableSequenced {
                assert_eq!(
                    ids.last(),
                    Some(&(n - 1)),
                    "seed {seed}: reliable sequenced delivers the latest"
                );
            }
        }
        let unreliable = received(&net.server_events, 0, DeliveryMethod::Unreliable).len();
        assert!(
            unreliable > 0 && unreliable <= n as usize,
            "seed {seed}: unreliable got {unreliable}"
        );

        let back = received(&net.client_events, 0, DeliveryMethod::ReliableOrdered);
        assert_eq!(
            back,
            vec![message(9999, 20000)],
            "seed {seed}: server to client fragmented"
        );

        // Graceful disconnect: the server learns why, with the payload.
        net.client.disconnect(peer, b"bye");
        net.run(5000);
        assert!(
            net.server_events.iter().any(|e| matches!(e, Event::Disconnected { reason: DisconnectReason::RemoteConnectionClose, data, .. } if data == b"bye")),
            "seed {seed}: server saw the disconnect"
        );
    }
}

#[test]
fn rejections_carry_their_data() {
    for (request, expected) in [
        (&b"reject"[..], &b"go away"[..]),
        (&b"force"[..], &b"forced"[..]),
    ] {
        // Lossless network: a forced rejection is a single datagram.
        let mut net = Net::new(0, 3);
        let peer = net.connect(request);
        net.run(2000);
        let event = net
            .client_events
            .iter()
            .find(|e| matches!(e, Event::Disconnected { .. }));
        assert_eq!(
            event,
            Some(&Event::Disconnected {
                peer,
                reason: DisconnectReason::ConnectionRejected,
                data: expected.to_vec()
            }),
            "{}",
            String::from_utf8_lossy(request)
        );
    }
}

#[test]
fn silent_peer_times_out() {
    let mut net = Net::new(0, 5);
    let peer = net.connect(b"accept");
    net.run(1000);
    assert_eq!(
        net.client.peer_state(peer),
        Some(ConnectionState::Connected)
    );
    net.loss = 100; // the network goes dark
    net.run(6000);
    assert!(net.client_events.iter().any(|e| matches!(
        e,
        Event::Disconnected {
            reason: DisconnectReason::Timeout,
            ..
        }
    )));
    assert!(net.server_events.iter().any(|e| matches!(
        e,
        Event::Disconnected {
            reason: DisconnectReason::Timeout,
            ..
        }
    )));
}

#[test]
fn unanswered_connect_fails_after_all_attempts() {
    let mut net = Net::new(100, 9);
    net.connect(b"accept");
    net.run(1200 * 24);
    assert!(net.client_events.iter().any(|e| matches!(
        e,
        Event::Disconnected {
            reason: DisconnectReason::ConnectionFailed,
            ..
        }
    )));
}
