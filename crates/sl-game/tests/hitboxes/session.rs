use std::{path::Path, sync::Arc};

use super::*;
use crate::firearms::Backtrack;
use crate::inventory::item;
use crate::player::{PlayerConfig, PlayerFactory};
use crate::roles::role;
use crate::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use crate::waypoints::Waypoints;

#[test]
fn hitscan_uses_locomotion_poses_and_resets_on_teleport() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let [schema, identities, roles, poses] = [
        "schema/schema.json",
        "world/identities.json",
        "world/roles.json",
        "oracle-hitboxes/hitbox_poses.json",
    ]
    .map(|file| root.join(file));
    if [&schema, &identities, &roles, &poses]
        .iter()
        .any(|path| !path.exists())
    {
        eprintln!("skipped: need extracted player data and SLORACLE_HITBOXES capture");
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&schema).unwrap());
    let templates = sl_proto::Templates::load(&schema, &identities).unwrap();
    let factory =
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
    let roles: Vec<HumanRoleData> = serde_json::from_slice(&std::fs::read(roles).unwrap()).unwrap();
    let mut rng = rand::thread_rng();
    let mut session = Session::new(
        Default::default(),
        schema,
        RoleSpawnpoints::new(&roles, &sl_mapgen::Facility::default(), &mut rng),
        Waypoints::from_net_ids(vec![(1, [0.0; 3])]),
        None,
        20,
    );
    session.set_locomotion_poses(LocomotionPoses::parse(&std::fs::read(poses).unwrap()).unwrap());
    let mut players = Players::new(factory, "salt".into());
    let mut world = World::new();
    let mut server = MirrorServer::new(Default::default());
    for (conn, role) in [(1, role::FACILITY_GUARD), (2, role::CLASS_D)] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap();
        session.on_player_added(conn);
        session.set_role(conn, role, &players, &mut world, &mut server, 0.0, &mut rng);
    }
    let walk = session
        .spawnpoints
        .stats(i32::from(role::CLASS_D))
        .unwrap()
        .speeds
        .walk;
    let fpc = session.fpc.get_mut(&2).unwrap();
    fpc.movement_state = crate::motor::state::WALKING;
    fpc.rot_h = 0;
    fpc.grounded = true;
    session.history.remove(&2);
    let now = 1.1;
    let center = [0.0, 0.97, 0.0];
    for frame in 0..=66 {
        let time = f64::from(frame) / 60.0;
        session.record_position(2, [0.0, center[1], walk * (time - now) as f32], time);
        session.simulation_now = time;
        session.update_hitbox_motion(time, None);
    }
    session.roles.get_mut(&2).unwrap().position = center;
    let model = session.spawnpoints.model(i32::from(role::CLASS_D)).unwrap();
    let pose = session
        .current_pose(2, role::CLASS_D, now)
        .expect("regenerate roles.json and capture grounded walk phases");
    let direction = [0.0, 0.0, 1.0];
    let origin = [-0.25, 1.2, -5.0];
    assert!(
        model
            .raycast_in_pose(center, 0.0, pose, origin, direction, 10.0)
            .is_some()
    );
    assert!(
        model
            .raycast(center, 0.0, origin, direction, 10.0)
            .is_none()
    );
    let height = session.camera_height(1, role::FACILITY_GUARD);
    let shooter = [origin[0], origin[1] - height, origin[2]];
    let toy = session
        .waypoints
        .add_toy_waypoint(
            shooter,
            crate::geometry::yaw_rotation(90.0),
            [2.0; 3],
            10.0,
            false,
        )
        .unwrap();
    assert!(session.teleport(1, shooter, &mut server, now));
    let owner_position = session.waypoints.relative(shooter);
    assert_eq!(owner_position.waypoint, toy);
    let shot = Shot {
        serial: 1,
        item_type: item::GUN_FSP9,
        ammo_type: item::AMMO_9,
        bullets: 1,
        backtrack: Backtrack {
            owner_position,
            owner_rotation: session
                .waypoints
                .relative_rotation(toy, [0.0, 0.0, 0.0, 1.0]),
            target: 0,
            target_position: crate::waypoints::RelativePosition::NONE,
            created: now,
        },
        damage: 10.0,
        penetration: 100.0,
        full_damage_distance: 10.0,
        falloff_distance: 10.0,
        inaccuracy: 0.0,
        kind: ShotKind::default(),
    };
    let health = session.health(2).unwrap().health;
    session.fire(1, &shot, &players, &mut world, &mut server, now);
    let after_pose = session.health(2).unwrap().health;
    assert!(after_pose < health);

    assert!(session.teleport(2, center, &mut server, now));
    assert_eq!(
        session
            .recent_bounds(2, center, 0.4, now)
            .closest_point([0.0, center[1], -1.0]),
        center
    );
    session.fire(1, &shot, &players, &mut world, &mut server, now);
    assert_eq!(session.health(2).unwrap().health, after_pose);

    let update_pose = |session: &mut Session, now: f64, grounded: bool| {
        session.fpc.get_mut(&2).unwrap().grounded = grounded;
        session.record_position(2, center, now);
        session.simulation_now = now;
        session.update_hitbox_motion(now, None);
    };
    update_pose(&mut session, 2.0, true);
    update_pose(&mut session, 3.0, true);
    let idle = session
        .current_pose(2, role::CLASS_D, 3.0)
        .unwrap()
        .to_vec();
    update_pose(&mut session, 3.1, false);
    assert_eq!(session.hitbox_motion[&2].mode, Mode::StandingAirborne);
    update_pose(&mut session, 3.35, false);
    assert_ne!(session.current_pose(2, role::CLASS_D, 3.35).unwrap(), idle);
    update_pose(&mut session, 3.6, true);
    assert_eq!(session.hitbox_motion[&2].mode, Mode::StandingLanding(30));
    update_pose(&mut session, 3.85, true);
    assert_ne!(session.current_pose(2, role::CLASS_D, 3.85).unwrap(), idle);
    update_pose(&mut session, 5.6, true);
    assert_eq!(session.current_pose(2, role::CLASS_D, 5.6).unwrap(), idle);
    update_pose(&mut session, 5.7, false);
    assert_eq!(session.hitbox_motion[&2].mode, Mode::StandingAirborne);
    update_pose(&mut session, 7.7, true);
    assert_eq!(session.hitbox_motion[&2].mode, Mode::StandingLanding(120));
}

