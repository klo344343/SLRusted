//! Compare the dragger calculation with a local, untracked 15.0 native capture.

use serde::Deserialize;
use sl_game::geometry::{length, sub};
use sl_game::scp953::physics::{DraggerInput, DraggerSettings, Translation, dragger_step};

#[derive(Deserialize)]
struct Rig {
    dragger: DraggerSettings,
}

#[derive(Deserialize)]
struct Body {
    name: String,
    position: [f32; 3],
    rotation: [f32; 4],
    velocity: [f32; 3],
    angular_velocity: [f32; 3],
    accumulated_force: [f32; 3],
    accumulated_torque: [f32; 3],
    mass: f32,
}

#[derive(Deserialize)]
struct Frame {
    fixed_time: f64,
    dt: f32,
    root_name: String,
    attachment_position: Option<[f32; 3]>,
    attachment_rotation: Option<[f32; 4]>,
    bodies: Vec<Body>,
}

#[test]
fn native_active_grapple_dragger_force_and_torque() {
    let (Some(trace), Some(rig)) = (
        std::env::var_os("SCP953_NATIVE_TRACE"),
        std::env::var_os("SCP953_RIG"),
    ) else {
        eprintln!("Skipping: set SCP953_NATIVE_TRACE and SCP953_RIG to local extracted data");
        return;
    };
    let trace = std::path::Path::new(&trace);
    let rig = std::path::Path::new(&rig);
    if !trace.exists() || !rig.exists() {
        eprintln!("Skipping: native trace or extracted rig is missing");
        return;
    }
    let rig: Rig =
        serde_json::from_slice(&std::fs::read(rig).expect("read rig")).expect("parse rig");
    let frames: Vec<Frame> = std::fs::read_to_string(trace)
        .expect("read trace")
        .lines()
        .map(|line| serde_json::from_str(line).expect("parse native frame"))
        .collect();
    // Exercise frame storage separately from force prediction. The trace is test input only.
    use sl_game::scp953::physics::{BodyState, Simulator};
    let mut simulator = Simulator::default();
    for frame in &frames {
        assert_eq!(frame.bodies.len(), 11);
        assert_eq!(frame.bodies[0].name, frame.root_name);
        let bodies = std::array::from_fn(|i| {
            let b = &frame.bodies[i];
            BodyState {
                position: b.position,
                rotation: b.rotation,
                velocity: b.velocity,
                angular_velocity: b.angular_velocity,
            }
        });
        assert!(simulator.advance(frame.fixed_time, bodies));
        assert_eq!(
            simulator.root(),
            Some((bodies[0].position, bodies[0].rotation))
        );
    }
    eprintln!("Validated storage for {} full frames", frames.len());
    let mut compared = 0;
    for pair in frames.windows(2) {
        let (Some(previous), Some(position), Some(rotation)) = (
            pair[0].attachment_position,
            pair[1].attachment_position,
            pair[1].attachment_rotation,
        ) else {
            continue;
        };
        let frame = &pair[1];
        assert_eq!(frame.bodies.len(), 11, "native grapple rig body count");
        let body = frame
            .bodies
            .iter()
            .find(|body| body.name == frame.root_name)
            .expect("root body");
        let out = dragger_step(
            rig.dragger,
            DraggerInput {
                attachment_position: position,
                previous_attachment_position: Some(previous),
                attachment_rotation: rotation,
                root_position: body.position,
                root_rotation: body.rotation,
                root_velocity: body.velocity,
                root_angular_velocity: body.angular_velocity,
                total_mass: frame.bodies.iter().map(|body| body.mass).sum(),
                fixed_delta: frame.dt,
            },
        )
        .expect("native dragger frame must be valid");
        let Translation::Force(force) = out.translation else {
            panic!("unexpected snap in the native reference")
        };
        // JSON trace rounds Unity float values; allow the resulting small force error.
        assert!(
            length(sub(force, body.accumulated_force)) < 0.1,
            "force mismatch"
        );
        assert!(
            length(sub(out.angular_acceleration, body.accumulated_torque)) < 0.001,
            "torque mismatch"
        );
        compared += 1;
    }
    assert!(
        compared > 1,
        "native trace must contain consecutive active frames"
    );
    eprintln!("Compared {compared} consecutive native active frames");
}
