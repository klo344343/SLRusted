//! Long-lived work-stealing pool with bounded queues and explicit budgets.
//!
//! Invariants:
//! - one authoritative set of job queues; workers never copy or own game state;
//! - every job is counted from submission until completion, so shutdown can drain safely;
//! - jobs carry their nesting depth, so a worker can assist nested work instead of blocking;
//! - scoped jobs are lifetime-erased but cannot outlive the `scope` call;
//! - cyclic waits are rejected when detectable; broader dependency cycles are forbidden by
//!   contract and must be broken by the scheduler before submission.

use std::any::Any;
use std::cell::RefCell;
#[cfg(feature = "rayon-bridge")]
use std::collections::HashSet;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::ops::Deref;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use crossbeam_deque::{Steal, Stealer, Worker as Deque};

use crate::config::{ConfigError, RuntimeConfig, SubmitPolicy};
use crate::metadata::{GroupBudget, GroupId, Lane, TaskId, TaskSpec, default_group_budget};
use crate::telemetry::{Metric, Metrics, RuntimeStats};

static NEXT_RUNTIME_ID: AtomicU64 = AtomicU64::new(1);

/// Bounded assistance window for `SubmitPolicy::Block` inside a worker. Without the limit a
/// worker whose group cannot make progress would wait forever on a job it could never run.
const BLOCK_ASSIST_LIMIT: Duration = Duration::from_millis(50);

thread_local! {
    static CURRENT: RefCell<Current> = RefCell::new(Current::default());
}

#[derive(Default)]
struct Current {
    id: Option<u64>,
    weak: Option<Weak<Shared>>,
    worker: Option<usize>,
    depth: usize,
    task_id: Option<TaskId>,
    /// Groups whose admission permits are held by jobs on this thread's stack.
    held_groups: Vec<GroupId>,
    /// Permits already excluded from group admission while this thread is waiting.
    suspended: Vec<(GroupId, usize)>,
    /// Results this thread is currently waiting for, used to diagnose explicit cycles.
    wait_stack: Vec<TaskId>,
    /// Task ids on this thread's job stack. Inherited by nested jobs that assist on this thread.
    task_stack: Vec<TaskId>,
}

enum JobContext {
    SameRuntime {
        worker: Option<usize>,
        depth: usize,
        task_id: Option<TaskId>,
    },
    OtherRuntime(Current),
}

/// Failure to construct a pool.
#[derive(Clone, Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("failed to start worker thread {index}: {message}")]
    Thread { index: usize, message: String },
}

/// Why a job was not queued.
#[derive(Clone, Debug, thiserror::Error, Eq, PartialEq)]
pub enum SubmitError {
    #[error("runtime is shutting down")]
    Shutdown,
    #[error("bounded task queue is full")]
    QueueFull,
    #[error("bounded task queue byte budget is full")]
    ByteBudget,
    #[error("the task group budget is exhausted")]
    BudgetExhausted,
    #[error("nested job depth {0} exceeds the configured limit")]
    NestingLimit(usize),
    #[error("task {0} cannot depend on itself")]
    CyclicDependency(TaskId),
    #[error("estimated payload of {estimated} bytes exceeds the byte budget {budget}")]
    PayloadTooLarge { estimated: usize, budget: usize },
    #[error("operation requires the parallel runtime")]
    SequentialMode,
}

/// Outcome of a completed job.
#[derive(Clone, Debug, thiserror::Error, Eq, PartialEq)]
pub enum TaskFailure {
    #[error("task panicked: {0}")]
    Panic(String),
    #[error("task {0} waited for itself")]
    CyclicWait(TaskId),
    #[error("worker did not produce a job result")]
    MissingResult,
}

impl TaskFailure {
    fn from_panic(payload: Box<dyn Any + Send>) -> Self {
        Self::Panic(panic_message(payload))
    }

    fn from_message(message: impl Into<String>) -> Self {
        Self::Panic(message.into())
    }
}

/// Error from a scoped batch.
#[derive(Clone, Debug, thiserror::Error, Eq, PartialEq)]
pub enum ScopeError {
    #[error("runtime is shutting down")]
    Shutdown,
    #[error("scoped task panicked: {0}")]
    TaskPanic(String),
}

#[derive(Clone, Debug, Default)]
struct JobOutcome {
    panic: Option<String>,
    failed: bool,
}

impl JobOutcome {
    fn from_panic(payload: Box<dyn Any + Send>) -> Self {
        Self {
            panic: Some(panic_message(payload)),
            failed: true,
        }
    }
}

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    let message = if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "unknown panic payload".to_owned()
    };
    // A custom panic payload can itself panic when dropped. Keep that unwind inside the
    // runtime, including when a worker must finish a barrier that protects borrowed data.
    if let Err(second_payload) = panic::catch_unwind(AssertUnwindSafe(|| drop(payload)))
        && !second_payload.is::<&str>()
        && !second_payload.is::<String>()
    {
        std::mem::forget(second_payload);
    }
    message
}

type JobCall = Box<dyn FnOnce() -> JobOutcome + Send + 'static>;

struct SignalState {
    outcome: Option<JobOutcome>,
}

struct Signal {
    done: std::sync::atomic::AtomicBool,
    state: Mutex<SignalState>,
    wake: Condvar,
}

impl Signal {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            done: std::sync::atomic::AtomicBool::new(false),
            state: Mutex::new(SignalState { outcome: None }),
            wake: Condvar::new(),
        })
    }

    fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    fn complete(&self, outcome: JobOutcome) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.outcome = Some(outcome);
        self.done.store(true, Ordering::Release);
        drop(state);
        self.wake.notify_all();
    }

    fn outcome(&self) -> JobOutcome {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .outcome
            .clone()
            .unwrap_or_default()
    }

    fn wait(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|error| error.into_inner());
        while !self.is_done() {
            guard = self
                .wake
                .wait(guard)
                .unwrap_or_else(|error| error.into_inner());
        }
    }

    fn wait_timeout(&self, timeout: Duration) {
        let mut guard = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if !self.is_done() {
            let (next, _) = self
                .wake
                .wait_timeout(guard, timeout)
                .unwrap_or_else(|error| error.into_inner());
            guard = next;
        }
        drop(guard);
    }
}

/// Completion published when a submitted job finishes.
///
/// A join handle needs a per-job signal. A scoped batch only needs one shared barrier, so it
/// avoids the per-job mutex/condvar and uses the scope's own wait state instead.
enum SubmissionCompletion {
    Handle(Arc<Signal>),
    Barrier(ScopeFinish),
}

/// Excludes permits held by the current thread's job stack from group admission.
///
/// A parent that is blocked inside `wait` is not executing, so its permit must not prevent a
/// nested child from starting. The guard restores the exact counts on every exit path.
struct SuspendedPermits<'a> {
    shared: &'a Shared,
    groups: Vec<(GroupId, usize)>,
    active: bool,
}

impl<'a> SuspendedPermits<'a> {
    fn none(shared: &'a Shared) -> Self {
        Self {
            shared,
            groups: Vec::new(),
            active: false,
        }
    }

    fn current(shared: &'a Shared) -> Self {
        let groups = CURRENT.with(|slot| {
            let current = slot.borrow();
            if current.id != Some(shared.id) {
                return Vec::new();
            }
            let mut counts: HashMap<GroupId, usize> = HashMap::new();
            for group in &current.held_groups {
                *counts.entry(*group).or_insert(0) += 1;
            }
            for (group, count) in &current.suspended {
                let remaining = counts.entry(*group).or_insert(0);
                *remaining = remaining.saturating_sub(*count);
            }
            counts.retain(|_, count| *count > 0);
            counts.into_iter().collect()
        });
        if groups.is_empty() {
            return Self::none(shared);
        }
        {
            let mut state = shared.lock();
            for (group, count) in &groups {
                let suspended = state.suspended_by_group.entry(*group).or_insert(0);
                *suspended = suspended.saturating_add(*count);
            }
        }
        CURRENT.with(|slot| {
            slot.borrow_mut().suspended.extend(groups.iter().copied());
        });
        shared.wake.notify_all();
        Self {
            shared,
            groups,
            active: true,
        }
    }