#[test]
fn shooter_backtrack_uses_recent_motion_and_requires_visibility_for_forecast() {
    use sl_physics::{Layers, PhysicsWorld, Shape, math::Affine};

    let mut session = super::super::view_yaw_tests::test_session();
    let owner = 1;
    let now = 1.0;
    let current = [0.0, 1.0, 0.0];
    // `MovementTracer.GenerateBounds(0.1)` quantizes to the single latest sample
    // (0.08 s cadence), and the forecast uses `Motor.Velocity` of the last frame.
    let tracer = session
        .backtrack_tracers
        .entry(owner)
        .or_insert_with(super::super::MovementTracerRing::new);
    tracer.record(0.8, [-1.0, 1.0, 0.0]);
    tracer.record(0.9, [-0.1, 1.0, 0.0]);
    let mut motor = super::super::movement::Motor::new(role::SCP_106, &Default::default(), now);
    motor.record_frame_velocity([-0.1, 1.0, 0.0], current, 0.05);
    session.motors.insert(owner, motor);

    let wall_group = 1;
    let wall = Affine([
        [0.1, 0.0, 0.0, 0.25],
        [0.0, 3.0, 0.0, 1.5],
        [0.0, 0.0, 1.0, 0.0],
    ]);
    session.physics = Some(PhysicsWorld::new(
        Layers {
            names: vec!["Default".to_owned()],
            collision_matrix: vec![1],
        },
        Vec::new(),
        vec![(Shape::Box, wall, 0, false, wall_group, 0)],
    ));

    let camera_height = 0.8;
    let old = session.backtrack_shooter(owner, current, camera_height, [-1.0, 1.0, 0.0], now);
    assert_eq!(old, [-0.1, 1.0, 0.0]);

    let forward = [0.5, 1.0, 0.0];
    let blocked = session.backtrack_shooter(owner, current, camera_height, forward, now);
    // No forecast without visibility: the claim clamps to the latest tracer sample.
    assert_eq!(blocked, [-0.1, 1.0, 0.0]);

    session
        .physics
        .as_mut()
        .unwrap()
        .set_group_enabled(wall_group, false);
    let visible = session.backtrack_shooter(owner, current, camera_height, forward, now);
    assert!((visible[0] - 0.3).abs() < 1e-5, "forecast {visible:?}");
    assert_eq!(visible[1..], current[1..]);
}

