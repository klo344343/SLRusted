//! Local synthetic high-speed movement parity through the ordinary Session movement entry point.
//! No combat target, game networking, actual facility path, or live process.
use mirror_proto::{NetworkWriter, message_id, unbatch, unpack};
use sl_game::{
    fpc::SyncData,
    geometry::{Vec3, dot, multiply, rotate, sub, yaw_rotation},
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
        "box" | "corner_box" | "wall_step" | "wall_ramp" => {
            shapes.push(box_at(point(1.6, 2., 0.), [0.2, 4., 30.], q))
        }
        "mesh" | "corner_mixed" => {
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
    if matches!(frame.shape.as_str(), "corner_box" | "corner_mixed") {
        // Same perpendicular cap as the clean Unity L-junction, at local z=2.0.
        shapes.push(box_at(point(0., 2., 2.1), [12., 4., 0.2], q));
    }
    if frame.shape == "wall_step" {
        // Step surface begins at z=.4 with an 18cm rise, below the authored step offset.
        shapes.push(box_at(point(0., 0.09, 8.4), [12., 0.18, 16.], q));
    }
    if frame.shape == "wall_ramp" {
        // Match the native 8-degree walkable ramp's top plane and authored box thickness.
        let angle = 8.0_f32.to_radians();
        let (sin, cos) = angle.sin_cos();
        let (sh, ch) = (-0.5 * angle).sin_cos();
        let rotation = multiply(q, [sh, 0., 0., ch]);
        let center = point(0., sin * 6. - 0.1 * cos, 0.4 + cos * 6. + 0.1 * sin);
        shapes.push(box_at(center, [12., 0.2, 12.], rotation));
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

/// Stable client samples are produced by Unity at 60Hz. The server may consume them at a
/// different ordinary owner-frame cadence; do not generate/interpolate extra client positions.
#[derive(Clone, Copy, Debug)]
enum OwnerCadence {
    Fixed60,
    Fixed190,
    Jitter190,
}
impl OwnerCadence {
    fn dt(self, tick: usize) -> f64 {
        match self {
            Self::Fixed60 => DT,
            Self::Fixed190 => 1.0 / 190.0,
            Self::Jitter190 => [0.0048, 0.0051, 0.0066, 0.0054, 0.0049, 0.0057, 0.0050][tick % 7],
        }
    }
}

/// Both extensions replay the same ordinary movement entry point as the first fixture. Network
/// I/O remains in memory. All source geometry is synthetic, and there is no second character.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplayFamily {
    Wall,
    Corner,
    ElevatedSupport,
}

fn replay_at_owner_cadence(frames: &[Frame], cadences: &[OwnerCadence], family: ReplayFamily) {
    let corner = family == ReplayFamily::Corner;
    let support = family == ReplayFamily::ElevatedSupport;
    let root = PathBuf::from(std::env::var_os("SLRUSTED_TEST_DATA").expect("admitted PB2 data"));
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
    let mut tested = 0;
    for case in frames.chunks_exact(100) {
        let first = &case[0];
        assert!(
            case.iter()
                .enumerate()
                .all(|(i, f)| f.case == first.case && f.tick == i)
        );
        // At non-60Hz include all neutral-pitch controls and both ordinary endpoint-pitch
        // oblique slides. Corner fixture runs every case independently.
        if family == ReplayFamily::Wall && first.pitch != 0.0 && !first.case.starts_with("oblique_")
        {
            continue;
        }
        let native_land = case
            .iter()
            .find(|f| f.tick > 20 && f.grounded)
            .expect("native flight must land");
        assert!(!case[20].grounded, "native launch {}", first.case);
        let native_land_at = 4.0 + (native_land.tick - 19) as f64 * DT;
        let native_launch_at = 4.0 + DT;
        let native_duration = native_land_at - native_launch_at;
        let normal = rotate(yaw_rotation(first.yaw), [1., 0., 0.]);
        let tangent = rotate(yaw_rotation(first.yaw), [0., 0., 1.]);
        if corner {
            assert!(matches!(
                first.shape.as_str(),
                "corner_box" | "corner_mixed"
            ));
            // Native must actually have reached both walls before landing, not merely flown
            // somewhere near the corner. Both authored wall front faces are known.
            assert!(
                dot(native_land.position, normal) > 1.0 && dot(native_land.position, tangent) > 1.5,
                "native corner not reached: {}",
                first.case
            );
        }
        if support {
            assert!(matches!(first.shape.as_str(), "wall_step" | "wall_ramp"));
            // Fail closed rather than treating an ordinary floor landing as a support test.
            assert!(
                native_land.position[1] > first.before[1] + 0.08
                    && dot(native_land.position, normal) > 1.0,
                "native elevated support/side wall not reached: {}",
                first.case
            );
        }
        for &cadence in cadences {
            tested += 1;
            let mut server = MirrorServer::new(ServerConfig::default());
            let mut world = World::new();
            let factory =
                PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
            let mut players = Players::new(factory, "local cadence fixture".into());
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
            let mut initial = NetworkWriter::new();
            SyncData {
                movement_state: state::WALKING,
                position: Some(session.waypoints.relative(first.before)),
                rotation: Some((0, rot_v)),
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
            let mut now = 4.0;
            let mut next = 20;
            let mut latest = case[19].position;
            let mut launch_at = None;
            let mut landed_at = None;
            let mut overrides = 0;
            let mut penetration = false;
            let mut max_horizontal_error = 0.0_f32;
            let mut max_vertical_error = 0.0_f32;
            // Endpoint comparison is after the ordinary native landing and a few stable
            // follow packets; keep advancing independently of whether server already landed.
            for i in 0..512 {
                now += cadence.dt(i);
                while next < case.len() && 4.0 + (case[next].tick - 19) as f64 * DT <= now + 1e-9 {
                    let f = &case[next];
                    let mut packet = NetworkWriter::new();
                    SyncData {
                        movement_state: state::WALKING,
                        position: Some(session.waypoints.relative(f.position)),
                        rotation: None,
                        custom: f.tick == 20,
                    }
                    .write(&mut packet);
                    assert!(session.on_fpc_from_client(1, packet.as_bytes()));
                    latest = f.position;
                    next += 1;
                }
                session.update(&players, &mut world, &mut server, &ready, now);
                overrides += drain_overrides(&mut server, now);
                let grounded = session.fpc_state(1).unwrap().grounded;
                if next > 20 && !grounded && launch_at.is_none() {
                    launch_at = Some(now);
                }
                if grounded && launch_at.is_some() && landed_at.is_none() {
                    landed_at = Some(now);
                }
                let p = session.role(1).unwrap().position;
                let d = sub(p, latest);
                max_horizontal_error = max_horizontal_error.max(d[0].hypot(d[2]));
                max_vertical_error = max_vertical_error.max(d[1].abs());
                // A CharacterController may recover contact within its authored skinWidth.
                // Do not demand mathematical zero overlap; forbid penetration beyond that
                // skin and a 5mm fixture tolerance, on each independent wall.
                if first.shape != "none" {
                    penetration |= dot(p, normal) > 1.5 - 0.36 + 0.06 + 0.005;
                }
                if corner {
                    penetration |= dot(p, tangent) > 2.0 - 0.36 + 0.06 + 0.005;
                }
                if now >= native_land_at + 0.15 {
                    break;
                }
            }
            let final_p = session.role(1).unwrap().position;
            let final_d = sub(final_p, native_land.position);
            let final_h = final_d[0].hypot(final_d[2]);
            let final_y = final_d[1].abs();
            // Verify actual support, not only a similar y coordinate. For the elevated case
            // compute the top plane from the synthetic scene and allow authored skin recovery.
            let support_penetration = if support {
                let z = dot(final_p, tangent);
                let top = if first.shape == "wall_step" {
                    0.18
                } else {
                    (z - 0.4) * 8.0_f32.to_radians().tan()
                };
                z < 0.4
                    || final_p[1] - 1.875 / 2.0 < top - 0.065
                    || !session.fpc_state(1).unwrap().grounded
            } else {
                false
            };
            let flight = launch_at.zip(landed_at).map(|(a, b)| b - a);
            let end_error = landed_at.map(|b| (b - native_land_at).abs());
            let line = format!(
                "{} {:?}: server_dt_end={:?} native={native_duration:.5} landing_phase={end_error:?} overrides={overrides} penetration={penetration} support_penetration={support_penetration} max_h={max_horizontal_error:.4} max_y={max_vertical_error:.4} final_h={final_h:.4} final_y={final_y:.4}",
                first.case, cadence, flight
            );
            eprintln!("{line}");
            // At 60Hz the comparison can be off by a native frame plus an owner step; 50ms
            // is intentionally larger than this discrete cadence margin, not a game threshold.
            if overrides > 0
                || penetration
                || flight.is_none_or(|t| (t - native_duration).abs() > 0.05)
                || end_error.is_none_or(|t| t > 0.05)
                || final_h > 0.35
                || (support && final_y > 0.12)
                || support_penetration
            {
                failures.push(line);
            }
        }
    }
    let expected = (if family == ReplayFamily::Wall { 7 } else { 6 }) * cadences.len();
    assert_eq!(tested, expected, "fixture must not silently skip cases");
    assert!(
        failures.is_empty(),
        "ordinary native cadence/corner flight deviations: {failures:#?}"
    );
}

#[test]
#[ignore = "requires admitted PB2 data and the existing native-run17 flight CSV"]
fn pb2_scp939_ordinary_flight_at_high_and_variable_owner_cadence() {
    let frames = load_frames(PathBuf::from(
        std::env::var_os("SLRUSTED_CCT939_NATIVE").expect("native-run17 CSV"),
    ));
    assert_eq!(frames.len(), 1500);
    replay_at_owner_cadence(
        &frames,
        &[OwnerCadence::Fixed190, OwnerCadence::Jitter190],
        ReplayFamily::Wall,
    );
}

#[test]
#[ignore = "requires admitted PB2 data and the clean Unity Cct939CornerParity CSV"]
fn pb2_scp939_ordinary_flight_lands_at_box_and_mixed_wall_corners() {
    let frames = load_frames(PathBuf::from(
        std::env::var_os("SLRUSTED_CCT939_CORNER_NATIVE").expect("native corner CSV"),
    ));
    assert_eq!(frames.len(), 600);
    replay_at_owner_cadence(&frames, &[OwnerCadence::Fixed60], ReplayFamily::Corner);
}

#[test]
#[ignore = "requires admitted PB2 data and the existing native-run18 corner CSV"]
fn pb2_scp939_ordinary_corner_landing_at_high_and_variable_owner_cadence() {
    let frames = load_frames(PathBuf::from(
        std::env::var_os("SLRUSTED_CCT939_CORNER_NATIVE").expect("native-run18 corner CSV"),
    ));
    assert_eq!(frames.len(), 600);
    replay_at_owner_cadence(
        &frames,
        &[OwnerCadence::Fixed190, OwnerCadence::Jitter190],
        ReplayFamily::Corner,
    );
}

#[test]
#[ignore = "requires admitted PB2 data and clean Unity Cct939SupportParity CSV"]
fn pb2_scp939_ordinary_flight_lands_on_wall_adjacent_step_and_ramp() {
    let frames = load_frames(PathBuf::from(
        std::env::var_os("SLRUSTED_CCT939_SUPPORT_NATIVE").expect("native support CSV"),
    ));
    assert_eq!(frames.len(), 600);
    replay_at_owner_cadence(
        &frames,
        &[OwnerCadence::Fixed60, OwnerCadence::Jitter190],
        ReplayFamily::ElevatedSupport,
    );
}
