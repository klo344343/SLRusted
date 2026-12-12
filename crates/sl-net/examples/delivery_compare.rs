//! Local deterministic reliable-delivery comparison; never connects outside loopback.
use litenet::{Config, DeliveryMethod, Event, UdpHost};
use sl_net::{
    driver::RequestAnswer,
    thread_transport::{Limits, PeerKey, ThreadTransport, TransportCommand, TransportEvent},
};
use std::{
    collections::HashMap,
    net::SocketAddr,
    time::{Duration, Instant},
};

const PAYLOAD: usize = 80;
struct Client {
    udp: UdpHost,
    peer: litenet::PeerId,
    received: usize,
}
enum Server {
    Sequential(Box<UdpHost>),
    Threaded(ThreadTransport),
}
impl Server {
    fn addr(&self) -> SocketAddr {
        match self {
            Self::Sequential(s) => s.local_addr().unwrap(),
            Self::Threaded(s) => s.local_addr(),
        }
    }
    fn poll(&mut self, peers: &mut HashMap<SocketAddr, PeerKey>) {
        match self {
            Self::Sequential(s) => {
                s.poll().unwrap();
                while let Some(e) = s.host.poll_event() {
                    match e {
                        Event::ConnectionRequest { addr, .. } => {
                            s.host.accept(addr);
                        }
                        Event::Connected { peer, addr } => {
                            peers.insert(
                                addr,
                                PeerKey {
                                    peer,
                                    generation: 0,
                                },
                            );
                        }
                        Event::Disconnected { peer, .. } => peers.retain(|_, key| key.peer != peer),
                        _ => {}
                    }
                }
            }
            Self::Threaded(s) => {
                while let Some(e) = s.poll_event().unwrap() {
                    match e {
                        TransportEvent::Request { token, addr, .. } => s
                            .submit(TransportCommand::Decision {
                                token,
                                addr,
                                answer: RequestAnswer::Accept,
                            })
                            .unwrap(),
                        TransportEvent::Connected { key, addr } => {
                            peers.insert(addr, key);
                        }
                        TransportEvent::Disconnected { key } => {
                            peers.retain(|_, current| *current != key)
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    fn send(&mut self, key: PeerKey, data: Vec<u8>) {
        match self {
            Self::Sequential(s) => s
                .host
                .send(key.peer, 0, DeliveryMethod::ReliableOrdered, &data)
                .unwrap(),
            Self::Threaded(s) => s
                .submit(TransportCommand::Send {
                    key,
                    channel: 0,
                    delivery: DeliveryMethod::ReliableOrdered,
                    data,
                })
                .unwrap(),
        }
    }
    fn backlog(&self) -> usize {
        match self {
            Self::Sequential(s) => s.host.reliable_bytes(),
            Self::Threaded(s) => {
                let stats = s.stats();
                stats.command_bytes
                    + stats.in_flight_command_bytes
                    + s.transport_snapshot().reliable_bytes
            }
        }
    }
}
fn main() {
    let args: Vec<_> = std::env::args().collect();
    let n: usize = args
        .get(2)
        .and_then(|v| v.parse().ok())
        .expect("usage: delivery_compare sequential|threaded client_count");
    assert!((1..=200).contains(&n));
    let messages: usize = args.get(3).and_then(|v| v.parse().ok()).unwrap_or(32);
    assert!((1..=10_000).contains(&messages));
    let any: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let mut server = match args[1].as_str() {
        "sequential" => {
            Server::Sequential(Box::new(UdpHost::bind(any, Config::default()).unwrap()))
        }
        "threaded" => Server::Threaded(
            ThreadTransport::bind(any, Config::default(), Limits::default()).unwrap(),
        ),
        _ => panic!("unknown mode"),
    };
    let mut clients: Vec<Client> = (0..n)
        .map(|_| {
            let mut udp = UdpHost::bind(any, Config::default()).unwrap();
            let peer = udp.host.connect(server.addr(), b"benchmark").unwrap();
            Client {
                udp,
                peer,
                received: 0,
            }
        })
        .collect();
    let addresses: HashMap<SocketAddr, usize> = clients
        .iter()
        .enumerate()
        .map(|(i, c)| (c.udp.local_addr().unwrap(), i))
        .collect();
    let mut peers = HashMap::<SocketAddr, PeerKey>::new();
    let until = Instant::now() + Duration::from_secs(30);
    while peers.len() < n {
        server.poll(&mut peers);
        for c in &mut clients {
            c.udp.poll().unwrap();
            while c.udp.host.poll_event().is_some() {}
        }
        assert!(
            Instant::now() < until,
            "connection timeout: {}",
            peers.len()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let start = Instant::now();
    // At most one message per recipient is outstanding; keep memory independent of duration.
    let mut stamps = vec![None; n];
    // Microsecond buckets, with a final >= 1 second overflow bucket.
    let mut latency = vec![0u64; 1_000_001];
    let mut sent = 0;
    let mut received = 0;
    let mut previous = 0;
    for sequence in 0..messages {
        for (addr, key) in &peers {
            let i = addresses[addr];
            let mut data = vec![0xa5; PAYLOAD];
            data[..8].copy_from_slice(&(sequence as u64).to_le_bytes());
            data[8..16].copy_from_slice(&(i as u64).to_le_bytes());
            stamps[i] = Some(Instant::now());
            server.send(*key, data);
            sent += 1;
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        while received < (sequence + 1) * n {
            server.poll(&mut peers);
            for (i, c) in clients.iter_mut().enumerate() {
                c.udp.poll().unwrap();
                while let Some(e) = c.udp.host.poll_event() {
                    if let Event::Receive { data, .. } = e {
                        assert_eq!(data.len(), PAYLOAD);
                        let seq = u64::from_le_bytes(data[..8].try_into().unwrap()) as usize;
                        let recipient =
                            u64::from_le_bytes(data[8..16].try_into().unwrap()) as usize;
                        assert_eq!(recipient, i);
                        assert!(data[16..].iter().all(|v| *v == 0xa5));
                        assert_eq!(seq, c.received, "missing, duplicate or reordered message");
                        assert!(seq < messages);
                        let micros =
                            stamps[i].unwrap().elapsed().as_micros().min(1_000_000) as usize;
                        latency[micros] += 1;
                        c.received += 1;
                        received += 1;
                    }
                }
            }
            assert!(
                Instant::now() < deadline,
                "delivery timeout at {received}/{sent}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(received - previous, n);
        previous = received;
    }
    let percentile = |p: usize| {
        let rank = (received * p).div_ceil(100) as u64;
        let mut cumulative = 0;
        latency
            .iter()
            .position(|count| {
                cumulative += count;
                cumulative >= rank
            })
            .unwrap()
    };
    let delivery_elapsed = start.elapsed();
    let drain_start = Instant::now();
    while (server.backlog() > 0 || drain_start.elapsed() < Duration::from_millis(250))
        && drain_start.elapsed() < Duration::from_secs(3)
    {
        server.poll(&mut peers);
        for c in &mut clients {
            c.udp.poll().unwrap();
            while let Some(event) = c.udp.host.poll_event() {
                assert!(
                    !matches!(event, Event::Receive { .. }),
                    "duplicate after final message"
                );
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(server.backlog(), 0, "reliable backlog did not drain");
    println!(
        "mode={} clients={} sent={} received={} latency_us_p50={} p95={} p99={} elapsed_ms={} queue_bytes={} drain_ms={}",
        args[1],
        n,
        sent,
        received,
        percentile(50),
        percentile(95),
        percentile(99),
        delivery_elapsed.as_millis(),
        server.backlog(),
        drain_start.elapsed().as_millis()
    );
    if args.get(4).is_some_and(|arg| arg == "recovery") {
        for client in &mut clients {
            client.udp.host.disconnect(client.peer, &[]);
            client.udp.flush().unwrap();
        }
        let settle = Instant::now() + Duration::from_secs(2);
        while Instant::now() < settle {
            server.poll(&mut peers);
            for client in &mut clients {
                client.udp.poll().unwrap();
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(peers.is_empty(), "not all peer disconnects were observed");
        drop(clients);
        println!("clients_dropped=true queue_bytes={}", server.backlog());
        let settle = Instant::now() + Duration::from_secs(8);
        while Instant::now() < settle {
            server.poll(&mut peers);
            std::thread::sleep(Duration::from_millis(1));
        }
        println!("recovery_complete=true queue_bytes={}", server.backlog());
    }
}