    fn resume(&mut self) {
        self.restore();
    }

    fn restore(&mut self) {
        if !self.active {
            return;
        }
        {
            let mut state = self.shared.lock();
            for (group, count) in &self.groups {
                let suspended = state.suspended_by_group.entry(*group).or_insert(0);
                *suspended = suspended.saturating_sub(*count);
            }
        }
        CURRENT.with(|slot| {
            let mut current = slot.borrow_mut();
            for (group, count) in &self.groups {
                if let Some(index) = current
                    .suspended
                    .iter()
                    .position(|entry| entry == &(*group, *count))
                {
                    current.suspended.remove(index);
                }
            }
        });
        self.shared.wake.notify_all();
        self.active = false;
    }
}

impl Drop for SuspendedPermits<'_> {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Suspends the current permits and records a wait edge for cycle detection.
struct WaitGuard<'a> {
    permits: SuspendedPermits<'a>,
    shared: &'a Shared,
    waiter: Option<TaskId>,
    target: Option<TaskId>,
}

impl<'a> WaitGuard<'a> {
    fn new(shared: &'a Shared, target: Option<TaskId>) -> Result<Self, TaskFailure> {
        let waiter = shared.current_task_id();
        if let (Some(waiter), Some(target)) = (waiter, target)
            && !shared.record_wait(waiter, target)
        {
            return Err(TaskFailure::CyclicWait(target));
        }
        let permits = SuspendedPermits::current(shared);
        if let Some(id) = target {
            CURRENT.with(|slot| slot.borrow_mut().wait_stack.push(id));
        }
        Ok(Self {
            permits,
            shared,
            waiter,
            target,
        })
    }
}

impl Drop for WaitGuard<'_> {
    fn drop(&mut self) {
        if let (Some(waiter), Some(target)) = (self.waiter, self.target) {
            self.shared.clear_wait(waiter, target);
        }
        if let Some(id) = self.target {
            CURRENT.with(|slot| {
                let mut current = slot.borrow_mut();
                if let Some(index) = current.wait_stack.iter().rposition(|entry| *entry == id) {
                    current.wait_stack.remove(index);
                }
            });
        }
        self.permits.resume();
        self.shared.wake.notify_all();
    }
}

struct TypedCompletion<T> {
    signal: Arc<Signal>,
    result: Mutex<Option<Result<T, TaskFailure>>>,
}

/// Handle for one queued job.
pub struct JoinHandle<T> {
    completion: Arc<TypedCompletion<T>>,
    runtime: RuntimeHandle,
    task_id: TaskId,
}

impl<T> fmt::Debug for JoinHandle<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JoinHandle")
            .field("done", &self.completion.signal.is_done())
            .finish_non_exhaustive()
    }
}

impl<T: Send + 'static> JoinHandle<T> {
    /// Blocks until the job finishes. If called from a pool worker, other jobs are executed
    /// while waiting, so nested joins cannot deadlock a fully busy pool.
    pub fn wait(self) -> Result<T, TaskFailure> {
        let waiter = self.runtime.shared.current_task_id();
        if waiter == Some(self.task_id) || self.runtime.shared.is_waiting_on(self.task_id) {
            return Err(TaskFailure::CyclicWait(self.task_id));
        }
        let _wait = WaitGuard::new(&self.runtime.shared, Some(self.task_id))?;
        loop {
            if self.completion.signal.is_done() {
                break;
            }
            if self.runtime.is_current_worker() {
                if !self.runtime.execute_one_available() {
                    self.completion
                        .signal
                        .wait_timeout(Duration::from_millis(1));
                }
            } else {
                self.completion.signal.wait();
            }
        }
        let outcome = self.completion.signal.outcome();
        let result = self
            .completion
            .result
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        match result {
            Some(result) => result,
            None => Err(outcome
                .panic
                .map(TaskFailure::from_message)
                .unwrap_or(TaskFailure::MissingResult)),
        }
    }

    /// `true` once the job has produced its result.
    pub fn is_done(&self) -> bool {
        self.completion.signal.is_done()
    }

    /// Monotonic identity assigned at submission.
    pub fn task_id(&self) -> TaskId {
        self.task_id
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct QueueKey {
    group: GroupId,
    lane: Lane,
}

impl From<&TaskSpec> for QueueKey {
    fn from(spec: &TaskSpec) -> Self {
        Self {
            group: spec.group,
            lane: spec.lane,
        }
    }
}

struct Job {
    task_id: TaskId,
    spec: TaskSpec,
    depth: usize,
    enqueued: Instant,
    call: JobCall,
    completion: SubmissionCompletion,
}

#[derive(Default)]
struct State {
    shutdown: bool,
    queued: usize,
    queued_bytes: usize,
    running: usize,
    busy_workers: usize,
    worker_busy: Vec<usize>,
    worker_occupied_since: Vec<Option<Instant>>,
    worker_occupied_ns: Vec<u64>,
    finished_workers: usize,
    parked: usize,
    active_worker_budget: usize,
    budgets: HashMap<GroupId, GroupBudget>,
    running_by_group: HashMap<GroupId, usize>,
    /// Permits held by threads that are waiting, excluded from `max_in_flight` checks.
    suspended_by_group: HashMap<GroupId, usize>,
    /// `waiter -> target` edges for nested joins. A cycle among tasks is a caller error.
    wait_edges: HashMap<TaskId, TaskId>,
    credits: HashMap<QueueKey, u32>,
    queues: HashMap<QueueKey, VecDeque<Job>>,
    queued_by_key: HashMap<QueueKey, usize>,
    #[cfg(feature = "rayon-bridge")]
    bridge_groups: HashSet<GroupId>,
    #[cfg(feature = "rayon-bridge")]
    bridge_workers: usize,
}

struct Shared {
    id: u64,
    config: RuntimeConfig,
    worker_count: usize,
    state: Mutex<State>,
    wake: Condvar,
    deques: Vec<Mutex<Deque<Job>>>,
    stealers: Vec<Stealer<Job>>,
    metrics: Metrics,
    next_task_id: AtomicU64,
    self_weak: std::sync::OnceLock<Weak<Shared>>,
}

/// Releases a group permit and a worker's busy count on every exit path, including unwind.
struct ExecutionGuard<'a> {
    shared: &'a Shared,
    group: GroupId,
    worker: Option<usize>,
}

impl Drop for ExecutionGuard<'_> {
    fn drop(&mut self) {
        self.shared.release_execution(self.group, self.worker);
    }
}

