//! Virtual-clock simulation and property checks for the adaptive scheduler.
//!
//! The model never sleeps and never reads a real clock. It feeds the engine synthetic queues,
//! completions and resource changes, then checks invariants that an independent owner-side model
//! can verify from the returned decision alone.

use std::time::Duration;

use sl_scheduler::{
    AdaptiveScheduler, Completion, CpuCapacity, DeferReason, Diagnostic, Fraction, Health,
    PolicyConfig, Priority, SchedulerInput, SubsystemId, TaskId, TaskKind, TaskRequest, Timestamp,
    WorkerSnapshot,
};

const SUBSYSTEM: SubsystemId = SubsystemId::new(1);

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound.max(1)
    }
}

fn now(step: u64) -> Timestamp {
    Timestamp::from_micros(step * 50_000)
}

fn generation(step: u64, rng: &mut Rng) -> Vec<TaskRequest> {
    // Empty server, gradual growth, flood, and periodic oscillation in one deterministic stream.
    let wave = (step / 7) % 4;
    let base = if step < 4 {
        0
    } else if step < 10 {
        (step - 3) as usize
    } else if step < 16 {
        10
    } else {
        [2, 6, 11, 4][wave as usize]
    };
    let count = base + rng.below(3) as usize;
    let mut tasks = Vec::with_capacity(count);
    for index in 0..count {
        let id = step * 32 + index as u64 + 1;
        let priority = Priority::from_rank(rng.below(4) as usize).expect("rank is in range");
        let mut request = TaskRequest::new(
            TaskId::new(id),
            SUBSYSTEM,
            TaskKind::new(rng.below(3) as u16),
            priority,
            rng.below(4) == 0,
            None,
            now(step),
        );
        // Dependencies only point backwards in this queue, so the independent model can check
        // topological order without reproducing cycle detection.
        if index > 0 && rng.below(5) == 0 {
            request.depends_on.push(TaskId::new(id - 1));
        }
        if rng.below(7) == 0 {
            request.conflict_key = Some(rng.below(3));
        }
        if rng.below(20) == 0 {
            request.epoch = 1;
        }
        tasks.push(request);
    }
    tasks
}

fn completions(previous: &[TaskRequest], rng: &mut Rng) -> Vec<Completion> {
    let mut result = Vec::new();
    for request in previous {
        if rng.below(4) == 0 {
            continue;
        }
        result.push(Completion {
            id: request.id,
            subsystem: request.subsystem,
            kind: request.kind,
            duration: Duration::from_micros(200 + rng.below(600)),
            cpu_duration: Some(Duration::from_micros(100 + rng.below(400))),
            wait: Duration::from_micros(rng.below(150)),
        });
    }
    result
}

fn apply_resource_script(engine: &mut AdaptiveScheduler, step: u64) {
    match step {
        10 => engine.set_external_budget(Some(
            sl_scheduler::ExternalCpuBudget::share(Fraction::from_percent(50), 1).unwrap(),
        )),
        20 => engine
            .set_mode(sl_scheduler::PolicyMode::Fixed)
            .expect("mode validates"),
        30 => engine.set_external_budget(Some(
            sl_scheduler::ExternalCpuBudget::new(Fraction::from_percent(75), Some(2), 2).unwrap(),
        )),
        40 => engine
            .set_mode(sl_scheduler::PolicyMode::Auto)
            .expect("mode validates"),
        50 => engine.set_capacity(CpuCapacity::new(8, 6_000_000)),
        60 => engine.set_external_budget(Some(sl_scheduler::ExternalCpuBudget::suspended(3))),
        75 => engine.set_external_budget(None),
        80 => engine
            .set_mode(sl_scheduler::PolicyMode::BoundedHybrid)
            .expect("mode validates"),
        90 => engine.set_external_budget(Some(
            sl_scheduler::ExternalCpuBudget::share(Fraction::from_percent(25), 4).unwrap(),
        )),
        _ => {}
    }
}

