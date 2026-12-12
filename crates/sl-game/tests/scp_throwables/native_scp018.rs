//! Compare the native gameplay capture with the authoritative projectile path.

use std::{
    cell::Cell,
    collections::HashMap,
    path::{Path, PathBuf},
};

use super::*;

thread_local! {
    static NATIVE_START: Cell<Option<(super::super::scp018::Activation, f64)>> = const { Cell::new(None) };
    static TRACE_PREDICTION_BITS: bool = std::env::var_os("SLRUSTED_TRACE_018_STATE_BITS").is_some();
    static PRECISE_DIRECTION: bool = std::env::var_os("SLRUSTED_ORACLE_018_PRECISE_DIRECTION").is_some();
    static HYBRID_MESH: bool = std::env::var_os("SLRUSTED_ORACLE_018_HYBRID_MESH").is_some();
    static REFERENCE_MESH: bool = std::env::var_os("SLRUSTED_ORACLE_018_REFERENCE_MESH").is_some();
}

pub(super) fn prediction_start(
    activation: super::super::scp018::Activation,
    time: f64,
) -> (super::super::scp018::Activation, f64) {
    NATIVE_START.with(|start| start.take().unwrap_or((activation, time)))
}

pub(super) fn trace_prediction_input(time: f64, origin: Vec3, velocity: Vec3, max_dis: f32) {
    if TRACE_PREDICTION_BITS.with(|enabled| *enabled) {
        eprintln!(
            "prediction bits t={:016x} p={:08x?} v={:08x?} max={:08x}",
            time.to_bits(),
            origin.map(f32::to_bits),
            velocity.map(f32::to_bits),
            max_dis.to_bits(),
        );
    }
}

pub(super) fn using_reference_mesh() -> bool {
    REFERENCE_MESH.with(|enabled| *enabled)
}

pub(super) fn using_precise_direction() -> bool {
    PRECISE_DIRECTION.with(|enabled| *enabled)
}

pub(super) fn using_hybrid_mesh() -> bool {
    HYBRID_MESH.with(|enabled| *enabled)
}

pub(super) fn selected_cast(
    physics: &sl_physics::PhysicsWorld,
    origin: Vec3,
    radius: f32,
    direction: Vec3,
    limit: f32,
    mask: u32,
) -> Option<sl_physics::Hit> {
    if using_precise_direction() && !using_hybrid_mesh() {
        physics.sphere_cast_scp018(
            origin,
            radius,
            direction,
            limit,
            sl_physics::Filter::solid(mask),
        )
    } else if using_precise_direction() {
        physics.diagnostic_sphere_cast_scp018_precise_direction(
            origin,
            radius,
            direction,
            limit,
            sl_physics::Filter::solid(mask),
            using_hybrid_mesh(),
        )
    } else if using_hybrid_mesh() {
        physics.diagnostic_sphere_cast_scp018_hybrid(origin, radius, direction, limit, mask)
    } else if using_reference_mesh() {
        physics.diagnostic_sphere_cast_scp018_reference(origin, radius, direction, limit, mask)
    } else {
        physics.diagnostic_sphere_cast_scp018_legacy_direction(
            origin,
            radius,
            direction,
            limit,
            sl_physics::Filter::solid(mask),
        )
    }
}

