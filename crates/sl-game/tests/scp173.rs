//! SCP-173 against a Class-D: looking at it counts as observing, looking away stops it, and a
//! neck snap from behind kills (spectator with a death screen, a ragdoll, a hitmarker). Needs the
//! extracted data (skipped otherwise).

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch, unpack};
use sl_game::damage::{HITMARKER, Ragdolls};
use sl_game::fpc::{SyncData, write_player_id};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::{ROLE_SYNC_INFO, role};
use sl_game::scp173::Scp173Params;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::subroutines::{SUBROUTINE_MESSAGE, SubroutineMessage};
use sl_game::waypoints::{RelativePosition, Waypoints};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};

fn received(server: &mut MirrorServer, now: f64) -> Vec<(ConnectionId, Vec<u8>)> {
    server.broadcast(now, |_| vec![]);
    let mut out = Vec::new();
    while let Some(t) = server.poll_transmit() {
        out.extend(
            unbatch(&t.data)
                .unwrap()
                .1
                .into_iter()
                .map(|m| (t.conn, m.to_vec())),
        );
    }
    out
}

/// Moves a player to `z` metres from waypoint 32, looking along `rot_h` (0 is +z).
fn place(session: &mut Session, conn: ConnectionId, z: f32, rot_h: u16) {
    let data = SyncData {
        movement_state: 1,
        position: Some(RelativePosition {
            waypoint: 32,
            x: 0,
            y: 0,
            z: (z * 256.0) as i16,
            out_of_range: false,
        }),
        rotation: Some((rot_h, 32768)),
        custom: false,
    };
    let mut w = NetworkWriter::new();
    data.write(&mut w);
    assert!(session.on_fpc_from_client(conn, w.as_bytes()));
}

/// The observer counts SCP-173's tracker sent to `conn`.
fn observer_counts(messages: &[(ConnectionId, Vec<u8>)], conn: ConnectionId, index: u8) -> Vec<u8> {
    messages
        .iter()
        .filter(|(c, m)| *c == conn && unpack(m).unwrap().0 == message_id(SUBROUTINE_MESSAGE))
        .filter_map(|(_, m)| {
            let msg =
                SubroutineMessage::read(&mut NetworkReader::new(unpack(m).unwrap().1)).ok()?;
            (msg.index == index).then(|| msg.payload[0])
        })
        .collect()
}

struct Scp173Fixture {
    session: Session,
    players: Players,
    world: World,
    server: MirrorServer,
    ready: Vec<(ConnectionId, String)>,
    observers_index: u8,
    snap_index: u8,
    blink_index: u8,
}

/// Under `SLRUSTED_STRICT_FIXTURES=1` missing/invalid extracted data fails
/// the test instead of silently skipping it (same guard as `scp953.rs`).
fn require(f: Option<Scp173Fixture>) -> Option<Scp173Fixture> {
    if f.is_none() {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing SCP-173 fixtures"
        );
    }
    f
}

/// The SCP-173/Class-D pair both tests drive: conn 1 as SCP-173 (role 0),
/// conn 2 as Class-D, traffic drained at 0.5. `None` when extracted data is
/// missing (or `roles.json` predates the subroutine data).
fn scp173_fixture(rng: &mut impl rand::Rng) -> Option<Scp173Fixture> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/mapgen.json"),
        root.join("world/roles.json"),
    ];
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data missing");
        return None;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
    let Some(params) = Scp173Params::from_roles(&roles) else {
        eprintln!("skipped: roles.json predates the subroutine data");
        return None;
    };
    let spawnpoints = RoleSpawnpoints::new(&roles, &facility, rng);
    let waypoints = Waypoints::from_net_ids(vec![(100, [0.0, 0.0, 0.0]), (101, [40.0, 0.0, 0.0])]);

    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let factory =
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
    let mut players = Players::new(factory, "salt".into());
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    let mut session = Session::new(
        SessionConfig::default(),
        schema,
        spawnpoints,
        waypoints,
        None,
        20,
    );
    let observers_index = params.observers;
    let snap_index = params.snap;
    let blink_index = params.blink;
    session.set_scp173(params);
    session.set_ragdolls(Ragdolls::new(&roles, &templates));
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
    }
    let ready = vec![
        (1, "ID_Offline_1".to_owned()),
        (2, "ID_Offline_2".to_owned()),
    ];
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    session.set_role(1, 0, &players, &mut world, &mut server, 0.5, rng);
    session.set_role(
        2,
        role::CLASS_D,
        &players,
        &mut world,
        &mut server,
        0.5,
        rng,
    );
    received(&mut server, 0.5);
    Some(Scp173Fixture {
        session,
        players,
        world,
        server,
        ready,
        observers_index,
        snap_index,
        blink_index,
    })
}

