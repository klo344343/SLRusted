use sl_dependencies::{
    AccessMode, AccessScope, AccessViolation, BlockReason, ExecutionContext, ExecutionPlan,
    GraphCache, GraphError, OwnerScope, ResourceAccess, ResourceDecl, ResourceId, SystemDecl,
    SystemId,
};

fn r(raw: u32) -> ResourceId {
    ResourceId::new(raw)
}

fn s(raw: u32) -> SystemId {
    SystemId::new(raw)
}

fn res(id: u32, name: &'static str) -> ResourceDecl {
    ResourceDecl::new(r(id), name)
}

fn worker(
    id: u32,
    name: &'static str,
    accesses: Vec<ResourceAccess>,
    dependencies: Vec<SystemId>,
) -> SystemDecl {
    SystemDecl::new(
        s(id),
        name,
        ExecutionContext::Worker,
        accesses,
        dependencies,
    )
}

fn owner(
    id: u32,
    name: &'static str,
    accesses: Vec<ResourceAccess>,
    dependencies: Vec<SystemId>,
) -> SystemDecl {
    SystemDecl::new(s(id), name, ExecutionContext::Owner, accesses, dependencies)
}

fn stage_ids(plan: &ExecutionPlan) -> Vec<Vec<SystemId>> {
    plan.stages()
        .iter()
        .map(|stage| stage.systems().to_vec())
        .collect()
}

#[test]
fn independent_reads_share_a_parallel_stage() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "players"), res(2, "doors")],
        &[
            worker(1, "read_players", vec![ResourceAccess::read(r(1))], vec![]),
            worker(2, "read_doors", vec![ResourceAccess::read(r(2))], vec![]),
        ],
    )
    .expect("valid declarations");

    assert_eq!(stage_ids(graph.plan()), vec![vec![s(1), s(2)]]);
    assert!(graph.plan().stages()[0].is_parallel());
    assert_eq!(graph.block_reasons(s(1), s(2)), Some(vec![]));
}

#[test]
fn two_readers_of_the_same_resource_share_a_stage() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "players")],
        &[
            worker(1, "hud", vec![ResourceAccess::read(r(1))], vec![]),
            worker(2, "metrics", vec![ResourceAccess::read(r(1))], vec![]),
        ],
    )
    .expect("valid declarations");

    assert_eq!(stage_ids(graph.plan()), vec![vec![s(1), s(2)]]);
    assert_eq!(graph.block_reasons(s(1), s(2)), Some(vec![]));
}

#[test]
fn conflicting_writes_are_serialized() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "players")],
        &[
            worker(1, "damage", vec![ResourceAccess::write(r(1))], vec![]),
            worker(2, "healing", vec![ResourceAccess::write(r(1))], vec![]),
        ],
    )
    .expect("valid declarations");

    assert_eq!(stage_ids(graph.plan()), vec![vec![s(1)], vec![s(2)]]);
    let reasons = graph.block_reasons(s(1), s(2)).expect("both systems exist");
    assert!(reasons.iter().any(|reason| matches!(
        reason,
        BlockReason::ResourceConflict {
            resource,
            first: AccessMode::Write,
            second: AccessMode::Write,
        } if *resource == r(1)
    )));
}

#[test]
fn read_write_conflict_is_serialized_in_stable_order() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "inventory")],
        &[
            worker(
                1,
                "read_inventory",
                vec![ResourceAccess::read(r(1))],
                vec![],
            ),
            worker(2, "drop_item", vec![ResourceAccess::write(r(1))], vec![]),
        ],
    )
    .expect("valid declarations");

    assert_eq!(stage_ids(graph.plan()), vec![vec![s(1)], vec![s(2)]]);
    let reasons = graph.block_reasons(s(1), s(2)).unwrap();
    assert!(reasons.iter().any(|reason| matches!(
        reason,
        BlockReason::ResourceConflict {
            first: AccessMode::Read,
            second: AccessMode::Write,
            ..
        }
    )));
}

