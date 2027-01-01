//! Local synthetic high-speed movement parity through the ordinary Session movement entry point.
//! No combat target, game networking, actual facility path, or live process.
use mirror_proto::{NetworkWriter, message_id, unbatch, unpack};
use sl_game::{
    fpc::SyncData,
    geometry::{Vec3, dot, rotate, sub, yaw_rotation},
    motor::state,
    player::{PlayerConfig, PlayerFactory},
    players::Players,
    roles::role,
    scp939::Scp939Params,
    session::{Session, SessionConfig},
    spawnpoints::{HumanRoleData, RoleSpawnpoints},
    subroutines::SubroutineMessage,
    waypoints::Waypoints,
};
use sl_net::{MirrorServer, ServerConfig, world::World};
use sl_physics::{Layers, PhysicsWorld, Shape, TriangleMesh, data::ColliderFile, math::Affine};
use std::{path::PathBuf, sync::Arc};

const OVERRIDE: &str = "PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage";
const DT: f64 = 1.0 / 60.0;

#[derive(Clone, Debug)]
struct Frame {
    case: String,
    shape: String,
    yaw: f32,
    pitch: f32,
    tick: usize,
    before: Vec3,
    position: Vec3,
    grounded: bool,
}
fn load_frames(path: PathBuf) -> Vec<Frame> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .skip(1)
        .map(|line| {
            let c: Vec<_> = line.split(',').collect();
            assert_eq!(c.len(), 18);
            let f = |i: usize| c[i].parse::<f32>().unwrap();
            Frame {
                case: c[0].into(),
                shape: c[1].into(),
                yaw: f(2),
                pitch: f(3),
                tick: c[6].parse().unwrap(),
                before: [f(7), f(8), f(9)],
                position: [f(13), f(14), f(15)],
                grounded: c[16] == "1",
            }
        })
        .collect()
}
fn scene(frame: &Frame, data: &ColliderFile) -> PhysicsWorld {
    let layer = data
        .layers
        .iter()
        .position(|name| name == "Default")
        .unwrap() as u8;
    let q = yaw_rotation(frame.yaw);
    let point = |x, y, z| rotate(q, [x, y, z]);
    let box_at = |position, size, rotation| {
        (
            Shape::Box,
            Affine::from_pose(position, rotation).then(&Affine::scaling(size)),
            layer,
            false,
            0,
            0,
        )
    };
    let mut shapes = vec![box_at([0., -0.25, 0.], [48., 0.5, 48.], [0., 0., 0., 1.])];
    let mut meshes = Vec::new();
    match frame.shape.as_str() {
        "box" => shapes.push(box_at(point(1.6, 2., 0.), [0.2, 4., 30.], q)),
        "mesh" => {
            let mut verts = Vec::new();
            let mut tris = Vec::new();
            for i in -15..15 {
                let j = verts.len() as u32;
                let z = i as f32;
                verts.extend([
                    point(1.5, 0., z),
                    point(1.5, 0., z + 1.),
                    point(1.5, 4., z + 1.),
                    point(1.5, 4., z),
                ]);
                tris.extend([[j, j + 1, j + 2], [j, j + 2, j + 3]]);
            }
            meshes.push(TriangleMesh::new(verts, tris));
            shapes.push((Shape::Mesh(0), Affine::IDENTITY, layer, false, 0, 0));
        }
        "none" => {}
        other => panic!("unknown scene {other}"),
    }
    PhysicsWorld::new(
        Layers {
            names: data.layers.clone(),
            collision_matrix: data.collision_matrix.clone(),
        },
        meshes,
        shapes,
    )
}
fn drain_overrides(server: &mut MirrorServer, now: f64) -> usize {
    server.broadcast(now, |_| vec![]);
    let mut count = 0;
    while let Some(t) = server.poll_transmit() {
        for m in unbatch(&t.data).unwrap().1 {
            if t.conn == 1 && unpack(m).unwrap().0 == message_id(OVERRIDE) {
                count += 1;
            }
        }
    }
    count
}

