//! Exercise throw requests, the pickup wire state, timed detonation and cover.

use std::{path::Path, sync::Arc};

use mirror_proto::{
    Message, NetworkReader, NetworkWriter, function_hash, message_id, unbatch, unpack,
};
use sl_game::{
    doors::Doors,
    grenades,
    inventory::{Inventories, ItemData, item},
    player::{PlayerConfig, PlayerFactory},
    players::Players,
    roles::role,
    session::{Session, SessionConfig},
    spawnpoints::{HumanRoleData, RoleSpawnpoints},
    waypoints::{RelativePosition, Waypoints},
};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::{MirrorServer, ServerConfig, world::World};
use sl_physics::{Layers, PhysicsWorld, Shape, math::Affine};

fn request(serial: u16, action: u8, pose: RelativePosition) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u16(serial).write_u8(action);
    if matches!(action, 1 | 2) {
        w.write_bytes(&[0, 0, 0, 127]);
        pose.write(&mut w);
        for _ in 0..3 {
            w.write_f32(0.0);
        }
    }
    w.into_bytes()
}

#[test]
fn priming_bouncing_cover_and_fuses() {
    run_grenades(false);
}

#[test]
fn rapier_projectiles_use_one_solver_and_he_pushes_only_uncovered_pickups() {
    run_grenades(true);
}

