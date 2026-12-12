//! Declaration validation, DAG construction and deterministic parallel stages.
//!
//! The DAG contains only explicit `depends_on` edges. Resource conflicts are pairwise
//! incompatibilities enforced during stage formation, not synthetic ordering edges: turning
//! them into edges can create false cycles and adds quadratic reachability work for no safety
//! benefit. Two conflicting systems that are both ready are separated deterministically by
//! stable [`SystemId`] order; an explicit dependency always decides first. The finished graph
//! is immutable and already contains its execution plan; normal ticks only read it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::error::Error;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_GRAPH_ID: AtomicU64 = AtomicU64::new(1);

use crate::decl::{AccessMode, ExecutionContext, ResourceDecl, SystemDecl};
use crate::diagnostics::{BlockReason, PairDiagnostic};
use crate::ids::{ResourceId, SystemId};

/// One ordered stage of an execution plan.
///
/// Systems inside a worker stage have no dependency path and no conflicting access between
/// them, so a worker pool may run them concurrently. Results must be applied in
/// [`Stage::commit_order`], never in completion order. Owner stages run sequentially on the
/// owner thread even when several independent systems share the stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage {
    index: usize,
    systems: Vec<SystemId>,
    context: ExecutionContext,
    commit_order: Vec<SystemId>,
}

impl Stage {
    pub fn index(&self) -> usize {
        self.index
    }

    /// Systems eligible to run in this stage, ordered by stable id.
    pub fn systems(&self) -> &[SystemId] {
        &self.systems
    }

    /// Stable order in which prepared results are applied.
    pub fn commit_order(&self) -> &[SystemId] {
        &self.commit_order
    }

    pub fn context(&self) -> ExecutionContext {
        self.context
    }

    /// Whether this stage may actually be spread over worker threads.
    pub fn is_parallel(&self) -> bool {
        self.context == ExecutionContext::Worker && self.systems.len() > 1
    }
}

/// Fully precomputed schedule. Iterating stages and their commit orders is also a valid
/// sequential execution order, which makes sequential-equivalence checks straightforward.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecutionPlan {
    stages: Vec<Stage>,
    sequential_order: Vec<SystemId>,
    stage_index: BTreeMap<SystemId, usize>,
}

impl ExecutionPlan {
    pub fn stages(&self) -> &[Stage] {
        &self.stages
    }

    pub fn is_empty(&self) -> bool {
        self.stages.is_empty()
    }

    pub fn len(&self) -> usize {
        self.stages.len()
    }

    /// Flattened, stable order for the sequential execution mode.
    pub fn sequential_order(&self) -> &[SystemId] {
        &self.sequential_order
    }

    pub fn stage_of(&self, system: SystemId) -> Option<usize> {
        self.stage_index.get(&system).copied()
    }
}

/// Errors from an invalid declaration or an impossible schedule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphError {
    InvalidResourceId(ResourceId),
    InvalidSystemId(SystemId),
    EmptyResourceName(ResourceId),
    EmptySystemName(SystemId),
    DuplicateResource(ResourceId),
    DuplicateResourceName(&'static str),
    DuplicateSystem(SystemId),
    DuplicateSystemName(&'static str),
    UnknownResource {
        system: SystemId,
        resource: ResourceId,
    },
    DuplicateAccess {
        system: SystemId,
        resource: ResourceId,
    },
    ConflictingAccessModes {
        system: SystemId,
        resource: ResourceId,
        first: AccessMode,
        second: AccessMode,
    },
    UnknownDependency {
        system: SystemId,
        dependency: SystemId,
    },
    SelfDependency(SystemId),
    DuplicateDependency {
        system: SystemId,
        dependency: SystemId,
    },
    /// Cycle in the explicit dependency graph, including the repeated closing id.
    Cycle(Vec<SystemId>),
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidResourceId(id) => write!(f, "{id} is zero/invalid"),
            Self::InvalidSystemId(id) => write!(f, "{id} is zero/invalid"),
            Self::EmptyResourceName(id) => write!(f, "{id} has an empty name"),
            Self::EmptySystemName(id) => write!(f, "{id} has an empty name"),
            Self::DuplicateResource(id) => write!(f, "duplicate {id} registration"),
            Self::DuplicateResourceName(name) => write!(f, "duplicate resource name {name:?}"),
            Self::DuplicateSystem(id) => write!(f, "duplicate {id} declaration"),
            Self::DuplicateSystemName(name) => write!(f, "duplicate system name {name:?}"),
            Self::UnknownResource { system, resource } => {
                write!(f, "{system} accesses unregistered {resource}")
            }
            Self::DuplicateAccess { system, resource } => {
                write!(f, "{system} declares {resource} twice")
            }
            Self::ConflictingAccessModes {
                system,
                resource,
                first,
                second,
            } => write!(
                f,
                "{system} declares {resource} as both {first:?} and {second:?}"
            ),
            Self::UnknownDependency { system, dependency } => {
                write!(f, "{system} depends on unknown {dependency}")
            }
            Self::SelfDependency(id) => write!(f, "{id} depends on itself"),
            Self::DuplicateDependency { system, dependency } => {
                write!(f, "{system} declares {dependency} twice")
            }
            Self::Cycle(path) => write!(f, "dependency cycle: {path:?}"),
        }
    }
}

