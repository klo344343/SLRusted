//! Regression tests for the shared compute runtime.
//!
//! The tests deliberately use explicit worker counts, including more workers than a typical
//! CI host has cores. The runtime is only a scheduler here: it never owns game state.

use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use sl_worker_pool::{
    GroupBudget, GroupId, Runtime, RuntimeConfig, RuntimeHandle, ScopeError, SubmitError,
    SubmitPolicy, TaskFailure, TaskSpec,
};

fn config(workers: usize) -> RuntimeConfig {
    RuntimeConfig::default()
        .with_workers(workers)
        .with_park_timeout(Duration::from_millis(2))
}

fn spec(group: GroupId) -> TaskSpec {
    TaskSpec {
        group,
        ..TaskSpec::default()
    }
}

fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut condition: F) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        thread::sleep(Duration::from_millis(1));
    }
    condition()
}

#[derive(Default)]
struct GateState {
    open: bool,
}

struct Gate {
    state: Mutex<GateState>,
    wake: Condvar,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(GateState::default()),
            wake: Condvar::new(),
        })
    }

    fn wait(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        while !state.open {
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
    }

    fn release(&self) {
        {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state.open = true;
        }
        self.wake.notify_all();
    }
}

#[test]
fn supports_requested_worker_counts() {
    for workers in [1, 2, 4, 6, 8, 12] {
        let runtime = Runtime::new(config(workers)).expect("runtime starts");
        assert_eq!(runtime.total_workers(), workers);

        let jobs = workers * 4;
        let executed = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::with_capacity(jobs);
        for index in 0..jobs {
            let executed = executed.clone();
            handles.push(
                runtime
                    .spawn(move || {
                        executed.fetch_add(1, Ordering::SeqCst);
                        index
                    })
                    .expect("job is accepted"),
            );
        }
        for (index, handle) in handles.into_iter().enumerate() {
            assert_eq!(handle.wait().expect("job completes"), index);
        }

        assert_eq!(executed.load(Ordering::SeqCst), jobs);
        let stats = runtime.stats();
        assert_eq!(stats.workers_total, workers);
        assert_eq!(stats.tasks_submitted, jobs as u64);
        assert_eq!(stats.tasks_executed, jobs as u64);
        assert_eq!(stats.queue_depth, 0);
    }
}

#[test]
fn sequential_mode_matches_parallel_results_without_threads() {
    let parallel = Runtime::new(config(1)).expect("parallel runtime starts");
    let sequential = Runtime::sequential().expect("sequential runtime starts");
    assert_eq!(sequential.total_workers(), 0);
    assert!(sequential.is_sequential());
    assert_eq!(
        sequential.set_active_workers(0),
        Err(SubmitError::SequentialMode)
    );

    let run = |runtime: &Runtime| {
        let mut handles = Vec::new();
        for index in 0..32usize {
            handles.push(
                runtime
                    .spawn(move || index * index)
                    .expect("job is accepted"),
            );
        }
        handles
            .into_iter()
            .map(|handle| handle.wait().expect("job completes"))
            .collect::<Vec<_>>()
    };

    let expected = (0..32usize).map(|index| index * index).collect::<Vec<_>>();
    assert_eq!(run(&parallel), expected);
    assert_eq!(run(&sequential), expected);

    let stats = sequential.stats();
    assert_eq!(stats.workers_total, 0);
    assert_eq!(stats.tasks_executed, 32);
}

#[test]
fn nested_jobs_are_executed_while_the_parent_waits() {
    let runtime = Runtime::new(config(2)).expect("runtime starts");
    let parent = runtime
        .spawn(|| {
            let handle = RuntimeHandle::current().expect("job knows its runtime");
            let mut children = Vec::new();
            for index in 0..8usize {
                children.push(
                    handle
                        .spawn(move || index * 2)
                        .expect("nested job is accepted"),
                );
            }
            children
                .into_iter()
                .map(|child| child.wait().expect("nested job completes"))
                .sum::<usize>()
        })
        .expect("parent is accepted");

    assert_eq!(parent.wait().expect("parent completes"), 56);
    assert_eq!(runtime.stats().tasks_executed, 9);
}

