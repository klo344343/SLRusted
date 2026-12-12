//! Reasons why two systems cannot share a parallel stage.

use std::fmt;

use crate::decl::{AccessMode, ExecutionContext};
use crate::ids::{ResourceId, SystemId};

/// A single concrete obstruction to parallel execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockReason {
    /// One system must finish before the other; `path` goes from the earlier to the later one.
    ///
    /// The path follows explicit dependency edges only. Resource conflicts are reported
    /// separately; they forbid sharing a stage but never create a synthetic DAG edge.
    ExplicitDependency { path: Vec<SystemId> },
    /// Both systems touch the same resource and at least one of them writes it.
    ResourceConflict {
        resource: ResourceId,
        first: AccessMode,
        second: AccessMode,
    },
    /// At least one system may only run on the owner thread.
    OwnerThreadOnly { system: SystemId },
    /// Stage separation forced by another system, not by a direct dependency between the pair.
    StageSeparation {
        earlier_stage: usize,
        later_stage: usize,
        caused_by: Vec<SystemId>,
    },
}

impl fmt::Display for BlockReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExplicitDependency { path } => {
                write!(f, "explicit dependency path {path:?}")
            }
            Self::ResourceConflict {
                resource,
                first,
                second,
            } => write!(f, "{resource}: {first:?} vs {second:?} conflict"),
            Self::OwnerThreadOnly { system } => write!(f, "{system} is owner-thread only"),
            Self::StageSeparation {
                earlier_stage,
                later_stage,
                caused_by,
            } => write!(
                f,
                "stages {earlier_stage} and {later_stage} separated by {caused_by:?}"
            ),
        }
    }
}

/// All obstructions for one pair of systems.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairDiagnostic {
    pub first: SystemId,
    pub second: SystemId,
    pub reasons: Vec<BlockReason>,
}

/// Human-readable execution context for diagnostics.
pub fn describe_context(context: ExecutionContext) -> &'static str {
    match context {
        ExecutionContext::Worker => "worker",
        ExecutionContext::Owner => "owner-thread",
    }
}
