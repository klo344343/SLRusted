//! Deep audit regressions for the shared compute runtime.
//!
//! Every test has a watchdog: a real deadlock aborts the test binary instead of hanging the
//! worker pool audit forever. The deterministic generator keeps the stress cases reproducible.

use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use sl_worker_pool::{
    GroupBudget, GroupId, Runtime, RuntimeConfig, RuntimeHandle, SubmitError, SubmitPolicy,
    TaskFailure, TaskSpec,
};

fn config(workers: usize) -> RuntimeConfig {
    RuntimeConfig::default()
        .with_workers(workers)
        .with_park_timeout(Duration::from_millis(1))
}

fn spec(group: GroupId) -> TaskSpec {
    TaskSpec {
        group,
        ..TaskSpec::default()
    }
}

struct Watchdog {
    cancel: Arc<AtomicBool>,
}

impl Watchdog {
    fn new(name: &'static str, limit: Duration) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let watchdog_cancel = Arc::clone(&cancel);
        thread::spawn(move || {
            let deadline = Instant::now() + limit;
            while Instant::now() < deadline && !watchdog_cancel.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(10));
            }
            if !watchdog_cancel.load(Ordering::Acquire) {
                eprintln!("watchdog timeout in {name}");
                std::process::abort();
            }
        });
        Self { cancel }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

fn wait_until<F: Fn() -> bool>(timeout: Duration, condition: F) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        thread::sleep(Duration::from_millis(1));
    }
    condition()
}

fn assert_wait_until(name: &str, timeout: Duration, condition: impl Fn() -> bool) {
    assert!(
        wait_until(timeout, condition),
        "timed out waiting for {name}"
    );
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

struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9e37_79b9_7f4a_7c15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 32
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }
}

fn deterministic_value(seed: u64, index: u64, depth: u64) -> u64 {
    let mut value = seed
        ^ index.wrapping_mul(0xbf58_476d_1ce4_e5b9)
        ^ depth.wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^= value >> 29;
    value = value.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    value ^= value >> 31;
    value % 10_000 + 1
}

fn run_nested(handle: &RuntimeHandle, spec: TaskSpec, index: u64, depth: u64, seed: u64) -> u64 {
    let mut sum = deterministic_value(seed, index, depth);
    if depth == 0 {
        return sum;
    }
    let children = 1 + (index % 2) as usize;
    let mut pending = Vec::with_capacity(children);
    for offset in 0..children {
        let child_handle = handle.clone();
        let child_spec = spec.clone();
        let child_index = index.wrapping_mul(4).wrapping_add(offset as u64 + 1);
        match handle.spawn_with(child_spec.clone(), move || {
            run_nested(&child_handle, child_spec, child_index, depth - 1, seed)
        }) {
            Ok(job) => pending.push(job),
            // Small queues and budget churn are part of the property: a skipped child simply
            // contributes nothing, but the parent must still finish.
            Err(SubmitError::QueueFull | SubmitError::ByteBudget | SubmitError::Shutdown) => {}
            Err(error) => panic!("unexpected nested property error: {error:?}"),
        }
    }
    for child in pending {
        sum = sum.wrapping_add(child.wait().expect("nested property job completes"));
    }
    sum
}

#[test]
fn nested_joins_complete_for_all_worker_counts() {
    let _watchdog = Watchdog::new(
        "nested_joins_complete_for_all_worker_counts",
        Duration::from_secs(30),
    );
    for workers in [1, 2, 4, 6, 8, 12] {
        let runtime = Runtime::new(config(workers)).expect("runtime starts");
        let parent = runtime
            .spawn(move || {
                let handle = RuntimeHandle::current().expect("nested job knows its runtime");
                let mut children = Vec::new();
                for index in 0..workers {
                    children.push(
                        handle
                            .spawn(move || index + 1)
                            .expect("nested job is accepted"),
                    );
                }
                children
                    .into_iter()
                    .map(|child| child.wait().expect("nested job completes"))
                    .sum::<usize>()
            })
            .expect("parent is accepted");

        assert_eq!(
            parent.wait().expect("parent completes"),
            workers * (workers + 1) / 2
        );
        assert_eq!(runtime.stats().tasks_executed, workers as u64 + 1);
        runtime.shutdown().expect("runtime shuts down");
    }
}