#[test]
fn replay_native_scp018_through_the_physics_switch() -> Result<(), Box<dyn std::error::Error>> {
    use crate::collision::build_collisions;
    use crate::damage::Attacker;
    use crate::inventory::{Inventories, ItemData, item};
    use crate::map::map_objects;
    use crate::roles::role;
    use serde::Deserialize;
    use sl_mapgen::{MapGenData, MapGenerator};
    use sl_physics::data::ColliderFile;

    #[derive(Deserialize)]
    struct Trace {
        game_version: String,
        seed: i32,
        cases: Vec<Case>,
    }
    #[derive(Deserialize)]
    struct Case {
        item_type: i32,
        samples: Vec<Sample>,
        #[serde(default)]
        breakable_doors: Vec<DoorSample>,
    }
    #[derive(Deserialize)]
    struct DoorSample {
        position: Vec3,
        destroyed: bool,
    }
    #[derive(Deserialize)]
    struct Sample {
        network_time: f64,
        position: Vec3,
        rotation: [f32; 4],
        velocity: Vec3,
        angular_velocity: Vec3,
        mass: f32,
        physics_module: String,
        previous_bounce: Option<BounceSample>,
        next_bounce: Option<BounceSample>,
        interval_start: Option<BounceSample>,
        interval_end: Option<BounceSample>,
    }
    #[derive(Deserialize)]
    struct BounceSample {
        network_time: f64,
        position: Vec3,
        vertical_speed: f32,
    }

    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let trace_override = std::env::var_os("SLRUSTED_NATIVE_PICKUP_TRACE");
    let explicit_trace = trace_override.is_some();
    let trace_path = trace_override
        .map(PathBuf::from)
        .unwrap_or_else(|| data.join("research/round55-reference/gameplay-pickups-v1.json"));
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/items.json",
        "world/colliders.json",
    ]
    .map(|path| data.join(path));
    if !explicit_trace && (!trace_path.exists() || paths.iter().any(|path| !path.exists())) {
        return Ok(());
    }
    let trace: Trace = serde_json::from_slice(&std::fs::read(&trace_path)?)?;
    assert_eq!(trace.game_version, "14.2.9");
    let trace_case = trace
        .cases
        .iter()
        .find(|case| case.item_type == item::SCP018)
        .ok_or("native trace lacks SCP-018")?;
    let first = trace_case.samples.first().ok_or("empty SCP-018 trace")?;
    let has_intervals = trace_case
        .samples
        .iter()
        .any(|sample| sample.interval_end.is_some());
    let schema = sl_proto::Schema::load(&paths[0])?;
    let templates = sl_proto::Templates::load(&schema, &paths[1])?;
    let facility = MapGenerator::new(&MapGenData::load(&paths[2])?)?.generate(trace.seed);
    let items = ItemData::parse(&std::fs::read_to_string(&paths[3])?)?;
    let (map, _) = map_objects(&facility, &templates);
    let mut owners = HashMap::new();
    let mut anchors = Vec::new();
    for (index, object) in map.iter().enumerate() {
        let id = index as u32 + 2;
        owners.insert((object.instance, object.path.clone()), id);
        if object.template.net_id_waypoint {
            anchors.push((id, object.world_position));
        }
    }
    let colliders = ColliderFile::load(&paths[4])?;
    let (mut physics, _) = build_collisions(&colliders, &facility, &owners, Default::default())?;
    for door in trace_case
        .breakable_doors
        .iter()
        .filter(|door| door.destroyed)
    {
        let mut matches = map.iter().enumerate().filter(|(_, object)| {
            object
                .template
                .behaviours
                .iter()
                .any(|behaviour| behaviour.door.is_some())
                && length(sub(object.world_position, door.position)) < 0.05
        });
        let (index, _) = matches
            .next()
            .ok_or_else(|| format!("missing captured door at {:?}", door.position))?;
        assert!(
            matches.next().is_none(),
            "ambiguous captured door at {:?}",
            door.position
        );
        let group = index as u32 + 2;
        physics.set_group_enabled(group, false);
    }
    let waypoints = Waypoints::from_net_ids(anchors);
    let mut world = World::new();
    let mut server = MirrorServer::new(sl_net::ServerConfig::default());
    let mut grenades = super::super::Grenades::default();
    grenades.load(Inventories::new(items).take_grenade_configs(), &templates);
    if let Some(path) = std::env::var_os("SLRUSTED_NATIVE_018_CASTS") {
        let config = &grenades.configs[&item::SCP018];
        let mask = super::super::flight_mask(&physics, config.raw.projectile.root_layer);
        let super::super::Blast::Scp018(cast_config) = &config.blast else {
            return Err("SCP-018 fixture has the wrong blast config".into());
        };
        compare_captured_casts(Path::new(&path), &physics, mask, &waypoints, cast_config)?;
    }
    if let Some(path) = std::env::var_os("SLRUSTED_NATIVE_018_CAST_BITS") {
        let config = &grenades.configs[&item::SCP018];
        let mask = super::super::flight_mask(&physics, config.raw.projectile.root_layer);
        compare_exact_casts(Path::new(&path), &physics, mask)?;
    }
    assert!(grenades.spawn(
        sl_net::world::HOST_CONNECTION,
        Attacker {
            net_id: 0,
            player_id: 0,
            nickname: String::new(),
            role: role::CLASS_D,
            unit_name_id: 0,
        },
        item::SCP018,
        1,
        Some(first.mass),
        first.position,
        first.rotation,
        first.velocity,
        first.angular_velocity,
        &schema,
        &waypoints,
        &mut world,
        &mut server,
        first.network_time,
        false,
        Some(&mut physics),
    ));

    if std::env::var_os("SLRUSTED_ORACLE_018_SEED_PREDICTION").is_some() {
        #[derive(Deserialize)]
        struct NativeStart {
            time_bits: u64,
            origin: [u32; 3],
            velocity: [u32; 3],
        }
        let path = std::env::var_os("SLRUSTED_NATIVE_018_CAST_BITS")
            .ok_or("prediction seed requires a full exact cast capture")?;
        let input = std::fs::read_to_string(path)?;
        let first_cast: NativeStart =
            serde_json::from_str(input.lines().next().ok_or("empty exact cast capture")?)?;
        let handoff = trace_case
            .samples
            .iter()
            .find_map(|sample| sample.previous_bounce.as_ref())
            .ok_or("missing native handoff")?;
        let time = f64::from_bits(first_cast.time_bits);
        let position = first_cast.origin.map(f32::from_bits);
        let velocity = first_cast.velocity.map(f32::from_bits);
        assert_eq!(time, handoff.network_time);
        assert_eq!(position, handoff.position);
        assert_eq!(velocity[1], handoff.vertical_speed);
        NATIVE_START.with(|start| {
            start.set(Some((
                super::super::scp018::Activation { position, velocity },
                time,
            )));
        });
    }

    let mut native_active = None;
    let mut rust_active = None;
    let mut solver_end = None;
    let mut compared = 0;
    let mut before_switch_error = 0.0f32;
    let mut handoff_error = None;
    let mut first_flight_error = 0.0f32;
    let mut max_error = 0.0f32;
    let mut interpolation_samples = 0;
    let mut interpolation_error = 0.0f32;
    let mut previous_segment = None;
    let trace_frames = std::env::var_os("SLRUSTED_TRACE_NATIVE_018").is_some();
    for (index, sample) in trace_case.samples.iter().enumerate() {
        grenades.update(
            Some(&mut physics),
            &schema,
            &waypoints,
            &mut world,
            &mut server,
            sample.network_time,
            1.0,
        );
        let ball = grenades
            .active
            .first()
            .ok_or("SCP-018 left the Rust fixture before the trace ended")?;
        if sample.physics_module == "Scp018Physics" {
            native_active.get_or_insert(sample.network_time);
        }
        let error = length(sub(ball.position, sample.position));
        let elapsed = sample.network_time - first.network_time;
        let prediction = ball
            .scp018
            .as_ref()
            .and_then(|state| state.prediction.as_ref());
        if let Some(prediction) = prediction {
            rust_active.get_or_insert(sample.network_time);
            assert_eq!(ball.simulated, *solver_end.get_or_insert(ball.simulated));
            if let Some(native) = &sample.previous_bounce {
                let position_error = length(sub(
                    waypoints.world(&prediction.prev.relative),
                    native.position,
                ));
                let time_error = prediction.prev.time - native.network_time;
                assert!(time_error.is_finite() && position_error.is_finite());
                handoff_error.get_or_insert(position_error);
                if has_intervals {
                    // Bound the starting pose without requiring late contacts to stay matched
                    // after native and Rust touch different triangle features.
                    assert!(
                        position_error < 0.025,
                        "handoff position error {position_error:.6} m"
                    );
                    // Across the reference throws, the wall contact preserves vertical
                    // velocity through the handoff. Compare it before any prediction casts.
                    assert!(
                        (prediction.prev.vertical_speed - native.vertical_speed).abs() < 0.01,
                        "seed {} handoff vertical speed: native {:.6} m/s, Rust {:.6} m/s",
                        trace.seed,
                        native.vertical_speed,
                        prediction.prev.vertical_speed
                    );
                    if let Some(native_contact) = &sample.next_bounce {
                        assert!((prediction.next.time - native_contact.network_time).abs() < 0.001);
                    }
                }
                if !has_intervals {
                    assert!(time_error.abs() < 0.001);
                    assert!(
                        position_error < 0.015,
                        "wrong handoff position ({position_error:.4} m)"
                    );
                }
            }
            if native_active.is_some() {
                compared += 1;
                max_error = max_error.max(error);
                if elapsed <= 0.76 {
                    first_flight_error = first_flight_error.max(error);
                }
            }
            if trace_frames
                && let (Some(start), Some(end)) = (&sample.interval_start, &sample.interval_end)
                && previous_segment != Some(end.network_time)
            {
                previous_segment = Some(end.network_time);
                eprintln!(
                    "segment native {:.6} {:?} yv={:.6} -> {:.6} {:?} yv={:.6} rust {:.6} {:?} yv={:.6} -> {:.6} {:?} yv={:.6}",
                    start.network_time - first.network_time,
                    start.position,
                    start.vertical_speed,
                    end.network_time - first.network_time,
                    end.position,
                    end.vertical_speed,
                    prediction.prev.time - first.network_time,
                    waypoints.world(&prediction.prev.relative),
                    prediction.prev.vertical_speed,
                    prediction.next.time - first.network_time,
                    waypoints.world(&prediction.next.relative),
                    prediction.next.vertical_speed,
                );
            }
        } else if native_active.is_none() {
            before_switch_error = before_switch_error.max(error);
        }
        if let (Some(start), Some(end)) = (&sample.interval_start, &sample.interval_end) {
            let [x, _, z] = sub(end.position, start.position);
            let horizontal_squared = x * x + z * z;
            if horizontal_squared > 1e-4 {
                // The rigidbody snapshot may have been produced on an earlier Update than the
                // capture's FixedUpdate timestamp. Recover its phase from horizontal progress.
                let [from_x, _, from_z] = sub(sample.position, start.position);
                let progress = (from_x * x + from_z * z) / horizontal_squared;
                if (0.01..0.99).contains(&progress) {
                    let duration = (end.network_time - start.network_time) as f32;
                    let isolated = interpolate_segment(
                        start.position,
                        end.position,
                        start.vertical_speed,
                        duration,
                        duration * progress,
                    );
                    interpolation_samples += 1;
                    interpolation_error =
                        interpolation_error.max(length(sub(isolated, sample.position)));
                }
            }
        }
        if trace_frames {
            eprintln!(
                "sample {index} t={:.6} native {:?} v={:?} rust {:?} v={:?} w={:?} distance={:.6} next={:?}",
                elapsed,
                sample.position,
                sample.velocity,
                ball.position,
                ball.velocity,
                ball.angular,
                error,
                prediction.map(|p| (
                    p.next.time - first.network_time,
                    waypoints.world(&p.next.relative)
                )),
            );
            for (name, bounce) in [
                ("previous", sample.previous_bounce.as_ref()),
                ("next", sample.next_bounce.as_ref()),
            ] {
                if let Some(bounce) = bounce {
                    eprintln!(
                        "native {name} bounce t={:.6} position={:?} vertical_speed={:.6}",
                        bounce.network_time - first.network_time,
                        bounce.position,
                        bounce.vertical_speed,
                    );
                }
            }
        }
    }
    let difference = rust_active.ok_or("Rust SCP-018 never activated")?
        - native_active.ok_or("native SCP-018 never activated")?;
    assert!(
        compared > 100,
        "the comparison must reach the custom module"
    );
    if !has_intervals
        && trace.seed == 260866326
        && trace_case.breakable_doors.iter().any(|door| door.destroyed)
    {
        assert!(
            first_flight_error < 1.0,
            "the ball must clear the recorded destroyed doors on its first flight ({first_flight_error:.3} m)"
        );
    }
    eprintln!(
        "SCP-018 seed {}: {compared} active samples, activation delay {difference:.4} s, pre-switch error {before_switch_error:.4} m, first flight error {first_flight_error:.4} m, max position error {max_error:.4} m",
        trace.seed
    );
    if let Some(error) = handoff_error {
        eprintln!("handoff position error {error:.6} m");
    }
    if has_intervals {
        eprintln!(
            "native endpoint interpolation: {interpolation_samples} interior samples, maximum error {interpolation_error:.6} m"
        );
        assert!(interpolation_samples > 100 && interpolation_error < 0.01);
    }
    Ok(())
}

