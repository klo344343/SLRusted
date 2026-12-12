//! Deterministic generative checks for random dependency graphs.
//!
//! No external crate is used: a small xorshift generator makes every case reproducible from
//! its seed. Small cases are cross-checked with an independent Kahn cycle detector and a
//! direct invariant checker rather than with a second copy of the planner.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use sl_dependencies::{
    AccessMode, AccessScope, AccessViolation, DependencyGraph, ExecutionContext, GraphError,
    ResourceAccess, ResourceDecl, ResourceId, SystemDecl, SystemId,
};

const RESOURCE_NAMES: [&str; 16] = [
    "r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11", "r12", "r13", "r14",
    "r15",
];

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for index in (1..items.len()).rev() {
            let other = self.below(index as u64 + 1) as usize;
            items.swap(index, other);
        }
    }
}

fn system_name(id: u32) -> &'static str {
    Box::leak(format!("sys{id}").into_boxed_str())
}

fn make_case(
    seed: u64,
    system_count: usize,
    resource_count: usize,
    force_cycle: bool,
) -> (Vec<ResourceDecl>, Vec<SystemDecl>, bool) {
    assert!((1..=1000).contains(&system_count));
    assert!((1..=RESOURCE_NAMES.len()).contains(&resource_count));
    let mut rng = Rng::new(seed);

    let resources: Vec<ResourceDecl> = (1..=resource_count)
        .map(|index| ResourceDecl::new(ResourceId::new(index as u32), RESOURCE_NAMES[index - 1]))
        .collect();

    let mut ranks: Vec<u32> = (1..=system_count as u32).collect();
    rng.shuffle(&mut ranks);

    let cyclic = force_cycle && system_count > 1;
    let mut systems = Vec::with_capacity(system_count);
    for (rank, &id) in ranks.iter().enumerate() {
        let mut dependencies = Vec::new();
        if cyclic {
            // A chain along the permutation, closed by one back edge below.
            if rank > 0 {
                dependencies.push(SystemId::new(ranks[rank - 1]));
            }
        } else {
            // Sparse dependencies only towards earlier ranks, so the explicit graph is a DAG.
            for &earlier in ranks.iter().take(rank) {
                if rng.below(8) == 0 {
                    dependencies.push(SystemId::new(earlier));
                }
            }
        }

        let mut resource_ids: Vec<u32> = (1..=resource_count as u32).collect();
        rng.shuffle(&mut resource_ids);
        let access_count = rng.below(4) as usize;
        let accesses = resource_ids
            .into_iter()
            .take(access_count)
            .map(|resource| {
                let mode = if rng.below(2) == 0 {
                    AccessMode::Read
                } else {
                    AccessMode::Write
                };
                ResourceAccess::new(ResourceId::new(resource), mode)
            })
            .collect();

        let context = if rng.below(4) == 0 {
            ExecutionContext::Owner
        } else {
            ExecutionContext::Worker
        };
        systems.push(SystemDecl::new(
            SystemId::new(id),
            system_name(id),
            context,
            accesses,
            dependencies,
        ));
    }

    if cyclic {
        // Close the chain: first rank depends on last rank.
        let first = SystemId::new(ranks[0]);
        let last = SystemId::new(ranks[system_count - 1]);
        systems
            .iter_mut()
            .find(|decl| decl.id == first)
            .expect("first rank exists")
            .dependencies
            .push(last);
    }

    let mut rng = Rng::new(seed ^ 0x9e37_79b9_7f4a_7c15);
    rng.shuffle(&mut systems);
    let mut shuffled_resources = resources.clone();
    rng.shuffle(&mut shuffled_resources);
    (resources, systems, cyclic)
}

/// Independent cycle check: Kahn's algorithm on the raw declarations.
fn explicit_has_cycle(systems: &[SystemDecl]) -> bool {
    let ids: BTreeSet<SystemId> = systems.iter().map(|decl| decl.id).collect();
    let mut dependents: BTreeMap<SystemId, Vec<SystemId>> =
        ids.iter().map(|&id| (id, Vec::new())).collect();
    let mut indegree: BTreeMap<SystemId, usize> = ids.iter().map(|&id| (id, 0)).collect();
    for decl in systems {
        for &dependency in &decl.dependencies {
            dependents.entry(dependency).or_default().push(decl.id);
            *indegree.entry(decl.id).or_insert(0) += 1;
        }
    }

    let mut queue: VecDeque<SystemId> = ids
        .iter()
        .copied()
        .filter(|id| indegree.get(id) == Some(&0))
        .collect();
    let mut processed = 0;
    while let Some(id) = queue.pop_front() {
        processed += 1;
        for &next in dependents.get(&id).into_iter().flatten() {
            let degree = indegree.entry(next).or_insert(0);
            *degree = degree.saturating_sub(1);
            if *degree == 0 {
                queue.push_back(next);
            }
        }
    }
    processed != ids.len()
}

