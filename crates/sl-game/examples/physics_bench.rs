//! Reproducible release-mode benchmark using extracted Facility geometry.

use std::hint::black_box;
use std::path::Path;
use std::time::{Duration, Instant};

use sl_game::collision::{Extras, build_collisions};
use sl_game::doors::Doors;
use sl_game::inventory::item;
use sl_game::map::{apply_spawn_state, map_objects};
use sl_game::pickups::{Searches, instantiate_pickup};
use sl_game::waypoints::Waypoints;
use sl_mapgen::pickups::{PickupSource, SpawnedPickup};
use sl_mapgen::{DotNetRandom, MapGenData, MapGenerator, distribute_structures};
use sl_net::{MirrorServer, ServerConfig, world::World};
use sl_physics::data::ColliderFile;
use sl_physics::dynamics::{Dynamics, Motion, PhysicsMode};
use sl_physics::{Filter, PhysicsWorld, math::Vec3};

#[path = "physics_bench/round4.rs"]
mod round4;

#[cfg(feature = "profiling")]
#[global_allocator]
static ALLOC: sl_profiling::CountingAllocator = sl_profiling::CountingAllocator;

/// Rust live bytes when the counting allocator is installed, zero otherwise.
fn live_bytes() -> u64 {
    #[cfg(feature = "profiling")]
    {
        if sl_profiling::counting_allocator_installed() {
            return sl_profiling::allocation_snapshot().live_bytes;
        }
    }
    0
}

const ROTATION: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
const SETTLE_STEPS: usize = 400;

// CPU time and resident memory of this benchmark executable, excluding the polling shell.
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

fn arg_value<'a>(args: &'a [String], flag: &str) -> Result<Option<&'a str>, String> {
    let mut found = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let value = if arg == flag {
            Some(
                iter.next()
                    .ok_or_else(|| format!("missing value for {flag}"))?
                    .as_str(),
            )
        } else {
            arg.strip_prefix(&format!("{flag}="))
        };
        if let Some(value) = value {
            if found.is_some() || value.is_empty() {
                return Err(format!("invalid or duplicate {flag} argument"));
            }
            found = Some(value);
        }
    }
    Ok(found)
}

fn requested_physics_mode(
    args: &[String],
) -> Result<Option<PhysicsMode>, Box<dyn std::error::Error>> {
    let workers = arg_value(args, "--workers")?;
    let Some(text) = arg_value(args, "--physics-mode")? else {
        if workers.is_some() {
            return Err("--workers requires --physics-mode=par[:N]".into());
        }
        return Ok(None);
    };
    let mut mode = text.parse::<PhysicsMode>()?;
    if let Some(workers) = workers {
        mode = match mode {
            PhysicsMode::Parallel { .. } => PhysicsMode::with_workers(workers.parse()?)?,
            PhysicsMode::Sequential => return Err("--workers applies only to par".into()),
        };
    }
    Ok(Some(mode))
}