/// Replay native hit queries independently of the Rust prediction state. The postfix observes
/// the normalized (or fallback) direction and the origin actually used by TrySphereCast.
fn compare_captured_casts(
    path: &Path,
    physics: &sl_physics::PhysicsWorld,
    mask: u32,
    waypoints: &Waypoints,
    cfg: &super::super::scp018::Config,
) -> Result<(), Box<dyn std::error::Error>> {
    use super::super::scp018::{
        CAST_MARGIN, PREDICTION_STEP, bounce_velocity, prediction_contact_position,
        prediction_direction,
    };
    use serde::Deserialize;
    #[derive(Deserialize)]
    struct Cast {
        time: f64,
        origin: Vec3,
        velocity: Vec3,
        direction_input: Vec3,
        max_dis: f32,
        radius: f32,
        distance: f32,
        point_adjusted: Vec3,
        normal: Vec3,
        triangle: i32,
        collider: String,
    }
    let input = std::fs::read_to_string(path)?;
    let casts = input
        .lines()
        .map(serde_json::from_str::<Cast>)
        .collect::<Result<Vec<_>, _>>()?;
    let mut quantized_mismatches = Vec::new();
    let mut native_gap_mismatches = Vec::new();
    let mut gap_count = 0;
    for (index, cast) in casts.iter().enumerate() {
        let count = index + 1;
        let hit = selected_cast(
            physics,
            cast.origin,
            cast.radius,
            cast.direction_input,
            cast.max_dis + CAST_MARGIN,
            mask,
        );
        let limit = cast.max_dis + CAST_MARGIN;
        let reference = physics.diagnostic_sphere_cast_scp018_reference(
            cast.origin,
            cast.radius,
            cast.direction_input,
            limit,
            mask,
        );
        let hybrid = physics.diagnostic_sphere_cast_scp018_hybrid(
            cast.origin,
            cast.radius,
            cast.direction_input,
            limit,
            mask,
        );
        if let Some(h) = hybrid {
            let adjusted =
                prediction_contact_position(h.point, h.normal, cast.radius, cast.direction_input);
            eprintln!(
                "hybrid cast #{count} normal_error={:.9} distance_delta={:+.9} point_error={:.9}",
                length(sub(h.normal, cast.normal)),
                h.distance - cast.distance,
                length(sub(adjusted, cast.point_adjusted)),
            );
        } else {
            eprintln!("hybrid cast #{count} missed");
        }
        // Archived managed captures use Single.ToString("R"). Print the decoded bits
        // rather than comparing decimal-rounded displays of either implementation.
        let vec_bits = |v: Vec3| v.map(f32::to_bits);
        let native_bits = (
            cast.distance.to_bits(),
            vec_bits(cast.point_adjusted),
            vec_bits(cast.normal),
        );
        let bits = |h: sl_physics::Hit| {
            (
                h.distance.to_bits(),
                vec_bits(prediction_contact_position(
                    h.point,
                    h.normal,
                    cast.radius,
                    cast.direction_input,
                )),
                vec_bits(h.normal),
            )
        };
        eprintln!(
            "sphere-bits #{count} origin={:08x?} dir={:08x?} radius={:08x} limit={:08x} native={native_bits:08x?} current={:08x?} reference={:08x?}",
            vec_bits(cast.origin),
            vec_bits(cast.direction_input),
            cast.radius.to_bits(),
            limit.to_bits(),
            hit.map(bits),
            reference.map(bits),
        );
        if let Some(h) = reference {
            let adjusted =
                prediction_contact_position(h.point, h.normal, cast.radius, cast.direction_input);
            eprintln!(
                "reference cast #{count} normal_error={:.9} distance_delta={:+.9} point_error={:.9}",
                length(sub(h.normal, cast.normal)),
                h.distance - cast.distance,
                length(sub(adjusted, cast.point_adjusted))
            );
        } else {
            eprintln!("reference cast #{count} missed");
        }
        if let Some(hit) = hit {
            let point = prediction_contact_position(
                hit.point,
                hit.normal,
                cast.radius,
                cast.direction_input,
            );
            eprintln!(
                "same-input cast #{count} t={:.9} origin={:?} velocity={:?} dir={:?} limit={:.9} native={}/{} rust={:?} native_normal={:?} rust_normal={:?} normal_error={:.9} distance_delta={:+.9} point_error={:.9}",
                cast.time,
                cast.origin,
                cast.velocity,
                cast.direction_input,
                cast.max_dis + CAST_MARGIN,
                cast.collider,
                cast.triangle,
                physics.instance(hit.instance).map(|i| &i.path),
                cast.normal,
                hit.normal,
                length(sub(hit.normal, cast.normal)),
                hit.distance - cast.distance,
                length(sub(point, cast.point_adjusted)),
            );
            let speed = length(cast.velocity);
            let native_relative = waypoints.relative(cast.point_adjusted);
            let rust_relative = waypoints.relative(point);
            let native_rounded = waypoints.world(&native_relative);
            let rust_rounded = waypoints.world(&rust_relative);
            if rust_relative != native_relative {
                quantized_mismatches.push(count);
            }
            // Substitute only the native normal in the offset, retaining the Rust raw hit.
            // The same normal is used independently for the outgoing velocity below.
            let point_with_native_normal = prediction_contact_position(
                hit.point,
                cast.normal,
                cast.radius,
                cast.direction_input,
            );
            let relative_with_native_normal = waypoints.relative(point_with_native_normal);
            let rounded_with_native_normal = waypoints.world(&relative_with_native_normal);
            eprintln!(
                "same-input quant #{count} native={native_relative:?} rust={rust_relative:?} only_native_normal_raw={point_with_native_normal:?} only_native_normal_rounded={rounded_with_native_normal:?}"
            );
            eprintln!(
                "same-input state #{count} point_adjusted_native={:?} point_adjusted_rust={point:?} point_raw_rust={:?} rounded_native={native_rounded:?} rounded_rust={rust_rounded:?} outgoing_from_native_normal={:?} outgoing_rust={:?} impact_native={:.9} impact_rust={:.9}",
                cast.point_adjusted,
                hit.point,
                bounce_velocity(cfg, cast.velocity, cast.normal),
                bounce_velocity(cfg, cast.velocity, hit.normal),
                cast.time + f64::from(cast.distance / speed.max(f32::EPSILON)),
                cast.time + f64::from(hit.distance / speed.max(f32::EPSILON)),
            );
            if let Some(next) = casts.get(index + 1) {
                let impact_time = cast.time + f64::from(cast.distance / speed);
                let step_time = f64::from(PREDICTION_STEP);
                let free_steps = ((next.time - impact_time) / step_time).round();
                // The capture records hits, not misses. Infer the missing steps only if
                // the native timestamps are consistent with an uninterrupted prediction.
                if (0.0..=100.0).contains(&free_steps)
                    && (next.time - impact_time - free_steps * step_time).abs() < 1e-6
                {
                    gap_count += 1;
                    let native_velocity = bounce_velocity(cfg, cast.velocity, cast.normal);
                    let rust_velocity = bounce_velocity(cfg, cast.velocity, hit.normal);
                    let mut simulated = [
                        (native_relative, native_velocity),
                        (relative_with_native_normal, native_velocity),
                        (native_relative, rust_velocity),
                        (rust_relative, rust_velocity),
                    ];
                    let mut first_packed_difference = [None; 3];
                    for step in 0..=free_steps as usize {
                        for case in 0..3 {
                            if simulated[case + 1].0 != simulated[0].0 {
                                first_packed_difference[case].get_or_insert(step);
                            }
                        }
                        if step < free_steps as usize {
                            for (relative, velocity) in &mut simulated {
                                let speed = length(*velocity);
                                let direction = prediction_direction(*velocity, speed);
                                *relative = waypoints.relative(add(
                                    waypoints.world(relative),
                                    scale(direction, speed * PREDICTION_STEP),
                                ));
                                *velocity = add(*velocity, scale(GRAVITY, PREDICTION_STEP));
                            }
                        }
                    }
                    let origin_errors =
                        simulated.map(|(rel, _)| sub(waypoints.world(&rel), next.origin));
                    let velocity_error = sub(simulated[0].1, next.velocity);
                    if origin_errors[0] != [0.0; 3] {
                        native_gap_mismatches.push(count);
                    }
                    eprintln!(
                        "same-input gap #{count} -> #{} misses={free_steps} first_packed_difference(point/normal/both)={first_packed_difference:?} origin_error(native/point/normal/both)={origin_errors:?} native_velocity_error={velocity_error:?}",
                        count + 1,
                    );
                }
            }
        } else {
            eprintln!(
                "same-input cast #{count} t={:.9}: native={}/{} Rust missed",
                cast.time, cast.collider, cast.triangle
            );
        }
    }
    assert!(!casts.is_empty(), "empty native cast capture");
    eprintln!(
        "same-input quant summary: {} queries, distinct packed waypoints at {quantized_mismatches:?}; {gap_count} gaps, native-origin mismatches after {native_gap_mismatches:?}",
        casts.len(),
    );
    Ok(())
}

