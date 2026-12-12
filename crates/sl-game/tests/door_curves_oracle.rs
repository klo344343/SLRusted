//! Compare extracted source curves against recorded Unity Animator time and blend weights.
//! This does not yet test the runtime state machine or the positions of collision shapes.

use std::{env, fs, path::PathBuf};

use serde::Deserialize;
use sl_game::door_curves::{Playback, blend, leaf_motion, position, rotation};
use sl_physics::math::Affine;
use sl_proto::templates::DoorAnimation;

#[derive(Deserialize)]
struct Trace {
    format: String,
    door_root: Pose,
    samples: Vec<Sample>,
}
#[derive(Deserialize)]
struct Sample {
    phase: String,
    dt: f32,
    layers: Vec<Layer>,
    leaves: Vec<Leaf>,
    colliders: Vec<Leaf>,
}
#[derive(Deserialize)]
struct Layer {
    normalized_time: f32,
    transition: bool,
    next_normalized_time: Option<f32>,
    clips: Vec<Clip>,
}
#[derive(Deserialize)]
struct Clip {
    name: String,
    weight: f32,
}
#[derive(Deserialize)]
struct Leaf {
    path: String,
    transform: Pose,
}
#[derive(Deserialize)]
struct Pose {
    local_position: [f32; 3],
    local_rotation: [f32; 4],
    world_position: [f32; 3],
    world_rotation: [f32; 4],
    world_scale: [f32; 3],
}

