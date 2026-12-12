//! Integration tests for the public slice of the adaptive policy engine.
//!
//! They exercise `AdaptiveScheduler` only through its owner-facing API: no threads, no wall
//! clock and no background work are involved.

use std::time::Duration;

use sl_scheduler::{
    AdaptiveScheduler, Completion, ControlBounds, CpuCapacity, Deadline, DeferReason, Diagnostic,
    ExternalCpuBudget, FixedPolicy, Fraction, Health, PolicyConfig, PolicyMode, Priority,
    SchedulerInput, SubsystemId, TaskId, TaskKind, TaskRequest, Timestamp, WorkerSnapshot,
};

const SUBSYSTEM: SubsystemId = SubsystemId::new(1);
const KIND_A: TaskKind = TaskKind::new(10);
const KIND_B: TaskKind = TaskKind::new(11);

fn t(micros: u64) -> Timestamp {
    Timestamp::from_micros(micros)
}

fn task(
    id: u64,
    priority: Priority,
    kind: TaskKind,
    mandatory: bool,
    enqueued_at: Timestamp,
) -> TaskRequest {
    TaskRequest::new(
        TaskId::new(id),
        SUBSYSTEM,
        kind,
        priority,
        mandatory,
        None,
        enqueued_at,
    )
}

fn completion(id: u64, kind: TaskKind, duration: Duration) -> Completion {
    Completion {
        id: TaskId::new(id),
        subsystem: SUBSYSTEM,
        kind,
        duration,
        cpu_duration: Some(duration),
        wait: Duration::ZERO,
    }
}

fn input<'a>(
    now: Timestamp,
    queue: &'a [TaskRequest],
    completions: &'a [Completion],
    workers: WorkerSnapshot,
) -> SchedulerInput<'a> {
    SchedulerInput {
        now,
        queue,
        completions,
        committed: &[],
        workers,
        tick_duration: Duration::ZERO,
        deadline_misses: 0,
        lock_wait: Duration::ZERO,
    }
}

fn scheduler(config: PolicyConfig, capacity: CpuCapacity) -> AdaptiveScheduler {
    AdaptiveScheduler::new(capacity, config, t(0)).expect("default policy config must validate")
}

fn train(
    engine: &mut AdaptiveScheduler,
    id: u64,
    kind: TaskKind,
    duration: Duration,
    now: Timestamp,
    workers: WorkerSnapshot,
) {
    let request = task(id, Priority::High, kind, false, now);
    let decision = engine.schedule(input(now, std::slice::from_ref(&request), &[], workers));
    assert!(decision.admitted(request.id));
    let measured = completion(id, kind, duration);
    engine.schedule(input(
        t(now.get() + 1_000),
        &[],
        std::slice::from_ref(&measured),
        workers,
    ));
}

fn diagnostics_contain(decision: &sl_scheduler::Decision, reason: DeferReason) -> bool {
    decision
        .deferrals
        .iter()
        .any(|deferral| deferral.reason == reason)
}

#[test]
fn retained_completion_buffers_do_not_leak_ids_across_windows() {
    let workers = WorkerSnapshot::new(2, 0);
    let mut engine = scheduler(PolicyConfig::default(), CpuCapacity::new(2, 2_000_000));
    let request = task(1, Priority::High, KIND_A, false, t(1_000));

    let first = engine.schedule(input(
        t(1_000),
        std::slice::from_ref(&request),
        &[],
        workers,
    ));
    assert!(first.admitted(request.id));
    let first_completion = completion(1, KIND_A, Duration::from_millis(2));
    let _ = engine.schedule(input(
        t(2_000),
        &[],
        std::slice::from_ref(&first_completion),
        workers,
    ));
    assert_eq!(engine.cost_model().known_ns(KIND_A), Some(2_000_000));

    let second = engine.schedule(input(
        t(3_000),
        std::slice::from_ref(&request),
        &[],
        workers,
    ));
    assert!(second.admitted(request.id));
    let second_completion = completion(1, KIND_A, Duration::from_millis(10));
    let _ = engine.schedule(input(
        t(4_000),
        &[],
        std::slice::from_ref(&second_completion),
        workers,
    ));
    assert_ne!(engine.cost_model().known_ns(KIND_A), Some(2_000_000));
}