#[test]
fn nesting_limit_is_enforced_for_grandchildren() {
    let runtime = Runtime::new(config(1).with_max_nesting(2)).expect("runtime starts");
    let parent = runtime
        .spawn(|| {
            let handle = RuntimeHandle::current().expect("job knows its runtime");
            let child = handle
                .spawn(|| {
                    let handle = RuntimeHandle::current().expect("child knows its runtime");
                    match handle.spawn(|| 7usize) {
                        Ok(grandchild) => Ok(grandchild.wait().expect("grandchild")),
                        Err(error) => Err(error),
                    }
                })
                .expect("child is accepted");
            child.wait().expect("child completes")
        })
        .expect("parent is accepted");

    assert_eq!(
        parent.wait().expect("parent completes"),
        Err(SubmitError::NestingLimit(2))
    );
    assert_eq!(runtime.stats().tasks_rejected, 1);
}

#[test]
fn scope_borrows_data_and_drains_jobs_after_caller_panic() {
    let runtime = Runtime::new(config(2)).expect("runtime starts");
    let data = [1usize, 2, 3, 4];
    let total = AtomicUsize::new(0);
    runtime
        .scope(|scope| {
            for value in &data {
                let total = &total;
                scope
                    .spawn(move || {
                        total.fetch_add(*value, Ordering::SeqCst);
                    })
                    .expect("scoped job is accepted");
            }
        })
        .expect("scope succeeds");
    assert_eq!(total.load(Ordering::SeqCst), 10);

    let failed_total = AtomicUsize::new(0);
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        runtime
            .scope(|scope| {
                for _ in 0..4 {
                    let failed_total = &failed_total;
                    scope
                        .spawn(move || {
                            failed_total.fetch_add(1, Ordering::SeqCst);
                        })
                        .expect("scoped job is accepted");
                }
                panic!("caller failed");
            })
            .expect("scope itself succeeds");
    }));
    assert!(outcome.is_err());
    assert_eq!(failed_total.load(Ordering::SeqCst), 4);

    let error = runtime
        .scope(|scope| {
            scope
                .spawn(|| panic!("scoped boom"))
                .expect("scoped job is accepted");
        })
        .expect_err("scoped panic is reported");
    assert!(
        matches!(error, ScopeError::TaskPanic(ref message) if message.contains("scoped boom")),
        "unexpected scope error: {error:?}"
    );
}

#[test]
fn work_is_stolen_across_worker_deques() {
    let runtime = Runtime::new(config(4)).expect("runtime starts");
    runtime.set_active_workers(1).expect("workers pause");

    let threads = Arc::new(Mutex::new(HashSet::new()));
    let parent = runtime
        .spawn({
            let threads = threads.clone();
            move || {
                let handle = RuntimeHandle::current().expect("job knows its runtime");
                handle.set_active_workers(4).expect("workers resume");
                let mut children = Vec::new();
                for _ in 0..24 {
                    let threads = threads.clone();
                    children.push(
                        handle
                            .spawn(move || {
                                threads
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner())
                                    .insert(thread::current().id());
                                thread::sleep(Duration::from_millis(5));
                            })
                            .expect("nested job is accepted"),
                    );
                }
                for child in children {
                    child.wait().expect("nested job completes");
                }
            }
        })
        .expect("parent is accepted");

    parent.wait().expect("parent completes");
    let stats = runtime.stats();
    assert!(stats.steals > 0, "steal counter must prove work stealing");
    let distinct = threads
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .len();
    assert!(distinct > 1, "jobs ran on {distinct} thread(s)");
}

#[test]
fn paused_workers_hold_queued_jobs_until_resumed() {
    let runtime = Runtime::new(config(2)).expect("runtime starts");
    let empty = runtime.stats();
    assert_eq!(empty.queue_depth, 0);
    assert_eq!(empty.tasks_executed, 0);

    runtime.set_active_workers(0).expect("workers pause");
    let done = Arc::new(AtomicBool::new(false));
    let job = runtime
        .spawn({
            let done = done.clone();
            move || done.store(true, Ordering::SeqCst)
        })
        .expect("job is accepted");

    thread::sleep(Duration::from_millis(20));
    assert!(!done.load(Ordering::SeqCst));
    assert_eq!(runtime.stats().active_worker_budget, 0);
    assert_eq!(runtime.stats().queue_depth, 1);

    runtime.set_active_workers(2).expect("workers resume");
    job.wait().expect("job completes");
    assert!(done.load(Ordering::SeqCst));
}

