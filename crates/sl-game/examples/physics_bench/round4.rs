//! Round 4 A/B harness: sequential vs parallel Rapier on item swarms.
//!
//! One scenario per process run so measurements stay isolated:
//!
//! ```text
//! physics_bench round4 --n 500 --layout grid|cluster|dense --steps 200
//!                       --asset he|pickup --waves 1 --settle 5
//! ```
//!
//! It reports per-step wall percentiles, the mean Rapier stage breakdown, the island counts,
//! a state fingerprint (for sequential/parallel equivalence), live bytes and resident memory
//! before spawning, after the measured steps and after the bodies are removed and the graph is
//! released. `--waves K` repeats spawn/measure/remove cycles to check that memory recovers.

use std::time::{Duration, Instant};

use sl_physics::PhysicsWorld;
use sl_physics::dynamics::Motion;
use sl_physics::math::Vec3;

use super::{ROTATION, arg_value, live_bytes, process_metrics, state_fingerprint};

/// One layout of `n` bodies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Layout {
    /// A 1 m grid on the extracted floor spots; no initial overlaps.
    Grid,
    /// Eight tight clumps; grenade-on-grenade contact inside a clump.
    Cluster,
    /// Every body at one point: the pathological broad-phase case.
    Dense,
}

impl Layout {
    fn parse(text: &str) -> Result<Self, String> {
        match text {
            "grid" => Ok(Self::Grid),
            "cluster" => Ok(Self::Cluster),
            "dense" => Ok(Self::Dense),
            other => Err(format!(
                "unknown layout {other:?}; expected grid, cluster or dense"
            )),
        }
    }
}

pub struct Config {
    pub count: usize,
    pub layout: Layout,
    pub steps: usize,
    pub settle: usize,
    pub asset: u32,
    /// `Some((item, attachment code))` spawns through an item-variant prototype; plain assets
    /// such as the HE projectile use `None`.
    pub variant: Option<(i32, u32)>,
    pub waves: usize,
    /// Every `kick` measured steps, push all bodies with `kick_strength` upward: realistic
    /// ongoing disturbance (explosions, throws) that keeps the population awake for the whole
    /// window. Zero disables it.
    pub kick: usize,
    pub kick_strength: f32,
}

fn parse(args: &[String], resolved: (u32, i32, u32)) -> Result<Config, Box<dyn std::error::Error>> {
    let count: usize = arg_value(args, "--n")?.unwrap_or("200").parse()?;
    let layout = Layout::parse(arg_value(args, "--layout")?.unwrap_or("grid"))?;
    let steps: usize = arg_value(args, "--steps")?.unwrap_or("200").parse()?;
    let settle: usize = arg_value(args, "--settle")?.unwrap_or("5").parse()?;
    let waves: usize = arg_value(args, "--waves")?.unwrap_or("1").parse()?;
    let kick: usize = arg_value(args, "--kick")?.unwrap_or("0").parse()?;
    let kick_strength: f32 = arg_value(args, "--kick-strength")?
        .unwrap_or("1.5")
        .parse()?;
    // `he` is the three-collider HE projectile; `pickup` an ordinary item prototype.
    let (asset, variant) = match arg_value(args, "--asset")?.unwrap_or("pickup") {
        "he" => (resolved.0, None),
        "pickup" => (resolved.2, Some((resolved.1, 0))),
        text => (text.parse()?, None),
    };
    if steps == 0 || waves == 0 {
        return Err("--steps and --waves must be positive".into());
    }
    Ok(Config {
        count,
        layout,
        steps,
        settle,
        asset,
        variant,
        waves,
        kick,
        kick_strength,
    })
}

fn percentile(sorted: &[Duration], percent: usize) -> Duration {
    sorted[(sorted.len() * percent).div_ceil(100) - 1]
}

