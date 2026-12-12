//! Shared value types for the scheduling policy.
//!
//! The engine never reads a clock itself: the owner supplies [`Timestamp`] values from its
//! monotonic clock. That keeps a whole policy run reproducible in tests and prevents a policy
//! decision from depending on wall-clock drift between threads.

use std::fmt;
use std::time::Duration;

/// A monotonic timestamp in microseconds from an owner-defined epoch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(u64);

impl Timestamp {
    /// Wraps a microsecond count. Overflow of `Instant`-like clocks is the owner's concern.
    #[must_use]
    pub const fn from_micros(value: u64) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Returns the time from `earlier` to `self`, saturating on an inverted clock.
    #[must_use]
    pub fn elapsed_since(self, earlier: Self) -> Duration {
        Duration::from_micros(self.0.saturating_sub(earlier.0))
    }

    /// Adds a duration, returning `None` instead of wrapping.
    #[must_use]
    pub fn checked_add(self, duration: Duration) -> Option<Self> {
        self.0.checked_add(micros(duration)).map(Self)
    }
}

/// Converts a duration to microseconds, saturating rather than truncating a huge value.
#[must_use]
pub fn micros(duration: Duration) -> u64 {
    duration.as_micros().min(u64::MAX as u128) as u64
}

/// Fixed-point fraction with `1_000_000` meaning `1.0`.
///
/// Integer arithmetic keeps CPU-quota and share calculations identical on Windows and Linux.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fraction(u32);

impl Fraction {
    pub const ZERO: Self = Self(0);
    pub const ONE: Self = Self(1_000_000);

    #[must_use]
    pub const fn from_micros(value: u32) -> Self {
        Self(if value > 1_000_000 { 1_000_000 } else { value })
    }

    #[must_use]
    pub const fn from_permille(value: u32) -> Self {
        Self::from_micros(value.saturating_mul(1_000))
    }

    #[must_use]
    pub const fn from_percent(value: u32) -> Self {
        Self::from_micros(value.saturating_mul(10_000))
    }

    /// Saturating ratio; a zero denominator is treated as zero, never as infinity.
    #[must_use]
    pub const fn from_ratio(numerator: u64, denominator: u64) -> Self {
        if denominator == 0 {
            return Self::ZERO;
        }
        let scaled = numerator as u128 * 1_000_000u128 / denominator as u128;
        Self(
            (if scaled > 1_000_000 {
                1_000_000
            } else {
                scaled
            }) as u32,
        )
    }

    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }

    #[must_use]
    pub const fn complement(self) -> Self {
        Self(1_000_000 - self.0)
    }

    #[must_use]
    pub const fn saturating_add(self, other: Self) -> Self {
        Self::from_micros(self.0.saturating_add(other.0))
    }

    #[must_use]
    pub const fn saturating_sub(self, other: Self) -> Self {
        Self(self.0.saturating_sub(other.0))
    }

    /// Multiplies an integer value, saturating on overflow.
    #[must_use]
    pub fn mul_u64(self, value: u64) -> u64 {
        ((value as u128 * self.0 as u128) / 1_000_000u128).min(u64::MAX as u128) as u64
    }

    /// Multiplies a fraction by another fraction without floating point.
    #[must_use]
    pub const fn mul_fraction(self, other: Self) -> Self {
        Self(((self.0 as u64 * other.0 as u64) / 1_000_000u64) as u32)
    }
}

impl fmt::Display for Fraction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:06}", self.0 / 1_000_000, self.0 % 1_000_000)
    }
}

/// Scheduling priority. Lower rank runs first; the names are stable policy inputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    Critical,
    High,
    Normal,
    Background,
}

impl Priority {
    #[must_use]
    pub const fn rank(self) -> usize {
        match self {
            Self::Critical => 0,
            Self::High => 1,
            Self::Normal => 2,
            Self::Background => 3,
        }
    }

    #[must_use]
    pub const fn from_rank(rank: usize) -> Option<Self> {
        match rank {
            0 => Some(Self::Critical),
            1 => Some(Self::High),
            2 => Some(Self::Normal),
            3 => Some(Self::Background),
            _ => None,
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Critical => "Critical",
            Self::High => "High",
            Self::Normal => "Normal",
            Self::Background => "Background",
        }
    }
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Symbolic subsystem identifier. The integrator owns the numbering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SubsystemId(pub u16);

impl SubsystemId {
    #[must_use]
    pub const fn new(value: u16) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn get(self) -> u16 {
        self.0
    }
}

impl fmt::Display for SubsystemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "subsystem {}", self.0)
    }
}

/// Cost-accounting key for a kind of task; several subsystems can share one kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskKind(pub u16);