fn access_map(decl: &SystemDecl) -> BTreeMap<ResourceId, AccessMode> {
    decl.accesses
        .iter()
        .map(|entry| (entry.resource, entry.mode))
        .collect()
}

fn declarations_conflict(first: &SystemDecl, second: &SystemDecl) -> bool {
    let first_map = access_map(first);
    access_map(second).iter().any(|(&resource, &second_mode)| {
        first_map
            .get(&resource)
            .is_some_and(|&first_mode| first_mode.conflicts_with(second_mode))
    })
}

fn check_invariants(systems: &[SystemDecl], graph: &DependencyGraph) {
    let plan = graph.plan();
    let mut seen = BTreeSet::new();

    for (index, stage) in plan.stages().iter().enumerate() {
        assert_eq!(stage.index(), index);
        assert_eq!(stage.systems(), stage.commit_order());
        for &id in stage.systems() {
            assert!(seen.insert(id), "{id} appears more than once in the plan");
            assert_eq!(plan.stage_of(id), Some(index));
            let decl = graph.system(id).expect("planned system is declared");
            assert_eq!(stage.context(), decl.context);
        }
        if stage.context() == ExecutionContext::Owner {
            assert!(!stage.is_parallel());
        }
    }
    assert_eq!(seen.len(), systems.len());
    assert_eq!(plan.sequential_order().len(), systems.len());
    assert_eq!(
        plan.sequential_order()
            .iter()
            .copied()
            .collect::<BTreeSet<_>>(),
        seen
    );

    let sequence_position = |id| {
        plan.sequential_order()
            .iter()
            .position(|&x| x == id)
            .expect("system is in sequential order")
    };

    for decl in systems {
        for &dependency in &decl.dependencies {
            assert!(
                plan.stage_of(dependency) < plan.stage_of(decl.id),
                "explicit dependency {} -> {} violated",
                dependency,
                decl.id
            );
            assert!(
                sequence_position(dependency) < sequence_position(decl.id),
                "sequential order violates {} -> {}",
                dependency,
                decl.id
            );
        }

        if decl.context.is_owner() {
            assert!(matches!(
                AccessScope::begin(decl.id, graph),
                Err(AccessViolation::WrongContext { .. })
            ));
        } else {
            assert!(AccessScope::begin(decl.id, graph).is_ok());
        }
    }

    for (index, first) in systems.iter().enumerate() {
        for second in systems.iter().skip(index + 1) {
            if declarations_conflict(first, second) {
                assert_ne!(
                    plan.stage_of(first.id),
                    plan.stage_of(second.id),
                    "conflicting systems {} and {} share a stage",
                    first.id,
                    second.id
                );
            }
        }
    }
}

fn run_case(seed: u64, system_count: usize, resource_count: usize, force_cycle: bool) {
    let (resources, systems, cyclic) = make_case(seed, system_count, resource_count, force_cycle);
    let independent_cycle = explicit_has_cycle(&systems);
    assert_eq!(
        cyclic, independent_cycle,
        "generator and independent cycle detector disagree for seed {seed}"
    );

    let mut shuffled = systems.clone();
    Rng::new(seed ^ 0xdead_beef).shuffle(&mut shuffled);
    let mut shuffled_resources = resources.clone();
    Rng::new(seed ^ 0xcafe_babe).shuffle(&mut shuffled_resources);

    if cyclic {
        assert!(matches!(
            DependencyGraph::build(&resources, &systems),
            Err(GraphError::Cycle(_))
        ));
        assert!(matches!(
            DependencyGraph::build(&shuffled_resources, &shuffled),
            Err(GraphError::Cycle(_))
        ));
        return;
    }

    let graph = DependencyGraph::build(&resources, &systems)
        .unwrap_or_else(|error| panic!("seed {seed} unexpectedly failed: {error}"));
    check_invariants(&systems, &graph);

    let replayed = DependencyGraph::build(&shuffled_resources, &shuffled)
        .unwrap_or_else(|error| panic!("seed {seed} replay failed: {error}"));
    assert_eq!(
        graph.plan(),
        replayed.plan(),
        "seed {seed} is not reproducible"
    );
}

#[test]
fn random_small_graphs_satisfy_all_invariants() {
    for seed in 1..=128 {
        let system_count = 1 + (seed as usize % 24);
        let resource_count = 1 + (seed as usize % 6);
        run_case(seed, system_count, resource_count, seed % 5 == 0);
    }
}

#[test]
fn random_medium_graphs_satisfy_all_invariants() {
    for seed in 200..=207 {
        run_case(seed, 40 + (seed as usize - 200) * 10, 8, false);
    }
}

#[test]
fn thousand_system_graph_satisfies_all_invariants() {
    run_case(0x51_72_55, 1000, 16, false);
}