/// FNV-1a over the final state of the listed dynamic bodies and of any extra kinematic bodies.
/// Identical hashes mean identical bit patterns for these bodies, a stricter check than a
/// positional tolerance when comparing sequential and parallel steps. It is a smoke signal, not
/// proof of equivalence: unlisted bodies, the static hierarchy and intermediate steps are not
/// covered, and a hash collision is possible.
fn state_fingerprint(sim: &Dynamics, ids: &[u32], extra: &[(u32, Motion)]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut eat = |bits: u32| {
        hash ^= u64::from(bits);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    };
    let mut fold = |id: u32, motion: &Motion| {
        eat(id);
        for value in motion
            .position
            .into_iter()
            .chain(motion.rotation)
            .chain(motion.velocity)
            .chain(motion.angular_velocity)
        {
            eat(value.to_bits());
        }
        eat(u32::from(motion.sleeping));
    };
    for &id in ids {
        if let Some(motion) = sim.motion(id) {
            fold(id, &motion);
        }
    }
    for &(id, motion) in extra {
        fold(id, &motion);
    }
    hash
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(feature = "profiling")]
    sl_profiling::mark_counting_allocator_installed();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().cloned().unwrap_or_else(|| "hybrid".into());
    if !matches!(mode.as_str(), "legacy" | "native" | "hybrid" | "round4") {
        return Err(
            "usage: physics_bench [legacy|native|hybrid|round4] [--doors] [--physics-mode seq|par[:N]] [--workers N]".into(),
        );
    }
    let physics_mode = requested_physics_mode(&args)?;
    // `--doors`: animate the door panels (the door-physics fix) instead of keeping them static,
    // so the same query workload can be compared before/after.
    let animate_doors = args.iter().any(|a| a == "--doors");
    // Dense grenade mode: the pathological stack the audit measured.
    let dense_count: Option<usize> = arg_value(&args, "--dense-he")?
        .map(|v| v.parse().map_err(|e| format!("invalid --dense-he: {e}")))
        .transpose()?;
    let dense_spread: f32 = arg_value(&args, "--spread")?
        .map(|v| v.parse().map_err(|e| format!("invalid --spread: {e}")))
        .transpose()?
        .unwrap_or(0.0);
    let dense_steps: usize = arg_value(&args, "--steps")?
        .map(|v| v.parse().map_err(|e| format!("invalid --steps: {e}")))
        .transpose()?
        .unwrap_or(3);
    let dense_ccd = arg_value(&args, "--ccd")?.is_none_or(|v| v != "0");
    let dense_compound = args.iter().any(|a| a == "--compound");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let mut data = ColliderFile::load(&root.join("world/colliders.json"))?;
    let fixed_step = data.dynamics.as_ref().map_or(0.02, |data| data.fixed_step);
    if mode == "legacy" {
        data.dynamics = None;
    } else if mode == "native"
        && let Some(dynamics) = &mut data.dynamics
    {
        dynamics.contact_settings = None;
    }
    let mapgen = MapGenData::load(root.join("world/mapgen.json"))?;
    let schema = sl_proto::Schema::load(&root.join("schema/schema.json"))?;
    let templates = sl_proto::Templates::load(&schema, &root.join("world/identities.json"))?;
    let facility = MapGenerator::new(&mapgen)?.generate(12345);
    let structures = distribute_structures(&mapgen, &facility, &mut DotNetRandom::new(7))?;
    let (mut network, _) = map_objects(&facility, &templates);
    let owners: std::collections::HashMap<_, _> = network
        .iter()
        .enumerate()
        .map(|(i, o)| ((o.instance, o.path.clone()), 1 + i as u32))
        .collect();
    // The door animation model and panel motions, when animating doors. The doors read their
    // state from a private World, so the bench does not need to spawn the objects into it.
    let mut door_world = World::new();
    let mut doors = Doors::new(std::sync::Arc::new(schema.clone()));
    let panels = if animate_doors {
        let mut clock = 0;
        apply_spawn_state(&schema, &mut network, &mut clock)?;
        for o in &network {
            let net_id = owners[&(o.instance, o.path.clone())];
            doors.add(net_id, &o.template, o.world_position, o.world_rotation);
            doors.set_object_path(net_id, o.path.clone());
        }
        doors.initialize_airlocks(&mut door_world, &owners);
        Some(doors.panel_motions())
    } else {
        None
    };
    let before_build = process_metrics();
    let started = Instant::now();
    let (mut world, missing) = build_collisions(
        &data,
        &facility,
        &owners,
        Extras {
            structures: &structures,
            chambers: &[(9000, "ElevatorChamber".into())],
            door_panels: panels.as_ref(),
            ..Extras::default()
        },
    )?;
    assert!(missing.is_empty(), "missing colliders: {missing:?}");
    println!(
        "Facility: {} colliders, {} triangles, {:.1} ms (decoded JSON excluded)",
        world.instances().len(),
        world.triangle_count(),
        started.elapsed().as_secs_f64() * 1e3
    );
    let after_build = process_metrics();
    if let (Some(before), Some(after)) = (before_build, after_build) {
        println!(
            "build CPU {:.3} s, resident delta {:+.1} MiB, peak {:.1} MiB",
            after.0 - before.0,
            after.1 - before.1,
            after.2
        );
    }
    if let Some(sim) = world.dynamics() {
        println!(
            "Rapier import: {} map colliders, {} shared mesh variants, {} prototypes",
            sim.collider_count(),
            sim.shared_mesh_count(),
            sim.pickup_prefab_count()
        );
    }
    if let Some(mode) = physics_mode {
        world
            .dynamics_mut()
            .ok_or("--physics-mode requires a Rapier world (not legacy)")?
            .set_physics_mode(mode)?;
    }
    if let Some(sim) = world.dynamics() {
        println!("physics execution: {:?}", sim.physics_mode());
    }
    let positions: Vec<_> = facility.rooms.iter().map(|r| r.position).collect();
    let natural = Filter::solid(world.layers().mask(&["Default", "Door", "Glass"]));
    let grenade = Filter::solid(
        world
            .layers()
            .colliding_with(world.layers().index("Grenade").unwrap()),
    );
    let groups: Vec<_> = world
        .instances()
        .iter()
        .filter(|i| i.group != 0)
        .take(1)
        .map(|i| i.group)
        .collect();
    // Door panel groups to animate each tick (only present with `--doors`).
    let panel_groups: Vec<u32> = panels
        .as_ref()
        .map(|m| {
            let mut v: Vec<u32> = m.keys().copied().collect();
            v.sort_unstable();
            v
        })
        .unwrap_or_default();
    println!(
        "door animation: {} ({} panel groups)",
        if animate_doors { "on" } else { "off" },
        panel_groups.len()
    );
    for sweeps in [0, 100] {
        let before = process_metrics();
        let mut samples = Vec::with_capacity(2000);
        for tick in 0..2100 {
            let started = Instant::now();
            for &group in &groups {
                world.set_group_enabled(group, tick % 100 < 50);
            }
            // Advance every door panel along a 100-tick open/close cycle, the way the gameplay
            // loop re-poses the moving groups each frame.
            if animate_doors {
                let phase = (tick % 100) as f32 / 100.0;
                let progress = if phase < 0.5 {
                    phase * 2.0
                } else {
                    (1.0 - phase) * 2.0
                };
                for &group in &panel_groups {
                    world.set_group_progress(group, progress);
                    world.set_group_trigger(group, phase >= 0.5);
                }
            }
            world.set_body_pose(
                9000,
                [0.0, 900.0 + (tick % 100) as f32 * 0.01, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            );
            for n in 0..20 {
                let [x, y, z] = positions[(tick + n) % positions.len()];
                black_box(world.raycast([x, y + 1.5, z], [1.0, 0.1, 0.3], 40.0, natural));
                black_box(world.check_sphere([x, y + 1.0, z], 0.3, natural));
            }
            for n in 0..sweeps {
                let [x, y, z] = positions[(tick + n) % positions.len()];
                black_box(world.sphere_cast(
                    [x, y + 0.15, z],
                    0.25,
                    [0.3, -1.0, 0.1],
                    0.1,
                    grenade,
                ));
            }
            if tick >= 100 {
                samples.push(started.elapsed());
            }
        }
        timings(
            &format!("queries + kinematic pose + {sweeps} legacy sweeps"),
            &mut samples,
        );
        report_process(before, &samples);
    }

    let items: serde_json::Value =
        serde_json::from_reader(std::fs::File::open(root.join("world/items.json"))?)?;
    let kinds: Vec<_> = items["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| {
            let item = i["item_type"].as_i64()? as i32;
            let asset = i["pickup"]["asset_id"].as_u64()? as u32;
            matches!(
                item,
                item::MEDKIT
                    | item::SCP500
                    | item::RADIO
                    | item::KEYCARD_SCIENTIST
                    | item::GUN_COM15
            )
            .then_some((item, asset))
        })
        .collect();
    assert!(!kinds.is_empty());
    let waypoints = Waypoints::from_net_ids(
        positions
            .iter()
            .enumerate()
            .map(|(i, &p)| (i as u32 + 1, p))
            .collect(),
    );
    let floors = floor_positions(&world, &positions, natural);
    if mode == "round4" {
        let he = items["items"]
            .as_array()
            .ok_or("items.json has no items array")?
            .iter()
            .find(|i| i["item_type"].as_i64() == Some(item::GRENADE_HE as i64))
            .and_then(|i| i["throwable"]["projectile"]["asset_id"].as_u64())
            .ok_or("HE projectile asset id is missing")? as u32;
        // A plain pickup prototype: `spawn_item` without an item variant uses the `(asset, None)`
        // key, which exists only for assets that also have a `pickup:<asset>` prefab.
        // Ordinary pickups are registered as item variants, so the bench spawns them with the
        // item code that has a `pickup-item:<item>` prototype.
        let (code, pickup) = kinds[0];
        return round4::run(&mut world, &floors, &args, (he, code, pickup));
    }
    if let Some(count) = dense_count {
        dense_he(
            &mut world,
            &root,
            floors[0],
            count,
            dense_spread,
            dense_steps,
            dense_ccd,
            dense_compound,
        )?;
        return Ok(());
    }
    let step = Scenario {
        kinds: &kinds,
        floors: &floors,
        waypoints: &waypoints,
        schema: &schema,
        templates: &templates,
        fixed_step,
    };
    for (count, moving, burst) in [
        (0, false, false),
        (50, false, false),
        (200, false, false),
        (500, false, false),
        (100, true, false),
        (100, false, true),
        (50, true, false),
        (200, true, false),
        (500, true, false),
    ] {
        step.run(&mut world, count, moving, burst);
    }
    if world.dynamics().is_some() {
        let elevators: serde_json::Value =
            serde_json::from_reader(std::fs::File::open(root.join("world/elevators.json"))?)?;
        let cabin = &elevators["default"];
        let center = serde_json::from_value::<Vec3>(cabin["bounds_center"].clone())?;
        let width = serde_json::from_value::<f32>(cabin["bounds_size"].clone())?;
        let height = serde_json::from_value::<f32>(cabin["bounds_height"].clone())?;
        world
            .dynamics_mut()
            .unwrap()
            .set_chamber_waypoint(9000, center, [width, height, width]);
        measure_chamber(&mut world, kinds[0], &groups, fixed_step, natural);
    }
    Ok(())
}