#[test]
fn every_worker_can_join_its_own_child() {
    let _watchdog = Watchdog::new(
        "every_worker_can_join_its_own_child",
        Duration::from_secs(30),
    );
    for workers in [2, 4, 8] {
        let runtime = Runtime::new(config(workers)).expect("runtime starts");
        let gate = Gate::new();
        let completed = Arc::new(AtomicUsize::new(0));
        let mut parents = Vec::new();
        for _ in 0..workers {
            let gate = Arc::clone(&gate);
            let completed = Arc::clone(&completed);
            parents.push(
                runtime
                    .spawn(move || {
                        gate.wait();
                        let handle = RuntimeHandle::current().expect("job knows its runtime");
                        let child = handle
                            .spawn(move || {
                                completed.fetch_add(1, Ordering::SeqCst);
                                7usize
                            })
                            .expect("child is accepted");
                        child.wait().expect("child completes")
                    })
                    .expect("parent is accepted"),
            );
        }

        assert_wait_until(
            "all workers to occupy their jobs",
            Duration::from_secs(2),
            || runtime.stats().workers_active == workers,
        );
        gate.release();
        for parent in parents {
            assert_eq!(parent.wait().expect("parent completes"), 7);
        }
        assert_eq!(completed.load(Ordering::SeqCst), workers);
        runtime.shutdown().expect("runtime shuts down");
    }
}

#[test]
fn child_runs_inside_one_slot_group_while_parent_waits() {
    let _watchdog = Watchdog::new(
        "child_runs_inside_one_slot_group_while_parent_waits",
        Duration::from_secs(30),
    );
    let runtime = Runtime::new(config(2)).expect("runtime starts");
    let group = GroupId::PHYSICS;
    runtime
        .set_group_budget(group, GroupBudget::with_in_flight(2, 1))
        .expect("one-slot group budget is set");

    let parent = runtime
        .spawn_with(spec(group), move || {
            let handle = RuntimeHandle::current().expect("job knows its runtime");
            let child = handle
                .spawn_with(spec(group), || {
                    let handle = RuntimeHandle::current().expect("child knows its runtime");
                    assert_eq!(handle.stats().tasks_in_flight, 2);
                    11usize
                })
                .expect("child is accepted despite the parent's permit");
            child.wait().expect("child completes")
        })
        .expect("parent is accepted");

    assert_eq!(parent.wait().expect("parent completes"), 11);
    runtime.shutdown().expect("runtime shuts down");
}

#[test]
fn self_wait_and_self_dependency_are_reported_explicitly() {
    let _watchdog = Watchdog::new(
        "self_wait_and_self_dependency_are_reported_explicitly",
        Duration::from_secs(30),
    );
    let runtime = Runtime::new(config(2)).expect("runtime starts");
    type Observed = Result<usize, TaskFailure>;
    type HandleSlot = Arc<Mutex<Option<sl_worker_pool::JoinHandle<usize>>>>;
    type ResultSlot = Arc<Mutex<Option<Observed>>>;
    let slot: HandleSlot = Arc::new(Mutex::new(None));
    let result: ResultSlot = Arc::new(Mutex::new(None));
    let (ready_lock, ready_wake) = (Arc::new(Mutex::new(false)), Arc::new(Condvar::new()));

    let job = {
        let slot = Arc::clone(&slot);
        let result = Arc::clone(&result);
        let ready_lock = Arc::clone(&ready_lock);
        let ready_wake = Arc::clone(&ready_wake);
        runtime
            .spawn(move || {
                {
                    let mut ready = ready_lock.lock().unwrap_or_else(|error| error.into_inner());
                    while !*ready {
                        ready = ready_wake
                            .wait(ready)
                            .unwrap_or_else(|error| error.into_inner());
                    }
                }
                let handle = slot
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take()
                    .expect("own handle is published");
                let own_id = handle.task_id();
                let runtime = RuntimeHandle::current().expect("job knows its runtime");
                let cyclic = TaskSpec {
                    depends_on: vec![own_id],
                    ..TaskSpec::default()
                };
                assert_eq!(
                    runtime.spawn_with(cyclic, || 0usize).err(),
                    Some(SubmitError::CyclicDependency(own_id))
                );
                let outcome = handle.wait();
                *result.lock().unwrap_or_else(|error| error.into_inner()) = Some(outcome.clone());
                outcome.unwrap_or(0)
            })
            .expect("self-waiting job is accepted")
    };
    let own_id = job.task_id();
    *slot.lock().unwrap_or_else(|error| error.into_inner()) = Some(job);
    {
        let mut ready = ready_lock.lock().unwrap_or_else(|error| error.into_inner());
        *ready = true;
    }
    ready_wake.notify_all();

    assert_wait_until("self-wait result", Duration::from_secs(2), || {
        result
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
    });
    let observed = result
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
        .expect("result is published");
    assert_eq!(observed, Err(TaskFailure::CyclicWait(own_id)));
    assert!(runtime.stats().tasks_rejected >= 1);
    runtime.shutdown().expect("runtime shuts down");
}