impl Error for GraphError {}

#[derive(Clone, Debug)]
struct SystemRecord {
    decl: SystemDecl,
    access: BTreeMap<ResourceId, AccessMode>,
}

/// Immutable validated graph and its precomputed plan.
///
/// `id` changes on every rebuild. Boundary scopes borrow the graph, so a scope from an older
/// graph cannot be used with a newer one.
#[derive(Clone, Debug)]
pub struct DependencyGraph {
    id: u64,
    resources: BTreeMap<ResourceId, &'static str>,
    systems: BTreeMap<SystemId, SystemRecord>,
    /// Explicit `depends_on` edges; conflicts are checked directly during stage formation.
    edges: BTreeMap<SystemId, BTreeSet<SystemId>>,
    reverse_edges: BTreeMap<SystemId, BTreeSet<SystemId>>,
    plan: ExecutionPlan,
}

impl DependencyGraph {
    /// Validates declarations, detects cycles and builds the plan once.
    pub fn build(resources: &[ResourceDecl], systems: &[SystemDecl]) -> Result<Self, GraphError> {
        let resources = register_resources(resources)?;
        let systems = register_systems(systems, &resources)?;
        let edges = explicit_edges(&systems)?;
        if let Some(path) = find_cycle(&edges) {
            return Err(GraphError::Cycle(path));
        }

        let mut reverse_edges: BTreeMap<SystemId, BTreeSet<SystemId>> =
            systems.keys().map(|&id| (id, BTreeSet::new())).collect();
        for (&from, tos) in &edges {
            for &to in tos {
                reverse_edges.entry(to).or_default().insert(from);
            }
        }

        let plan = build_plan(&systems, &edges)
            .ok_or_else(|| GraphError::Cycle(find_cycle(&edges).unwrap_or_default()))?;

        Ok(Self {
            id: NEXT_GRAPH_ID.fetch_add(1, Ordering::Relaxed),
            resources,
            systems,
            edges,
            reverse_edges,
            plan,
        })
    }

    fn empty() -> Self {
        Self {
            id: NEXT_GRAPH_ID.fetch_add(1, Ordering::Relaxed),
            resources: BTreeMap::new(),
            systems: BTreeMap::new(),
            edges: BTreeMap::new(),
            reverse_edges: BTreeMap::new(),
            plan: ExecutionPlan::default(),
        }
    }

    /// Unique id for this built graph instance; differs after every rebuild.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Number of explicit ordering edges.
    pub fn edge_count(&self) -> usize {
        self.edges.values().map(BTreeSet::len).sum()
    }

