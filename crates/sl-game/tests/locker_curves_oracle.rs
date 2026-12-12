//! Compares the native locker chamber evaluator with a recorded Unity Animator trace of the
//! Experimental Weapon Locker, including the cross-fade and descendant colliders.

mod locker_fixtures;

use std::{env, fs, path::Path};

use serde::Deserialize;
use sl_game::door_curves::Playback;
use sl_game::locker_curves::ChamberCurves;
use sl_physics::math::{Affine, q_from_affine};
use sl_proto::templates::DoorCompiledCurves;

#[derive(Deserialize)]
struct Trace {
    format: String,
    root: Pose,
    game_version: String,
    samples: Vec<Sample>,
}

#[derive(Deserialize)]
struct Sample {
    phase: String,
    dt: f32,
    normalized_time: f32,
    transition: bool,
    transforms: Vec<NamedPose>,
    clips: Vec<Clip>,
    colliders: Vec<NamedPose>,
}

#[derive(Deserialize)]
struct Clip {
    weight: f32,
}

#[derive(Deserialize)]
struct NamedPose {
    path: String,
    pose: Pose,
}

#[derive(Deserialize)]
struct Pose {
    world_position: [f32; 3],
    world_rotation: [f32; 4],
}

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
}

fn affine(pose: &Pose) -> Affine {
    Affine::from_pose(pose.world_position, pose.world_rotation)
}

/// Largest absolute translation difference and quaternion angle between two poses.
fn difference(a: &Affine, b: &Affine) -> (f32, f32) {
    let position = (0..3)
        .map(|i| (a.0[i][3] - b.0[i][3]).abs())
        .fold(0.0, f32::max);
    let (qa, qb) = (q_from_affine(a), q_from_affine(b));
    let dot = qa
        .iter()
        .zip(qb)
        .map(|(x, y)| x * y)
        .sum::<f32>()
        .abs()
        .clamp(0.0, 1.0);
    (position, 2.0 * dot.acos().to_degrees())
}

