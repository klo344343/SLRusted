//! Reproducible replication audit harness.
//!
//! ```sh
//! cargo run --release -p sl-net --example replication_audit -- bench 950 40 100 0 40
//! cargo run --release -p sl-net --example replication_audit -- grid
//! cargo run --release -p sl-net --example replication_audit -- microhid
//! cargo run --release -p sl-net --example replication_audit -- latejoin 2000 40
//! ```
//!
//! `grid` covers 0/1/10/50/100% dirty, 20/40/50/100 observers and
//! 100/500/950/2000 objects. It deliberately does not compare source revisions: comparative
//! benchmarks are only valid when no other agent is building. Allocation counters are reported
//! only when the binary is built with `--features profiling` and installs `CountingAllocator`.

#[path = "common/replication_workload.rs"]
mod workload;

#[cfg(feature = "profiling")]
#[global_allocator]
static ALLOC: sl_profiling::CountingAllocator = sl_profiling::CountingAllocator;

use workload::{WARMUP, Workload};

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = ((sorted.len() - 1) as f64 * fraction).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

fn report(label: &str, samples: &mut [f64]) {
    samples.sort_by(f64::total_cmp);
    let wall: f64 = samples.iter().sum();
    println!(
        "{label} wall={:.3}ms p50={:.3}ms p95={:.3}ms p99={:.3}ms n={}",
        wall,
        percentile(samples, 0.50),
        percentile(samples, 0.95),
        percentile(samples, 0.99),
        samples.len()
    );
}

fn allocation_delta(before: sl_profiling::AllocSnapshot, after: sl_profiling::AllocSnapshot) {
    if !before.active() || !after.active() {
        println!("allocations=unavailable (build with --features profiling)");
        return;
    }
    println!(
        "allocations={} bytes_allocated={} live_bytes_delta={}",
        after.allocations - before.allocations,
        after.bytes_allocated - before.bytes_allocated,
        after.live_bytes as i64 - before.live_bytes as i64
    );
}

fn bench(objects: usize, observers: i32, dirty: usize, churn: usize, ticks: usize) {
    let mut w = Workload::new(objects, observers, 0);
    w.preflight(1.0, 2.0);
    let mut cold = Vec::new();
    let mut warm = Vec::new();
    let mut serialized = 0usize;
    let mut batch_bytes = 0usize;
    let mut cache_bytes = 0usize;
    let mut queue = (0usize, 0usize);
    let before = sl_profiling::allocation_snapshot();

    for tick in 0..ticks {
        let now = 10.0 + tick as f64 * 2.0;
        w.mark_dirty(dirty, tick);
        if churn > 0 {
            w.churn(churn, tick, now);
        }

        let start = std::time::Instant::now();
        let cold_metrics = w.collect_packed(now);
        cold.push(start.elapsed().as_secs_f64() * 1000.0);

        let start = std::time::Instant::now();
        let warm_metrics = w.collect_packed(now);
        warm.push(start.elapsed().as_secs_f64() * 1000.0);

        serialized += cold_metrics.bytes;
        debug_assert_eq!(cold_metrics.checksum, warm_metrics.checksum);
        if tick >= WARMUP {
            cache_bytes = cache_bytes.max(w.world.packed_cache_bytes());
            queue.0 = queue.0.max(w.server.transmit_queue().0);
            queue.1 = queue.1.max(w.server.transmit_queue().1);
            let (_, batcher_bytes) = w.server.batcher_buffers();
            batch_bytes = batch_bytes.max(batcher_bytes);
        }
        // Mirror releases batches on a send tick. The production driver does the same every poll.
        w.server.flush(now);
        while w.server.poll_transmit().is_some() {}
    }

    let after = sl_profiling::allocation_snapshot();
    println!("bench objects={objects} observers={observers} dirty={dirty}% churn={churn}%");
    report("cold", &mut cold);
    report("warm", &mut warm);
    println!(
        "serialized_bytes={serialized} max_packed_cache_bytes={cache_bytes} max_batcher_bytes={batch_bytes} max_transmit_queue=({}, {})",
        queue.0, queue.1
    );
    allocation_delta(before, after);
}