#[test]
fn transitive_dependencies_keep_their_order() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "round")],
        &[
            worker(1, "spawn", vec![ResourceAccess::write(r(1))], vec![]),
            worker(
                2,
                "assign_roles",
                vec![ResourceAccess::read(r(1))],
                vec![s(1)],
            ),
            worker(
                3,
                "start_round",
                vec![ResourceAccess::read(r(1))],
                vec![s(2)],
            ),
        ],
    )
    .expect("valid declarations");

    assert_eq!(
        stage_ids(graph.plan()),
        vec![vec![s(1)], vec![s(2)], vec![s(3)]]
    );
    let reasons = graph.block_reasons(s(1), s(3)).unwrap();
    assert!(reasons.iter().any(|reason| matches!(
        reason,
        BlockReason::ExplicitDependency { path } if path == &[s(1), s(2), s(3)]
    )));
    assert_eq!(graph.plan().sequential_order(), &[s(1), s(2), s(3)]);
}

#[test]
fn explicit_mandatory_order_overrides_stable_conflict_order() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "players")],
        &[
            worker(1, "later", vec![ResourceAccess::write(r(1))], vec![s(2)]),
            worker(2, "earlier", vec![ResourceAccess::write(r(1))], vec![]),
        ],
    )
    .expect("valid declarations");

    // Both write the same resource, but the explicit dependency wins over id 1 < id 2.
    assert_eq!(stage_ids(graph.plan()), vec![vec![s(2)], vec![s(1)]]);
    let reasons = graph.block_reasons(s(1), s(2)).unwrap();
    assert!(reasons.iter().any(|reason| matches!(
        reason,
        BlockReason::ExplicitDependency { path } if path == &[s(2), s(1)]
    )));
}

#[test]
fn cycles_are_rejected_before_a_plan_exists() {
    let error = sl_dependencies::DependencyGraph::build(
        &[res(1, "round")],
        &[
            worker(1, "a", vec![], vec![s(3)]),
            worker(2, "b", vec![], vec![s(1)]),
            worker(3, "c", vec![], vec![s(2)]),
        ],
    )
    .expect_err("cycle must be rejected");

    assert_eq!(error, GraphError::Cycle(vec![s(1), s(2), s(3), s(1)]));
}

#[test]
fn owner_thread_systems_are_never_worker_tasks() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "world")],
        &[
            owner(1, "plugin_tick", vec![ResourceAccess::read(r(1))], vec![]),
            worker(2, "physics", vec![ResourceAccess::read(r(1))], vec![]),
        ],
    )
    .expect("valid declarations");

    assert_eq!(stage_ids(graph.plan()), vec![vec![s(1)], vec![s(2)]]);
    assert!(!graph.plan().stages()[0].is_parallel());
    assert_eq!(graph.plan().stages()[0].context(), ExecutionContext::Owner);
    assert_eq!(graph.plan().stages()[1].context(), ExecutionContext::Worker);

    assert!(matches!(
        AccessScope::begin(s(1), &graph),
        Err(AccessViolation::WrongContext {
            system,
            required: ExecutionContext::Owner,
            attempted: ExecutionContext::Worker,
        }) if system == s(1)
    ));
    assert!(AccessScope::begin(s(2), &graph).is_ok());
    // Sequential mode may run every system on the owner thread.
    let token = sl_dependencies::OwnerToken::new();
    assert!(OwnerScope::begin(s(1), &graph, &token).is_ok());
    assert!(OwnerScope::begin(s(2), &graph, &token).is_ok());
    assert!(graph.block_reasons(s(1), s(2)).unwrap().iter().any(
        |reason| matches!(reason, BlockReason::OwnerThreadOnly { system } if *system == s(1))
    ));
}