impl Shared {
    fn new(config: RuntimeConfig, worker_count: usize) -> Self {
        let mut deques = Vec::with_capacity(worker_count);
        let mut stealers = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let deque = Deque::new_fifo();
            stealers.push(deque.stealer());
            deques.push(Mutex::new(deque));
        }
        let state = State {
            active_worker_budget: worker_count,
            worker_busy: vec![0; worker_count],
            worker_occupied_since: vec![None; worker_count],
            worker_occupied_ns: vec![0; worker_count],
            ..State::default()
        };
        Self {
            id: NEXT_RUNTIME_ID.fetch_add(1, Ordering::Relaxed),
            config,
            worker_count,
            state: Mutex::new(state),
            wake: Condvar::new(),
            deques,
            stealers,
            metrics: Metrics::default(),
            next_task_id: AtomicU64::new(1),
            self_weak: std::sync::OnceLock::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn account_enqueue(state: &mut State, job: &Job) {
        let key = QueueKey::from(&job.spec);
        state.queued = state.queued.saturating_add(1);
        state.queued_bytes = state.queued_bytes.saturating_add(job.spec.estimated_bytes);
        let queued = state.queued_by_key.entry(key).or_insert(0);
        *queued = queued.saturating_add(1);
    }

    fn account_dequeue(state: &mut State, job: &Job) {
        let key = QueueKey::from(&job.spec);
        state.queued = state.queued.saturating_sub(1);
        state.queued_bytes = state.queued_bytes.saturating_sub(job.spec.estimated_bytes);
        if let Some(queued) = state.queued_by_key.get_mut(&key) {
            *queued = queued.saturating_sub(1);
            if *queued == 0 {
                state.queued_by_key.remove(&key);
            }
        }
    }

    /// Checks both injection queues and worker deques while `state` is already held.
    fn has_pending_work(&self, state: &State) -> bool {
        Self::select_key(state).is_some()
            || self.deques.iter().any(|deque| {
                !deque
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .is_empty()
            })
    }

    fn wait_wake<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        let (next, _) = self
            .wake
            .wait_timeout(state, self.config.park_timeout)
            .unwrap_or_else(|error| error.into_inner());
        next
    }

    fn assist_one(&self, worker: usize) -> bool {
        let Some((job, permit, stolen)) = self.next_job(worker, false) else {
            return false;
        };
        self.execute_job(worker, job, stolen, permit);
        true
    }

    /// Returns the admission failure for a job of `estimated_bytes`, if any.
    fn admission_error(&self, state: &State, estimated_bytes: usize) -> Option<SubmitError> {
        if state.shutdown {
            return Some(SubmitError::Shutdown);
        }
        if state.queued >= self.config.queue_capacity {
            return Some(SubmitError::QueueFull);
        }
        if self.config.queue_byte_budget > 0
            && state
                .queued_bytes
                .saturating_add(estimated_bytes)
                .gt(&self.config.queue_byte_budget)
        {
            return Some(SubmitError::ByteBudget);
        }
        None
    }

    /// Keeps one worker free so a bridged job never occupies the entire pool.
    #[cfg(feature = "rayon-bridge")]
    fn bridge_group_claimed(&self, group: GroupId) -> bool {
        self.lock().bridge_groups.contains(&group)
    }

    #[cfg(feature = "rayon-bridge")]
    fn reserve_bridge_workers(&self, group: GroupId, workers: usize) -> bool {
        let mut state = self.lock();
        if workers == 0 || self.worker_count < 2 {
            return false;
        }
        if state.bridge_workers.saturating_add(workers) >= self.worker_count {
            return false;
        }
        if !state.bridge_groups.insert(group) {
            return false;
        }
        state.bridge_workers = state.bridge_workers.saturating_add(workers);
        true
    }

    #[cfg(feature = "rayon-bridge")]
    fn release_bridge_workers(&self, group: GroupId, workers: usize) {
        {
            let mut state = self.lock();
            state.bridge_workers = state.bridge_workers.saturating_sub(workers);
            state.bridge_groups.remove(&group);
        }
        self.wake.notify_all();
    }

    fn budget(group: GroupId, state: &State) -> GroupBudget {
        state
            .budgets
            .get(&group)
            .copied()
            .unwrap_or_else(|| default_group_budget(group))
    }

    fn can_run_group(state: &State, group: GroupId) -> bool {
        if state.shutdown {
            return true;
        }
        let budget = Self::budget(group, state);
        if budget.shares == 0 {
            return false;
        }
        let running = state
            .running_by_group
            .get(&group)
            .copied()
            .unwrap_or(0)
            .saturating_sub(state.suspended_by_group.get(&group).copied().unwrap_or(0));
        budget.max_in_flight == 0 || running < budget.max_in_flight
    }

    /// Refills credits for keys with queued work only. Empty keys are stale and must not
    /// prevent another group from being served.
    fn refill_if_needed(state: &mut State) {
        // Most dispatches already have usable credit. Avoid allocating the temporary list in
        // that case; this candidate remains opt-in until measured on representative loads.
        #[cfg(feature = "round4-runtime-experiment")]
        if state.queued_by_key.iter().any(|(key, count)| {
            *count > 0
                && Self::can_run_group(state, key.group)
                && state.credits.get(key).copied().unwrap_or(0) > 0
        }) {
            return;
        }
        let active: Vec<QueueKey> = state
            .queued_by_key
            .iter()
            .filter(|(key, count)| **count > 0 && Self::can_run_group(state, key.group))
            .map(|(key, _)| *key)
            .collect();
        if active.is_empty() {
            return;
        }
        if active
            .iter()
            .any(|key| state.credits.get(key).copied().unwrap_or(0) > 0)
        {
            return;
        }
        state
            .credits
            .retain(|key, _| state.queued_by_key.get(key).is_some_and(|count| *count > 0));
        for key in active {
            let shares = Self::budget(key.group, state).shares;
            state.credits.insert(key, shares);
        }
    }