#[test]
fn nested_wait_cycle_is_reported_across_workers() {
    let _watchdog = Watchdog::new(
        "nested_wait_cycle_is_reported_across_workers",
        Duration::from_secs(30),
    );
    let runtime = Runtime::new(config(2)).expect("runtime starts");
    type Observed = Result<usize, TaskFailure>;
    type HandleSlot = Arc<Mutex<Option<sl_worker_pool::JoinHandle<usize>>>>;
    type ResultSlot = Arc<Mutex<Option<Observed>>>;
    let a_slot: HandleSlot = Arc::new(Mutex::new(None));
    let b_slot: HandleSlot = Arc::new(Mutex::new(None));
    let a_result: ResultSlot = Arc::new(Mutex::new(None));
    let b_result: ResultSlot = Arc::new(Mutex::new(None));
    let taken = Arc::new(AtomicUsize::new(0));
    let (ready_lock, ready_wake) = (Arc::new(Mutex::new(0usize)), Arc::new(Condvar::new()));

    let make_job = |other: HandleSlot,
                    result: ResultSlot,
                    taken: Arc<AtomicUsize>,
                    ready_lock: Arc<Mutex<usize>>,
                    ready_wake: Arc<Condvar>| {
        move || {
            {
                let mut ready = ready_lock.lock().unwrap_or_else(|error| error.into_inner());
                while *ready < 2 {
                    ready = ready_wake
                        .wait(ready)
                        .unwrap_or_else(|error| error.into_inner());
                }
            }
            let target = other
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take()
                .expect("other handle is published");
            taken.fetch_add(1, Ordering::SeqCst);
            let outcome = target.wait();
            *result.lock().unwrap_or_else(|error| error.into_inner()) = Some(outcome.clone());
            outcome.unwrap_or(0)
        }
    };

    let a = runtime
        .spawn(make_job(
            Arc::clone(&b_slot),
            Arc::clone(&a_result),
            Arc::clone(&taken),
            Arc::clone(&ready_lock),
            Arc::clone(&ready_wake),
        ))
        .expect("job A is accepted");
    let b = runtime
        .spawn(make_job(
            Arc::clone(&a_slot),
            Arc::clone(&b_result),
            Arc::clone(&taken),
            Arc::clone(&ready_lock),
            Arc::clone(&ready_wake),
        ))
        .expect("job B is accepted");
    *a_slot.lock().unwrap_or_else(|error| error.into_inner()) = Some(a);
    *b_slot.lock().unwrap_or_else(|error| error.into_inner()) = Some(b);
    {
        let mut ready = ready_lock.lock().unwrap_or_else(|error| error.into_inner());
        *ready = 2;
    }
    ready_wake.notify_all();

    assert_wait_until(
        "both cycle jobs to take their handles",
        Duration::from_secs(2),
        || taken.load(Ordering::SeqCst) == 2,
    );
    assert_wait_until("both cycle results", Duration::from_secs(2), || {
        a_result
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
            && b_result
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .is_some()
    });
    let a_outcome = a_result
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
        .expect("A result is published");
    let b_outcome = b_result
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
        .expect("B result is published");
    // Whichever job closes the cycle gets the explicit error; the other job then observes the
    // failed target's fallback value. What matters is that neither waits forever.
    assert!(
        matches!(a_outcome, Err(TaskFailure::CyclicWait(_)))
            || matches!(b_outcome, Err(TaskFailure::CyclicWait(_))),
        "cycle was not diagnosed: A={a_outcome:?}, B={b_outcome:?}"
    );
    runtime.shutdown().expect("runtime shuts down");
}