fn grid() {
    for objects in [100, 500, 950, 2000] {
        for observers in [20, 40, 50, 100] {
            for dirty in [0, 1, 10, 50, 100] {
                bench(objects, observers, dirty, 0, 30);
            }
        }
    }
}

fn microhid(count: usize) {
    let mut w = Workload::new(count, 2, 0);
    let before = sl_profiling::allocation_snapshot();
    for _ in 0..count {
        w.world.spawn(&mut w.server, workload_object(), None, 0.0);
    }
    let after = sl_profiling::allocation_snapshot();
    let (messages, batcher_bytes) = w.server.batcher_buffers();
    let (transmits, transmit_bytes) = w.server.transmit_queue();
    println!(
        "microhid objects={count} plan_slots={} batchers={messages} batcher_bytes={batcher_bytes} transmits={transmits} transmit_bytes={transmit_bytes} packed_cache_bytes={}",
        w.world.plan_slots(),
        w.world.packed_cache_bytes()
    );
    allocation_delta(before, after);
}

fn latejoin(objects: usize, samples: usize) {
    let mut w = Workload::new(objects, 1, 0);
    let mut times = Vec::with_capacity(samples);
    let mut batcher_bytes = 0;
    let mut wire_bytes = 0usize;
    let mut wire_checksum = 0u64;
    let mut allocations = 0u64;
    let mut allocated_bytes = 0u64;
    let mut allocation_available = true;
    for sample in 0..samples {
        let now = sample as f64 + 10.0;
        w.server.on_connected(2, now);
        let before = sl_profiling::allocation_snapshot();
        let start = std::time::Instant::now();
        let player = w.world.add_player(&mut w.server, 2, workload_object(), now);
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        let after = sl_profiling::allocation_snapshot();
        allocation_available &= before.active() && after.active();
        allocations += after.allocations - before.allocations;
        allocated_bytes += after.bytes_allocated - before.bytes_allocated;
        assert!(player.is_some());
        batcher_bytes = batcher_bytes.max(w.server.batcher_buffers().1);
        w.server.flush(now);
        while let Some(transmit) = w.server.poll_transmit() {
            wire_bytes += transmit.data.len();
            for byte in transmit.data {
                wire_checksum = wire_checksum.wrapping_mul(31).wrapping_add(byte as u64);
            }
        }
        w.world.on_disconnected(&mut w.server, 2, now);
        w.server.on_disconnected(2);
        w.server.flush(now + 0.1);
        while w.server.poll_transmit().is_some() {}
    }
    println!(
        "latejoin objects={objects} samples={samples} max_batcher_bytes={batcher_bytes} wire_bytes={wire_bytes} checksum={wire_checksum:016x}"
    );
    report("latejoin", &mut times);
    if allocation_available {
        println!("allocations={allocations} bytes_allocated={allocated_bytes}");
    } else {
        println!("allocations=unavailable (build with --features profiling)");
    }
}

fn workload_object() -> sl_net::world::NetObject {
    use mirror_proto::component::{ComponentState, SyncVars};
    use sl_net::world::NetObject;
    let state = ComponentState::new(SyncVars::new(vec![1], vec![vec![0; 8]]), 0);
    NetObject::new(0, 7, vec![Box::new(state)])
}

fn main() {
    sl_profiling::mark_counting_allocator_installed();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("grid") => grid(),
        Some("microhid") => {
            for count in [10, 50, 100, 200] {
                microhid(count);
            }
        }
        Some("latejoin") => {
            assert_eq!(args.len(), 3, "latejoin <objects> <samples>");
            latejoin(
                args[1].parse().expect("objects"),
                args[2].parse().expect("samples"),
            );
        }
        Some("bench") => {
            assert_eq!(
                args.len(),
                6,
                "bench <objects> <observers> <dirty%> <churn%> <ticks>"
            );
            bench(
                args[1].parse().expect("objects"),
                args[2].parse().expect("observers"),
                args[3].parse().expect("dirty percent"),
                args[4].parse().expect("churn percent"),
                args[5].parse().expect("ticks"),
            );
        }
        _ => {
            bench(950, 40, 100, 0, 40);
            bench(950, 20, 10, 0, 40);
        }
    }
}