    fn begin_execution_locked(
        &self,
        state: &mut State,
        group: GroupId,
        worker: Option<usize>,
    ) -> ExecutionGuard<'_> {
        if let Some(worker) = worker {
            if state.worker_busy[worker] == 0 {
                state.busy_workers += 1;
                state.worker_occupied_since[worker] = Some(Instant::now());
            }
            state.worker_busy[worker] += 1;
        }
        ExecutionGuard {
            shared: self,
            group,
            worker,
        }
    }

    /// Takes the group permit and records the busy worker under the same state lock.
    ///
    /// `worker == usize::MAX` is an inline job without a pool worker. The returned guard releases
    /// both the group permit and the busy count, so a completed job cannot leave either behind.
    fn take_permit(
        &self,
        state: &mut State,
        key: QueueKey,
        worker: usize,
        respect_worker_budget: bool,
    ) -> Option<ExecutionGuard<'_>> {
        if !state.shutdown
            && respect_worker_budget
            && worker != usize::MAX
            && worker >= state.active_worker_budget
        {
            return None;
        }
        if !Self::can_run_group(state, key.group) {
            return None;
        }
        if !state.shutdown {
            let shares = Self::budget(key.group, state).shares;
            let credit = state.credits.entry(key).or_insert(shares);
            if *credit == 0 {
                return None;
            }
            *credit -= 1;
        }
        state.running += 1;
        *state.running_by_group.entry(key.group).or_insert(0) += 1;
        Some(self.begin_execution_locked(
            state,
            key.group,
            (worker != usize::MAX).then_some(worker),
        ))
    }

    fn release_execution(&self, group: GroupId, worker: Option<usize>) {
        {
            let mut state = self.lock();
            state.running = state.running.saturating_sub(1);
            let running = state.running_by_group.entry(group).or_insert(0);
            *running = running.saturating_sub(1);
            if let Some(worker) = worker {
                state.worker_busy[worker] = state.worker_busy[worker].saturating_sub(1);
                if state.worker_busy[worker] == 0 {
                    state.busy_workers = state.busy_workers.saturating_sub(1);
                    if let Some(started) = state.worker_occupied_since[worker].take() {
                        state.worker_occupied_ns[worker] =
                            state.worker_occupied_ns[worker].saturating_add(elapsed_ns(started));
                    }
                }
            }
        }
        self.wake.notify_all();
    }

    fn select_key(state: &State) -> Option<QueueKey> {
        let mut best: Option<(QueueKey, (u8, u32, u16))> = None;
        for (key, queue) in &state.queues {
            if queue.is_empty() || !Self::can_run_group(state, key.group) {
                continue;
            }
            let credits = state.credits.get(key).copied().unwrap_or(0);
            if !state.shutdown && credits == 0 {
                continue;
            }
            let lane = match key.lane {
                Lane::Mandatory => 1,
                Lane::Optional => 0,
            };
            let score = (lane, credits, key.group.0);
            if best.is_none_or(|(_, previous)| score > previous) {
                best = Some((*key, score));
            }
        }
        best.map(|(key, _)| key)
    }

    /// Takes one job, then either executes it or parks. `park == false` is used by work-assisted
    /// joins: a worker already executing a job may assist even when the active budget dropped
    /// below its index, because that budget is applied at admission, not by interrupting work.
    fn next_job(&self, worker: usize, park: bool) -> Option<(Job, ExecutionGuard<'_>, bool)> {
        loop {
            let mut state = self.lock();
            if state.shutdown && state.queued == 0 && state.running == 0 {
                return None;
            }
            if park && !state.shutdown && worker >= state.active_worker_budget {
                let started = Instant::now();
                state.parked += 1;
                state = self
                    .wake
                    .wait(state)
                    .unwrap_or_else(|error| error.into_inner());
                state.parked -= 1;
                self.metrics.add(Metric::WorkerIdleNs, elapsed_ns(started));
                continue;
            }

            Self::refill_if_needed(&mut state);
            let mut requeued = false;

            {
                let deque = self.deques[worker]
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if let Some(job) = deque.pop() {
                    let key = QueueKey::from(&job.spec);
                    if let Some(permit) = self.take_permit(&mut state, key, worker, park) {
                        Self::account_dequeue(&mut state, &job);
                        drop(state);
                        self.wake.notify_all();
                        return Some((job, permit, false));
                    }
                    state.queues.entry(key).or_default().push_front(job);
                    requeued = true;
                }
            }

            if let Some(key) = Self::select_key(&state)
                && let Some(job) = state
                    .queues
                    .get_mut(&key)
                    .and_then(|queue| queue.pop_front())
            {
                if let Some(permit) = self.take_permit(&mut state, key, worker, park) {
                    Self::account_dequeue(&mut state, &job);
                    drop(state);
                    self.wake.notify_all();
                    return Some((job, permit, false));
                }
                state.queues.entry(key).or_default().push_front(job);
                requeued = true;
            }

            let mut retry = false;
            'steal: for offset in 1..self.deques.len() {
                let victim = (worker + offset) % self.deques.len();
                for attempt in 0..2 {
                    match self.stealers[victim].steal() {
                        Steal::Success(job) => {
                            let key = QueueKey::from(&job.spec);
                            if let Some(permit) = self.take_permit(&mut state, key, worker, park) {
                                Self::account_dequeue(&mut state, &job);
                                drop(state);
                                self.wake.notify_all();
                                return Some((job, permit, true));
                            }
                            state.queues.entry(key).or_default().push_front(job);
                            requeued = true;
                            break;
                        }
                        Steal::Empty => {
                            self.metrics.add(Metric::FailedSteals, 1);
                            break;
                        }
                        Steal::Retry => {
                            if attempt == 1 {
                                self.metrics.add(Metric::FailedSteals, 1);
                                retry = true;
                            }
                        }
                    }
                }
                if retry {
                    break 'steal;
                }
            }
            if retry && !park {
                drop(state);
                std::thread::yield_now();
                return None;
            }
            if retry {
                // A contended deque must not turn an idle worker into a busy spinner.
                let started = Instant::now();
                state.parked += 1;
                let (next, _) = self
                    .wake
                    .wait_timeout(state, self.config.park_timeout)
                    .unwrap_or_else(|error| error.into_inner());
                state = next;
                state.parked -= 1;
                self.metrics.add(Metric::WorkerIdleNs, elapsed_ns(started));
                continue;
            }
            if requeued {
                self.wake.notify_all();
            }
            if !park {
                return None;
            }
            let started = Instant::now();
            state.parked += 1;
            let (next, _) = self
                .wake
                .wait_timeout(state, self.config.park_timeout)
                .unwrap_or_else(|error| error.into_inner());
            state = next;
            state.parked -= 1;
            self.metrics.add(Metric::WorkerIdleNs, elapsed_ns(started));
        }
    }

    fn enqueue(&self, job: Job, policy: SubmitPolicy) -> Result<(), SubmitError> {
        let key = QueueKey::from(&job.spec);
        let estimated_bytes = job.spec.estimated_bytes;
        // A blocking submission pauses the caller, including its admission permits. This lets a
        // nested child of the same group run while the parent waits for queue capacity.
        let _suspended = if policy == SubmitPolicy::Block {
            SuspendedPermits::current(self)
        } else {
            SuspendedPermits::none(self)
        };
        if self.config.queue_byte_budget > 0 && estimated_bytes > self.config.queue_byte_budget {
            self.metrics.add(Metric::Overloads, 1);
            self.metrics.add(Metric::Rejected, 1);
            return Err(SubmitError::PayloadTooLarge {
                estimated: estimated_bytes,
                budget: self.config.queue_byte_budget,
            });
        }
        let mut state = self.lock();

        while let Some(mut full_error) = self.admission_error(&state, estimated_bytes) {
            if full_error == SubmitError::Shutdown {
                return Err(full_error);
            }
            match policy {
                SubmitPolicy::Reject => {
                    self.metrics.add(Metric::Overloads, 1);
                    self.metrics.add(Metric::Rejected, 1);
                    return Err(full_error);
                }
                SubmitPolicy::Block => {
                    self.metrics.add(Metric::Overloads, 1);
                    let Some(worker) = current_worker_index(self.id) else {
                        state = self.wait_wake(state);
                        continue;
                    };

                    // A worker cannot wait for queue capacity while it is the only thread that
                    // can drain it. Assist first; give up explicitly if no progress is possible.
                    let deadline = Instant::now() + BLOCK_ASSIST_LIMIT;
                    loop {
                        drop(state);
                        let progressed = self.assist_one(worker);
                        state = self.lock();
                        match self.admission_error(&state, estimated_bytes) {
                            None => break,
                            Some(SubmitError::Shutdown) => return Err(SubmitError::Shutdown),
                            Some(error) => {
                                full_error = error;
                                let has_pending = self.has_pending_work(&state);
                                drop(state);
                                if !progressed || !has_pending || Instant::now() >= deadline {
                                    self.metrics.add(Metric::Rejected, 1);
                                    return Err(full_error);
                                }
                                state = self.lock();
                            }
                        }
                    }
                    continue;
                }
                SubmitPolicy::RunInline => {
                    self.metrics.add(Metric::Overloads, 1);
                    drop(state);
                    return self.run_inline_job(job);
                }
            }
        }

        state.queues.entry(key).or_default();
        let shares = Self::budget(key.group, &state).shares;
        state.credits.entry(key).or_insert(shares);
        Self::account_enqueue(&mut state, &job);
        if let Some(worker) = current_worker_index(self.id) {
            self.deques[worker]
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(job);
        } else {
            state
                .queues
                .get_mut(&key)
                .expect("the queue entry was just inserted")
                .push_back(job);
        }
        drop(state);
        self.wake.notify_all();
        Ok(())
    }

    fn run_inline_job(&self, job: Job) -> Result<(), SubmitError> {
        // The submitting job is paused while its inline child executes, so its permits must not
        // consume the group's concurrency budget.
        let _suspended = SuspendedPermits::current(self);
        let group = job.spec.group;
        let task_id = job.task_id;
        let permit = if self.config.mode.is_sequential() {
            let mut state = self.lock();
            if state.shutdown {
                return Err(SubmitError::Shutdown);
            }
            state.running += 1;
            *state.running_by_group.entry(group).or_insert(0) += 1;
            self.begin_execution_locked(&mut state, group, None)
        } else {
            let mut state = self.lock();
            if state.shutdown {
                return Err(SubmitError::Shutdown);
            }
            let key = QueueKey::from(&job.spec);
            Self::refill_if_needed(&mut state);
            let Some(permit) = self.take_permit(&mut state, key, usize::MAX, false) else {
                return Err(SubmitError::BudgetExhausted);
            };
            permit
        };
        self.metrics.add(Metric::InlineExecutions, 1);
        self.run_call(
            group,
            task_id,
            job.call,
            job.completion,
            0,
            false,
            true,
            job.depth,
            current_worker_index(self.id),
            permit,
        );
        Ok(())
    }

    fn execute_job(&self, worker: usize, job: Job, stolen: bool, permit: ExecutionGuard<'_>) {
        let group = job.spec.group;
        let task_id = job.task_id;
        let wait = elapsed_ns(job.enqueued);
        self.run_call(
            group,
            task_id,
            job.call,
            job.completion,
            wait,
            stolen,
            false,
            job.depth,
            Some(worker),
            permit,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn run_call(
        &self,
        group: GroupId,
        task_id: TaskId,
        call: JobCall,
        completion: SubmissionCompletion,
        wait_ns: u64,
        stolen: bool,
        inline: bool,
        depth: usize,
        worker: Option<usize>,
        permit: ExecutionGuard<'_>,
    ) {
        let previous = self.enter_job(group, task_id, depth, worker);
        let started = Instant::now();
        let outcome =
            panic::catch_unwind(AssertUnwindSafe(call)).unwrap_or_else(JobOutcome::from_panic);
        self.leave_job(previous);

        self.metrics.add(Metric::Executed, 1);
        if outcome.failed || outcome.panic.is_some() {
            self.metrics.add(Metric::Failed, 1);
        }
        if stolen {
            self.metrics.add(Metric::Steals, 1);
        }
        self.metrics.add(Metric::QueueWaitNs, wait_ns);
        let execution_ns = elapsed_ns(started);
        self.metrics.add(Metric::ExecutionNs, execution_ns);
        self.metrics.add(
            if inline {
                Metric::InlineExecutionNs
            } else {
                Metric::WorkerExecutionNs
            },
            execution_ns,
        );
        // Release the permit before publishing completion: a joiner or a scoped barrier must
        // never observe a finished job while `tasks_in_flight` still counts it.
        drop(permit);
        match completion {
            SubmissionCompletion::Handle(signal) => signal.complete(outcome),
            SubmissionCompletion::Barrier(finish) => drop(finish),
        }
    }

    fn submit_call(
        &self,
        spec: TaskSpec,
        completion: SubmissionCompletion,
        call: JobCall,
        policy: SubmitPolicy,
    ) -> Result<TaskId, SubmitError> {
        let depth = self.current_depth() + 1;
        if depth > self.config.max_nesting {
            self.metrics.add(Metric::Rejected, 1);
            return Err(SubmitError::NestingLimit(self.config.max_nesting));
        }
        if let Some(current) = self.current_task_id()
            && spec.depends_on.contains(&current)
        {
            self.metrics.add(Metric::Rejected, 1);
            return Err(SubmitError::CyclicDependency(current));
        }
        let id = TaskId(self.next_task_id.fetch_add(1, Ordering::Relaxed));

        if self.config.mode.is_sequential() {
            let permit = {
                let mut state = self.lock();
                if state.shutdown {
                    return Err(SubmitError::Shutdown);
                }
                state.running += 1;
                *state.running_by_group.entry(spec.group).or_insert(0) += 1;
                self.begin_execution_locked(&mut state, spec.group, None)
            };
            self.metrics.add(Metric::Submitted, 1);
            if depth > 1 {
                self.metrics.add(Metric::NestedTasks, 1);
            }
            self.run_call(
                spec.group, id, call, completion, 0, false, true, depth, None, permit,
            );
            return Ok(id);
        }

        let job = Job {
            task_id: id,
            spec,
            depth,
            enqueued: Instant::now(),
            call,
            completion,
        };
        self.enqueue(job, policy)?;
        self.metrics.add(Metric::Submitted, 1);
        if depth > 1 {
            self.metrics.add(Metric::NestedTasks, 1);
        }
        Ok(id)
    }

    fn enter_job(
        &self,
        group: GroupId,
        task_id: TaskId,
        depth: usize,
        worker: Option<usize>,
    ) -> JobContext {
        CURRENT.with(|slot| {
            let mut current = slot.borrow_mut();
            let previous = if current.id == Some(self.id) {
                JobContext::SameRuntime {
                    worker: current.worker,
                    depth: current.depth,
                    task_id: current.task_id,
                }
            } else {
                let previous = std::mem::take(&mut *current);
                current.id = Some(self.id);
                current.weak = self.self_weak.get().cloned();
                JobContext::OtherRuntime(previous)
            };
            current.worker = worker;
            current.depth = depth;
            current.task_id = Some(task_id);
            current.held_groups.push(group);
            current.task_stack.push(task_id);
            previous
        })
    }

    fn leave_job(&self, previous: JobContext) {
        CURRENT.with(|slot| {
            let mut current = slot.borrow_mut();
            match previous {
                JobContext::SameRuntime {
                    worker,
                    depth,
                    task_id,
                } => {
                    current.worker = worker;
                    current.depth = depth;
                    current.task_id = task_id;
                    current.held_groups.pop();
                    current.task_stack.pop();
                }
                JobContext::OtherRuntime(previous) => *current = previous,
            }
        });
    }

    fn current_depth(&self) -> usize {
        CURRENT.with(|slot| {
            let current = slot.borrow();
            if current.id == Some(self.id) {
                current.depth
            } else {
                0
            }
        })
    }

    fn current_task_id(&self) -> Option<TaskId> {
        CURRENT.with(|slot| {
            let current = slot.borrow();
            if current.id == Some(self.id) {
                current.task_id
            } else {
                None
            }
        })
    }

    fn is_waiting_on(&self, task_id: TaskId) -> bool {
        CURRENT.with(|slot| {
            let current = slot.borrow();
            current.id == Some(self.id)
                && (current.wait_stack.contains(&task_id) || current.task_stack.contains(&task_id))
        })
    }

    /// Follows the shared wait graph from `target` back to `waiter`.
    ///
    /// Nested jobs can assist on a different worker, so a thread-local stack alone cannot detect
    /// `A -> B -> A`. Every join records its edge here and removes it on every exit path.
    fn record_wait(&self, waiter: TaskId, target: TaskId) -> bool {
        let mut state = self.lock();
        let mut current = target;
        // There can be at most one outgoing edge per waiter. A valid chain visits no more
        // nodes than the graph contains, so an allocation is unnecessary.
        for _ in 0..=state.wait_edges.len() {
            if current == waiter {
                return false;
            }
            let Some(next) = state.wait_edges.get(&current).copied() else {
                state.wait_edges.insert(waiter, target);
                return true;
            };
            current = next;
        }
        false
    }

    fn clear_wait(&self, waiter: TaskId, target: TaskId) {
        {
            let mut state = self.lock();
            if state.wait_edges.get(&waiter) == Some(&target) {
                state.wait_edges.remove(&waiter);
            }
        }
        self.wake.notify_all();
    }

    fn is_current_worker(&self) -> bool {
        current_worker_index(self.id).is_some()
    }
}

fn current_worker_index(id: u64) -> Option<usize> {
    CURRENT.with(|slot| {
        let current = slot.borrow();
        if current.id == Some(id) {
            current.worker
        } else {
            None
        }
    })
}

fn set_current_worker(shared: &Arc<Shared>, worker: usize) {
    CURRENT.with(|slot| {
        let mut current = slot.borrow_mut();
        current.id = Some(shared.id);
        current.weak = Some(Arc::downgrade(shared));
        current.worker = Some(worker);
        current.depth = 0;
        current.task_id = None;
        current.held_groups.clear();
        current.suspended.clear();
        current.wait_stack.clear();
        current.task_stack.clear();
    });
}

fn clear_current_worker() {
    CURRENT.with(|slot| *slot.borrow_mut() = Current::default());
}

fn elapsed_ns(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

struct WorkerLoop {
    shared: Arc<Shared>,
    index: usize,
}

impl WorkerLoop {
    fn run(self) {
        set_current_worker(&self.shared, self.index);
        while let Some((job, permit, stolen)) = self.shared.next_job(self.index, true) {
            self.shared.execute_job(self.index, job, stolen, permit);
        }
        clear_current_worker();
        {
            let mut state = self.shared.lock();
            state.finished_workers += 1;
        }
        self.shared.wake.notify_all();
    }
}

/// Cloneable entry point shared with nested jobs and external schedulers.
#[derive(Clone)]
pub struct RuntimeHandle {
    shared: Arc<Shared>,
}

impl RuntimeHandle {
    fn new(shared: Arc<Shared>) -> Self {
        Self { shared }
    }

    /// The runtime executing the current job, if called from a pool worker or inline job.
    pub fn current() -> Option<Self> {
        CURRENT.with(|slot| {
            slot.borrow()
                .weak
                .as_ref()
                .and_then(Weak::upgrade)
                .map(Self::new)
        })
    }

    /// Submits a job with the default task spec and overload policy.
    pub fn spawn<F, T>(&self, job: F) -> Result<JoinHandle<T>, SubmitError>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        self.spawn_with(TaskSpec::default(), job)
    }

    /// Submits a job with declared resources and dependencies.
    pub fn spawn_with<F, T>(&self, spec: TaskSpec, job: F) -> Result<JoinHandle<T>, SubmitError>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        self.spawn_with_policy(spec, self.shared.config.submit_policy, job)
    }

    /// Submits a job with an explicit overload policy.
    pub fn spawn_with_policy<F, T>(
        &self,
        spec: TaskSpec,
        policy: SubmitPolicy,
        job: F,
    ) -> Result<JoinHandle<T>, SubmitError>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let signal = Signal::new();
        let completion = Arc::new(TypedCompletion {
            signal: signal.clone(),
            result: Mutex::new(None),
        });
        let writer = completion.clone();
        let call: JobCall = Box::new(move || {
            let result =
                panic::catch_unwind(AssertUnwindSafe(job)).map_err(TaskFailure::from_panic);
            let failed = result.is_err();
            let mut stored = writer
                .result
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            *stored = Some(result);
            drop(stored);
            JobOutcome {
                failed,
                ..JobOutcome::default()
            }
        });
        let task_id = self.shared.submit_call(
            spec,
            SubmissionCompletion::Handle(signal.clone()),
            call,
            policy,
        )?;
        Ok(JoinHandle {
            completion,
            runtime: self.clone(),
            task_id,
        })
    }

    /// Runs a batch of jobs that may borrow data for the duration of the call.
    ///
    /// [`Scope::spawn`] returns a submission error instead of panicking on overload. All
    /// accepted jobs finish before this method returns, including on caller panic.
    pub fn scope<'scope, F, R>(&'scope self, f: F) -> Result<R, ScopeError>
    where
        F: FnOnce(&Scope<'scope>) -> R,
    {
        if self.shared.lock().shutdown {
            return Err(ScopeError::Shutdown);
        }
        let state = Arc::new(ScopeState::default());
        let scope = Scope {
            runtime: self,
            state: state.clone(),
            invariant: std::marker::PhantomData,
            owner_only: std::marker::PhantomData,
        };
        let user = panic::catch_unwind(AssertUnwindSafe(|| f(&scope)));
        let join_started = Instant::now();
        self.scope_wait(&state);
        self.shared.metrics.add(Metric::ScopeJoins, 1);
        self.shared
            .metrics
            .add(Metric::ScopeJoinNs, elapsed_ns(join_started));
        let result = user.unwrap_or_else(|payload| panic::resume_unwind(payload));
        if let Some(message) = state.take_panic() {
            return Err(ScopeError::TaskPanic(message));
        }
        Ok(result)
    }

    fn scope_wait(&self, state: &ScopeState) {
        // RunInline may execute a job on an external caller. Its permit still has to be
        // suspended while a nested scope waits for an accepted child in the same group.
        let _wait = self
            .shared
            .current_task_id()
            .map(|_| WaitGuard::new(&self.shared, None).expect("scope wait has no target"));
        if !self.is_current_worker() {
            let mut guard = state.lock();
            while *guard > 0 {
                guard = state
                    .wake
                    .wait(guard)
                    .unwrap_or_else(|error| error.into_inner());
            }
            return;
        }
        let mut guard = state.lock();
        while *guard > 0 {
            drop(guard);
            if self.execute_one_available() {
                guard = state.lock();
                continue;
            }
            guard = state.lock();
            if *guard == 0 {
                break;
            }
            let (next, _) = state
                .wake
                .wait_timeout(guard, Duration::from_millis(1))
                .unwrap_or_else(|error| error.into_inner());
            guard = next;
        }
    }

    fn execute_one_available(&self) -> bool {
        let Some(worker) = current_worker_index(self.shared.id) else {
            return false;
        };
        self.shared.assist_one(worker)
    }

    fn is_current_worker(&self) -> bool {
        self.shared.is_current_worker()
    }

    #[cfg(feature = "rayon-bridge")]
    pub(crate) fn bridge_group_claimed(&self, group: GroupId) -> bool {
        self.shared.bridge_group_claimed(group)
    }

    #[cfg(feature = "rayon-bridge")]
    pub(crate) fn reserve_bridge_workers(&self, group: GroupId, workers: usize) -> bool {
        self.shared.reserve_bridge_workers(group, workers)
    }

    #[cfg(feature = "rayon-bridge")]
    pub(crate) fn release_bridge_workers(&self, group: GroupId, workers: usize) {
        self.shared.release_bridge_workers(group, workers);
    }

    /// Current telemetry snapshot. Gauges are read under one state lock; cumulative counters are
    /// relaxed atomics and can lag the gauges by a few operations under contention.
    pub fn stats(&self) -> RuntimeStats {
        let state = self.shared.lock();
        let worker_occupied_ns: Vec<u64> = state
            .worker_occupied_ns
            .iter()
            .zip(&state.worker_occupied_since)
            .map(|(closed, started)| {
                started.map_or(*closed, |started| {
                    closed.saturating_add(elapsed_ns(started))
                })
            })
            .collect();
        let worker_occupied_ns_total = worker_occupied_ns
            .iter()
            .fold(0u64, |total, value| total.saturating_add(*value));
        let snapshot = RuntimeStats {
            workers_total: self.shared.worker_count,
            workers_active: state.busy_workers,
            workers_parked: state.parked,
            active_worker_budget: state.active_worker_budget,
            tasks_in_flight: state.running,
            queue_depth: state.queued,
            queued_bytes: state.queued_bytes,
            queue_byte_budget: self.shared.config.queue_byte_budget,
            worker_occupied_ns,
            worker_occupied_ns_total,
            shutdown: state.shutdown,
            ..RuntimeStats::default()
        };
        drop(state);
        self.shared.metrics.snapshot(snapshot)
    }

    /// Persistent OS threads created for this pool. Zero in sequential mode.
    pub fn total_workers(&self) -> usize {
        self.shared.worker_count
    }

    /// `true` when jobs run inline on the submitting thread.
    pub fn is_sequential(&self) -> bool {
        self.shared.config.mode.is_sequential()
    }

    /// Changes how many existing workers may execute jobs. No threads are spawned or killed.
    ///
    /// `0` pauses new execution; jobs already running finish normally, and a worker that is
    /// already assisting a nested job may keep draining accepted work. Queued jobs wait until the
    /// budget is raised again or [`RuntimeHandle::shutdown`] lifts the pause to drain them.
    pub fn set_active_workers(&self, active: usize) -> Result<(), SubmitError> {
        if self.is_sequential() {
            return Err(SubmitError::SequentialMode);
        }
        {
            let mut state = self.shared.lock();
            if state.shutdown {
                return Err(SubmitError::Shutdown);
            }
            let active = active.min(self.shared.worker_count);
            if state.active_worker_budget == active {
                return Ok(());
            }
            state.active_worker_budget = active;
        }
        self.shared.wake.notify_all();
        Ok(())
    }

    /// Changes a group's weight and/or concurrency ceiling while jobs are running.
    pub fn set_group_budget(&self, group: GroupId, budget: GroupBudget) -> Result<(), SubmitError> {
        {
            let mut state = self.shared.lock();
            if state.shutdown {
                return Err(SubmitError::Shutdown);
            }
            state.budgets.insert(group, budget);
            let queued_keys: Vec<QueueKey> = state
                .queues
                .keys()
                .copied()
                .filter(|key| key.group == group)
                .collect();
            for (key, credit) in &mut state.credits {
                if key.group == group {
                    *credit = budget.shares;
                }
            }
            for key in queued_keys {
                state.credits.insert(key, budget.shares);
            }
        }
        self.shared.wake.notify_all();
        Ok(())
    }

    /// Current budget for a group.
    pub fn group_budget(&self, group: GroupId) -> GroupBudget {
        let state = self.shared.lock();
        Shared::budget(group, &state)
    }

    /// Stops submissions, drains accepted jobs and wakes every worker. Idempotent.
    ///
    /// A zero active-worker budget is lifted here: pausing execution must not turn shutdown into
    /// an infinite wait for jobs that were already accepted.
    pub fn shutdown(&self) -> Result<(), SubmitError> {
        {
            let mut state = self.shared.lock();
            state.shutdown = true;
            state.active_worker_budget = self.shared.worker_count;
        }
        self.shared.wake.notify_all();
        if self.shared.current_task_id().is_some() {
            return Ok(());
        }
        loop {
            let state = self.shared.lock();
            if state.finished_workers == self.shared.worker_count && state.running == 0 {
                return Ok(());
            }
            let (next, _) = self
                .shared
                .wake
                .wait_timeout(state, self.shared.config.park_timeout)
                .unwrap_or_else(|error| error.into_inner());
            drop(next);
        }
    }
}

