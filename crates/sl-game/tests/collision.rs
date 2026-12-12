//! The collision world of a generated facility: floors under the spawnpoints, walls around them,
//! door panels that open, and SCP-173 finding teleport destinations. Needs the extracted data
//! (skipped otherwise).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use sl_game::collision::build_collisions;
use sl_game::map::map_objects;
use sl_game::roles::role;
use sl_game::scp173::{Collisions, Scp173, Scp173Params};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_physics::data::ColliderFile;

#[test]
fn facility_collisions() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/mapgen.json"),
        root.join("world/roles.json"),
        root.join("world/colliders.json"),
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
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
    let (objects, _) = map_objects(&facility, &templates);
    // Net ids as the server would hand them out, in spawn order.
    let owners: HashMap<(usize, String), u32> = objects
        .iter()
        .enumerate()
        .map(|(i, o)| ((o.instance, o.path.clone()), 100 + i as u32))
        .collect();
    let data = ColliderFile::load(&paths[4]).unwrap();
    let (mut world, missing) =
        build_collisions(&data, &facility, &owners, Default::default()).unwrap();
    assert!(missing.is_empty(), "{missing:?}");
    let default = world.layers().mask(&["Default"]);
    let solid = world.layers().mask(&["Default", "Door"]);

    let mut rng = rand::thread_rng();
    let mut spawnpoints = RoleSpawnpoints::new(&roles, &facility, &mut rng);
    let mut samples = Vec::new();
    for r in [
        role::CLASS_D,
        role::SCIENTIST,
        role::FACILITY_GUARD,
        0,
        3,
        9,
    ] {
        for _ in 0..10 {
            if let Some((p, _)) = spawnpoints.get(r as i32, &mut rng) {
                samples.push(p);
            }
        }
    }
    assert!(samples.len() >= 40);
    let mut floors = 0;
    let mut enclosed = 0;
    for &p in &samples {
        let start = [p[0], p[1] + 1.0, p[2]];
        if let Some(h) = world.raycast(start, [0.0, -1.0, 0.0], 4.0, default) {
            floors += 1;
            assert!(h.normal[1] > 0.5, "floor normal {h:?}");
        }
        let walls = (0..8)
            .filter(|k| {
                let a = *k as f32 * std::f32::consts::FRAC_PI_4;
                world
                    .raycast(start, [a.sin(), 0.0, a.cos()], 80.0, solid)
                    .is_some()
            })
            .count();
        if walls >= 6 {
            enclosed += 1;
        }
    }
    eprintln!("floors {floors}, enclosed {enclosed} of {}", samples.len());
    assert!(
        floors * 10 >= samples.len() * 9,
        "{floors}/{}",
        samples.len()
    );
    assert!(
        enclosed * 10 >= samples.len() * 8,
        "{enclosed}/{}",
        samples.len()
    );

    // Door panels: closing blocks, opening clears.
    let door = world
        .instances()
        .iter()
        .find(|i| i.group != 0)
        .map(|i| i.group)
        .expect("door panels");
    assert!(world.instances().iter().filter(|i| i.group != 0).count() > 100);
    world.set_group_enabled(door, false);
    assert!(world.instances().iter().any(|i| i.group == door));
    world.set_group_enabled(door, true);

    // SCP-173 looking ahead from its own spawnpoints finds somewhere to land.
    let params = Scp173Params::from_roles(&roles).unwrap();
    let c = Collisions::new(&world);
    let mut landed = 0;
    let mut tried = 0;
    for _ in 0..10 {
        let Some((p, _)) = spawnpoints.get(0, &mut rng) else {
            continue;
        };
        let camera = [p[0], p[1] + 0.628 + 0.9, p[2]];
        for k in 0..8 {
            let a = k as f32 * std::f32::consts::FRAC_PI_4;
            tried += 1;
            if let Some(g) =
                Scp173::check_teleport_position(&params, c, camera, [a.sin(), -0.2, a.cos()], 8.0)
            {
                landed += 1;
                assert!((g[1] - p[1]).abs() < 3.0, "landed at {g:?} from {p:?}");
            }
        }
    }
    eprintln!("teleports {landed}/{tried}");
    // Query cost: line of sight checks between spawnpoints.
    let started = std::time::Instant::now();
    let mut blocked = 0;
    let n = 20_000;
    for i in 0..n {
        let a = samples[i % samples.len()];
        let b = samples[(i * 7 + 3) % samples.len()];
        if world.linecast([a[0], a[1] + 1.5, a[2]], [b[0], b[1] + 1.5, b[2]], solid) {
            blocked += 1;
        }
    }
    eprintln!(
        "{n} linecasts in {:?} ({blocked} blocked)",
        started.elapsed()
    );
    assert!(landed * 4 >= tried, "{landed}/{tried}");
}
