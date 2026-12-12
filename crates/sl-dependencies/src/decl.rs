//! Declarations consumed by [`crate::graph::DependencyGraph`].
//!
//! A system declares every resource it touches and where it is allowed to run. The graph
//! derives precedence from explicit dependencies and from conflicting accesses; it never
//! grants undeclared access. Actual memory safety must still come from typed borrows in the
//! resource architecture.

use crate::ids::{ResourceId, SystemId};

/// One declared access mode. `Write` permits reading and writing; `Read` permits only reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AccessMode {
    Read,
    Write,
}

impl AccessMode {
    /// Two accesses conflict unless both are reads.
    pub const fn conflicts_with(self, other: Self) -> bool {
        matches!((self, other), (Self::Write, _) | (_, Self::Write))
    }
}

/// Registered resource name for diagnostics. Ownership of the state stays outside this crate.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ResourceDecl {
    pub id: ResourceId,
    pub name: &'static str,
}

impl ResourceDecl {
    pub const fn new(id: ResourceId, name: &'static str) -> Self {
        Self { id, name }
    }
}

/// Thread on which a system is allowed to execute.
///
/// [`ExecutionContext::Owner`] is for the authoritative/owner thread (plugins and CLR-backed
/// code belong here). Such a system is never placed in a worker stage; the boundary scope in
/// [`crate::boundary`] also prevents a worker executor from starting it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ExecutionContext {
    Worker,
    Owner,
}

impl ExecutionContext {
    pub const fn is_owner(self) -> bool {
        matches!(self, Self::Owner)
    }
}

/// One resource access in a [`SystemDecl`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceAccess {
    pub resource: ResourceId,
    pub mode: AccessMode,
}

impl ResourceAccess {
    pub const fn new(resource: ResourceId, mode: AccessMode) -> Self {
        Self { resource, mode }
    }

    pub const fn read(resource: ResourceId) -> Self {
        Self::new(resource, AccessMode::Read)
    }

    pub const fn write(resource: ResourceId) -> Self {
        Self::new(resource, AccessMode::Write)
    }
}

/// Complete, immutable declaration of a system.
///
/// `dependencies` are system ids that must finish before this one starts. Duplicate and
/// conflicting declarations are rejected when the graph is built rather than silently fixed.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SystemDecl {
    pub id: SystemId,
    pub name: &'static str,
    pub context: ExecutionContext,
    pub accesses: Vec<ResourceAccess>,
    pub dependencies: Vec<SystemId>,
}

impl SystemDecl {
    pub fn new(
        id: SystemId,
        name: &'static str,
        context: ExecutionContext,
        accesses: Vec<ResourceAccess>,
        dependencies: Vec<SystemId>,
    ) -> Self {
        Self {
            id,
            name,
            context,
            accesses,
            dependencies,
        }
    }
}
