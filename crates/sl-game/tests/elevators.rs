//! Elevators of a generated facility: a chamber per group with floor doors, one floor door open
//! where it stands; a call from the floor it is at sends it to the next floor (doors close, it
//! travels, the next door opens), and positions inside it are relative to its waypoint. Needs the
//! extracted data (skipped otherwise).

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{
    Message, NetworkReader, NetworkWriter, function_hash, message_id, unbatch, unpack,
};
use rand::{SeedableRng, rngs::StdRng};
use sl_game::collision::{ELEVATOR_OWNER, Extras, build_collisions};
use sl_game::doors::Doors;
use sl_game::elevators::{ElevatorData, Elevators, Sequence};
use sl_game::geometry::{add, length, multiply, sub, yaw_of, yaw_rotation};
use sl_game::grenades;
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::map::{apply_spawn_state, map_objects};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::{RelativePosition, Waypoints};
use sl_mapgen::pickups::{PickupSource, SpawnedPickup};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};
use sl_physics::{Filter, data::ColliderFile};

const ROTATION: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
const THROWER: i32 = 1;

#[test]
fn real_elevator_round_trips_keep_pickups_and_grenade_in_their_waypoint() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/mapgen.json"),
        root.join("world/elevators.json"),
        root.join("world/colliders.json"),
        root.join("world/items.json"),
        root.join("world/roles.json"),
    ];
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data missing");
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let (mut map, _) = map_objects(&facility, &templates);
    let mut clock = 0;
    apply_spawn_state(&schema, &mut map, &mut clock).unwrap();
    let mut doors = Doors::new(schema.clone());
    let mut elevators = Elevators::new(ElevatorData::load(&paths[3]).unwrap());
    let mut anchors = Vec::new();
    let mut owners = std::collections::HashMap::new();
    for o in map {
        let (t, p, r) = (o.template.clone(), o.world_position, o.world_rotation);
        let net_id = world.spawn(&mut server, o.object, None, 0.0);
        owners.insert((o.instance, o.path), net_id);
        doors.add(net_id, &t, p, r);
        elevators.add_door(net_id, &t, p, r);
        if t.net_id_waypoint {
            anchors.push((net_id, p));
        }
    }
    let mut waypoints = Waypoints::from_net_ids(anchors);
    let mut rng = StdRng::seed_from_u64(7);
    let warnings =
        elevators.spawn_chambers(&schema, &templates, &mut world, &mut server, &mut rng, 0.0);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(
        elevators.chamber_count() >= 4,
        "{} chambers",
        elevators.chamber_count()
    );
    elevators.update(&mut world, &mut doors, &mut waypoints, 0.0);
    doors.take_changed(&world);

    // Every chamber stands at one open floor door.
    let open_doors = doors
        .open_states(&world)
        .into_iter()
        .filter(|(n, open)| *open && elevators.handles(*n))
        .count();
    assert_eq!(open_doors, elevators.chamber_count());

    // The first chamber stands at its door; a position inside it is relative to its waypoint.
    let (_, seq, start) = elevators.states()[0];
    assert_eq!(seq, Sequence::Ready);
    let (door, position) = elevators.chamber(0).unwrap();
    assert!(doors.target_states(&world, door).contains(&true));
    let inside = [position[0], position[1] + 1.0, position[2]];
    let rel = waypoints.relative(inside);
    assert_eq!(rel.waypoint, 1);
    let back = waypoints.world(&rel);
    assert!((0..3).all(|i| (back[i] - inside[i]).abs() < 0.01));
    let collider_data = ColliderFile::load(&paths[4]).unwrap();
    let (physics, missing) = build_collisions(
        &collider_data,
        &facility,
        &owners,
        Extras {
            chambers: &elevators.chamber_prefabs(),
            ..Extras::default()
        },
    )
    .unwrap();
    assert!(missing.is_empty(), "{missing:?}");
    let chamber_id = elevators.chamber_poses().next().unwrap().0;
    let roles: Vec<HumanRoleData> =
        serde_json::from_reader(std::fs::File::open(&paths[6]).unwrap()).unwrap();
    let items_json = std::fs::read_to_string(&paths[5]).unwrap();
    let item_db = sl_world::ItemDatabase::load(&paths[5], &paths[0]).unwrap();
    let available = item_db.available(0);
    let mut session = Session::new(
        SessionConfig::default(),
        schema.clone(),
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        waypoints,
        None,
        20,
    );
    session.set_inventories(Inventories::new(ItemData::parse(&items_json).unwrap()));
    assert!(session.set_grenade_templates(&templates) >= 2);
    for kind in [item::GUN_COM15, item::GUN_LOGICER, item::MEDKIT] {
        let entry = available[&kind];
        let asset = entry.pickup.as_ref().unwrap().asset_id.unwrap();
        session.add_pickup_template(
            kind,
            templates.prefabs[&asset].clone(),
            Some(entry.weight.kg()),
        );
    }
    session.set_elevators(elevators);
    session.set_physics(physics, &world);
    session.sync_doors(doors.open_states(&world));
    let mut players = Players::new(
        PlayerFactory::new(schema, &templates, PlayerConfig::default(), 0).unwrap(),
        "salt".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    server.on_connected(THROWER, 0.0);
    world.on_ready(&mut server, THROWER, 0.0);
    players
        .on_add_player(&mut world, &mut server, THROWER, 0.0)
        .unwrap()
        .unwrap();
    session.on_player_added(THROWER);
    session.set_role(
        THROWER,
        role::CLASS_D,
        &players,
        &mut world,
        &mut server,
        0.0,
        &mut rng,
    );

    let physics = session.physics().unwrap();
    let solid = Filter::solid(physics.layers().mask(&["Default"]));
    let hits = physics.raycast_all(inside, [0.0, -1.0, 0.0], 1.5, solid);
    let floor = hits.first().unwrap();
    assert_eq!(floor.owner, ELEVATOR_OWNER);
    assert!(
        hits.iter()
            .all(|h| h.owner == ELEVATOR_OWNER || (h.point[1] - floor.point[1]).abs() > 0.02),
        "a static floor overlaps the cabin floor: {hits:?}"
    );
    let floor_height = floor.point[1] - position[1];
    let pickup = |kind, position| SpawnedPickup {
        item_type: kind,
        position,
        rotation: ROTATION,
        weight: Some(available[&kind].weight.kg()),
        locked: false,
        source: PickupSource::Spawnpoint(String::new()),
        deferred: None,
    };
    let mut ids = Vec::new();
    for (kind, x) in [(item::GUN_COM15, -0.65), (item::GUN_LOGICER, 0.65)] {
        ids.push(
            session
                .place_pickup(
                    &pickup(kind, add(position, [x, floor_height + 0.35, 0.4])),
                    &mut world,
                    &mut server,
                    0.0,
                )
                .unwrap(),
        );
    }

    let mut t = 0.0;
    let mut wire_updates = 0;
    let mut blasts = Vec::new();
    let mut flight = None;
    let mut directions = Vec::new();
    let heg = templates
        .prefabs
        .values()
        .find(|p| p.object == "HegProjectile")
        .unwrap()
        .asset_id;
    let medkit_asset = available[&item::MEDKIT]
        .pickup
        .as_ref()
        .unwrap()
        .asset_id
        .unwrap();
    for (ride, rate) in [60.0, 24.0, 120.0].into_iter().enumerate() {
        let dt = 1.0 / rate;
        let (door, start_at) = session.elevators().chamber(0).unwrap();
        let from_level = session.elevators().states()[0].2;
        assert!(
            session.teleport(THROWER, add(start_at, [0.0, 1.0, 0.0]), &mut server, t),
            "ride {ride}, time {t:.3}, player {:?}",
            session.role(THROWER)
        );
        // A forged collider id must not resolve to the cabin or a floor panel by proximity.
        assert!(!session.elevator_interact_with_collider(
            THROWER,
            door,
            Some(u8::MAX),
            Some(t),
            &mut world,
            &doors,
        ));
        assert!(session.elevator_interact(THROWER, door, &mut world, &doors));
        let mut primed = None;
        if ride == 2 {
            let inv = session.inventories_mut().unwrap();
            inv.give(
                THROWER,
                item::GRENADE_HE,
                1,
                &players,
                &mut world,
                &mut server,
                t,
            );
            let serial = inv
                .items(THROWER)
                .into_iter()
                .find(|e| e.1 == item::GRENADE_HE)
                .unwrap()
                .0;
            assert!(
                inv.select(THROWER, &serial.to_le_bytes(), &players, &mut world)
                    .is_some()
            );
            assert!(session.on_throwable(
                THROWER,
                &throw_request(serial, None),
                &players,
                &mut world,
                &mut server,
                t
            ));
            primed = Some(serial);
        }
        let end = t + 15.0;
        let mut previous_at = start_at;
        let mut max_shaft_jump = 0.0f32;
        let mut dropped = false;
        let mut departed = false;
        let mut previous = std::collections::HashMap::new();
        let mut launch_speed = None;
        let mut grenade_bounced = false;
        let mut detonation_in_motion = false;
        let mut max_speed = 0.0f32;
        let mut max_local_step = 0.0f32;
        while t < end {
            t += dt;
            let (_, old_at) = session.elevators().chamber(0).unwrap();
            let state = session.elevators().states()[0].1;
            let vertical_motion = (old_at[1] - previous_at[1]).abs();
            if state == Sequence::MovingAway && vertical_motion > 0.001 {
                if ride < 2 && !dropped && vertical_motion / dt as f32 > 5.0 {
                    let x = if ride == 0 { -0.25 } else { 0.25 };
                    assert!(session.teleport(
                        THROWER,
                        add(old_at, [x, floor_height + 0.65, -0.45]),
                        &mut server,
                        t
                    ));
                    let inv = session.inventories_mut().unwrap();
                    inv.give(
                        THROWER,
                        item::MEDKIT,
                        1,
                        &players,
                        &mut world,
                        &mut server,
                        t,
                    );
                    let serial = inv
                        .items(THROWER)
                        .into_iter()
                        .find(|e| e.1 == item::MEDKIT)
                        .unwrap()
                        .0;
                    let mut request = NetworkWriter::new();
                    request.write_u16(serial).write_bool(false);
                    assert!(session.on_drop(
                        THROWER,
                        request.as_bytes(),
                        &players,
                        &mut world,
                        &mut server,
                        t
                    ));
                    ids.push(
                        world
                            .objects()
                            .filter(|(id, o)| o.asset_id == medkit_asset && !ids.contains(id))
                            .map(|(id, _)| id)
                            .max()
                            .unwrap(),
                    );
                    dropped = true;
                }
                if let Some(serial) = primed.take() {
                    let rotation = session.elevators().chamber_poses().next().unwrap().2;
                    let foot = add(old_at, [0.0, 0.15, 0.0]);
                    assert!(session.teleport(THROWER, foot, &mut server, t));
                    let pose = session.waypoints.relative(add(foot, [0.0, 1.3, 0.0]));
                    assert_eq!(pose.waypoint, 1);
                    assert!(session.on_throwable(
                        THROWER,
                        &throw_request(
                            serial,
                            Some((pose, multiply(rotation, yaw_rotation(90.0))))
                        ),
                        &players,
                        &mut world,
                        &mut server,
                        t
                    ));
                    flight = Some(world.objects().find(|(_, o)| o.asset_id == heg).unwrap().0);
                    eprintln!("HE spawned at {t:.3}, id {}", flight.unwrap());
                }
            }
            previous_at = old_at;
            session.update_map_with_simulation(&mut world, &mut doors, t, dt as f32);
            session.sync_doors(doors.take_changed(&world));
            // Drive a headless observer with a stable cabin-local pose. The real client submits
            // movement messages separately and the game's character controller is out of scope.
            let observer_at = session.elevators().chamber(0).unwrap().1;
            if blasts.is_empty() {
                assert!(session.teleport(
                    THROWER,
                    add(observer_at, [0.0, 1.0, 0.0]),
                    &mut server,
                    t
                ));
            }
            session.update_with_simulation(&players, &mut world, &mut server, &[], t, t, dt);
            let at = session.elevators().chamber(0).unwrap().1;
            let seq = session.elevators().states()[0].1;
            departed |= seq == Sequence::MovingAway;
            max_shaft_jump = max_shaft_jump.max(length(sub(at, old_at)));
            let sim = session.physics().unwrap().dynamics().unwrap();
            let cabin = sim.chamber_motion(chamber_id).unwrap();
            if let Some(id) = flight {
                if let Some(motion) = sim.motion(id) {
                    assert!(world.get(id).is_some());
                    let (_, relative) = session.waypoints.project_physics(motion);
                    assert_eq!(relative.waypoint, 1, "HE escaped the cabin: {motion:?}");
                    let horizontal = motion.velocity[0].hypot(motion.velocity[2]);
                    let initial = *launch_speed.get_or_insert(horizontal);
                    grenade_bounced |= horizontal < initial * 0.5
                        && motion.position[1] - cabin.position[1] > floor_height + 0.3;
                } else {
                    assert!(world.get(id).is_none());
                    if blasts.is_empty() {
                        detonation_in_motion = seq == Sequence::Arriving;
                    }
                }
            }
            if blasts.is_empty() && (flight.is_none() || sim.motion(flight.unwrap()).is_some()) {
                for &id in &ids {
                    let motion = sim.motion(id).unwrap();
                    let (_, relative) = session.waypoints.project_physics(motion);
                    let offset = sub(motion.position, cabin.position);
                    let local =
                        [relative.x, relative.y, relative.z].map(|axis| f32::from(axis) / 256.0);
                    max_speed = max_speed.max(length(motion.velocity));
                    assert_eq!(
                        relative.waypoint, 1,
                        "ride {ride} at {t:.3}, pickup {id}, offset {offset:?}"
                    );
                    assert!(
                        offset[1] >= floor_height - 0.05 && offset[1] < 0.9,
                        "{motion:?}, offset {offset:?}"
                    );
                    assert!(
                        length(motion.velocity) < 6.0,
                        "unexpected solver speed: {motion:?}"
                    );
                    if let Some(prev) = previous.insert(id, local) {
                        max_local_step = max_local_step.max(length(sub(local, prev)));
                        assert!(
                            length(sub(local, prev)) < 0.27,
                            "local position jumped: {prev:?} -> {local:?}"
                        );
                    }
                    assert!(
                        world.get(id).is_some(),
                        "pickup was destroyed by the publisher"
                    );
                }
            }
            server.flush(t);
            while let Some(tx) = server.poll_transmit() {
                if tx.conn != THROWER {
                    continue;
                }
                for packet in unbatch(&tx.data).unwrap().1 {
                    if blasts.is_empty()
                        && let Ok(Some(Message::Rpc(call))) = Message::decode(packet)
                        && ids.contains(&call.net_id)
                        && call.function_hash == function_hash(grenades::PHYSICS_RPC)
                    {
                        let bytes = NetworkReader::new(&call.payload)
                            .read_bytes_and_size()
                            .unwrap()
                            .unwrap();
                        let mut reader = NetworkReader::new(bytes);
                        reader.read_u8().unwrap();
                        let relative = RelativePosition::read(&mut reader).unwrap();
                        assert_eq!(relative.waypoint, 1);
                        let wire_position = session.waypoints.world(&relative);
                        assert!(
                            length(sub(wire_position, world.get(call.net_id).unwrap().position))
                                < 0.01
                        );
                        wire_updates += 1;
                    }
                    let (kind, bytes) = unpack(packet).unwrap();
                    if kind == message_id(grenades::EXPLOSION) {
                        let mut reader = NetworkReader::new(bytes);
                        assert_eq!(reader.read_u8().unwrap(), item::GRENADE_HE as u8);
                        let rel = RelativePosition::read(&mut reader).unwrap();
                        assert_eq!(rel.waypoint, 1);
                        assert_eq!(reader.remaining(), 0);
                        blasts.push(rel);
                    }
                }
            }
            if departed && seq == Sequence::Ready {
                assert_ne!(session.elevators().states()[0].2, from_level);
                directions.push(at[1] > start_at[1]);
                break;
            }
        }
        assert!(
            max_shaft_jump > 400.0,
            "expected actual shaft relocation: {max_shaft_jump} m"
        );
        assert_eq!(session.elevators().states()[0].1, Sequence::Ready);
        let destination = session.elevators().chamber(0).unwrap().0;
        assert!(doors.target_states(&world, destination).contains(&true));
        assert!(!doors.target_states(&world, door).contains(&true));
        assert_eq!(dropped, ride < 2);
        eprintln!(
            "ride {ride} at {rate} Hz: shaft offset {max_shaft_jump:.2} m, peak pickup speed {max_speed:.3} m/s, largest local frame displacement {max_local_step:.4} m"
        );
        if ride == 2 {
            assert!(grenade_bounced, "HE did not reach the wall");
            assert!(detonation_in_motion, "HE did not detonate during arrival");
            assert!(
                session
                    .health(THROWER)
                    .is_none_or(|health| health.health < 100.0),
                "a player next to the blast took no damage"
            );
        }
    }
    assert_eq!(directions, [start == 0, start != 0, start == 0]);
    assert!(wire_updates > 3);
    assert_eq!(blasts.len(), 1);
    eprintln!(
        "decoded {wire_updates} pickup RPCs and one HE effect at {:?}",
        blasts[0]
    );
}

