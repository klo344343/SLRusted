//! The OH-58D's capsules are a moving collision body, not part of the room's static geometry, and
//! their `Colliders/m_IsActive` curve switches both the query and Rapier colliders off in flight.
//! Needs the extracted data (skipped otherwise).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use sl_game::chopper::{CHOPPER_GROUP, Chopper, body_id, is_chopper_body};
use sl_game::collision::{Extras, build_collisions};
use sl_game::map::map_objects;
use sl_mapgen::{DotNetRandom, MapGenData, MapGenerator, distribute_structures};
use sl_physics::Filter;
use sl_physics::data::ColliderFile;

fn is_chopper_path(path: &str) -> bool {
    path.contains("/Chopper/OH-58D/Colliders/")
}

#[test]
fn chopper_colliders_follow_the_animation_and_honour_activation() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/colliders.json",
        "world/chopper.json",
    ]
    .map(|p| root.join(p));
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data missing");
        return;
    }
    let data = ColliderFile::load(&paths[3]).unwrap();
    let animated: usize = data
        .prefabs
        .values()
        .flat_map(|colliders| colliders.iter())
        .filter(|c| c.animated.as_deref() == Some("chopper"))
        .count();
    if animated == 0 {
        panic!("colliders.json has no animated chopper capsules: regenerate it");
    }
    let chopper_file = sl_game::chopper::ChopperFile::load(&paths[4]).unwrap();

    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let mapgen = MapGenData::load(&paths[2]).unwrap();
    // 15.0: the chopper flies only over the Christmas surface variant.
    let facility = MapGenerator::new(&mapgen)
        .unwrap()
        .with_holiday(sl_mapgen::Holiday::Christmas)
        .generate(12345);
    let (objects, _) = map_objects(&facility, &templates);
    let owners: HashMap<(usize, String), u32> = objects
        .iter()
        .enumerate()
        .map(|(i, o)| ((o.instance, o.path.clone()), 100 + i as u32))
        .collect();
    let structures = distribute_structures(&mapgen, &facility, &mut DotNetRandom::new(7)).unwrap();
    let (mut physics, missing) = build_collisions(
        &data,
        &facility,
        &owners,
        Extras {
            structures: &structures,
            chopper: Some(&chopper_file),
            ..Extras::default()
        },
    )
    .unwrap();
    assert!(missing.is_empty(), "{missing:?}");

    // The same capsules must not also remain baked into the room: that would leave two colliders
    // at the authored pose, one of them forever solid while the chopper flies.
    assert!(
        physics
            .instances()
            .iter()
            .all(|i| !is_chopper_path(&i.path)),
        "a chopper capsule was placed in the static hierarchy"
    );
    let static_count = physics.instances().len();
    let dynamic: Vec<usize> = (static_count..static_count + physics.dynamic_count())
        .filter(|&i| {
            physics
                .instance(i)
                .is_some_and(|inst| is_chopper_path(&inst.path))
        })
        .collect();
    let bodies: Vec<(u32, _, _)> = physics
        .bodies()
        .into_iter()
        .filter(|(id, _, _)| is_chopper_body(*id))
        .collect();
    assert!(!bodies.is_empty(), "no chopper body was registered");
    assert!(bodies.iter().all(|(id, _, _)| *id >= body_id(0)));
    assert_eq!(dynamic.len(), 3 * bodies.len());

    let mask = Filter::solid(physics.layers().mask(&["Default"]));
    let inside = |physics: &sl_physics::PhysicsWorld, index: usize| {
        let point = physics.instance_interior_point(index).unwrap();
        physics
            .overlap_sphere(point, 0.01, mask)
            .iter()
            .any(|hit| hit.group == CHOPPER_GROUP && hit.instance == index)
    };
    assert!(
        inside(&physics, dynamic[0]),
        "the parked chopper must be solid"
    );
    let rapier = physics.dynamics().unwrap().group_colliders(CHOPPER_GROUP);
    assert_eq!(rapier, (dynamic.len(), dynamic.len()));

    // `Startup.anim` writes m_IsActive = 0 at 6.25 s. The server must switch both worlds off.
    let mut animator = Chopper::new(chopper_file);
    assert_eq!(animator.attach(&physics), bodies.len());
    for _ in 0..100 {
        let poses = animator.tick(0.1);
        for (id, position, rotation) in poses {
            assert!(physics.set_body_pose(id, position, rotation));
        }
        physics.set_group_enabled(CHOPPER_GROUP, animator.is_active());
    }
    assert!(
        !animator.is_active(),
        "the chopper should be in its invisible flight phase"
    );
    assert!(
        !physics
            .overlap_sphere(
                physics.instance_interior_point(dynamic[0]).unwrap(),
                0.01,
                mask
            )
            .iter()
            .any(|hit| hit.group == CHOPPER_GROUP),
        "a disabled chopper still blocks the query world"
    );
    let rapier = physics.dynamics().unwrap().group_colliders(CHOPPER_GROUP);
    assert_eq!(
        rapier.1, 0,
        "a disabled chopper still blocks Rapier pickups"
    );

    // Enabling the group again finds the capsule at its new, animated position, not the old one.
    physics.set_group_enabled(CHOPPER_GROUP, true);
    assert!(inside(&physics, dynamic[0]));
    let rapier = physics.dynamics().unwrap().group_colliders(CHOPPER_GROUP);
    assert_eq!(rapier.1, dynamic.len());
}