/// `BuckshotHitreg` damage divisor/cap, `DisruptorHitregModule` single-shot final
/// penetration divisor, and the rapid Disruptor handler, exercised through
/// `Session::fire` against extracted player data.
#[test]
fn buckshot_and_disruptor_hits_apply_the_original_damage_rules() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let [schema_path, identities_path, roles_path] = [
        "schema/schema.json",
        "world/identities.json",
        "world/roles.json",
    ]
    .map(|file| root.join(file));
    if [&schema_path, &identities_path, &roles_path]
        .iter()
        .any(|path| !path.exists())
    {
        eprintln!("skipped: extracted player data missing");
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&schema_path).unwrap());
    let templates = sl_proto::Templates::load(&schema, &identities_path).unwrap();
    let roles: Vec<HumanRoleData> =
        serde_json::from_slice(&std::fs::read(&roles_path).unwrap()).unwrap();

    // Fresh session: conn 1 = Scientist shooter at the origin facing +Z and tilted
    // down 15 degrees, conn 2/3 = victims downrange at torso height.
    let build = |victim_roles: [i8; 2]| {
        let factory =
            PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
        let mut rng = rand::thread_rng();
        let mut session = Session::new(
            Default::default(),
            schema.clone(),
            RoleSpawnpoints::new(&roles, &sl_mapgen::Facility::default(), &mut rng),
            Waypoints::from_net_ids(vec![(1, [0.0; 3])]),
            None,
            20,
        );
        let mut players = crate::players::Players::new(factory, "salt".into());
        let mut world = World::new();
        let mut server = MirrorServer::new(Default::default());
        for (conn, r) in [
            (1, role::SCIENTIST),
            (2, victim_roles[0]),
            (3, victim_roles[1]),
        ] {
            server.on_connected(conn, 0.0);
            players
                .on_add_player(&mut world, &mut server, conn, 0.0)
                .unwrap();
            session.on_player_added(conn);
            session.set_role(conn, r, &players, &mut world, &mut server, 0.0, &mut rng);
        }
        session.roles.get_mut(&1).unwrap().position = [0.0, 0.0, 0.0];
        session.roles.get_mut(&2).unwrap().position = [0.0, 0.9, 3.0];
        session.roles.get_mut(&3).unwrap().position = [0.0, 0.9, 5.0];
        (session, players, world, server)
    };
    // Horizontal shot: the camera sits at the shooter's eye height (about 0.63 m
    // above the role origin in this harness), crossing the victims' capsules.
    let tilted = [0.0, 0.0, 0.0, 1.0];
    let shot = |damage: f32, kind: ShotKind| Shot {
        serial: 1,
        item_type: item::GUN_COM15,
        ammo_type: item::AMMO_9,
        bullets: 1,
        backtrack: Backtrack {
            owner_position: crate::waypoints::RelativePosition::NONE,
            owner_rotation: tilted,
            target: 0,
            target_position: crate::waypoints::RelativePosition::NONE,
            created: 1.0,
        },
        damage,
        penetration: 100.0,
        full_damage_distance: 10.0,
        falloff_distance: 10.0,
        inaccuracy: 0.0,
        kind,
    };
    let health = |session: &Session, conn| session.health(conn).unwrap().health;

    // Buckshot: 90 base damage over MaxHits 2, 13 pellets on one target -> only the
    // first two pellets land, at 45 each.
    {
        let (mut session, players, mut world, mut server) = build([role::CLASS_D, role::CLASS_D]);
        let spec = crate::firearms::buckshot::ShotSpec {
            pattern: crate::firearms::buckshot::Pattern {
                pellets: vec![[0.0, 0.0]; 13],
                max_hits: 2,
                randomness: 0.0,
                overall_scale: 1.0,
            },
            spread_multiplier: 1.0,
            spread_predictability: 1.0,
        };
        let before = health(&session, 2);
        session.fire(
            1,
            &shot(90.0, ShotKind::Buckshot(spec)),
            &players,
            &mut world,
            &mut server,
            1.0,
        );
        let after = health(&session, 2);
        assert!(
            (before - after - 90.0).abs() < 0.5,
            "buckshot dealt {} (before {before}, after {after}), expected exactly 90",
            before - after
        );
    }

    // Disruptor single shot through two victims: both take damage/2 (final count),
    // not full then halved.
    {
        let (mut session, players, mut world, mut server) = build([role::CLASS_D, role::CLASS_D]);
        let before2 = health(&session, 2);
        let before3 = health(&session, 3);
        session.fire(
            1,
            &shot(
                100.0,
                ShotKind::Disruptor {
                    firing_state: crate::damage::disruptor_firing_state::FIRING_SINGLE,
                    radius: 1.0,
                    range: 0.0,
                    explosion: None,
                    division_per_target: 2.0,
                },
            ),
            &players,
            &mut world,
            &mut server,
            1.0,
        );
        assert!(
            (before2 - health(&session, 2) - 50.0).abs() < 0.5,
            "first beam target took {}, expected 50 (100 / 2^(2-1))",
            before2 - health(&session, 2)
        );
        assert!(
            (before3 - health(&session, 3) - 50.0).abs() < 0.5,
            "second beam target took {}, expected 50",
            before3 - health(&session, 3)
        );
    }

    // Disruptor rapid shot at SCP-049-2: `DisruptorDamageHandler` doubles zombie
    // damage (40 -> 80); a plain firearm handler would deal only 40.
    {
        let (mut session, players, mut world, mut server) = build([role::SCP_049_2, role::CLASS_D]);
        // The zombie's origin pose sits lower than a human's; centre it on the ray
        // and move the bystander out of the lane.
        session.roles.get_mut(&2).unwrap().position = [0.0, 0.6, 3.0];
        session.roles.get_mut(&3).unwrap().position = [10.0, 0.9, 5.0];
        let before = health(&session, 2);
        session.fire(
            1,
            &shot(
                40.0,
                ShotKind::Disruptor {
                    firing_state: crate::damage::disruptor_firing_state::FIRING_RAPID,
                    radius: 0.0,
                    range: 0.0,
                    explosion: None,
                    division_per_target: 1.0,
                },
            ),
            &players,
            &mut world,
            &mut server,
            1.0,
        );
        let dealt = before - health(&session, 2);
        assert!(
            (dealt - 80.0).abs() < 0.5,
            "rapid disruptor dealt {dealt} to SCP-049-2, expected 80 (2x zombie multiplier)"
        );
    }
}