fn spread(base: Vec3, layout: Layout, index: usize, count: usize, spread: f32) -> Vec3 {
    match layout {
        Layout::Dense => base,
        Layout::Grid => {
            let side = (count as f64).sqrt().ceil() as usize;
            let row = index / side;
            let column = index % side;
            let centered = (side as f32 - 1.0) * 0.5;
            [
                base[0] + (column as f32 - centered) * spread,
                base[1],
                base[2] + (row as f32 - centered) * spread,
            ]
        }
        Layout::Cluster => {
            // Eight clumps of ~8 bodies each, 0.25 m apart inside a clump: the bodies touch on
            // spawn and generate real grenade-on-grenade manifolds without the O(n^2) pile.
            let clumps = 8usize;
            let clump = index % clumps;
            let slot = index / clumps;
            let angle = clump as f32 * std::f32::consts::TAU / clumps as f32;
            let radius = 2.0 + (clump / 4) as f32 * 1.5;
            let ring = 0.25 * (slot as f32).sqrt();
            let theta = slot as f32 * 2.399_963;
            [
                base[0] + angle.cos() * radius + ring * theta.cos(),
                base[1] + 0.05 * (slot % 4) as f32,
                base[2] + angle.sin() * radius + ring * theta.sin(),
            ]
        }
    }
}