#[test]
fn reject_policy_reports_overload_without_losing_accepted_jobs() {
    let runtime = Runtime::new(
        config(1)
            .with_queue_capacity(1)
            .with_submit_policy(SubmitPolicy::Reject),
    )
    .expect("runtime starts");
    let gate = Gate::new();
    let first = runtime
        .spawn({
            let gate = gate.clone();
            move || gate.wait()
        })
        .expect("first job is accepted");
    assert!(wait_until(Duration::from_secs(2), || runtime
        .stats()
        .workers_active
        == 1));
    let second = runtime.spawn(|| 2usize).expect("second job is accepted");
    assert_eq!(runtime.stats().queue_depth, 1);

    let rejected = runtime.spawn(|| 3usize);
    assert_eq!(rejected.err(), Some(SubmitError::QueueFull));
    let stats = runtime.stats();
    assert!(stats.overloads >= 1);
    assert!(stats.tasks_rejected >= 1);

    gate.release();
    first.wait().expect("first job completes");
    assert_eq!(second.wait().expect("second job completes"), 2);
}

#[test]
fn block_policy_waits_for_queue_capacity() {
    let runtime = Runtime::new(config(1).with_queue_capacity(1)).expect("runtime starts");
    let gate = Gate::new();
    let first = runtime
        .spawn({
            let gate = gate.clone();
            move || gate.wait()
        })
        .expect("first job is accepted");
    assert!(wait_until(Duration::from_secs(2), || runtime
        .stats()
        .workers_active
        == 1));
    let second = runtime.spawn(|| 2usize).expect("second job is accepted");
    assert_eq!(runtime.stats().queue_depth, 1);

    let accepted = Arc::new(AtomicBool::new(false));
    let handle = runtime.handle();
    let blocker = thread::spawn({
        let accepted = accepted.clone();
        move || {
            let job = handle
                .spawn_with_policy(TaskSpec::default(), SubmitPolicy::Block, || 3usize)
                .expect("blocked submission is eventually accepted");
            accepted.store(true, Ordering::SeqCst);
            job.wait().expect("blocked job completes")
        }
    });

    thread::sleep(Duration::from_millis(30));
    assert!(!accepted.load(Ordering::SeqCst), "submission must wait");
    gate.release();
    assert_eq!(blocker.join().expect("blocking thread survives"), 3);
    first.wait().expect("first job completes");
    assert_eq!(second.wait().expect("second job completes"), 2);
    assert!(runtime.stats().overloads >= 1);
}

#[test]
fn run_inline_policy_uses_the_submitting_thread() {
    let caller = thread::current().id();
    let runtime = Runtime::new(config(1).with_queue_capacity(1)).expect("runtime starts");
    let gate = Gate::new();
    let first = runtime
        .spawn({
            let gate = gate.clone();
            move || gate.wait()
        })
        .expect("first job is accepted");
    assert!(wait_until(Duration::from_secs(2), || runtime
        .stats()
        .workers_active
        == 1));
    let second = runtime.spawn(|| 2usize).expect("second job is accepted");

    let inline = runtime
        .spawn_with_policy(TaskSpec::default(), SubmitPolicy::RunInline, || {
            thread::current().id()
        })
        .expect("inline job is accepted");
    assert_eq!(inline.wait().expect("inline job completes"), caller);
    assert!(runtime.stats().overloads >= 1);

    gate.release();
    first.wait().expect("first job completes");
    assert_eq!(second.wait().expect("second job completes"), 2);
}

