//! Compares native passive pickup traces against the extracted Rapier prototypes.

use std::{env, error::Error, fs, path::Path};

use serde::Deserialize;
use sl_physics::{
    data::{ColliderData, ColliderFile, WorldBuilder},
    dynamics::Motion,
};

#[derive(Deserialize)]
struct Trace {
    format: String,
    game_version: String,
    fixed_step: f64,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    item: String,
    asset_id: u32,
    input: String,
    collision_detection: String,
    samples: Vec<Sample>,
}

#[derive(Deserialize)]
struct Sample {
    tick: usize,
    position: [f32; 3],
    rotation: [f32; 4],
    velocity: [f32; 3],
    angular_velocity: [f32; 3],
    sleeping: bool,
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
}

fn main() -> Result<(), Box<dyn Error>> {
    let paths: Vec<_> = env::args_os().skip(1).collect();
    let [trace, colliders] = paths.as_slice() else {
        return Err("usage: unity_pickup_replay <passive-pickups-v1.json> <colliders.json>".into());
    };
    let Trace {
        format,
        game_version,
        fixed_step,
        cases,
    } = serde_json::from_slice(&fs::read(trace)?)?;
    if format != "sloracle-passive-pickups-v1"
        || !fixed_step.is_finite()
        || fixed_step <= 0.0
        || cases.is_empty()
    {
        return Err("invalid passive pickup trace".into());
    }
    let mut data = ColliderFile::load(Path::new(colliders))?;
    let extracted_step = data
        .dynamics
        .as_ref()
        .ok_or("missing extracted rigid bodies")?
        .fixed_step;
    if (fixed_step - extracted_step).abs() > 1e-8 {
        return Err(
            format!("fixed-step mismatch: Unity {fixed_step}, extracted {extracted_step}").into(),
        );
    }
    let floor_layer = data
        .layers
        .iter()
        .position(|name| name == "Default")
        .ok_or("missing Default layer")?;
    let floor: ColliderData = serde_json::from_value(serde_json::json!({
        "layer": floor_layer, "matrix": [1, 0, 0, 0, 0, 1, 0, -0.5, 0, 0, 1, 0],
        "identity": null, "path": "oracle floor", "shape": "box", "center": [0, 0, 0], "size": [12, 1, 12],
    }))?;
    data.prefabs.insert("oracle-floor".into(), vec![floor]);
    println!("game={game_version} fixed_step={fixed_step}");
    let mut compared = 0;
    for case in cases {
        let first = case.samples.first().ok_or("missing initial sample")?;
        let mut builder = WorldBuilder::new(&data);
        builder.add_prefab("oracle-floor", [0.0; 3], [0.0, 0.0, 0.0, 1.0], 0, |_| 0)?;
        let mut world = builder.build_with_dynamics()?;
        let dynamics = world.dynamics_mut().ok_or("missing Rapier world")?;
        let ccd = case.collision_detection != "Discrete";
        if !dynamics.spawn(
            1,
            case.asset_id,
            Motion {
                position: first.position,
                rotation: first.rotation,
                velocity: first.velocity,
                angular_velocity: first.angular_velocity,
                sleeping: first.sleeping,
            },
            None,
            ccd,
        ) {
            println!(
                "item={} input={} skipped=missing_passive_prototype asset_id={}",
                case.item, case.input, case.asset_id
            );
            continue;
        }
        compared += 1;
        let mut max_error: f32 = 0.0;
        let mut final_error = 0.0;
        let mut unity_sleep = None;
        let mut rust_sleep = None;
        let mut updates = Vec::new();
        for (tick, sample) in case.samples.iter().enumerate() {
            if tick != sample.tick
                || !sample
                    .position
                    .iter()
                    .chain(&sample.rotation)
                    .chain(&sample.velocity)
                    .chain(&sample.angular_velocity)
                    .all(|value| value.is_finite())
            {
                return Err(format!("invalid frame {tick} for {}", case.item).into());
            }
            if tick != 0 {
                dynamics.advance(extracted_step, &mut updates);
            }
            let actual = dynamics.motion(1).ok_or("rigid body removed")?;
            final_error = distance(sample.position, actual.position);
            max_error = max_error.max(final_error);
            if sample.sleeping {
                unity_sleep.get_or_insert(tick);
            }
            if actual.sleeping {
                rust_sleep.get_or_insert(tick);
            }
        }
        println!(
            "item={} input={} max_error_m={max_error:.4} final_error_m={final_error:.4} unity_sleep_tick={unity_sleep:?} rust_sleep_tick={rust_sleep:?}",
            case.item, case.input
        );
    }
    if compared == 0 {
        return Err("no matching passive pickup prototypes".into());
    }
    Ok(())
}