#[test]
fn identical_histories_produce_identical_decisions() {
    let config = PolicyConfig::default();
    let capacity = CpuCapacity::new(4, 4_000_000);
    let mut first = scheduler(config, capacity);
    let mut second = scheduler(config, capacity);

    let now = t(50_000);
    let queue = [
        task(1, Priority::Critical, KIND_A, true, now),
        task(2, Priority::High, KIND_B, false, now),
        task(3, Priority::Background, KIND_A, false, now),
    ];
    let completions = [completion(10, KIND_A, Duration::from_millis(2))];
    let workers = WorkerSnapshot::new(4, 0);

    let one = first.schedule(input(now, &queue, &completions, workers));
    let two = second.schedule(input(now, &queue, &completions, workers));
    assert_eq!(one, two);
}

#[test]
fn mandatory_work_is_admitted_even_when_its_cost_overruns_the_budget() {
    let workers = WorkerSnapshot::new(1, 0);
    let mut engine = scheduler(PolicyConfig::default(), CpuCapacity::new(1, 1_000_000));
    train(
        &mut engine,
        100,
        KIND_A,
        Duration::from_millis(100),
        t(1_000),
        workers,
    );

    let mandatory = task(1, Priority::High, KIND_A, true, t(60_000));
    let optional = task(2, Priority::Normal, KIND_B, false, t(60_000));
    let decision = engine.schedule(input(
        t(110_000),
        &[mandatory.clone(), optional],
        &[],
        workers,
    ));
    assert!(decision.admitted(mandatory.id));
    assert!(decision.diagnostics.iter().any(
        |diagnostic| matches!(diagnostic, Diagnostic::MandatoryOverrun { id, .. } if *id == mandatory.id)
    ));

    // Two confirming windows are required before Emergency health.
    let _first_miss = engine.schedule(SchedulerInput {
        deadline_misses: 4,
        ..input(t(160_000), &[], &[], workers)
    });
    let emergency = engine.schedule(SchedulerInput {
        deadline_misses: 4,
        ..input(t(210_000), &[], &[], workers)
    });
    assert_eq!(emergency.health, Health::Emergency);
}

#[test]
fn mandatory_task_waits_for_its_low_priority_dependency() {
    let workers = WorkerSnapshot::new(2, 0);
    let mut engine = scheduler(PolicyConfig::default(), CpuCapacity::new(2, 2_000_000));
    let now = t(1_000);
    let mut dependency = task(1, Priority::Background, KIND_A, false, now);
    dependency.conflict_key = Some(77);
    let mut mandatory = task(2, Priority::Critical, KIND_B, true, now);
    mandatory.depends_on = vec![TaskId::new(1)];

    let decision = engine.schedule(input(
        now,
        &[mandatory.clone(), dependency.clone()],
        &[],
        workers,
    ));

    assert!(decision.admitted(dependency.id));
    assert!(decision.admitted(mandatory.id));
    let dep_sequence = decision
        .admissions
        .iter()
        .find(|admission| admission.request.id == dependency.id)
        .map_or(usize::MAX, |admission| admission.sequence);
    let mandatory_sequence = decision
        .admissions
        .iter()
        .find(|admission| admission.request.id == mandatory.id)
        .map_or(usize::MAX, |admission| admission.sequence);
    assert!(dep_sequence < mandatory_sequence);
}

#[test]
fn missing_and_stale_epoch_dependencies_are_never_silently_ignored() {
    let workers = WorkerSnapshot::new(4, 0);
    let mut engine = scheduler(PolicyConfig::default(), CpuCapacity::new(4, 4_000_000));
    let now = t(1_000);
    let mut missing = task(1, Priority::Critical, KIND_A, true, now);
    missing.depends_on = vec![TaskId::new(999)];
    let mut stale = task(2, Priority::Critical, KIND_A, true, now);
    stale.epoch = 3;
    stale.depends_on = vec![TaskId::new(1)];

    let decision = engine.schedule(input(now, &[missing.clone(), stale.clone()], &[], workers));

    assert!(!decision.admitted(missing.id));
    assert!(!decision.admitted(stale.id));
    assert_eq!(
        decision
            .deferrals
            .iter()
            .filter(|d| d.reason == DeferReason::DependencyUnavailable)
            .count(),
        2
    );
}