fn check_decision(
    decision: &sl_scheduler::Decision,
    queue: &[TaskRequest],
    config: &PolicyConfig,
    previous_fraction: Option<Fraction>,
    boundary_change: bool,
) {
    assert!(decision.budget_fraction.get() <= 1_000_000);
    assert!(decision.worker_quota >= 1);
    assert!(decision.allocated_core_micros <= decision.available_core_micros);
    assert!(
        decision.budget_ns
            <= 50_000_000u64.saturating_mul(decision.available_core_micros as u64 / 1_000_000 + 1)
    );
    assert!(decision.diagnostics.len() <= 96);
    assert!(decision.deferrals.len() <= queue.len());
    assert!(decision.admissions.len() <= queue.len());

    let mut sequences = Vec::with_capacity(decision.admissions.len());
    let mut admitted_keys = std::collections::HashSet::new();
    let mut position = std::collections::HashMap::new();
    for (index, request) in queue.iter().enumerate() {
        position.insert(request.id, index);
    }
    for admission in &decision.admissions {
        sequences.push(admission.sequence);
        let request = &admission.request;
        assert!(queue.iter().any(|queued| queued.id == request.id));
        if let Some(key) = request.conflict_key {
            assert!(
                admitted_keys.insert(key),
                "conflicting tasks were admitted together"
            );
        }
        for dependency in &request.depends_on {
            if let Some(&dep_index) = position.get(dependency) {
                let dep = &queue[dep_index];
                if dep.epoch == request.epoch {
                    let dep_sequence = decision
                        .admissions
                        .iter()
                        .find(|candidate| candidate.request.id == *dependency)
                        .map_or(usize::MAX, |candidate| candidate.sequence);
                    assert!(
                        dep_sequence > 0 && dep_sequence < admission.sequence,
                        "dependency order violated for {}",
                        request.id
                    );
                }
            }
        }
    }
    sequences.sort_unstable();
    assert_eq!(sequences, (1..=sequences.len()).collect::<Vec<_>>());

    for request in queue {
        let admitted = decision.admitted(request.id);
        let deferred = decision.deferrals.iter().any(|d| d.id == request.id);
        assert!(
            admitted ^ deferred,
            "every task must be accounted for exactly once"
        );
        if !admitted && request.mandatory {
            assert!(
                decision
                    .deferrals
                    .iter()
                    .any(|d| d.id == request.id && d.reason != DeferReason::DuplicateTaskId)
            );
            assert!(decision.diagnostics.iter().any(|d| matches!(
                d,
                Diagnostic::MandatoryDeferred { id, .. } if *id == request.id
            )));
        }
    }

    if let Some(previous) = previous_fraction
        && !boundary_change
    {
        let delta = previous.get().abs_diff(decision.budget_fraction.get());
        assert!(
            delta <= config.max_change_per_step.get(),
            "rate limit violated: {previous} -> {}",
            decision.budget_fraction
        );
    }
}

fn run_scenario(seed: u64, check: bool) -> Vec<sl_scheduler::Decision> {
    let config = PolicyConfig::default();
    let capacity = CpuCapacity::new(4, 4_000_000);
    let mut engine = AdaptiveScheduler::new(capacity, config, now(0)).unwrap();
    let workers = WorkerSnapshot::new(4, 0);
    let mut rng = Rng::new(seed);
    let mut previous: Vec<TaskRequest> = Vec::new();
    let mut previous_fraction = None;
    let mut decisions = Vec::with_capacity(120);

    for step in 0..120 {
        apply_resource_script(&mut engine, step);
        let queue = generation(step, &mut rng);
        let measured = completions(&previous, &mut rng);
        let input = SchedulerInput {
            now: now(step),
            queue: &queue,
            completions: &measured,
            committed: &[],
            workers,
            tick_duration: if (30..36).contains(&step) {
                // Short physical spike: two windows of extreme pressure.
                Duration::from_millis(200)
            } else {
                Duration::ZERO
            },
            deadline_misses: 0,
            lock_wait: if step % 17 == 0 {
                Duration::from_millis(5)
            } else {
                Duration::ZERO
            },
        };
        let decision = engine.schedule(input);
        if check {
            let boundary_change = decision.diagnostics.iter().any(|d| {
                matches!(
                    d,
                    Diagnostic::ModeChanged { .. }
                        | Diagnostic::ExternalBudget { .. }
                        | Diagnostic::ExternalBudgetRemoved { .. }
                        | Diagnostic::CapacityChanged { .. }
                )
            });
            check_decision(
                &decision,
                &queue,
                &config,
                previous_fraction,
                boundary_change,
            );
        }
        previous_fraction = Some(decision.budget_fraction);
        previous = decision
            .admissions
            .iter()
            .map(|admission| admission.request.clone())
            .collect();
        decisions.push(decision);
    }
    decisions
}

