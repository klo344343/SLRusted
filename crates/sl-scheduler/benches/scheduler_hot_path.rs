//! Reproducible micro-benchmark harness for the scheduler hot path.
//!
//! This harness is deliberately std-only and deterministic. Run it manually when the host is
//! quiet, for example:
//!
//! ```text
//! cargo bench -p sl-scheduler --bench scheduler_hot_path -- 2000
//! ```
//!
//! The first argument is the number of measured iterations per system count. The harness does
//! not compare against other implementations and is not run as part of the test suite.

use std::hint::black_box;
use std::time::{Duration, Instant};

use sl_scheduler::{
    AdaptiveScheduler, Completion, CpuCapacity, PolicyConfig, Priority, SchedulerInput,
    SubsystemId, TaskId, TaskKind, TaskRequest, Timestamp, WorkerSnapshot,
};

const SIZES: [usize; 6] = [10, 50, 100, 250, 500, 1000];
const SUBSYSTEM: SubsystemId = SubsystemId::new(1);

fn queue(size: usize) -> Vec<TaskRequest> {
    let mut tasks = Vec::with_capacity(size);
    for index in 0..size {
        let id = index as u64 + 1;
        let mut request = TaskRequest::new(
            TaskId::new(id),
            SUBSYSTEM,
            TaskKind::new((index % 16) as u16),
            Priority::from_rank(index % 4).expect("rank is in range"),
            index % 5 == 0,
            None,
            Timestamp::from_micros(1_000),
        );
        if index % 6 == 0 {
            request.conflict_key = Some((index % 4) as u64);
        }
        tasks.push(request);
    }
    tasks
}

fn build_engine() -> AdaptiveScheduler {
    AdaptiveScheduler::new(
        CpuCapacity::new(8, 4_000_000),
        PolicyConfig::default(),
        Timestamp::from_micros(0),
    )
    .expect("default config validates")
}

fn measure<F: FnMut()>(iterations: usize, mut operation: F) -> f64 {
    let started = Instant::now();
    for _ in 0..iterations {
        operation();
    }
    let elapsed = started.elapsed();
    elapsed.as_nanos() as f64 / iterations as f64
}

fn main() {
    let iterations = std::env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&value| value > 0)
        .unwrap_or(2_000);
    let workers = WorkerSnapshot::new(8, 0);

    println!("iterations per case: {iterations}");
    println!("systems,decision_ns,completion_ns,admitted,diagnostics");
    for size in SIZES {
        let tasks = queue(size);
        let mut engine = build_engine();
        let decision_input = SchedulerInput {
            now: Timestamp::from_micros(50_000),
            queue: &tasks,
            completions: &[],
            committed: &[],
            workers,
            tick_duration: Duration::ZERO,
            deadline_misses: 0,
            lock_wait: Duration::ZERO,
        };
        let decision_ns = measure(iterations, || {
            black_box(engine.schedule(decision_input));
        });
        let decision = engine.schedule(decision_input);
        let completions: Vec<Completion> = decision
            .admissions
            .iter()
            .map(|admission| Completion {
                id: admission.request.id,
                subsystem: admission.request.subsystem,
                kind: admission.request.kind,
                duration: Duration::from_micros(100),
                cpu_duration: Some(Duration::from_micros(80)),
                wait: Duration::ZERO,
            })
            .collect();
        let completion_input = SchedulerInput {
            now: Timestamp::from_micros(100_000),
            queue: &[],
            completions: &completions,
            committed: &[],
            workers,
            tick_duration: Duration::ZERO,
            deadline_misses: 0,
            lock_wait: Duration::ZERO,
        };
        let completion_ns = measure(iterations, || {
            black_box(engine.schedule(completion_input));
        });
        println!(
            "{size},{decision_ns:.0},{completion_ns:.0},{},{}",
            decision.admissions.len(),
            decision.diagnostics.len()
        );
    }
}