#[test]
fn two_independent_owner_systems_share_a_sequential_stage() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "world")],
        &[
            owner(1, "plugins", vec![ResourceAccess::read(r(1))], vec![]),
            owner(2, "console", vec![ResourceAccess::read(r(1))], vec![]),
        ],
    )
    .unwrap();

    assert_eq!(stage_ids(graph.plan()), vec![vec![s(1), s(2)]]);
    assert_eq!(graph.plan().stages()[0].context(), ExecutionContext::Owner);
    assert!(!graph.plan().stages()[0].is_parallel());
}

#[test]
fn plan_and_commit_order_are_stable_across_declaration_order() {
    let resources = [res(1, "a"), res(2, "b"), res(3, "c")];
    let forward = [
        worker(1, "one", vec![ResourceAccess::write(r(1))], vec![]),
        worker(2, "two", vec![ResourceAccess::write(r(2))], vec![s(1)]),
        worker(3, "three", vec![ResourceAccess::write(r(3))], vec![s(2)]),
    ];
    let reversed = [forward[2].clone(), forward[1].clone(), forward[0].clone()];

    let first = sl_dependencies::DependencyGraph::build(&resources, &forward).unwrap();
    let second = sl_dependencies::DependencyGraph::build(&resources, &reversed).unwrap();

    assert_eq!(first.plan(), second.plan());
    assert_eq!(first.plan().sequential_order(), &[s(1), s(2), s(3)]);
    for stage in first.plan().stages() {
        assert_eq!(stage.systems(), stage.commit_order());
    }
}

#[test]
fn sequential_order_preserves_dependencies_and_conflict_order() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "players"), res(2, "doors")],
        &[
            worker(1, "a", vec![ResourceAccess::write(r(1))], vec![]),
            worker(2, "b", vec![ResourceAccess::write(r(2))], vec![s(1)]),
            worker(3, "c", vec![ResourceAccess::write(r(1))], vec![]),
        ],
    )
    .unwrap();

    let position = |id| {
        graph
            .plan()
            .sequential_order()
            .iter()
            .position(|&x| x == id)
            .unwrap()
    };
    assert!(position(s(1)) < position(s(2)));
    assert!(position(s(1)) < position(s(3)));
    for pair in graph.parallelism_report() {
        assert_ne!(
            graph.plan().stage_of(pair.first),
            graph.plan().stage_of(pair.second)
        );
    }
}

#[test]
fn worker_scopes_are_send() {
    fn assert_send<T: Send>() {}
    assert_send::<AccessScope<'static>>();
}

#[test]
fn graph_cache_hits_are_exact_and_allocation_free() {
    let resources = [res(1, "players")];
    let systems = [
        worker(1, "a", vec![ResourceAccess::write(r(1))], vec![]),
        worker(2, "b", vec![ResourceAccess::write(r(1))], vec![]),
    ];
    let mut cache = GraphCache::new();
    cache.get_or_build(&resources, &systems).unwrap();
    let initial_generation = cache.generation();
    let plan_before = cache.graph().unwrap().plan().clone();

    cache.get_or_build(&resources, &systems).unwrap();
    assert_eq!(cache.generation(), initial_generation);

    // Reordering rebuilds once (exact key), but the resulting plan is still identical.
    let reversed_resources = [res(1, "players")];
    let reversed_systems = [systems[1].clone(), systems[0].clone()];
    cache
        .get_or_build(&reversed_resources, &reversed_systems)
        .unwrap();
    assert_eq!(cache.generation(), initial_generation + 1);
    assert_eq!(cache.graph().unwrap().plan(), &plan_before);

    let changed = [
        systems[0].clone(),
        worker(2, "b", vec![ResourceAccess::write(r(1))], vec![s(1)]),
    ];
    cache.get_or_build(&resources, &changed).unwrap();
    assert_eq!(cache.generation(), initial_generation + 2);

    cache.invalidate();
    cache.get_or_build(&resources, &changed).unwrap();
    assert_eq!(cache.generation(), initial_generation + 3);
}