    pub fn resource(&self, id: ResourceId) -> Option<&'static str> {
        self.resources.get(&id).copied()
    }

    pub fn system(&self, id: SystemId) -> Option<&SystemDecl> {
        self.systems.get(&id).map(|record| &record.decl)
    }

    pub fn systems(&self) -> impl Iterator<Item = &SystemDecl> {
        self.systems.values().map(|record| &record.decl)
    }

    pub fn plan(&self) -> &ExecutionPlan {
        &self.plan
    }

    /// Systems that directly precede `id` through an explicit dependency.
    pub fn explicit_prerequisites(&self, id: SystemId) -> Option<&BTreeSet<SystemId>> {
        self.reverse_edges.get(&id)
    }

    /// Alias of [`Self::explicit_prerequisites`] kept for executor call sites.
    pub fn prerequisites(&self, id: SystemId) -> Option<&BTreeSet<SystemId>> {
        self.reverse_edges.get(&id)
    }

    /// Transitive dependents of `id`, excluding `id` itself.
    ///
    /// Used by an executor to skip systems whose prerequisite failed. The set is ordered by
    /// stable id and does not include conflict-only neighbours.
    pub fn transitive_dependents(&self, id: SystemId) -> Option<BTreeSet<SystemId>> {
        if !self.systems.contains_key(&id) {
            return None;
        }
        let mut result = BTreeSet::new();
        let mut queue = VecDeque::new();
        for &dependent in self.edges.get(&id).into_iter().flatten() {
            if result.insert(dependent) {
                queue.push_back(dependent);
            }
        }
        while let Some(current) = queue.pop_front() {
            for &dependent in self.edges.get(&current).into_iter().flatten() {
                if result.insert(dependent) {
                    queue.push_back(dependent);
                }
            }
        }
        Some(result)
    }

    /// Every obstruction for a pair. `None` means at least one id is unknown.
    pub fn block_reasons(&self, first: SystemId, second: SystemId) -> Option<Vec<BlockReason>> {
        let first_stage = self.plan.stage_of(first)?;
        let second_stage = self.plan.stage_of(second)?;
        let mut reasons = Vec::new();

        // A dependency path can only go from the earlier stage to the later one.
        if first_stage != second_stage {
            let (earlier, later) = if first_stage < second_stage {
                (first, second)
            } else {
                (second, first)
            };
            if let Some(path) = path_between(&self.edges, earlier, later) {
                reasons.push(BlockReason::ExplicitDependency { path });
            }
        }

        let first_record = self.systems.get(&first)?;
        let second_record = self.systems.get(&second)?;
        for (&resource, &first_mode) in &first_record.access {
            if let Some(&second_mode) = second_record.access.get(&resource)
                && first_mode.conflicts_with(second_mode)
            {
                reasons.push(BlockReason::ResourceConflict {
                    resource,
                    first: first_mode,
                    second: second_mode,
                });
            }
        }

        for id in [first, second] {
            if self.systems.get(&id)?.decl.context.is_owner() {
                reasons.push(BlockReason::OwnerThreadOnly { system: id });
            }
        }

        if first_stage != second_stage {
            let (earlier_stage, later_stage) = if first_stage < second_stage {
                (first_stage, second_stage)
            } else {
                (second_stage, first_stage)
            };
            let later = if first_stage < second_stage {
                second
            } else {
                first
            };
            let caused_by = self.plan.stages()[earlier_stage]
                .systems()
                .iter()
                .copied()
                .filter(|&id| id != later && self.blocks(id, later))
                .collect();
            reasons.push(BlockReason::StageSeparation {
                earlier_stage,
                later_stage,
                caused_by,
            });
        }

        Some(reasons)
    }

    /// All pairs that cannot share a stage, with the concrete reasons.
    pub fn parallelism_report(&self) -> Vec<PairDiagnostic> {
        let ids: Vec<SystemId> = self.systems.keys().copied().collect();
        let mut report = Vec::new();
        for (index, &first) in ids.iter().enumerate() {
            for &second in ids.iter().skip(index + 1) {
                if let Some(reasons) = self.block_reasons(first, second)
                    && !reasons.is_empty()
                {
                    report.push(PairDiagnostic {
                        first,
                        second,
                        reasons,
                    });
                }
            }
        }
        report
    }

    fn blocks(&self, id: SystemId, later: SystemId) -> bool {
        if reachable(&self.edges, id, later) {
            return true;
        }
        let Some(first) = self.systems.get(&id) else {
            return false;
        };
        let Some(second) = self.systems.get(&later) else {
            return false;
        };
        first.decl.context != second.decl.context || has_conflict(first, second)
    }
}