#[test]
fn nested_scope_from_a_worker_borrows_local_data() {
    let _watchdog = Watchdog::new(
        "nested_scope_from_a_worker_borrows_local_data",
        Duration::from_secs(30),
    );
    let runtime = Runtime::new(config(2)).expect("runtime starts");
    let parent = runtime
        .spawn(|| {
            let handle = RuntimeHandle::current().expect("job knows its runtime");
            let values = [1usize, 2, 3, 4];
            let total = AtomicUsize::new(0);
            handle
                .scope(|scope| {
                    for value in &values {
                        let total = &total;
                        scope
                            .spawn(move || {
                                total.fetch_add(*value, Ordering::SeqCst);
                            })
                            .expect("nested scoped job is accepted");
                    }
                })
                .expect("nested scope drains");
            total.load(Ordering::SeqCst)
        })
        .expect("parent is accepted");
    assert_eq!(parent.wait().expect("parent completes"), 10);
    runtime.shutdown().expect("runtime shuts down");
}

#[test]
fn dropping_a_join_handle_does_not_cancel_the_job() {
    let _watchdog = Watchdog::new(
        "dropping_a_join_handle_does_not_cancel_the_job",
        Duration::from_secs(30),
    );
    let runtime = Runtime::new(config(1)).expect("runtime starts");
    let gate = Gate::new();
    let done = Arc::new(AtomicBool::new(false));
    let handle = runtime
        .spawn({
            let gate = Arc::clone(&gate);
            let done = Arc::clone(&done);
            move || {
                gate.wait();
                done.store(true, Ordering::SeqCst);
            }
        })
        .expect("job is accepted");
    drop(handle);
    gate.release();
    assert_wait_until("detached job completion", Duration::from_secs(2), || {
        done.load(Ordering::SeqCst)
    });
    runtime.shutdown().expect("runtime shuts down");
    assert_eq!(runtime.stats().tasks_executed, 1);
}

#[test]
fn shutdown_from_a_worker_does_not_join_itself() {
    let _watchdog = Watchdog::new(
        "shutdown_from_a_worker_does_not_join_itself",
        Duration::from_secs(30),
    );
    let runtime = Runtime::new(config(2)).expect("runtime starts");
    let handle = runtime.handle();
    let worker_handle = handle.clone();
    let done = Arc::new(AtomicBool::new(false));
    let job = runtime
        .spawn({
            let done = Arc::clone(&done);
            move || {
                worker_handle
                    .shutdown()
                    .expect("worker can shut the runtime down");
                done.store(true, Ordering::SeqCst);
                42usize
            }
        })
        .expect("job is accepted");
    assert_eq!(job.wait().expect("job completes"), 42);
    assert!(done.load(Ordering::SeqCst));
    assert!(runtime.stats().shutdown);
    assert_eq!(handle.spawn(|| 1usize).err(), Some(SubmitError::Shutdown));
    runtime.shutdown().expect("shutdown is idempotent");
}

#[test]
fn scope_drains_accepted_jobs_after_shutdown() {
    let _watchdog = Watchdog::new(
        "scope_drains_accepted_jobs_after_shutdown",
        Duration::from_secs(30),
    );
    let runtime = Runtime::new(config(4)).expect("runtime starts");
    let work_gate = Gate::new();
    let submit_gate = Gate::new();
    let handle = runtime.handle();
    let releaser = thread::spawn({
        let work_gate = Arc::clone(&work_gate);
        move || {
            thread::sleep(Duration::from_millis(20));
            work_gate.release();
        }
    });

    let result = runtime.scope(|scope| {
        for _ in 0..8 {
            let gate = Arc::clone(&work_gate);
            scope
                .spawn(move || gate.wait())
                .expect("scoped job is accepted");
        }
        let gate = Arc::clone(&submit_gate);
        scope
            .spawn(move || {
                gate.wait();
                handle.shutdown().expect("worker shuts the runtime down");
            })
            .expect("shutdown job is accepted");
        submit_gate.release();
        17usize
    });
    assert_eq!(result.expect("scope drains"), 17);
    releaser.join().expect("releaser thread survives");
    let stats = runtime.stats();
    assert!(stats.shutdown);
    assert_eq!(stats.queue_depth, 0);
    assert_eq!(stats.tasks_in_flight, 0);
    assert!(stats.tasks_executed >= 9);
}