/// A persistent pool. Dropping it shuts it down and joins every worker thread.
pub struct Runtime {
    handle: RuntimeHandle,
    workers: Vec<std::thread::JoinHandle<()>>,
}

impl Runtime {
    /// Builds the pool. In sequential mode no OS thread is created.
    pub fn new(config: RuntimeConfig) -> Result<Self, RuntimeError> {
        config.validate()?;
        let workers = config.resolved_workers();
        let shared = Arc::new(Shared::new(config.clone(), workers));
        let _ = shared.self_weak.set(Arc::downgrade(&shared));
        let mut threads: Vec<std::thread::JoinHandle<()>> = Vec::with_capacity(workers);
        for index in 0..workers {
            let worker_shared = Arc::clone(&shared);
            let thread = match std::thread::Builder::new()
                .name(format!("{}-{index}", config.thread_name))
                .spawn(move || {
                    WorkerLoop {
                        shared: worker_shared,
                        index,
                    }
                    .run()
                }) {
                Ok(thread) => thread,
                Err(error) => {
                    {
                        let mut state = shared.lock();
                        state.shutdown = true;
                    }
                    shared.wake.notify_all();
                    for worker in threads {
                        let _ = worker.join();
                    }
                    return Err(RuntimeError::Thread {
                        index,
                        message: error.to_string(),
                    });
                }
            };
            threads.push(thread);
        }
        Ok(Self {
            handle: RuntimeHandle::new(shared),
            workers: threads,
        })
    }

