//! Replay the independent SLOracle CharacterController fixture through the Rust motor sweep.
//! This compares a deliberately small synthetic horizontal scenario, not full FpcMotor parity.

use serde::Deserialize;
use sl_game::motor::{Capsule, sweep};
use sl_physics::{Filter, Layers, PhysicsWorld, Shape, math::Affine};
use std::{env, error::Error, fs};

#[derive(Deserialize)]
struct Trace {
    format: String,
    game_version: String,
    unity_version: String,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    rate: u32,
    dt: f32,
    capsule: CapsuleData,
    start: [f32; 3],
    boxes: Vec<BoxData>,
    samples: Vec<Sample>,
}

#[derive(Deserialize)]
struct CapsuleData {
    height: f32,
    radius: f32,
    skin_width: f32,
    step_offset: f32,
    slope_limit: f32,
}

#[derive(Deserialize)]
struct BoxData {
    center: [f32; 3],
    size: [f32; 3],
}

#[derive(Deserialize)]
struct Sample {
    tick: usize,
    #[serde(default)]
    dt: Option<f32>,
    input: [f32; 3],
    position: [f32; 3],
    grounded: bool,
    contacts: Vec<Contact>,
}

#[derive(Deserialize)]
struct Contact {
    normal: [f32; 3],
}

#[derive(Debug)]
struct Comparison {
    max_error: f32,
    final_error: f32,
    worst_tick: usize,
    unity_contacts: usize,
    rust_contacts: usize,
}

fn compare(case: &Case) -> Result<Comparison, &'static str> {
    if case.rate == 0 || !case.dt.is_finite() || case.dt <= 0.0 || case.samples.is_empty() {
        return Err("invalid rate, timestep, or empty samples");
    }
    let c = &case.capsule;
    if ![
        c.height,
        c.radius,
        c.skin_width,
        c.step_offset,
        c.slope_limit,
    ]
    .iter()
    .all(|v| v.is_finite())
        || c.radius <= 0.0
        || c.height < 2.0 * c.radius
        || c.skin_width < 0.0
        || c.step_offset < 0.0
        || !case.start.iter().all(|v| v.is_finite())
    {
        return Err("invalid capsule or starting position");
    }
    let mut shapes = Vec::new();
    for b in &case.boxes {
        if !b.center.iter().all(|x| x.is_finite())
            || !b.size.iter().all(|x| x.is_finite() && *x > 0.0)
        {
            return Err("invalid box");
        }
        shapes.push((
            Shape::Box,
            Affine::from_pose(b.center, [0.0, 0.0, 0.0, 1.0]).then(&Affine::scaling(b.size)),
            0,
            false,
            0,
            0,
        ));
    }
    let physics = PhysicsWorld::new(
        Layers {
            names: vec!["oracle".into()],
            collision_matrix: vec![1],
        },
        vec![],
        shapes,
    );
    let capsule = Capsule {
        radius: c.radius,
        height: c.height,
        step_offset: c.step_offset,
        skin_width: c.skin_width,
    };
    let mut position = case.start;
    let mut result = Comparison {
        max_error: 0.0,
        final_error: 0.0,
        worst_tick: 0,
        unity_contacts: 0,
        rust_contacts: 0,
    };
    for (tick, sample) in case.samples.iter().enumerate() {
        if sample.tick != tick
            || sample.dt.is_some_and(|dt| !dt.is_finite() || dt <= 0.0)
            || sample.grounded
            || sample.input[1] != 0.0
            || !sample
                .input
                .iter()
                .chain(&sample.position)
                .all(|x| x.is_finite())
            || sample
                .contacts
                .iter()
                .any(|c| !c.normal.iter().all(|v| v.is_finite()))
        {
            return Err("unsupported or malformed horizontal-only sample");
        }
        let target = std::array::from_fn(|i| position[i] + sample.input[i]);
        let mut hit = false;
        position = sweep(
            position,
            target,
            &capsule,
            c.step_offset,
            c.slope_limit,
            |origin, dir, max| {
                physics
                    .sphere_cast(origin, c.radius, dir, max, Filter::solid(1))
                    .map(|h| {
                        hit = true;
                        (h.distance, h.normal)
                    })
            },
        );
        result.unity_contacts += usize::from(!sample.contacts.is_empty());
        result.rust_contacts += usize::from(hit);
        let error = (0..3)
            .map(|i| (position[i] - sample.position[i]).powi(2))
            .sum::<f32>()
            .sqrt();
        result.final_error = error;
        if error > result.max_error {
            result.max_error = error;
            result.worst_tick = tick;
        }
    }
    Ok(result)
}

fn main() -> Result<(), Box<dyn Error>> {
    let path = env::args()
        .nth(1)
        .ok_or("usage: unity_controller_replay <controller-v1.json>")?;
    let trace: Trace = serde_json::from_slice(&fs::read(path)?)?;
    if !matches!(
        trace.format.as_str(),
        "sloracle-controller-v1" | "sloracle-controller-v2"
    ) || trace.cases.is_empty()
    {
        return Err("unsupported or empty oracle trace".into());
    }
    println!(
        "game={} unity={} format={}",
        trace.game_version, trace.unity_version, trace.format
    );
    for case in &trace.cases {
        let result =
            compare(case).map_err(|e| format!("{} at {} Hz: {e}", case.name, case.rate))?;
        println!(
            "case={} rate={} samples={} max_error_m={:.6} worst_tick={} final_error_m={:.6} unity_contact_frames={} rust_contact_frames={}",
            case.name,
            case.rate,
            case.samples.len(),
            result.max_error,
            result.worst_tick,
            result.final_error,
            result.unity_contacts,
            result.rust_contacts
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_detects_a_mismatching_reference_and_rejects_vertical_input() {
        let mut case = Case {
            name: "free".into(),
            rate: 60,
            dt: 1.0 / 60.0,
            capsule: CapsuleData {
                height: 1.8,
                radius: 0.3,
                skin_width: 0.03,
                step_offset: 0.3,
                slope_limit: 45.0,
            },
            start: [0.0; 3],
            boxes: vec![],
            samples: vec![Sample {
                tick: 0,
                dt: None,
                input: [1.0, 0.0, 0.0],
                position: [1.25, 0.0, 0.0],
                grounded: false,
                contacts: vec![],
            }],
        };
        let result = compare(&case).unwrap();
        assert!((result.max_error - 0.25).abs() < 1e-6);
        case.samples[0].input[1] = -1.0;
        assert!(compare(&case).is_err());
    }
}