#[test]
fn zero_active_budget_is_lifted_by_shutdown() {
    let _watchdog = Watchdog::new(
        "zero_active_budget_is_lifted_by_shutdown",
        Duration::from_secs(30),
    );
    let runtime = Runtime::new(config(2)).expect("runtime starts");
    runtime.set_active_workers(0).expect("workers pause");
    let finished = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..6 {
        let finished = Arc::clone(&finished);
        handles.push(
            runtime
                .spawn(move || {
                    finished.fetch_add(1, Ordering::SeqCst);
                })
                .expect("job is accepted before shutdown"),
        );
    }
    assert_wait_until("all jobs to queue", Duration::from_secs(2), || {
        runtime.stats().queue_depth == 6
    });
    runtime.shutdown().expect("shutdown drains paused workers");
    for handle in handles {
        handle.wait().expect("accepted job completes");
    }
    let stats = runtime.stats();
    assert!(stats.shutdown);
    assert_eq!(stats.active_worker_budget, 2);
    assert_eq!(stats.tasks_executed, 6);
    assert_eq!(stats.tasks_in_flight, 0);
}

#[test]
fn block_policy_assists_queued_work_instead_of_waiting_forever() {
    let _watchdog = Watchdog::new(
        "block_policy_assists_queued_work_instead_of_waiting_forever",
        Duration::from_secs(30),
    );
    let runtime = Runtime::new(config(1).with_queue_capacity(1)).expect("runtime starts");
    let gate = Gate::new();
    let queue_ready = Arc::new(AtomicBool::new(false));
    let blocker_ran = Arc::new(AtomicBool::new(false));
    let child_ran = Arc::new(AtomicBool::new(false));

    let parent = {
        let queue_ready = Arc::clone(&queue_ready);
        let child_ran = Arc::clone(&child_ran);
        let gate = Arc::clone(&gate);
        runtime
            .spawn(move || {
                gate.wait();
                while !queue_ready.load(Ordering::Acquire) {
                    thread::yield_now();
                }
                let handle = RuntimeHandle::current().expect("job knows its runtime");
                let child = handle
                    .spawn_with_policy(TaskSpec::default(), SubmitPolicy::Block, move || {
                        child_ran.store(true, Ordering::SeqCst);
                        7usize
                    })
                    .expect("blocked submission is eventually accepted");
                assert_eq!(child.wait().expect("child completes"), 7);
                1usize
            })
            .expect("parent is accepted")
    };

    assert_wait_until(
        "parent to occupy the worker",
        Duration::from_secs(2),
        || runtime.stats().workers_active == 1,
    );
    let blocker = {
        let blocker_ran = Arc::clone(&blocker_ran);
        runtime
            .spawn(move || {
                blocker_ran.store(true, Ordering::SeqCst);
                2usize
            })
            .expect("blocker fills the queue")
    };
    assert_wait_until("queue to become full", Duration::from_secs(2), || {
        runtime.stats().queue_depth == 1
    });
    queue_ready.store(true, Ordering::Release);
    gate.release();

    assert_eq!(parent.wait().expect("parent completes"), 1);
    assert_eq!(blocker.wait().expect("blocker completes"), 2);
    assert!(blocker_ran.load(Ordering::SeqCst));
    assert!(child_ran.load(Ordering::SeqCst));
    assert!(runtime.stats().overloads >= 1);
    runtime.shutdown().expect("runtime shuts down");
}

#[test]
fn byte_budget_enforces_queued_estimates_without_underflow() {
    let _watchdog = Watchdog::new(
        "byte_budget_enforces_queued_estimates_without_underflow",
        Duration::from_secs(30),
    );
    let runtime = Runtime::new(config(1).with_queue_byte_budget(100)).expect("runtime starts");
    let oversized = TaskSpec {
        estimated_bytes: 101,
        ..TaskSpec::default()
    };
    assert_eq!(
        runtime.spawn_with(oversized, || 0usize).err(),
        Some(SubmitError::PayloadTooLarge {
            estimated: 101,
            budget: 100
        })
    );

    let gate = Gate::new();
    let first = {
        let gate = Arc::clone(&gate);
        runtime
            .spawn_with(
                TaskSpec {
                    estimated_bytes: 60,
                    ..TaskSpec::default()
                },
                move || {
                    gate.wait();
                    1usize
                },
            )
            .expect("first job is accepted")
    };
    assert_wait_until("first job to run", Duration::from_secs(2), || {
        runtime.stats().workers_active == 1
    });
    let second = runtime
        .spawn_with(
            TaskSpec {
                estimated_bytes: 60,
                ..TaskSpec::default()
            },
            || 2usize,
        )
        .expect("second job is queued");
    assert_eq!(runtime.stats().queued_bytes, 60);
    assert_eq!(
        runtime
            .spawn_with(
                TaskSpec {
                    estimated_bytes: 60,
                    ..TaskSpec::default()
                },
                || 3usize
            )
            .err(),
        Some(SubmitError::ByteBudget)
    );

    gate.release();
    assert_eq!(first.wait().expect("first job completes"), 1);
    assert_eq!(second.wait().expect("second job completes"), 2);
    let stats = runtime.stats();
    assert_eq!(stats.queued_bytes, 0);
    assert_eq!(stats.queue_byte_budget, 100);
    runtime.shutdown().expect("runtime shuts down");
}

