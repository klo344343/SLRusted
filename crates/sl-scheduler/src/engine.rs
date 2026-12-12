//! The policy engine. It turns declarations and measurements into an ordered admission plan.
//!
//! Contract with the integrator:
//! - call [`AdaptiveScheduler::schedule`] once per decision opportunity with a snapshot of the
//!   owner queue and completions drained since the previous call;
//! - dispatch only [`Decision::admissions`] to the existing worker pool;
//! - apply budget/worker advisory values only at a safe execution boundary;
//! - merge task outputs in `Decision::admissions` order (`sequence`), never in completion order;
//! - keep the owner queue bounded; the engine reports overflow but cannot own the queue.
//!
//! The engine never calls `Instant::now()`, spawns a thread, touches game state or cancels work.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::Duration;

use crate::capacity::{CpuCapacity, DetectedCapacity, EffectiveCapacity, ExternalCpuBudget};
use crate::cost::CostModel;
use crate::policy::{ControlContext, Controller, Health, PolicyConfig, PolicyMode};
use crate::types::{
    Admission, Completion, DeferReason, Deferral, Diagnostic, Fraction, Priority, SchedulerInput,
    SubsystemId, TaskId, TaskRequest, Timestamp, micros,
};

/// Number of deadline misses that saturates the pressure input in one decision window.
const PRESSURE_MISS_CAP: u64 = 4;
/// A task is aged one rank after every multiple of its measured cost beyond this threshold.
const AGING_COST_MULTIPLIER: u64 = 2;
const MAX_AGING_STEPS: u8 = 3;
/// A hard deadline closer than one measured cost is reported as at risk.
const DEADLINE_RISK_MULTIPLIER: u64 = 1;
/// Queue wait becomes full pressure only after eight measured costs.
const PRESSURE_WAIT_HORIZON_MULTIPLIER: u64 = 8;
/// Upper bound on forced admissions of starving tasks per window.
const MAX_STARVATION_ADMISSIONS: usize = 2;
/// Low-priority mandatory work is promoted at most to High; dependencies can promote it further.
const MANDATORY_FLOOR: Priority = Priority::High;
/// Optional work can never outrank a Critical mandatory task.
const OPTIONAL_FLOOR: Priority = Priority::High;
/// Caps the in-flight id ledger independently of an operator's queue limit.
const MAX_INFLIGHT_IDS: usize = 8_192;
/// Bounds the diagnostic vector; `Decision::suppressed_diagnostics` reports the remainder.
const MAX_DIAGNOSTICS: usize = 96;

/// Result of one policy pass. Every list is deterministic for the same inputs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Decision {
    pub at: Timestamp,
    pub admissions: Vec<Admission>,
    pub deferrals: Vec<Deferral>,
    pub diagnostics: Vec<Diagnostic>,
    pub budget_ns: u64,
    pub budget_fraction: Fraction,
    pub worker_quota: usize,
    pub mode: PolicyMode,
    pub health: Health,
    /// Raw measurement from this window, before smoothing and confirmation.
    pub raw_pressure: Fraction,
    /// Controller input after EMA smoothing; authoritative for health decisions.
    pub pressure: Fraction,
    pub overload_subsystem: Option<SubsystemId>,
    pub queue_limit_exceeded: bool,
    pub mandatory_deferred: usize,
    pub suppressed_diagnostics: usize,
    // Runtime Monitor fields. All are derived from owner-supplied inputs, never invented.
    pub available_core_micros: u32,
    pub allocated_core_micros: u32,
    pub workers_total: usize,
    pub workers_busy: usize,
    pub scheduling_delay_micros: u64,
    pub deadline_misses: u32,
    pub lock_wait_micros: u64,
}

impl Decision {
    #[must_use]
    pub fn admitted(&self, id: TaskId) -> bool {
        self.admissions.iter().any(|a| a.request.id == id)
    }
}

/// CPU budget and scheduling policy for one server instance.
pub struct AdaptiveScheduler {
    capacity: CpuCapacity,
    config: PolicyConfig,
    cost: CostModel,
    controller: Controller,
    last_schedule: Option<Timestamp>,
    last_decision: Option<Timestamp>,
    external: Option<ExternalCpuBudget>,
    external_revision: Option<u64>,
    last_external_update: Option<Timestamp>,
    external_stale_reported: bool,
    pending_external: PendingExternal,
    pending_capacity: Option<CpuCapacity>,
    pending_config: Option<PolicyConfig>,
    pending_mode_change: Option<(PolicyMode, PolicyMode)>,
    capacity_limitations: Vec<&'static str>,
    limitations_emitted: bool,
    overload_subsystem: Option<SubsystemId>,
    inflight_ids: HashSet<TaskId>,
    inflight_order: VecDeque<(TaskId, Timestamp)>,
    // Scratch buffers are retained between decisions so repeated windows reuse their capacity.
    completion_scratch: Vec<Completion>,
    completion_ids: HashSet<TaskId>,
}

