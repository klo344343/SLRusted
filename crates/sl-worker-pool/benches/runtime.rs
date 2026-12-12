//! Minimal wall-clock harness for the shared runtime.
//!
//! This is intentionally dependency-free: it measures only `Instant` elapsed time and job
//! throughput. It does not collect CPU time, allocations, scheduler traces or client timings.
//! Run with `cargo bench -p sl-worker-pool --bench runtime --offline`.

use std::env;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use sl_worker_pool::{GroupId, Runtime, RuntimeConfig, RuntimeHandle, TaskSpec};

const JOBS: usize = 2_048;
/// Scoped batches borrow owner memory; keep the harness well below the queue capacity.
const BATCH: usize = 256;

fn report(name: &str, workers: usize, jobs: usize, completed: usize, started: Instant) {
    assert_eq!(completed, jobs, "benchmark dropped jobs");
    let elapsed = started.elapsed();
    let per_second = jobs as f64 / elapsed.as_secs_f64().max(f64::MIN_POSITIVE);
    println!(
        "{name:<18} workers={workers:>2} jobs={jobs:>5} elapsed={elapsed:>12?} jobs/s={per_second:>12.0}"
    );
}

fn config(workers: usize) -> RuntimeConfig {
    RuntimeConfig::default()
        .with_workers(workers)
        .with_queue_capacity(JOBS * 4)
        .with_park_timeout(std::time::Duration::from_millis(1))
}

fn submit_wait(workers: usize) {
    let runtime = Runtime::new(config(workers)).expect("parallel runtime starts");
    let started = Instant::now();
    let mut handles = Vec::with_capacity(JOBS);
    for index in 0..JOBS {
        handles.push(
            runtime
                .spawn(move || black_box(index.wrapping_mul(31)))
                .expect("job is accepted"),
        );
    }
    let mut completed = 0;
    for handle in handles {
        black_box(handle.wait().expect("job completes"));
        completed += 1;
    }
    report("submit_wait", workers, JOBS, completed, started);
    runtime.shutdown().expect("runtime drains");
}

fn sequential_wait() {
    let runtime = Runtime::sequential().expect("sequential runtime starts");
    let started = Instant::now();
    let mut handles = Vec::with_capacity(JOBS);
    for index in 0..JOBS {
        handles.push(
            runtime
                .spawn(move || black_box(index.wrapping_mul(31)))
                .expect("job is accepted"),
        );
    }
    let mut completed = 0;
    for handle in handles {
        black_box(handle.wait().expect("job completes"));
        completed += 1;
    }
    report("sequential_wait", 0, JOBS, completed, started);
    runtime.shutdown().expect("runtime drains");
}

fn nested_joins(workers: usize) {
    const PARENTS: usize = 256;
    let runtime = Runtime::new(config(workers)).expect("parallel runtime starts");
    let started = Instant::now();
    let spec = TaskSpec {
        group: GroupId::PHYSICS,
        ..TaskSpec::default()
    };
    let mut handles = Vec::with_capacity(PARENTS);
    for index in 0..PARENTS {
        let parent_spec = spec.clone();
        handles.push(
            runtime
                .spawn_with(parent_spec.clone(), move || {
                    let handle = RuntimeHandle::current().expect("job knows its runtime");
                    let left = handle
                        .spawn_with(parent_spec.clone(), move || black_box(index + 1))
                        .expect("left child is accepted");
                    let right = handle
                        .spawn_with(parent_spec, move || black_box(index + 2))
                        .expect("right child is accepted");
                    left.wait().expect("left child completes")
                        ^ right.wait().expect("right child completes")
                })
                .expect("parent is accepted"),
        );
    }
    let mut completed = 0;
    for handle in handles {
        black_box(handle.wait().expect("parent completes"));
        completed += 1;
    }
    report("nested_joins", workers, PARENTS, completed, started);
    runtime.shutdown().expect("runtime drains");
}

/// Measures a scope that borrows owner memory and submits a batch without per-job handles.
fn scoped_batch(workers: usize) {
    let runtime = Runtime::new(config(workers)).expect("parallel runtime starts");
    let values: Vec<u64> = (0..BATCH as u64).collect();
    let completed = AtomicUsize::new(0);
    let started = Instant::now();
    runtime
        .handle()
        .scope(|scope| {
            for value in &values {
                let completed = &completed;
                scope
                    .spawn(move || {
                        black_box(value.wrapping_mul(31));
                        completed.fetch_add(1, Ordering::Relaxed);
                    })
                    .expect("scoped job is accepted");
            }
        })
        .expect("scoped batch drains");
    let accepted = completed.load(Ordering::Relaxed);
    report("scoped_batch", workers, BATCH, accepted, started);
    assert_eq!(completed.load(Ordering::Relaxed), BATCH);
    runtime.shutdown().expect("runtime drains");
}

/// The sequential fallback uses the same scope API but executes every job inline.
fn sequential_fallback() {
    let runtime = Runtime::sequential().expect("sequential runtime starts");
    let values: Vec<u64> = (0..BATCH as u64).collect();
    let completed = AtomicUsize::new(0);
    let started = Instant::now();
    runtime
        .handle()
        .scope(|scope| {
            for value in &values {
                let completed = &completed;
                scope
                    .spawn(move || {
                        black_box(value.wrapping_mul(31));
                        completed.fetch_add(1, Ordering::Relaxed);
                    })
                    .expect("scoped job is accepted");
            }
        })
        .expect("scoped batch drains");
    let accepted = completed.load(Ordering::Relaxed);
    report("sequential_scope", 0, BATCH, accepted, started);
    assert_eq!(completed.load(Ordering::Relaxed), BATCH);
    runtime.shutdown().expect("runtime drains");
}

fn main() {
    if env::args().skip(1).any(|arg| arg == "--test") {
        return;
    }
    for workers in [1, 2, 4, 8] {
        submit_wait(workers);
    }
    sequential_wait();
    for workers in [1, 2, 4] {
        nested_joins(workers);
    }
    for workers in [1, 2, 4, 8] {
        scoped_batch(workers);
    }
    sequential_fallback();
}