/// The look angle is synced relative to the waypoint the player stands in
/// (`FpcMouseLook.GetSyncValues`). A T-drop inside a rotated cabin used to decode it as a world
/// yaw, so the drop flew sideways by the chamber's own yaw. The spawned body must follow the
/// player's world view instead.
#[test]
fn t_drop_inside_a_rotated_cabin_follows_the_world_view() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/mapgen.json"),
        root.join("world/elevators.json"),
        root.join("world/colliders.json"),
        root.join("world/items.json"),
        root.join("world/roles.json"),
    ];
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data missing");
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let (mut map, _) = map_objects(&facility, &templates);
    let mut clock = 0;
    apply_spawn_state(&schema, &mut map, &mut clock).unwrap();
    let mut doors = Doors::new(schema.clone());
    let mut elevators = Elevators::new(ElevatorData::load(&paths[3]).unwrap());
    let mut anchors = Vec::new();
    let mut owners = std::collections::HashMap::new();
    for o in map {
        let (t, p, r) = (o.template.clone(), o.world_position, o.world_rotation);
        let net_id = world.spawn(&mut server, o.object, None, 0.0);
        owners.insert((o.instance, o.path), net_id);
        doors.add(net_id, &t, p, r);
        elevators.add_door(net_id, &t, p, r);
        if t.net_id_waypoint {
            anchors.push((net_id, p));
        }
    }
    let waypoints = Waypoints::from_net_ids(anchors);
    let mut rng = StdRng::seed_from_u64(7);
    let warnings =
        elevators.spawn_chambers(&schema, &templates, &mut world, &mut server, &mut rng, 0.0);
    assert!(warnings.is_empty(), "{warnings:?}");
    let mut waypoints = waypoints;
    elevators.update(&mut world, &mut doors, &mut waypoints, 0.0);
    doors.take_changed(&world);

    let collider_data = ColliderFile::load(&paths[4]).unwrap();
    let (physics, missing) = build_collisions(
        &collider_data,
        &facility,
        &owners,
        Extras {
            chambers: &elevators.chamber_prefabs(),
            ..Extras::default()
        },
    )
    .unwrap();
    assert!(missing.is_empty(), "{missing:?}");
    let (_, chamber_position) = elevators.chamber(0).unwrap();
    let (_, _, chamber_rotation) = elevators.chamber_poses().next().unwrap();
    let chamber_yaw = yaw_of(chamber_rotation);
    assert!(
        chamber_yaw.abs() > 20.0,
        "this facility's first cabin is not rotated: {chamber_rotation:?}"
    );

    let roles: Vec<HumanRoleData> =
        serde_json::from_reader(std::fs::File::open(&paths[6]).unwrap()).unwrap();
    let items_json = std::fs::read_to_string(&paths[5]).unwrap();
    let item_db = sl_world::ItemDatabase::load(&paths[5], &paths[0]).unwrap();
    let available = item_db.available(0);
    let mut session = Session::new(
        SessionConfig::default(),
        schema.clone(),
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        waypoints,
        None,
        20,
    );
    session.set_inventories(Inventories::new(ItemData::parse(&items_json).unwrap()));
    assert!(session.set_grenade_templates(&templates) >= 2);
    let entry = available[&item::MEDKIT];
    let asset = entry.pickup.as_ref().unwrap().asset_id.unwrap();
    session.add_pickup_template(
        item::MEDKIT,
        templates.prefabs[&asset].clone(),
        Some(entry.weight.kg()),
    );
    session.set_elevators(elevators);
    session.set_physics(physics, &world);
    session.sync_doors(doors.open_states(&world));
    let mut players = Players::new(
        PlayerFactory::new(schema, &templates, PlayerConfig::default(), 0).unwrap(),
        "salt".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    server.on_connected(THROWER, 0.0);
    world.on_ready(&mut server, THROWER, 0.0);
    players
        .on_add_player(&mut world, &mut server, THROWER, 0.0)
        .unwrap()
        .unwrap();
    session.on_player_added(THROWER);
    session.set_role(
        THROWER,
        role::CLASS_D,
        &players,
        &mut world,
        &mut server,
        0.0,
        &mut rng,
    );

    // The client encodes the horizontal angle relative to the cabin, so the world yaw only
    // comes back after the chamber's own rotation is applied. Every view direction must leave
    // along the world axis the player looks at.
    let inside = add(chamber_position, [0.0, 1.0, 0.0]);
    for target_yaw in [0.0f32, 90.0, 180.0, 270.0] {
        assert!(session.teleport(THROWER, inside, &mut server, 0.0));
        set_view(&mut session, THROWER, 1, target_yaw);
        let decoded = session.view_yaw(THROWER, 0.0);
        let delta = (decoded - target_yaw).rem_euclid(360.0);
        assert!(
            delta.min(360.0 - delta) < 0.02,
            "the server decodes a world yaw of {decoded} for {target_yaw} in a cabin of {chamber_yaw}"
        );
        let id = drop_medkit(&mut session, &players, &mut world, &mut server, asset, 0.0);
        let pickup = world.get(id).unwrap();
        let camera = session.camera_of(THROWER).unwrap();
        assert_eq!(
            pickup.position, camera.position,
            "the body starts at the camera"
        );
        let template = &templates.prefabs[&asset];
        let index = template
            .behaviours
            .iter()
            .position(|b| b.sync_var_index("Info").is_some())
            .unwrap();
        let bytes: Vec<_> = pickup.components[index].state().lists[0]
            .items()
            .iter()
            .map(|b| b[0])
            .collect();
        let mut reader = NetworkReader::new(&bytes);
        assert_eq!(reader.read_u8().unwrap(), 0);
        let spawned_at = session
            .waypoints
            .world(&RelativePosition::read(&mut reader).unwrap());
        assert!(
            length(sub(spawned_at, inside)) < 0.02,
            "spawn SyncList uses the owner's position: {spawned_at:?} vs {inside:?}"
        );
        session.update_with_simulation(&players, &mut world, &mut server, &[], 0.0, 0.0, 0.02);
        let motion = session
            .physics()
            .unwrap()
            .dynamics()
            .unwrap()
            .motion(id)
            .unwrap_or_else(|| panic!("the medkit dropped at {target_yaw} has no body"));
        let expected = [target_yaw.to_radians().sin(), target_yaw.to_radians().cos()];
        let speed = motion.velocity[0].hypot(motion.velocity[2]);
        assert!(speed > 5.0, "the throw has no velocity: {motion:?}");
        let dot = (motion.velocity[0] * expected[0] + motion.velocity[2] * expected[1]) / speed;
        assert!(
            dot > 0.99,
            "a drop looking at {target_yaw} left the view (cabin yaw {chamber_yaw}): {motion:?}"
        );
    }

    // A moving cabin adds the frame transform and the cabin's velocity; the direction of the
    // throw must still be the world view.
    let (door, _) = session.elevators().chamber(0).unwrap();
    assert!(session.elevator_interact(THROWER, door, &mut world, &doors));
    let dt = 0.02;
    let mut t = 0.0;
    while session.elevators().states()[0].1 != Sequence::MovingAway {
        t += dt;
        session.update_map_with_simulation(&mut world, &mut doors, t, dt as f32);
        session.sync_doors(doors.take_changed(&world));
        let at = session.elevators().chamber(0).unwrap().1;
        assert!(session.teleport(THROWER, add(at, [0.0, 1.0, 0.0]), &mut server, t));
        session.update_with_simulation(&players, &mut world, &mut server, &[], t, t, dt);
    }
    // One more frame so the cabin is really travelling when the item is released.
    t += dt;
    session.update_map_with_simulation(&mut world, &mut doors, t, dt as f32);
    session.sync_doors(doors.take_changed(&world));
    let at = session.elevators().chamber(0).unwrap().1;
    assert!(session.teleport(THROWER, add(at, [0.0, 1.0, 0.0]), &mut server, t));
    set_view(&mut session, THROWER, 1, 90.0);
    let id = drop_medkit(&mut session, &players, &mut world, &mut server, asset, t);
    session.update_with_simulation(&players, &mut world, &mut server, &[], t, t, dt);
    let motion = session
        .physics()
        .unwrap()
        .dynamics()
        .unwrap()
        .motion(id)
        .expect("the medkit dropped in the moving cabin has no body");
    let speed = motion.velocity[0].hypot(motion.velocity[2]);
    assert!(
        speed > 5.0 && motion.velocity[0] > 0.99 * speed && motion.velocity[2].abs() < 0.05 * speed,
        "a drop in the moving cabin left the view (expected +X): {motion:?}"
    );
}