/// HE grenades stacked at one point. Reproduces the audit's dense case: every collider pair
/// becomes a broad-phase candidate, so the narrow phase sees `C(3 * count, 2)` pairs.
#[allow(clippy::too_many_arguments)]
fn dense_he(
    world: &mut PhysicsWorld,
    root: &Path,
    at: Vec3,
    count: usize,
    spread: f32,
    steps: usize,
    ccd: bool,
    compound: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let items: serde_json::Value =
        serde_json::from_reader(std::fs::File::open(root.join("world/items.json"))?)?;
    let asset = items["items"]
        .as_array()
        .ok_or("items.json has no items array")?
        .iter()
        .find(|i| i["item_type"].as_i64() == Some(item::GRENADE_HE as i64))
        .and_then(|i| i["throwable"]["projectile"]["asset_id"].as_u64())
        .ok_or("HE projectile asset id is missing")? as u32;
    let Some(sim) = world.dynamics_mut() else {
        return Err("dense-he requires a Rapier world".into());
    };
    sim.enable_profiling();
    sim.set_compound_pickups(compound);
    println!(
        "dense-he: asset {asset}, count {count}, spread {spread}, steps {steps}, ccd {ccd}, compound {compound}; start {:?}, live {:.1} MiB",
        sim.contact_census(),
        live_bytes() as f64 / 1_048_576.0
    );
    let side = (count as f64).sqrt().ceil() as usize;
    let positions: Vec<Vec3> = (0..count)
        .map(|i| {
            let (x, z) = if spread > 0.0 {
                let row = i / side.max(1);
                let column = i % side.max(1);
                (column as f32, row as f32)
            } else {
                (0.0, 0.0)
            };
            let centered = (side as f32 - 1.0) * 0.5;
            [
                at[0] + (x - centered) * spread,
                at[1],
                at[2] + (z - centered) * spread,
            ]
        })
        .collect();
    let memory_before = process_metrics();
    let spawn_start = Instant::now();
    let mut spawned = 0;
    for (i, &position) in positions.iter().enumerate() {
        let id = 9000 + i as u32;
        let motion = Motion::at(position, ROTATION);
        let ok = if ccd {
            sim.spawn_thrown_projectile(id, asset, motion, 1.0)
        } else {
            sim.spawn_item(id, asset, motion, Some(1.0), false, None)
        };
        spawned += usize::from(ok);
    }
    let census = sim.contact_census();
    println!(
        "dense-he: spawned {spawned} bodies in {:.3} ms; census {:?}, live {:.1} MiB",
        spawn_start.elapsed().as_secs_f64() * 1e3,
        census,
        live_bytes() as f64 / 1_048_576.0
    );
    let mut updated = Vec::new();
    for step in 1..=steps {
        let start = Instant::now();
        sim.advance(0.02, &mut updated);
        let wall = start.elapsed();
        let profile = sim.step_profile();
        println!(
            "dense-he step {step}: wall {:.3} ms, collision {:.3} (broad {:.3}, narrow {:.3}), solver {:.3}, ccd {:.3}, island {:.3}+{:.3}, update {:.3}, user {:.3}; active bodies {}, updated {}, census {:?}, live {:.1} MiB",
            wall.as_secs_f64() * 1e3,
            profile.collision.as_secs_f64() * 1e3,
            profile.broad_phase.as_secs_f64() * 1e3,
            profile.narrow_phase.as_secs_f64() * 1e3,
            profile.solver.as_secs_f64() * 1e3,
            profile.ccd.as_secs_f64() * 1e3,
            profile.island_construction.as_secs_f64() * 1e3,
            profile.island_constraints.as_secs_f64() * 1e3,
            profile.update.as_secs_f64() * 1e3,
            profile.user_changes.as_secs_f64() * 1e3,
            sim.active_body_count(),
            updated.len(),
            sim.contact_census(),
            live_bytes() as f64 / 1_048_576.0
        );
    }
    let memory_after_steps = process_metrics();
    let removal_start = Instant::now();
    for i in 0..count {
        sim.remove(9000 + i as u32);
    }
    let removal = removal_start.elapsed();
    println!(
        "dense-he: removed {count} bodies in {:.3} ms; census {:?}, live {:.1} MiB",
        removal.as_secs_f64() * 1e3,
        sim.contact_census(),
        live_bytes() as f64 / 1_048_576.0
    );
    let start = Instant::now();
    sim.advance(0.02, &mut updated);
    println!(
        "dense-he: first advance after removal {:.3} ms; census {:?}, live {:.1} MiB",
        start.elapsed().as_secs_f64() * 1e3,
        sim.contact_census(),
        live_bytes() as f64 / 1_048_576.0
    );
    let start = Instant::now();
    sim.flush_pending_changes();
    let flush = start.elapsed();
    println!(
        "dense-he: collision-only flush {:.3} ms; census {:?}, live {:.1} MiB",
        flush.as_secs_f64() * 1e3,
        sim.contact_census(),
        live_bytes() as f64 / 1_048_576.0
    );
    let start = Instant::now();
    sim.advance(0.02, &mut updated);
    println!(
        "dense-he: advance after flush {:.3} ms; census {:?}",
        start.elapsed().as_secs_f64() * 1e3,
        sim.contact_census()
    );
    let wave_start = Instant::now();
    let mut respawned = 0;
    for (i, &position) in positions.iter().take(count.min(100)).enumerate() {
        let motion = Motion::at(position, ROTATION);
        respawned +=
            usize::from(sim.spawn_thrown_projectile(20_000 + i as u32, asset, motion, 1.0));
    }
    let spawn_wave = wave_start.elapsed();
    let start = Instant::now();
    sim.advance(0.02, &mut updated);
    println!(
        "dense-he: next wave {respawned}/{count} spawned in {:.3} ms, first step {:.3} ms; census {:?}, live {:.1} MiB",
        spawn_wave.as_secs_f64() * 1e3,
        start.elapsed().as_secs_f64() * 1e3,
        sim.contact_census(),
        live_bytes() as f64 / 1_048_576.0
    );
    for i in 0..respawned {
        sim.remove(20_000 + i as u32);
    }
    sim.advance(0.02, &mut updated);
    let memory_after_removal = process_metrics();
    if let (Some(before), Some(after_spawn), Some(after_removal)) =
        (memory_before, memory_after_steps, memory_after_removal)
    {
        println!(
            "dense-he memory: start {:.1} MiB, after steps {:.1} MiB, after removal {:.1} MiB, peak {:.1} MiB",
            before.1, after_spawn.1, after_removal.1, after_removal.2
        );
    }
    Ok(())
}

