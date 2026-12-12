//! Lock-free counters exposed as a consistent snapshot.
//!
//! Cumulative counters are monotonic since pool construction. Gauge fields are read under the
//! runtime state lock; concurrent snapshots can observe values from slightly different instants,
//! but no field is torn.

use std::sync::atomic::{AtomicU64, Ordering};

/// Cumulative runtime measurements. Durations are nanoseconds summed over all jobs.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RuntimeStats {
    /// Persistent OS threads created for this pool.
    pub workers_total: usize,
    /// Workers currently executing at least one job, including work-assisted joins.
    pub workers_active: usize,
    /// Workers waiting on the runtime condvar.
    pub workers_parked: usize,
    /// Maximum number of workers allowed to take new jobs.
    pub active_worker_budget: usize,
    /// Jobs holding an admission permit. Can exceed `workers_active` during nested assist.
    pub tasks_in_flight: usize,
    pub tasks_submitted: u64,
    pub tasks_executed: u64,
    pub tasks_failed: u64,
    pub tasks_rejected: u64,
    /// Number of times a submission found the bounded queue full.
    pub overloads: u64,
    /// Successful steals from another worker's deque.
    pub steals: u64,
    /// Steal attempts that returned `Empty` or `Retry`.
    pub failed_steals: u64,
    /// Jobs executed on the submitting thread because of `SubmitPolicy::RunInline`.
    pub inline_executions: u64,
    /// Accepted jobs with nesting depth greater than one.
    pub nested_tasks: u64,
    pub queue_depth: usize,
    /// Estimated bytes held in queued jobs. `0` means the byte budget is disabled.
    pub queued_bytes: usize,
    pub queue_byte_budget: usize,
    pub queue_wait_ns_total: u64,
    pub execution_ns_total: u64,
    /// Inclusive wall time of jobs dequeued by workers; nested jobs may overlap their parent.
    pub worker_execution_ns_total: u64,
    /// Wall time workers held at least one job, including nested waits and in-progress jobs.
    /// Nested jobs on the same worker are counted once. This is not thread CPU time.
    pub worker_occupied_ns_total: u64,
    /// Per-worker cumulative occupied wall time, in stable worker-index order.
    pub worker_occupied_ns: Vec<u64>,
    /// Inclusive wall time of submissions executed inline, including inline nested jobs.
    pub inline_execution_ns_total: u64,
    /// Wall time inside scoped joins, including worker assistance in nested scopes.
    pub scope_join_ns_total: u64,
    pub scope_joins: u64,
    pub worker_idle_ns_total: u64,
    pub shutdown: bool,
}

#[derive(Default)]
pub(crate) struct Metrics {
    submitted: AtomicU64,
    executed: AtomicU64,
    failed: AtomicU64,
    rejected: AtomicU64,
    overloads: AtomicU64,
    steals: AtomicU64,
    failed_steals: AtomicU64,
    inline_executions: AtomicU64,
    nested_tasks: AtomicU64,
    queue_wait_ns: AtomicU64,
    execution_ns: AtomicU64,
    worker_execution_ns: AtomicU64,
    inline_execution_ns: AtomicU64,
    scope_join_ns: AtomicU64,
    scope_joins: AtomicU64,
    worker_idle_ns: AtomicU64,
}

impl Metrics {
    pub(crate) fn add(&self, counter: Metric, value: u64) {
        let target = match counter {
            Metric::Submitted => &self.submitted,
            Metric::Executed => &self.executed,
            Metric::Failed => &self.failed,
            Metric::Rejected => &self.rejected,
            Metric::Overloads => &self.overloads,
            Metric::Steals => &self.steals,
            Metric::FailedSteals => &self.failed_steals,
            Metric::InlineExecutions => &self.inline_executions,
            Metric::NestedTasks => &self.nested_tasks,
            Metric::QueueWaitNs => &self.queue_wait_ns,
            Metric::ExecutionNs => &self.execution_ns,
            Metric::WorkerExecutionNs => &self.worker_execution_ns,
            Metric::InlineExecutionNs => &self.inline_execution_ns,
            Metric::ScopeJoinNs => &self.scope_join_ns,
            Metric::ScopeJoins => &self.scope_joins,
            Metric::WorkerIdleNs => &self.worker_idle_ns,
        };
        target.fetch_add(value, Ordering::Relaxed);
    }

    pub(crate) fn snapshot(&self, mut stats: RuntimeStats) -> RuntimeStats {
        stats.tasks_submitted = self.submitted.load(Ordering::Relaxed);
        stats.tasks_executed = self.executed.load(Ordering::Relaxed);
        stats.tasks_failed = self.failed.load(Ordering::Relaxed);
        stats.tasks_rejected = self.rejected.load(Ordering::Relaxed);
        stats.overloads = self.overloads.load(Ordering::Relaxed);
        stats.steals = self.steals.load(Ordering::Relaxed);
        stats.failed_steals = self.failed_steals.load(Ordering::Relaxed);
        stats.inline_executions = self.inline_executions.load(Ordering::Relaxed);
        stats.nested_tasks = self.nested_tasks.load(Ordering::Relaxed);
        stats.queue_wait_ns_total = self.queue_wait_ns.load(Ordering::Relaxed);
        stats.execution_ns_total = self.execution_ns.load(Ordering::Relaxed);
        stats.worker_execution_ns_total = self.worker_execution_ns.load(Ordering::Relaxed);
        stats.inline_execution_ns_total = self.inline_execution_ns.load(Ordering::Relaxed);
        stats.scope_join_ns_total = self.scope_join_ns.load(Ordering::Relaxed);
        stats.scope_joins = self.scope_joins.load(Ordering::Relaxed);
        stats.worker_idle_ns_total = self.worker_idle_ns.load(Ordering::Relaxed);
        stats
    }
}

pub(crate) enum Metric {
    Submitted,
    Executed,
    Failed,
    Rejected,
    Overloads,
    Steals,
    FailedSteals,
    InlineExecutions,
    NestedTasks,
    QueueWaitNs,
    ExecutionNs,
    WorkerExecutionNs,
    InlineExecutionNs,
    ScopeJoinNs,
    ScopeJoins,
    WorkerIdleNs,
}