#[test]
#[ignore = "requires admitted PB2 data and the clean Unity Cct939FlightParity CSV"]
fn pb2_scp939_ordinary_flight_tracks_native_wall_slide_without_correction() {
    let root = PathBuf::from(std::env::var_os("SLRUSTED_TEST_DATA").expect("admitted PB2 data"));
    let frame_path = PathBuf::from(
        std::env::var_os("SLRUSTED_CCT939_NATIVE").expect("native synthetic trajectory"),
    );
    let frames = load_frames(frame_path);
    assert_eq!(frames.len(), 1500);
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
    assert_eq!(schema.game_version.as_deref(), Some("15.0.0"));
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let roles: Vec<HumanRoleData> =
        serde_json::from_slice(&std::fs::read(root.join("world/roles.json")).unwrap()).unwrap();
    let params = Scp939Params::from_roles(&roles).expect("PB2 focus movement");
    let role_data = sl_game::spawnpoints::base_role(&roles, i32::from(role::SCP_939)).unwrap();
    let m = role_data.movement.as_ref().unwrap();
    assert!(
        (m.height - 1.875).abs() < 1e-5
            && (m.radius - 0.36).abs() < 1e-5
            && (m.step_offset - 0.22).abs() < 1e-5
            && (m.skin_width - 0.06).abs() < 1e-5
    );
    let data = ColliderFile::load(&root.join("world/colliders.json")).unwrap();
    let mut rng = rand::thread_rng();
    let mut failures = Vec::new();
    for case in frames.chunks_exact(100) {
        let first = &case[0];
        assert!(
            case.iter()
                .enumerate()
                .all(|(i, f)| f.case == first.case && f.tick == i)
        );
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let factory =
            PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
        let mut players = Players::new(factory, "local fixture".into());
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
        session.set_physics(scene(first, &data), &world);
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
        assert!(session.teleport(1, first.before, &mut server, 0.6));
        let rot_v = ((first.pitch + 88.) / 176. * 65535.).round() as u16;
        let rotation = (0, rot_v);
        let mut initial = NetworkWriter::new();
        SyncData {
            movement_state: state::WALKING,
            position: Some(session.waypoints.relative(first.before)),
            rotation: Some(rotation),
            custom: false,
        }
        .write(&mut initial);
        assert!(session.on_fpc_from_client(1, initial.as_bytes()));
        session.update(&players, &mut world, &mut server, &ready, 1.0);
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
        for i in 1..=180 {
            session.update(
                &players,
                &mut world,
                &mut server,
                &ready,
                1.0 + i as f64 * DT,
            );
        }
        assert!(
            session.fpc_state(1).unwrap().grounded,
            "initial support {}",
            first.case
        );
        let _ = drain_overrides(&mut server, 4.0);
        let start = session.role(1).unwrap().position;
        let normal = rotate(yaw_rotation(first.yaw), [1., 0., 0.]);
        let tangent = rotate(yaw_rotation(first.yaw), [0., 0., 1.]);
        let mut overrides = 0;
        let mut max_horizontal_error = 0.0_f32;
        let mut max_vertical_error = 0.0_f32;
        let mut premature_support = 0;
        let mut wall_cross = false;
        let mut final_native = case[20].position;
        for f in &case[20..] {
            let now = 4.0 + (f.tick - 19) as f64 * DT;
            let mut packet = NetworkWriter::new();
            // Fixed, prerecorded normal Unity character motion; no fabricated action targets.
            SyncData {
                movement_state: state::WALKING,
                position: Some(session.waypoints.relative(f.position)),
                rotation: None,
                custom: f.tick == 20,
            }
            .write(&mut packet);
            assert!(session.on_fpc_from_client(1, packet.as_bytes()));
            session.update(&players, &mut world, &mut server, &ready, now);
            overrides += drain_overrides(&mut server, now);
            let p = session.role(1).unwrap().position;
            let d = sub(p, f.position);
            max_horizontal_error = max_horizontal_error.max(d[0].hypot(d[2]));
            max_vertical_error = max_vertical_error.max(d[1].abs());
            if !f.grounded && session.fpc_state(1).unwrap().grounded {
                premature_support += 1;
            }
            wall_cross |= first.shape != "none" && dot(p, normal) >= 1.5;
            final_native = f.position;
            if f.grounded && f.tick > 20 {
                break;
            }
        }
        let after = session.role(1).unwrap().position;
        let expected_progress = dot(sub(final_native, case[20].before), tangent);
        let progress = dot(sub(after, start), tangent);
        let line = format!(
            "{} overrides={overrides} premature_support={premature_support} max_h={max_horizontal_error:.4} max_y={max_vertical_error:.4} progress={progress:.4} native={expected_progress:.4} wall_cross={wall_cross}",
            first.case
        );
        eprintln!("{line}");
        if overrides > 0
            || wall_cross
            || (expected_progress > 0.5 && progress < expected_progress * 0.8)
        {
            failures.push(line);
        }
    }
    assert!(
        failures.is_empty(),
        "ordinary native wall-flight deviations: {failures:#?}"
    );
}
