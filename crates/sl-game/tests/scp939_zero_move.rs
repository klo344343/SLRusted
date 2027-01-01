//! Ordinary SCP-939 stationary focus jump and refocus lifecycle on a synthetic flat floor.
//! No other character, attack, live server, or external network.
use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch, unpack};
use sl_game::{
    fpc::SyncData,
    motor::state,
    player::{PlayerConfig, PlayerFactory},
    players::Players,
    roles::role,
    scp939::{Scp939Params, lunge_state},
    session::{Session, SessionConfig},
    spawnpoints::{HumanRoleData, RoleSpawnpoints},
    subroutines::{SUBROUTINE_MESSAGE, SubroutineMessage},
    waypoints::Waypoints,
};
use sl_net::{MirrorServer, ServerConfig, world::World};
use sl_physics::{Layers, PhysicsWorld, Shape, data::ColliderFile, math::Affine};
use std::{path::PathBuf, sync::Arc};

fn rpc_events(server: &mut MirrorServer, now: f64, params: &Scp939Params) -> (Vec<bool>, Vec<u8>) {
    server.broadcast(now, |_| vec![]);
    let mut focus = Vec::new();
    let mut lunge = Vec::new();
    while let Some(t) = server.poll_transmit() {
        if t.conn != 1 {
            continue;
        }
        for m in unbatch(&t.data).unwrap().1 {
            let (id, body) = unpack(m).unwrap();
            if id != message_id(SUBROUTINE_MESSAGE) {
                continue;
            }
            let Ok(msg) = SubroutineMessage::read(&mut NetworkReader::new(body)) else {
                continue;
            };
            if msg.index == params.focus {
                let mut reader = NetworkReader::new(&msg.payload);
                focus.push(reader.read_i16().unwrap() > 0);
            } else if msg.index == params.lunge {
                lunge.push(NetworkReader::new(&msg.payload).read_u8().unwrap());
            }
        }
    }
    (focus, lunge)
}