/// `FpcMouseLook.GetSyncValues` / `ApplySyncValues`: world yaw to the waypoint-relative sync.
fn set_view(session: &mut Session, conn: ConnectionId, waypoint: u8, world_yaw: f32) {
    let relative = session.waypoints.relative_yaw(waypoint, world_yaw);
    let mut look = NetworkWriter::new();
    sl_game::fpc::SyncData {
        movement_state: 0,
        position: None,
        rotation: Some((((relative / 360.0) * 65535.0).round() as u16, 32768)),
        custom: false,
    }
    .write(&mut look);
    assert!(session.on_fpc_from_client(conn, look.as_bytes()));
}

/// `Inventory.CmdDropItem(serial, tryThrow: true)` of a fresh medkit; returns the new pickup.
#[allow(clippy::too_many_arguments)]
fn drop_medkit(
    session: &mut Session,
    players: &Players,
    world: &mut World,
    server: &mut MirrorServer,
    asset: u32,
    now: f64,
) -> u32 {
    let inv = session.inventories_mut().unwrap();
    inv.give(THROWER, item::MEDKIT, 1, players, world, server, now);
    let serial = inv
        .items(THROWER)
        .into_iter()
        .find(|entry| entry.1 == item::MEDKIT)
        .unwrap()
        .0;
    let mut request = NetworkWriter::new();
    request.write_u16(serial).write_bool(true);
    assert!(session.on_drop(THROWER, request.as_bytes(), players, world, server, now));
    world
        .objects()
        .filter(|(_, object)| object.asset_id == asset)
        .map(|(id, _)| id)
        .max()
        .unwrap()
}

fn throw_request(serial: u16, pose: Option<(RelativePosition, [f32; 4])>) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u16(serial);
    if let Some((pos, rot)) = pose {
        w.write_u8(1);
        for value in rot {
            w.write_i8((value * 127.0) as i8);
        }
        pos.write(&mut w);
        w.write_vector3([0.0; 3]);
    } else {
        w.write_u8(0);
    }
    w.into_bytes()
}
