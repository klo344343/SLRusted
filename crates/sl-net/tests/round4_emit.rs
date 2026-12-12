//! Differential tests for the Round 4 send-tick emit path.
//!
//! The reference model performs the pre-optimization call sequence: for every ready connection,
//! one `send_packed(conn, bytes, channel, now)` per message, in the same order (time snapshot,
//! entity states in net-id order, ping). The server under test resolves the connection and its
//! reliable batcher once per recipient instead. Both must produce the same batches with the same
//! bytes, channel, delivery and recipient order.

use std::collections::{BTreeMap, BTreeSet};

use mirror_proto::component::{Component, ComponentState, SyncDirection, SyncMode, SyncVars};
use mirror_proto::{Batcher, Message, unbatch};
use sl_net::server::{CHANNELS, MIN_SERVER_MTU, RELIABLE, UNRELIABLE};
use sl_net::world::{NetObject, World};
use sl_net::{ConnectionId, MirrorServer, ServerConfig, Transmit};

const OBJECTS: usize = 48;

fn component(value: u8) -> Box<dyn Component> {
    Box::new(ComponentState::new(
        SyncVars::new(vec![1], vec![vec![value]]),
        0,
    ))
}

fn object(value: u8) -> NetObject {
    NetObject::new(0xAA, 7, vec![component(value)])
}

fn empty_player() -> NetObject {
    NetObject::new(0, 99, vec![])
}

/// `connections` ready connections with an empty player object each, plus `objects` visible
/// objects. The spawn traffic is released before the measured tick.
fn harness(connections: ConnectionId, objects: usize) -> (MirrorServer, World, Vec<u32>) {
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    for conn in 1..=connections {
        server.on_connected(conn, 0.0);
        world
            .add_player(&mut server, conn, empty_player(), 0.0)
            .expect("unique connection");
    }
    let ids: Vec<u32> = (0..objects)
        .map(|index| world.spawn(&mut server, object(index as u8), None, 0.0))
        .collect();
    server.flush(0.0);
    while server.poll_transmit().is_some() {}
    (server, world, ids)
}

fn dirty(world: &mut World, ids: &[u32], tick: u64) {
    for (index, &id) in ids.iter().enumerate() {
        let value = tick.wrapping_add(index as u64).to_le_bytes().to_vec();
        world.get_mut(id).unwrap().components[0]
            .state_mut()
            .sync_vars
            .set(0, value);
    }
}

/// The pre-optimization batching sequence, written with the public batching primitives.
struct Model {
    batchers: Vec<(u8, Batcher)>,
}

impl Model {
    fn new() -> Self {
        Self {
            batchers: Vec::new(),
        }
    }

    fn push(&mut self, config: &ServerConfig, channel: u8, packed: &[u8], now: f64) {
        if packed.len() < std::mem::size_of::<u16>()
            || packed.len() > config.max_message_size(channel)
        {
            return;
        }
        let index = match self.batchers.iter().position(|(ch, _)| *ch == channel) {
            Some(index) => index,
            None => {
                self.batchers
                    .push((channel, Batcher::new(config.max_packet_size(channel))));
                self.batchers.len() - 1
            }
        };
        self.batchers[index].1.add_message(packed, now);
    }

    fn push_message(&mut self, config: &ServerConfig, message: &Message, now: f64) {
        let channel = match message {
            Message::TimeSnapshot | Message::Ping { .. } | Message::Pong { .. } => UNRELIABLE,
            _ => RELIABLE,
        };
        self.push(config, channel, &message.encode(), now);
    }

    fn take_into(&mut self, conn: ConnectionId, out: &mut Vec<Transmit>) {
        for (channel, batcher) in &mut self.batchers {
            while let Some(data) = batcher.take_batch() {
                out.push(Transmit {
                    conn,
                    channel: *channel,
                    delivery: CHANNELS[*channel as usize],
                    data,
                });
            }
        }
    }
}

/// What the per-message `send_packed` loop produced for the same tick. `ping` says whether the
/// tick sends the periodic ping: `on_connected` starts that clock at 0.0 and a tick updates it.
fn expected_transmits(
    server: &MirrorServer,
    world: &mut World,
    now: f64,
    ping: bool,
) -> Vec<Transmit> {
    let config = server.config().clone();
    let mut out = Vec::new();
    for conn in server.connections().collect::<Vec<_>>() {
        if !server.is_ready(conn) {
            continue;
        }
        let mut model = Model::new();
        model.push_message(&config, &Message::TimeSnapshot, now);
        for message in world.entity_states(conn, now) {
            model.push_message(&config, &message, now);
        }
        if ping {
            model.push_message(&config, &Message::Ping { local_time: now }, now);
        }
        model.take_into(conn, &mut out);
    }
    out
}

