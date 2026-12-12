//! Compare each native FPC contact sample with a Rust horizontal motor step from the same pose.
//! This controlled fixture does not replay packet dispatch, vertical movement or real doors.
use serde::Deserialize;
use sl_game::motor::{Capsule, Follow, follow, sweep};
use sl_physics::{Filter, Layers, PhysicsWorld, Shape, math::Affine};
use std::{collections::BTreeMap, env, error::Error, fs};

#[derive(Deserialize)]
struct Trace {
    format: String,
    barrier_center: [f32; 3],
    barrier_size: [f32; 3],
    capsule: CapsuleData,
    samples: Vec<Sample>,
}
#[derive(Deserialize)]
struct CapsuleData {
    radius: f32,
    height: f32,
    skin_width: f32,
    step_offset: f32,
    slope_limit: f32,
}
#[derive(Deserialize)]
struct Sample {
    phase: String,
    frame: u32,
    scp207_intensity: u8,
    dt: f32,
    speed: f32,
    before: [f32; 3],
    after: [f32; 3],
    received: [f32; 3],
    #[serde(rename = "move")]
    requested: [f32; 3],
}

fn main() -> Result<(), Box<dyn Error>> {
    let path = env::args()
        .nth(1)
        .ok_or("usage: fpc_contact_replay <fpc-contacts-v1.json>")?;
    let trace: Trace = serde_json::from_slice(&fs::read(path)?)?;
    if trace.format != "sloracle-fpc-contacts-v1" || trace.samples.is_empty() {
        return Err("unsupported or empty trace".into());
    }
    let layers = Layers {
        names: vec!["oracle".into()],
        collision_matrix: vec![1],
    };
    let collider = (
        Shape::Box,
        Affine::from_pose(trace.barrier_center, [0.0, 0.0, 0.0, 1.0])
            .then(&Affine::scaling(trace.barrier_size)),
        0,
        false,
        1,
        0,
    );
    let blocked = PhysicsWorld::new(layers.clone(), vec![], vec![collider]);
    let clear = PhysicsWorld::new(layers, vec![], vec![]);
    let c = trace.capsule;
    let capsule = Capsule {
        radius: c.radius,
        height: c.height,
        step_offset: c.step_offset,
        skin_width: c.skin_width,
    };
    type Comparison = (usize, f32, Option<u32>, f32, f32);
    let mut groups: BTreeMap<(u8, String), Comparison> = BTreeMap::new();
    let mut last_intensity = None;
    let mut cumulative = [0.0; 3];
    for sample in &trace.samples {
        if !sample.dt.is_finite() || sample.dt <= 0.0 || !sample.speed.is_finite() {
            return Err("invalid sample timing or speed".into());
        }
        let physics = if matches!(sample.phase.as_str(), "released" | "stationary") {
            &clear
        } else {
            &blocked
        };
        if last_intensity != Some(sample.scp207_intensity) {
            last_intensity = Some(sample.scp207_intensity);
            cumulative = sample.before;
        }
        let solve = |start| {
            follow(
                start,
                sample.received,
                sample.speed,
                f32::MAX,
                sample.dt,
                |from, to| {
                    sweep(
                        from,
                        to,
                        &capsule,
                        c.step_offset,
                        c.slope_limit,
                        |origin, dir, max| {
                            physics
                                .sphere_cast(origin, c.radius, dir, max, Filter::solid(1))
                                .map(|hit| (hit.distance, hit.normal))
                        },
                    )
                },
            )
        };
        let followed = solve(sample.before);
        let pos = match followed {
            Follow::Moved(p) => p,
            Follow::Rejected => sample.before,
        };
        // Isolate horizontal parity: native vertical motion supplies the next frame's height.
        cumulative[1] = sample.before[1];
        cumulative = match solve(cumulative) {
            Follow::Moved(p) => p,
            Follow::Rejected => cumulative,
        };
        let error = (pos[0] - sample.after[0]).hypot(pos[2] - sample.after[2]);
        let total_error = (cumulative[0] - sample.after[0]).hypot(cumulative[2] - sample.after[2]);
        let requested = (sample.requested[0]).hypot(sample.requested[2]);
        let entry = groups
            .entry((sample.scp207_intensity, sample.phase.clone()))
            .or_default();
        entry.0 += 1;
        entry.1 = entry.1.max(error);
        if error > 0.01 && entry.2.is_none() {
            entry.2 = Some(sample.frame);
        }
        entry.3 = entry.3.max(requested);
        entry.4 = entry.4.max(total_error);
    }
    for ((stacks, phase), (count, max_error, first, max_input, cumulative_error)) in groups {
        println!(
            "stacks={stacks} phase={phase} samples={count} max_step_error_m={max_error:.6} first_step_over_1cm_frame={first:?} max_cumulative_error_m={cumulative_error:.6} max_native_step_m={max_input:.6}"
        );
    }
    Ok(())
}