#[test]
fn experimental_locker_curves_match_unity_intermediate_poses() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let data = root.join("data/world/locker_anim.json");
    let schema_path = root.join("data/schema/schema.json");
    if !locker_fixtures::available([data.as_path(), schema_path.as_path()]) {
        return;
    }
    let schema =
        sl_proto::Schema::load(&schema_path).expect("cannot load matching protocol schema");
    // The extracted protocol schema stores the numeric triplet. Keep the *full* native
    // build pinned: another 15.0 prerelease (or a trace from 14.2.9) is not evidence.
    let (native_build, default_oracle) = match schema.game_version.as_deref() {
        Some("14.2.9") => (
            "14.2.9",
            "AppData/development/oracle-alpha3/locker2/experimental-locker-v1.json",
        ),
        Some("15.0.0") => (
            "15.0.0-public-beta-early-750ba439",
            "AppData/development/migration15/oracle15-out/experimental-locker-v1.json",
        ),
        other => panic!("no verified native locker capture build for schema {other:?}"),
    };
    let oracle =
        env::var_os("SLRUSTED_LOCKER_ORACLE").map_or_else(|| root.join(default_oracle), Into::into);
    if !locker_fixtures::available([oracle.as_path()]) {
        return;
    }
    let extracted: Extracted =
        serde_json::from_slice(&fs::read(&data).expect("cannot read locker_anim.json"))
            .expect("invalid locker_anim.json");
    let prefab = extracted
        .prefabs
        .iter()
        .find(|prefab| prefab.object == "Experimental Weapon Locker")
        .expect("the Experimental Weapon Locker prefab is missing");
    let chamber = prefab
        .chambers
        .iter()
        .find(|chamber| chamber.path == "GFX")
        .expect("the EWL chamber is missing");
    let curves = chamber
        .compiled_curves
        .as_ref()
        .expect("regenerate locker_anim.json with compiled curves");
    let linear: Vec<&str> = chamber
        .panels
        .iter()
        .map(|panel| panel.path.as_str())
        .collect();
    let chamber_curves = ChamberCurves::new(curves, &linear)
        .expect("the EWL clips must be supported by the native evaluator");
    let trace: Trace =
        serde_json::from_slice(&fs::read(&oracle).expect("cannot read the locker Oracle"))
            .expect("invalid locker Oracle");
    assert_eq!(trace.format, "sloracle-experimental-locker-v1");
    let world_root = affine(&trace.root);
    // The closed end of the close phase reproduces the authored rest pose (`validate_endpoints`).
    let closed = trace
        .samples
        .iter()
        .rev()
        .find(|sample| {
            sample.phase == "close" && !sample.transition && sample.normalized_time >= 1.0
        })
        .expect("no settled closed sample in the Oracle");
    assert_eq!(
        trace.game_version, native_build,
        "locker trace build does not match the loaded schema"
    );
    assert_eq!(trace.samples.len(), 600);
    for (phase, opening) in [("open", true), ("close", false)] {
        let mut clock = Playback::settled(!opening);
        clock.begin(opening);
        let mut frames = [0; 2];
        let mut worst = [(0.0_f32, 0.0_f32); 2];
        let mut glass_colliders = 0;
        let mut pickup_worst = [(0.0_f32, 0.0_f32); 2];
        let mut worst_weight = 0.0_f32;
        for sample in trace.samples.iter().filter(|sample| sample.phase == phase) {
            clock.advance(curves, sample.dt);
            let (source, _, target, target_time, weight) = clock.state(curves);
            assert_eq!(target, opening);
            assert_eq!(source != target, sample.transition);
            if sample.transition {
                // This capture records GetCurrentAnimatorClipInfo (source only).
                assert_eq!(sample.clips.len(), 1);
                worst_weight = worst_weight.max((1.0 - weight - sample.clips[0].weight).abs());
            } else {
                assert!((target_time - sample.normalized_time).abs() < 1e-4);
            }
            let bucket = usize::from(sample.transition);
            frames[bucket] += 1;
            let motions = chamber_curves
                .motions(&clock, world_root)
                .expect("the evaluator rejected a recorded state");
            for (path, motion) in &motions {
                let pose = |frame: &Sample| {
                    affine(
                        &frame
                            .transforms
                            .iter()
                            .find(|t| t.path == *path)
                            .unwrap_or_else(|| panic!("no Oracle transform for {path}"))
                            .pose,
                    )
                };
                let (p, r) = difference(&motion.then(&pose(closed)), &pose(sample));
                worst[bucket].0 = worst[bucket].0.max(p);
                worst[bucket].1 = worst[bucket].1.max(r);
            }
            for (authored, observed) in closed.colliders.iter().zip(&sample.colliders) {
                assert_eq!(authored.path, observed.path);
                let Some((path, motion)) = motions
                    .iter()
                    .filter(|(path, _)| {
                        authored.path == *path
                            || authored
                                .path
                                .strip_prefix(path)
                                .is_some_and(|tail| tail.starts_with('/'))
                    })
                    .max_by_key(|(path, _)| path.len())
                else {
                    continue;
                };
                glass_colliders += usize::from(path.ends_with("/EWL_Innter_Glass_Door"));
                let (p, r) = difference(
                    &motion.then(&affine(&authored.pose)),
                    &affine(&observed.pose),
                );
                // Runtime item bodies are not authored locker panel colliders. Record the
                // rigid-attachment residual separately without treating the item as a leaf.
                let stats = if authored.path.contains("Pickup(Clone)/") {
                    &mut pickup_worst
                } else {
                    &mut worst
                };
                stats[bucket].0 = stats[bucket].0.max(p);
                stats[bucket].1 = stats[bucket].1.max(r);
            }
            assert_eq!(closed.colliders.len(), sample.colliders.len());
        }
        assert_eq!(frames, [285, 15], "{phase}: post-transition / transition");
        assert!(
            glass_colliders == 600,
            "{phase}: expected two glass box colliders per frame"
        );
        eprintln!(
            "EWL {phase}: {} post-transition / {} transition frames; glass collider poses={glass_colliders}; max source weight error={worst_weight:.3e}",
            frames[0], frames[1]
        );
        eprintln!(
            "EWL {phase}: recorded runtime pickup rigid-attachment residual (m, deg), post-transition / transition: {pickup_worst:?}"
        );
        assert!(worst_weight < 1e-4);
        for (segment, (position, rotation)) in
            ["post-transition", "transition"].into_iter().zip(worst)
        {
            eprintln!("EWL {phase} {segment}: max error {position:.3e} m / {rotation:.4} deg");
            // With f32 recorded quaternions, acos(dot) has a resolution of a few 1e-2 degrees.
            assert!(
                position < 1e-3 && rotation < 0.1,
                "{phase} {segment}: pose mismatch"
            );
        }
    }
}
