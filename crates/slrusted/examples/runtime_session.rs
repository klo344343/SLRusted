//! Use the existing synthetic session harness with the live owner-controlled preparation runtime.
//! Set SLRUSTED_BENCH_WORKERS to a nonzero worker limit, or omit it for the sequential control.
//! Set SLRUSTED_BENCH_MODE=auto to exercise the measured-cost policy with workers.

#[allow(dead_code)]
#[path = "../../sl-game/examples/session_bench.rs"]
mod session_bench;
#[allow(dead_code)]
#[path = "../src/tick_runtime.rs"]
mod tick_runtime;

use sl_config::{RuntimeMode, RuntimeSettings};
use sl_dependencies::OwnerToken;
use sl_game::session::GameplayPreparation;

pub(crate) fn log(message: String) {
    println!("{message}");
}

pub(crate) fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(feature = "profiling")]
    let _profile = sl_profiling::ReportGuard::new(
        std::env::var_os("SLRUSTED_PROFILE_OUT").map(std::path::PathBuf::from),
        "runtime-session",
    );
    let args = session_bench::Args::parse()?;
    let workers = std::env::var("SLRUSTED_BENCH_WORKERS")
        .ok()
        .map(|n| n.parse::<usize>())
        .transpose()?
        .unwrap_or(0);
    if workers > sl_worker_pool::MAX_WORKERS {
        return Err("worker limit exceeds the runtime maximum".into());
    }
    let rapier_workers = std::env::var("SLRUSTED_BENCH_RAPIER_WORKERS")
        .ok()
        .map(|n| n.parse::<usize>())
        .transpose()?
        .unwrap_or(0);
    let mode = if workers == 0 {
        RuntimeMode::Sequential
    } else {
        match std::env::var("SLRUSTED_BENCH_MODE").as_deref() {
            Ok("auto") => RuntimeMode::Auto,
            Ok("hybrid") => RuntimeMode::BoundedHybrid,
            _ => RuntimeMode::Fixed,
        }
    };
    let settings = RuntimeSettings {
        mode,
        workers,
        rapier_workers,
        phase_aware_cpu: std::env::var("SLRUSTED_BENCH_PHASE_AWARE_CPU").as_deref() == Ok("1"),
        positions_min_entries: 4096,
        hitboxes_min_players: 64,
        physics_min_queries: sl_physics::query_batch::DEFAULT_PARALLEL_THRESHOLD,
        motor_min_players: std::env::var("SLRUSTED_BENCH_MOTOR_MIN_PLAYERS")
            .ok()
            .map(|n| n.parse::<usize>())
            .transpose()?
            .unwrap_or(0),
        ..RuntimeSettings::default()
    };
    let capacity = sl_scheduler::CpuCapacity::detect_with_limitations();
    let (physics, reserved) = tick_runtime::start_rapier(settings, capacity.capacity)?;
    let mut runtime =
        tick_runtime::TickRuntime::start(settings, args.tickrate, reserved, capacity, Vec::new)?;
    if let Some(runtime) = &mut runtime {
        runtime.set_compute_phase(
            physics
                .as_ref()
                .and_then(|executor| executor.compute_phase())
                .cloned(),
        );
    }
    let owner = OwnerToken::new();
    let mut preparation = runtime
        .as_mut()
        .and_then(|runtime| runtime.query_executor(&owner));
    session_bench::run(
        args,
        preparation
            .as_mut()
            .map(|worker| worker as &mut dyn GameplayPreparation),
        physics.as_ref(),
    )?;
    if let Some(runtime) = runtime {
        println!("{}", runtime.report());
    }
    Ok(())
}