#[test]
fn admitted_dependency_from_another_epoch_is_unavailable() {
    let capacity = CpuCapacity::new(4, 4_000_000);
    let mut engine = scheduler(PolicyConfig::default(), capacity);
    let now = t(1_000);
    let source = task(1, Priority::Critical, KIND_A, true, now);
    let mut dependent = task(2, Priority::High, KIND_B, true, now);
    dependent.epoch = 1;
    dependent.depends_on = vec![source.id];
    let decision = engine.schedule(input(
        now,
        &[source.clone(), dependent.clone()],
        &[],
        WorkerSnapshot::new(4, 0),
    ));
    assert!(decision.admitted(source.id));
    assert!(decision.deferrals.iter().any(|deferred| {
        deferred.id == dependent.id && deferred.reason == DeferReason::DependencyUnavailable
    }));
}

#[test]
fn busy_workers_count_against_quota_and_phases_share_budget() {
    let mut engine = scheduler(
        PolicyConfig {
            mode: PolicyMode::Fixed,
            ..PolicyConfig::default()
        },
        CpuCapacity::new(4, 4_000_000),
    );
    let now = t(1_000);
    let queue = [task(1, Priority::High, KIND_A, false, now)];
    let busy = engine.schedule(input(now, &queue, &[], WorkerSnapshot::new(4, 1)));
    assert_eq!(busy.worker_quota, 1);
    assert_eq!(busy.deferrals[0].reason, DeferReason::WorkerLimit);
    let spent = engine.schedule_with_spent_budget(
        input(now, &queue, &[], WorkerSnapshot::new(4, 0)),
        busy.budget_ns,
    );
    assert!(spent.admissions.is_empty());
    assert_eq!(spent.budget_ns, 0);
}

#[test]
fn conflict_keys_and_cycles_are_diagnosed_without_dropping_tasks() {
    let workers = WorkerSnapshot::new(4, 0);
    let mut engine = scheduler(PolicyConfig::default(), CpuCapacity::new(4, 4_000_000));
    let now = t(1_000);
    let mut first = task(1, Priority::Critical, KIND_A, true, now);
    first.conflict_key = Some(5);
    let mut second = task(2, Priority::Critical, KIND_B, true, now);
    second.conflict_key = Some(5);
    let mut third = task(3, Priority::High, KIND_A, true, now);
    third.depends_on = vec![TaskId::new(4)];
    let mut fourth = task(4, Priority::High, KIND_B, true, now);
    fourth.depends_on = vec![TaskId::new(3)];

    let decision = engine.schedule(input(now, &[first, second, third, fourth], &[], workers));

    assert_eq!(decision.admissions.len(), 1);
    assert!(diagnostics_contain(&decision, DeferReason::ConflictKey));
    assert!(
        decision
            .diagnostics
            .iter()
            .any(|d| matches!(d, Diagnostic::DependencyCycle { .. }))
    );
    assert_eq!(decision.admissions.len() + decision.deferrals.len(), 4);
}

#[test]
fn starvation_guard_admits_an_old_task_whose_class_budget_is_spent() {
    let workers = WorkerSnapshot::new(3, 0);
    let mut engine = scheduler(PolicyConfig::default(), CpuCapacity::new(1, 1_000_000));
    train(
        &mut engine,
        100,
        KIND_A,
        Duration::from_millis(30),
        t(1_000),
        workers,
    );
    train(
        &mut engine,
        101,
        KIND_B,
        Duration::from_millis(30),
        t(2_000),
        workers,
    );
    let now = t(200_000);
    let recent = task(1, Priority::High, KIND_A, false, now);
    let old = task(2, Priority::High, KIND_B, false, t(10_000));

    let decision = engine.schedule(input(now, &[recent, old.clone()], &[], workers));

    assert_eq!(decision.health, Health::Normal);
    assert!(decision.admitted(old.id));
    assert!(decision.diagnostics.iter().any(
        |diagnostic| matches!(diagnostic, Diagnostic::StarvationGuard { id, .. } if *id == old.id)
    ));
}