    /// Sequential fallback: no threads, inline execution in submission order.
    pub fn sequential() -> Result<Self, RuntimeError> {
        Self::new(RuntimeConfig::sequential())
    }

    /// Cloneable handle for nested jobs and external schedulers.
    pub fn handle(&self) -> RuntimeHandle {
        self.handle.clone()
    }
}

impl Deref for Runtime {
    type Target = RuntimeHandle;

    fn deref(&self) -> &Self::Target {
        &self.handle
    }
}

impl fmt::Debug for Runtime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Runtime")
            .field("workers", &self.handle.total_workers())
            .field("sequential", &self.handle.is_sequential())
            .finish_non_exhaustive()
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.handle.shutdown();
        if self.handle.shared.current_task_id().is_some() {
            // Siblings can depend on the permit held by this job. They drain after it returns.
            self.workers.clear();
        } else {
            for worker in self.workers.drain(..) {
                let _ = worker.join();
            }
        }
    }
}

#[derive(Default)]
struct ScopeState {
    outstanding: Mutex<usize>,
    wake: Condvar,
    first_panic: Mutex<Option<String>>,
}

impl ScopeState {
    fn lock(&self) -> MutexGuard<'_, usize> {
        self.outstanding
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn submitted(&self) {
        *self.lock() += 1;
    }

