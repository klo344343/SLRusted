//! Reproducible micro-harness for the resource primitives.
//!
//! It is an example, not a worker pool: it measures only the owner-thread
//! overhead of lifecycle recording, epoch validation and work hand-off. Run
//! with `cargo run -p sl-game --example resource_bench --release -- 200000`.
//! No gameplay state, network protocol or production path is involved.

use std::hint::black_box;
use std::time::Instant;

use sl_game::resources::{BoundedWorkQueue, LifecycleEvent, ResourceLifecycle, WorkEpoch};

fn main() {
    let iterations: u64 = std::env::args()
        .nth(1)
        .and_then(|arg| arg.parse().ok())
        .unwrap_or(200_000);

    let mut lifecycle = ResourceLifecycle::default();
    let started = Instant::now();
    for _ in 0..iterations {
        black_box(lifecycle.record(LifecycleEvent::RoleChanged));
    }
    println!(
        "lifecycle.record: {:>9.1} ns/op ({} records, generation {})",
        started.elapsed().as_nanos() as f64 / iterations as f64,
        lifecycle.history().len(),
        lifecycle.generation()
    );

    let epoch = WorkEpoch {
        world_id: 1,
        generation: 2,
        plan_revision: 3,
        player_epoch: 4,
        object_epoch: 5,
        input_epoch: 6,
    };
    let started = Instant::now();
    let mut matches = 0_u64;
    for _ in 0..iterations {
        if black_box(epoch).matches(black_box(epoch)) {
            matches += 1;
        }
    }
    println!(
        "epoch.matches:    {:>9.1} ns/op ({} accepted)",
        started.elapsed().as_nanos() as f64 / iterations as f64,
        matches
    );

    let mut queue = BoundedWorkQueue::with_limits(64, 1024);
    let started = Instant::now();
    for index in 0..iterations {
        let _ = black_box(&mut queue).push(black_box(epoch), 8, index);
        if queue.len() == queue.capacity() {
            let _ = queue.drain_in_order().count();
        }
    }
    let elapsed = started.elapsed();
    println!(
        "queue push/drain: {:>9.1} ns/op ({} left, {} bytes)",
        elapsed.as_nanos() as f64 / iterations as f64,
        queue.len(),
        queue.bytes()
    );
}