#[test]
fn saturated_byte_accounting_does_not_panic_or_wrap() {
    let _watchdog = Watchdog::new(
        "saturated_byte_accounting_does_not_panic_or_wrap",
        Duration::from_secs(30),
    );
    let runtime = Runtime::new(config(2)).expect("runtime starts");
    runtime.set_active_workers(0).expect("workers pause");
    let mut handles = Vec::new();
    for _ in 0..2 {
        handles.push(
            runtime
                .spawn_with(
                    TaskSpec {
                        estimated_bytes: usize::MAX,
                        ..TaskSpec::default()
                    },
                    || 1usize,
                )
                .expect("huge estimate is accepted when the byte budget is disabled"),
        );
    }
    assert_eq!(runtime.stats().queued_bytes, usize::MAX);
    runtime
        .shutdown()
        .expect("shutdown drains saturated queues");
    for handle in handles {
        assert_eq!(handle.wait().expect("job completes"), 1);
    }
    assert_eq!(runtime.stats().queued_bytes, 0);
}

#[test]
fn active_workers_and_in_flight_tasks_are_distinct_gauges() {
    let _watchdog = Watchdog::new(
        "active_workers_and_in_flight_tasks_are_distinct_gauges",
        Duration::from_secs(30),
    );
    let runtime = Runtime::new(config(1)).expect("runtime starts");
    let gate = Gate::new();
    let parent = {
        let gate = Arc::clone(&gate);
        runtime
            .spawn(move || {
                let handle = RuntimeHandle::current().expect("job knows its runtime");
                let child = handle
                    .spawn(move || {
                        gate.wait();
                        9usize
                    })
                    .expect("child is accepted");
                child.wait().expect("child completes")
            })
            .expect("parent is accepted")
    };

    assert_wait_until(
        "parent and assisted child to be in flight",
        Duration::from_secs(2),
        || {
            let stats = runtime.stats();
            stats.workers_active == 1 && stats.tasks_in_flight == 2
        },
    );
    gate.release();
    assert_eq!(parent.wait().expect("parent completes"), 9);
    let stats = runtime.stats();
    assert_eq!(stats.workers_active, 0);
    assert_eq!(stats.tasks_in_flight, 0);
    runtime.shutdown().expect("runtime shuts down");
}

#[test]
fn idle_workers_park_and_wake_on_submission() {
    let _watchdog = Watchdog::new(
        "idle_workers_park_and_wake_on_submission",
        Duration::from_secs(30),
    );
    let runtime = Runtime::new(config(2)).expect("runtime starts");
    assert_wait_until("both workers to park", Duration::from_secs(2), || {
        runtime.stats().workers_parked == 2
    });
    let job = runtime.spawn(|| 5usize).expect("job is accepted");
    assert_eq!(job.wait().expect("job completes"), 5);
    assert!(runtime.stats().worker_idle_ns_total > 0);
    runtime.shutdown().expect("runtime shuts down");
}

#[cfg(feature = "rayon-bridge")]
#[test]
fn rayon_bridge_rejects_duplicate_group_and_exposes_pool_option() {
    use sl_worker_pool::{BridgeError, RayonBridge};

    let _watchdog = Watchdog::new(
        "rayon_bridge_rejects_duplicate_group_and_exposes_pool_option",
        Duration::from_secs(30),
    );
    let runtime = Runtime::new(config(4)).expect("runtime starts");
    let first =
        RayonBridge::attach(&runtime.handle(), GroupId::PHYSICS, 2).expect("first bridge attaches");
    assert!(first.pool().is_some());
    assert!(matches!(
        RayonBridge::attach(&runtime.handle(), GroupId::PHYSICS, 1),
        Err(BridgeError::GroupAlreadyAttached(GroupId::PHYSICS))
    ));
    assert!(matches!(
        RayonBridge::attach(&runtime.handle(), GroupId::OPTIONAL, 4),
        Err(BridgeError::NoSpareWorker { available: 4 })
    ));
    let other = RayonBridge::attach(&runtime.handle(), GroupId::REPLICATION, 1)
        .expect("a different group can use the remaining spare capacity");
    drop(other);
    drop(first);
    runtime
        .shutdown()
        .expect("shutdown after both bridges detach");
    assert!(runtime.stats().tasks_executed >= 3);
}

