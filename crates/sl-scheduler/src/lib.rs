//! Adaptive scheduler policy engine.
//!
//! The crate is deliberately free of threads and I/O ownership. The owner supplies
//! monotonic timestamps, worker state, task requests and measured completions;
//! the engine returns deterministic admission decisions and diagnostics.
//!
//! Invariants:
//! - no task is skipped, dropped or force-stopped;
//! - mandatory tasks are admitted before optional work when a worker slot exists;
//! - dependency order always wins over priority order;
//! - at most one control actuator changes per decision window;
//! - external capacity and policy changes are applied only on decision boundaries.

pub mod capacity;
pub mod cost;
pub mod engine;
pub mod policy;
pub mod types;

pub use capacity::{
    CpuCapacity, DetectedCapacity, EffectiveCapacity, ExternalCpuBudget,
    LIMIT_AFFINITY_APPROXIMATE, LIMIT_CGROUP_UNREADABLE, LIMIT_HYBRID_WEIGHTS_UNKNOWN,
    LIMIT_SMT_TOPOLOGY_UNKNOWN, LIMIT_TOPOLOGY_UNREADABLE,
};
pub use cost::{CostEstimate, CostModel};
pub use engine::{AdaptiveScheduler, Decision};
pub use policy::{ControlBounds, Controller, FixedPolicy, Health, PolicyConfig, PolicyMode};
pub use types::{
    Admission, BudgetChangeReason, Completion, ConfigError, Deadline, DeadlineKind, DeferReason,
    Deferral, Diagnostic, Fraction, Priority, SchedulerInput, SubsystemId, TaskId, TaskKind,
    TaskRequest, Timestamp, WorkerSnapshot,
};
