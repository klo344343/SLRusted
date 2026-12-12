//! Free-running rig check. Only pre-spawn player transforms seed the solver.
use serde::Deserialize;
use sl_game::geometry::{length, sub, yaw_rotation};
use sl_game::scp953::physics::{BodyState, GrapplePrefab, Simulator};

#[derive(Deserialize)]
struct Phase {
    phase: String,
    root_world: [f32; 3],
    root_rotation: [f32; 4],
}

#[derive(Deserialize)]
struct Scene {
    seed: i32,
    samples: Vec<Phase>,
    freeze_seconds_in_frozen_branch: f64,
    attacker_before: [f32; 3],
    victim_before: [f32; 3],
    attacker_yaw_degrees: f32,
}
#[derive(Deserialize)]
struct Sample {
    tick: usize,
    bodies: [BodyState; 11],
    attachment_position: Option<[f32; 3]>,
    attachment_rotation: Option<[f32; 4]>,
}
#[test]
fn spawn_all_bodies_and_measure_free_running_error() {
    let (Some(trace), Some(scene), Some(rig)) = (
        std::env::var_os("SCP953_NATIVE_TRACE"),
        std::env::var_os("SCP953_SCENE"),
        std::env::var_os("SCP953_RIG"),
    ) else {
        eprintln!("Skipping: local native data not configured");
        return;
    };
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world");
    let map = dir.join("mapgen.json");
    let shapes = dir.join("colliders.json");
    if !map.exists() || !shapes.exists() {
        return;
    }
    let scene: Scene = serde_json::from_slice(&std::fs::read(scene).unwrap()).unwrap();
    let bytes = std::fs::read(rig).unwrap();
    let prefab: GrapplePrefab = serde_json::from_slice(&bytes).unwrap();
    let facility = sl_mapgen::MapGenerator::new(&sl_mapgen::MapGenData::load(&map).unwrap())
        .unwrap()
        .generate(scene.seed);
    let data = sl_physics::data::ColliderFile::load(&shapes).unwrap();
    let (world, missing) = sl_game::collision::build_collisions(
        &data,
        &facility,
        &Default::default(),
        Default::default(),
    )
    .unwrap();
    eprintln!("Missing map prefabs: {}", missing.len());
    let map = world.dynamics().unwrap();
    let facing = yaw_rotation(scene.attacker_yaw_degrees);
    let mut live = Simulator::spawn(&prefab, &world, 1, scene.victim_before, facing, 0.).unwrap();
    let (point, rot) = live.attachment(scene.attacker_before, facing).unwrap();
    let mut abandoned = None;
    let mut frames = 0;
    for line in std::fs::read_to_string(trace).unwrap().lines() {
        let sample: Sample = serde_json::from_str(line).unwrap();
        let state = live.bodies().unwrap();
        let root = state[0];
        let reference = sample.bodies[0];
        let error = length(sub(root.position, reference.position));
        let dot = root
            .rotation
            .iter()
            .zip(reference.rotation)
            .map(|(a, b)| a * b)
            .sum::<f32>()
            .abs()
            .min(1.);
        let angle = 2. * dot.acos().to_degrees();
        for (i, (body, native)) in state.iter().zip(sample.bodies).enumerate() {
            assert!(
                body.position
                    .iter()
                    .chain(&body.rotation)
                    .chain(&body.velocity)
                    .chain(&body.angular_velocity)
                    .all(|x| x.is_finite())
            );
            if frames == 0 {
                assert!(
                    length(sub(body.position, native.position)) < 0.0001,
                    "spawn position {i} {:?} {:?}",
                    body.position,
                    native.position
                );
                let alignment = body
                    .rotation
                    .iter()
                    .zip(native.rotation)
                    .map(|(a, b)| a * b)
                    .sum::<f32>();
                assert!(alignment.abs() > 0.99999, "spawn rotation {i}");
                assert!(length(sub(body.velocity, native.velocity)) < 0.0001);
                assert!(length(sub(body.angular_velocity, native.angular_velocity)) < 0.0001);
            }
        }
        if frames == 0 {
            assert!(length(sub(point, sample.attachment_position.unwrap())) < 0.0001);
            assert!(
                rot.iter()
                    .zip(sample.attachment_rotation.unwrap())
                    .map(|(a, b)| a * b)
                    .sum::<f32>()
                    .abs()
                    > 0.99999
            );
        }
        if frames == 1 {
            // Compare individual limbs before the first ground contacts.
            for (index, body) in state.iter().enumerate() {
                let native = &sample.bodies[index];
                eprintln!(
                    "body {index} angular velocity error {:.5} rad/s, linear velocity error {:.5} m/s",
                    length(sub(body.angular_velocity, native.angular_velocity)),
                    length(sub(body.velocity, native.velocity))
                );
            }
        }
        if sample.attachment_position.is_none() && abandoned.is_none() {
            live.abandon();
            abandoned = Some(frames);
        }
        if abandoned == Some(frames) {
            // Regression bounds for the transition only. Full parity is checked separately.
            assert!(
                error < 0.02 && angle < 10.,
                "release drift {error} m, {angle} degrees"
            );
        }
        if frames <= 7
            || abandoned.is_some_and(|start| {
                [
                    start,
                    start + 1,
                    start + (1. / map.fixed_step()).round() as usize,
                ]
                .contains(&frames)
            })
        {
            eprintln!(
                "tick {} root error {error:.6} m, {angle:.3} deg, calculated {:?}, rot {:?}",
                sample.tick, root.position, root.rotation
            );
        }
        let actor = abandoned
            .is_none()
            .then_some((scene.attacker_before, facing));
        live.simulate(&prefab, map, actor, map.fixed_step());
        frames += 1;
    }
    let after = frames - abandoned.expect("Abandoned frame");
    let duration = (scene.freeze_seconds_in_frozen_branch / map.fixed_step()).round() as usize;
    for _ in after..duration {
        live.simulate(&prefab, map, None, map.fixed_step());
    }
    assert!(live.freeze());
    let saved = live.root().unwrap();
    live.simulate(&prefab, map, None, map.fixed_step());
    assert_eq!(live.root(), Some(saved));
    let native = scene.samples.iter().find(|p| p.phase == "frozen").unwrap();
    let distance = length(sub(saved.0, native.root_world));
    let angle = 2.
        * saved
            .1
            .iter()
            .zip(native.root_rotation)
            .map(|(a, b)| a * b)
            .sum::<f32>()
            .abs()
            .min(1.)
            .acos()
            .to_degrees();
    eprintln!("Freeze root error {distance:.6} m, {angle:.3} deg");
    assert!(distance.is_finite() && angle.is_finite());
    eprintln!("Simulated {frames} frames without feeding back recorded body state");
    if std::env::var_os("SCP953_STRICT_POSE").is_some() {
        // Equal world rotations must also serialize identically under the same frame.
        let encode = |rotation| {
            let mut writer = mirror_proto::NetworkWriter::new();
            sl_game::geometry::write_low_precision_quaternion(&mut writer, rotation);
            writer.as_bytes().to_vec()
        };
        assert_eq!(
            encode(saved.1),
            encode(native.root_rotation),
            "native frozen orientation"
        );
        assert_eq!(saved.0, native.root_world, "native frozen position");
    }
}