/// Batches grouped by recipient and channel, order preserved inside each group. LiteNetLib
/// channels have independent ordering, so the cross-channel interleaving of the transport queue
/// is not part of the protocol contract; the per-recipient, per-channel sequence is.
fn canonical(transmits: Vec<Transmit>) -> BTreeMap<(ConnectionId, u8), Vec<Vec<u8>>> {
    let mut out: BTreeMap<(ConnectionId, u8), Vec<Vec<u8>>> = BTreeMap::new();
    for transmit in transmits {
        out.entry((transmit.conn, transmit.channel))
            .or_default()
            .push(transmit.data);
    }
    out
}

fn run_tick(server: &mut MirrorServer, world: &mut World, now: f64) {
    let sent = server.broadcast_packed(now, |conn, emit| {
        world.entity_states_packed(conn, now, emit)
    });
    assert!(sent, "the first tick after a flush must send");
}

#[test]
fn packed_emit_matches_per_message_send_for_20_to_200_recipients() {
    for connections in [20, 50, 64, 100, 128, 200] {
        let (mut server, mut world, ids) = harness(connections, OBJECTS);
        dirty(&mut world, &ids, 1);
        run_tick(&mut server, &mut world, 1.0);
        let actual: Vec<Transmit> = std::iter::from_fn(|| server.poll_transmit()).collect();

        let stats = server.last_send_stats();
        assert_eq!(stats.entity_states as usize, OBJECTS * connections as usize);
        assert_eq!(stats.connections, connections as usize);
        assert_eq!(stats.batches as usize, actual.len());
        assert_eq!(
            stats.batch_bytes as usize,
            actual.iter().map(|t| t.data.len()).sum::<usize>()
        );

        let expected: Vec<Transmit> = expected_transmits(&server, &mut world, 1.0, false)
            .into_iter()
            .filter(|t| t.conn > 0)
            .collect();
        assert_eq!(
            canonical(actual.clone()),
            canonical(expected),
            "batches diverge for {connections} recipients"
        );
        assert!(!actual.is_empty());
    }
}

#[test]
fn every_recipient_receives_states_in_net_id_order() {
    let connections = 200;
    let (mut server, mut world, ids) = harness(connections, OBJECTS);
    dirty(&mut world, &ids, 2);
    run_tick(&mut server, &mut world, 1.0);
    let expected_ids: BTreeSet<u32> = ids.iter().copied().collect();
    let mut order: BTreeMap<ConnectionId, Vec<u32>> = BTreeMap::new();
    while let Some(transmit) = server.poll_transmit() {
        if transmit.channel != RELIABLE {
            continue;
        }
        let (_, messages) = unbatch(&transmit.data).expect("valid batch");
        let states = order.entry(transmit.conn).or_default();
        for message in messages {
            if let Ok(Some(Message::EntityState { net_id, .. })) = Message::decode(message) {
                states.push(net_id);
            }
        }
    }
    assert_eq!(order.len(), connections as usize, "one entry per recipient");
    for (conn, states) in order {
        assert_eq!(states.len(), OBJECTS, "conn {conn} missed an entity state");
        assert!(
            states.windows(2).all(|pair| pair[0] < pair[1]),
            "conn {conn} received states out of net-id order"
        );
        assert_eq!(
            states.into_iter().collect::<BTreeSet<_>>(),
            expected_ids,
            "conn {conn} saw a different object set"
        );
    }
}

#[test]
fn ping_tick_batching_matches_per_message_send() {
    let (mut server, mut world, ids) = harness(40, 8);
    dirty(&mut world, &ids, 3);
    run_tick(&mut server, &mut world, 3.0);
    let actual: Vec<Transmit> = std::iter::from_fn(|| server.poll_transmit()).collect();
    let expected = expected_transmits(&server, &mut world, 3.0, true);
    assert_eq!(canonical(actual.clone()), canonical(expected));
    assert!(
        actual.iter().any(|t| t.channel == UNRELIABLE),
        "the tick must carry the time snapshot and ping"
    );
}