#[test]
#[ignore = "requires admitted exact PB2 role/template data"]
fn pb2_scp939_stationary_blocked_jump_releases_focus_and_refocuses_while_key_held() {
    let root = PathBuf::from(std::env::var_os("SLRUSTED_TEST_DATA").expect("admitted PB2 data"));
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
    assert_eq!(schema.game_version.as_deref(), Some("15.0.0"));
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let roles: Vec<HumanRoleData> =
        serde_json::from_slice(&std::fs::read(root.join("world/roles.json")).unwrap()).unwrap();
    let params = Scp939Params::from_roles(&roles).expect("PB2 focus movement");
    let data = ColliderFile::load(&root.join("world/colliders.json")).unwrap();
    let layer = data
        .layers
        .iter()
        .position(|name| name == "Default")
        .unwrap() as u8;
    let mut rng = rand::thread_rng();
    for hz in [60_u32, 190] {
        let dt = 1.0 / f64::from(hz);
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let mut players = Players::new(
            PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap(),
            "local fixture".into(),
        );
        players.spawn_host(&mut world, &mut server, 0.0).unwrap();
        let spawnpoints = RoleSpawnpoints::new(&roles, &Default::default(), &mut rng);
        let mut session = Session::new(
            SessionConfig::default(),
            schema.clone(),
            spawnpoints,
            Waypoints::from_net_ids(vec![(100, [0.; 3])]),
            None,
            20,
        );
        session.set_scp939(params.clone());
        session.set_physics(
            PhysicsWorld::new(
                Layers {
                    names: data.layers.clone(),
                    collision_matrix: data.collision_matrix.clone(),
                },
                vec![],
                vec![(
                    Shape::Box,
                    Affine::from_pose([0., -0.25, 0.], [0., 0., 0., 1.])
                        .then(&Affine::scaling([20., 0.5, 20.])),
                    layer,
                    false,
                    0,
                    0,
                )],
            ),
            &world,
        );
        server.on_connected(1, 0.0);
        players
            .on_add_player(&mut world, &mut server, 1, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(1);
        server.set_ready(1);
        let ready = vec![(1, "ID_Offline_fixture".to_owned())];
        session.update(&players, &mut world, &mut server, &ready, 0.0);
        session.set_role(
            1,
            role::SCP_939,
            &players,
            &mut world,
            &mut server,
            0.5,
            &mut rng,
        );
        assert!(session.teleport(1, [0., 0.9975, 0.], &mut server, 0.6));
        let send = |session: &mut Session, yaw: u16, jump: bool| {
            let mut writer = NetworkWriter::new();
            let pos = session.role(1).unwrap().position;
            SyncData {
                movement_state: state::WALKING,
                position: Some(session.waypoints.relative(pos)),
                rotation: Some((yaw, 32768)),
                custom: jump,
            }
            .write(&mut writer);
            assert!(session.on_fpc_from_client(1, writer.as_bytes()));
        };
        send(&mut session, 0, false);
        session.update(&players, &mut world, &mut server, &ready, 1.0);
        assert!(session.fpc_state(1).unwrap().grounded);
        let mut hold = NetworkWriter::new();
        hold.write_bool(true);
        let mut msg = NetworkWriter::new();
        SubroutineMessage {
            index: params.focus_key,
            target: players.get(1).unwrap().player_id,
            role: role::SCP_939,
            payload: hold.into_bytes(),
        }
        .write(&mut msg);
        session
            .on_subroutine(1, msg.as_bytes(), &players, &mut world, &mut server, 1.01)
            .unwrap();
        let mut now = 1.0;
        let mut focus = Vec::new();
        for _ in 0..hz * 3 {
            now += dt;
            session.update(&players, &mut world, &mut server, &ready, now);
            focus.extend(rpc_events(&mut server, now, &params).0);
        }
        assert_eq!(focus.last(), Some(&true), "initial focus {hz}");
        assert!(session.fpc_state(1).unwrap().grounded);
        let held_pos = session.role(1).unwrap().position;
        let yaw90 = (90.0_f32 / 360.0 * 65535.0).round_ties_even() as u16;
        // Turning alone must not release an otherwise valid held focus.
        send(&mut session, yaw90, false);
        for _ in 0..4 {
            now += dt;
            session.update(&players, &mut world, &mut server, &ready, now);
            let (f, l) = rpc_events(&mut server, now, &params);
            assert!(
                !f.contains(&false),
                "turn without Space released focus at {hz}"
            );
            assert!(!l.contains(&lunge_state::TRIGGERED));
        }
        assert!(session.fpc_state(1).unwrap().grounded);
        // Exactly the suppressed Space path at a turn outside the lunge angle. Position is
        // stationary; actual native zero Move transiently clears isGrounded.
        send(&mut session, yaw90, true);
        now += dt;
        session.update(&players, &mut world, &mut server, &ready, now);
        let (mut transition, lrpc) = rpc_events(&mut server, now, &params);
        assert!(
            !lrpc.contains(&lunge_state::TRIGGERED),
            "blocked jump started a lunge at {hz}"
        );
        let after = session.role(1).unwrap().position;
        assert!(
            (after[1] - held_pos[1]).abs() < 0.001
                && (after[0] - held_pos[0]).abs() < 0.001
                && (after[2] - held_pos[2]).abs() < 0.001,
            "blocked jump moved at {hz}"
        );
        assert!(
            !session.fpc_state(1).unwrap().grounded,
            "native stationary zero move lost grounding at {hz}"
        );
        // Do not send any new focus-key messages: the same held C must refocus after decay.
        for _ in 0..hz * 5 {
            now += dt;
            send(&mut session, yaw90, false);
            session.update(&players, &mut world, &mut server, &ready, now);
            let (f, l) = rpc_events(&mut server, now, &params);
            transition.extend(f);
            assert!(!l.contains(&lunge_state::TRIGGERED));
        }
        assert!(
            session.fpc_state(1).unwrap().grounded,
            "support restored at {hz}"
        );
        let released = transition
            .iter()
            .position(|x| !*x)
            .expect("false target RPC after blocked zero move");
        assert!(
            transition[released + 1..].contains(&true),
            "focus did not reengage while key held at {hz}"
        );
        assert_eq!(transition.last(), Some(&true));
        // Once refocused at the new ordinary orientation, a normal stationary Space starts
        // a real lunge, preserving the existing valid movement path.
        let ground_y = session.role(1).unwrap().position[1];
        send(&mut session, yaw90, true);
        now += dt;
        session.update(&players, &mut world, &mut server, &ready, now);
        assert!(!session.fpc_state(1).unwrap().grounded);
        assert!(session.role(1).unwrap().position[1] > ground_y + 0.001);
        // Simulation takeoff is immediate; Mirror may flush its RPC on a later frame.
        let (_, mut rpc) = rpc_events(&mut server, now, &params);
        let deadline = now + 0.1;
        while !rpc.contains(&lunge_state::TRIGGERED) && now < deadline {
            now += dt;
            session.update(&players, &mut world, &mut server, &ready, now);
            rpc.extend(rpc_events(&mut server, now, &params).1);
        }
        assert!(rpc.contains(&lunge_state::TRIGGERED), "valid lunge after refocus {hz}");
    }
}