fn run_grenades(rapier: bool) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/roles.json",
        "world/items.json",
    ]
    .map(|p| root.join(p));
    if paths.iter().any(|p| !p.exists()) {
        return;
    }
    let items_json = std::fs::read_to_string(&paths[4]).unwrap();
    // Existing extractions remain usable. Run the current asset extractor for this fixture.
    if !items_json.contains("\"throwable\"") {
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
    let items = ItemData::parse(&items_json).unwrap();
    let mut rng = rand::thread_rng();
    let waypoints = Waypoints::from_net_ids(vec![(100, [0.0; 3])]);
    let mut session = Session::new(
        SessionConfig::default(),
        schema.clone(),
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        waypoints.clone(),
        None,
        20,
    );
    session.set_inventories(Inventories::new(items));
    assert!(session.set_grenade_templates(&templates) >= 2);
    let layers = Layers {
        names: vec!["Default".into(), "Grenade".into()],
        collision_matrix: vec![3, 3],
    };
    let floor = Affine([
        [100.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, -0.5],
        [0.0, 0.0, 100.0, 0.0],
    ]);
    let wall = Affine([
        [0.4, 0.0, 0.0, 1.5],
        [0.0, 5.0, 0.0, 2.5],
        [0.0, 0.0, 30.0, 0.0],
    ]);
    let colliders = root.join("world/colliders.json");
    if rapier {
        use sl_physics::data::{ColliderFile, WorldBuilder};
        if !colliders.exists() {
            return;
        }
        let mut data = ColliderFile::load(&colliders).unwrap();
        assert!(data.dynamics.is_some(), "regenerate colliders.json");
        let layer = data
            .layers
            .iter()
            .position(|name| name == "Default")
            .unwrap();
        let colliders = [floor, wall].map(|transform| {
            let matrix = transform.0.as_flattened();
            serde_json::from_value(serde_json::json!({
                "layer": layer, "matrix": matrix, "shape": "box", "center": [0,0,0],
                "size": [1,1,1], "identity": null, "path": "fixture"
            }))
            .unwrap()
        });
        data.prefabs
            .insert("test:grenades".into(), colliders.into());
        let mut builder = WorldBuilder::new(&data);
        builder
            .add_prefab("test:grenades", [0.0; 3], [0.0, 0.0, 0.0, 1.0], 0, |_| 0)
            .unwrap();
        session.set_physics(builder.build_with_dynamics().unwrap(), &World::new());
    } else {
        session.set_physics(
            PhysicsWorld::new(
                layers,
                vec![],
                vec![
                    (Shape::Box, floor, 0, false, 0, 0),
                    (Shape::Box, wall, 0, false, 0, 0),
                ],
            ),
            &World::new(),
        );
    }
    let door_schema = schema.clone();
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let mut players = Players::new(
        PlayerFactory::new(schema, &templates, PlayerConfig::default(), 0).unwrap(),
        "salt".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    for (conn, role, position) in [
        (1, role::CLASS_D, [0.0, 1.0, 0.0]),
        (2, role::SCIENTIST, [0.0, 1.0, 6.0]),
        (3, role::SCIENTIST, [3.0, 1.0, 6.0]),
        (4, role::CLASS_D, [0.5, 1.0, 6.0]),
    ] {
        server.on_connected(conn, 0.0);
        world.on_ready(&mut server, conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
        session.set_role(conn, role, &players, &mut world, &mut server, 0.0, &mut rng);
        assert!(session.teleport(conn, position, &mut server, 0.0));
    }
    let grenade_id = |world: &World, prefab| {
        let asset = templates
            .prefabs
            .values()
            .find(|t| t.object == prefab)
            .unwrap()
            .asset_id;
        world
            .objects()
            .find(|(_, o)| o.asset_id == asset)
            .map(|(id, _)| id)
    };
    let intensity = |world: &World, conn, script| {
        let component = players
            .factory
            .component_index("PlayerEffectsController")
            .unwrap() as usize;
        let index = players.factory.effect_index(script).unwrap();
        world
            .get(players.get(conn).unwrap().net_id)
            .unwrap()
            .components[component]
            .state()
            .lists[0]
            .items()[index][0]
    };
    let pose = waypoints.relative([0.0, 1.6, 0.0]);
    let send = |session: &mut Session,
                world: &mut World,
                server: &mut MirrorServer,
                conn,
                serial,
                action,
                now| {
        assert!(session.on_throwable(
            conn,
            &request(serial, action, pose),
            &players,
            world,
            server,
            now
        ));
    };
    let give_and_select =
        |session: &mut Session, world: &mut World, server: &mut MirrorServer, item, now| {
            let inv = session.inventories_mut().unwrap();
            inv.give(1, item, 1, &players, world, server, now);
            let serial = inv
                .items(1)
                .into_iter()
                .find(|&(_, t)| t == item)
                .unwrap()
                .0;
            assert!(
                inv.select(1, &serial.to_le_bytes(), &players, world)
                    .is_some()
            );
            serial
        };
    let mut last_update = 0.0;
    let mut advance =
        |session: &mut Session, world: &mut World, server: &mut MirrorServer, now: f64| {
            if rapier && last_update > 0.0 {
                while last_update + 0.02 < now {
                    last_update += 0.02;
                    session.update(&players, world, server, &[], last_update);
                }
            }
            session.update(&players, world, server, &[], now);
            last_update = now;
        };

    let flash = give_and_select(
        &mut session,
        &mut world,
        &mut server,
        item::GRENADE_FLASH,
        0.1,
    );
    send(&mut session, &mut world, &mut server, 2, flash, 0, 0.2);
    send(&mut session, &mut world, &mut server, 1, flash, 1, 0.3);
    assert!(grenade_id(&world, "FlashbangProjectile").is_none());
    send(&mut session, &mut world, &mut server, 1, flash, 0, 1.0);
    send(&mut session, &mut world, &mut server, 1, flash, 1, 1.4);
    assert!(grenade_id(&world, "FlashbangProjectile").is_none());
    send(&mut session, &mut world, &mut server, 1, flash, 3, 2.0);
    assert!(
        session
            .inventories_mut()
            .unwrap()
            .select(1, &[0, 0], &players, &mut world)
            .is_none()
    );
    advance(&mut session, &mut world, &mut server, 3.7);
    assert!(
        session
            .inventories()
            .unwrap()
            .items(1)
            .contains(&(flash, item::GRENADE_FLASH))
    );
    assert!(
        session
            .inventories_mut()
            .unwrap()
            .select(1, &[0, 0], &players, &mut world)
            .is_some()
    );
    assert!(
        session
            .inventories_mut()
            .unwrap()
            .select(1, &flash.to_le_bytes(), &players, &mut world)
            .is_some()
    );

    send(&mut session, &mut world, &mut server, 1, flash, 0, 4.0);
    advance(&mut session, &mut world, &mut server, 4.99);
    send(&mut session, &mut world, &mut server, 1, flash, 1, 5.0);
    let flash_id = grenade_id(&world, "FlashbangProjectile").unwrap();
    let object = world.get(flash_id).unwrap();
    let flash_template = &templates.prefabs[&object.asset_id];
    let fuse_component = flash_template
        .behaviours
        .iter()
        .position(|b| b.sync_var_index("_syncTargetTime").is_some())
        .unwrap();
    let fuse_var = flash_template.behaviours[fuse_component]
        .sync_var_index("_syncTargetTime")
        .unwrap();
    let vars = &object.components[fuse_component].state().sync_vars;
    assert!(NetworkReader::new(vars.get(fuse_var)).read_f64().unwrap() > 5.0);
    assert_ne!(
        vars.dirty_bits() & (1 << fuse_var),
        0,
        "activation publishes the fuse after the spawn"
    );
    send(&mut session, &mut world, &mut server, 1, flash, 2, 5.1);
    assert_eq!(grenade_id(&world, "FlashbangProjectile"), Some(flash_id));
    let origin = world.get(flash_id).unwrap().position;
    assert!(origin[1] > 1.0 && origin[1] < 2.0);
    if rapier {
        let sim = session.physics().unwrap().dynamics().unwrap();
        assert_eq!(sim.body_count(), 1);
        assert!(sim.motion(flash_id).is_some());

        // The spawn's physics list sends sequence zero. PickupStandardPhysics immediately
        // publishes its first active sample, then rate limits subsequent motion RPCs.
        advance(&mut session, &mut world, &mut server, 5.02);
        let rpc_hash = function_hash(sl_game::pickups::PHYSICS_RPC);
        let has_motion = |server: &mut MirrorServer, now| {
            server.broadcast(now, |_| Vec::new());
            let mut found = false;
            while let Some(tx) = server.poll_transmit() {
                for bytes in unbatch(&tx.data).unwrap().1 {
                    found |= matches!(Message::decode(bytes).unwrap(), Some(Message::Rpc(call))
                        if call.net_id == flash_id && call.function_hash == rpc_hash);
                }
            }
            found
        };
        assert!(has_motion(&mut server, 5.02), "first active motion RPC");
        advance(&mut session, &mut world, &mut server, 5.15);
        assert!(
            !has_motion(&mut server, 5.15),
            "next sample is still throttled"
        );
    }
    advance(&mut session, &mut world, &mut server, 5.5);
    assert!(world.get(flash_id).unwrap().position[2] > 1.0);
    advance(&mut session, &mut world, &mut server, 6.0);
    assert!(session.inventories().unwrap().items(1).is_empty());
    advance(&mut session, &mut world, &mut server, 7.79);
    let flash_pos = world.get(flash_id).unwrap().position;
    assert!(
        flash_pos[1] >= 0.0,
        "flashbang bounced on the floor: {flash_pos:?}"
    );
    assert!(session.teleport(2, [0.0, 1.0, flash_pos[2] - 1.0], &mut server, 7.79));
    assert!(session.teleport(3, [3.0, 1.0, flash_pos[2] - 1.0], &mut server, 7.79));
    assert!(session.teleport(4, [0.5, 1.0, flash_pos[2] - 1.0], &mut server, 7.79));
    advance(&mut session, &mut world, &mut server, 7.81);
    assert!(world.get(flash_id).is_none());
    if rapier {
        assert_eq!(
            session.physics().unwrap().dynamics().unwrap().body_count(),
            0
        );
    }
    assert_eq!(intensity(&world, 2, "CustomPlayerEffects.Flashed"), 1);
    assert_eq!(intensity(&world, 2, "CustomPlayerEffects.Deafened"), 1);
    assert_eq!(intensity(&world, 3, "CustomPlayerEffects.Flashed"), 0);
    assert_eq!(intensity(&world, 4, "CustomPlayerEffects.Flashed"), 0);
    assert_eq!(session.health(2).unwrap().health, 100.0);
    advance(&mut session, &mut world, &mut server, 14.0);
    assert_eq!(intensity(&world, 2, "CustomPlayerEffects.Flashed"), 0);

    let he = give_and_select(
        &mut session,
        &mut world,
        &mut server,
        item::GRENADE_HE,
        15.0,
    );
    send(&mut session, &mut world, &mut server, 1, he, 0, 15.0);
    send(&mut session, &mut world, &mut server, 1, he, 1, 16.0);
    let he_id = grenade_id(&world, "HegProjectile").unwrap();
    advance(&mut session, &mut world, &mut server, 19.49);
    let he_pos = world.get(he_id).unwrap().position;
    assert!(he_pos[1] >= 0.0, "HE bounced on the floor: {he_pos:?}");
    assert!(session.teleport(2, [0.0, 1.0, he_pos[2] - 1.0], &mut server, 19.49));
    assert!(session.teleport(3, [3.0, 1.0, he_pos[2] - 1.0], &mut server, 19.49));
    assert!(session.teleport(4, [0.5, 1.0, he_pos[2] - 1.0], &mut server, 19.49));
    if rapier {
        use sl_mapgen::pickups::{PickupSource, SpawnedPickup};
        let items: serde_json::Value = serde_json::from_str(&items_json).unwrap();
        let asset = items["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["item_type"].as_i64() == Some(i64::from(item::MEDKIT)))
            .unwrap()["pickup"]["asset_id"]
            .as_u64()
            .unwrap() as u32;
        session.add_pickup_template(item::MEDKIT, templates.prefabs[&asset].clone(), Some(1.0));
        let mut place = |x| {
            session
                .place_pickup(
                    &SpawnedPickup {
                        item_type: item::MEDKIT,
                        position: [x, 0.4, he_pos[2]],
                        rotation: [0.0, 0.0, 0.0, 1.0],
                        weight: Some(1.0),
                        locked: false,
                        source: PickupSource::Spawnpoint("test".into()),
                        deferred: None,
                    },
                    &mut world,
                    &mut server,
                    19.49,
                )
                .unwrap()
        };
        let unblocked = place(-0.5);
        let behind_wall = place(2.5);
        advance(&mut session, &mut world, &mut server, 19.51);
        assert!(world.get(he_id).is_none());
        let sim = session.physics().unwrap().dynamics().unwrap();
        assert!(sim.motion(he_id).is_none());
        let exposed = sim.motion(unblocked).unwrap();
        let covered = sim.motion(behind_wall).unwrap();
        assert!(exposed.velocity[0] < -0.1, "{exposed:?}");
        assert!(covered.velocity[0].abs() < 0.01, "{covered:?}");
        return;
    }
    // The blast also damages the window and the damageable door next to it.
    let window_template = templates
        .nested
        .values()
        .find(|t| {
            t.behaviour_index("MapGeneration.Spawnables.BreakableGlass")
                .is_some()
        })
        .unwrap()
        .clone();
    let window_id = world.spawn(
        &mut server,
        sl_game::objects::instantiate(&window_template),
        None,
        19.49,
    );
    session.register_facility_object(
        window_id,
        &window_template,
        he_pos,
        [0.0, 0.0, 0.0, 1.0],
        None,
        &mut world,
    );
    let door_template = templates
        .nested
        .values()
        .filter_map(|template| {
            let health = template.behaviours.iter().find_map(|b| {
                let door = b.door.as_ref()?;
                (door.damageable
                    && b.sync_var_index("_destroyed").is_some()
                    && door.ignored_damage_sources
                        & u32::from(sl_game::doors::damage_type::GRENADE)
                        == 0)
                    .then_some(door.max_health)
                    .flatten()
            })?;
            Some((template, health))
        })
        .min_by(|(a, hp_a), (b, hp_b)| hp_a.total_cmp(hp_b).then_with(|| a.object.cmp(&b.object)))
        .unwrap()
        .0
        .clone();
    let door_id = world.spawn(
        &mut server,
        sl_game::objects::instantiate(&door_template),
        None,
        19.49,
    );
    let mut doors = Doors::new(door_schema);
    doors.add(door_id, &door_template, he_pos, [0.0, 0.0, 0.0, 1.0]);
    session.set_door_targets(doors.damageable_components());
    // A door-shaped collider beside the blast (clear of the projectile and of the cover the
    // players behind it rely on), so the explosion's overlap finds the door.
    let door_box = Affine([
        [1.0, 0.0, 0.0, he_pos[0] - 2.0],
        [0.0, 2.0, 0.0, he_pos[1]],
        [0.0, 0.0, 0.1, he_pos[2]],
    ]);
    session.set_physics(
        PhysicsWorld::new(
            Layers {
                names: vec!["Default".into(), "Grenade".into()],
                collision_matrix: vec![3, 3],
            },
            vec![],
            vec![
                (Shape::Box, floor, 0, false, 0, 0),
                (Shape::Box, wall, 0, false, 0, 0),
                (Shape::Box, door_box, 0, false, door_id, 0),
            ],
        ),
        &world,
    );
    session.update(&players, &mut world, &mut server, &[], 19.51);
    let component = window_template
        .behaviour_index("MapGeneration.Spawnables.BreakableGlass")
        .unwrap();
    let is_broken = window_template.behaviours[component]
        .sync_var_index("_isBroken")
        .unwrap();
    assert_eq!(
        world.get(window_id).unwrap().components[component]
            .state()
            .sync_vars
            .get(is_broken),
        &[1],
        "the blast broke the window"
    );
    session.flush_door_ops(&mut world, &mut doors);
    assert_eq!(
        doors
            .open_states(&world)
            .into_iter()
            .find(|(net_id, _)| *net_id == door_id)
            .map(|(_, open)| open),
        Some(true),
        "the blast destroyed the door"
    );
    assert!(world.get(he_id).is_none());
    assert_eq!(session.role(2).unwrap().role, role::SPECTATOR);
    assert_eq!(session.health(3).unwrap().health, 100.0);
    assert_eq!(session.health(4).unwrap().health, 100.0);

    server.broadcast(19.52, |_| Vec::new());
    let mut blasts = Vec::new();
    let mut snapshots = 0;
    while let Some(tx) = server.poll_transmit() {
        if tx.conn != 3 {
            continue;
        }
        for message in unbatch(&tx.data).unwrap().1 {
            let (id, payload) = unpack(message).unwrap();
            if id == message_id(grenades::EXPLOSION) {
                let mut r = NetworkReader::new(payload);
                blasts.push(r.read_u8().unwrap());
                let rel = RelativePosition::read(&mut r).unwrap();
                assert_eq!(rel.waypoint, pose.waypoint);
                assert_eq!(r.remaining(), 0);
            }
            if let Ok(Some(Message::Rpc(call))) = Message::decode(message)
                && call.function_hash == function_hash(grenades::PHYSICS_RPC)
            {
                snapshots += 1;
            }
        }
    }
    assert_eq!(blasts, [item::GRENADE_FLASH as u8, item::GRENADE_HE as u8]);
    assert!(snapshots >= 2, "both throws sent an active motion RPC");
    // Idle scales rigidbody integration; TimeGrenade.TargetTime remains NetworkTime.
    let slow = give_and_select(
        &mut session,
        &mut world,
        &mut server,
        item::GRENADE_FLASH,
        20.0,
    );
    send(&mut session, &mut world, &mut server, 1, slow, 0, 20.0);
    send(&mut session, &mut world, &mut server, 1, slow, 1, 21.0);
    let slow_id = grenade_id(&world, "FlashbangProjectile").unwrap();
    let origin = world.get(slow_id).unwrap().position;
    session.update(&players, &mut world, &mut server, &[], 21.0);
    session.update_with_simulation(&players, &mut world, &mut server, &[], 22.0, 21.01, 0.01);
    let moved = world.get(slow_id).unwrap().position;
    assert!(
        (moved[2] - origin[2]).abs() < 0.5,
        "idle flight advanced too far: {moved:?}"
    );
    assert!(
        (moved[1] - origin[1]).abs() < 0.1,
        "idle gravity advanced too far: {moved:?}"
    );
    session.update_with_simulation(
        &players,
        &mut world,
        &mut server,
        &[],
        23.81,
        21.0281,
        0.0181,
    );
    assert!(
        world.get(slow_id).is_none(),
        "network-time fuse must still detonate during idle"
    );
}
