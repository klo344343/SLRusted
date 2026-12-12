//! Admin toys benchmark: mass spawn, per-tick SyncVar updates and queries, mass destroy, and
//! the late-join replay, with two connected clients. Run in release mode:
//!
//! ```sh
//! cargo run --release -p sl-game --example admin_toys_bench
//! ```
//!
//! Needs the extracted data (schema, identities, colliders, mapgen); exits with a message when
//! it is missing.

use std::hint::black_box;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sl_game::admin_toys::{AdminToys, Pose, ToyKind};
use sl_game::collision::{Extras, build_collisions};
use sl_game::map::map_objects;
use sl_game::waypoints::Waypoints;
use sl_mapgen::{DotNetRandom, MapGenData, MapGenerator, distribute_structures};
use sl_net::world::{NetObject, World};
use sl_net::{MirrorServer, ServerConfig};
use sl_physics::data::ColliderFile;
use sl_physics::{Filter, PhysicsWorld};

#[cfg(windows)]
fn process_metrics() -> Option<(f64, f64, f64)> {
    let script = format!(
        "$p=Get-Process -Id {}; [string]::Format([cultureinfo]::InvariantCulture, '{{0}} {{1}} {{2}}', $p.CPU, $p.WorkingSet64, $p.PeakWorkingSet64)",
        std::process::id()
    );
    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let mut values = text
        .split_whitespace()
        .filter_map(|s| s.parse::<f64>().ok());
    let mib = 1_048_576.0;
    Some((values.next()?, values.next()? / mib, values.next()? / mib))
}

#[cfg(not(windows))]
fn process_metrics() -> Option<(f64, f64, f64)> {
    None
}

fn timings(name: &str, samples: &mut [Duration]) {
    let total: Duration = samples.iter().sum();
    samples.sort_unstable();
    let percentile = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1].as_secs_f64() * 1e6;
    println!(
        "{name}: mean {:.2} us, p95 {:.2} us, p99 {:.2} us",
        total.as_secs_f64() * 1e6 / samples.len() as f64,
        percentile(95),
        percentile(99)
    );
}

fn report_process(before: Option<(f64, f64, f64)>, samples: &[Duration]) {
    if let (Some(before), Some(after)) = (before, process_metrics()) {
        let total: Duration = samples.iter().sum();
        println!(
            "process CPU {:.3} s, work {:.3} s, resident {:.1} MiB, peak {:.1} MiB",
            after.0 - before.0,
            total.as_secs_f64(),
            after.1,
            after.2
        );
    }
}

struct Bench {
    toys: AdminToys,
    world: World,
    server: MirrorServer,
    waypoints: Waypoints,
    physics: PhysicsWorld,
    rooms: Vec<[f32; 3]>,
}

impl Bench {
    fn pose(&self, i: usize) -> Pose {
        let room = self.rooms[i % self.rooms.len()];
        Pose {
            camera: [room[0], room[1] + 1.5, room[2]],
            camera_rotation: [0.0, 0.0, 0.0, 1.0],
            feet: room,
            yaw: 0.0,
            fpc: true,
            room: [0, 0, 0],
        }
    }

    fn spawn(&mut self, kind: ToyKind, args: &[&str], i: usize, now: f64) -> u32 {
        self.toys
            .spawn(
                kind,
                1,
                args,
                self.pose(i),
                Some(&mut self.physics),
                &mut self.world,
                &mut self.waypoints,
                &mut self.server,
                now,
            )
            .unwrap()
    }