/// Replay the native query boundary directly, including misses and direction bits.
fn compare_exact_casts(
    path: &Path,
    physics: &sl_physics::PhysicsWorld,
    mask: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    use super::super::scp018::{CAST_MARGIN, PREDICTION_STEP, prediction_magnitude};
    use serde::Deserialize;

    type Bits = [u32; 3];
    #[derive(Deserialize)]
    struct Cast {
        format: String,
        origin: Bits,
        velocity: Bits,
        direction_input: Bits,
        radius: u32,
        max_dis: u32,
        hit: bool,
        native_query: Query,
    }
    #[derive(Deserialize)]
    struct Query {
        origin: Bits,
        direction: Bits,
        radius: u32,
        max_distance: u32,
        hit: bool,
        raw_point: Option<Bits>,
        normal: Option<Bits>,
        distance: Option<u32>,
        triangle: Option<i32>,
        layer_mask: u32,
        trigger_interaction: i32,
        queries_hit_backfaces: bool,
    }
    let filter = sl_physics::Filter::solid(mask);
    let mut normalizations = [0; 4];
    let mut count = 0;
    let mut hits = 0;
    let mut hit_disagreements = [0; 4];
    for line in std::fs::read_to_string(path)?.lines() {
        let cast: Cast = serde_json::from_str(line)?;
        let q = cast.native_query;
        assert_eq!(cast.format, "sloracle-sphere-bits-v1");
        assert_eq!(q.origin, cast.origin);
        assert_eq!(q.radius, cast.radius);
        assert_eq!(q.hit, cast.hit);
        assert_eq!(q.trigger_interaction, 1); // Ignore
        assert!(!q.queries_hit_backfaces);
        assert_eq!(
            q.max_distance,
            (f32::from_bits(cast.max_dis) + CAST_MARGIN).to_bits()
        );
        assert_eq!(
            (prediction_magnitude(cast.velocity.map(f32::from_bits)) * PREDICTION_STEP).to_bits(),
            cast.max_dis,
            "managed sweep limit on exact cast #{}",
            count + 1,
        );
        let input = cast.direction_input.map(f32::from_bits);
        let m = sl_physics::math::length(input);
        for (n, dir) in [
            input.map(|d| d / m),
            input.map(|d| d * (1.0 / m)),
            input,
            sl_physics::PhysicsWorld::scp018_query_direction(input),
        ]
        .into_iter()
        .enumerate()
        {
            normalizations[n] += usize::from(dir.map(f32::to_bits) == q.direction);
        }
        let origin = q.origin.map(f32::from_bits);
        let dir = q.direction.map(f32::from_bits);
        let radius = f32::from_bits(q.radius);
        let limit = f32::from_bits(q.max_distance);
        let outcomes = physics
            .diagnostic_sphere_cast_scp018_native_direction(origin, radius, dir, limit, filter);
        let selected = selected_cast(physics, origin, radius, input, limit, mask);
        hit_disagreements[3] += usize::from(selected.is_some() != q.hit);
        let pack = |hit: sl_physics::Hit| {
            (
                hit.distance.to_bits(),
                hit.point.map(f32::to_bits),
                hit.normal.map(f32::to_bits),
            )
        };
        count += 1;
        hits += usize::from(q.hit);
        let expected = q
            .distance
            .zip(q.raw_point)
            .zip(q.normal)
            .map(|((t, p), n)| (t, p, n));
        for (i, result) in outcomes.iter().enumerate() {
            hit_disagreements[i] += usize::from(result.is_some() != q.hit);
        }
        eprintln!(
            "exact-cast #{count} hit={hits} mask={:08x}/{mask:08x} triangle={:?} native={expected:08x?} current={:08x?} reference={:08x?} hybrid={:08x?} selected={:08x?}",
            q.layer_mask,
            q.triangle,
            outcomes[0].map(pack),
            outcomes[1].map(pack),
            outcomes[2].map(pack),
            selected.map(pack),
        );
    }
    eprintln!(
        "exact-summary calls={count} hits={hits} normalized_bits(div/mul/none/precise)={normalizations:?} hit_disagreements={hit_disagreements:?}"
    );
    assert!(count > 0, "empty native sphere query capture");
    Ok(())
}