#[test]
fn deterministic_replay_matches_decision_by_decision() {
    let first = run_scenario(0x5A17, true);
    let second = run_scenario(0x5A17, false);
    assert_eq!(first.len(), second.len());
    for (index, (left, right)) in first.iter().zip(second.iter()).enumerate() {
        assert_eq!(left, right, "replay diverged at step {index}");
    }
}

#[test]
fn seeded_workloads_and_resource_changes_keep_the_invariants() {
    for seed in 1..=12 {
        let decisions = run_scenario(seed, true);
        let last = decisions.last().expect("scenario has decisions");
        assert!(last.suppressed_diagnostics < usize::MAX);
        assert!(last.mandatory_deferred <= 32);
    }
}

#[test]
fn overload_followed_by_quiet_windows_stabilises() {
    let config = PolicyConfig::default();
    let mut engine =
        AdaptiveScheduler::new(CpuCapacity::new(4, 4_000_000), config, now(0)).unwrap();
    let workers = WorkerSnapshot::new(4, 0);
    let mut peak = Health::Normal;
    for step in 0..8 {
        let decision = engine.schedule(SchedulerInput {
            now: now(step),
            queue: &[],
            completions: &[],
            committed: &[],
            workers,
            tick_duration: Duration::from_millis(200),
            deadline_misses: 4,
            lock_wait: Duration::ZERO,
        });
        peak = peak.max(decision.health);
    }
    assert_eq!(peak, Health::Emergency);

    let mut recovered = peak;
    for step in 8..60 {
        recovered = engine
            .schedule(SchedulerInput {
                now: now(step),
                queue: &[],
                completions: &[],
                committed: &[],
                workers,
                tick_duration: Duration::ZERO,
                deadline_misses: 0,
                lock_wait: Duration::ZERO,
            })
            .health;
    }
    assert_eq!(recovered, Health::Normal);
}

#[test]
fn resource_scenarios_for_logical_cpu_counts_are_bounded() {
    // 1, 2, 4, 6, 8, 12, 16, 32 and 64 logical processors. Capacity is derived conservatively:
    // an unknown topology never counts more than half of the logical processors as full cores.
    for logical in [1, 2, 4, 6, 8, 12, 16, 32, 64] {
        let core_equivalents = (logical / 2).max(1);
        let capacity = CpuCapacity::new(logical, (core_equivalents * 1_000_000) as u32);
        let config = PolicyConfig::default();
        let mut engine = AdaptiveScheduler::new(capacity, config, now(0)).unwrap();
        let decision = engine.schedule(SchedulerInput {
            now: now(1),
            queue: &[],
            completions: &[],
            committed: &[],
            workers: WorkerSnapshot::new(logical, 0),
            tick_duration: Duration::ZERO,
            deadline_misses: 0,
            lock_wait: Duration::ZERO,
        });
        assert!(decision.worker_quota <= logical);
        assert!(decision.allocated_core_micros <= capacity.core_micros);
        assert_eq!(decision.available_core_micros, capacity.core_micros);
    }
}