    fn drain(&mut self, now: f64) -> usize {
        // The game loop's send tick: entity state deltas, then the batched transmits.
        let world = &mut self.world;
        self.server
            .broadcast(now, |conn| world.entity_states(conn, now));
        let mut bytes = 0;
        while let Some(t) = self.server.poll_transmit() {
            bytes += t.data.len();
        }
        bytes
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let (schema_path, identities, colliders_path, mapgen_path) = (
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/colliders.json"),
        root.join("world/mapgen.json"),
    );
    if !schema_path.exists()
        || !identities.exists()
        || !colliders_path.exists()
        || !mapgen_path.exists()
    {
        eprintln!("skipped: extracted data missing (schema, identities, colliders, mapgen)");
        return Ok(());
    }
    let schema = Arc::new(sl_proto::Schema::load(&schema_path)?);
    let templates = sl_proto::Templates::load(&schema, &identities)?;
    let colliders = Arc::new(ColliderFile::load(&colliders_path)?);
    let mapgen = MapGenData::load(&mapgen_path)?;
    let facility = MapGenerator::new(&mapgen)?.generate(12345);
    let structures = distribute_structures(&mapgen, &facility, &mut DotNetRandom::new(7))?;
    let (network, _) = map_objects(&facility, &templates);
    let owners: std::collections::HashMap<_, _> = network
        .iter()
        .enumerate()
        .map(|(i, o)| ((o.instance, o.path.clone()), 1 + i as u32))
        .collect();
    let started = Instant::now();
    let (physics, missing) = build_collisions(
        &colliders,
        &facility,
        &owners,
        Extras {
            structures: &structures,
            chambers: &[],
            door_panels: None,
            ..Extras::default()
        },
    )?;
    assert!(missing.is_empty(), "missing colliders: {missing:?}");
    println!(
        "Facility: {} colliders, {} triangles, {:.1} ms",
        physics.instances().len(),
        physics.triangle_count(),
        started.elapsed().as_secs_f64() * 1e3
    );
    let static_count = physics.instances().len();
    let rooms: Vec<_> = facility.rooms.iter().map(|r| r.position).collect();

    let mut toys = AdminToys::with_schema(schema.clone());
    toys.set_camera_map_count(Some(420));
    let (loaded, missing) = toys.load(&templates);
    assert_eq!(loaded, 15, "missing: {missing:?}");
    toys.set_colliders(Some(colliders.clone()));
    let mut world = World::new();
    let mut server = MirrorServer::new(ServerConfig {
        inactive_timeout: None,
        ..Default::default()
    });
    // Two clients observe every toy.
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        world.add_player(
            &mut server,
            conn,
            NetObject::new(0, conn as u32, vec![]),
            0.0,
        );
    }
    let mut bench = Bench {
        toys,
        world,
        server,
        waypoints: Waypoints::default(),
        physics,
        rooms,
    };
    let natural = Filter::solid(bench.physics.layers().mask(&["Default", "Door", "Glass"]));

    // ---- Mass spawn ---------------------------------------------------------------------------
    let plan: [(ToyKind, &[&str], usize); 4] = [
        (
            ToyKind::PrimitiveObject,
            &[
                "PrimitiveObject",
                "Cube",
                "#ff0000",
                "2",
                "Collidable, Visible",
            ],
            100,
        ),
        (ToyKind::Text, &["Text", "Benchmark", "text", "{0}"], 100),
        (ToyKind::LightSource, &["LightSource"], 50),
        (ToyKind::SportTarget, &["TargetSport"], 50),
    ];
    let mut ids: Vec<(ToyKind, u32)> = Vec::new();
    let before = process_metrics();
    let mut spawn_samples = Vec::new();
    let mut now = 1.0;
    for (kind, args, count) in plan {
        let started = Instant::now();
        for _ in 0..count {
            let t = Instant::now();
            let id = bench.spawn(kind, args, ids.len(), now);
            spawn_samples.push(t.elapsed());
            ids.push((kind, id));
            now += 0.001;
        }
        println!(
            "spawn {count} {}: {:.1} ms total",
            kind.prefab(),
            started.elapsed().as_secs_f64() * 1e3
        );
    }
    timings("spawn one toy", &mut spawn_samples);
    let spawn_bytes = bench.drain(now);
    println!(
        "spawn broadcast: {} toys, {:.1} KiB to two clients",
        ids.len(),
        spawn_bytes as f64 / 1024.0
    );
    report_process(before, &spawn_samples);
    assert_eq!(
        bench.physics.instances().len(),
        static_count,
        "static hierarchy untouched"
    );