#[test]
fn group_budget_can_be_paused_and_resumed_safely() {
    let runtime = Runtime::new(config(4)).expect("runtime starts");
    let optional = GroupId::OPTIONAL;
    runtime
        .set_group_budget(optional, GroupBudget::PAUSED)
        .expect("budget pauses");
    assert_eq!(runtime.group_budget(optional), GroupBudget::PAUSED);

    let done = Arc::new(AtomicBool::new(false));
    let optional_job = runtime
        .spawn_with(spec(optional), {
            let done = done.clone();
            move || done.store(true, Ordering::SeqCst)
        })
        .expect("optional job is accepted");
    thread::sleep(Duration::from_millis(20));
    assert!(!done.load(Ordering::SeqCst));

    let mandatory = runtime
        .spawn(|| 42usize)
        .expect("mandatory job is accepted");
    assert_eq!(mandatory.wait().expect("mandatory job completes"), 42);
    assert!(!done.load(Ordering::SeqCst));

    runtime
        .set_group_budget(optional, GroupBudget::new(2))
        .expect("budget resumes");
    optional_job.wait().expect("optional job completes");
    assert!(done.load(Ordering::SeqCst));
}

#[test]
fn max_in_flight_caps_concurrency_inside_one_group() {
    let runtime = Runtime::new(config(3)).expect("runtime starts");
    let group = GroupId::PHYSICS;
    runtime
        .set_group_budget(group, GroupBudget::with_in_flight(4, 1))
        .expect("budget caps the group");

    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let gate = Gate::new();
    let mut handles = Vec::new();
    for _ in 0..3 {
        let active = active.clone();
        let peak = peak.clone();
        let gate = gate.clone();
        handles.push(
            runtime
                .spawn_with(spec(group), move || {
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(current, Ordering::SeqCst);
                    gate.wait();
                    active.fetch_sub(1, Ordering::SeqCst);
                })
                .expect("job is accepted"),
        );
    }

    assert!(wait_until(Duration::from_secs(2), || active
        .load(Ordering::SeqCst)
        == 1));
    thread::sleep(Duration::from_millis(30));
    assert_eq!(peak.load(Ordering::SeqCst), 1);
    gate.release();
    for handle in handles {
        handle.wait().expect("job completes");
    }
}

#[test]
fn shutdown_rejects_new_submissions_and_drains_accepted_work() {
    let runtime = Runtime::new(config(3)).expect("runtime starts");
    runtime.set_active_workers(0).expect("workers pause");

    let finished = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..9 {
        let finished = finished.clone();
        handles.push(
            runtime
                .spawn(move || {
                    finished.fetch_add(1, Ordering::SeqCst);
                })
                .expect("job is accepted before shutdown"),
        );
    }

    runtime.shutdown().expect("shutdown drains the pool");
    assert_eq!(runtime.spawn(|| 1usize).err(), Some(SubmitError::Shutdown));
    assert_eq!(finished.load(Ordering::SeqCst), 9);
    for handle in handles {
        handle.wait().expect("accepted job completes");
    }
    assert_eq!(runtime.stats().tasks_executed, 9);
}

#[test]
fn panics_are_reported_without_killing_workers() {
    let runtime = Runtime::new(config(2)).expect("runtime starts");
    let bad = runtime
        .spawn(|| panic!("boom"))
        .expect("panicking job is accepted");
    let error = bad.wait().expect_err("panic is observable");
    assert!(
        matches!(error, TaskFailure::Panic(ref message) if message.contains("boom")),
        "unexpected failure: {error:?}"
    );

    let good = runtime
        .spawn(|| 7usize)
        .expect("runtime still accepts jobs");
    assert_eq!(good.wait().expect("next job completes"), 7);
    let stats = runtime.stats();
    assert_eq!(stats.tasks_failed, 1);
    assert_eq!(stats.tasks_executed, 2);
}