#[test]
fn erroneous_access_declarations_are_rejected() {
    let resources = [res(1, "players")];

    let duplicate = sl_dependencies::DependencyGraph::build(
        &resources,
        &[worker(
            1,
            "a",
            vec![ResourceAccess::read(r(1)), ResourceAccess::read(r(1))],
            vec![],
        )],
    )
    .expect_err("duplicate access must fail");
    assert_eq!(
        duplicate,
        GraphError::DuplicateAccess {
            system: s(1),
            resource: r(1),
        }
    );

    let mixed = sl_dependencies::DependencyGraph::build(
        &resources,
        &[worker(
            1,
            "a",
            vec![ResourceAccess::read(r(1)), ResourceAccess::write(r(1))],
            vec![],
        )],
    )
    .expect_err("mixed modes must fail");
    assert_eq!(
        mixed,
        GraphError::ConflictingAccessModes {
            system: s(1),
            resource: r(1),
            first: AccessMode::Read,
            second: AccessMode::Write,
        }
    );

    let unknown_resource = sl_dependencies::DependencyGraph::build(
        &resources,
        &[worker(1, "a", vec![ResourceAccess::read(r(9))], vec![])],
    )
    .expect_err("unregistered resource must fail");
    assert_eq!(
        unknown_resource,
        GraphError::UnknownResource {
            system: s(1),
            resource: r(9),
        }
    );

    let self_dependency =
        sl_dependencies::DependencyGraph::build(&resources, &[worker(1, "a", vec![], vec![s(1)])])
            .expect_err("self dependency must fail");
    assert_eq!(self_dependency, GraphError::SelfDependency(s(1)));

    let unknown_dependency =
        sl_dependencies::DependencyGraph::build(&resources, &[worker(1, "a", vec![], vec![s(9)])])
            .expect_err("unknown dependency must fail");
    assert_eq!(
        unknown_dependency,
        GraphError::UnknownDependency {
            system: s(1),
            dependency: s(9),
        }
    );

    let duplicate_dependency = sl_dependencies::DependencyGraph::build(
        &resources,
        &[
            worker(1, "a", vec![], vec![s(2), s(2)]),
            worker(2, "b", vec![], vec![]),
        ],
    )
    .expect_err("duplicate dependency must fail");
    assert_eq!(
        duplicate_dependency,
        GraphError::DuplicateDependency {
            system: s(1),
            dependency: s(2),
        }
    );

    let duplicate_system = sl_dependencies::DependencyGraph::build(
        &resources,
        &[
            worker(1, "a", vec![], vec![]),
            worker(1, "b", vec![], vec![]),
        ],
    )
    .expect_err("duplicate id must fail");
    assert_eq!(duplicate_system, GraphError::DuplicateSystem(s(1)));

    let invalid_id = sl_dependencies::DependencyGraph::build(&[res(0, "invalid")], &[])
        .expect_err("zero id must fail");
    assert_eq!(invalid_id, GraphError::InvalidResourceId(r(0)));
}

#[test]
fn boundary_detects_undeclared_and_mismatched_access() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "players"), res(2, "inventory"), res(3, "doors")],
        &[worker(
            1,
            "system",
            vec![ResourceAccess::read(r(1)), ResourceAccess::write(r(2))],
            vec![],
        )],
    )
    .unwrap();

    let mut scope = AccessScope::begin(s(1), &graph).unwrap();
    assert_eq!(scope.read(r(1)), Ok(()));
    assert_eq!(
        scope.write(r(1)),
        Err(AccessViolation::ModeMismatch {
            system: s(1),
            resource: r(1),
            declared: AccessMode::Read,
            attempt: AccessMode::Write,
        })
    );
    // A declared write also permits reads; the effective mode stays Write.
    assert_eq!(scope.read(r(2)), Ok(()));
    assert_eq!(
        scope.read(r(3)),
        Err(AccessViolation::Undeclared {
            system: s(1),
            resource: r(3),
            attempt: AccessMode::Read,
        })
    );

    let report = scope.finish();
    assert_eq!(
        report.observed,
        vec![(r(1), AccessMode::Read), (r(2), AccessMode::Write)]
    );
    assert!(report.all_declared_used());
}