impl AdaptiveScheduler {
    pub fn new(
        capacity: CpuCapacity,
        config: PolicyConfig,
        now: Timestamp,
    ) -> Result<Self, crate::types::ConfigError> {
        config.validate()?;
        let cost = Self::configured_cost(&config);
        let controller = Controller::new(config.mode, capacity, now, &config);
        Ok(Self {
            capacity,
            config,
            cost,
            controller,
            last_schedule: None,
            last_decision: None,
            external: None,
            external_revision: None,
            last_external_update: None,
            external_stale_reported: false,
            pending_external: PendingExternal::Unchanged,
            pending_capacity: None,
            pending_config: None,
            pending_mode_change: None,
            capacity_limitations: Vec::new(),
            limitations_emitted: false,
            overload_subsystem: None,
            inflight_ids: HashSet::new(),
            inflight_order: VecDeque::new(),
            completion_scratch: Vec::new(),
            completion_ids: HashSet::new(),
        })
    }

    /// Constructs a scheduler from platform detection and keeps its limitations for diagnostics.
    pub fn with_detected_capacity(
        config: PolicyConfig,
        now: Timestamp,
    ) -> Result<Self, crate::types::ConfigError> {
        let DetectedCapacity {
            capacity,
            limitations,
        } = CpuCapacity::detect_with_limitations();
        let mut scheduler = Self::new(capacity, config, now)?;
        scheduler.capacity_limitations = limitations;
        Ok(scheduler)
    }

    fn configured_cost(config: &PolicyConfig) -> CostModel {
        let mut cost = CostModel::new(config.cost_alpha);
        cost.configure(
            config.cost_alpha,
            config.outlier_multiplier,
            config.cost_ttl,
        );
        cost
    }

    #[must_use]
    pub const fn config(&self) -> &PolicyConfig {
        &self.config
    }

    #[must_use]
    pub const fn cost_model(&self) -> &CostModel {
        &self.cost
    }

    #[must_use]
    pub const fn capacity(&self) -> CpuCapacity {
        self.capacity
    }

    #[must_use]
    pub const fn mode(&self) -> PolicyMode {
        self.controller.mode()
    }

    #[must_use]
    pub fn pending_mode(&self) -> Option<PolicyMode> {
        self.pending_config.map(|config| config.mode)
    }

    #[must_use]
    pub const fn health(&self) -> Health {
        self.controller.health()
    }

    #[must_use]
    pub const fn budget_fraction(&self) -> Fraction {
        self.controller.fraction()
    }

    #[must_use]
    pub const fn worker_quota(&self) -> usize {
        self.controller.worker_quota()
    }

    /// Stages an operator configuration. It is applied on the next decision boundary.
    pub fn set_config(&mut self, config: PolicyConfig) -> Result<(), crate::types::ConfigError> {
        config.validate()?;
        self.pending_config = Some(config);
        Ok(())
    }

    /// Stages a policy-mode change through the same boundary as any other config change.
    pub fn set_mode(&mut self, mode: PolicyMode) -> Result<(), crate::types::ConfigError> {
        let source = self.pending_config.unwrap_or(self.config);
        self.set_config(PolicyConfig { mode, ..source })
    }

    /// Stages a new owner-frame period without replacing the active policy or quotas.
    pub fn set_decision_interval(
        &mut self,
        decision_interval: Duration,
    ) -> Result<(), crate::types::ConfigError> {
        let source = self.pending_config.unwrap_or(self.config);
        self.set_config(PolicyConfig {
            decision_interval,
            ..source
        })
    }

    /// Publishes a host-coordinator budget. It is applied on the next decision boundary, never
    /// while a task is running. `None` removes the override.
    pub fn set_external_budget(&mut self, budget: Option<ExternalCpuBudget>) {
        self.pending_external = match budget {
            Some(budget) => PendingExternal::Set(budget),
            None => PendingExternal::Remove,
        };
    }

    /// Stages a refreshed capacity estimate from agent 01. No I/O happens in `schedule`.
    pub fn set_capacity(&mut self, capacity: CpuCapacity) {
        self.pending_capacity = Some(capacity);
    }

    /// Re-reads platform capacity and stages it for the next decision boundary.
    pub fn refresh_capacity(&mut self) {
        self.pending_capacity = Some(CpuCapacity::detect());
    }

    /// Produces an ordered admission plan. No task is started here.
    pub fn schedule(&mut self, input: SchedulerInput<'_>) -> Decision {
        self.schedule_with_spent_budget(input, 0)
    }

