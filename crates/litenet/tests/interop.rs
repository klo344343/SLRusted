//! Interoperability with the game's own LiteNetLib, run through `tools/litenet-harness`
//! (build it with `SL_MANAGED` set; see `docs/local-reference-vectors.md`). Skipped when missing.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use litenet::{Config, DeliveryMethod, DisconnectReason, Event, UdpHost};

const COUNT: u32 = 200;
const FRAGMENT_EVERY: u32 = 25;
const LANES: [(u8, DeliveryMethod); 5] = [
    (0, DeliveryMethod::ReliableOrdered),
    (4, DeliveryMethod::ReliableUnordered),
    (2, DeliveryMethod::Sequenced),
    (3, DeliveryMethod::ReliableSequenced),
    (1, DeliveryMethod::Unreliable),
];

fn message(i: u32, len: usize) -> Vec<u8> {
    let mut m = i.to_le_bytes().to_vec();
    m.extend((0..len).map(|k| (k as u32 ^ i) as u8));
    m
}
fn small(i: u32) -> usize {
    (i % 50) as usize
}
fn large(i: u32) -> usize {
    6000 + i as usize * 40
}

struct Harness {
    child: Child,
    lines: Receiver<String>,
}

impl Harness {
    fn start(args: &[&str]) -> Option<Self> {
        let dll = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tools/litenet-harness/bin/Release/net8.0/litenet-harness.dll");
        if !dll.exists() {
            eprintln!("skipped: {} not built", dll.display());
            return None;
        }
        let mut child = Command::new("dotnet")
            .arg(dll)
            .args(args)
            .stdout(Stdio::piped())
            .spawn()
            .ok()?;
        let stdout = child.stdout.take()?;
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Some(Self { child, lines })
    }