#[test]
fn mixed_stress_preserves_runtime_invariants() {
    let _watchdog = Watchdog::new(
        "mixed_stress_preserves_runtime_invariants",
        Duration::from_secs(60),
    );
    const GROUPS: [GroupId; 4] = [
        GroupId::MANDATORY,
        GroupId::OPTIONAL,
        GroupId::PHYSICS,
        GroupId::REPLICATION,
    ];

    for seed in [1u64, 2, 3, 7, 11] {
        let runtime = Runtime::new(
            config(4)
                .with_queue_capacity(96)
                .with_queue_byte_budget(4_096),
        )
        .expect("stress runtime starts");
        let handle = runtime.handle();
        let accepted = Arc::new(AtomicUsize::new(0));
        let planned_panics = Arc::new(AtomicUsize::new(0));
        let observed_failures = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let churn = {
            let handle = handle.clone();
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                let mut random = Lcg::new(seed ^ 0xdead_beef);
                while !stop.load(Ordering::Acquire) {
                    let group = GROUPS[random.below(GROUPS.len() as u64) as usize];
                    let budget = match random.below(4) {
                        0 => GroupBudget::PAUSED,
                        1 => GroupBudget::new(1),
                        2 => GroupBudget::with_in_flight(2, 1),
                        _ => GroupBudget::new(4),
                    };
                    let _ = handle.set_group_budget(group, budget);
                    let _ = handle.set_active_workers(1 + random.below(4) as usize);
                    thread::sleep(Duration::from_millis(1));
                }
            })
        };

        let submitters: Vec<_> = (0..4u64)
            .map(|thread_id| {
                let handle = handle.clone();
                let accepted = Arc::clone(&accepted);
                let planned_panics = Arc::clone(&planned_panics);
                let observed_failures = Arc::clone(&observed_failures);
                thread::spawn(move || {
                    let mut local = Vec::new();
                    for offset in 0..500u64 {
                        let index = thread_id * 500 + offset;
                        let task_spec = TaskSpec {
                            group: GROUPS[(index % GROUPS.len() as u64) as usize],
                            estimated_bytes: (index % 64) as usize,
                            ..TaskSpec::default()
                        };
                        let panics = index % 61 == 0;
                        let child_handle = handle.clone();
                        let child_spec = task_spec.clone();
                        let depth = index % 3;
                        match handle.spawn_with(task_spec, move || {
                            if panics {
                                panic!("planned stress panic {index}");
                            }
                            run_nested(&child_handle, child_spec, index, depth, seed)
                        }) {
                            Ok(job) => {
                                accepted.fetch_add(1, Ordering::SeqCst);
                                if panics {
                                    planned_panics.fetch_add(1, Ordering::SeqCst);
                                }
                                local.push((job, panics));
                            }
                            Err(SubmitError::QueueFull | SubmitError::ByteBudget) => {}
                            Err(error) => panic!("unexpected stress submission error: {error:?}"),
                        }
                    }
                    for (job, panics) in local {
                        match job.wait() {
                            Ok(_) if !panics => {}
                            Err(TaskFailure::Panic(_)) if panics => {
                                observed_failures.fetch_add(1, Ordering::SeqCst);
                            }
                            other => panic!("unexpected stress result: {other:?}"),
                        }
                    }
                })
            })
            .collect();

        for submitter in submitters {
            submitter.join().expect("stress submitter survives");
        }
        stop.store(true, Ordering::Release);
        churn.join().expect("budget churn thread survives");
        runtime.shutdown().expect("stress runtime drains");

        let stats = runtime.stats();
        let accepted_count = accepted.load(Ordering::SeqCst);
        assert!(accepted_count > 0, "seed {seed} accepted no work");
        assert!(
            stats.tasks_submitted >= accepted_count as u64,
            "seed {seed}"
        );
        assert_eq!(stats.tasks_executed, stats.tasks_submitted, "seed {seed}");
        assert_eq!(
            stats.tasks_failed,
            planned_panics.load(Ordering::SeqCst) as u64,
            "seed {seed}"
        );
        assert_eq!(
            observed_failures.load(Ordering::SeqCst),
            planned_panics.load(Ordering::SeqCst),
            "seed {seed}"
        );
        assert!(
            stats.nested_tasks > 0,
            "seed {seed} produced no nested work"
        );
        assert!(stats.workers_active <= stats.workers_total);
        assert!(stats.shutdown);
        assert_eq!(stats.queue_depth, 0);
        assert_eq!(stats.queued_bytes, 0);
        assert_eq!(stats.tasks_in_flight, 0);
    }
}