#[test]
fn observed_then_snapped() {
    let mut rng = rand::thread_rng();
    let Some(f) = require(scp173_fixture(&mut rng)) else {
        return;
    };
    let Scp173Fixture {
        mut session,
        players,
        mut world,
        mut server,
        ready,
        observers_index,
        snap_index,
        ..
    } = f;
    session.set_nickname(1, "Statue".into());

    // The Class-D looks at SCP-173 five metres ahead.
    place(&mut session, 1, 5.0, 0);
    place(&mut session, 2, 0.0, 0);
    session.update(&players, &mut world, &mut server, &ready, 1.0);
    let messages = received(&mut server, 1.0);
    assert_eq!(observer_counts(&messages, 2, observers_index), vec![1]);
    assert_eq!(observer_counts(&messages, 1, observers_index), vec![1]);

    // It turns around; SCP-173 walks up behind it.
    place(&mut session, 2, 0.0, 32768);
    place(&mut session, 1, 1.0, 32768);
    session.update(&players, &mut world, &mut server, &ready, 1.1);
    assert_eq!(
        observer_counts(&received(&mut server, 1.1), 1, observers_index),
        vec![0]
    );

    // The snap: target, both claimed positions and SCP-173's camera facing -z.
    let victim_id = players.get(2).unwrap().player_id;
    let mut payload = NetworkWriter::new();
    write_player_id(&mut payload, victim_id);
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: 0,
        out_of_range: false,
    }
    .write(&mut payload);
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: 256,
        out_of_range: false,
    }
    .write(&mut payload);
    payload.write_bytes(&[0, 127, 0, 0]);
    let msg = SubroutineMessage {
        index: snap_index,
        target: players.get(1).unwrap().player_id,
        role: 0,
        payload: payload.into_bytes(),
    };
    let mut w = NetworkWriter::new();
    msg.write(&mut w);
    let objects_before = world.objects().count();
    let logs = session
        .on_subroutine(1, w.as_bytes(), &players, &mut world, &mut server, 1.15)
        .unwrap();
    assert!(logs.iter().any(|l| l.contains("killed")), "{logs:?}");
    assert_eq!(session.role(2).unwrap().role, role::SPECTATOR);
    assert_eq!(world.objects().count(), objects_before + 1, "a ragdoll");

    let messages = received(&mut server, 1.15);
    // The victim's own spectator spawn data is the death screen: killed by SCP-173.
    let attacker_net_id = players.get(1).unwrap().net_id;
    let victim_net_id = players.get(2).unwrap().net_id;
    let sync = messages
        .iter()
        .find(|(c, m)| {
            *c == 2
                && unpack(m).unwrap().0 == message_id(ROLE_SYNC_INFO)
                && unpack(m).unwrap().1[..4] == victim_net_id.to_le_bytes()
        })
        .map(|(_, m)| unpack(m).unwrap().1.to_vec())
        .expect("RoleSyncInfo to the victim");
    let mut expected = victim_net_id.to_le_bytes().to_vec();
    expected.push(role::SPECTATOR as u8);
    let public = expected.clone();
    expected.push(sl_game::roles::spawn_flags::ALL);
    expected.push(1);
    expected.extend(attacker_net_id.to_le_bytes());
    expected.extend([7, 0]);
    expected.extend(b"Statue");
    expected.push(0);
    assert_eq!(sync, expected);
    assert!(
        messages.iter().any(|(conn, packet)| {
            let (id, payload) = unpack(packet).unwrap();
            *conn == 1 && id == message_id(ROLE_SYNC_INFO) && payload == public.as_slice()
        }),
        "observers get neither private flags nor the victim's death screen"
    );
    assert!(
        messages
            .iter()
            .any(|(c, m)| *c == 1 && unpack(m).unwrap().0 == message_id(HITMARKER)),
        "hitmarker for SCP-173"
    );
}