pub fn run(
    world: &mut PhysicsWorld,
    floors: &[Vec3],
    args: &[String],
    resolved: (u32, i32, u32),
) -> Result<(), Box<dyn std::error::Error>> {
    let config = parse(args, resolved)?;
    let asset = config.asset;
    let he = resolved.0;
    let pickup = resolved.2;
    println!(
        "round4: n {}, layout {:?}, steps {}, settle {}, waves {}, asset {} (he {}, pickup {}), kick {} x {}",
        config.count,
        config.layout,
        config.steps,
        config.settle,
        config.waves,
        asset,
        he,
        pickup,
        config.kick,
        config.kick_strength
    );
    let Some(sim) = world.dynamics_mut() else {
        return Err("round4 requires a Rapier world".into());
    };
    sim.enable_profiling();
    println!("round4: physics execution {:?}", sim.physics_mode());
    let base = floors[0];
    // Grid spacing between neighbouring bodies, in metres.
    let spacing = 1.0;
    let mut updated = Vec::new();
    let mut fingerprint = 0u64;
    for wave in 0..config.waves {
        let ids: Vec<u32> = (0..config.count)
            .map(|i| (wave as u32) * 1_000_000 + 10_000 + i as u32)
            .collect();
        let before = process_metrics();
        let live_before = live_bytes();
        let spawn_start = Instant::now();
        let mut spawned = 0usize;
        for (index, &id) in ids.iter().enumerate() {
            let position = spread(base, config.layout, index, config.count, spacing);
            let motion = Motion::at(position, ROTATION);
            if sim.spawn_item(id, asset, motion, Some(1.0), false, config.variant) {
                spawned += 1;
            }
        }
        let spawn = spawn_start.elapsed();
        let census = sim.contact_census();
        println!(
            "round4 wave {wave}: spawned {spawned}/{} in {:.3} ms, census {:?}, live {:.1} MiB",
            config.count,
            spawn.as_secs_f64() * 1e3,
            census,
            live_bytes() as f64 / 1_048_576.0
        );
        for _ in 0..config.settle {
            sim.advance(0.02, &mut updated);
        }
        let settle_profile = sim.step_profile();
        let (islands, largest) = sim.awake_island_shape();
        println!(
            "round4 wave {wave}: after settle, islands {islands} largest {largest}, active {}, census {:?}, last step collision {:.3} ms (broad {:.3}, narrow {:.3}), solver {:.3} ms, island {:.3}+{:.3} ms",
            sim.active_body_count(),
            sim.contact_census(),
            settle_profile.collision.as_secs_f64() * 1e3,
            settle_profile.broad_phase.as_secs_f64() * 1e3,
            settle_profile.narrow_phase.as_secs_f64() * 1e3,
            settle_profile.solver.as_secs_f64() * 1e3,
            settle_profile.island_construction.as_secs_f64() * 1e3,
            settle_profile.island_constraints.as_secs_f64() * 1e3,
        );
        let mut walls = Vec::with_capacity(config.steps);
        let mut collision = Duration::ZERO;
        let mut broad = Duration::ZERO;
        let mut narrow = Duration::ZERO;
        let mut final_broad = Duration::ZERO;
        let mut solver = Duration::ZERO;
        let mut island = Duration::ZERO;
        let mut update = Duration::ZERO;
        let mut user_changes = Duration::ZERO;
        let mut prescan = Duration::ZERO;
        let mut rapier_step = Duration::ZERO;
        let mut postscan = Duration::ZERO;
        let mut active_sum = 0usize;
        let mut pairs = 0usize;
        for step in 0..config.steps {
            if config.kick != 0 && step % config.kick == 0 {
                for &id in &ids {
                    sim.apply_impulse(id, [0.0, config.kick_strength, 0.0]);
                }
            }
            let start = Instant::now();
            sim.advance(0.02, &mut updated);
            walls.push(start.elapsed());
            let profile = sim.step_profile();
            collision += profile.collision;
            broad += profile.broad_phase;
            narrow += profile.narrow_phase;
            final_broad += profile.final_broad_phase;
            solver += profile.solver;
            island += profile.island_construction + profile.island_constraints;
            update += profile.update;
            user_changes += profile.user_changes;
            let phases = sim.advance_phases();
            prescan += phases.prescan;
            rapier_step += phases.step;
            postscan += phases.postscan;
            active_sum += sim.active_body_count();
            pairs = profile.contact_pairs;
        }
        let steps = walls.len() as f64;
        let mean = walls.iter().sum::<Duration>().as_secs_f64() * 1e6 / steps;
        walls.sort_unstable();
        println!(
            "round4 wave {wave}: step mean {:.1} us, p50 {:.1}, p95 {:.1}, p99 {:.1}, max {:.1}; mean stages collision {:.1} (broad {:.1}, final broad {:.1}, narrow {:.1}), solver {:.1}, islands {:.1}, update {:.1}, user {:.1} us; avg active {}, contact pairs {}, spawn {:.1} ms",
            mean,
            percentile(&walls, 50).as_secs_f64() * 1e6,
            percentile(&walls, 95).as_secs_f64() * 1e6,
            percentile(&walls, 99).as_secs_f64() * 1e6,
            walls[walls.len() - 1].as_secs_f64() * 1e6,
            collision.as_secs_f64() * 1e6 / steps,
            broad.as_secs_f64() * 1e6 / steps,
            final_broad.as_secs_f64() * 1e6 / steps,
            narrow.as_secs_f64() * 1e6 / steps,
            solver.as_secs_f64() * 1e6 / steps,
            island.as_secs_f64() * 1e6 / steps,
            update.as_secs_f64() * 1e6 / steps,
            user_changes.as_secs_f64() * 1e6 / steps,
            active_sum / steps.max(1.0) as usize,
            pairs,
            spawn.as_secs_f64() * 1e3,
        );
        println!(
            "round4 wave {wave}: advance split per step prescan {:.1} us, rapier step {:.1} us, postscan {:.1} us (sum {:.1} of mean {:.1})",
            prescan.as_secs_f64() * 1e6 / steps,
            rapier_step.as_secs_f64() * 1e6 / steps,
            postscan.as_secs_f64() * 1e6 / steps,
            (prescan + rapier_step + postscan).as_secs_f64() * 1e6 / steps,
            mean,
        );
        fingerprint = state_fingerprint(sim, &ids, &[]);
        println!("round4 wave {wave}: fingerprint {fingerprint:016x}");
        // Removal path: drop every body, then let one update release the contact graph.
        let remove_start = Instant::now();
        for &id in &ids {
            sim.remove(id);
        }
        let removed = remove_start.elapsed();
        let census_after_remove = sim.contact_census();
        let start = Instant::now();
        sim.advance(0.02, &mut updated);
        let release = start.elapsed();
        let census_after = sim.contact_census();
        println!(
            "round4 wave {wave}: removed in {:.3} ms, census {:?} -> {:?}; release advance {:.3} ms; live {:.1} MiB",
            removed.as_secs_f64() * 1e3,
            census_after_remove,
            census_after,
            release.as_secs_f64() * 1e3,
            live_bytes() as f64 / 1_048_576.0,
        );
        if let (Some(before), Some(after)) = (before, process_metrics()) {
            println!(
                "round4 wave {wave} memory: resident {:.1} -> {:.1} MiB (+{:.1}), peak {:.1} MiB; rust live {:.1} -> {:.1} MiB",
                before.1,
                after.1,
                after.1 - before.1,
                after.2,
                live_before as f64 / 1_048_576.0,
                live_bytes() as f64 / 1_048_576.0,
            );
        }
    }
    println!(
        "round4: final census {:?}, live {:.1} MiB, last fingerprint {fingerprint:016x}",
        sim.contact_census(),
        live_bytes() as f64 / 1_048_576.0
    );
    Ok(())
}