    // ---- Per-tick updates and queries ---------------------------------------------------------
    let before = process_metrics();
    let mut update_samples = Vec::with_capacity(500);
    let mut query_samples = Vec::with_capacity(500);
    let mut tick_bytes = Vec::with_capacity(500);
    for tick in 0..600 {
        now += 0.05;
        let started = Instant::now();
        // Move every primitive and text, recolor half the primitives, retext the texts.
        for (i, (kind, id)) in ids.iter().enumerate() {
            match kind {
                ToyKind::PrimitiveObject => {
                    let room = bench.rooms[i % bench.rooms.len()];
                    bench.toys.set_transform(
                        *id,
                        Some([room[0] + (tick % 10) as f32 * 0.1, room[1] + 1.5, room[2]]),
                        None,
                        None,
                        &mut bench.world,
                        &mut bench.waypoints,
                        Some(&mut bench.physics),
                        &mut bench.server,
                        now,
                    );
                    if i % 2 == 0 {
                        bench.toys.set_primitive_color(
                            *id,
                            [(tick % 255) as f32 / 255.0, 0.5, 0.5, 1.0],
                            &mut bench.world,
                        );
                    }
                }
                ToyKind::Text => {
                    bench
                        .toys
                        .set_text(*id, Some(&format!("tick {tick}")), &mut bench.world);
                }
                ToyKind::LightSource => {
                    bench.toys.set_light_var(
                        *id,
                        "LightIntensity",
                        serde_json::json!(1.0 + (tick % 50) as f32 * 0.1),
                        &mut bench.world,
                    );
                }
                _ => {}
            }
        }
        if tick >= 100 {
            update_samples.push(started.elapsed());
        }
        let started = Instant::now();
        // The queries a frame runs: hitscan rays and the player's collision sweeps near toys.
        for (i, (kind, id)) in ids.iter().enumerate().step_by(7) {
            let room = bench.rooms[i % bench.rooms.len()];
            let origin = [room[0] - 3.0, room[1] + 1.5, room[2]];
            black_box(
                bench
                    .physics
                    .raycast(origin, [1.0, 0.0, 0.0], 40.0, natural),
            );
            if *kind == ToyKind::SportTarget {
                black_box(
                    bench
                        .toys
                        .raycast_target(origin, [1.0, 0.0, 0.0], 40.0, &bench.world),
                );
            }
            black_box(
                bench
                    .physics
                    .sphere_cast(origin, 0.3, [1.0, 0.0, 0.0], 1.0, natural),
            );
            let _ = id;
        }
        if tick >= 100 {
            query_samples.push(started.elapsed());
            tick_bytes.push(bench.drain(now));
        } else {
            bench.drain(now);
        }
    }
    timings("per-tick SyncVar updates (300 toys)", &mut update_samples);
    timings("per-tick queries (43 rays/casts)", &mut query_samples);
    let mean_bytes: f64 = tick_bytes.iter().sum::<usize>() as f64 / tick_bytes.len() as f64;
    println!(
        "per-tick broadcast: mean {:.1} KiB to two clients",
        mean_bytes / 1024.0
    );
    report_process(before, &update_samples);
    assert_eq!(bench.physics.instances().len(), static_count);

    // ---- Late join ----------------------------------------------------------------------------
    let started = Instant::now();
    bench.server.on_connected(3, now);
    bench
        .world
        .add_player(&mut bench.server, 3, NetObject::new(0, 3, vec![]), now);
    let replay_bytes = bench.drain(now + 0.1);
    println!(
        "late join replay: {} toys, {:.1} KiB, {:.1} ms",
        ids.len(),
        replay_bytes as f64 / 1024.0,
        started.elapsed().as_secs_f64() * 1e3
    );

    // ---- Mass destroy -------------------------------------------------------------------------
    let before = process_metrics();
    let mut destroy_samples = Vec::with_capacity(ids.len());
    for (_, id) in &ids {
        let started = Instant::now();
        bench.toys.destroy_with_physics(
            *id,
            &mut bench.world,
            &mut bench.waypoints,
            Some(&mut bench.physics),
            &mut bench.server,
            now,
        );
        destroy_samples.push(started.elapsed());
        now += 0.001;
    }
    timings("destroy one toy", &mut destroy_samples);
    let destroy_bytes = bench.drain(now);
    println!(
        "destroy broadcast: {:.1} KiB to three clients",
        destroy_bytes as f64 / 1024.0
    );
    report_process(before, &destroy_samples);
    assert!(bench.toys.ids().is_empty());
    assert_eq!(bench.physics.instances().len(), static_count);
    println!(
        "OK: {} toys spawned, updated, replayed and destroyed",
        ids.len()
    );
    Ok(())
}