    fn finished(&self) {
        {
            let mut outstanding = self.lock();
            *outstanding = outstanding.saturating_sub(1);
        }
        self.wake.notify_all();
    }

    fn record_panic(&self, message: String) {
        let mut first = self
            .first_panic
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if first.is_none() {
            *first = Some(message);
        }
    }

    fn take_panic(&self) -> Option<String> {
        self.first_panic
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }
}

struct ScopeFinish(Arc<ScopeState>);

impl Drop for ScopeFinish {
    fn drop(&mut self) {
        self.0.finished();
    }
}

/// Borrowed-data scope. The handle is neither `Send` nor `Sync` and its lifetime is invariant.
///
/// A callee cannot shorten the scope lifetime to borrow a value that dies before the barrier.
///
/// ```compile_fail
/// use sl_worker_pool::{Runtime, Scope};
///
/// fn submit<'short>(scope: &Scope<'short>, value: &'short String) {
///     scope.spawn(move || assert!(!value.is_empty())).unwrap();
/// }
///
/// let runtime = Runtime::sequential().unwrap();
/// runtime.scope(|scope| {
///     let local = String::from("short-lived");
///     submit(scope, &local);
/// }).unwrap();
/// ```
pub struct Scope<'scope> {
    runtime: &'scope RuntimeHandle,
    state: Arc<ScopeState>,
    invariant: std::marker::PhantomData<&'scope mut &'scope ()>,
    owner_only: std::marker::PhantomData<*const ()>,
}

impl<'scope> Scope<'scope> {
    /// Runs `job` before [`RuntimeHandle::scope`] returns.
    pub fn spawn<F>(&self, job: F) -> Result<(), SubmitError>
    where
        F: FnOnce() + Send + 'scope,
    {
        self.spawn_with(TaskSpec::default(), job)
    }