    /// The owner may call this for several drained phases in one CPU window. Charge the
    /// measured CPU cost (or a conservative wall-time bound) spent by earlier phases.
    pub fn schedule_with_spent_budget(
        &mut self,
        input: SchedulerInput<'_>,
        spent_ns: u64,
    ) -> Decision {
        let mut diagnostics = Vec::new();
        let regressed = self
            .last_schedule
            .is_some_and(|last| input.now.get() < last.get());
        if regressed {
            diagnostics.push(Diagnostic::ClockRegression {
                from: self.last_schedule.unwrap_or(input.now),
                to: input.now,
            });
            self.last_schedule = Some(input.now);
            return self.empty_decision(&input, diagnostics, DeferReason::ClockRegression);
        }
        self.last_schedule = Some(input.now);

        let decision_due = self
            .last_decision
            .is_none_or(|last| input.now.elapsed_since(last) >= self.config.decision_interval);
        if decision_due {
            self.apply_pending_capacity(&mut diagnostics);
            self.apply_pending_external(&mut diagnostics, input.now);
            self.check_external_lease(input.now, &mut diagnostics);
            self.apply_pending_config();
            self.emit_mode_change(&mut diagnostics, input.now);
            self.emit_capability_limitations(&mut diagnostics);
            diagnostics.extend(self.cost.expire(input.now));
        }

        // Completions feed the cost model even when the controller is between decision windows.
        // Only ids admitted by this engine are trusted; duplicates inside one window are ignored.
        // The buffers are cleared, not reallocated, on every decision window.
        let mut accepted = std::mem::take(&mut self.completion_scratch);
        accepted.clear();
        let mut seen_completions = std::mem::take(&mut self.completion_ids);
        seen_completions.clear();
        for completion in input.completions {
            if !seen_completions.insert(completion.id) {
                diagnostics.push(Diagnostic::UnknownCompletion { id: completion.id });
                continue;
            }
            if self.consume_completion(completion.id) {
                if let Some(diagnostic) = self.cost.observe(completion, input.now) {
                    diagnostics.push(diagnostic);
                }
                accepted.push(*completion);
            } else {
                diagnostics.push(Diagnostic::UnknownCompletion { id: completion.id });
            }
        }

        let effective = self.effective_capacity();
        let (raw_pressure, source, source_diagnostic) =
            self.measure_pressure(&input, &accepted, effective);
        self.completion_scratch = accepted;
        self.completion_ids = seen_completions;
        if decision_due {
            self.overload_subsystem = source;
            if let Some(diagnostic) = source_diagnostic {
                diagnostics.push(diagnostic);
            }
            let ctx = ControlContext {
                now: input.now,
                pressure: raw_pressure,
                source,
                queue_len: input.queue.len(),
                has_activity: !input.completions.is_empty(),
                lock_wait: input.lock_wait,
                capacity: effective,
                external: self.external,
                config: &self.config,
            };
            diagnostics.extend(self.controller.step(&ctx));
            self.last_decision = Some(input.now);
        }

        self.build_decision(&input, diagnostics, effective, raw_pressure, spent_ns)
    }