#[test]
fn telemetry_reports_wait_and_execution_time() {
    let runtime = Runtime::new(config(2)).expect("runtime starts");
    runtime.set_active_workers(1).expect("worker budget is set");
    let gate = Gate::new();
    let first = runtime
        .spawn({
            let gate = gate.clone();
            move || gate.wait()
        })
        .expect("first job is accepted");
    assert!(wait_until(Duration::from_secs(2), || runtime
        .stats()
        .workers_active
        == 1));
    let second = runtime.spawn(|| 2usize).expect("second job is accepted");
    let mut waiting = None;
    wait_until(Duration::from_secs(2), || {
        let sample = runtime.stats();
        if sample.workers_parked >= 1 && sample.queue_depth == 1 {
            waiting = Some(sample);
        }
        waiting.is_some()
    });
    std::thread::sleep(Duration::from_millis(2));
    let during = runtime.stats();

    gate.release();
    runtime.set_active_workers(2).expect("workers resume");
    first.wait().expect("first job completes");
    assert_eq!(second.wait().expect("second job completes"), 2);
    let finished = runtime.stats();
    // A worker can briefly wake to recheck its budget. Assert on the sample that met the wait
    // condition instead of taking a second, potentially different snapshot.
    let waiting = waiting.expect("the queued job was observed while a worker was parked");

    assert_eq!(waiting.active_worker_budget, 1);
    assert!(waiting.workers_parked >= 1);
    assert_eq!(waiting.queue_depth, 1);
    assert!(finished.worker_idle_ns_total > 0);
    assert!(finished.queue_wait_ns_total > 0);
    assert!(finished.execution_ns_total > 0);
    assert!(during.worker_occupied_ns_total > waiting.worker_occupied_ns_total);
    assert!(finished.worker_occupied_ns_total >= during.worker_occupied_ns_total);
    assert_eq!(finished.worker_occupied_ns.len(), 2);
    assert_eq!(
        finished.worker_occupied_ns_total,
        finished.worker_occupied_ns.iter().sum()
    );
    assert_eq!(
        finished.worker_execution_ns_total,
        finished.execution_ns_total
    );
    assert_eq!(finished.inline_execution_ns_total, 0);
    assert_eq!(finished.queue_depth, 0);
}

#[test]
fn scope_and_inline_wall_time_are_reported_separately() {
    let runtime = Runtime::sequential().expect("runtime starts");
    runtime
        .handle()
        .scope(|scope| {
            scope
                .spawn(|| std::thread::sleep(Duration::from_millis(1)))
                .unwrap();
        })
        .unwrap();
    let stats = runtime.stats();
    assert_eq!(stats.scope_joins, 1);
    assert!(stats.scope_join_ns_total > 0);
    assert!(stats.inline_execution_ns_total > 0);
    assert_eq!(stats.worker_execution_ns_total, 0);
    assert_eq!(stats.worker_occupied_ns_total, 0);
    assert!(stats.worker_occupied_ns.is_empty());
    assert_eq!(stats.execution_ns_total, stats.inline_execution_ns_total);
}

#[test]
fn occupied_wall_does_not_double_count_nested_work() {
    let runtime = Runtime::new(config(1)).expect("runtime starts");
    let started = Instant::now();
    runtime
        .spawn(|| {
            RuntimeHandle::current()
                .unwrap()
                .spawn(|| {
                    std::thread::sleep(Duration::from_millis(5));
                })
                .unwrap()
                .wait()
                .unwrap();
        })
        .unwrap()
        .wait()
        .unwrap();
    let elapsed = started.elapsed().as_nanos();
    let stats = runtime.stats();
    assert!(stats.worker_occupied_ns_total > 0);
    assert!(u128::from(stats.worker_occupied_ns_total) <= elapsed);
    assert_eq!(stats.worker_occupied_ns.len(), 1);
}

#[cfg(feature = "rayon-bridge")]
#[test]
fn rayon_bridge_runs_on_the_shared_pool() {
    use rayon::prelude::*;
    use sl_worker_pool::RayonBridge;

    let runtime = Runtime::new(config(4)).expect("runtime starts");
    let bridge = RayonBridge::attach(&runtime.handle(), GroupId::PHYSICS, 2)
        .expect("bridge attaches without a second thread pool");
    let sum = bridge.install(|| (0..1024usize).into_par_iter().sum::<usize>());
    assert_eq!(sum, 523_776);

    drop(bridge);
    runtime
        .shutdown()
        .expect("shutdown after the bridge is detached");
    assert!(runtime.stats().tasks_executed >= 2);
}