    fn wait_line(&self, prefix: &str, timeout: Duration) -> Option<String> {
        let deadline = Instant::now() + timeout;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.lines.recv_timeout(left) {
                Ok(line) if line.starts_with(prefix) => return Some(line),
                Ok(_) => continue,
                Err(_) => return None,
            }
        }
        None
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn host() -> UdpHost {
    UdpHost::bind("127.0.0.1:0".parse().unwrap(), Config::default()).unwrap()
}

#[test]
fn rust_client_against_game_server() {
    let Some(server) = Harness::start(&["server"]) else {
        return;
    };
    let port: u16 = server
        .wait_line("port ", Duration::from_secs(30))
        .expect("harness port")[5..]
        .parse()
        .unwrap();
    let addr = format!("127.0.0.1:{port}").parse().unwrap();

    // Rejections first: both kinds deliver their payload.
    for (request, expected) in [("reject", "go away"), ("force", "forced")] {
        let mut client = host();
        client.host.connect(addr, request.as_bytes()).unwrap();
        let event = client
            .run_until(Duration::from_secs(10), Duration::from_millis(2), |_, e| {
                matches!(e, Event::Disconnected { .. }).then_some(e)
            })
            .unwrap();
        match event {
            Some(Event::Disconnected { reason, data, .. }) => {
                assert_eq!(reason, DisconnectReason::ConnectionRejected, "{request}");
                assert_eq!(data, expected.as_bytes(), "{request}");
            }
            other => panic!("{request}: no rejection, got {other:?}"),
        }
    }

    let mut client = host();
    let peer = client.host.connect(addr, b"accept").unwrap();
    let connected = client
        .run_until(Duration::from_secs(10), Duration::from_millis(2), |_, e| {
            matches!(e, Event::Connected { .. }).then_some(())
        })
        .unwrap();
    assert!(connected.is_some(), "game server accepted us");

    for i in 0..COUNT {
        for (channel, delivery) in LANES {
            client
                .host
                .send(peer, channel, delivery, &message(i, small(i)))
                .unwrap();
        }
        if i % FRAGMENT_EVERY == 0 {
            client
                .host
                .send(
                    peer,
                    5,
                    DeliveryMethod::ReliableOrdered,
                    &message(i, large(i)),
                )
                .unwrap();
        }
    }
    let mut got: Vec<(u8, DeliveryMethod, Vec<u8>)> = Vec::new();
    let complete = |got: &Vec<(u8, DeliveryMethod, Vec<u8>)>| {
        let n = |c: u8, d: DeliveryMethod| {
            got.iter()
                .filter(|(gc, gd, _)| *gc == c && *gd == d)
                .count()
        };
        n(0, DeliveryMethod::ReliableOrdered) == COUNT as usize
            && n(4, DeliveryMethod::ReliableUnordered) == COUNT as usize
            && n(5, DeliveryMethod::ReliableOrdered) == (COUNT / FRAGMENT_EVERY) as usize
    };
    client
        .run_until(Duration::from_secs(30), Duration::from_millis(2), |_, e| {
            if let Event::Receive {
                channel,
                delivery,
                data,
                ..
            } = e
            {
                got.push((channel, delivery, data));
            }
            complete(&got).then_some(())
        })
        .unwrap()
        .expect("all echoes arrived");

    let lane = |c: u8, d: DeliveryMethod| -> Vec<Vec<u8>> {
        got.iter()
            .filter(|(gc, gd, _)| *gc == c && *gd == d)
            .map(|g| g.2.clone())
            .collect()
    };
    assert_eq!(
        lane(0, DeliveryMethod::ReliableOrdered),
        (0..COUNT).map(|i| message(i, small(i))).collect::<Vec<_>>()
    );
    let unordered: BTreeSet<_> = lane(4, DeliveryMethod::ReliableUnordered)
        .into_iter()
        .collect();
    assert_eq!(unordered.len(), COUNT as usize);
    assert_eq!(
        lane(5, DeliveryMethod::ReliableOrdered),
        (0..COUNT)
            .filter(|i| i % FRAGMENT_EVERY == 0)
            .map(|i| message(i, large(i)))
            .collect::<Vec<_>>()
    );
    for (c, d) in [
        (2, DeliveryMethod::Sequenced),
        (3, DeliveryMethod::ReliableSequenced),
    ] {
        let ids: Vec<u32> = lane(c, d)
            .iter()
            .map(|m| u32::from_le_bytes(m[..4].try_into().unwrap()))
            .collect();
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "{d:?} order");
    }
    // Unreliable packets carry no channel number: they always arrive on channel 0.
    assert!(!lane(0, DeliveryMethod::Unreliable).is_empty());

    client.host.disconnect(peer, b"bye");
    for _ in 0..50 {
        client.poll().unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    let line = server
        .wait_line("disconnected", Duration::from_secs(10))
        .expect("server saw the disconnect");
    assert_eq!(
        line, "disconnected RemoteConnectionClose 627965",
        "reason and payload \"bye\""
    );
}

#[test]
fn game_client_against_rust_server() {
    let mut server = host();
    let port = server.local_addr().unwrap().port();
    let Some(client) = Harness::start(&["client", &port.to_string()]) else {
        return;
    };

    let mut saw_bye = false;
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut result = None;
    while Instant::now() < deadline && !(result.is_some() && saw_bye) {
        server.poll().unwrap();
        while let Some(event) = server.host.poll_event() {
            match event {
                Event::ConnectionRequest { addr, data, .. } => {
                    assert_eq!(data, b"accept");
                    server.host.accept(addr).unwrap();
                }
                Event::Receive {
                    peer,
                    channel,
                    delivery,
                    data,
                } => {
                    server.host.send(peer, channel, delivery, &data).unwrap();
                }
                Event::Disconnected { reason, data, .. } => {
                    assert_eq!(reason, DisconnectReason::RemoteConnectionClose);
                    assert_eq!(data, b"bye");
                    saw_bye = true;
                }
                Event::Connected { .. } => {}
            }
        }
        server.poll().unwrap();
        if result.is_none() {
            result = client.lines.try_iter().find(|l| l.starts_with("result"));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(result.as_deref(), Some("result ok"), "game client verdict");
    assert!(saw_bye, "rust server saw the game client's disconnect");
}