#[test]
fn sequential_and_parallel_execution_are_equivalent() {
    let _watchdog = Watchdog::new(
        "sequential_and_parallel_execution_are_equivalent",
        Duration::from_secs(60),
    );
    for seed in [5u64, 19, 73] {
        let sequential = Runtime::sequential().expect("sequential runtime starts");
        let expected: Vec<u64> = (0..256u64)
            .map(|index| {
                let depth = index % 3;
                run_nested(
                    &sequential.handle(),
                    TaskSpec::default(),
                    index,
                    depth,
                    seed,
                )
            })
            .collect();

        let parallel = Runtime::new(config(4)).expect("parallel runtime starts");
        let mut handles = Vec::new();
        for index in 0..256u64 {
            let depth = index % 3;
            handles.push(
                parallel
                    .spawn(move || {
                        run_nested(
                            &RuntimeHandle::current().expect("job knows its runtime"),
                            TaskSpec::default(),
                            index,
                            depth,
                            seed,
                        )
                    })
                    .expect("property job is accepted"),
            );
        }
        let actual: Vec<u64> = handles
            .into_iter()
            .map(|handle| handle.wait().expect("property job completes"))
            .collect();
        assert_eq!(actual, expected, "seed {seed}");
        parallel.shutdown().expect("parallel runtime drains");
    }
}

#[test]
fn repeated_runtime_creation_does_not_leak_or_deadlock() {
    let _watchdog = Watchdog::new(
        "repeated_runtime_creation_does_not_leak_or_deadlock",
        Duration::from_secs(60),
    );
    for round in 0..32u64 {
        let runtime = Runtime::new(config(2)).expect("runtime starts");
        let mut handles = Vec::new();
        for index in 0..8u64 {
            handles.push(
                runtime
                    .spawn(move || deterministic_value(round, index, 0))
                    .expect("job is accepted"),
            );
        }
        for handle in handles {
            handle.wait().expect("job completes");
        }
        drop(runtime);
    }
}

#[test]
fn catch_unwind_around_a_scope_still_drains_jobs() {
    let _watchdog = Watchdog::new(
        "catch_unwind_around_a_scope_still_drains_jobs",
        Duration::from_secs(30),
    );
    let runtime = Runtime::new(config(2)).expect("runtime starts");
    let done = Arc::new(AtomicUsize::new(0));
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
        let done = Arc::clone(&done);
        runtime
            .scope(|scope| {
                for _ in 0..4 {
                    let done = Arc::clone(&done);
                    scope
                        .spawn(move || {
                            done.fetch_add(1, Ordering::SeqCst);
                        })
                        .expect("scoped job is accepted");
                }
                panic!("caller failed");
            })
            .expect("scope itself succeeds");
    }));
    assert!(outcome.is_err());
    assert_eq!(done.load(Ordering::SeqCst), 4);
    runtime.shutdown().expect("runtime shuts down");
}

#[test]
fn dropping_last_runtime_inside_job_does_not_join_siblings() {
    let _watchdog = Watchdog::new(
        "dropping_last_runtime_inside_job_does_not_join_siblings",
        Duration::from_secs(5),
    );
    let runtime = Arc::new(Runtime::new(config(2)).unwrap());
    let handle = runtime.handle();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (go_tx, go_rx) = std::sync::mpsc::channel();
    let owner = runtime.clone();
    let job = handle
        .spawn(move || {
            ready_tx.send(()).unwrap();
            go_rx.recv().unwrap();
            drop(owner);
        })
        .unwrap();
    ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(runtime);
    go_tx.send(()).unwrap();
    job.wait().unwrap();
    handle.shutdown().unwrap();
}