#[test]
fn measured_cost_replaces_bounded_unknown_cost_probes() {
    let config = PolicyConfig {
        max_unknown_probes: 1,
        ..PolicyConfig::default()
    };
    let workers = WorkerSnapshot::new(4, 0);
    let mut engine = scheduler(config, CpuCapacity::new(4, 4_000_000));
    let now_one = t(50_000);
    let queue_one: Vec<_> = (1..=4)
        .map(|id| task(id, Priority::High, KIND_A, false, now_one))
        .collect();

    let first = engine.schedule(input(now_one, &queue_one, &[], workers));
    assert_eq!(first.admissions.len(), 1);
    assert_eq!(first.admissions[0].estimated_ns, 0);
    assert_eq!(
        first
            .deferrals
            .iter()
            .filter(|d| d.reason == DeferReason::UnknownCostProbeLimit)
            .count(),
        3
    );
    assert!(
        first
            .diagnostics
            .iter()
            .any(|d| matches!(d, Diagnostic::UnknownCostProbe { .. }))
    );

    let now_two = t(100_000);
    let queue_two: Vec<_> = (1..=4)
        .map(|id| task(id, Priority::High, KIND_A, false, now_two))
        .collect();
    let completions = [completion(1, KIND_A, Duration::from_millis(60))];

    let second = engine.schedule(input(now_two, &queue_two, &completions, workers));
    assert!(second.admissions.is_empty());
    assert_eq!(second.deferrals.len(), 4);
    assert!(
        second
            .deferrals
            .iter()
            .all(|d| d.reason == DeferReason::BudgetExhausted)
    );
}

#[test]
fn untrusted_completions_are_ignored_with_a_diagnostic() {
    let workers = WorkerSnapshot::new(2, 0);
    let mut engine = scheduler(PolicyConfig::default(), CpuCapacity::new(2, 2_000_000));
    let unknown = completion(999, KIND_A, Duration::from_millis(5));
    let decision = engine.schedule(input(t(1_000), &[], &[unknown], workers));
    assert!(
        decision
            .diagnostics
            .iter()
            .any(|d| matches!(d, Diagnostic::UnknownCompletion { .. }))
    );
    assert!(engine.cost_model().known_ns(KIND_A).is_none());
}

#[test]
fn external_budget_is_staged_revision_checked_and_removable() {
    let workers = WorkerSnapshot::new(4, 0);
    let mut engine = scheduler(PolicyConfig::default(), CpuCapacity::new(4, 4_000_000));
    let before = engine.schedule(input(t(0), &[], &[], workers));

    engine.set_external_budget(Some(
        ExternalCpuBudget::share(Fraction::from_percent(50), 7).expect("non-zero share validates"),
    ));
    let early = engine.schedule(input(t(10_000), &[], &[], workers));
    assert!(
        !early
            .diagnostics
            .iter()
            .any(|d| matches!(d, Diagnostic::ExternalBudget { .. }))
    );

    let after = engine.schedule(input(t(50_000), &[], &[], workers));
    assert!(
        after
            .diagnostics
            .iter()
            .any(|d| matches!(d, Diagnostic::ExternalBudget { revision: 7, .. }))
    );
    assert_eq!(after.budget_ns, before.budget_ns / 2);

    engine.set_external_budget(Some(
        ExternalCpuBudget::share(Fraction::from_percent(25), 6).expect("non-zero share validates"),
    ));
    let stale = engine.schedule(input(t(150_000), &[], &[], workers));
    assert!(
        !stale
            .diagnostics
            .iter()
            .any(|d| matches!(d, Diagnostic::ExternalBudget { .. }))
    );
    assert_eq!(stale.budget_ns, after.budget_ns);

    engine.set_external_budget(None);
    let removed = engine.schedule(input(t(250_000), &[], &[], workers));
    assert!(
        removed
            .diagnostics
            .iter()
            .any(|d| matches!(d, Diagnostic::ExternalBudgetRemoved { .. }))
    );
    // Idle downshifting may have lowered the controller fraction; capacity itself is restored.
    let expected = 4_000_000u64 * 50_000_000 / 1_000_000;
    assert_eq!(removed.budget_ns, removed.budget_fraction.mul_u64(expected));
    assert!(removed.budget_ns > stale.budget_ns);
}

