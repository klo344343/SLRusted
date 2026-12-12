//! Same fixed workload as `profiling_overhead`, but with the counting allocator.
//!
//! This variant exists solely to measure the cost of the allocation counters. It
//! is not a managed/native allocation census and is never installed by the server.

mod common;

use sl_profiling::{allocation_snapshot, collector, mark_counting_allocator_installed};
use std::env;

#[global_allocator]
static ALLOC: sl_profiling::CountingAllocator = sl_profiling::CountingAllocator;

fn main() {
    mark_counting_allocator_installed();
    let iterations = env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(20_000);
    let collecting = env::var_os("SLRUSTED_PROFILE_COLLECT").is_some();
    let _session =
        collecting.then(|| collector::start_collection(collector::configured_sample_limit()));

    common::run(iterations);

    if collecting {
        eprintln!(
            "limit={} dropped={}",
            collector::sample_limit(),
            collector::dropped_samples()
        );
    }
    let snapshot = allocation_snapshot();
    eprintln!(
        "allocator=installed allocations={} bytes_allocated={} copy_operations={}",
        snapshot.allocations, snapshot.bytes_allocated, snapshot.copy_operations
    );
}