/// Whoever stops being a viewer must not freeze SCP-173 forever. Observers are
/// counted incrementally (`update_observers` visits only the viewers it is
/// given), so a spectator-converted viewer is cleared by the removal branch
/// over `viewers()`'s Dead-team entry, and a disconnected viewer (absent from
/// `viewers()`) only by `on_player_removed` from `on_disconnected`.
#[test]
fn observer_cleared_on_role_change_and_disconnect() {
    let mut rng = rand::thread_rng();
    let Some(f) = require(scp173_fixture(&mut rng)) else {
        return;
    };
    let Scp173Fixture {
        mut session,
        players,
        mut world,
        mut server,
        ready,
        observers_index,
        blink_index,
        ..
    } = f;
    // A blink-timer RPC (initial_stop_time, end_sustain_time, cooldown = 20
    // bytes) reached conn 1: `set_observers` only emits it on a count change.
    let statue = players.get(1).unwrap().player_id;
    let blink_seen = |messages: &[(ConnectionId, Vec<u8>)]| {
        messages.iter().any(|(c, m)| {
            *c == 1
                && unpack(m).unwrap().0 == message_id(SUBROUTINE_MESSAGE)
                && SubroutineMessage::read(&mut NetworkReader::new(unpack(m).unwrap().1)).is_ok_and(
                    |msg| {
                        msg.target == statue
                            && msg.role == 0
                            && msg.index == blink_index
                            && msg.payload.len() == 20
                    },
                )
        })
    };

    // The Class-D looks at SCP-173: one observer.
    place(&mut session, 1, 5.0, 0);
    place(&mut session, 2, 0.0, 0);
    session.update(&players, &mut world, &mut server, &ready, 1.0);
    let messages = received(&mut server, 1.0);
    assert_eq!(observer_counts(&messages, 1, observers_index), vec![1]);

    // The viewer becomes a spectator while still looking: the stale count
    // must clear and the blink sustain must restart (blink RPC re-sent).
    session.set_role(
        2,
        role::SPECTATOR,
        &players,
        &mut world,
        &mut server,
        2.0,
        &mut rng,
    );
    session.update(&players, &mut world, &mut server, &ready, 2.1);
    let messages = received(&mut server, 2.1);
    assert_eq!(
        observer_counts(&messages, 1, observers_index),
        vec![0],
        "spectator conversion must clear the stale observer"
    );
    assert!(
        blink_seen(&messages),
        "count change must re-send the blink timer"
    );

    // Looking again counts again...
    session.set_role(
        2,
        role::CLASS_D,
        &players,
        &mut world,
        &mut server,
        3.0,
        &mut rng,
    );
    place(&mut session, 1, 5.0, 0);
    place(&mut session, 2, 0.0, 0);
    session.update(&players, &mut world, &mut server, &ready, 3.1);
    let messages = received(&mut server, 3.1);
    assert_eq!(observer_counts(&messages, 1, observers_index), vec![1]);

    // ...but disconnecting while looking leaves the viewer absent from
    // `viewers()`, so only `on_player_removed` can clear the count.
    let victim_net_id = players.get(2).unwrap().net_id;
    session.on_disconnected(2, Some(victim_net_id));
    let ready_one = vec![(1, "ID_Offline_1".to_owned())];
    session.update(&players, &mut world, &mut server, &ready_one, 3.2);
    let messages = received(&mut server, 3.2);
    assert_eq!(
        observer_counts(&messages, 1, observers_index),
        vec![0],
        "disconnect must clear the stale observer"
    );
    assert!(
        blink_seen(&messages),
        "disconnect must re-send the blink timer"
    );
}