    /// Runs `job` with declared task metadata.
    pub fn spawn_with<F>(&self, spec: TaskSpec, job: F) -> Result<(), SubmitError>
    where
        F: FnOnce() + Send + 'scope,
    {
        let state = self.state.clone();
        state.submitted();
        let completion = SubmissionCompletion::Barrier(ScopeFinish(state.clone()));
        let inner = state.clone();
        let erased: Box<dyn FnOnce() -> JobOutcome + Send + 'scope> = Box::new(move || {
            let result = panic::catch_unwind(AssertUnwindSafe(job));
            let failed = result.is_err();
            if let Err(payload) = result {
                inner.record_panic(panic_message(payload));
            }
            JobOutcome {
                failed,
                ..JobOutcome::default()
            }
        });
        // SAFETY: this transmute only erases `'scope` into `'static`, so it is valid when the
        // closure cannot execute after `scope` returns. The invariant holds on every path:
        // 1. Accepted jobs consume the closure and drop the shared barrier only after `run_call`
        //    has released the permit, so `scope_wait` cannot return while the job is in flight.
        // 2. If submission fails, `submit_call` destroys the rejected closure and this function's
        //    completion drops the barrier before returning the error to the caller.
        // 3. If `RunInline` executes the job, it still runs through `run_call` before `scope`
        //    can return.
        // 4. `RuntimeHandle::scope` waits for the counter to reach zero and `Scope` is
        //    !Send + !Sync and invariant in `'scope`. No other thread can hold the handle and a
        //    callee cannot make a job borrow a value that will expire before the wait.
        // 5. `ScopeState` is held by `Arc`, so all workers keep a live state even if the caller
        //    panics before the wait; the caller's panic is resumed only after draining.
        let call: JobCall = unsafe { std::mem::transmute(erased) };
        let policy = self.runtime.shared.config.submit_policy;
        self.runtime
            .shared
            .submit_call(spec, completion, call, policy)
            .map(|_| ())
    }
}

#[cfg(test)]
mod hardening_tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn concurrent_wait_edges_cannot_form_a_cycle() {
        let shared = Arc::new(Shared::new(RuntimeConfig::default(), 0));
        let barrier = Arc::new(Barrier::new(3));
        let threads: Vec<_> = [(TaskId(1), TaskId(2)), (TaskId(2), TaskId(1))]
            .into_iter()
            .map(|(a, b)| {
                let shared = shared.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    shared.record_wait(a, b)
                })
            })
            .collect();
        barrier.wait();
        assert_eq!(
            threads
                .into_iter()
                .map(|t| t.join().unwrap())
                .filter(|ok| *ok)
                .count(),
            1
        );
    }

    #[test]
    fn permit_grant_records_running_and_busy_counts_under_one_lock() {
        let shared = Arc::new(Shared::new(RuntimeConfig::default().with_workers(2), 2));
        let key = QueueKey {
            group: GroupId::PHYSICS,
            lane: Lane::Mandatory,
        };

        let worker_permit = {
            let mut state = shared.lock();
            shared
                .take_permit(&mut state, key, 0, true)
                .expect("worker permit is granted")
        };
        {
            let state = shared.lock();
            assert_eq!(state.running, 1);
            assert_eq!(state.busy_workers, 1);
            assert_eq!(state.worker_busy[0], 1);
            assert_eq!(state.running_by_group[&key.group], 1);
        }
        drop(worker_permit);

        let inline_permit = {
            let mut state = shared.lock();
            shared
                .take_permit(&mut state, key, usize::MAX, false)
                .expect("inline permit is granted")
        };
        {
            let state = shared.lock();
            assert_eq!(state.running, 1);
            assert_eq!(state.busy_workers, 0);
            assert_eq!(state.running_by_group[&key.group], 1);
        }
        drop(inline_permit);
        let state = shared.lock();
        assert_eq!(state.running, 0);
        assert_eq!(state.running_by_group[&key.group], 0);
    }

    #[test]
    fn scoped_barrier_counts_submissions_without_per_job_signals() {
        let state = Arc::new(ScopeState::default());
        state.submitted();
        state.submitted();
        assert_eq!(*state.lock(), 2);

        let completion = SubmissionCompletion::Barrier(ScopeFinish(state.clone()));
        drop(completion);
        assert_eq!(*state.lock(), 1);

        let completion = SubmissionCompletion::Barrier(ScopeFinish(state.clone()));
        drop(completion);
        assert_eq!(*state.lock(), 0);
    }

    #[test]
    fn a_panicking_payload_destructor_reports_failure_and_keeps_the_worker_alive() {
        struct PanicOnDrop;

        impl Drop for PanicOnDrop {
            fn drop(&mut self) {
                panic!("payload destructor");
            }
        }

        let runtime = Runtime::new(RuntimeConfig::default().with_workers(1)).unwrap();
        let mut borrowed = 0;
        let result = runtime.scope(|scope| {
            scope
                .spawn(|| {
                    borrowed += 1;
                    panic::panic_any(PanicOnDrop);
                })
                .unwrap();
        });
        assert_eq!(
            result,
            Err(ScopeError::TaskPanic("unknown panic payload".to_owned()))
        );
        assert_eq!(borrowed, 1);
        assert_eq!(runtime.stats().tasks_in_flight, 0);
        assert_eq!(runtime.spawn(|| 42).unwrap().wait(), Ok(42));
    }

    #[test]
    fn an_external_inline_scope_releases_its_groups_permit_while_waiting() {
        let runtime = Runtime::new(RuntimeConfig::default().with_workers(1)).unwrap();
        let group = GroupId::PHYSICS;
        runtime
            .set_group_budget(group, GroupBudget::with_in_flight(2, 1))
            .unwrap();
        let handle = runtime.handle();
        let nested = handle.clone();
        let (done, result) = std::sync::mpsc::channel();
        let caller = std::thread::spawn(move || {
            let spec = TaskSpec {
                group,
                ..TaskSpec::default()
            };
            let child_spec = spec.clone();
            let job = Job {
                spec,
                task_id: TaskId(u64::MAX),
                depth: 1,
                enqueued: Instant::now(),
                call: Box::new(move || {
                    let mut value = 0;
                    nested
                        .scope(|scope| {
                            scope.spawn_with(child_spec, || value = 42).unwrap();
                        })
                        .unwrap();
                    done.send(value).unwrap();
                    JobOutcome::default()
                }),
                completion: SubmissionCompletion::Handle(Signal::new()),
            };
            handle.shared.run_inline_job(job).unwrap();
        });
        let completed = result.recv_timeout(Duration::from_secs(3));
        if completed.is_err() {
            // Let a regression drain before failing the assertion.
            runtime
                .set_group_budget(group, GroupBudget::with_in_flight(2, 2))
                .unwrap();
        }
        caller.join().unwrap();
        assert_eq!(completed, Ok(42));
    }

    #[test]
    fn refill_ignores_unrunnable_group_credits() {
        let runnable = QueueKey {
            group: GroupId(1),
            lane: Lane::Mandatory,
        };
        let paused = QueueKey {
            group: GroupId(2),
            lane: Lane::Mandatory,
        };
        let mut state = State::default();
        state.queued_by_key.insert(runnable, 1);
        state.queued_by_key.insert(paused, 1);
        state.credits.insert(runnable, 0);
        state.credits.insert(paused, 5);
        state.budgets.insert(
            paused.group,
            GroupBudget {
                shares: 0,
                max_in_flight: 0,
            },
        );
        Shared::refill_if_needed(&mut state);
        assert!(state.credits[&runnable] > 0);
    }

    #[test]
    fn submission_after_shutdown_is_rejected_for_all_policies() {
        for config in [
            RuntimeConfig::default().with_workers(1),
            RuntimeConfig::sequential(),
        ] {
            let runtime = Runtime::new(config).unwrap();
            runtime.shutdown().unwrap();
            for policy in [
                SubmitPolicy::Block,
                SubmitPolicy::RunInline,
                SubmitPolicy::Reject,
            ] {
                assert!(matches!(
                    runtime.spawn_with_policy(TaskSpec::default(), policy, || ()),
                    Err(SubmitError::Shutdown)
                ));
            }
        }
    }
}