impl TaskKind {
    #[must_use]
    pub const fn new(value: u16) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn get(self) -> u16 {
        self.0
    }
}

impl fmt::Display for TaskKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "task-kind {}", self.0)
    }
}

/// Stable task identity chosen by the queue owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskId(pub u64);

impl TaskId {
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "task {}", self.0)
    }
}

/// Whether a missed deadline can be recovered by deferring, or is a correctness boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeadlineKind {
    Soft,
    Hard,
}

/// A deadline expressed on the owner's monotonic timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deadline {
    pub at: Timestamp,
    pub kind: DeadlineKind,
}

impl Deadline {
    #[must_use]
    pub const fn soft(at: Timestamp) -> Self {
        Self {
            at,
            kind: DeadlineKind::Soft,
        }
    }

    #[must_use]
    pub const fn hard(at: Timestamp) -> Self {
        Self {
            at,
            kind: DeadlineKind::Hard,
        }
    }

    /// Time left until the deadline; zero once it has passed.
    #[must_use]
    pub fn slack(self, now: Timestamp) -> Duration {
        self.at
            .elapsed_since(Timestamp::from_micros(now.get().min(self.at.get())))
    }

    #[must_use]
    pub const fn is_hard(self) -> bool {
        matches!(self.kind, DeadlineKind::Hard)
    }
}

/// A queued task declaration. The engine never holds the task's data or state snapshot.
///
/// `depends_on` and `conflict_key` encode the owner's dependency graph. The engine only orders
/// declarations; the owner still owns all state mutations and must reject a task whose
/// serialized phase forbids execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskRequest {
    pub id: TaskId,
    pub subsystem: SubsystemId,
    pub kind: TaskKind,
    pub priority: Priority,
    /// Mandatory tasks are never dropped or indefinitely deferred to improve a TPS metric.
    pub mandatory: bool,
    pub deadline: Option<Deadline>,
    pub enqueued_at: Timestamp,
    /// Tasks that must be admitted earlier in the same window, or already committed.
    pub depends_on: Vec<TaskId>,
    /// Tasks with the same non-null key are never admitted in the same window.
    pub conflict_key: Option<u64>,
    /// Owner-owned epoch/phase; the engine compares it for equality, never interprets it.
    pub epoch: u64,
}

impl TaskRequest {
    #[must_use]
    pub fn new(
        id: TaskId,
        subsystem: SubsystemId,
        kind: TaskKind,
        priority: Priority,
        mandatory: bool,
        deadline: Option<Deadline>,
        enqueued_at: Timestamp,
    ) -> Self {
        Self {
            id,
            subsystem,
            kind,
            priority,
            mandatory,
            deadline,
            enqueued_at,
            depends_on: Vec::new(),
            conflict_key: None,
            epoch: 0,
        }
    }

    #[must_use]
    pub fn wait(&self, now: Timestamp) -> Duration {
        now.elapsed_since(self.enqueued_at)
    }
}

/// Measured completion reported by the owner after a task finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Completion {
    pub id: TaskId,
    pub subsystem: SubsystemId,
    pub kind: TaskKind,
    /// Wall time spent executing the task, not a prediction.
    pub duration: Duration,
    /// CPU time consumed by the task across all workers. `None` means the owner could not
    /// measure it; the wall duration is then used as a conservative upper bound.
    pub cpu_duration: Option<Duration>,
    /// Wall time the task spent waiting in the owner's queue before it started.
    pub wait: Duration,
}

/// Worker-pool state supplied by the owner; the engine does not create or drive threads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkerSnapshot {
    pub total: usize,
    pub busy: usize,
}

impl WorkerSnapshot {
    #[must_use]
    pub const fn new(total: usize, busy: usize) -> Self {
        Self { total, busy }
    }

    /// Free workers, clamped so malformed input can never underflow.
    #[must_use]
    pub const fn free(self) -> usize {
        self.total.saturating_sub(self.busy)
    }
}

/// One policy observation. All values are measured or supplied by the owner.
#[derive(Clone, Copy, Debug)]
pub struct SchedulerInput<'a> {
    pub now: Timestamp,
    pub queue: &'a [TaskRequest],
    pub completions: &'a [Completion],
    /// Task ids whose state changes were already committed before this window.
    pub committed: &'a [TaskId],
    pub workers: WorkerSnapshot,
    /// Owner-loop busy time since the previous decision, used only as pressure evidence.
    pub tick_duration: Duration,
    pub deadline_misses: u32,
    /// Contention on peripheral locks; high lock wait never justifies more Rust workers.
    pub lock_wait: Duration,
}