/// Fluent collector for declarations. It owns no game state and has no side effects.
#[derive(Clone, Debug, Default)]
pub struct GraphBuilder {
    resources: Vec<ResourceDecl>,
    systems: Vec<SystemDecl>,
}

impl GraphBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn resource(mut self, decl: ResourceDecl) -> Self {
        self.resources.push(decl);
        self
    }

    pub fn system(mut self, decl: SystemDecl) -> Self {
        self.systems.push(decl);
        self
    }

    pub fn build(&self) -> Result<DependencyGraph, GraphError> {
        DependencyGraph::build(&self.resources, &self.systems)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CacheKey {
    resources: Vec<ResourceDecl>,
    systems: Vec<SystemDecl>,
}

/// Reuses a built graph while the declaration slices are unchanged.
///
/// A cache hit is an exact element-wise comparison: no hashing, no sorting and no allocation.
/// Reordering declarations rebuilds once (the resulting plan is still identical), which is the
/// price of an exact, collision-free key. Integrators should pass a stable declaration slice
/// every tick.
#[derive(Debug)]
pub struct GraphCache {
    key: Option<CacheKey>,
    graph: DependencyGraph,
    generation: u64,
}

impl Default for GraphCache {
    fn default() -> Self {
        Self {
            key: None,
            graph: DependencyGraph::empty(),
            generation: 0,
        }
    }
}

impl GraphCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn graph(&self) -> Option<&DependencyGraph> {
        self.key.as_ref().map(|_| &self.graph)
    }

    /// Number of successful builds since construction; useful for cache regression tests.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn invalidate(&mut self) {
        self.key = None;
    }

    /// Returns the cached graph, rebuilding only when declarations differ element-wise.
    pub fn get_or_build(
        &mut self,
        resources: &[ResourceDecl],
        systems: &[SystemDecl],
    ) -> Result<&DependencyGraph, GraphError> {
        let unchanged = self.key.as_ref().is_some_and(|key| {
            key.resources.as_slice() == resources && key.systems.as_slice() == systems
        });
        if !unchanged {
            let graph = DependencyGraph::build(resources, systems)?;
            self.graph = graph;
            self.key = Some(CacheKey {
                resources: resources.to_vec(),
                systems: systems.to_vec(),
            });
            self.generation = self.generation.wrapping_add(1);
        }
        Ok(&self.graph)
    }
}

fn register_resources(
    resources: &[ResourceDecl],
) -> Result<BTreeMap<ResourceId, &'static str>, GraphError> {
    let mut by_id = BTreeMap::new();
    let mut names = BTreeSet::new();
    for decl in resources {
        if !decl.id.is_valid() {
            return Err(GraphError::InvalidResourceId(decl.id));
        }
        if decl.name.is_empty() {
            return Err(GraphError::EmptyResourceName(decl.id));
        }
        if by_id.insert(decl.id, decl.name).is_some() {
            return Err(GraphError::DuplicateResource(decl.id));
        }
        if !names.insert(decl.name) {
            return Err(GraphError::DuplicateResourceName(decl.name));
        }
    }
    Ok(by_id)
}