#[test]
fn coordinator_disappearance_is_diagnosed_without_silently_changing_budget() {
    let workers = WorkerSnapshot::new(4, 0);
    let mut engine = scheduler(PolicyConfig::default(), CpuCapacity::new(4, 4_000_000));
    engine.set_external_budget(Some(
        ExternalCpuBudget::share(Fraction::from_percent(50), 9)
            .expect("non-zero share validates")
            .with_lease(Duration::from_millis(100)),
    ));
    let applied = engine.schedule(input(t(50_000), &[], &[], workers));
    let expected = applied.budget_ns;

    let stale = engine.schedule(input(t(150_000), &[], &[], workers));
    assert!(stale.diagnostics.iter().any(|d| matches!(
        d,
        Diagnostic::ExternalBudgetStale {
            revision: 9,
            age_micros: 100_000
        }
    )));
    assert_eq!(stale.budget_ns, expected);

    let repeated = engine.schedule(input(t(200_000), &[], &[], workers));
    assert!(
        !repeated
            .diagnostics
            .iter()
            .any(|d| matches!(d, Diagnostic::ExternalBudgetStale { .. }))
    );
    assert_eq!(repeated.budget_ns, expected);

    engine.set_external_budget(Some(
        ExternalCpuBudget::share(Fraction::from_percent(50), 10)
            .expect("non-zero share validates")
            .with_lease(Duration::from_millis(100)),
    ));
    let refreshed = engine.schedule(input(t(250_000), &[], &[], workers));
    assert!(
        refreshed
            .diagnostics
            .iter()
            .any(|d| matches!(d, Diagnostic::ExternalBudget { revision: 10, .. }))
    );
}

#[test]
fn suspended_external_budget_defers_all_tasks() {
    let workers = WorkerSnapshot::new(4, 0);
    let mut engine = scheduler(PolicyConfig::default(), CpuCapacity::new(4, 4_000_000));
    engine.set_external_budget(Some(ExternalCpuBudget::suspended(3)));
    let queue = [task(1, Priority::Critical, KIND_A, true, t(60_000))];

    let decision = engine.schedule(input(t(60_000), &queue, &[], workers));

    assert!(decision.admissions.is_empty());
    assert!(diagnostics_contain(&decision, DeferReason::Suspended));
    assert_eq!(decision.allocated_core_micros, 0);
}

#[test]
fn mode_changes_are_staged_to_a_decision_boundary() {
    let workers = WorkerSnapshot::new(4, 0);
    let mut engine = scheduler(PolicyConfig::default(), CpuCapacity::new(4, 4_000_000));
    let _baseline = engine.schedule(input(t(0), &[], &[], workers));
    engine
        .set_mode(PolicyMode::Fixed)
        .expect("mode change validates");
    assert_eq!(engine.mode(), PolicyMode::Auto);
    assert_eq!(engine.pending_mode(), Some(PolicyMode::Fixed));

    let early = engine.schedule(input(t(10_000), &[], &[], workers));
    assert_eq!(early.mode, PolicyMode::Auto);

    let applied = engine.schedule(input(t(50_000), &[], &[], workers));
    assert_eq!(applied.mode, PolicyMode::Fixed);
    assert!(applied.diagnostics.iter().any(|d| matches!(
        d,
        Diagnostic::ModeChanged {
            from: PolicyMode::Auto,
            to: PolicyMode::Fixed
        }
    )));
}