/// Why a task was not admitted in this window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeferReason {
    WorkerLimit,
    BudgetExhausted,
    SubsystemCap,
    QueueOverflow,
    Emergency,
    Degraded,
    UnknownCostProbeLimit,
    ClockRegression,
    DuplicateTaskId,
    DependencyUnavailable,
    DependencyCycle,
    ConflictKey,
    Suspended,
}

impl fmt::Display for DeferReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::WorkerLimit => "no free worker slot",
            Self::BudgetExhausted => "priority-class budget exhausted",
            Self::SubsystemCap => "subsystem share cap reached",
            Self::QueueOverflow => "owner queue above configured bound",
            Self::Emergency => "emergency mode defers optional work",
            Self::Degraded => "degraded mode defers Background optional work",
            Self::UnknownCostProbeLimit => "probe budget for unmeasured tasks exhausted",
            Self::ClockRegression => "owner clock moved backwards",
            Self::DuplicateTaskId => "duplicate task id in queue snapshot",
            Self::DependencyUnavailable => "dependency is neither queued nor committed",
            Self::DependencyCycle => "dependency cycle in queue snapshot",
            Self::ConflictKey => "conflicting task already admitted in this window",
            Self::Suspended => "external coordinator suspended this instance",
        };
        f.write_str(text)
    }
}

/// A deferred task with an auditable reason. Deferral is not cancellation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deferral {
    pub id: TaskId,
    pub subsystem: SubsystemId,
    pub reason: DeferReason,
}

/// An admitted task. `sequence` is the deterministic order for owner-side commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admission {
    pub request: TaskRequest,
    pub effective_priority: Priority,
    /// Measured CPU-cost estimate, or zero for a bounded unknown-cost probe.
    pub estimated_ns: u64,
    pub sequence: usize,
}

/// Structural reason for a budget or worker adjustment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetChangeReason {
    Pressure,
    Recovery,
    Idle,
    RateLimit,
    External,
    Fixed,
    BoundedHybrid,
    LockContention,
}

impl fmt::Display for BudgetChangeReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::Pressure => "confirmed pressure exceeded the degradation threshold",
            Self::Recovery => "pressure stayed below the recovery threshold",
            Self::Idle => "no demand during the idle window",
            Self::RateLimit => "rate limiter capped the actuator step",
            Self::External => "external CPU budget changed",
            Self::Fixed => "fixed policy holds the operator budget",
            Self::BoundedHybrid => "bounded hybrid policy clamped the actuator",
            Self::LockContention => "lock contention prevents worker growth",
        };
        f.write_str(text)
    }
}

