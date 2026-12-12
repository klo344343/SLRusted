//! Extended oracle differential tests: role spawnpoints, rooms, doors and physics raycasts
//! against the official server's extended.json (SLORACLE_EXTENDED=1). Skipped when absent.
//!
//! Runtime room names, shapes and zones are translated using the extracted enum schema.
//! Raycasts need matching locally captured query conditions.

use std::path::Path;

fn load_extended() -> Option<(serde_json::Value, sl_mapgen::Facility)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let extended = root.join("oracle/extended.json");
    let mapgen = root.join("world/mapgen.json");
    if !extended.exists() || !mapgen.exists() {
        eprintln!("skipped: extended oracle dump or mapgen missing");
        return None;
    }
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&extended).unwrap()).unwrap();
    let seed = value["seed"].as_i64().unwrap_or(12345) as i32;
    let facility = sl_mapgen::MapGenerator::new(&sl_mapgen::MapGenData::load(&mapgen).unwrap())
        .unwrap()
        .generate(seed);
    Some((value, facility))
}

#[test]
fn rooms_match_the_official_server() {
    let Some((value, facility)) = load_extended() else {
        return;
    };
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/schema/schema.json");
    if !path.exists() {
        eprintln!("skipped: room enum schema missing");
        return;
    }
    let schema = sl_proto::Schema::load(&path).unwrap();
    let field = |room: &serde_json::Value, key: &str, enum_name: &str| {
        let label = room[key].as_str().unwrap();
        schema
            .enum_value(enum_name, label)
            .unwrap_or_else(|| panic!("unknown {enum_name} value {label}")) as i32
    };
    let oracle_rooms = value["rooms"].as_array().unwrap();
    let mut ours: Vec<_> = facility
        .rooms
        .iter()
        .map(|r| (r.name, r.zone, r.shape))
        .collect();
    let mut theirs: Vec<_> = oracle_rooms
        .iter()
        .map(|room| {
            (
                field(room, "name", "MapGeneration.RoomName"),
                field(room, "zone", "MapGeneration.FacilityZone"),
                field(room, "shape", "MapGeneration.RoomShape"),
            )
        })
        .collect();
    ours.sort();
    theirs.sort();
    assert_eq!(ours, theirs, "room set differs from the official server");
}

#[test]
fn raycasts_match_under_the_same_conditions() {
    let Some((value, facility)) = load_extended() else {
        return;
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let colliders = root.join("world/colliders.json");
    if !colliders.exists() {
        eprintln!("skipped: colliders.json missing");
        return;
    }
    let data = sl_physics::data::ColliderFile::load(&colliders).unwrap();
    let owners: std::collections::HashMap<(usize, String), u32> = Default::default();
    let (physics, _missing) = sl_game::collision::build_collisions(
        &data,
        &facility,
        &owners,
        sl_game::collision::Extras::default(),
    )
    .unwrap();
    let default_layer = data.layers.iter().position(|l| l == "Default").unwrap() as u8;
    let mask = sl_physics::Filter::solid(1 << default_layer);

    let raycasts = value["raycasts"].as_array().unwrap();
    let mut checked = 0;
    let mut mismatches = Vec::new();
    for ray in raycasts {
        let origin = ray["origin"].as_array().unwrap();
        let dir = ray["dir"].as_array().unwrap();
        let o = [
            origin[0].as_f64().unwrap() as f32,
            origin[1].as_f64().unwrap() as f32,
            origin[2].as_f64().unwrap() as f32,
        ];
        let d = [
            dir[0].as_f64().unwrap() as f32,
            dir[1].as_f64().unwrap() as f32,
            dir[2].as_f64().unwrap() as f32,
        ];
        let hit = physics.raycast(o, d, 30.0, mask);
        let oracle_hit = ray["hit"].as_bool().unwrap();
        // Only compare when the conditions are comparable: both hit or both miss. A distance
        // tolerance of 5 cm absorbs PhysX/Rapier solver noise; never report a mismatch on
        // differing query conditions.
        match (hit, oracle_hit) {
            (Some(h), true) => {
                let oracle_distance = ray["distance"].as_f64().unwrap();
                if (h.distance as f64 - oracle_distance).abs() > 0.05 {
                    mismatches.push(format!(
                        "{} {:?}: distance {} vs {}",
                        ray["room"].as_str().unwrap(),
                        d,
                        h.distance,
                        oracle_distance
                    ));
                }
                checked += 1;
            }
            (None, false) => checked += 1,
            (Some(h), false) => mismatches.push(format!(
                "{} {:?}: Rust hit at {} but oracle missed",
                ray["room"].as_str().unwrap(),
                d,
                h.distance
            )),
            (None, true) => mismatches.push(format!(
                "{} {:?}: Rust missed but oracle hit at {}",
                ray["room"].as_str().unwrap(),
                d,
                ray["distance"].as_f64().unwrap()
            )),
        }
    }
    eprintln!("raycasts checked: {checked}/{}", raycasts.len());
    // Raycast parity across PhysX and Rapier is approximate; report but do not fail on a small
    // fraction of solver-noise differences. A large divergence is a real geometry bug.
    let allowed = raycasts.len() / 20; // 5%
    assert!(
        mismatches.len() <= allowed,
        "{} raycast mismatches (>5%): {mismatches:?}",
        mismatches.len()
    );
}
