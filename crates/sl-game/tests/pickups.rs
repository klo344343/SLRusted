use std::path::Path;

use mirror_proto::{NetworkReader, NetworkWriter, component::serialize_component};
use sl_game::pickups::instantiate_pickup;
use sl_mapgen::pickups::{PickupSource, SpawnedPickup};

#[test]
fn extracted_light_and_heavy_weapon_masses_produce_different_impulse_speeds() {
    use sl_game::inventory::item;
    use sl_physics::data::{ColliderFile, WorldBuilder};
    use sl_physics::dynamics::Motion;

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world");
    let colliders = root.join("colliders.json");
    let item_data = root.join("items.json");
    if !colliders.exists() || !item_data.exists() {
        return;
    }
    let extracted = ColliderFile::load(&colliders).unwrap();
    assert!(
        extracted
            .dynamics
            .as_ref()
            .is_some_and(|d| !d.variants.is_empty()),
        "regenerate colliders.json"
    );
    let mut world = WorldBuilder::new(&extracted).build_with_dynamics().unwrap();
    let sim = world.dynamics_mut().unwrap();
    let items: serde_json::Value =
        serde_json::from_reader(std::fs::File::open(item_data).unwrap()).unwrap();
    let fixtures = [item::GUN_COM15, item::GUN_LOGICER].map(|kind| {
        let entry = items["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["item_type"].as_i64() == Some(i64::from(kind)))
            .unwrap();
        let asset = entry["pickup"]["asset_id"].as_u64().unwrap() as u32;
        let mass = entry["fields"]["<BaseWeight>k__BackingField"]
            .as_f64()
            .unwrap() as f32;
        (kind, asset, mass)
    });
    for (id, (kind, asset, mass)) in [1, 2].into_iter().zip(fixtures) {
        assert!(sim.spawn_item(
            id,
            asset,
            Motion::at([0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]),
            Some(mass),
            false,
            Some((kind, 0))
        ));
        assert!(sim.apply_impulse(id, [1.0, 0.0, 0.0]));
        let speed = sim.motion(id).unwrap().velocity[0];
        assert!(
            (speed - 1.0 / mass).abs() < 1e-5,
            "mass {mass} kg, velocity {speed} m/s"
        );
    }
    assert!(sim.motion(1).unwrap().velocity[0] > sim.motion(2).unwrap().velocity[0]);
}

#[test]
fn every_pickup_template_gets_item_info_and_world_pose() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    if [
        "world/items.json",
        "schema/schema.json",
        "world/identities.json",
    ]
    .iter()
    .any(|file| !root.join(file).exists())
    {
        return;
    }
    let schema = sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap();
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let items: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("world/items.json")).unwrap())
            .unwrap();
    let mut count = 0;
    for item in items["items"].as_array().unwrap() {
        let Some(asset) = item["pickup"]["asset_id"].as_u64() else {
            continue;
        };
        let t = &templates.prefabs[&(asset as u32)];
        let pickup = SpawnedPickup {
            item_type: item["item_type"].as_i64().unwrap() as i32,
            position: [1.0, 2.0, 3.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            weight: Some(1.25),
            locked: true,
            source: PickupSource::Spawnpoint("test".into()),
            deferred: None,
        };
        for elevator in [false, true] {
            let mut waypoints = sl_game::waypoints::Waypoints::from_net_ids(vec![(1, [0.0; 3])]);
            if elevator {
                // A quarter turn around Y: pickup rotation must be relative to the cabin.
                let half = std::f32::consts::FRAC_1_SQRT_2;
                waypoints.set_movable(1, [0.0; 3], [0.0, half, 0.0, half], [0.0; 3], [20.0; 3]);
            }
            let object = instantiate_pickup(&schema, t, &pickup, 123, &waypoints).unwrap();
            assert_eq!(object.position, pickup.position);
            assert_eq!(object.rotation, pickup.rotation);
            let component = t
                .behaviours
                .iter()
                .position(|b| b.sync_var_index("Info").is_some())
                .unwrap();
            let index = t.behaviours[component].sync_var_index("Info").unwrap();
            let mut r =
                NetworkReader::new(object.components[component].state().sync_vars.get(index));
            assert_eq!(r.read_i8().unwrap(), pickup.item_type as i8);
            assert_eq!(r.read_u16().unwrap(), 123);
            assert_eq!(r.read_f32().unwrap(), 1.25);
            assert_eq!(r.read_u8().unwrap(), 1);
            assert_eq!(r.remaining(), 0);
            let state = object.components[component].state();
            let mut wire = NetworkWriter::new();
            serialize_component(&*object.components[component], &mut wire, true);
            let mut envelope = NetworkReader::new(wire.as_bytes());
            assert_eq!(
                usize::from(envelope.read_u8().unwrap()),
                (wire.len() - 1) & 255
            );
            let count = envelope.read_u32().unwrap() as usize;
            assert!(count > 0, "{} has empty physics sync data", t.object);
            let physics = (0..count)
                .map(|_| envelope.read_u8().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(envelope.read_u32().unwrap(), 0, "initial change count");
            for list in state.lists.iter().skip(1) {
                assert_eq!(envelope.read_u32().unwrap() as usize, list.items().len());
                for value in list.items() {
                    for byte in value {
                        assert_eq!(envelope.read_u8().unwrap(), *byte);
                    }
                }
                assert_eq!(envelope.read_u32().unwrap(), 0);
            }
            // Mirror reads SyncVars only after the physics OnModified callback succeeds.
            for before in 0..index {
                for byte in state.sync_vars.get(before) {
                    assert_eq!(envelope.read_u8().unwrap(), *byte);
                }
            }
            assert_eq!(envelope.read_i8().unwrap(), pickup.item_type as i8);
            assert_eq!(envelope.read_u16().unwrap(), 123);
            assert_eq!(envelope.read_f32().unwrap(), 1.25);
            assert_eq!(envelope.read_u8().unwrap(), 1);
            for after in index + 1..state.sync_vars.len() {
                for byte in state.sync_vars.get(after) {
                    assert_eq!(envelope.read_u8().unwrap(), *byte);
                }
            }
            assert_eq!(envelope.remaining(), 0, "{} component framing", t.object);
            let mut r = NetworkReader::new(&physics);
            assert_eq!(r.read_u8().unwrap(), 0);
            let relative = sl_game::waypoints::RelativePosition::read(&mut r).unwrap();
            assert_eq!(relative.waypoint, if elevator { 1 } else { 32 });
            for (actual, expected) in waypoints.world(&relative).into_iter().zip(pickup.position) {
                assert!((actual - expected).abs() <= 1.0 / 128.0);
            }
            let rotation = [
                r.read_i8().unwrap(),
                r.read_i8().unwrap(),
                r.read_i8().unwrap(),
                r.read_i8().unwrap(),
            ];
            assert_eq!(
                rotation,
                if elevator {
                    [0, -89, 0, 89]
                } else {
                    [0, 0, 0, 127]
                }
            );
            assert_eq!(r.read_vector3().unwrap(), [0.0; 3]);
            assert_eq!(r.read_vector3().unwrap(), [0.0; 3]);
            assert_eq!(r.remaining(), 0);
        }
        count += 1;
    }
    assert!(count >= 60, "checked {count} pickup templates");
}

#[test]
fn extracted_pickup_bodies_fall_and_receive_solid_support() {
    use sl_physics::{
        data::{ColliderData, ColliderFile, WorldBuilder},
        dynamics::Motion,
    };

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world");
    let collider_path = root.join("colliders.json");
    let items_path = root.join("items.json");
    if !collider_path.exists() || !items_path.exists() {
        return;
    }
    let mut colliders = ColliderFile::load(&collider_path).unwrap();
    let default = colliders
        .layers
        .iter()
        .position(|name| name == "Default")
        .unwrap();
    let floor: ColliderData = serde_json::from_value(serde_json::json!({
        "layer": default, "matrix": [1,0,0,0,0,1,0,0,0,0,1,0], "path": "test/floor",
        "shape": "box", "center": [0.0, -0.5, 0.0], "size": [80.0, 1.0, 80.0],
    }))
    .unwrap();
    let key = "test:pickup-floor";
    colliders.prefabs.insert(key.into(), vec![floor]);
    let items: serde_json::Value =
        serde_json::from_reader(std::fs::File::open(items_path).unwrap()).unwrap();
    let specs = colliders
        .dynamics
        .as_ref()
        .expect("regenerate colliders.json");
    let mut builder = WorldBuilder::new(&colliders);
    let rotation = [0.0, 0.0, 0.0, 1.0];
    assert!(
        builder
            .add_prefab(key, [0.0; 3], rotation, 0, |_| 0)
            .unwrap()
    );
    let mut world = builder.build_with_dynamics().unwrap();
    let sim = world.dynamics_mut().unwrap();
    let mut bodies = Vec::new();
    for entry in items["items"].as_array().unwrap() {
        let Some(asset) = entry["pickup"]["asset_id"].as_u64() else {
            continue;
        };
        let item = entry["item_type"].as_i64().unwrap() as i32;
        let asset = asset as u32;
        let spec = &specs.pickups[&asset];
        let id = bodies.len() as u32;
        let origin = [(id % 10) as f32 * 4.0, 2.0, (id / 10) as f32 * 4.0];
        let spawned = sim.spawn_item(
            id,
            asset,
            Motion::at(origin, spec.rotation),
            None,
            true,
            Some((item, 0)),
        );
        if item == sl_game::inventory::item::SNOWBALL {
            // The authored pickup is kinematic and has no solid shape to register.
            assert!(spec.kinematic && colliders.prefabs[&format!("pickup:{asset}")].is_empty());
            assert!(!spawned);
            continue;
        }
        assert!(spawned, "item {item}");
        bodies.push((item, spec.gravity && !spec.kinematic));
    }
    let mut updated = Vec::new();
    let mut contacts = Vec::new();
    let mut floor_contacts = vec![false; bodies.len()];
    for _ in 0..180 {
        sim.advance_with_contacts(1.0 / 60.0, &mut updated, &mut contacts);
        for contact in &contacts {
            floor_contacts[contact.net_id as usize] |=
                contact.other_item.is_none() && contact.normal[1] > 0.9;
        }
    }
    for (id, (item, falls)) in bodies.iter().copied().enumerate() {
        let end = sim.motion(id as u32).unwrap();
        assert!(
            end.position
                .into_iter()
                .chain(end.velocity)
                .all(f32::is_finite),
            "item {item}: {end:?}"
        );
        if falls {
            assert!(
                floor_contacts[id] && (-0.75..1.5).contains(&end.position[1]),
                "item {item} lost support: {end:?}"
            );
        } else {
            assert_eq!(end.position[1], 2.0, "item {item}: {end:?}");
        }
    }
    eprintln!(
        "checked {} pickup entries, {} supported dynamic bodies",
        bodies.len(),
        floor_contacts.into_iter().filter(|hit| *hit).count()
    );
}

#[test]
fn dynamic_pickup_wake_rpc_preserves_sleep_snapshot_and_pending_delta() {
    use std::sync::Arc;

    use sl_game::inventory::item;
    use sl_game::pickups::Searches;
    use sl_game::waypoints::{RelativePosition, Waypoints};
    use sl_net::{MirrorServer, ServerConfig, world::World};
    use sl_physics::data::{ColliderFile, WorldBuilder};

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/items.json",
        "world/colliders.json",
    ]
    .map(|path| root.join(path));
    if paths.iter().any(|path| !path.exists()) {
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let items: serde_json::Value =
        serde_json::from_reader(std::fs::File::open(&paths[2]).unwrap()).unwrap();
    let asset = items["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["item_type"].as_i64() == Some(i64::from(item::MEDKIT)))
        .and_then(|item| item["pickup"]["asset_id"].as_u64())
        .unwrap() as u32;
    let mut data = ColliderFile::load(&paths[3]).unwrap();
    let params = data.dynamics.as_mut().expect("regenerate colliders.json");
    let step = params.fixed_step;
    params.pickups.retain(|&id, _| id == asset);
    let floor = serde_json::from_value(serde_json::json!({
        "layer": data.layers.iter().position(|layer| layer == "Default").unwrap(),
        "trigger": false, "matrix": [1,0,0,0,0,1,0,0,0,0,1,0],
        "shape": "box", "center": [0,-0.5,0], "size": [10,1,10],
        "identity": null, "path": "floor"
    }))
    .unwrap();
    data.prefabs.insert("test:floor".into(), vec![floor]);
    let mut builder = WorldBuilder::new(&data);
    let rotation = [0.0, 0.0, 0.0, 1.0];
    assert!(
        builder
            .add_prefab("test:floor", [0.0; 3], rotation, 0, |_| 0)
            .unwrap()
    );
    let mut physics = builder.build_with_dynamics().unwrap();
    let sim = physics.dynamics_mut().unwrap();
    let template = &templates.prefabs[&asset];
    let pickup = SpawnedPickup {
        item_type: item::MEDKIT,
        position: [0.0, 1.25, 0.0],
        rotation,
        weight: Some(1.0),
        locked: false,
        source: PickupSource::Spawnpoint("test".into()),
        deferred: None,
    };
    let waypoints = Waypoints::from_net_ids(vec![(1, [0.0; 3])]);
    let object = instantiate_pickup(&schema, template, &pickup, 123, &waypoints).unwrap();
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let id = world.spawn(&mut server, object, None, 0.0);
    server.on_connected(1, 0.0);
    world.on_ready(&mut server, 1, 0.0);
    let mut searches = Searches::with_schema(schema);
    searches.register(&world, id, template);
    searches.sync_bodies(sim, &world, &waypoints);
    assert_eq!(sim.body_count(), 1);

    let component = template
        .behaviours
        .iter()
        .position(|b| b.sync_var_index("Info").is_some())
        .unwrap();
    let snapshot = |world: &World| {
        let object = world.get(id).unwrap();
        let mut serialized = NetworkWriter::new();
        serialize_component(&*object.components[component], &mut serialized, true);
        let mut envelope = NetworkReader::new(serialized.as_bytes());
        envelope.read_u8().unwrap();
        let len = envelope.read_u32().unwrap();
        let bytes: Vec<_> = (0..len).map(|_| envelope.read_u8().unwrap()).collect();
        let mut reader = NetworkReader::new(&bytes);
        let sequence = reader.read_u8().unwrap();
        let position = waypoints.world(&RelativePosition::read(&mut reader).unwrap());
        for _ in 0..4 {
            reader.read_i8().unwrap();
        }
        (sequence, position, reader.remaining())
    };
    let (_, initial, velocities) = snapshot(&world);
    assert_eq!(velocities, 24);
    let mut updates = Vec::new();
    for tick in 0..300 {
        sim.advance(step, &mut updates);
        for &(id, motion) in &updates {
            searches.sync_motion(
                id,
                motion,
                &waypoints,
                &mut world,
                &mut server,
                f64::from(tick) * step,
            );
        }
    }
    assert!(sim.motion(id).unwrap().sleeping);
    let (sequence, settled, velocities) = snapshot(&world);
    assert_eq!(velocities, 0);
    assert!(
        settled[1] > 0.0 && settled[1] < initial[1] - 0.5,
        "{settled:?}"
    );
    let assert_sleep_delta_pending = |world: &World| {
        let component = world.get(id).unwrap().components[component].state();
        assert!(component.lists[0].has_changes());
        assert_eq!(snapshot(world), (sequence, settled, 0));
    };
    assert_sleep_delta_pending(&world);
    assert!(sim.apply_impulse(id, [0.0, 4.0, 0.0]));
    sim.advance(step, &mut updates);
    for &(id, motion) in &updates {
        searches.sync_motion(
            id,
            motion,
            &waypoints,
            &mut world,
            &mut server,
            300.0 * step,
        );
    }
    // The wake RPC must not replace the sleep snapshot or clear its pending SyncList delta.
    assert_sleep_delta_pending(&world);
    assert!(world.get(id).unwrap().position[1] > settled[1]);
    assert_eq!(
        searches.cleanup_items(1, &mut world, &mut server, 301.0 * step),
        1
    );
    searches.sync_bodies(sim, &world, &waypoints);
    assert_eq!(sim.body_count(), 0);
    assert!(world.get(id).is_none());
}