fn register_systems(
    systems: &[SystemDecl],
    resources: &BTreeMap<ResourceId, &'static str>,
) -> Result<BTreeMap<SystemId, SystemRecord>, GraphError> {
    let mut by_id = BTreeMap::new();
    let mut names = BTreeSet::new();
    for decl in systems {
        if !decl.id.is_valid() {
            return Err(GraphError::InvalidSystemId(decl.id));
        }
        if decl.name.is_empty() {
            return Err(GraphError::EmptySystemName(decl.id));
        }
        if by_id.contains_key(&decl.id) {
            return Err(GraphError::DuplicateSystem(decl.id));
        }
        if !names.insert(decl.name) {
            return Err(GraphError::DuplicateSystemName(decl.name));
        }

        let mut access = BTreeMap::new();
        for entry in &decl.accesses {
            if !resources.contains_key(&entry.resource) {
                return Err(GraphError::UnknownResource {
                    system: decl.id,
                    resource: entry.resource,
                });
            }
            match access.get(&entry.resource).copied() {
                Some(previous) if previous == entry.mode => {
                    return Err(GraphError::DuplicateAccess {
                        system: decl.id,
                        resource: entry.resource,
                    });
                }
                Some(previous) => {
                    return Err(GraphError::ConflictingAccessModes {
                        system: decl.id,
                        resource: entry.resource,
                        first: previous,
                        second: entry.mode,
                    });
                }
                None => {
                    access.insert(entry.resource, entry.mode);
                }
            }
        }

        let mut dependencies = BTreeSet::new();
        for &dependency in &decl.dependencies {
            if dependency == decl.id {
                return Err(GraphError::SelfDependency(decl.id));
            }
            if !dependencies.insert(dependency) {
                return Err(GraphError::DuplicateDependency {
                    system: decl.id,
                    dependency,
                });
            }
        }

        let mut normalized = decl.clone();
        normalized.accesses.sort();
        normalized.dependencies.sort();
        by_id.insert(
            decl.id,
            SystemRecord {
                decl: normalized,
                access,
            },
        );
    }

    for record in by_id.values() {
        for &dependency in &record.decl.dependencies {
            if !by_id.contains_key(&dependency) {
                return Err(GraphError::UnknownDependency {
                    system: record.decl.id,
                    dependency,
                });
            }
        }
    }
    Ok(by_id)
}

fn explicit_edges(
    systems: &BTreeMap<SystemId, SystemRecord>,
) -> Result<BTreeMap<SystemId, BTreeSet<SystemId>>, GraphError> {
    let mut edges: BTreeMap<SystemId, BTreeSet<SystemId>> =
        systems.keys().map(|&id| (id, BTreeSet::new())).collect();
    for record in systems.values() {
        for &dependency in &record.decl.dependencies {
            let Some(set) = edges.get_mut(&dependency) else {
                return Err(GraphError::UnknownDependency {
                    system: record.decl.id,
                    dependency,
                });
            };
            set.insert(record.decl.id);
        }
    }
    Ok(edges)
}

fn has_conflict(first: &SystemRecord, second: &SystemRecord) -> bool {
    for (&resource, &first_mode) in &first.access {
        if second
            .access
            .get(&resource)
            .is_some_and(|&second_mode| first_mode.conflicts_with(second_mode))
        {
            return true;
        }
    }
    false
}

fn reachable(edges: &BTreeMap<SystemId, BTreeSet<SystemId>>, from: SystemId, to: SystemId) -> bool {
    path_between(edges, from, to).is_some()
}

fn path_between(
    edges: &BTreeMap<SystemId, BTreeSet<SystemId>>,
    from: SystemId,
    to: SystemId,
) -> Option<Vec<SystemId>> {
    if from == to {
        return Some(vec![from]);
    }
    let mut parents: BTreeMap<SystemId, SystemId> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::new();
    seen.insert(from);
    queue.push_back(from);
    while let Some(current) = queue.pop_front() {
        let Some(nexts) = edges.get(&current) else {
            continue;
        };
        for &next in nexts {
            if !seen.insert(next) {
                continue;
            }
            parents.insert(next, current);
            if next == to {
                return reconstruct_path(from, to, &parents);
            }
            queue.push_back(next);
        }
    }
    None
}

fn reconstruct_path(
    from: SystemId,
    to: SystemId,
    parents: &BTreeMap<SystemId, SystemId>,
) -> Option<Vec<SystemId>> {
    let mut reversed = vec![to];
    let mut current = to;
    while current != from {
        current = *parents.get(&current)?;
        reversed.push(current);
    }
    reversed.reverse();
    Some(reversed)
}