#[test]
fn fixed_and_bounded_hybrid_modes_respect_external_caps() {
    let fixed = PolicyConfig {
        mode: PolicyMode::Fixed,
        fixed: FixedPolicy {
            worker_quota: 4,
            fraction: Fraction::from_percent(80),
        },
        ..PolicyConfig::default()
    };
    let workers = WorkerSnapshot::new(4, 0);
    let mut engine = scheduler(fixed, CpuCapacity::new(4, 4_000_000));
    engine.set_external_budget(Some(
        ExternalCpuBudget::new(Fraction::from_percent(50), Some(2), 1).expect("budget validates"),
    ));
    let decision = engine.schedule(input(t(50_000), &[], &[], workers));
    assert_eq!(decision.budget_fraction, Fraction::from_percent(80));
    assert_eq!(decision.worker_quota, 2);
    assert_eq!(decision.allocated_core_micros, 1_600_000);

    let hybrid = PolicyConfig {
        mode: PolicyMode::BoundedHybrid,
        hybrid_bounds: ControlBounds {
            max_workers: 2,
            max_fraction: Fraction::from_percent(50),
            ..ControlBounds::default()
        },
        ..PolicyConfig::default()
    };
    let mut engine = scheduler(hybrid, CpuCapacity::new(8, 8_000_000));
    let decision = engine.schedule(input(t(50_000), &[], &[], WorkerSnapshot::new(8, 0)));
    assert!(decision.budget_fraction <= Fraction::from_percent(50));
    assert!(decision.worker_quota <= 2);
}

#[test]
fn overload_needs_two_windows_and_stabilises_after_relief() {
    let workers = WorkerSnapshot::new(4, 0);
    let mut engine = scheduler(PolicyConfig::default(), CpuCapacity::new(4, 4_000_000));
    let high = SchedulerInput {
        tick_duration: Duration::from_millis(200),
        ..input(t(50_000), &[], &[], workers)
    };
    let first = engine.schedule(high);
    assert_eq!(first.health, Health::Normal);
    assert!(first.raw_pressure > first.pressure);
    assert!(
        first
            .diagnostics
            .iter()
            .any(|d| matches!(d, Diagnostic::PressureSpikeHeld { .. }))
    );

    let second = engine.schedule(SchedulerInput {
        tick_duration: Duration::from_millis(200),
        ..input(t(100_000), &[], &[], workers)
    });
    assert_eq!(second.health, Health::Emergency);

    let mut recovered = second;
    for step in 2..=14 {
        recovered = engine.schedule(input(t(step * 50_000), &[], &[], workers));
    }
    assert_eq!(recovered.health, Health::Normal);
}

#[test]
fn deadline_risk_uses_remaining_slack_not_only_priority_changes() {
    let workers = WorkerSnapshot::new(2, 0);
    let mut engine = scheduler(PolicyConfig::default(), CpuCapacity::new(2, 2_000_000));
    let now = t(10_000);
    let mut request = task(1, Priority::Critical, KIND_A, true, now);
    request.deadline = Some(Deadline::hard(t(11_000)));

    let decision = engine.schedule(input(now, &[request], &[], workers));

    assert!(decision
        .diagnostics
        .iter()
        .any(|d| matches!(d, Diagnostic::DeadlineAtRisk { remaining_micros, .. } if *remaining_micros == 1_000)));
}

#[test]
fn duplicate_task_ids_are_deferred_not_executed_twice() {
    let workers = WorkerSnapshot::new(4, 0);
    let mut engine = scheduler(PolicyConfig::default(), CpuCapacity::new(4, 4_000_000));
    let now = t(1_000);
    let first = task(1, Priority::Critical, KIND_A, true, now);
    let duplicate = task(1, Priority::Critical, KIND_A, true, now);

    let decision = engine.schedule(input(now, &[first, duplicate], &[], workers));

    assert_eq!(decision.admissions.len(), 1);
    assert!(diagnostics_contain(&decision, DeferReason::DuplicateTaskId));
}

#[test]
fn clock_regression_never_dispatches_work() {
    let mut engine = scheduler(PolicyConfig::default(), CpuCapacity::new(4, 4_000_000));
    let queue = [task(1, Priority::High, KIND_A, false, t(0))];
    let workers = WorkerSnapshot::new(4, 0);

    let forward = engine.schedule(input(t(2_000), &queue, &[], workers));
    assert!(!forward.admissions.is_empty());

    let backward = engine.schedule(input(t(1_500), &queue, &[], workers));
    assert!(backward.admissions.is_empty());
    assert!(
        backward
            .diagnostics
            .iter()
            .any(|d| matches!(d, Diagnostic::ClockRegression { .. }))
    );
}