#[test]
fn object_destroy_bytes_match_the_message_encoding() {
    let (mut server, mut world, ids) = harness(64, 4);
    world.destroy(&mut server, ids[2], 1.0);
    world.destroy(&mut server, ids[0], 1.0);
    let first = Message::ObjectDestroy { net_id: ids[2] }.encode();
    let second = Message::ObjectDestroy { net_id: ids[0] }.encode();
    server.flush(1.0);

    let mut per_conn: BTreeMap<ConnectionId, Vec<Vec<u8>>> = BTreeMap::new();
    while let Some(transmit) = server.poll_transmit() {
        let (_, messages) = unbatch(&transmit.data).expect("valid batch");
        for message in messages {
            if matches!(
                Message::decode(message),
                Ok(Some(Message::ObjectDestroy { .. }))
            ) {
                per_conn
                    .entry(transmit.conn)
                    .or_default()
                    .push(message.to_vec());
            }
        }
    }
    assert_eq!(per_conn.len(), 64);
    for (conn, messages) in per_conn {
        assert_eq!(
            messages,
            vec![first.clone(), second.clone()],
            "conn {conn} destroy bytes differ"
        );
    }
}

#[test]
fn owner_change_bytes_match_the_message_encoding() {
    let (mut server, mut world, _ids) = harness(8, 1);
    let player = world.player(1).expect("connection 1 has a player");
    assert!(world.set_owner(&mut server, player, Some(2), 1.0));

    // The owner flag and the local-player flag are independent: connection 1 sees its own player
    // object as local but no longer owned, connection 2 sees it as owned and not local.
    let owned = Message::ChangeOwner {
        net_id: player,
        is_owner: true,
        is_local_player: false,
    }
    .encode();
    let local = Message::ChangeOwner {
        net_id: player,
        is_owner: false,
        is_local_player: true,
    }
    .encode();
    let observer_bytes = Message::ChangeOwner {
        net_id: player,
        is_owner: false,
        is_local_player: false,
    }
    .encode();
    server.flush(1.0);

    let mut seen = 0usize;
    while let Some(transmit) = server.poll_transmit() {
        let (_, messages) = unbatch(&transmit.data).expect("valid batch");
        for message in messages {
            if let Ok(Some(Message::ChangeOwner { is_owner, .. })) = Message::decode(message) {
                seen += 1;
                let expected = match (transmit.conn, is_owner) {
                    (2, true) => &owned,
                    (1, false) => &local,
                    (_, false) => &observer_bytes,
                    (conn, true) => panic!("conn {conn} must not think it owns the object"),
                };
                assert_eq!(message, expected.as_slice(), "change-owner bytes differ");
            }
        }
    }
    assert_eq!(seen, 8, "every observer learns the new owner");
}

#[test]
fn ready_connections_matches_the_ready_filter() {
    let mut server = MirrorServer::new(ServerConfig::default());
    for conn in 1..=6 {
        server.on_connected(conn, 0.0);
    }
    server.set_ready(2);
    server.set_ready(4);
    server.set_ready(6);
    server.set_not_ready(4, 0.0);
    server.disconnect(6);
    server.poll_disconnect();

    let expected: Vec<ConnectionId> = server
        .connections()
        .filter(|conn| server.is_ready(*conn))
        .collect();
    let mut out = vec![99];
    server.ready_connections(&mut out);
    assert_eq!(out, expected);
    assert_eq!(out, vec![2], "only connection 2 is still ready");
}

#[test]
fn oversized_entity_state_disconnects_only_its_recipient() {
    let mut server = MirrorServer::new(ServerConfig {
        mtu: MIN_SERVER_MTU,
        ..ServerConfig::default()
    });
    let mut world = World::new();
    for conn in 1..=4 {
        server.on_connected(conn, 0.0);
        world
            .add_player(&mut server, conn, empty_player(), 0.0)
            .expect("unique connection");
    }
    let huge = world.spawn(&mut server, object(1), None, 0.0);
    server.flush(0.0);
    while server.poll_transmit().is_some() {}
    world.get_mut(huge).unwrap().components[0]
        .state_mut()
        .sync_vars
        .set(0, vec![0xAB; 700_000]);

    run_tick(&mut server, &mut world, 1.0);
    let mut disconnected = Vec::new();
    while let Some((conn, _)) = server.poll_disconnect() {
        disconnected.push(conn);
    }
    // Every recipient refuses its own oversized reliable copy exactly once: the disconnect policy
    // is per recipient, never a silent drop, a per-message retry or a broadcast failure.
    assert_eq!(disconnected, vec![1, 2, 3, 4]);
    // The states batched before the refusal keep their normal flush path.
    assert!(
        std::iter::from_fn(|| server.poll_transmit())
            .next()
            .is_some(),
        "the tick must still hand its batches to the transport"
    );
}