fn floor_positions(world: &PhysicsWorld, rooms: &[Vec3], filter: Filter) -> Vec<Vec3> {
    let mut floors = Vec::new();
    for offset in [0.0, 0.65, -0.65, 1.3, -1.3] {
        for side in [0.0, 0.65, -0.65, 1.3, -1.3] {
            for &[x, y, z] in rooms {
                if let Some(hit) = world.raycast(
                    [x + side, y + 1.5, z + offset],
                    [0.0, -1.0, 0.0],
                    2.5,
                    filter,
                ) {
                    floors.push([hit.point[0], hit.point[1] + 0.45, hit.point[2]]);
                }
            }
        }
    }
    assert!(floors.len() >= 500);
    floors
}

struct Scenario<'a> {
    kinds: &'a [(i32, u32)],
    floors: &'a [Vec3],
    waypoints: &'a Waypoints,
    schema: &'a sl_proto::Schema,
    templates: &'a sl_proto::Templates,
    fixed_step: f64,
}

impl Scenario<'_> {
    fn run(&self, physics: &mut PhysicsWorld, count: usize, moving: bool, burst: bool) {
        let mut sim = physics.dynamics_mut();
        let mut world = World::new();
        let mut server = MirrorServer::new(ServerConfig {
            inactive_timeout: None,
            ..Default::default()
        });
        server.on_connected(1, 0.0);
        server.set_ready(1);
        let mut searches = Searches::default();
        let mut ids = Vec::with_capacity(count);
        for (i, &position) in self.floors.iter().take(count).enumerate() {
            let (item_type, asset) = self.kinds[i % self.kinds.len()];
            let template = &self.templates.prefabs[&asset];
            let pickup = SpawnedPickup {
                item_type,
                position,
                rotation: ROTATION,
                weight: Some(1.0),
                locked: false,
                source: PickupSource::Spawnpoint("benchmark".into()),
                deferred: None,
            };
            let object =
                instantiate_pickup(self.schema, template, &pickup, i as u16 + 1, self.waypoints)
                    .unwrap();
            let id = world.spawn(&mut server, object, None, 0.0);
            searches.register(&world, id, template);
            ids.push(id);
        }
        let mut updated = Vec::with_capacity(count);
        server.flush(0.0);
        while server.poll_transmit().is_some() {}
        if let Some(sim) = sim.as_deref_mut() {
            searches.sync_bodies(sim, &world, self.waypoints);
            assert_eq!(sim.body_count(), count);
            for _ in 0..SETTLE_STEPS {
                sim.advance(self.fixed_step, &mut updated);
            }
            sim.enable_profiling();
        }
        let impulse_centers: Vec<_> = if burst {
            sim.as_ref().map_or_else(Vec::new, |sim| {
                assert_eq!(sim.active_body_count(), 0);
                ids.iter()
                    .map(|&id| sim.motion(id).unwrap().position)
                    .collect()
            })
        } else {
            Vec::new()
        };
        let before = process_metrics();
        let ticks = if burst { 160 } else { 1000 };
        let mut steps = Vec::with_capacity(ticks);
        let mut sync = Vec::with_capacity(ticks);
        let mut impulses = Vec::new();
        let mut active = 0;
        let mut checks = (Duration::ZERO, Duration::ZERO);
        let mut batched_bytes = 0;
        for tick in 0..ticks {
            let start = Instant::now();
            if let Some(sim) = sim.as_deref_mut() {
                if tick == 0 && burst {
                    // Query the same local volumes as a set of simultaneous explosions.
                    for &at in &impulse_centers {
                        sim.overlap_sphere(at, 1.2, u32::MAX, |id, _, _, _| impulses.push(id));
                    }
                    impulses.sort_unstable();
                    impulses.dedup();
                    assert_eq!(impulses.len(), count);
                    for &id in &impulses {
                        sim.apply_velocity_change(id, [0.5, 2.0, 0.25]);
                    }
                }
                if moving && tick % 8 == 0 {
                    for (&id, &position) in ids.iter().zip(self.floors) {
                        sim.teleport(id, position, ROTATION);
                        sim.apply_velocity_change(id, [0.0, 1.0, 0.0]);
                    }
                }
                sim.advance(self.fixed_step, &mut updated);
                if !updated.is_empty() {
                    let (detection, solver) = sim.last_step_costs();
                    checks.0 += detection;
                    checks.1 += solver;
                }
                active = active.max(sim.active_body_count());
            }
            steps.push(start.elapsed());
            let start = Instant::now();
            let now = (tick + 1) as f64 * self.fixed_step;
            for &(id, motion) in &updated {
                searches.sync_motion(id, motion, self.waypoints, &mut world, &mut server, now);
            }
            server.broadcast(now, |conn| world.entity_states(conn, now));
            while let Some(batch) = server.poll_transmit() {
                batched_bytes += batch.data.len();
            }
            sync.push(start.elapsed());
        }
        let label = if moving {
            "moving"
        } else if burst {
            "impulse"
        } else {
            "settled"
        };
        println!(
            "bodies {count} {label}: max active {active}, final active {}",
            sim.as_ref().map_or(0, |sim| sim.active_body_count())
        );
        let first_sample = steps[0];
        timings("physics", &mut steps);
        timings(
            "Mirror snapshot, RPC and batching (one observer)",
            &mut sync,
        );
        println!("Mirror batches {batched_bytes} bytes, including time snapshots and pings");
        if cfg!(feature = "physics-profiler") && sim.is_some() {
            println!(
                "detection {:.2} us/tick, solver {:.2} us/tick",
                checks.0.as_secs_f64() * 1e6 / ticks as f64,
                checks.1.as_secs_f64() * 1e6 / ticks as f64
            );
        }
        if burst {
            println!(
                "mass impulse first tick {:.2} us",
                first_sample.as_secs_f64() * 1e6
            );
        }
        if let Some(sim) = sim.as_ref() {
            println!("state hash {:016x}", state_fingerprint(sim, &ids, &[]));
        }
        report_process(before, &steps);
        if let Some(sim) = sim {
            for id in ids {
                sim.remove(id);
            }
        }
    }
}

