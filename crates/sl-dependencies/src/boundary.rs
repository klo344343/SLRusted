//! Executor-boundary checks for undeclared resource access.
//!
//! This is an accounting guard, not a memory-safety primitive. The caller must still route
//! every real read/write through this scope and use typed borrows or prepared data owned by
//! the resource architecture. Scopes borrow the graph they were built from, so a scope cannot
//! outlive the graph build it validates. `OwnerScope` is `!Send` and additionally requires an
//! [`OwnerToken`] created on the current thread.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::marker::PhantomData;
use std::thread::{ThreadId, current};

use crate::decl::{AccessMode, ExecutionContext, SystemDecl};
use crate::graph::DependencyGraph;
use crate::ids::{ResourceId, SystemId};

/// A runtime access that the declarations did not allow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccessViolation {
    UnknownSystem(SystemId),
    /// Worker executor tried to start a system restricted to the owner thread.
    WrongContext {
        system: SystemId,
        required: ExecutionContext,
        attempted: ExecutionContext,
    },
    /// An owner scope was requested from a thread other than the token's owner thread.
    WrongOwnerThread {
        system: SystemId,
    },
    /// The system touched a resource it never declared.
    Undeclared {
        system: SystemId,
        resource: ResourceId,
        attempt: AccessMode,
    },
    /// The system declared `Read` but attempted `Write`.
    ModeMismatch {
        system: SystemId,
        resource: ResourceId,
        declared: AccessMode,
        attempt: AccessMode,
    },
}

impl fmt::Display for AccessViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownSystem(id) => write!(f, "unknown {id}"),
            Self::WrongContext {
                system,
                required,
                attempted,
            } => write!(f, "{system} requires {required:?}, got {attempted:?}"),
            Self::WrongOwnerThread { system } => {
                write!(f, "{system} requires the token's owner thread")
            }
            Self::Undeclared {
                system,
                resource,
                attempt,
            } => write!(f, "{system} performed undeclared {attempt:?} on {resource}"),
            Self::ModeMismatch {
                system,
                resource,
                declared,
                attempt,
            } => write!(
                f,
                "{system} declared {declared:?} but attempted {attempt:?} on {resource}"
            ),
        }
    }
}

impl Error for AccessViolation {}

/// What a scope actually observed, reported when it finishes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageReport {
    pub system: SystemId,
    /// Effective modes: `Write` dominates `Read` for the same resource.
    pub observed: Vec<(ResourceId, AccessMode)>,
    /// Declared resources that were never touched (over-declaration is safe but limits
    /// parallelism).
    pub declared_but_unused: Vec<ResourceId>,
}

impl UsageReport {
    pub fn all_declared_used(&self) -> bool {
        self.declared_but_unused.is_empty()
    }
}

/// Proof of execution on a particular thread. Construct it once on the owner thread and keep
/// it there; the `!Send` marker prevents moving it into a worker.
#[derive(Debug)]
pub struct OwnerToken {
    thread: ThreadId,
    _not_send: PhantomData<*mut ()>,
}

impl Default for OwnerToken {
    fn default() -> Self {
        Self::new()
    }
}

impl OwnerToken {
    pub fn new() -> Self {
        Self {
            thread: current().id(),
            _not_send: PhantomData,
        }
    }

    /// Whether this token belongs to the calling thread.
    pub fn is_current_thread(&self) -> bool {
        self.thread == current().id()
    }
}

/// Boundary scope for one worker-side system. Deliberately not `Clone`: each execution gets
/// exactly one scope whose observed accesses are consumed once by [`Self::finish`].
#[derive(Debug)]
pub struct AccessScope<'g> {
    graph: &'g DependencyGraph,
    system: SystemId,
    expected: BTreeMap<ResourceId, AccessMode>,
    observed: BTreeMap<ResourceId, AccessMode>,
}