#[test]
fn boundary_reports_over_declaration_without_failing() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "players"), res(2, "doors")],
        &[worker(
            1,
            "system",
            vec![ResourceAccess::read(r(1)), ResourceAccess::read(r(2))],
            vec![],
        )],
    )
    .unwrap();

    let token = sl_dependencies::OwnerToken::new();
    let mut scope = OwnerScope::begin(s(1), &graph, &token).unwrap();
    assert_eq!(scope.read(r(1)), Ok(()));
    let report = scope.finish();
    assert_eq!(report.declared_but_unused, vec![r(2)]);
    assert!(!report.all_declared_used());
}

#[test]
fn diagnostics_explain_indirect_serialization() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "players"), res(2, "doors")],
        &[
            worker(1, "damage", vec![ResourceAccess::write(r(1))], vec![]),
            worker(2, "lights", vec![ResourceAccess::write(r(2))], vec![]),
            worker(3, "respawn", vec![ResourceAccess::write(r(1))], vec![]),
        ],
    )
    .unwrap();

    assert_eq!(stage_ids(graph.plan()), vec![vec![s(1), s(2)], vec![s(3)]]);
    let reasons = graph.block_reasons(s(2), s(3)).unwrap();
    assert!(reasons.iter().any(|reason| matches!(
        reason,
        BlockReason::StageSeparation {
            earlier_stage: 0,
            later_stage: 1,
            caused_by,
        } if caused_by == &[s(1)]
    )));
    assert_eq!(graph.parallelism_report().len(), 2);
}

#[test]
fn empty_graph_and_resource_free_systems_are_valid() {
    let empty = sl_dependencies::DependencyGraph::build(&[], &[]).unwrap();
    assert!(empty.plan().is_empty());
    assert_eq!(empty.edge_count(), 0);

    let graph = sl_dependencies::DependencyGraph::build(
        &[],
        &[
            worker(1, "pure_a", vec![], vec![]),
            worker(2, "pure_b", vec![], vec![s(1)]),
        ],
    )
    .unwrap();
    assert_eq!(stage_ids(graph.plan()), vec![vec![s(1)], vec![s(2)]]);
    assert_eq!(graph.parallelism_report().len(), 1);
}

#[test]
fn multiple_readers_share_a_stage_but_a_writer_is_separate() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "players")],
        &[
            worker(3, "writer", vec![ResourceAccess::write(r(1))], vec![]),
            worker(1, "reader_a", vec![ResourceAccess::read(r(1))], vec![]),
            worker(2, "reader_b", vec![ResourceAccess::read(r(1))], vec![]),
        ],
    )
    .unwrap();

    assert_eq!(stage_ids(graph.plan()), vec![vec![s(1), s(2)], vec![s(3)]]);
    assert_eq!(graph.block_reasons(s(1), s(2)), Some(vec![]));
}

#[test]
fn complex_transitive_dependencies_are_respected() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "a"), res(2, "b")],
        &[
            worker(
                1,
                "finish",
                vec![ResourceAccess::write(r(2))],
                vec![s(2), s(3)],
            ),
            worker(2, "middle", vec![ResourceAccess::read(r(1))], vec![s(4)]),
            worker(3, "side", vec![ResourceAccess::write(r(1))], vec![s(4)]),
            worker(4, "start", vec![ResourceAccess::write(r(1))], vec![]),
        ],
    )
    .unwrap();

    let position = |id| {
        graph
            .plan()
            .sequential_order()
            .iter()
            .position(|&x| x == id)
            .unwrap()
    };
    assert!(position(s(4)) < position(s(2)));
    assert!(position(s(4)) < position(s(3)));
    assert!(position(s(2)) < position(s(1)));
    assert!(position(s(3)) < position(s(1)));
}