fn measure_chamber(
    world: &mut PhysicsWorld,
    (item, asset): (i32, u32),
    doors: &[u32],
    step: f64,
    filter: Filter,
) {
    const CHAMBER: u32 = 9000;
    const BODY: u32 = 1;
    let start = [0.0, 3000.0, 0.0];
    assert!(world.set_body_pose(CHAMBER, start, ROTATION));
    let floor = world
        .raycast([0.0, 3010.0, 0.0], [0.0, -1.0, 0.0], 30.0, filter)
        .unwrap();
    assert_eq!(floor.owner, sl_game::collision::ELEVATOR_OWNER);
    let mut at = floor.point;
    at[1] += 0.65;
    let sim = world.dynamics_mut().unwrap();
    assert!(sim.spawn_item(
        BODY,
        asset,
        Motion::at(at, ROTATION),
        Some(1.0),
        false,
        Some((item, 0))
    ));
    let mut updates = Vec::new();
    for _ in 0..SETTLE_STEPS {
        sim.advance(step, &mut updates);
    }
    let initial = sim.motion(BODY).unwrap().position[1];
    let mut samples = Vec::with_capacity(200);
    for tick in 1..=200 {
        let begin = Instant::now();
        for &door in doors {
            world.set_group_enabled(door, tick % 100 < 50);
        }
        world.set_body_pose(
            CHAMBER,
            [0.0, start[1] + tick as f32 * 0.025, 0.0],
            ROTATION,
        );
        world.dynamics_mut().unwrap().advance(step, &mut updates);
        samples.push(begin.elapsed());
    }
    let sim = world.dynamics_mut().unwrap();
    let traveled = sim.motion(BODY).unwrap().position[1] - initial;
    assert!(
        (traveled - 5.0).abs() < 0.2,
        "lift carried the pickup {traveled} m"
    );
    // The old label said "chamber" but hashed BODY (the pickup). Include the chamber's own
    // kinematic motion as well, so the value can detect a dropped or late piston step.
    let chamber = sim
        .chamber_motion(CHAMBER)
        .expect("the elevator chamber is a kinematic body");
    println!(
        "chamber+item state hash {:016x}",
        state_fingerprint(sim, &[BODY], &[(CHAMBER, chamber)])
    );
    timings(
        "door toggles and moving elevator carrying a pickup",
        &mut samples,
    );
    sim.remove(BODY);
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
