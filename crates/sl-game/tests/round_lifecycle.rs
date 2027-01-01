mod fixture_guard;

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{Message, NetworkReader, function_hash, unbatch};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::round::RoundEvent;
use sl_game::round_end::{self, Winner};
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::Waypoints;
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{MirrorServer, ServerConfig};

#[test]
fn late_join_disconnect_reconnect_and_summary_restart_follow_the_session_path() {
    let data = std::env::var_os("SLRUSTED_TEST_DATA").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data"),
        std::path::PathBuf::from,
    );
    let files = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/roles.json",
    ];
    let paths: Vec<_> = files.iter().map(|file| data.join(file)).collect();
    if let Some(path) = paths.iter().find(|p| !p.exists()) {
        fixture_guard::missing(path.display());
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(9_137);
    let role_data: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
    let summary_template = templates
        .scene
        .iter()
        .find(|template| template.behaviour_index(round_end::COMPONENT).is_some())
        .expect("RoundSummary scene identity")
        .clone();

    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let factory =
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
    let mut players = Players::new(factory, "round-lifecycle-test".into());
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    let summary_net_id = world.spawn(
        &mut server,
        sl_game::objects::instantiate(&summary_template),
        None,
        0.0,
    );
    let spawnpoints = RoleSpawnpoints::new(&role_data, &facility, &mut rand::thread_rng());
    let mut session = Session::new(
        SessionConfig {
            // Keep this summary/reconnect scenario homogeneous; a mixed queue's
            // late-spawn order is tested separately in RoleAssigner.
            team_queue: "4".into(),
            late_join_time: 100.0,
            ..Default::default()
        },
        schema,
        spawnpoints,
        Waypoints::default(),
        None,
        20,
    );
    session.set_round_summary(summary_net_id, summary_template, 0.0);

    server.on_connected(1, 0.0);
    players
        .on_add_player(&mut world, &mut server, 1, 0.0)
        .unwrap()
        .unwrap();
    session.on_player_added(1);
    let mut ready = vec![(1, "ID_Offline_1".to_owned())];
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    assert_eq!(session.round_length(0.0), None);
    assert!(session.force_start(&mut world, 0.0));
    assert_eq!(session.round_length(0.5), Some(0.5));
    assert!(
        !session.round_started(),
        "the display clock must not assign roles"
    );
    session.update(&players, &mut world, &mut server, &ready, 1.0);
    assert_eq!(session.round_length(1.0), Some(1.0));
    assert_eq!(session.role(1).unwrap().role, role::CLASS_D);

    // A LateJoin role contributes to classlistStart. The player then disconnects and
    // reconnects with the same connection id, which creates a second LateJoin role event.
    server.on_connected(2, 2.0);
    players
        .on_add_player(&mut world, &mut server, 2, 2.0)
        .unwrap()
        .unwrap();
    session.on_player_added(2);
    ready.push((2, "ID_Offline_2".to_owned()));
    session.on_ready_client(2, &players, &mut world, &mut server, 2.0);
    assert_eq!(session.role(2).unwrap().role, role::CLASS_D);

    let old_handle = players.get(2).unwrap();
    session.on_disconnected(2, Some(old_handle.net_id));
    players.on_disconnected(&mut world, &mut server, 2, 3.0);
    server.on_disconnected(2);
    ready.retain(|(conn, _)| *conn != 2);

    server.on_connected(2, 4.0);
    players
        .on_add_player(&mut world, &mut server, 2, 4.0)
        .unwrap()
        .unwrap();
    session.on_player_added(2);
    ready.push((2, "ID_Offline_2".to_owned()));
    session.on_ready_client(2, &players, &mut world, &mut server, 4.0);
    assert_eq!(session.role(2).unwrap().role, role::CLASS_D);
    session.update(&players, &mut world, &mut server, &ready, 4.5);

    // Only Class-D remains alive, so the normal 2.5-second round check starts summary timing.
    session.update(&players, &mut world, &mut server, &ready, 20.0);
    session.update(&players, &mut world, &mut server, &ready, 21.5);
    server.broadcast(21.5, |_| vec![]);
    let mut summary = None;
    while let Some(transmit) = server.poll_transmit() {
        for message in unbatch(&transmit.data).unwrap().1 {
            if let Ok(Some(Message::Rpc(call))) = Message::decode(message)
                && call.function_hash == function_hash(round_end::SHOW)
            {
                summary = Some(call.payload);
            }
        }
    }
    let payload = summary.expect("RoundSummary.RpcShowRoundSummary after late join/reconnect");
    let mut reader = NetworkReader::new(&payload);
    let start = (0..8)
        .map(|_| reader.read_i32().unwrap())
        .collect::<Vec<_>>();
    let finish = (0..8)
        .map(|_| reader.read_i32().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        start[0], 3,
        "start count includes initial join and both late joins"
    );
    assert_eq!(
        finish[0], 2,
        "finish count excludes the disconnected player generation"
    );
    assert_eq!(
        finish[6], -1,
        "non-detonated warhead uses the native sentinel"
    );
    assert_eq!(reader.read_u8().unwrap(), Winner::ChaosInsurgency as u8);
    assert_eq!(reader.read_i32().unwrap(), 0); // escaped Class-D
    assert_eq!(reader.read_i32().unwrap(), 0); // escaped Scientists
    assert_eq!(reader.read_i32().unwrap(), 0); // SCP kills
    assert_eq!(reader.read_i32().unwrap(), 10); // default restart countdown
    assert_eq!(reader.read_i32().unwrap(), 21); // from Timer=-1, not role assignment
    assert_eq!(reader.remaining(), 0);

    session.update(&players, &mut world, &mut server, &ready, 30.5);
    assert!(!session.take_restart_request(), "dim precedes fast restart");
    session.update(&players, &mut world, &mut server, &ready, 31.5);
    assert!(
        session.take_restart_request(),
        "round summary ends in scene restart"
    );
}

#[test]
fn pb1_lobby_wait_duration_is_captured_until_the_next_facility() {
    fn lobby(config: SessionConfig) -> Session {
        let schema = Arc::new(
            serde_json::from_value(serde_json::json!({
                "messages": [], "behaviours": [], "writers": {}, "generated_writers": {}
            }))
            .unwrap(),
        );
        Session::new(
            config,
            schema,
            RoleSpawnpoints::new(&[], &Default::default(), &mut rand::thread_rng()),
            Waypoints::default(),
            None,
            20,
        )
    }

    let mut existing = lobby(SessionConfig {
        lobby_waiting_time: 10,
        ..Default::default()
    });
    let updated = SessionConfig {
        lobby_waiting_time: 30,
        ..Default::default()
    };

    assert_eq!(existing.round.update(0.0, 2), [RoundEvent::Timer(9)]);
    existing.reload_gameplay_config(updated.clone());
    assert_eq!(existing.round.update(1.0, 2), [RoundEvent::Timer(8)]);
    assert_eq!(existing.round.update(2.0, 1), [RoundEvent::Timer(-2)]);
    assert_eq!(existing.round.update(3.0, 2), [RoundEvent::Timer(9)]);

    let mut next_facility = lobby(updated);
    assert_eq!(next_facility.round.update(4.0, 2), [RoundEvent::Timer(29)]);
}