#[test]
fn conflicts_do_not_create_extra_dependencies() {
    // Explicit edges go against numeric id (3 -> 1, 3 -> 2), and all systems write one
    // resource. The conflict between 1 and 2 is resolved during stage formation instead of
    // adding a non-mandatory edge to the DAG.
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "players")],
        &[
            worker(1, "a", vec![ResourceAccess::write(r(1))], vec![s(3)]),
            worker(2, "b", vec![ResourceAccess::write(r(1))], vec![s(3)]),
            worker(3, "c", vec![ResourceAccess::write(r(1))], vec![]),
        ],
    )
    .expect("explicit DAG must not be rejected because of a conflict");

    assert_eq!(
        stage_ids(graph.plan()),
        vec![vec![s(3)], vec![s(1)], vec![s(2)]]
    );
}

#[test]
fn scope_is_bound_to_one_graph_build() {
    let first = sl_dependencies::DependencyGraph::build(
        &[res(1, "players")],
        &[worker(1, "a", vec![ResourceAccess::read(r(1))], vec![])],
    )
    .unwrap();
    let second = sl_dependencies::DependencyGraph::build(
        &[res(1, "players")],
        &[worker(1, "a", vec![ResourceAccess::write(r(1))], vec![])],
    )
    .unwrap();

    let scope = AccessScope::begin(s(1), &first).unwrap();
    assert!(scope.is_valid_for(&first));
    assert!(!scope.is_valid_for(&second));
    assert_eq!(scope.graph_id(), first.id());
    assert_ne!(scope.graph_id(), second.id());
}

#[test]
fn transitive_dependents_support_failure_handling() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "a"), res(2, "b")],
        &[
            worker(1, "root", vec![ResourceAccess::write(r(1))], vec![]),
            worker(2, "child", vec![ResourceAccess::read(r(2))], vec![s(1)]),
            worker(3, "grandchild", vec![], vec![s(2)]),
            worker(4, "independent", vec![], vec![]),
        ],
    )
    .unwrap();

    let dependents = graph.transitive_dependents(s(1)).unwrap();
    assert_eq!(dependents, [s(2), s(3)].into_iter().collect());
    assert!(graph.transitive_dependents(s(3)).unwrap().is_empty());
    assert_eq!(graph.transitive_dependents(s(9)), None);
}

#[test]
fn failed_cache_build_keeps_the_previous_graph() {
    let resources = [res(1, "players")];
    let good = [worker(1, "a", vec![ResourceAccess::read(r(1))], vec![])];
    let bad = [worker(1, "a", vec![ResourceAccess::read(r(1))], vec![s(9)])];

    let mut cache = GraphCache::new();
    cache.get_or_build(&resources, &good).unwrap();
    let generation = cache.generation();
    let graph_id = cache.graph().unwrap().id();

    assert!(cache.get_or_build(&resources, &bad).is_err());
    assert_eq!(cache.generation(), generation);
    assert_eq!(cache.graph().unwrap().id(), graph_id);
}

#[test]
fn block_reasons_rejects_unknown_ids() {
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "players")],
        &[worker(1, "a", vec![ResourceAccess::read(r(1))], vec![])],
    )
    .unwrap();
    assert_eq!(graph.block_reasons(s(1), s(9)), None);
    assert_eq!(graph.block_reasons(s(9), s(1)), None);
}

#[test]
fn owner_token_binds_to_the_current_thread() {
    let token = sl_dependencies::OwnerToken::new();
    assert!(token.is_current_thread());
    let graph = sl_dependencies::DependencyGraph::build(
        &[res(1, "players")],
        &[owner(1, "plugin", vec![ResourceAccess::read(r(1))], vec![])],
    )
    .unwrap();
    let scope = OwnerScope::begin(s(1), &graph, &token).unwrap();
    assert!(std::ptr::eq(scope.token(), &token));
}
