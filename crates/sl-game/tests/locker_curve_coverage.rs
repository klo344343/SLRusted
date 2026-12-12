//! Regression for native vs. fallback coverage in the 15.0 locker extraction.

mod locker_fixtures;

use std::{env, fs, path::Path};

use serde::Deserialize;
use sl_game::locker_curves::ChamberCurves;
use sl_proto::templates::DoorCompiledCurves;

#[derive(Deserialize)]
struct Extracted {
    prefabs: Vec<Prefab>,
}
#[derive(Deserialize)]
struct Prefab {
    object: String,
    chambers: Vec<Chamber>,
}
#[derive(Deserialize)]
struct Chamber {
    path: String,
    panels: Vec<Panel>,
    compiled_curves: Option<DoorCompiledCurves>,
}
#[derive(Deserialize)]
struct Panel {
    path: String,
    #[serde(default)]
    center: Option<[f32; 3]>,
}

#[test]
fn locker_curve_coverage_matches_15_0() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/locker_anim.json");
    if !locker_fixtures::available([path.as_path()]) {
        return;
    }
    let d: Extracted = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let (mut native, mut center, mut rejected) = (0, 0, Vec::new());
    for p in &d.prefabs {
        for c in &p.chambers {
            assert!(
                c.compiled_curves.is_some(),
                "regenerate locker_anim.json: {} {}",
                p.object,
                c.path
            );
            if c.panels.iter().any(|x| x.center.is_some()) {
                center += 1;
                continue;
            }
            let paths: Vec<&str> = c.panels.iter().map(|x| x.path.as_str()).collect();
            let ok = c
                .compiled_curves
                .as_ref()
                .is_some_and(|cc| ChamberCurves::new(cc, &paths).is_some());
            if ok {
                native += 1;
            } else {
                rejected.push(format!("{} {}", p.object, c.path));
            }
        }
    }
    rejected.sort_unstable();
    assert_eq!((native, center), (41, 4));
    assert_eq!(
        rejected,
        [
            "RifleRackStructure (FRMG0) Chambers & Spawnpoints/FRMGO Spawn",
            "RifleRackStructure Chambers & Spawnpoints/E11spawn",
        ]
    );
    eprintln!(
        "native={native} center={center} rejected={} {rejected:?}",
        rejected.len()
    );
}