#[test]
fn lcz_streamed_positions_match_unity_recorded_animator_state() {
    let Some(oracle) = env::var_os("SLRUSTED_DOOR_ORACLE") else {
        eprintln!("skipped: optional private Unity door Oracle path not supplied");
        return;
    };
    let identities = PathBuf::from(
        env::var_os("SLRUSTED_DOOR_IDENTITIES")
            .expect("SLRUSTED_DOOR_IDENTITIES is required with the Oracle"),
    );
    let doc: serde_json::Value =
        serde_json::from_slice(&fs::read(identities).expect("cannot read extracted identities"))
            .expect("invalid identities JSON");
    let prefab = doc["prefabs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["object"] == "LCZ BreakableDoor")
        .expect("LCZ door prefab missing");
    let animation: DoorAnimation = prefab["behaviours"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|b| b.get("door")?.get("animation"))
        .map(|a| serde_json::from_value(a.clone()).expect("invalid door animation"))
        .expect("door animation missing");
    let clips = animation
        .compiled_curves
        .expect("regenerate identities.json with streamed door curves");
    let trace: Trace = serde_json::from_slice(&fs::read(oracle).expect("cannot read door Oracle"))
        .expect("invalid door Oracle");
    assert_eq!(trace.format, "sloracle-door-animation-v1");
    let mut count = 0;
    let mut worst = 0.0_f32;
    let mut rotation_count = 0;
    let mut rotation_worst = 0.0_f32;
    let mut collider_worst = 0.0_f32;
    let start = trace.samples.iter().find(|s| s.phase == "open").unwrap();
    let root = Affine::from_pose(
        trace.door_root.world_position,
        trace.door_root.world_rotation,
    )
    .then(&Affine::scaling(trace.door_root.world_scale));
    for sample in trace
        .samples
        .iter()
        .filter(|s| s.phase == "open" || s.phase == "close")
    {
        let layer = sample.layers.first().expect("missing Animator layer");
        let (target, previous) = if sample.phase == "open" {
            (&clips.open, &clips.close)
        } else {
            (&clips.close, &clips.open)
        };
        for suffix in ["Door_Left_Group", "Door_Right_Group"] {
            let leaf = sample
                .leaves
                .iter()
                .find(|l| l.path.ends_with(suffix))
                .expect("missing leaf");
            let expected = if layer.transition {
                let old = position(previous, &leaf.path, 1.0).expect("missing previous clip curve");
                let new = position(
                    target,
                    &leaf.path,
                    layer.next_normalized_time.expect("missing next state time"),
                )
                .expect("missing next clip curve");
                blend(
                    old,
                    new,
                    1.0 - layer.clips.first().expect("missing clip weight").weight,
                )
                .unwrap()
            } else {
                position(target, &leaf.path, layer.normalized_time).expect("missing clip curve")
            };
            let error = expected
                .iter()
                .zip(leaf.transform.local_position)
                .map(|(a, b)| (a - b).powi(2))
                .sum::<f32>()
                .sqrt();
            worst = worst.max(error);
            count += 1;
            let (source, source_time, target_time, weight) = if layer.transition {
                (
                    previous,
                    1.0,
                    layer.next_normalized_time.unwrap(),
                    1.0 - layer.clips[0].weight,
                )
            } else {
                (target, layer.normalized_time, layer.normalized_time, 1.0)
            };
            let motion = leaf_motion(
                root,
                &clips.close,
                source,
                source_time,
                target,
                target_time,
                weight,
                &leaf.path,
            )
            .expect("missing motion");
            let original = start
                .colliders
                .iter()
                .find(|c| c.path.starts_with(&format!("{}/", leaf.path)))
                .unwrap();
            let observed = sample
                .colliders
                .iter()
                .find(|c| c.path == original.path)
                .unwrap();
            let actual = motion.point(original.transform.world_position);
            let error = actual
                .iter()
                .zip(observed.transform.world_position)
                .map(|(a, b)| (a - b).powi(2))
                .sum::<f32>()
                .sqrt();
            collider_worst = collider_worst.max(error);
            if !layer.transition {
                let expected = rotation(target, &leaf.path, layer.normalized_time)
                    .expect("missing Euler curve");
                let dot = expected
                    .iter()
                    .zip(leaf.transform.local_rotation)
                    .map(|(a, b)| a * b)
                    .sum::<f32>()
                    .abs()
                    .min(1.0);
                rotation_worst = rotation_worst.max(2.0 * dot.acos());
                rotation_count += 1;
            }
        }
    }
    assert!(count > 0, "Oracle contained no comparable samples");
    eprintln!("Unity Animator leaf positions: {count} samples; max error {worst:.9} m");
    assert!(worst < 0.0001, "streamed curve mismatch: {worst} m");
    eprintln!("Unity collider positions: max error {collider_worst:.6} m");
    assert!(
        collider_worst < 0.0005,
        "collider transform mismatch: {collider_worst} m"
    );
    eprintln!(
        "Unity Animator leaf rotations: {rotation_count} samples; max error {rotation_worst:.6} rad"
    );
    assert!(
        rotation_count > 0 && rotation_worst < 0.002,
        "streamed rotation mismatch: {rotation_worst} rad"
    );

    let mut interrupt_worst = 0.0_f32;
    let mut interrupt_count = 0;
    for sample in trace
        .samples
        .iter()
        .filter(|s| s.phase == "reverse_to_close" || s.phase == "reverse_to_open")
    {
        let layer = &sample.layers[0];
        let source = match layer.clips[0].name.as_str() {
            "LC_Opened" => &clips.open,
            "LC_Closed" => &clips.close,
            other => panic!("unexpected clip {other}"),
        };
        let target = if layer.transition {
            if layer.clips[0].name == "LC_Opened" {
                &clips.close
            } else {
                &clips.open
            }
        } else {
            source
        };
        let target_time = if layer.transition {
            layer.next_normalized_time.unwrap()
        } else {
            layer.normalized_time
        };
        let weight = if layer.transition {
            1.0 - layer.clips[0].weight
        } else {
            1.0
        };
        for leaf in &sample.leaves {
            let motion = leaf_motion(
                root,
                &clips.close,
                source,
                layer.normalized_time,
                target,
                target_time,
                weight,
                &leaf.path,
            )
            .unwrap();
            let original = start
                .colliders
                .iter()
                .find(|c| c.path.starts_with(&format!("{}/", leaf.path)))
                .unwrap();
            let observed = sample
                .colliders
                .iter()
                .find(|c| c.path == original.path)
                .unwrap();
            let actual = motion.point(original.transform.world_position);
            let error = actual
                .iter()
                .zip(observed.transform.world_position)
                .map(|(a, b)| (a - b).powi(2))
                .sum::<f32>()
                .sqrt();
            interrupt_worst = interrupt_worst.max(error);
            interrupt_count += 1;
        }
    }
    eprintln!(
        "Unity interrupted collider poses: {interrupt_count} samples; max error {interrupt_worst:.6} m"
    );
    assert!(
        interrupt_count > 0 && interrupt_worst < 0.0005,
        "interrupted collider mismatch: {interrupt_worst} m"
    );

    for (phase, opening) in [("open", true), ("close", false)] {
        let mut clock = Playback::settled(!opening);
        clock.begin(opening);
        let mut max_error = 0.0_f32;
        for sample in trace.samples.iter().filter(|s| s.phase == phase) {
            clock.advance(&clips, sample.dt);
            let (source_open, source_time, target_open, target_time, weight) = clock.state(&clips);
            let source = if source_open {
                &clips.open
            } else {
                &clips.close
            };
            let target = if target_open {
                &clips.open
            } else {
                &clips.close
            };
            for leaf in &sample.leaves {
                let motion = leaf_motion(
                    root,
                    &clips.close,
                    source,
                    source_time,
                    target,
                    target_time,
                    weight,
                    &leaf.path,
                )
                .unwrap();
                let original = start
                    .colliders
                    .iter()
                    .find(|c| c.path.starts_with(&format!("{}/", leaf.path)))
                    .unwrap();
                let observed = sample
                    .colliders
                    .iter()
                    .find(|c| c.path == original.path)
                    .unwrap();
                let actual = motion.point(original.transform.world_position);
                let error = actual
                    .iter()
                    .zip(observed.transform.world_position)
                    .map(|(a, b)| (a - b).powi(2))
                    .sum::<f32>()
                    .sqrt();
                max_error = max_error.max(error);
            }
        }
        eprintln!("Animator clock {phase}: max collider error {max_error:.6} m");
        assert!(
            max_error < 0.002,
            "Animator clock mismatch {phase}: {max_error} m"
        );
    }
}
