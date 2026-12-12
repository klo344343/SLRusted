//! Compare extracted panel points and runtime collider ids against the local Unity oracle.

use std::{path::Path, sync::Arc};

use rand::{SeedableRng, rngs::StdRng};
use serde::Deserialize;
use sl_game::{
    doors::Doors,
    elevators::{ElevatorData, Elevators},
    geometry::{length, sub},
    map::map_objects,
};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::{MirrorServer, ServerConfig, world::World};

#[derive(Deserialize)]
struct Oracle {
    seed: i32,
    chambers: Vec<Chamber>,
    panels: Vec<Panel>,
}

#[derive(Deserialize)]
struct Chamber {
    net_id: u32,
    asset_id: u32,
    group: i32,
}

#[derive(Deserialize)]
struct Panel {
    collider_id: u8,
    target_type: Option<String>,
    chamber_net_id: u32,
    group: i32,
    verification_point: [f32; 3],
    chamber_local_point: Option<[f32; 3]>,
    registered: bool,
}

#[test]
fn extracted_elevator_panels_match_runtime_unity_points_and_ids() {
    compare_panels("research/round51-reference/elevators-v1.json");
}

#[test]
fn extracted_elevator_panels_match_a_second_unity_map() {
    compare_panels("research/round52-reference/elevator-second-seed/elevators-v1.json");
}

