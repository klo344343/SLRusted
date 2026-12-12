//! The per-connection game-message rate guard: legitimate traffic passes, a flood is dropped
//! without disconnecting, and the connection recovers afterwards.

use mirror_proto::{Batcher, Message, RemoteCall, pack};
use sl_net::server::ServerConfig;
use sl_net::{MirrorServer, ServerEvent};

fn batch(messages: &[Vec<u8>]) -> Vec<u8> {
    let mut b = Batcher::new(usize::MAX);
    for m in messages {
        b.add_message(m, 0.0);
    }
    b.take_batch().unwrap()
}

fn command() -> Vec<u8> {
    Message::Command(RemoteCall {
        net_id: 1,
        component_index: 0,
        function_hash: 0x1234,
        payload: vec![0],
    })
    .encode()
}

fn server(limit: u32) -> MirrorServer {
    let mut s = MirrorServer::new(ServerConfig {
        message_rate_limit: limit,
        ..Default::default()
    });
    s.register(0x4321);
    s.on_connected(1, 0.0);
    s.set_ready(1);
    while s.poll_event().is_some() {}
    s
}

#[test]
fn commands_resume_only_after_ready_in_the_new_scene() {
    let mut s = server(64);
    s.on_data(1, &batch(&[command()]), 0.5);
    assert_eq!(count_commands(&mut s), 1);

    s.begin_scene_reload(1.0);
    s.on_data(1, &batch(&[Message::Ready.encode(), command()]), 1.1);
    assert_eq!(count_commands(&mut s), 0);
    s.finish_scene_reload(1.2);
    s.on_data(1, &batch(&[command()]), 1.3);
    assert_eq!(count_commands(&mut s), 0);
    assert_eq!(s.poll_disconnect(), None);

    s.on_data(1, &batch(&[Message::Ready.encode(), command()]), 1.4);
    assert_eq!(s.poll_event(), Some(ServerEvent::Ready(1)));
    assert_eq!(count_commands(&mut s), 1);
}

fn count_commands(s: &mut MirrorServer) -> usize {
    let mut n = 0;
    while let Some(e) = s.poll_event() {
        if matches!(e, ServerEvent::Command { .. }) {
            n += 1;
        }
    }
    n
}

/// A normal command rate (a few per tick) is never limited.
#[test]
fn legitimate_command_rate_passes() {
    let mut s = server(64);
    // 10 commands per second for 5 seconds: far below the 64/s guard.
    for tick in 0..50 {
        let now = tick as f64 * 0.1;
        s.on_data(1, &batch(&[command()]), now);
    }
    assert_eq!(count_commands(&mut s), 50);
    assert_eq!(s.poll_disconnect(), None, "no false disconnect");
}

/// A flood beyond the bucket is dropped, not disconnected, and the connection recovers.
#[test]
fn flood_is_dropped_without_disconnect_and_recovers() {
    let mut s = server(32);
    // 1000 commands in one instant: the 32-token bucket admits ~32, drops the rest.
    let flood: Vec<Vec<u8>> = (0..1000).map(|_| command()).collect();
    s.on_data(1, &batch(&flood), 1.0);
    let admitted = count_commands(&mut s);
    assert!(admitted <= 40, "bucket bounded the flood, got {admitted}");
    assert_eq!(s.poll_disconnect(), None, "a flood must not disconnect");
    // One second later the bucket refilled: a normal command passes again.
    s.on_data(1, &batch(&[command()]), 2.5);
    assert_eq!(count_commands(&mut s), 1, "connection recovered");
}

/// Mirror's own protocol messages (ping) are exempt from the guard.
#[test]
fn mirror_protocol_is_exempt() {
    let mut s = server(1);
    // Exhaust the bucket with commands, then a ping still gets its pong.
    let flood: Vec<Vec<u8>> = (0..50).map(|_| command()).collect();
    s.on_data(1, &batch(&flood), 1.0);
    while s.poll_event().is_some() {}
    s.on_data(
        1,
        &batch(&[Message::Ping { local_time: 1.0 }.encode()]),
        1.0,
    );
    s.flush(1.0);
    let mut pong = false;
    while let Some(t) = s.poll_transmit() {
        for m in mirror_proto::unbatch(&t.data).unwrap().1 {
            if matches!(Message::decode(m), Ok(Some(Message::Pong { .. }))) {
                pong = true;
            }
        }
    }
    assert!(pong, "ping answered despite the exhausted command bucket");
}

/// The guard can be disabled (0), matching the game's unlimited behavior.
#[test]
fn zero_disables_the_guard() {
    let mut s = server(0);
    let flood: Vec<Vec<u8>> = (0..500).map(|_| command()).collect();
    s.on_data(1, &batch(&flood), 1.0);
    assert_eq!(count_commands(&mut s), 500);
}

/// Game messages (not just commands) are guarded too.
#[test]
fn game_messages_are_guarded() {
    let mut s = server(8);
    let flood: Vec<Vec<u8>> = (0..200).map(|_| pack(0x4321, &[1])).collect();
    s.on_data(1, &batch(&flood), 1.0);
    let mut n = 0;
    while let Some(e) = s.poll_event() {
        if matches!(e, ServerEvent::Message { .. }) {
            n += 1;
        }
    }
    assert!(n <= 16, "game messages bounded, got {n}");
    assert_eq!(s.poll_disconnect(), None);
}
