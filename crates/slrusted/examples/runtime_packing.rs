//! Measures the production EntityState adapter with the existing synthetic replication workload.
//! Run in release with
//! `runtime_packing <workers> [objects] [observers] [min-bytes] [max-bytes] [payload-bytes]`.
//! Zero workers uses the sequential path. `payload-bytes` sets the size of the changed SyncVar
//! written on every tick (default 1024, the Round 3.5 value); a small payload such as 32 is a
//! more realistic delta and shifts the balance from memory bandwidth to per-object CPU.

#[allow(dead_code)]
#[path = "../src/tick_runtime.rs"]
mod tick_runtime;
#[path = "../../sl-net/examples/common/replication_workload.rs"]
mod workload;

use std::time::Instant;

use sl_config::{RuntimeMode, RuntimeSettings};
use sl_net::world::EntityStateExecutor;

const TICKRATE: u32 = 60;

fn log(message: String) {
    println!("{message}");
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let workers: usize = args.next().as_deref().unwrap_or("0").parse()?;
    let objects: usize = args.next().as_deref().unwrap_or("128").parse()?;
    let observers = args.next().as_deref().unwrap_or("1").parse()?;
    let defaults = RuntimeSettings::default();
    let packing_min_bytes = args.next().map(|arg| arg.parse()).transpose()?.unwrap_or(0);
    let packing_max_bytes = args
        .next()
        .map(|arg| arg.parse())
        .transpose()?
        .unwrap_or(4 * 1024 * 1024);
    let payload_bytes = args
        .next()
        .map(|arg| arg.parse())
        .transpose()?
        .unwrap_or(1024);
    if packing_min_bytes > packing_max_bytes || packing_max_bytes > 4 * 1024 * 1024 {
        return Err("packing bounds must be ordered and at most 4 MiB".into());
    }
    let mut runtime = tick_runtime::TickRuntime::start(
        RuntimeSettings {
            mode: if workers == 0 {
                RuntimeMode::Sequential
            } else {
                RuntimeMode::Fixed
            },
            workers,
            packing_min_bytes,
            packing_max_bytes,
            ..defaults
        },
        TICKRATE,
        0,
        sl_scheduler::CpuCapacity::detect_with_limitations(),
        Vec::new,
    )?;
    let mut world = workload::Workload::new(objects, observers, 0);
    world.preflight(1.0, 2.0);
    let mut samples = Vec::with_capacity(workload::TICKS);
    let mut totals = workload::Metrics {
        messages: 0,
        bytes: 0,
        checksum: 0,
        batches: 0,
        wire_bytes: 0,
    };
    for tick in 0..workload::WARMUP + workload::TICKS {
        let dirty = world.mark_dirty_with_size(100, tick, payload_bytes);
        let start = Instant::now();
        let stats = world.collect_broadcast_with(
            3.0 + tick as f64,
            runtime
                .as_mut()
                .map(|runtime| runtime as &mut dyn EntityStateExecutor),
        );
        let elapsed = start.elapsed();
        assert_eq!(stats.messages, dirty * observers as usize);
        if let Some(runtime) = &mut runtime {
            runtime.observe_frame(elapsed, TICKRATE);
        }
        if tick >= workload::WARMUP {
            samples.push(elapsed.as_nanos());
            totals.messages += stats.messages;
            totals.bytes += stats.bytes;
            totals.checksum = totals.checksum.wrapping_add(stats.checksum);
            totals.batches += stats.batches;
            totals.wire_bytes += stats.wire_bytes;
        }
    }
    workload::report_packed(
        objects,
        observers,
        100,
        &format!("workers={workers}"),
        &mut samples,
        &totals,
    );
    if let Some(runtime) = runtime {
        println!("{}", runtime.report());
    }
    Ok(())
}