fn compare_panels(trace_path: &str) {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        trace_path,
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/elevators.json",
    ]
    .map(|p| data.join(p));
    if paths.iter().any(|path| !path.exists()) {
        eprintln!("skipped: local elevator oracle or extracted data missing");
        return;
    }
    let oracle: Oracle = serde_json::from_slice(&std::fs::read(&paths[0]).unwrap()).unwrap();
    let schema = Arc::new(sl_proto::Schema::load(&paths[1]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[2]).unwrap();
    let facility = MapGenerator::new(&MapGenData::load(&paths[3]).unwrap())
        .unwrap()
        .generate(oracle.seed);
    let mut legacy_templates = templates.clone();
    legacy_templates.nested_by_source.clear();
    let (_, legacy_missing) = map_objects(&facility, &legacy_templates);
    assert!(
        legacy_missing
            .iter()
            .any(|entry| entry.contains("ambiguous; regenerate"))
    );
    let (objects, _) = map_objects(&facility, &templates);
    let mut world = World::new();
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut doors = Doors::new(schema.clone());
    let mut elevators = Elevators::new(ElevatorData::load(&paths[4]).unwrap());
    let mut owners = std::collections::HashMap::new();
    for object in objects {
        let net = world.spawn(&mut server, object.object, None, 0.0);
        owners.insert((object.instance, object.path), net);
        doors.add(
            net,
            &object.template,
            object.world_position,
            object.world_rotation,
        );
        elevators.add_door(
            net,
            &object.template,
            object.world_position,
            object.world_rotation,
        );
    }
    doors.initialize_links(&owners);
    let warnings = elevators.spawn_chambers(
        &schema,
        &templates,
        &mut world,
        &mut server,
        &mut StdRng::seed_from_u64(7),
        0.0,
    );
    assert!(
        warnings.is_empty(),
        "{warnings:?}; regenerate identities.json"
    );
    assert_eq!(
        elevators
            .group_doors(sl_game::elevators::group::NUKE_01)
            .len(),
        2
    );
    assert_eq!(
        elevators
            .group_doors(sl_game::elevators::group::NUKE_02)
            .len(),
        2
    );
    let mut outside = 0;
    let mut inside = 0;
    for panel in &oracle.panels {
        assert!(panel.registered);
        let Some(kind) = panel.target_type.as_deref() else {
            panic!("unassigned oracle panel")
        };
        if kind.ends_with("ElevatorDoor") {
            let candidates = elevators.group_doors(panel.group);
            let (net, _) = candidates
                .iter()
                .min_by(|a, b| {
                    length(sub(a.1, panel.verification_point))
                        .total_cmp(&length(sub(b.1, panel.verification_point)))
                })
                .expect("oracle group missing from generated map");
            let point = doors.interaction_point(*net, panel.collider_id).unwrap_or_else(|| {
                let present: Vec<_> = (0..=u8::MAX).filter_map(|id| doors.interaction_point(*net, id).map(|p| (id, p))).collect();
                panic!("missing external panel: group={} net={} expected_id={} expected_point={:?} candidates={candidates:?} registered={present:?}", panel.group, net, panel.collider_id, panel.verification_point);
            });
            assert!(
                length(sub(point, panel.verification_point)) < 0.02,
                "group {}, id {}: Rust {point:?}, Unity {:?}",
                panel.group,
                panel.collider_id,
                panel.verification_point
            );
            outside += 1;
        } else if kind.ends_with("ElevatorChamber") {
            let chamber = oracle
                .chambers
                .iter()
                .find(|c| c.net_id == panel.chamber_net_id)
                .unwrap();
            let template = &templates.prefabs[&chamber.asset_id];
            let entry = template
                .colliders
                .iter()
                .find(|c| {
                    c.collider_id == panel.collider_id
                        && c.elevator_panel.as_ref().is_some_and(|p| p.internal)
                })
                .expect("missing internal panel; regenerate identities.json");
            let expected = panel.chamber_local_point.unwrap();
            assert!(
                length(sub(entry.point, expected)) < 0.02,
                "asset {}: Rust {:?}, Unity {expected:?}",
                chamber.asset_id,
                entry.point
            );
            inside += 1;
        }
    }
    assert_eq!((inside, outside), (11, 22));

    // The original chamber writes group, destination, waypoint, then a bit-1 destination
    // delta. Verify each prefab's stored payload independently of the random initial floor.
    for (index, (group, _, level)) in elevators.states().into_iter().enumerate() {
        let net = elevators.chamber_net_id(index).unwrap();
        let reference = oracle.chambers.iter().find(|c| c.group == group).unwrap();
        let template = &templates.prefabs[&reference.asset_id];
        let component = template
            .behaviour_index("Interactables.Interobjects.ElevatorChamber")
            .unwrap();
        let state = world.get(net).unwrap().components[component].state();
        let mut initial = mirror_proto::NetworkWriter::new();
        state.sync_vars.serialize(&mut initial, true);
        let mut expected = group.to_le_bytes().to_vec();
        expected.extend([level as u8, index as u8 + 1]);
        assert_eq!(
            initial.as_bytes(),
            expected,
            "group {group} initial SyncVars"
        );
        world.get_mut(net).unwrap().components[component]
            .state_mut()
            .sync_vars
            .clear_dirty();
        let next = (level + 1) % elevators.group_doors(group).len();
        elevators.set_destination(&schema, &mut world, group, next, false);
        let state = world.get(net).unwrap().components[component].state();
        let mut delta = mirror_proto::NetworkWriter::new();
        state.sync_vars.serialize(&mut delta, false);
        let mut expected_delta = 2u64.to_le_bytes().to_vec();
        expected_delta.push(next as u8);
        assert_eq!(
            delta.as_bytes(),
            expected_delta,
            "group {group} delta SyncVars"
        );
    }

    let group = sl_game::elevators::group::NUKE_01;
    let mut waypoints = sl_game::waypoints::Waypoints::default();
    elevators.update(&mut world, &mut doors, &mut waypoints, 0.0);
    let from = elevators.destination(group).unwrap();
    let to = elevators.next_level(group).unwrap();
    let floors = elevators.group_doors(group);
    let old_door = floors[from].0;
    let next_door = floors[to].0;
    let admin = sl_game::doors::lock::ADMIN_COMMAND;
    let warhead = sl_game::doors::lock::WARHEAD;
    doors.change_lock(&mut world, next_door, warhead, true);
    elevators.set_dynamic_lock(&mut world, &mut doors, group, true);
    elevators.set_destination(&schema, &mut world, group, to, false);
    elevators.update(&mut world, &mut doors, &mut waypoints, 0.02);
    assert_eq!(doors.locks(&world, old_door), 0);
    assert_eq!(doors.locks(&world, next_door), admin | warhead);
    for frame in 2..600 {
        elevators.update(
            &mut world,
            &mut doors,
            &mut waypoints,
            f64::from(frame) * 0.02,
        );
        if elevators.chamber_ready(group) {
            break;
        }
    }
    assert!(elevators.chamber_ready(group));
    assert_eq!(doors.locks(&world, old_door), admin);
    assert_eq!(doors.locks(&world, next_door), warhead);
    elevators.set_dynamic_lock(&mut world, &mut doors, group, false);
    assert_eq!(doors.locks(&world, old_door), 0);
    assert_eq!(doors.locks(&world, next_door), warhead);
}
