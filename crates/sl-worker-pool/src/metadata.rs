//! Declarative task metadata for external dependency graphs and adaptive budgets.
//!
//! The worker pool does not build a dependency DAG. It accepts the declarations so that the
//! scheduler agent can describe reads, writes and dependencies without changing the backend.

use std::fmt;

/// Symbolic group used for budget accounting. Groups do not own CPU cores.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct GroupId(pub u16);

impl GroupId {
    /// Tick-critical work; never throttled below other groups by default.
    pub const MANDATORY: Self = Self(0);
    /// Cosmetic/background work; throttled first under load.
    pub const OPTIONAL: Self = Self(1);
    /// Physics and other numeric preparation work.
    pub const PHYSICS: Self = Self(2);
    /// Serialization and replication preparation.
    pub const REPLICATION: Self = Self(3);
}

/// Relative priority inside a group.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Lane {
    /// Work on the authoritative tick path.
    #[default]
    Mandatory,
    /// Work that may wait for spare capacity.
    Optional,
}

/// Symbolic resource key. Meaning is defined by the dependency-graph owner.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ResourceId(pub u64);

/// Stable identity for a job, assigned by the pool.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TaskId(pub u64);

impl fmt::Display for TaskId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

/// Weighted execution allowance for a group.
///
/// `shares` is a weighted fairness credit, not a thread count. `max_in_flight == 0` means
/// unlimited; otherwise no more than that many jobs from the group run concurrently.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GroupBudget {
    pub shares: u32,
    pub max_in_flight: usize,
}

impl GroupBudget {
    /// A paused group with unlimited concurrency when resumed later.
    pub const PAUSED: Self = Self {
        shares: 0,
        max_in_flight: 0,
    };

    /// Builder with unlimited concurrency.
    pub const fn new(shares: u32) -> Self {
        Self {
            shares,
            max_in_flight: 0,
        }
    }

    /// Builder with an explicit concurrency cap.
    pub const fn with_in_flight(shares: u32, max_in_flight: usize) -> Self {
        Self {
            shares,
            max_in_flight,
        }
    }
}

/// Default budget for a well-known group. Unknown groups get one share.
pub const fn default_group_budget(group: GroupId) -> GroupBudget {
    match group.0 {
        0 => GroupBudget::new(4),
        1 => GroupBudget::new(1),
        2 => GroupBudget::new(2),
        3 => GroupBudget::new(2),
        _ => GroupBudget::new(1),
    }
}

/// Metadata accepted by `spawn_with` and `scope.spawn_with`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskSpec {
    pub group: GroupId,
    pub lane: Lane,
    /// Declared read set; the pool records it but does not infer ordering from it.
    pub reads: Vec<ResourceId>,
    /// Declared write set; the dependency-graph owner must use it to avoid conflicts.
    pub writes: Vec<ResourceId>,
    /// Declared dependencies; execution order is the caller's responsibility.
    pub depends_on: Vec<TaskId>,
    /// Caller's estimate of payload bytes held by this queued job.
    ///
    /// The pool never inspects the closure. `0` means the caller accepts the task-count-only
    /// queue contract; with a configured byte budget a larger estimate is enforced at admission.
    pub estimated_bytes: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_named_groups() {
        assert_eq!(default_group_budget(GroupId::MANDATORY).shares, 4);
        assert_eq!(default_group_budget(GroupId::OPTIONAL).shares, 1);
        assert_eq!(default_group_budget(GroupId(99)).shares, 1);
        assert_eq!(TaskSpec::default().group, GroupId::MANDATORY);
        assert_eq!(TaskSpec::default().lane, Lane::Mandatory);
    }
}
