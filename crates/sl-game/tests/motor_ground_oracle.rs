//! Compare the grounded vertical step with a private native CharacterController recording.
use serde::Deserialize;
use sl_game::motor::{Capsule, Vertical};

#[derive(Deserialize)]
struct Trace {
    format: String,
    fixture_origin: [f32; 3],
    capsule: CapsuleData,
    samples: Vec<Sample>,
}
#[derive(Deserialize)]
struct CapsuleData {
    radius: f32,
    height: f32,
    skin_width: f32,
    step_offset: f32,
}
#[derive(Deserialize)]
struct Sample {
    phase: String,
    before: [f32; 3],
    after: [f32; 3],
    dt: f32,
}

#[test]
fn grounded_height_matches_native_character_controller() {
    let Some(path) = std::env::var_os("SLRUSTED_FPC_GROUND_ORACLE") else {
        eprintln!("skipped: optional private FPC ground Oracle not supplied");
        return;
    };
    let trace: Trace =
        serde_json::from_slice(&std::fs::read(path).expect("cannot read ground Oracle"))
            .expect("invalid ground Oracle");
    assert_eq!(trace.format, "sloracle-fpc-contacts-v1");
    let c = trace.capsule;
    let capsule = Capsule {
        radius: c.radius,
        height: c.height,
        skin_width: c.skin_width,
        step_offset: c.step_offset,
    };
    let floor = trace.fixture_origin[1];
    let mut count = 0;
    let mut max_error = 0.0_f32;
    for sample in trace.samples.iter().filter(|s| s.phase == "settle") {
        let mut v = Vertical::default();
        v.grounded = true;
        let step = v.step(
            sample.before,
            &capsule,
            c.step_offset,
            4.9,
            [0.0, -19.6, 0.0],
            sample.dt,
            |o, dir, max| {
                if dir >= 0.0 {
                    return None;
                }
                let t = o[1] - c.radius - floor;
                (t >= 0.0 && t <= max).then_some(t)
            },
        );
        max_error = max_error.max((step.y - sample.after[1]).abs());
        count += 1;
    }
    eprintln!("Native grounded height: {count} samples, max error {max_error:.6} m");
    assert!(
        count > 0 && max_error < 0.001,
        "ground height mismatch: {max_error} m"
    );
}