#[test]
fn mass_spawn_and_despawn_deliver_once_per_recipient_in_order() {
    let connections = 200;
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    for conn in 1..=connections {
        server.on_connected(conn, 0.0);
        world
            .add_player(&mut server, conn, empty_player(), 0.0)
            .expect("unique connection");
    }
    let spawned: Vec<u32> = (0..300)
        .map(|index| world.spawn(&mut server, object(index as u8), None, 0.0))
        .collect();
    server.flush(1.0);

    let mut spawns: BTreeMap<ConnectionId, Vec<u32>> = BTreeMap::new();
    while let Some(transmit) = server.poll_transmit() {
        let (_, messages) = unbatch(&transmit.data).expect("valid batch");
        for message in messages {
            if let Ok(Some(Message::Spawn(spawn))) = Message::decode(message) {
                // Player objects carry an empty payload; only the 300 test objects are counted.
                if spawn.net_id > connections as u32 {
                    spawns.entry(transmit.conn).or_default().push(spawn.net_id);
                }
            }
        }
    }
    assert_eq!(spawns.len(), connections as usize);
    for (conn, ids) in &spawns {
        assert_eq!(ids, &spawned, "conn {conn} spawn order or set differs");
    }

    for &id in &spawned {
        world.destroy(&mut server, id, 1.0);
    }
    server.flush(2.0);
    let mut destroys: BTreeMap<ConnectionId, Vec<u32>> = BTreeMap::new();
    while let Some(transmit) = server.poll_transmit() {
        let (_, messages) = unbatch(&transmit.data).expect("valid batch");
        for message in messages {
            if let Ok(Some(Message::ObjectDestroy { net_id })) = Message::decode(message) {
                destroys.entry(transmit.conn).or_default().push(net_id);
            }
        }
    }
    assert_eq!(destroys.len(), connections as usize);
    for (conn, ids) in &destroys {
        assert_eq!(ids, &spawned, "conn {conn} destroy order or set differs");
    }
}

#[test]
fn shared_and_split_payloads_reach_every_recipient_identically() {
    let (mut server, mut world, ids) = harness(64, 3);
    // Object 0 keeps the default mask (owner and observer bytes identical), object 1 becomes
    // owner-only (its observer payload is empty), object 2 mixes a shared component with a
    // client-to-server one so the two payloads differ.
    world.get_mut(ids[1]).unwrap().components[0]
        .state_mut()
        .sync_mode = SyncMode::Owner;
    let mut client_to_server = ComponentState::new(SyncVars::new(vec![1], vec![vec![7]]), 0);
    client_to_server.sync_direction = SyncDirection::ClientToServer;
    client_to_server.sync_vars.set(0, vec![8]);
    world
        .get_mut(ids[2])
        .unwrap()
        .components
        .push(Box::new(client_to_server));
    dirty(&mut world, &ids, 5);

    run_tick(&mut server, &mut world, 1.0);
    let stats = world.replication_stats();
    assert_eq!(stats.states, 3);
    assert_eq!(stats.shared_states, 1, "only object 0 shares both payloads");

    let mut per_conn: BTreeMap<ConnectionId, Vec<u32>> = BTreeMap::new();
    while let Some(transmit) = server.poll_transmit() {
        let (_, messages) = unbatch(&transmit.data).expect("valid batch");
        for message in messages {
            if let Ok(Some(Message::EntityState { net_id, .. })) = Message::decode(message) {
                per_conn.entry(transmit.conn).or_default().push(net_id);
            }
        }
    }
    assert_eq!(per_conn.len(), 64);
    for (conn, states) in per_conn {
        // An observer receives object 0 (shared payload) and object 2 (observer payload); the
        // owner-only object 1 has no observer payload and none of the objects has an owner here.
        assert_eq!(
            states,
            vec![ids[0], ids[2]],
            "conn {conn} recipients differ"
        );
    }
}