    fn empty_decision(
        &self,
        input: &SchedulerInput<'_>,
        diagnostics: Vec<Diagnostic>,
        reason: DeferReason,
    ) -> Decision {
        let deferrals = input
            .queue
            .iter()
            .map(|request| Deferral {
                id: request.id,
                subsystem: request.subsystem,
                reason,
            })
            .collect();
        let (diagnostics, suppressed) = cap_diagnostics(diagnostics);
        Decision {
            at: input.now,
            admissions: Vec::new(),
            deferrals,
            diagnostics,
            budget_ns: 0,
            budget_fraction: self.controller.fraction(),
            worker_quota: self.controller.worker_quota(),
            mode: self.controller.mode(),
            health: self.controller.health(),
            raw_pressure: Fraction::ZERO,
            pressure: self.controller.smoothed_pressure(),
            overload_subsystem: self.overload_subsystem,
            queue_limit_exceeded: input.queue.len() > self.config.max_queue_depth,
            mandatory_deferred: input.queue.iter().filter(|r| r.mandatory).count(),
            suppressed_diagnostics: suppressed,
            available_core_micros: self.capacity.core_micros,
            allocated_core_micros: 0,
            workers_total: input.workers.total,
            workers_busy: input.workers.busy,
            scheduling_delay_micros: max_wait(input.queue, input.now),
            deadline_misses: input.deadline_misses,
            lock_wait_micros: micros(input.lock_wait),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn build_decision(
        &mut self,
        input: &SchedulerInput<'_>,
        mut diagnostics: Vec<Diagnostic>,
        effective: EffectiveCapacity,
        raw_pressure: Fraction,
        spent_ns: u64,
    ) -> Decision {
        let fraction = self.controller.fraction();
        let budget_ns = fraction
            .mul_u64(effective.budget_ns)
            .saturating_sub(spent_ns);
        let allocated = fraction
            .mul_u64(effective.core_micros as u64)
            .min(u32::MAX as u64) as u32;
        let queue_limit_exceeded = input.queue.len() > self.config.max_queue_depth;
        let committed: HashSet<TaskId> = input.committed.iter().copied().collect();
        let mut slots = if input.workers.busy > input.workers.total {
            diagnostics.push(Diagnostic::InvalidWorkerCount {
                total: input.workers.total,
                busy: input.workers.busy,
            });
            0
        } else {
            input
                .workers
                .total
                .min(self.controller.worker_quota())
                .saturating_sub(input.workers.busy)
        };

        let mut candidates = Vec::with_capacity(input.queue.len());
        let mut by_id = HashMap::with_capacity(input.queue.len());
        let mut duplicates = vec![false; input.queue.len()];
        for (position, request) in input.queue.iter().enumerate() {
            if by_id.insert(request.id, position).is_some() {
                duplicates[position] = true;
                diagnostics.push(Diagnostic::DuplicateTask { id: request.id });
            }
        }
        for (position, request) in input.queue.iter().enumerate() {
            let (rank, wait_ns, reference_ns) = self.effective_priority(request, input.now);
            let rank = if request.mandatory {
                rank.min(MANDATORY_FLOOR)
            } else {
                rank.max(OPTIONAL_FLOOR)
            };
            if deadline_at_risk(request, reference_ns, input.now) {
                diagnostics.push(Diagnostic::DeadlineAtRisk {
                    id: request.id,
                    subsystem: request.subsystem,
                    remaining_micros: request
                        .deadline
                        .map_or(0, |deadline| micros(deadline.slack(input.now))),
                });
            }
            candidates.push(AdmissionCandidate {
                request,
                rank,
                wait_ns,
                reference_ns,
                position,
                duplicate: duplicates[position],
                cycle: false,
            });
        }

        // Priority inheritance: a high-priority task can never be admitted before a lower-
        // priority dependency in the same window. Committed dependencies are already satisfied.
        self.apply_inheritance(&mut candidates, &by_id);
        candidates.sort_by_key(candidate_key);

        let mut class_budget = [0u64; 4];
        for (index, &reserve) in self.config.priority_reserve.iter().enumerate() {
            class_budget[index] = reserve.mul_u64(budget_ns);
        }
        let mut state = AdmissionState::new(input.queue.len(), self.config.max_queue_depth);
        state.mandatory_remaining = candidates
            .iter()
            .filter(|candidate| candidate.request.mandatory && !candidate.duplicate)
            .count();
        let subsystem_cap = self.config.max_share_per_subsystem.mul_u64(budget_ns);
        let mut mandatory_deferred = 0usize;

        for candidate in &candidates {
            let request = candidate.request;
            let reason = if candidate.duplicate {
                Some(DeferReason::DuplicateTaskId)
            } else if effective.suspended {
                Some(DeferReason::Suspended)
            } else if candidate.cycle {
                Some(DeferReason::DependencyCycle)
            } else if !dependencies_ready(request, &committed, &state.admitted) {
                Some(DeferReason::DependencyUnavailable)
            } else if request
                .conflict_key
                .is_some_and(|key| state.admitted_keys.contains(&key))
            {
                Some(DeferReason::ConflictKey)
            } else if slots == 0 {
                Some(DeferReason::WorkerLimit)
            } else if !request.mandatory
                && state.mandatory_remaining > 0
                && slots <= state.mandatory_remaining
            {
                // Reserve worker slots for mandatory work before optional work can consume them.
                Some(DeferReason::WorkerLimit)
            } else if queue_limit_exceeded && candidate.position >= self.config.max_queue_depth {
                Some(DeferReason::QueueOverflow)
            } else if !request.mandatory && self.controller.health() == Health::Emergency {
                Some(DeferReason::Emergency)
            } else if !request.mandatory
                && self.controller.health() == Health::Degraded
                && request.priority == Priority::Background
            {
                Some(DeferReason::Degraded)
            } else {
                self.admit_candidate(
                    candidate,
                    &mut slots,
                    &mut state,
                    budget_ns,
                    class_budget,
                    subsystem_cap,
                    &mut diagnostics,
                )
            };

            if let Some(reason) = reason {
                state.deferrals.push(Deferral {
                    id: request.id,
                    subsystem: request.subsystem,
                    reason,
                });
                if reason == DeferReason::DependencyCycle {
                    diagnostics.push(Diagnostic::DependencyCycle { id: request.id });
                }
                if request.mandatory {
                    mandatory_deferred += 1;
                    diagnostics.push(Diagnostic::MandatoryDeferred {
                        id: request.id,
                        subsystem: request.subsystem,
                        reason,
                    });
                }
            }
        }

        let mut admissions = state.admissions;
        for (index, admission) in admissions.iter_mut().enumerate() {
            admission.sequence = index + 1;
        }
        self.remember_admissions(&admissions, input.now);

        let (diagnostics, suppressed) = cap_diagnostics(diagnostics);
        Decision {
            at: input.now,
            admissions,
            deferrals: state.deferrals,
            diagnostics,
            budget_ns,
            budget_fraction: fraction,
            worker_quota: self.controller.worker_quota(),
            mode: self.controller.mode(),
            health: self.controller.health(),
            raw_pressure,
            pressure: self.controller.smoothed_pressure(),
            overload_subsystem: self.overload_subsystem,
            queue_limit_exceeded,
            mandatory_deferred,
            suppressed_diagnostics: suppressed,
            available_core_micros: self.capacity.core_micros,
            allocated_core_micros: allocated,
            workers_total: input.workers.total,
            workers_busy: input.workers.busy,
            scheduling_delay_micros: max_wait(input.queue, input.now),
            deadline_misses: input.deadline_misses,
            lock_wait_micros: micros(input.lock_wait),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn admit_candidate(
        &self,
        candidate: &AdmissionCandidate<'_>,
        slots: &mut usize,
        state: &mut AdmissionState,
        budget_ns: u64,
        class_budget: [u64; 4],
        subsystem_cap: u64,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Option<DeferReason> {
        let request = candidate.request;
        let subsystem = request.subsystem;
        let rank = candidate.rank_value();
        let spent = state.subsystem_spent.get(&subsystem).copied().unwrap_or(0);
        if spent >= subsystem_cap {
            return Some(DeferReason::SubsystemCap);
        }
        let estimated_ns = if let Some(cost) = self.cost.known_ns(request.kind) {
            cost
        } else if request.mandatory {
            // Cold start: reserve the decision-interval estimate, capped at one window, and
            // report the overrun explicitly instead of silently treating the task as free.
            candidate.reference_ns.min(budget_ns)
        } else {
            if state.probes >= self.config.max_unknown_probes {
                return Some(DeferReason::UnknownCostProbeLimit);
            }
            state.probes += 1;
            diagnostics.push(Diagnostic::UnknownCostProbe {
                id: request.id,
                kind: request.kind,
            });
            0
        };

        let starving = candidate.wait_ns
            >= candidate
                .reference_ns
                .saturating_mul(AGING_COST_MULTIPLIER.saturating_mul(2))
            && self.controller.health() != Health::Emergency
            && state.starvation_admissions < MAX_STARVATION_ADMISSIONS;
        let class_remaining = class_budget[rank].saturating_sub(state.class_spent[rank]);
        let total_remaining = budget_ns.saturating_sub(state.total_spent);
        if !request.mandatory
            && estimated_ns > 0
            && (class_remaining < estimated_ns || total_remaining < estimated_ns)
            && !starving
        {
            return Some(DeferReason::BudgetExhausted);
        }
        if request.mandatory && estimated_ns > total_remaining {
            diagnostics.push(Diagnostic::MandatoryOverrun {
                id: request.id,
                subsystem,
                estimated_ns: estimated_ns.saturating_sub(total_remaining),
            });
        }
        if starving && estimated_ns > 0 {
            state.starvation_admissions += 1;
            diagnostics.push(Diagnostic::StarvationGuard {
                id: request.id,
                subsystem,
                wait_micros: candidate.wait_ns / 1_000,
            });
        }

        *slots = slots.saturating_sub(1);
        state.total_spent = state.total_spent.saturating_add(estimated_ns);
        state.class_spent[rank] = state.class_spent[rank].saturating_add(estimated_ns);
        state
            .subsystem_spent
            .insert(subsystem, spent.saturating_add(estimated_ns));
        state.admitted.insert(request.id, request.epoch);
        if let Some(key) = request.conflict_key {
            state.admitted_keys.insert(key);
        }
        if request.mandatory {
            state.mandatory_remaining = state.mandatory_remaining.saturating_sub(1);
        }
        state.admissions.push(Admission {
            request: request.clone(),
            effective_priority: candidate.rank,
            estimated_ns,
            sequence: 0,
        });
        None
    }

    fn effective_capacity(&self) -> EffectiveCapacity {
        self.capacity
            .effective(self.external, self.config.decision_interval)
    }

    fn apply_pending_capacity(&mut self, diagnostics: &mut Vec<Diagnostic>) {
        let Some(capacity) = self.pending_capacity.take() else {
            return;
        };
        if capacity == self.capacity {
            return;
        }
        diagnostics.push(Diagnostic::CapacityChanged {
            from_core_micros: self.capacity.core_micros,
            to_core_micros: capacity.core_micros,
        });
        self.capacity = capacity;
    }

    fn apply_pending_external(&mut self, diagnostics: &mut Vec<Diagnostic>, now: Timestamp) {
        let pending = std::mem::replace(&mut self.pending_external, PendingExternal::Unchanged);
        match pending {
            PendingExternal::Unchanged => {}
            PendingExternal::Set(budget) => {
                if self
                    .external_revision
                    .is_some_and(|revision| budget.revision <= revision)
                {
                    return;
                }
                self.external_revision = Some(budget.revision);
                self.external = Some(budget);
                self.last_external_update = Some(now);
                self.external_stale_reported = false;
                diagnostics.push(Diagnostic::ExternalBudget {
                    revision: budget.revision,
                    fraction: budget.fraction,
                });
            }
            PendingExternal::Remove => {
                if self.external.is_some() {
                    let revision = self.external_revision.unwrap_or(0).saturating_add(1);
                    self.external_revision = Some(revision);
                    self.external = None;
                    self.last_external_update = None;
                    self.external_stale_reported = false;
                    diagnostics.push(Diagnostic::ExternalBudgetRemoved { revision });
                }
            }
        }
    }

    /// A missing coordinator heartbeat is reported once. The last known budget stays in force:
    /// silently dropping it could oversubscribe a shared host.
    fn check_external_lease(&mut self, now: Timestamp, diagnostics: &mut Vec<Diagnostic>) {
        if self.external_stale_reported || self.last_external_update.is_none() {
            return;
        }
        let Some(budget) = self.external else {
            return;
        };
        let Some(lease) = budget.lease else {
            return;
        };
        let age = now.elapsed_since(self.last_external_update.unwrap_or(now));
        if age >= lease {
            self.external_stale_reported = true;
            diagnostics.push(Diagnostic::ExternalBudgetStale {
                revision: budget.revision,
                age_micros: micros(age),
            });
        }
    }

    fn apply_pending_config(&mut self) {
        let Some(config) = self.pending_config.take() else {
            return;
        };
        if config.mode != self.config.mode {
            self.pending_mode_change = Some((self.config.mode, config.mode));
        }
        self.config = config;
        // Keep learned costs across operator changes; only the control parameters are replaced.
        self.cost.configure(
            config.cost_alpha,
            config.outlier_multiplier,
            config.cost_ttl,
        );
    }

    fn emit_mode_change(&mut self, diagnostics: &mut Vec<Diagnostic>, now: Timestamp) {
        if let Some((from, to)) = self.pending_mode_change.take() {
            let effective = self.effective_capacity();
            self.controller.set_mode(
                to,
                self.capacity,
                effective,
                self.external,
                now,
                &self.config,
            );
            diagnostics.push(Diagnostic::ModeChanged { from, to });
        }
    }

    fn emit_capability_limitations(&mut self, diagnostics: &mut Vec<Diagnostic>) {
        if self.limitations_emitted {
            return;
        }
        self.limitations_emitted = true;
        for &reason in &self.capacity_limitations {
            diagnostics.push(Diagnostic::CapacityLimited { reason });
        }
    }

    fn consume_completion(&mut self, id: TaskId) -> bool {
        self.inflight_ids.remove(&id)
    }

    fn remember_admissions(&mut self, admissions: &[Admission], now: Timestamp) {
        let limit = self
            .config
            .max_queue_depth
            .saturating_mul(2)
            .clamp(1, MAX_INFLIGHT_IDS);
        for admission in admissions {
            let id = admission.request.id;
            if !self.inflight_ids.insert(id) {
                continue;
            }
            self.inflight_order.push_back((id, now));
        }
        while self.inflight_order.len() > limit {
            if let Some((id, _)) = self.inflight_order.pop_front() {
                self.inflight_ids.remove(&id);
            }
        }
    }

    fn effective_priority(&self, request: &TaskRequest, now: Timestamp) -> (Priority, u64, u64) {
        let wait_ns = micros(request.wait(now)).saturating_mul(1_000);
        let reference_ns = self.reference_cost_ns(request);
        let mut rank = request.priority.rank();
        let mut aged = 0u8;
        while aged < MAX_AGING_STEPS
            && rank > Priority::Critical.rank()
            && wait_ns
                >= reference_ns
                    .saturating_mul(AGING_COST_MULTIPLIER)
                    .saturating_mul(u64::from(aged) + 1)
        {
            rank -= 1;
            aged += 1;
        }
        if let Some(deadline) = request.deadline {
            let slack_ns = micros(deadline.slack(now)).saturating_mul(1_000);
            if slack_ns <= reference_ns.saturating_mul(DEADLINE_RISK_MULTIPLIER) {
                if deadline.is_hard() && request.mandatory {
                    rank = Priority::Critical.rank();
                } else {
                    rank = rank.saturating_sub(1);
                }
            }
        }
        (
            Priority::from_rank(rank).unwrap_or(Priority::Background),
            wait_ns,
            reference_ns,
        )
    }

    fn reference_cost_ns(&self, request: &TaskRequest) -> u64 {
        self.cost.known_ns(request.kind).unwrap_or_else(|| {
            micros(self.config.decision_interval)
                .saturating_mul(1_000)
                .max(1)
        })
    }

    /// Most windows contain no in-queue dependencies. Skip the recursive walk and its scratch
    /// tables in that case; the inherited rank is the candidate's own rank and no cycle exists.
    fn apply_inheritance(
        &self,
        candidates: &mut [AdmissionCandidate<'_>],
        by_id: &HashMap<TaskId, usize>,
    ) {
        if candidates
            .iter()
            .any(|candidate| !candidate.request.depends_on.is_empty())
        {
            self.apply_inheritance_walk(candidates, by_id);
        }
    }

    fn apply_inheritance_walk(
        &self,
        candidates: &mut [AdmissionCandidate<'_>],
        by_id: &HashMap<TaskId, usize>,
    ) {
        let mut visiting = HashSet::new();
        let mut memo = HashMap::new();
        let inherited: Vec<(Priority, bool)> = (0..candidates.len())
            .map(|index| self.inherited_rank(index, candidates, by_id, &mut visiting, &mut memo))
            .collect();
        for (candidate, &(rank, cycle)) in candidates.iter_mut().zip(inherited.iter()) {
            // A dependent must never be more urgent than its dependency. Lower rank runs first,
            // so inheritance takes the numerically larger (less urgent) rank.
            candidate.rank = candidate.rank.max(rank);
            candidate.cycle = candidate.cycle || cycle;
        }
    }

    fn inherited_rank(
        &self,
        index: usize,
        candidates: &[AdmissionCandidate<'_>],
        by_id: &HashMap<TaskId, usize>,
        visiting: &mut HashSet<TaskId>,
        memo: &mut HashMap<TaskId, (Priority, bool)>,
    ) -> (Priority, bool) {
        let request = candidates[index].request;
        if let Some(cached) = memo.get(&request.id) {
            return *cached;
        }
        if !visiting.insert(request.id) {
            return (request.priority, true);
        }
        let mut rank = candidates[index].rank;
        let mut cycle = false;
        for dependency in &request.depends_on {
            if !dependency_in_queue(dependency, request, by_id, candidates) {
                continue;
            }
            if let Some(&dep_index) = by_id.get(dependency) {
                let (dep_rank, dep_cycle) =
                    self.inherited_rank(dep_index, candidates, by_id, visiting, memo);
                rank = rank.max(dep_rank);
                cycle = cycle || dep_cycle;
            }
        }
        visiting.remove(&request.id);
        let result = (rank, cycle);
        memo.insert(request.id, result);
        result
    }

    fn measure_pressure(
        &self,
        input: &SchedulerInput<'_>,
        completions: &[crate::types::Completion],
        effective: EffectiveCapacity,
    ) -> (Fraction, Option<SubsystemId>, Option<Diagnostic>) {
        let window_ns = effective.budget_ns.max(1);
        let tick_ns = micros(input.tick_duration).saturating_mul(1_000);
        let tick_pressure = Fraction::from_ratio(tick_ns, window_ns);
        let miss_pressure = Fraction::from_ratio(
            input.deadline_misses.min(PRESSURE_MISS_CAP as u32) as u64,
            PRESSURE_MISS_CAP,
        );
        let mut wait_pressure = Fraction::ZERO;
        let mut sources: BTreeMap<SubsystemId, (u64, u64, u64)> = BTreeMap::new();

        for completion in completions {
            let cpu_ns = completion
                .cpu_duration
                .map_or_else(
                    || micros(completion.duration).saturating_mul(1_000),
                    |duration| micros(duration).saturating_mul(1_000),
                )
                .max(1);
            let wait_ns = micros(completion.wait).saturating_mul(1_000);
            let measured = self.cost.known_ns(completion.kind).unwrap_or(cpu_ns);
            let overrun_ns = cpu_ns.saturating_sub(measured);
            let entry = sources.entry(completion.subsystem).or_default();
            entry.0 = entry.0.saturating_add(overrun_ns);
            entry.1 = entry.1.saturating_add(wait_ns);
            entry.2 = entry.2.saturating_add(1);
            let wait_horizon = cpu_ns.saturating_mul(PRESSURE_WAIT_HORIZON_MULTIPLIER);
            wait_pressure = wait_pressure.max(Fraction::from_ratio(wait_ns, wait_horizon));
        }

        for request in input.queue {
            let wait_ns = micros(request.wait(input.now)).saturating_mul(1_000);
            let cost_ns = self.reference_cost_ns(request);
            let entry = sources.entry(request.subsystem).or_default();
            entry.1 = entry.1.saturating_add(wait_ns);
            if wait_ns > 0 {
                let wait_horizon = cost_ns.saturating_mul(PRESSURE_WAIT_HORIZON_MULTIPLIER);
                wait_pressure = wait_pressure.max(Fraction::from_ratio(wait_ns, wait_horizon));
            }
        }

        let queue_pressure =
            Fraction::from_ratio(input.queue.len() as u64, self.config.max_queue_depth as u64);
        let pressure = tick_pressure
            .max(miss_pressure)
            .max(wait_pressure)
            .max(queue_pressure);

        let mut overload = None;
        let mut best_score = 0u64;
        for (&subsystem, &(overrun_ns, wait_ns, samples)) in &sources {
            let score = overrun_ns.saturating_add(wait_ns / samples.max(1));
            if score > best_score {
                best_score = score;
                overload = Some((subsystem, overrun_ns, wait_ns));
            }
        }
        let source = overload.map(|(subsystem, _, _)| subsystem);
        let diagnostic = if pressure >= self.config.enter_pressure {
            overload.map(
                |(subsystem, overrun_ns, wait_ns)| Diagnostic::OverloadSource {
                    subsystem,
                    overrun_ns,
                    wait_ns,
                },
            )
        } else {
            None
        };
        (pressure, source, diagnostic)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingExternal {
    Unchanged,
    Set(ExternalCpuBudget),
    Remove,
}

struct AdmissionState {
    mandatory_remaining: usize,
    total_spent: u64,
    class_spent: [u64; 4],
    subsystem_spent: BTreeMap<SubsystemId, u64>,
    probes: usize,
    starvation_admissions: usize,
    admitted: HashMap<TaskId, u64>,
    admitted_keys: HashSet<u64>,
    admissions: Vec<Admission>,
    deferrals: Vec<Deferral>,
}

impl AdmissionState {
    fn new(queue_len: usize, queue_limit: usize) -> Self {
        Self {
            mandatory_remaining: 0,
            total_spent: 0,
            class_spent: [0; 4],
            subsystem_spent: BTreeMap::new(),
            probes: 0,
            starvation_admissions: 0,
            admitted: HashMap::with_capacity(queue_len),
            admitted_keys: HashSet::new(),
            admissions: Vec::with_capacity(queue_len),
            deferrals: Vec::with_capacity(queue_len.min(queue_limit)),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct AdmissionCandidate<'a> {
    request: &'a TaskRequest,
    rank: Priority,
    wait_ns: u64,
    reference_ns: u64,
    position: usize,
    duplicate: bool,
    cycle: bool,
}

impl AdmissionCandidate<'_> {
    fn rank_value(self) -> usize {
        self.rank.rank().min(3)
    }
}

fn candidate_key(
    candidate: &AdmissionCandidate<'_>,
) -> (usize, u64, usize, usize, usize, u16, u16, u64, usize) {
    (
        candidate.rank_value(),
        candidate
            .request
            .deadline
            .map(|d| d.at.get())
            .unwrap_or(u64::MAX),
        // A task with queued dependencies never preempts one of its dependencies at equal rank.
        usize::from(!candidate.request.depends_on.is_empty()),
        candidate.request.priority.rank(),
        usize::from(!candidate.request.mandatory),
        candidate.request.subsystem.get(),
        candidate.request.kind.get(),
        candidate.request.id.get(),
        candidate.position,
    )
}

/// A dependency can only be ordered if it is queued in the same owner epoch. A missing or
/// stale-epoch dependency is diagnosed as unavailable, never silently treated as satisfied.
fn dependency_in_queue(
    dependency: &TaskId,
    request: &TaskRequest,
    by_id: &HashMap<TaskId, usize>,
    candidates: &[AdmissionCandidate<'_>],
) -> bool {
    by_id.get(dependency).is_some_and(|&index| {
        candidates
            .get(index)
            .is_some_and(|candidate| candidate.request.epoch == request.epoch)
    })
}

fn dependencies_ready(
    request: &TaskRequest,
    committed: &HashSet<TaskId>,
    admitted: &HashMap<TaskId, u64>,
) -> bool {
    request.depends_on.iter().all(|dependency| {
        committed.contains(dependency) || admitted.get(dependency) == Some(&request.epoch)
    })
}

fn deadline_at_risk(request: &TaskRequest, reference_ns: u64, now: Timestamp) -> bool {
    request.deadline.is_some_and(|deadline| {
        micros(deadline.slack(now)).saturating_mul(1_000)
            <= reference_ns.saturating_mul(DEADLINE_RISK_MULTIPLIER)
    })
}

fn max_wait(queue: &[TaskRequest], now: Timestamp) -> u64 {
    queue
        .iter()
        .fold(0u64, |max, request| max.max(micros(request.wait(now))))
}

fn cap_diagnostics(diagnostics: Vec<Diagnostic>) -> (Vec<Diagnostic>, usize) {
    let suppressed = diagnostics.len().saturating_sub(MAX_DIAGNOSTICS);
    let mut kept = diagnostics;
    kept.truncate(MAX_DIAGNOSTICS);
    (kept, suppressed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::TaskKind;

    #[test]
    fn dependency_free_inheritance_matches_the_full_walk() {
        let now = Timestamp::from_micros(1_000);
        let engine =
            AdaptiveScheduler::new(CpuCapacity::new(2, 2_000_000), PolicyConfig::default(), now)
                .expect("default config validates");
        let subsystem = SubsystemId::new(1);
        let first = TaskRequest::new(
            TaskId::new(1),
            subsystem,
            TaskKind::new(10),
            Priority::Critical,
            true,
            None,
            now,
        );
        let second = TaskRequest::new(
            TaskId::new(2),
            subsystem,
            TaskKind::new(11),
            Priority::Normal,
            false,
            None,
            now,
        );
        let by_id = HashMap::from([(first.id, 0), (second.id, 1)]);
        let candidates = vec![
            AdmissionCandidate {
                request: &first,
                rank: Priority::Critical,
                wait_ns: 0,
                reference_ns: 1_000_000,
                position: 0,
                duplicate: false,
                cycle: false,
            },
            AdmissionCandidate {
                request: &second,
                rank: Priority::Normal,
                wait_ns: 0,
                reference_ns: 1_000_000,
                position: 1,
                duplicate: false,
                cycle: false,
            },
        ];

        let mut fast = candidates.clone();
        let mut full = candidates;
        engine.apply_inheritance(&mut fast, &by_id);
        engine.apply_inheritance_walk(&mut full, &by_id);

        for (actual, expected) in fast.iter().zip(full.iter()) {
            assert_eq!(actual.rank, expected.rank);
            assert_eq!(actual.cycle, expected.cycle);
            assert_eq!(actual.position, expected.position);
        }
        assert!(fast.iter().all(|candidate| !candidate.cycle));
    }
}