impl<'g> AccessScope<'g> {
    /// Starts a worker scope. Owner-only declarations are rejected here.
    pub fn begin(system: SystemId, graph: &'g DependencyGraph) -> Result<Self, AccessViolation> {
        let decl = graph
            .system(system)
            .ok_or(AccessViolation::UnknownSystem(system))?;
        if decl.context != ExecutionContext::Worker {
            return Err(AccessViolation::WrongContext {
                system,
                required: ExecutionContext::Owner,
                attempted: ExecutionContext::Worker,
            });
        }
        Ok(Self::from_decl(system, decl, graph))
    }

    fn from_decl(system: SystemId, decl: &SystemDecl, graph: &'g DependencyGraph) -> Self {
        Self {
            graph,
            system,
            expected: decl
                .accesses
                .iter()
                .map(|entry| (entry.resource, entry.mode))
                .collect(),
            observed: BTreeMap::new(),
        }
    }

    pub fn system(&self) -> SystemId {
        self.system
    }

    pub fn graph(&self) -> &'g DependencyGraph {
        self.graph
    }

    pub fn graph_id(&self) -> u64 {
        self.graph.id()
    }

    /// Whether this scope was built from `graph` (different builds have different ids).
    pub fn is_valid_for(&self, graph: &DependencyGraph) -> bool {
        self.graph.id() == graph.id()
    }

    pub fn read(&mut self, resource: ResourceId) -> Result<(), AccessViolation> {
        self.observe(resource, AccessMode::Read)
    }

    pub fn write(&mut self, resource: ResourceId) -> Result<(), AccessViolation> {
        self.observe(resource, AccessMode::Write)
    }

    fn observe(
        &mut self,
        resource: ResourceId,
        attempt: AccessMode,
    ) -> Result<(), AccessViolation> {
        let Some(&declared) = self.expected.get(&resource) else {
            return Err(AccessViolation::Undeclared {
                system: self.system,
                resource,
                attempt,
            });
        };
        if declared == AccessMode::Read && attempt == AccessMode::Write {
            return Err(AccessViolation::ModeMismatch {
                system: self.system,
                resource,
                declared,
                attempt,
            });
        }
        let current = self.observed.entry(resource).or_insert(declared);
        if attempt == AccessMode::Write {
            *current = AccessMode::Write;
        }
        Ok(())
    }

    pub fn finish(self) -> UsageReport {
        let declared_but_unused = self
            .expected
            .keys()
            .copied()
            .filter(|resource| !self.observed.contains_key(resource))
            .collect();
        UsageReport {
            system: self.system,
            observed: self.observed.into_iter().collect(),
            declared_but_unused,
        }
    }
}

/// Boundary scope for the owner thread. The raw-pointer marker makes it `!Send`/`!Sync`.
#[derive(Debug)]
pub struct OwnerScope<'g> {
    inner: AccessScope<'g>,
    token: &'g OwnerToken,
    _not_send: PhantomData<*mut ()>,
}

impl<'g> OwnerScope<'g> {
    /// Starts an owner-thread scope. Worker declarations are also accepted so sequential
    /// execution can run every system on the owner thread.
    pub fn begin(
        system: SystemId,
        graph: &'g DependencyGraph,
        token: &'g OwnerToken,
    ) -> Result<Self, AccessViolation> {
        if !token.is_current_thread() {
            return Err(AccessViolation::WrongOwnerThread { system });
        }
        let decl = graph
            .system(system)
            .ok_or(AccessViolation::UnknownSystem(system))?;
        Ok(Self {
            inner: AccessScope::from_decl(system, decl, graph),
            token,
            _not_send: PhantomData,
        })
    }

    pub fn system(&self) -> SystemId {
        self.inner.system()
    }

    pub fn token(&self) -> &OwnerToken {
        self.token
    }

    pub fn graph_id(&self) -> u64 {
        self.inner.graph_id()
    }

    pub fn is_valid_for(&self, graph: &DependencyGraph) -> bool {
        self.inner.is_valid_for(graph)
    }

    pub fn read(&mut self, resource: ResourceId) -> Result<(), AccessViolation> {
        self.inner.read(resource)
    }

    pub fn write(&mut self, resource: ResourceId) -> Result<(), AccessViolation> {
        self.inner.write(resource)
    }

    pub fn finish(self) -> UsageReport {
        self.inner.finish()
    }
}
