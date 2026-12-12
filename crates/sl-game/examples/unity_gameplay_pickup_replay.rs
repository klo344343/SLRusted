//! Replays motion captured from native inventory drops and throws up to a module change.
//! The inputs are the native spawn pose/velocities, not simulated client throw requests.

use std::{collections::HashMap, env, error::Error, fs, path::Path};

use serde::Deserialize;
use sl_game::{
    collision::build_collisions,
    geometry::{length, sub},
    map::map_objects,
};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_physics::{
    data::{ColliderData, ColliderFile, WorldBuilder},
    dynamics::Motion,
};

#[derive(Deserialize)]
struct Trace {
    format: String,
    game_version: String,
    unity_version: String,
    seed: i32,
    fixed_step: f64,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    item: String,
    item_type: i32,
    asset_id: u32,
    input: String,
    attachment_code: Option<u32>,
    pitch_down: Option<f32>,
    #[serde(default)]
    isolated_floor: bool,
    samples: Vec<Sample>,
}

#[derive(Deserialize)]
struct Sample {
    fixed_time: f64,
    mass: f32,
    physics_module: String,
    position: [f32; 3],
    rotation: [f32; 4],
    velocity: [f32; 3],
    angular_velocity: [f32; 3],
    sleeping: bool,
}

fn main() -> Result<(), Box<dyn Error>> {
    let paths: Vec<_> = env::args_os().skip(1).collect();
    let [trace, data] = paths.as_slice() else {
        return Err(
            "usage: unity_gameplay_pickup_replay <gameplay-pickups-v1.json> <data-dir>".into(),
        );
    };
    let trace: Trace = serde_json::from_slice(&fs::read(trace)?)?;
    if trace.format != "sloracle-gameplay-pickups-v1"
        || !trace.fixed_step.is_finite()
        || trace.fixed_step <= 0.0
        || trace.cases.is_empty()
    {
        return Err("invalid gameplay pickup trace".into());
    }
    let data = Path::new(data);
    let colliders = ColliderFile::load(&data.join("world/colliders.json"))?;
    let step = colliders
        .dynamics
        .as_ref()
        .ok_or("missing rigid bodies")?
        .fixed_step;
    if (step - trace.fixed_step).abs() > 1e-8 {
        return Err(format!(
            "fixed-step mismatch: Unity {}, Rust {step}",
            trace.fixed_step
        )
        .into());
    }
    let isolated_floor = trace.cases[0].isolated_floor;
    if trace
        .cases
        .iter()
        .any(|case| case.isolated_floor != isolated_floor)
    {
        return Err("mixed replay scenes".into());
    }
    let mut physics = if isolated_floor {
        let mut colliders = colliders;
        let default = colliders
            .layers
            .iter()
            .position(|name| name == "Default")
            .ok_or("missing Default layer")?;
        let floor: ColliderData = serde_json::from_value(serde_json::json!({
            "layer": default, "matrix": [1, 0, 0, 300, 0, 1, 0, 99.5, 0, 0, 1, 300],
            "identity": null, "path": "Oracle shallow floor", "shape": "box", "center": [0, 0, 0], "size": [40, 1, 40],
        }))?;
        colliders
            .prefabs
            .insert("oracle-shallow-floor".into(), vec![floor]);
        let mut builder = WorldBuilder::new(&colliders);
        builder.add_prefab(
            "oracle-shallow-floor",
            [0.0; 3],
            [0.0, 0.0, 0.0, 1.0],
            0,
            |_| 0,
        )?;
        builder.build_with_dynamics()?
    } else {
        let schema = sl_proto::Schema::load(&data.join("schema/schema.json"))?;
        let templates = sl_proto::Templates::load(&schema, &data.join("world/identities.json"))?;
        let facility = MapGenerator::new(&MapGenData::load(data.join("world/mapgen.json"))?)?
            .generate(trace.seed);
        let (objects, _) = map_objects(&facility, &templates);
        let owners: HashMap<_, _> = objects
            .iter()
            .enumerate()
            .map(|(index, object)| ((object.instance, object.path.clone()), index as u32 + 2))
            .collect();
        build_collisions(&colliders, &facility, &owners, Default::default())?.0
    };
    let dynamics = physics.dynamics_mut().ok_or("missing Rapier world")?;
    println!(
        "game={} unity={} seed={} fixed_step={step}",
        trace.game_version, trace.unity_version, trace.seed
    );
    for case in trace.cases {
        let first = case.samples.first().ok_or("empty gameplay case")?;
        let initial = Motion {
            position: first.position,
            rotation: first.rotation,
            velocity: first.velocity,
            angular_velocity: first.angular_velocity,
            sleeping: first.sleeping,
        };
        let spawned = match case.input.as_str() {
            "inventory_drop" => dynamics.spawn_inventory_drop(
                1,
                case.asset_id,
                initial,
                Some(first.mass),
                Some((case.item_type, case.attachment_code.unwrap_or_default())),
            ),
            "throw_full_force" => {
                dynamics.spawn_thrown_projectile(1, case.asset_id, initial, first.mass)
            }
            other => return Err(format!("unexpected gameplay input {other}").into()),
        };
        if !spawned {
            return Err(format!(
                "missing runtime prototype for {} (asset {})",
                case.item, case.asset_id
            )
            .into());
        }
        let mut updates = Vec::new();
        let mut position_error = 0.0_f32;
        let mut velocity_error = 0.0_f32;
        let mut angular_velocity_error = 0.0_f32;
        let mut sleep_disagreements = 0;
        let mut previous_tick = 0;
        let mut compared = 0;
        let mut max_horizontal_unity = 0.0_f32;
        let mut max_horizontal_rust = 0.0_f32;
        let mut final_horizontal_unity = 0.0;
        let mut final_horizontal_rust = 0.0;
        let mut sleep_tick_unity = None;
        let mut sleep_tick_rust = None;
        let horizontal = |p: [f32; 3]| (p[0] - first.position[0]).hypot(p[2] - first.position[2]);
        for sample in case
            .samples
            .iter()
            .take_while(|sample| sample.physics_module == first.physics_module)
        {
            let tick = ((sample.fixed_time - first.fixed_time) / step).round() as usize;
            if tick < previous_tick || !sample.fixed_time.is_finite() {
                return Err(format!("invalid fixed time in {}", case.item).into());
            }
            for _ in previous_tick..tick {
                dynamics.advance(step, &mut updates);
            }
            previous_tick = tick;
            let actual = dynamics.motion(1).ok_or("body removed during replay")?;
            position_error = position_error.max(length(sub(actual.position, sample.position)));
            velocity_error = velocity_error.max(length(sub(actual.velocity, sample.velocity)));
            angular_velocity_error = angular_velocity_error.max(length(sub(
                actual.angular_velocity,
                sample.angular_velocity,
            )));
            sleep_disagreements += usize::from(actual.sleeping != sample.sleeping);
            final_horizontal_unity = horizontal(sample.position);
            final_horizontal_rust = horizontal(actual.position);
            max_horizontal_unity = max_horizontal_unity.max(final_horizontal_unity);
            max_horizontal_rust = max_horizontal_rust.max(final_horizontal_rust);
            if sample.sleeping {
                sleep_tick_unity.get_or_insert(tick);
            }
            if actual.sleeping {
                sleep_tick_rust.get_or_insert(tick);
            }
            compared += 1;
        }
        dynamics.remove(1);
        println!(
            "item={} input={} pitch_down={:?} samples={compared}/{} max_position_m={position_error:.4} max_velocity_mps={velocity_error:.4} max_angular_velocity_radps={angular_velocity_error:.4} sleep_disagreements={sleep_disagreements}",
            case.item,
            case.input,
            case.pitch_down,
            case.samples.len(),
        );
        println!(
            "  horizontal_m (unity/rust) max={max_horizontal_unity:.4}/{max_horizontal_rust:.4} final={final_horizontal_unity:.4}/{final_horizontal_rust:.4} sleep_tick={sleep_tick_unity:?}/{sleep_tick_rust:?}"
        );
    }
    Ok(())
}
