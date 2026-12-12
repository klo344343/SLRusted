//! A LiteNetLib client speaking Mirror to the server over UDP on loopback.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use litenet::{Config, DeliveryMethod, Event, UdpHost};
use mirror_proto::{Batcher, Message, unbatch};
#[cfg(not(feature = "network-thread-experiment"))]
use sl_net::driver::NetDriver;
use sl_net::driver::{NetHandler, RequestAnswer};
use sl_net::server::RELIABLE;
#[cfg(feature = "network-thread-experiment")]
use sl_net::thread_transport::ThreadNetDriver as NetDriver;
use sl_net::{ServerConfig, ServerEvent};

struct AcceptAll;

impl NetHandler for AcceptAll {
    fn connection_request(&mut self, _: SocketAddr, data: &[u8], _: usize) -> RequestAnswer {
        if data == b"let me in" {
            RequestAnswer::Accept
        } else {
            RequestAnswer::Reject {
                data: vec![1],
                force: true,
            }
        }
    }
}

fn messages(data: &[u8]) -> Vec<Message> {
    unbatch(data)
        .unwrap()
        .1
        .into_iter()
        .map(|m| Message::decode(m).unwrap().unwrap())
        .collect()
}

#[test]
fn client_reaches_ready_and_gets_time_snapshots() {
    let any: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let mut server = NetDriver::bind(any, Config::default(), ServerConfig::default()).unwrap();
    let server_addr = server.local_addr().unwrap();
    let mut client = UdpHost::bind(any, Config::default()).unwrap();
    let peer = client.host.connect(server_addr, b"let me in").unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    let (mut got_scene, mut sent_ready, mut snapshots) = (false, false, 0);
    let mut server_events = Vec::new();
    while Instant::now() < deadline && snapshots < 3 {
        server.poll(&mut AcceptAll).unwrap();
        while let Some(e) = server.mirror.poll_event() {
            server_events.push(e);
        }
        client.poll().unwrap();
        while let Some(event) = client.host.poll_event() {
            if let Event::Receive { data, .. } = event {
                for m in messages(&data) {
                    match m {
                        Message::Scene { scene_name, .. } => {
                            assert_eq!(scene_name.as_deref(), Some("Facility"));
                            got_scene = true;
                        }
                        Message::TimeSnapshot => snapshots += 1,
                        _ => {}
                    }
                }
            }
        }
        if got_scene && !sent_ready {
            let mut b = Batcher::new(usize::MAX);
            b.add_message(&Message::Ready.encode(), 0.0);
            b.add_message(&Message::AddPlayer.encode(), 0.0);
            client
                .host
                .send(
                    peer,
                    0,
                    DeliveryMethod::ReliableOrdered,
                    &b.take_batch().unwrap(),
                )
                .unwrap();
            sent_ready = true;
        }
        client.flush().unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(got_scene, "no SceneMessage");
    assert_eq!(snapshots, 3, "time snapshots after Ready");
    assert_eq!(
        server_events,
        vec![
            ServerEvent::Connected(1),
            ServerEvent::Ready(1),
            ServerEvent::AddPlayer(1)
        ]
    );
    assert!(server.mirror.is_ready(1));
}

#[test]
fn cancelled_connection_is_disconnected_before_mirror_scene() {
    use sl_plugin_api::{Cancellable, ConnectionOpening};

    let any: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let mut server = NetDriver::bind(any, Config::default(), ServerConfig::default()).unwrap();
    server
        .mirror
        .plugin_events()
        .subscribe::<ConnectionOpening>(|event| event.cancel())
        .unwrap();
    let server_addr = server.local_addr().unwrap();
    let mut client = UdpHost::bind(any, Config::default()).unwrap();
    client.host.connect(server_addr, b"let me in").unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut disconnected = false;
    let mut mirror_events = Vec::new();
    let mut received_scene = false;
    while Instant::now() < deadline && !disconnected {
        server.poll(&mut AcceptAll).unwrap();
        while let Some(event) = server.mirror.poll_event() {
            mirror_events.push(event);
        }
        client.poll().unwrap();
        while let Some(event) = client.host.poll_event() {
            match event {
                Event::Disconnected { .. } => disconnected = true,
                Event::Receive { data, .. } => {
                    received_scene |= messages(&data)
                        .iter()
                        .any(|message| matches!(message, Message::Scene { .. }));
                }
                _ => {}
            }
        }
        client.flush().unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(disconnected, "cancelled peer was not disconnected");
    assert!(!received_scene, "cancelled peer received a Mirror scene");
    assert!(
        mirror_events.is_empty(),
        "cancelled peer entered the game event queue"
    );
    assert_eq!(server.mirror.connections().count(), 0);
}

// Each client owns a separate socket and LiteNet host. This exercises the real UDP
// transport and Mirror batching, but does not emulate gameplay or the Unity client.
fn check_udp_clients_receive_ordered_reliable_messages(client_count: usize) {
    const MESSAGES: usize = 16;
    let any: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let mut server = NetDriver::bind(any, Config::default(), ServerConfig::default()).unwrap();
    let server_addr = server.local_addr().unwrap();
    let mut clients: Vec<_> = (0..client_count)
        .map(|_| {
            let mut client = UdpHost::bind(any, Config::default()).unwrap();
            let peer = client.host.connect(server_addr, b"let me in").unwrap();
            (client, peer, false, Vec::new())
        })
        .collect();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut sent = false;
    while Instant::now() < deadline {
        server.poll(&mut AcceptAll).unwrap();
        while server.mirror.poll_event().is_some() {}
        for (client, peer, ready, received) in &mut clients {
            client.poll().unwrap();
            while let Some(event) = client.host.poll_event() {
                if let Event::Receive { data, .. } = event {
                    for message in messages(&data) {
                        match message {
                            Message::Scene { .. } if !*ready => {
                                let mut batch = Batcher::new(usize::MAX);
                                batch.add_message(&Message::Ready.encode(), 0.0);
                                client
                                    .host
                                    .send(
                                        *peer,
                                        RELIABLE,
                                        DeliveryMethod::ReliableOrdered,
                                        &batch.take_batch().unwrap(),
                                    )
                                    .unwrap();
                                *ready = true;
                            }
                            Message::Ping { local_time } if local_time < 0.0 => {
                                received.push(local_time);
                            }
                            _ => {}
                        }
                    }
                }
            }
            client.flush().unwrap();
        }
        if !sent
            && server.mirror.connections().count() == client_count
            && server
                .mirror
                .connections()
                .all(|id| server.mirror.is_ready(id))
        {
            let ids: Vec<_> = server.mirror.connections().collect();
            for id in ids {
                for sequence in 1..=MESSAGES {
                    assert!(server.mirror.send(
                        id,
                        &Message::Ping {
                            local_time: -(sequence as f64)
                        },
                        RELIABLE,
                        0.0
                    ));
                }
            }
            sent = true;
        }
        if sent
            && clients
                .iter()
                .all(|(_, _, _, received)| received.len() == MESSAGES)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let expected: Vec<_> = (1..=MESSAGES).map(|i| -(i as f64)).collect();
    assert!(sent, "clients did not all become ready");
    for (_, _, _, received) in clients {
        assert_eq!(received, expected);
    }
}

#[test]
fn many_udp_clients_receive_ordered_reliable_messages() {
    check_udp_clients_receive_ordered_reliable_messages(20);
}

/// Opt-in local UDP stress smoke, not an official-client or gameplay benchmark.
#[test]
#[ignore = "manual UDP connection-count stress test"]
fn udp_connection_count_stress() {
    for count in [1, 20, 50, 64, 100, 200] {
        check_udp_clients_receive_ordered_reliable_messages(count);
    }
}

#[test]
fn untransportable_reliable_batch_disconnects_only_its_peer() {
    let any: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let transport = Config {
        max_fragments: 1,
        ..Config::default()
    };
    let mut server = NetDriver::bind(any, transport, ServerConfig::default()).unwrap();
    let mut clients: Vec<_> = (0..2)
        .map(|_| {
            let mut client = UdpHost::bind(any, Config::default()).unwrap();
            client
                .host
                .connect(server.local_addr().unwrap(), b"let me in")
                .unwrap();
            client
        })
        .collect();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut target = None;
    let mut disconnected = Vec::new();
    while Instant::now() < deadline && disconnected.is_empty() {
        server.poll(&mut AcceptAll).unwrap();
        while let Some(event) = server.mirror.poll_event() {
            if let ServerEvent::Disconnected(conn) = event {
                disconnected.push(conn);
            }
        }
        for client in &mut clients {
            client.poll().unwrap();
            while client.host.poll_event().is_some() {}
            client.flush().unwrap();
        }
        if target.is_none() && server.mirror.connections().count() == 2 {
            let conn = server.mirror.connections().next().unwrap();
            let message = vec![0; litenet::packet::MTU * 2];
            assert!(server.mirror.send_packed(conn, &message, RELIABLE, 0.0));
            target = Some(conn);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let target = target.expect("connections were not established");
    assert_eq!(
        disconnected,
        vec![target],
        "a reliable batch was silently lost or another peer was disconnected"
    );
    assert_eq!(server.mirror.connections().count(), 1);
}