/// Explainable scheduler event. The owner can log or export these without inspecting internals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Diagnostic {
    ModeChanged {
        from: super::PolicyMode,
        to: super::PolicyMode,
    },
    BudgetChanged {
        from: Fraction,
        to: Fraction,
        reason: BudgetChangeReason,
    },
    WorkersChanged {
        from: usize,
        to: usize,
        reason: BudgetChangeReason,
    },
    HealthChanged {
        from: super::Health,
        to: super::Health,
        pressure: Fraction,
        subsystem: Option<SubsystemId>,
    },
    OverloadSource {
        subsystem: SubsystemId,
        overrun_ns: u64,
        wait_ns: u64,
    },
    DeadlineAtRisk {
        id: TaskId,
        subsystem: SubsystemId,
        remaining_micros: u64,
    },
    MandatoryOverrun {
        id: TaskId,
        subsystem: SubsystemId,
        estimated_ns: u64,
    },
    MandatoryDeferred {
        id: TaskId,
        subsystem: SubsystemId,
        reason: DeferReason,
    },
    StarvationGuard {
        id: TaskId,
        subsystem: SubsystemId,
        wait_micros: u64,
    },
    UnknownCostProbe {
        id: TaskId,
        kind: TaskKind,
    },
    CostOutlierClamped {
        id: TaskId,
        kind: TaskKind,
        measured_ns: u64,
        accepted_ns: u64,
    },
    CostExpired {
        kind: TaskKind,
        last_observed_ns: u64,
    },
    DependencyCycle {
        id: TaskId,
    },
    UnknownCompletion {
        id: TaskId,
    },
    Cooldown {
        wanted_change: BudgetChangeReason,
    },
    PressureSpikeHeld {
        pressure: Fraction,
    },
    ExternalBudget {
        revision: u64,
        fraction: Fraction,
    },
    ExternalBudgetRemoved {
        revision: u64,
    },
    ExternalBudgetStale {
        revision: u64,
        age_micros: u64,
    },
    CapacityChanged {
        from_core_micros: u32,
        to_core_micros: u32,
    },
    CapacityLimited {
        reason: &'static str,
    },
    QueueOverflow {
        depth: usize,
        limit: usize,
    },
    ClockRegression {
        from: Timestamp,
        to: Timestamp,
    },
    InvalidWorkerCount {
        total: usize,
        busy: usize,
    },
    DuplicateTask {
        id: TaskId,
    },
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ModeChanged { from, to } => write!(f, "policy mode {from} -> {to}"),
            Self::BudgetChanged { from, to, reason } => {
                write!(f, "budget {from} -> {to}: {reason}")
            }
            Self::WorkersChanged { from, to, reason } => {
                write!(f, "worker quota {from} -> {to}: {reason}")
            }
            Self::HealthChanged {
                from,
                to,
                pressure,
                subsystem,
            } => write!(
                f,
                "health {from} -> {to} at pressure {pressure}; source {}",
                subsystem.map_or_else(|| "none".to_owned(), |s| s.to_string())
            ),
            Self::OverloadSource {
                subsystem,
                overrun_ns,
                wait_ns,
            } => write!(
                f,
                "{subsystem} overrun {overrun_ns} ns and wait {wait_ns} ns"
            ),
            Self::DeadlineAtRisk {
                id,
                subsystem,
                remaining_micros,
            } => write!(
                f,
                "{id} in {subsystem} has {remaining_micros} us left to its deadline"
            ),
            Self::MandatoryOverrun {
                id,
                subsystem,
                estimated_ns,
            } => write!(
                f,
                "mandatory {id} in {subsystem} admitted with {estimated_ns} ns overrun"
            ),
            Self::MandatoryDeferred {
                id,
                subsystem,
                reason,
            } => write!(f, "mandatory {id} in {subsystem} deferred: {reason}"),
            Self::StarvationGuard {
                id,
                subsystem,
                wait_micros,
            } => write!(
                f,
                "starvation guard admitted {id} in {subsystem} after {wait_micros} us"
            ),
            Self::UnknownCostProbe { id, kind } => {
                write!(f, "bounded unknown-cost probe for {id} ({kind})")
            }
            Self::CostOutlierClamped {
                id,
                kind,
                measured_ns,
                accepted_ns,
            } => write!(
                f,
                "clamped outlier for {id} ({kind}) from {measured_ns} ns to {accepted_ns} ns"
            ),
            Self::CostExpired {
                kind,
                last_observed_ns,
            } => write!(f, "cost for {kind} expired since {last_observed_ns} ns"),
            Self::DependencyCycle { id } => write!(f, "dependency cycle near {id}"),
            Self::UnknownCompletion { id } => write!(f, "completion for unknown {id} ignored"),
            Self::Cooldown { wanted_change } => {
                write!(f, "change held by cooldown: {wanted_change}")
            }
            Self::PressureSpikeHeld { pressure } => {
                write!(f, "single pressure spike {pressure} held for confirmation")
            }
            Self::ExternalBudget { revision, fraction } => {
                write!(f, "external CPU budget revision {revision} = {fraction}")
            }
            Self::ExternalBudgetRemoved { revision } => {
                write!(f, "external CPU budget removed at revision {revision}")
            }
            Self::ExternalBudgetStale {
                revision,
                age_micros,
            } => write!(
                f,
                "external CPU budget revision {revision} has not been refreshed for {age_micros} us"
            ),
            Self::CapacityChanged {
                from_core_micros,
                to_core_micros,
            } => write!(
                f,
                "capacity {from_core_micros} -> {to_core_micros} core microunits"
            ),
            Self::CapacityLimited { reason } => write!(f, "capacity detection limited: {reason}"),
            Self::QueueOverflow { depth, limit } => {
                write!(f, "queue depth {depth} exceeds limit {limit}")
            }
            Self::ClockRegression { from, to } => {
                write!(
                    f,
                    "clock regressed from {} us to {} us",
                    from.get(),
                    to.get()
                )
            }
            Self::InvalidWorkerCount { total, busy } => {
                write!(f, "invalid worker snapshot {busy} busy of {total} total")
            }
            Self::DuplicateTask { id } => write!(f, "duplicate queued {id} ignored"),
        }
    }
}

/// Configuration error for operator-supplied policy values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    EmptyFraction,
    ZeroWindow,
    ZeroBudget,
    InvalidThreshold,
    ZeroQueueLimit,
    InvalidBounds,
    ZeroWindows,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::EmptyFraction => "fraction must be greater than zero",
            Self::ZeroWindow => "decision interval must be non-zero",
            Self::ZeroBudget => "budget must be greater than zero",
            Self::InvalidThreshold => "recovery threshold must be below degradation threshold",
            Self::ZeroQueueLimit => "queue limit must be greater than zero",
            Self::InvalidBounds => "actuator bounds or cost limits are inconsistent",
            Self::ZeroWindows => "idle and recovery windows must be greater than zero",
        };
        f.write_str(text)
    }
}

impl std::error::Error for ConfigError {}
