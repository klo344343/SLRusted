//! The collision world with the distributor's structures and an elevator chamber body, and the
//! room lookup falling back to room colliders above and below (`RoomUtils.TryGetRoom`). Needs
//! the extracted data (skipped otherwise).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use sl_game::collision::{ELEVATOR_OWNER, Extras, build_collisions, room_of};
use sl_game::map::map_objects;
use sl_game::zones::{Rooms, coords, zone};
use sl_mapgen::{DotNetRandom, MapGenData, MapGenerator, distribute_structures};
use sl_physics::Filter;
use sl_physics::data::ColliderFile;

#[test]
fn structures_chambers_and_room_lookup() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/colliders.json",
    ]
    .map(|p| root.join(p));
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data missing");
        return;
    }
    let data = ColliderFile::load(&paths[3]).unwrap();
    if !data.prefabs.keys().any(|k| k.starts_with("elevator:")) {
        panic!(
            "colliders.json has no structures or chambers: regenerate it (extract.py ... colliders)"
        );
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let mapgen = MapGenData::load(&paths[2]).unwrap();
    let facility = MapGenerator::new(&mapgen).unwrap().generate(12345);
    let (objects, _) = map_objects(&facility, &templates);
    let owners: HashMap<(usize, String), u32> = objects
        .iter()
        .enumerate()
        .map(|(i, o)| ((o.instance, o.path.clone()), 100 + i as u32))
        .collect();
    let structures = distribute_structures(&mapgen, &facility, &mut DotNetRandom::new(7)).unwrap();
    assert!(!structures.is_empty());
    let chambers = vec![(9000, "ElevatorChamber".to_owned())];
    let (mut world, missing) = build_collisions(
        &data,
        &facility,
        &owners,
        Extras {
            structures: &structures,
            chambers: &chambers,
            ..Extras::default()
        },
    )
    .unwrap();
    assert!(missing.is_empty(), "{missing:?}");
    let solid = Filter::solid(world.layers().mask(&["Default"]));

    // A structure stands where it was spawned: something solid of its room at its position.
    let mut found = 0;
    for s in &structures {
        let above = [s.position[0], s.position[1] + 3.0, s.position[2]];
        if let Some(hit) = world.raycast(above, [0.0, -1.0, 0.0], 3.5, solid) {
            let room = room_of(&facility, s.position).unwrap() as u32 + 1;
            if hit.owner == room && hit.point[1] > s.position[1] + 0.05 {
                found += 1;
            }
        }
    }
    eprintln!(
        "{found}/{} structures hit above their floor",
        structures.len()
    );
    assert!(
        found * 2 >= structures.len(),
        "{found}/{}",
        structures.len()
    );

    // The chamber body: placed high above the facility, its floor is under a ray from above.
    let at = [0.0, 3000.0, 0.0];
    assert!(world.set_body_pose(9000, at, [0.0, 0.0, 0.0, 1.0]));
    let hit = world
        .raycast([0.0, 3010.0, 0.0], [0.0, -1.0, 0.0], 30.0, solid)
        .expect("the chamber");
    assert_eq!(hit.owner, ELEVATOR_OWNER);

    // Room lookup: a point off the surface room's own grid cell falls back to
    // the room colliders below it for the zone.
    let rooms = Rooms::new(&facility);
    let surface = facility
        .rooms
        .iter()
        .find(|r| r.zone == zone::SURFACE)
        .expect("generated facility has a surface room");
    let mut exit = None;
    for (dx, dz) in [
        (24.0, 0.0),
        (-24.0, 0.0),
        (0.0, 24.0),
        (0.0, -24.0),
        (40.0, 0.0),
        (0.0, 40.0),
    ] {
        let p = [
            surface.position[0] + dx,
            surface.position[1] + 1.0,
            surface.position[2] + dz,
        ];
        if rooms.zone_at(p, None) == zone::NONE && rooms.zone_at(p, Some(&world)) == zone::SURFACE {
            exit = Some(p);
            break;
        }
    }
    assert!(
        exit.is_some(),
        "no off-grid surface point resolved via colliders"
    );
    // Points around every room off the registered cells (the rest of multi-cell rooms...).
    let registered: Vec<[i32; 3]> = facility.rooms.iter().map(|r| coords(r.position)).collect();
    let (mut tried, mut found) = (0, 0);
    for r in &facility.rooms {
        for (dx, dz) in [(10.0, 0.0), (-10.0, 0.0), (0.0, 10.0), (0.0, -10.0)] {
            let p = [r.position[0] + dx, r.position[1] + 1.0, r.position[2] + dz];
            if registered.contains(&coords(p)) {
                continue;
            }
            tried += 1;
            if rooms.zone_at(p, Some(&world)) != zone::NONE {
                found += 1;
            }
        }
    }
    eprintln!("{found}/{tried} off-grid points found a zone");
    assert!(found > 0);
}