fn find_cycle(edges: &BTreeMap<SystemId, BTreeSet<SystemId>>) -> Option<Vec<SystemId>> {
    fn visit(
        id: SystemId,
        edges: &BTreeMap<SystemId, BTreeSet<SystemId>>,
        state: &mut BTreeMap<SystemId, u8>,
        stack: &mut Vec<SystemId>,
    ) -> Option<Vec<SystemId>> {
        state.insert(id, 1);
        stack.push(id);
        if let Some(nexts) = edges.get(&id) {
            for &next in nexts {
                match state.get(&next).copied().unwrap_or(0) {
                    0 => {
                        if let Some(cycle) = visit(next, edges, state, stack) {
                            return Some(cycle);
                        }
                    }
                    1 => {
                        if let Some(position) = stack.iter().position(|&node| node == next) {
                            let mut cycle = stack[position..].to_vec();
                            cycle.push(next);
                            return Some(cycle);
                        }
                    }
                    _ => {}
                }
            }
        }
        stack.pop();
        state.insert(id, 2);
        None
    }

    let mut state = BTreeMap::new();
    let mut stack = Vec::new();
    for &id in edges.keys() {
        if state.get(&id).copied().unwrap_or(0) == 0
            && let Some(cycle) = visit(id, edges, &mut state, &mut stack)
        {
            return Some(cycle);
        }
    }
    None
}

fn can_share_stage(
    first: SystemId,
    second: SystemId,
    systems: &BTreeMap<SystemId, SystemRecord>,
    edges: &BTreeMap<SystemId, BTreeSet<SystemId>>,
) -> bool {
    if edges.get(&first).is_some_and(|set| set.contains(&second))
        || edges.get(&second).is_some_and(|set| set.contains(&first))
    {
        return false;
    }
    let Some(first_record) = systems.get(&first) else {
        return false;
    };
    let Some(second_record) = systems.get(&second) else {
        return false;
    };
    if first_record.decl.context != second_record.decl.context {
        return false;
    }
    !has_conflict(first_record, second_record)
}

fn build_plan(
    systems: &BTreeMap<SystemId, SystemRecord>,
    edges: &BTreeMap<SystemId, BTreeSet<SystemId>>,
) -> Option<ExecutionPlan> {
    let mut indegree: BTreeMap<SystemId, usize> = systems.keys().map(|&id| (id, 0)).collect();
    for tos in edges.values() {
        for &to in tos {
            *indegree.get_mut(&to)? += 1;
        }
    }

    let mut remaining: BTreeSet<SystemId> = systems.keys().copied().collect();
    let mut stages = Vec::new();
    let mut sequential_order = Vec::new();
    let mut stage_index = BTreeMap::new();

    while !remaining.is_empty() {
        let ready: Vec<SystemId> = remaining
            .iter()
            .copied()
            .filter(|id| indegree.get(id) == Some(&0))
            .collect();
        if ready.is_empty() {
            return None;
        }

        let mut selected = Vec::new();
        let mut context = None;
        for id in ready {
            if !selected
                .iter()
                .all(|&other| can_share_stage(other, id, systems, edges))
            {
                continue;
            }
            let id_context = systems.get(&id)?.decl.context;
            match context {
                None => context = Some(id_context),
                Some(existing) if existing == id_context => {}
                Some(_) => continue,
            }
            selected.push(id);
        }
        if selected.is_empty() {
            return None;
        }

        for &id in &selected {
            remaining.remove(&id);
        }
        for &id in &selected {
            let Some(successors) = edges.get(&id) else {
                continue;
            };
            for &successor in successors {
                if !remaining.contains(&successor) {
                    continue;
                }
                let degree = indegree.get_mut(&successor)?;
                *degree = degree.checked_sub(1)?;
            }
        }

        selected.sort_unstable();
        let index = stages.len();
        for &id in &selected {
            stage_index.insert(id, index);
        }
        sequential_order.extend_from_slice(&selected);
        stages.push(Stage {
            index,
            systems: selected.clone(),
            context: context?,
            commit_order: selected,
        });
    }

    Some(ExecutionPlan {
        stages,
        sequential_order,
        stage_index,
    })
}