#[test]
fn dropped_disruptor_uses_pickup_origin_without_a_live_owner_camera() {
    let mut session = super::super::view_yaw_tests::test_session();
    let players = Players::test_roster(&[(1, 10), (2, 20), (3, 30)]);
    let mut world = World::new();
    let mut server = MirrorServer::new(Default::default());
    session.config.friendly_fire = true;
    session.config.friendly_fire_multiplier = 1.0;
    session.order = vec![1, 2, 3];
    for (conn, role, position) in [
        (1, role::SPECTATOR, [100.0, 0.9, 0.0]),
        (2, role::CLASS_D, [0.0, 0.9, 3.0]),
        (3, role::CLASS_D, [100.0, 0.9, 3.0]),
    ] {
        session.roles.insert(conn, crate::roles::PlayerRole { role, position, ..Default::default() });
        session.fpc.insert(conn, Default::default());
        session.health.insert(conn, crate::damage::Health { health: 100.0, max_health: 100.0, ..Default::default() });
    }
    let footprint = crate::damage::Attacker {
        net_id: 10, player_id: 1, nickname: "Former holder".into(), role: role::SCIENTIST, unit_name_id: 0,
    };
    let shot = Shot {
        serial: 42, item_type: item::PARTICLE_DISRUPTOR, ammo_type: -1, bullets: 1,
        backtrack: Backtrack {
            owner_position: crate::waypoints::RelativePosition::NONE,
            owner_rotation: [0.0,0.0,0.0,1.0], target: 0,
            target_position: crate::waypoints::RelativePosition::NONE, created: 1.0,
        },
        damage: 20.0, penetration: 0.0, full_damage_distance: 10.0, falloff_distance: 10.0, inaccuracy: 0.0,
        kind: ShotKind::Disruptor {
            firing_state: crate::damage::disruptor_firing_state::FIRING_SINGLE,
            radius: 0.2, range: 20.0, explosion: None, division_per_target: 2.0,
        },
    };
    session.fire_ground_disruptor(1, &shot, [0.0,0.9,0.0], [0.0,0.0,1.0], [0.0,0.0,0.0,1.0], &footprint,
        &players, &mut world, &mut server, 1.0);
    assert_eq!(session.health(2).unwrap().health, 80.0);
    assert_eq!(session.health(3).unwrap().health, 100.0);
}
