//! Validates only the server-side wire encoding from measured native poses. It never
//! feeds that pose into the running Session or claims that Rust simulated the rig.
use std::path::Path;

use mirror_proto::NetworkWriter;
use serde::Deserialize;
use sl_game::geometry::{multiply, write_low_precision_quaternion};
use sl_game::waypoints::RelativePosition;

#[derive(Deserialize)]
struct Trace {
    format: String,
    game_version: String,
    rigidbodies: usize,
    tracked_transforms: usize,
    unmodified_freeze_seconds: i64,
    freeze_seconds_in_frozen_branch: i64,
    actual_ragdoll_callback_serial: u16,
    observer_send_count: u32,
    observer_send_payload_hex: String,
    samples: Vec<Sample>,
}

#[derive(Deserialize)]
struct Sample {
    phase: String,
    fate: String,
    frozen: bool,
    simulator_serial: u16,
    ragdoll_serial: u16,
    root_world: [f32; 3],
    root_rotation: [f32; 4],
    #[serde(default)]
    waypoint_world_rotation: Option<[f32; 4]>,
    waypoint_id: u8,
    position_i16: [i16; 3],
    relative_rotation: [f32; 4],
    native_new_connection_payload_hex: String,
}

fn decode_hex(s: &str) -> Vec<u8> {
    assert_eq!(s.len() % 2, 0);
    s.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
        .collect()
}

fn check(raw: &str, rotated: bool) {
    let v: Trace = serde_json::from_str(raw).unwrap();
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/schema/schema.json");
    let schema: serde_json::Value =
        serde_json::from_reader(std::fs::File::open(data).unwrap()).unwrap();
    assert_eq!(
        v.game_version.split('-').next(),
        schema["game_version"].as_str()
    );
    assert_eq!(v.format, "sloracle-scp953-terminal-v1");
    assert_eq!((v.rigidbodies, v.tracked_transforms), (11, 13));
    assert_eq!(v.unmodified_freeze_seconds, i64::from(i32::MAX));
    assert_eq!(v.freeze_seconds_in_frozen_branch, 30);
    assert_eq!(v.observer_send_count, 1);
    let at = |phase: &str| {
        v.samples
            .iter()
            .find(|s| s.phase == phase)
            .expect("native phase missing")
    };
    let capture = at("captured");
    assert_eq!(capture.fate, "DraggedAlive");
    let abandoned = at("abandoned");
    let left = at("attacker_left_stock_after_one_second");
    let frozen = at("frozen");
    assert!(!abandoned.frozen && !left.frozen && frozen.frozen);
    assert_ne!(
        abandoned.root_world, left.root_world,
        "stock solver keeps integrating after owner leaves"
    );
    assert!(
        frozen.root_rotation[0].abs() + frozen.root_rotation[2].abs() > 0.05,
        "yaw alone cannot represent this root"
    );
    let mut verified_terminal = 0;
    for s in &v.samples {
        if s.fate != "Abandoned" {
            continue;
        }
        assert_eq!(s.simulator_serial, capture.simulator_serial);
        assert_eq!(s.ragdoll_serial, v.actual_ragdoll_callback_serial);
        assert_ne!(s.waypoint_id, 0);
        let reference = match s.waypoint_world_rotation {
            Some([x, y, z, w]) => multiply([-x, -y, -z, w], s.root_rotation),
            None => {
                assert!(!rotated);
                s.root_rotation
            }
        };
        let dot: f32 = reference
            .iter()
            .zip(s.relative_rotation)
            .map(|(a, b)| a * b)
            .sum();
        assert!(
            (dot.abs() - 1.0).abs() < 2e-5,
            "world root must be expressed in its actual waypoint frame"
        );
        let p = RelativePosition {
            waypoint: s.waypoint_id,
            x: s.position_i16[0],
            y: s.position_i16[1],
            z: s.position_i16[2],
            out_of_range: false,
        };
        let mut writer = NetworkWriter::new();
        writer
            .write_u16(1)
            .write_u16(s.simulator_serial)
            .write_u8(sl_game::scp953::fate::ABANDONED)
            .write_u16(s.simulator_serial);
        p.write(&mut writer);
        write_low_precision_quaternion(&mut writer, reference);
        assert_eq!(
            writer.as_bytes(),
            decode_hex(&s.native_new_connection_payload_hex)
        );
        verified_terminal += 1;
    }
    assert_eq!(verified_terminal, 4);
    assert_eq!(
        frozen.native_new_connection_payload_hex, v.observer_send_payload_hex,
        "real native send after freeze, not merely a serializer invocation"
    );
    if rotated {
        assert_ne!(frozen.simulator_serial, v.actual_ragdoll_callback_serial);
        let [x, y, z, w] = frozen
            .waypoint_world_rotation
            .expect("rotated waypoint basis not measured");
        assert!(x.abs() + y.abs() + z.abs() > 0.15 && w.abs() < 0.98);
        let mut wrong = NetworkWriter::new();
        write_low_precision_quaternion(&mut wrong, frozen.root_rotation);
        assert_ne!(
            wrong.as_bytes(),
            &decode_hex(&v.observer_send_payload_hex)[14..18],
            "using world rather than waypoint orientation must fail on this actual capture"
        );
    }
}

fn local_trace(name: &str) -> Option<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/scp953_oracle")
        .join(name);
    if !path.exists() {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing {}",
            path.display()
        );
        eprintln!("Skipping private Oracle fixture {}", path.display());
        return None;
    }
    Some(std::fs::read_to_string(path).expect("read private Oracle fixture"))
}

#[test]
fn original_frozen_observer_payload_is_reproduced_from_measured_root_only() {
    if let Some(raw) = local_trace("class_d_spawn.json") {
        check(&raw, false);
    }
}

#[test]
fn reference_rotated_capture_and_distinct_corpse_are_not_a_rotated_frozen_send() {
    // Separate partial diagnostic, NOT the successful frozen/Ready trace. A real
    // cabin provided a nonidentity orientation at capture; the simulator later
    // crossed its boundary, so this is not evidence for a frozen rotated send.
    let (Some(capture), Some(departure)) = (
        local_trace("rotated_capture_serializer_only.json"),
        local_trace("departed_distinct_corpse_serializer_only.json"),
    ) else {
        return;
    };
    let captured: Sample = serde_json::from_str(&capture).unwrap();
    let left: Sample = serde_json::from_str(&departure).unwrap();
    assert_eq!(
        (captured.phase.as_str(), captured.fate.as_str()),
        ("captured", "DraggedAlive")
    );
    let [x, y, z, w] = captured.waypoint_world_rotation.unwrap();
    let relative = multiply([-x, -y, -z, w], captured.root_rotation);
    let dot: f32 = relative
        .iter()
        .zip(captured.relative_rotation)
        .map(|(a, b)| a * b)
        .sum();
    assert!((dot.abs() - 1.0).abs() < 2e-5);
    let world_dot: f32 = captured
        .root_rotation
        .iter()
        .zip(captured.relative_rotation)
        .map(|(a, b)| a * b)
        .sum();
    assert!(
        world_dot.abs() < 0.1,
        "the native cabin is near a 180-degree rotation"
    );
    assert_eq!(
        (left.phase.as_str(), left.fate.as_str()),
        ("attacker_left", "Abandoned")
    );
    assert!(!left.frozen);
    assert_ne!(left.simulator_serial, left.ragdoll_serial);
    assert_ne!(captured.waypoint_id, left.waypoint_id);
    let mut w = NetworkWriter::new();
    w.write_u16(1)
        .write_u16(left.simulator_serial)
        .write_u8(sl_game::scp953::fate::ABANDONED)
        .write_u16(left.simulator_serial);
    let [x, y, z] = left.position_i16;
    RelativePosition {
        waypoint: left.waypoint_id,
        x,
        y,
        z,
        out_of_range: false,
    }
    .write(&mut w);
    write_low_precision_quaternion(&mut w, left.relative_rotation);
    let original = decode_hex(&left.native_new_connection_payload_hex);
    assert_eq!(w.as_bytes(), original);
    assert_ne!(
        u16::from_le_bytes([original[5], original[6]]),
        left.ragdoll_serial
    );
}
