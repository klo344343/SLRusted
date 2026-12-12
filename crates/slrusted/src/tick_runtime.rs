//! Owner-thread scheduling of scoped, disjoint preparations.

use std::{
    cell::{Cell, RefCell},
    time::{Duration, Instant},
};

use sl_config::{RuntimeMode, RuntimeSettings};
use sl_dependencies::{
    AccessMode, DependencyGraph, ExecutionContext, OwnerScope, OwnerToken, ResourceAccess,
    ResourceDecl, ResourceId, SystemDecl, SystemId,
};
use sl_game::fpc::{PositionPacket, SyncData};
use sl_game::resources::ResourceGroup;
use sl_game::session::{
    HitboxMotionJob, LineOfSightBatch, MotorPreparationGate, MotorSolveJob, PhysicsQueryPhase,
};
use sl_multirate::{ClockDomain, Due, DueReason, Schedule, Timeline, Timestamp as TimelineTime};
use sl_net::world::{EntityStateExecutor, PackedStateJob, SequentialEntityStateExecutor};
use sl_physics::dynamics::{ComputePhase, PhysicsExecutor, PhysicsMode};
use sl_physics::query_batch::{
    Batch, IndexedQuery, IndexedResult, QueryBatch, QueryBatchError, QueryExecutor, QueryView,
    SequentialExecutor,
};
use sl_scheduler::{
    AdaptiveScheduler, Completion, Decision, DeferReason, Fraction, PolicyConfig, PolicyMode,
    Priority, SchedulerInput, SubsystemId, TaskId, TaskKind, TaskRequest, Timestamp,
    WorkerSnapshot,
};
use sl_worker_pool::{GroupId, Runtime, RuntimeConfig, SubmitError, TaskSpec};

const NETWORK: ResourceId = ResourceId::new(ResourceGroup::Network.id());
const PHYSICS: ResourceId = ResourceId::new(ResourceGroup::Physics.id());
const EFFECTS: ResourceId = ResourceId::new(ResourceGroup::Effect.id());
const PLAYERS: ResourceId = ResourceId::new(ResourceGroup::Player.id());
const SCP: ResourceId = ResourceId::new(ResourceGroup::Scp.id());
const INVENTORY: ResourceId = ResourceId::new(ResourceGroup::Inventory.id());
const EMIT: SystemId = SystemId::new(2);
const APPLY_LOS: SystemId = SystemId::new(4);
const PLUGIN_COMMAND: SystemId = SystemId::new(5);
const EMIT_POSITIONS: SystemId = SystemId::new(7);
const APPLY_HITBOXES: SystemId = SystemId::new(9);
const APPLY_EXPLOSION: SystemId = SystemId::new(11);
const APPLY_CLEARANCE: SystemId = SystemId::new(13);
const APPLY_MOTORS: SystemId = SystemId::new(15);
const VISION_ZONE_SYSTEM: SystemId = SystemId::new(16);
const VISION_LINE_SYSTEM: SystemId = SystemId::new(17);
const QUEUE_BYTES: usize = 16 * 1024 * 1024;
const ROUND4_EXPERIMENT: bool = cfg!(any(test, feature = "round4-runtime-experiment"));
const CLEARANCE_ACCESSES: [ResourceAccess; 2] =
    [ResourceAccess::read(PHYSICS), ResourceAccess::read(PLAYERS)];
const MOTOR_APPLY_ACCESSES: [ResourceAccess; 6] = [
    ResourceAccess::write(PHYSICS),
    ResourceAccess::write(PLAYERS),
    ResourceAccess::write(INVENTORY),
    ResourceAccess::write(EFFECTS),
    ResourceAccess::write(SCP),
    ResourceAccess::write(NETWORK),
];

pub(crate) const PREPARATION_COUNT: usize = 9;

/// Cumulative owner-side batch diagnostics; all durations are wall time, not CPU time.
#[derive(Clone, Debug, Default)]
pub(crate) struct TickRuntimeMetrics {
    pub pool: sl_worker_pool::RuntimeStats,
    /// Monotonic wall time since this tick runtime was constructed.
    pub elapsed_wall_ns: u64,
    /// The last scheduler decision, including individual deferral reasons.
    pub last_decision: Option<Decision>,
    /// Detected total capacity and the static owner/Rapier reservations, in millionths of a core.
    pub capacity_core_micros: u32,
    pub owner_reserved_core_micros: u32,
    pub rapier_reserved_core_micros: u32,
    pub worker_capacity_core_micros: u32,
    pub owner_assist_chunks: u64,
    pub owner_assist_ns: u64,
    /// Owner wall time between finishing submission/assistance and returning from the scope.
    pub owner_barrier_wait_ns: u64,
    pub owner_barriers: u64,
    pub fallback_small: u64,
    pub fallback_timeline: u64,
    pub fallback_admission: u64,
    pub fallback_compute_phase: u64,
    pub deferred_emergency: u64,
    pub deferred_budget: u64,
    pub deferred_other: u64,
    pub fallback_worker_control: u64,
    pub fallback_access: u64,
    pub fallback_submission: u64,
    pub fallback_queue_full: u64,
    pub fallback_bytes: u64,
    pub fallback_shutdown: u64,
    pub fallback_other_submission: u64,
    pub fallback_scope: u64,
    pub fallback_cost: u64,
    /// Events delivered by the Timeline, indexed by preparation kind (1 through 9).
    pub timeline_delivered: [u64; PREPARATION_COUNT],
    /// Motor-update eligibility by gate, before scheduler admission.
    pub motor_gates: [u64; 6],
    pub motor_candidates: u64,
    pub motor_eligible: u64,
    /// Tagged spatial queries prepared for the SCP-1853 visibility pass.
    pub vision_zone_queries: u64,
    pub vision_line_queries: u64,
    /// Visibility query results accepted by the batch or rejected by its validation.
    pub vision_zone_accepted: u64,
    pub vision_line_accepted: u64,
    pub vision_queries_rejected: u64,
}

impl TickRuntimeMetrics {
    fn record_deferral(&mut self, reason: DeferReason) {
        let counter = match reason {
            DeferReason::Emergency => &mut self.deferred_emergency,
            DeferReason::BudgetExhausted => &mut self.deferred_budget,
            _ => &mut self.deferred_other,
        };
        *counter = counter.saturating_add(1);
    }
}

/// Compares observations for the same preparation and input count. A periodic probe allows
/// recovery when contention or workload cost changes; the interval is not a cost threshold.
#[derive(Clone, Copy, Default)]
struct BatchCost {
    items: usize,
    workers: usize,
    serial_ns: u64,
    parallel_ns: u64,
    skipped: u32,
    last_observed: Option<Instant>,
}

impl BatchCost {
    fn prefer_sequential(&mut self, items: usize, workers: usize) -> bool {
        if self
            .last_observed
            .is_some_and(|last| last.elapsed() > sl_scheduler::cost::DEFAULT_COST_TTL)
        {
            *self = Self::default();
        }
        if self.items != items
            || self.workers != workers
            || self.parallel_ns == 0
            || self.serial_ns == 0
        {
            return false;
        }
        if self.serial_ns >= self.parallel_ns {
            return false;
        }
        self.skipped += 1;
        if self.skipped >= 32 {
            self.skipped = 0;
            return false;
        }
        true
    }

    fn observe_parallel(&mut self, items: usize, workers: usize, serial_ns: u64, parallel_ns: u64) {
        if self.items != items || self.workers != workers {
            *self = Self {
                items,
                workers,
                ..Self::default()
            };
        }
        self.serial_ns = average(self.serial_ns, serial_ns);
        self.parallel_ns = average(self.parallel_ns, parallel_ns);
        self.last_observed = Some(Instant::now());
    }

    fn observe_serial(&mut self, serial_ns: u64) {
        self.serial_ns = average(self.serial_ns, serial_ns);
        self.last_observed = Some(Instant::now());
    }
}

fn average(previous: u64, sample: u64) -> u64 {
    let sample = sample.max(1);
    if previous == 0 {
        sample
    } else {
        previous / 2 + sample / 2 + (previous % 2 + sample % 2) / 2
    }
}

fn duration_ns(duration: Duration) -> u64 {
    duration.as_nanos().min(u128::from(u64::MAX)) as u64
}

fn declared_accesses(
    graph: &DependencyGraph,
    system: SystemId,
    context: ExecutionContext,
    requested: &[ResourceAccess],
) -> bool {
    graph.system(system).is_some_and(|declaration| {
        declaration.context == context
            && requested.iter().all(|request| {
                declaration.accesses.iter().any(|access| {
                    access.resource == request.resource
                        && (access.mode == request.mode || access.mode == AccessMode::Write)
                })
            })
    })
}

/// Selects the process-wide Rapier executor and its fixed reservation from the same
/// physical-core estimate used for the Rust worker pool.
pub(crate) fn start_rapier(
    settings: RuntimeSettings,
    capacity: sl_scheduler::CpuCapacity,
) -> Result<(Option<PhysicsExecutor>, usize), Box<dyn std::error::Error>> {
    if settings.phase_aware_cpu {
        if !cfg!(feature = "phase-aware-cpu-experiment") {
            return Err(
                "runtime.phase_aware_cpu requires the phase-aware-cpu-experiment feature".into(),
            );
        }
        let capacity = capacity
            .after_reserving(1, 0)
            .ok_or("no shared compute slot after the owner reservation")?;
        let slots = (capacity.core_micros as usize / 1_000_000).min(capacity.logical_cpus);
        if slots == 0 {
            return Err("phase-aware CPU requires one full shared compute slot".into());
        }
        let requested = settings.rapier_workers.max(1);
        let workers = requested.min(slots);
        if workers < requested {
            crate::log(format!(
                "Rapier workers limited from {requested} to {workers} by shared compute capacity"
            ));
        }
        let mode = if workers == 1 {
            PhysicsMode::Sequential
        } else {
            PhysicsMode::with_workers(workers)?
        };
        let phase = std::sync::Arc::new(ComputePhase::default());
        return Ok((
            Some(PhysicsExecutor::new(mode)?.with_compute_phase(phase)),
            0,
        ));
    }
    if !PhysicsExecutor::parallel_compiled() {
        if settings.rapier_workers > 0 {
            return Err("runtime.rapier_workers requires the rapier-parallel feature".into());
        }
        return Ok((None, 0));
    }
    let cores = (capacity.core_micros as usize / 1_000_000).max(1);
    let maximum = cores.saturating_sub(2).max(1);
    let requested = settings.rapier_workers.max(1);
    if requested > maximum {
        return Err(format!(
            "Rapier worker request {requested} exceeds the detected limit {maximum}"
        )
        .into());
    }
    // The feature creates one stable Rapier thread in addition to its optional parallel pool.
    // When the common runtime is enabled, preserve two worker slots and the owner slot as well.
    let shared_maximum = if settings.mode == RuntimeMode::Sequential {
        maximum
    } else {
        cores.saturating_sub(4).max(1)
    };
    let workers = requested.min(shared_maximum);
    if workers != requested {
        crate::log(format!(
            "Rapier workers limited from {requested} to {workers} to preserve owner and preparation capacity"
        ));
    }
    let mode = if workers == 1 {
        PhysicsMode::Sequential
    } else {
        PhysicsMode::with_workers(workers)?
    };
    let reserved = workers + usize::from(workers > 1);
    Ok((Some(PhysicsExecutor::new(mode)?), reserved))
}

#[derive(Clone, Copy)]
struct Preparation {
    system: SystemId,
    clock: sl_multirate::SystemId,
    subsystem: SubsystemId,
    kind: TaskKind,
    resource: ResourceId,
    group: GroupId,
    speculative: bool,
}

impl Preparation {
    fn domain(self) -> ClockDomain {
        match self.system {
            system if system == PACK.system || system == POSITION_PACK.system => {
                ClockDomain::Network
            }
            system if system == HITBOXES.system || system == MOTOR_SWEEPS.system => {
                ClockDomain::Simulation
            }
            _ => ClockDomain::Wall,
        }
    }
}

const PACK: Preparation = Preparation {
    system: SystemId::new(1),
    clock: sl_multirate::SystemId::new(1),
    subsystem: SubsystemId::new(1),
    kind: TaskKind::new(1),
    resource: NETWORK,
    group: GroupId::REPLICATION,
    speculative: false,
};

const LOS: Preparation = Preparation {
    system: SystemId::new(3),
    clock: sl_multirate::SystemId::new(3),
    subsystem: SubsystemId::new(2),
    kind: TaskKind::new(2),
    resource: PHYSICS,
    group: GroupId::PHYSICS,
    speculative: false,
};

const POSITION_PACK: Preparation = Preparation {
    system: SystemId::new(6),
    clock: sl_multirate::SystemId::new(6),
    subsystem: PACK.subsystem,
    kind: TaskKind::new(3),
    resource: NETWORK,
    group: GroupId::REPLICATION,
    speculative: false,
};

const HITBOXES: Preparation = Preparation {
    system: SystemId::new(8),
    clock: sl_multirate::SystemId::new(8),
    subsystem: LOS.subsystem,
    kind: TaskKind::new(4),
    resource: PLAYERS,
    group: GroupId::PHYSICS,
    speculative: false,
};

const EXPLOSION: Preparation = Preparation {
    system: SystemId::new(10),
    clock: sl_multirate::SystemId::new(10),
    kind: TaskKind::new(5),
    ..LOS
};

const CLEARANCE: Preparation = Preparation {
    system: SystemId::new(12),
    clock: sl_multirate::SystemId::new(12),
    kind: TaskKind::new(6),
    ..LOS
};

const MOTOR_SWEEPS: Preparation = Preparation {
    system: SystemId::new(14),
    clock: sl_multirate::SystemId::new(14),
    kind: TaskKind::new(7),
    speculative: true,
    ..LOS
};

const VISION_ZONE: Preparation = Preparation {
    system: SystemId::new(16),
    clock: sl_multirate::SystemId::new(16),
    subsystem: SubsystemId::new(3),
    kind: TaskKind::new(8),
    resource: PHYSICS,
    group: GroupId::PHYSICS,
    speculative: false,
};

const VISION_LINE: Preparation = Preparation {
    system: SystemId::new(17),
    clock: sl_multirate::SystemId::new(17),
    subsystem: SubsystemId::new(3),
    kind: TaskKind::new(9),
    resource: PHYSICS,
    group: GroupId::PHYSICS,
    speculative: false,
};

pub(crate) struct TickRuntime {
    graph: DependencyGraph,
    timeline: Timeline,
    due: Vec<Due>,
    scheduler: AdaptiveScheduler,
    pool: Runtime,
    origin: Instant,
    network_time: TimelineTime,
    simulation_time: TimelineTime,
    target_rate: u32,
    target_period: Duration,
    previous_frame: Duration,
    cpu_window: u128,
    spent_ns: u64,
    next_task: u64,
    completions: Vec<Completion>,
    requests: Vec<TaskRequest>,
    settings: RuntimeSettings,
    last_decision: Option<Decision>,
    parallel_batches: u64,
    query_batches: [u64; 3],
    motor_batches: u64,
    vision_batches: u64,
    motor_prepared: u64,
    motor_accepted: u64,
    fallback_batches: u64,
    pack_wall: Duration,
    last_pack_bytes: usize,
    metrics: TickRuntimeMetrics,
    cost: [BatchCost; 9],
    experiment: bool,
    compute_phase: Option<std::sync::Arc<ComputePhase>>,
}

impl TickRuntime {
    pub(crate) fn start(
        settings: RuntimeSettings,
        tickrate: u32,
        rapier_reserved_cores: usize,
        detected: sl_scheduler::DetectedCapacity,
        plugin_accesses: impl FnOnce() -> Vec<ResourceAccess>,
    ) -> Result<Option<Self>, Box<dyn std::error::Error>> {
        let mode = match settings.mode {
            RuntimeMode::Sequential => return Ok(None),
            RuntimeMode::Fixed => PolicyMode::Fixed,
            RuntimeMode::Auto => PolicyMode::Auto,
            RuntimeMode::BoundedHybrid => PolicyMode::BoundedHybrid,
        };
        let target_period = Duration::from_secs_f64(1.0 / f64::from(tickrate));
        let mut policy = PolicyConfig {
            mode,
            decision_interval: target_period,
            ..PolicyConfig::default()
        };
        // Keep one slot for the owner and subtract Rapier's persistent reservation from the
        // same capacity before configuring the preparation scheduler.
        let Some(capacity) = detected.capacity.after_reserving(1, rapier_reserved_cores) else {
            return Ok(None);
        };
        let worker_micros = capacity.core_micros;
        if worker_micros < 2_000_000 {
            return Ok(None);
        }
        let logical = capacity.logical_cpus;
        let core_slots = capacity.core_micros as usize / 1_000_000;
        let workers = if settings.workers == 0 {
            core_slots.min(4)
        } else {
            settings.workers.min(capacity.logical_cpus)
        };
        let workers = workers.min(core_slots).min(logical);
        if workers < 2 {
            return Ok(None);
        }
        policy.auto_bounds.max_workers = workers;
        policy.hybrid_bounds.max_workers = policy.hybrid_bounds.max_workers.min(workers);
        #[cfg(feature = "adaptive-fixed-experiment")]
        if settings.mode == RuntimeMode::BoundedHybrid
            && std::env::var_os("SLRUSTED_ADAPTIVE_FIXED").as_deref()
                == Some(std::ffi::OsStr::new("1"))
        {
            // Hold the worker quota fixed while retaining Hybrid's adaptive budget and cost gates.
            constrain_adaptive_fixed(&mut policy, workers);
            crate::log(format!("experimental adaptive fixed quota: {workers}"));
        }
        policy.fixed.worker_quota = workers;
        policy.fixed.fraction = Fraction::ONE;
        let scheduler = AdaptiveScheduler::new(capacity, policy, Timestamp::default())?;
        for limitation in detected.limitations {
            crate::log(format!("worker runtime capacity: {limitation}"));
        }
        let pool = Runtime::new(
            RuntimeConfig::default()
                .with_workers(workers)
                .with_queue_capacity(workers)
                .with_queue_byte_budget(QUEUE_BYTES),
        )?;
        let resources = ResourceGroup::ALL
            .map(|group| ResourceDecl::new(ResourceId::new(group.id()), group.label()));
        let graph = DependencyGraph::build(
            &resources,
            &[
                SystemDecl::new(
                    PLUGIN_COMMAND,
                    "SLForge console command",
                    ExecutionContext::Owner,
                    plugin_accesses(),
                    vec![],
                ),
                SystemDecl::new(
                    PACK.system,
                    "pack entity state",
                    ExecutionContext::Worker,
                    vec![ResourceAccess::read(NETWORK)],
                    vec![PLUGIN_COMMAND],
                ),
                SystemDecl::new(
                    EMIT,
                    "publish entity state",
                    ExecutionContext::Owner,
                    vec![ResourceAccess::write(NETWORK)],
                    vec![PACK.system],
                ),
                SystemDecl::new(
                    LOS.system,
                    "query line of sight",
                    ExecutionContext::Worker,
                    vec![ResourceAccess::read(PHYSICS)],
                    vec![EMIT],
                ),
                SystemDecl::new(
                    APPLY_LOS,
                    "validate line of sight and update effects",
                    ExecutionContext::Owner,
                    vec![
                        ResourceAccess::read(PHYSICS),
                        ResourceAccess::read(PLAYERS),
                        ResourceAccess::write(SCP),
                        ResourceAccess::write(EFFECTS),
                        ResourceAccess::write(NETWORK),
                    ],
                    vec![LOS.system],
                ),
                SystemDecl::new(
                    EXPLOSION.system,
                    "trace explosion occlusion",
                    ExecutionContext::Worker,
                    vec![ResourceAccess::read(PHYSICS)],
                    vec![APPLY_LOS],
                ),
                SystemDecl::new(
                    APPLY_EXPLOSION,
                    "apply explosion impulses",
                    ExecutionContext::Owner,
                    vec![ResourceAccess::write(PHYSICS)],
                    vec![EXPLOSION.system],
                ),
                SystemDecl::new(
                    CLEARANCE.system,
                    "cast motor clearance probes",
                    ExecutionContext::Worker,
                    vec![ResourceAccess::read(PHYSICS)],
                    vec![APPLY_EXPLOSION],
                ),
                SystemDecl::new(
                    APPLY_CLEARANCE,
                    "validate motor clearance",
                    ExecutionContext::Owner,
                    CLEARANCE_ACCESSES.to_vec(),
                    vec![CLEARANCE.system],
                ),
                SystemDecl::new(
                    MOTOR_SWEEPS.system,
                    "solve speculative motor contacts",
                    ExecutionContext::Worker,
                    vec![ResourceAccess::read(PHYSICS)],
                    vec![APPLY_CLEARANCE],
                ),
                SystemDecl::new(
                    APPLY_MOTORS,
                    "validate and apply motor contacts",
                    ExecutionContext::Owner,
                    MOTOR_APPLY_ACCESSES.to_vec(),
                    vec![MOTOR_SWEEPS.system],
                ),
                SystemDecl::new(
                    HITBOXES.system,
                    "classify captured locomotion poses",
                    ExecutionContext::Worker,
                    vec![ResourceAccess::read(PLAYERS)],
                    vec![APPLY_MOTORS],
                ),
                SystemDecl::new(
                    APPLY_HITBOXES,
                    "apply locomotion classification",
                    ExecutionContext::Owner,
                    vec![ResourceAccess::write(PLAYERS)],
                    vec![HITBOXES.system],
                ),
                SystemDecl::new(
                    VISION_ZONE_SYSTEM,
                    "probe room zones for visibility",
                    ExecutionContext::Worker,
                    vec![ResourceAccess::read(PHYSICS)],
                    vec![APPLY_HITBOXES],
                ),
                SystemDecl::new(
                    VISION_LINE_SYSTEM,
                    "query visibility line of sight",
                    ExecutionContext::Worker,
                    vec![ResourceAccess::read(PHYSICS)],
                    vec![VISION_ZONE_SYSTEM],
                ),
                SystemDecl::new(
                    POSITION_PACK.system,
                    "encode player movement deltas",
                    ExecutionContext::Worker,
                    vec![ResourceAccess::read(NETWORK)],
                    vec![APPLY_HITBOXES],
                ),
                SystemDecl::new(
                    EMIT_POSITIONS,
                    "publish player movement deltas",
                    ExecutionContext::Owner,
                    vec![ResourceAccess::write(NETWORK)],
                    vec![POSITION_PACK.system],
                ),
            ],
        )?;
        let mut timeline = Timeline::new(TimelineTime::ZERO);
        for system in [
            PACK,
            LOS,
            EXPLOSION,
            CLEARANCE,
            MOTOR_SWEEPS,
            HITBOXES,
            POSITION_PACK,
            VISION_ZONE,
            VISION_LINE,
        ] {
            timeline.register(
                system.clock,
                Schedule::EventDriven {
                    domain: system.domain(),
                },
            )?;
        }
        Ok(Some(Self {
            graph,
            timeline,
            due: Vec::with_capacity(1),
            scheduler,
            pool,
            origin: Instant::now(),
            network_time: TimelineTime::ZERO,
            simulation_time: TimelineTime::ZERO,
            target_rate: tickrate,
            target_period,
            previous_frame: Duration::ZERO,
            cpu_window: 0,
            spent_ns: 0,
            next_task: 0,
            completions: Vec::with_capacity(workers),
            requests: Vec::with_capacity(workers),
            settings,
            last_decision: None,
            parallel_batches: 0,
            query_batches: [0; 3],
            motor_batches: 0,
            vision_batches: 0,
            motor_prepared: 0,
            motor_accepted: 0,
            fallback_batches: 0,
            pack_wall: Duration::ZERO,
            last_pack_bytes: 0,
            metrics: TickRuntimeMetrics {
                capacity_core_micros: detected.capacity.core_micros,
                owner_reserved_core_micros: 1_000_000,
                rapier_reserved_core_micros: u32::try_from(rapier_reserved_cores)
                    .unwrap_or(u32::MAX)
                    .saturating_mul(1_000_000),
                worker_capacity_core_micros: worker_micros,
                ..TickRuntimeMetrics::default()
            },
            compute_phase: None,
            cost: [BatchCost::default(); 9],
            experiment: ROUND4_EXPERIMENT,
        }))
    }

    pub(crate) fn allow_publish(&self, token: &OwnerToken) -> bool {
        self.settings.packing_max_bytes != 0
            && OwnerScope::begin(EMIT, &self.graph, token)
                .and_then(|mut scope| scope.write(NETWORK))
                .is_ok()
    }

    pub(crate) fn plugin_command_scope<'a>(
        &'a self,
        token: &'a OwnerToken,
    ) -> Result<OwnerScope<'a>, sl_dependencies::AccessViolation> {
        let mut scope = OwnerScope::begin(PLUGIN_COMMAND, &self.graph, token)?;
        if let Some(system) = self.graph.system(PLUGIN_COMMAND) {
            for access in &system.accesses {
                match access.mode {
                    AccessMode::Read => scope.read(access.resource)?,
                    AccessMode::Write => scope.write(access.resource)?,
                }
            }
        }
        Ok(scope)
    }

    pub(crate) fn query_executor(&mut self, token: &OwnerToken) -> Option<QueryWorker<'_>> {
        let required: &[(SystemId, &[ResourceAccess])] = &[
            (
                APPLY_LOS,
                &[
                    ResourceAccess::read(PHYSICS),
                    ResourceAccess::read(PLAYERS),
                    ResourceAccess::write(SCP),
                    ResourceAccess::write(EFFECTS),
                    ResourceAccess::write(NETWORK),
                ],
            ),
            (EMIT_POSITIONS, &[ResourceAccess::write(NETWORK)]),
            (APPLY_HITBOXES, &[ResourceAccess::write(PLAYERS)]),
            (APPLY_EXPLOSION, &[ResourceAccess::write(PHYSICS)]),
            (APPLY_CLEARANCE, &CLEARANCE_ACCESSES),
            (APPLY_MOTORS, &MOTOR_APPLY_ACCESSES),
        ];
        (token.is_current_thread()
            && required.iter().all(|&(system, accesses)| {
                declared_accesses(&self.graph, system, ExecutionContext::Owner, accesses)
            }))
        .then(|| QueryWorker(RefCell::new(self), Cell::new(LOS)))
    }

    pub(crate) fn observe_frame(&mut self, elapsed: Duration, tickrate: u32) {
        self.previous_frame = elapsed;
        if tickrate == self.target_rate {
            return;
        }
        let period = Duration::from_secs_f64(1.0 / f64::from(tickrate.max(1)));
        if self.scheduler.set_decision_interval(period).is_ok() {
            self.target_rate = tickrate;
            self.target_period = period;
            self.cpu_window = 0;
            self.spent_ns = 0;
        }
    }

    pub(crate) fn observe_clocks(&mut self, network: f64, simulation: f64) {
        self.network_time = TimelineTime::from_duration(Duration::from_secs_f64(network));
        self.simulation_time = TimelineTime::from_duration(Duration::from_secs_f64(simulation));
    }

    pub(crate) fn reset_round(&mut self) {
        self.timeline.reset_round();
    }

    /// Configured execution mode, for labels only.
    pub(crate) fn runtime_mode(&self) -> RuntimeMode {
        self.settings.mode
    }

    pub(crate) fn set_compute_phase(&mut self, phase: Option<std::sync::Arc<ComputePhase>>) {
        self.compute_phase = phase;
    }

    /// Aggregate sequential-fallback counter available without the expanded runtime contract.
    pub(crate) fn fallback_batches(&self) -> u64 {
        self.fallback_batches
    }

    /// Event-driven preparation clocks and delivered events; rates are computed by the monitor.
    pub(crate) fn timeline_counts(&self) -> Vec<(u32, &'static str, u64)> {
        [
            (PACK, "entity state packing"),
            (LOS, "line of sight"),
            (EXPLOSION, "explosion occlusion"),
            (CLEARANCE, "motor clearance"),
            (MOTOR_SWEEPS, "motor sweeps"),
            (HITBOXES, "hitbox motion"),
            (POSITION_PACK, "position packing"),
            (VISION_ZONE, "visibility zone probes"),
            (VISION_LINE, "visibility line of sight"),
        ]
        .into_iter()
        .map(|(preparation, name)| {
            let index = usize::from(preparation.kind.get() - 1);
            (
                u32::from(preparation.clock.get()),
                name,
                self.metrics.timeline_delivered[index],
            )
        })
        .collect()
    }

    pub(crate) fn report(&self) -> String {
        let metrics = self.metrics();
        let workers = &metrics.pool;
        let mode = self.scheduler.mode();
        let decision = metrics
            .last_decision
            .as_ref()
            .map_or_else(String::new, |last| {
                format!(
                    ", pressure {:?}, remaining admission budget {} ns, admitted {}, deferred {}",
                    last.health,
                    last.budget_ns,
                    last.admissions.len(),
                    last.deferrals.len(),
                )
            });
        format!(
            "worker runtime {mode}, {} total/{} active/{} parked, quota {}, queue {}/{}, {} jobs executed, {} rejected, {} parallel batches ({} charged-player visibility, {} explosion occlusion, {} motor clearance, {} motor sweeps, {} visibility scopes), {} accepted of {} prepared motor sweeps, {} fallback batches, owner assists {} chunks/{} us, worker/inline wall {} / {} us, worker occupied {} us, worker occupied ns {:?}, elapsed {} us, owner barrier {} us, scope join {} us, CPU capacity/owner/Rapier/workers {} / {} / {} / {} core-micros, fallback small/timeline/admission/control/access/submission/scope/cost {}/{}/{}/{}/{}/{}/{}/{}, submission queue/bytes/shutdown/other {}/{}/{}/{}, {} us packing wall time, last packing payload {} bytes, {} visibility zone queries ({} accepted) / {} line queries ({} accepted), {} rejected{decision}",
            workers.workers_total,
            workers.workers_active,
            workers.workers_parked,
            workers.active_worker_budget,
            workers.queue_depth,
            workers.queued_bytes,
            workers.tasks_executed,
            workers.tasks_rejected,
            self.parallel_batches,
            self.query_batches[0],
            self.query_batches[1],
            self.query_batches[2],
            self.motor_batches,
            self.vision_batches,
            self.motor_accepted,
            self.motor_prepared,
            self.fallback_batches,
            metrics.owner_assist_chunks,
            metrics.owner_assist_ns / 1_000,
            workers.worker_execution_ns_total / 1_000,
            workers.inline_execution_ns_total / 1_000,
            workers.worker_occupied_ns_total / 1_000,
            workers.worker_occupied_ns,
            metrics.elapsed_wall_ns / 1_000,
            metrics.owner_barrier_wait_ns / 1_000,
            workers.scope_join_ns_total / 1_000,
            metrics.capacity_core_micros,
            metrics.owner_reserved_core_micros,
            metrics.rapier_reserved_core_micros,
            metrics.worker_capacity_core_micros,
            metrics.fallback_small,
            metrics.fallback_timeline,
            metrics.fallback_admission,
            metrics.fallback_worker_control,
            metrics.fallback_access,
            metrics.fallback_submission,
            metrics.fallback_scope,
            metrics.fallback_cost,
            metrics.fallback_queue_full,
            metrics.fallback_bytes,
            metrics.fallback_shutdown,
            metrics.fallback_other_submission,
            self.pack_wall.as_micros(),
            self.last_pack_bytes,
            metrics.vision_zone_queries,
            metrics.vision_zone_accepted,
            metrics.vision_line_queries,
            metrics.vision_line_accepted,
            metrics.vision_queries_rejected,
        )
    }

    /// Snapshot for the monitor. Pool gauges and counters are sampled independently.
    pub(crate) fn metrics(&self) -> TickRuntimeMetrics {
        let mut metrics = self.metrics.clone();
        metrics.pool = self.pool.handle().stats();
        metrics.elapsed_wall_ns = duration_ns(self.origin.elapsed());
        metrics.last_decision = self.last_decision.clone();
        metrics
    }

    /// Splits only batch-owned inputs/outputs. The graph describes the borrowed source and the
    /// owner-side consumer. Results stay in their original slices regardless of completion order.
    fn run_batch<T: Send>(
        &mut self,
        preparation: Preparation,
        items: &mut [T],
        bytes: impl Fn(&[T]) -> usize,
        work: impl Fn(&mut [T], usize) + Sync,
    ) -> bool {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::WORKER_BATCH);
        let started = Instant::now();
        let elapsed = started.saturating_duration_since(self.origin);
        let wall = TimelineTime::from_duration(elapsed);
        let handle = self.pool.handle();
        let workers = handle.total_workers();
        if workers < 2 || items.len() < 2 {
            self.metrics.fallback_small += 1;
            if !preparation.speculative {
                work(items, 0);
            }
            return true;
        }
        let expected_quota = self
            .last_decision
            .as_ref()
            .map_or(workers, |decision| decision.worker_quota)
            .clamp(2, workers);
        // Unknown future task kinds still execute safely without this optional cost model.
        let cost_index = usize::from(preparation.kind.get())
            .checked_sub(1)
            .filter(|index| *index < self.cost.len());
        if self.experiment
            && self.settings.mode != RuntimeMode::Fixed
            && cost_index.is_some_and(|index| {
                self.cost[index].prefer_sequential(items.len(), expected_quota)
            })
        {
            self.metrics.fallback_cost += 1;
            self.fallback_batches += 1;
            if !preparation.speculative {
                work(items, 0);
                if let Some(index) = cost_index {
                    self.cost[index].observe_serial(duration_ns(started.elapsed()));
                }
            }
            return true;
        }
        let size = items.len().div_ceil(expected_quota);
        let count = items.len().div_ceil(size);
        let first = self.next_task + 1;
        self.next_task += count as u64;

        // A legacy call site issues readiness only when work is currently needed. These events
        // cannot advance simulation or trigger another network tick.
        self.due.clear();
        let arrival = match preparation.domain() {
            ClockDomain::Wall => wall,
            ClockDomain::Network => self.network_time,
            ClockDomain::Simulation => self.simulation_time,
        };
        if self
            .timeline
            .push_mandatory_event(preparation.clock, first, arrival)
            .is_err()
        {
            self.fallback_batches += 1;
            self.metrics.fallback_timeline += 1;
            if !preparation.speculative {
                work(items, 0);
            }
            return true;
        }
        self.timeline
            .advance_at(wall, self.network_time, self.simulation_time, &mut self.due);
        if !matches!(self.due.as_slice(), [Due {
            system, reason: DueReason::Event { payload, .. }, ..
        }] if *system == preparation.clock && *payload == first)
        {
            self.fallback_batches += 1;
            self.metrics.fallback_timeline += 1;
            if !preparation.speculative {
                work(items, 0);
            }
            return true;
        }

        if let Some(index) = preparation.kind.get().checked_sub(1).map(usize::from)
            && let Some(delivered) = self.metrics.timeline_delivered.get_mut(index)
        {
            *delivered = delivered.saturating_add(1);
        }

        let window = elapsed.as_nanos() / self.target_period.as_nanos();
        if window != self.cpu_window {
            self.cpu_window = window;
            self.spent_ns = 0;
        }
        let now = Timestamp::from_micros(sl_scheduler::types::micros(elapsed));
        let queue = &mut self.requests;
        queue.clear();
        queue.extend((0..count).map(|index| {
            let mut task = TaskRequest::new(
                TaskId(first + index as u64),
                preparation.subsystem,
                preparation.kind,
                Priority::High,
                false,
                None,
                now,
            );
            task.epoch = self.graph.id();
            task
        }));
        let decision = self.scheduler.schedule_with_spent_budget(
            SchedulerInput {
                now,
                queue,
                completions: &self.completions,
                committed: &[],
                // The owner is the sole submitter and every preceding scope has drained.
                workers: WorkerSnapshot::new(workers, 0),
                tick_duration: self.previous_frame,
                deadline_misses: u32::from(self.previous_frame > self.target_period),
                lock_wait: Duration::ZERO,
            },
            self.spent_ns,
        );
        self.completions.clear();

        for deferral in &decision.deferrals {
            self.metrics.record_deferral(deferral.reason);
        }

        let allowed = decision.worker_quota.min(workers);
        let worker_control_ok = handle.set_active_workers(allowed).is_ok();
        let access_ok = declared_accesses(
            &self.graph,
            preparation.system,
            ExecutionContext::Worker,
            &[ResourceAccess::read(preparation.resource)],
        );
        let dispatch =
            worker_control_ok && allowed > 1 && decision.admissions.len() > 1 && access_ok;
        let phase = self.compute_phase.as_deref();
        let lease = if dispatch {
            phase.and_then(ComputePhase::try_gameplay)
        } else {
            None
        };
        if dispatch && phase.is_some() && lease.is_none() {
            self.metrics.fallback_compute_phase += 1;
        }
        let dispatch = dispatch && (phase.is_none() || lease.is_some());
        if allowed <= 1 || decision.admissions.len() < count {
            self.metrics.fallback_admission += 1;
        }
        if !worker_control_ok {
            self.metrics.fallback_worker_control += 1;
        }
        if !access_ok {
            self.metrics.fallback_access += 1;
        }
        let mut admitted = [false; sl_worker_pool::MAX_WORKERS];
        for admission in &decision.admissions {
            admitted[(admission.request.id.0 - first) as usize] = true;
        }
        let mut samples = [None; sl_worker_pool::MAX_WORKERS];
        // The owner has a separately reserved CPU slot. It handles one admitted chunk while
        // workers execute disjoint chunks; it never commits authoritative state here.
        let owner_index = self
            .experiment
            .then(|| admitted[..count].iter().rposition(|admit| *admit))
            .flatten();
        let mut rejection_reasons = [false; 4];
        let mut owner_failed = false;
        let mut owner_assist_duration = None;
        let mut barrier_started = None;
        let work = &work;
        #[cfg(feature = "profiling")]
        let scope_span = dispatch.then(|| sl_profiling::begin(sl_profiling::scopes::WORKER_SCOPE));
        let scoped_ok = !dispatch
            || handle
                .scope(|scope| {
                    #[cfg(feature = "profiling")]
                    let _span = sl_profiling::begin(sl_profiling::scopes::WORKER_SUBMIT);
                    let mut owner_chunk = None;
                    let mut submitted = false;
                    for (index, (chunk, sample)) in
                        items.chunks_mut(size).zip(&mut samples).enumerate()
                    {
                        if !admitted[index] {
                            continue;
                        }
                        if Some(index) == owner_index {
                            owner_chunk = Some((index, chunk, sample));
                            continue;
                        }
                        let spec = TaskSpec {
                            group: preparation.group,
                            estimated_bytes: bytes(chunk),
                            // The dependency graph checked source access before dispatch.
                            ..TaskSpec::default()
                        };
                        let submitted_at = Instant::now();
                        let result = scope.spawn_with(spec, move || {
                            #[cfg(feature = "profiling")]
                            let _span = sl_profiling::begin(sl_profiling::scopes::WORKER_EXECUTE);
                            let start = Instant::now();
                            work(chunk, index * size);
                            *sample = Some((start.elapsed(), start - submitted_at, true));
                        });
                        match result {
                            Ok(_) => submitted = true,
                            Err(error) => {
                                let reason = match error {
                                    SubmitError::QueueFull => 0,
                                    SubmitError::ByteBudget
                                    | SubmitError::PayloadTooLarge { .. } => 1,
                                    SubmitError::Shutdown => 2,
                                    _ => 3,
                                };
                                rejection_reasons[reason] = true;
                            }
                        }
                    }
                    if submitted && let Some((index, chunk, sample)) = owner_chunk {
                        let start = Instant::now();
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            work(chunk, index * size);
                        }));
                        let duration = start.elapsed();
                        owner_assist_duration = Some(duration);
                        if result.is_ok() {
                            *sample = Some((duration, Duration::ZERO, false));
                        } else {
                            owner_failed = true;
                        }
                    }
                    barrier_started = Some(Instant::now());
                })
                .is_ok();
        drop(lease);
        if let Some(started) = barrier_started {
            self.metrics.owner_barriers += 1;
            self.metrics.owner_barrier_wait_ns = self
                .metrics
                .owner_barrier_wait_ns
                .saturating_add(duration_ns(started.elapsed()));
        }
        let scoped_ok = scoped_ok && !owner_failed;
        #[cfg(feature = "profiling")]
        drop(scope_span);
        if rejection_reasons.iter().any(|reason| *reason) {
            self.metrics.fallback_submission += 1;
        }
        self.metrics.fallback_queue_full += u64::from(rejection_reasons[0]);
        self.metrics.fallback_bytes += u64::from(rejection_reasons[1]);
        self.metrics.fallback_shutdown += u64::from(rejection_reasons[2]);
        self.metrics.fallback_other_submission += u64::from(rejection_reasons[3]);
        if let Some(duration) = owner_assist_duration {
            self.metrics.owner_assist_chunks += 1;
            self.metrics.owner_assist_ns = self
                .metrics
                .owner_assist_ns
                .saturating_add(duration_ns(duration));
        }
        if !scoped_ok {
            self.metrics.fallback_scope += 1;
        }
        if !scoped_ok || samples[..count].iter().any(Option::is_none) {
            self.fallback_batches += 1;
        }
        if self.experiment
            && dispatch
            && scoped_ok
            && samples[..count].iter().all(Option::is_some)
            && let Some(index) = cost_index
        {
            let serial_ns = samples[..count].iter().flatten().fold(0u64, |sum, sample| {
                sum.saturating_add(duration_ns(sample.0))
            });
            self.cost[index].observe_parallel(
                items.len(),
                allowed,
                serial_ns,
                duration_ns(started.elapsed()),
            );
        }
        if samples.iter().any(Option::is_some) {
            self.parallel_batches += 1;
            match preparation.system {
                system if system == LOS.system => self.query_batches[0] += 1,
                system if system == EXPLOSION.system => self.query_batches[1] += 1,
                system if system == CLEARANCE.system => self.query_batches[2] += 1,
                system if system == MOTOR_SWEEPS.system => self.motor_batches += 1,
                system if system == VISION_ZONE.system || system == VISION_LINE.system => {
                    self.vision_batches += 1;
                }
                _ => {}
            }
        }
        for (index, (chunk, sample)) in items.chunks_mut(size).zip(samples).enumerate() {
            let (duration, wait) = if let Some((duration, wait, worker)) = sample {
                let ns = duration.as_nanos().min(u128::from(u64::MAX)) as u64;
                if worker {
                    self.spent_ns = self.spent_ns.saturating_add(ns);
                }
                (duration, wait)
            } else {
                if preparation.speculative {
                    continue;
                }
                let start = Instant::now();
                work(chunk, index * size);
                (start.elapsed(), Duration::ZERO)
            };
            let id = queue[index].id;
            if preparation.system == MOTOR_SWEEPS.system {
                self.motor_prepared += chunk.len() as u64;
            }
            if admitted[index] {
                self.completions.push(Completion {
                    id,
                    subsystem: preparation.subsystem,
                    kind: preparation.kind,
                    duration,
                    cpu_duration: None,
                    wait,
                });
            }
        }
        self.timeline
            .record_execution(preparation.clock, started.elapsed());
        self.last_decision = Some(decision);
        scoped_ok
    }
}

#[cfg(feature = "adaptive-fixed-experiment")]
fn constrain_adaptive_fixed(policy: &mut PolicyConfig, workers: usize) {
    policy.hybrid_bounds.min_workers = workers;
    policy.hybrid_bounds.max_workers = workers;
}

fn payload_bytes(job: &PackedStateJob<'_>) -> usize {
    job.owner_payload().len() + job.observers_payload().len()
}

impl EntityStateExecutor for TickRuntime {
    fn build_packed(&mut self, jobs: &mut [PackedStateJob<'_>]) -> usize {
        if self.settings.packing_max_bytes == 0 {
            return SequentialEntityStateExecutor.build_packed(jobs);
        }
        let bytes: usize = jobs.iter().map(payload_bytes).sum();
        self.last_pack_bytes = bytes;
        if jobs.len() < 2
            || bytes < self.settings.packing_min_bytes
            || bytes > self.settings.packing_max_bytes
        {
            return SequentialEntityStateExecutor.build_packed(jobs);
        }
        let started = Instant::now();
        let valid = self.run_batch(
            PACK,
            jobs,
            |chunk| chunk.iter().map(payload_bytes).sum(),
            |chunk, _| {
                for job in chunk {
                    if !job.is_done() {
                        job.encode();
                    }
                }
            },
        );
        self.pack_wall += started.elapsed();
        // World validates exact coverage before exposing bytes. After a panic a job might have
        // marked its buffer encoded; require complete authoritative re-encoding in World.
        if valid { jobs.len() } else { 0 }
    }
}

/// The generic physics contract takes `&self`. The borrow of the owner-side scheduler lasts
/// for one synchronous batch. Worker closures receive only the physics view and output slots.
pub(crate) struct QueryWorker<'a>(RefCell<&'a mut TickRuntime>, Cell<Preparation>);

impl LineOfSightBatch for QueryWorker<'_> {
    fn observe_motor_gate(
        &mut self,
        gate: MotorPreparationGate,
        candidates: usize,
        eligible: usize,
    ) {
        let metrics = &mut self.0.get_mut().metrics;
        let index = match gate {
            MotorPreparationGate::TraceEnabled => 0,
            MotorPreparationGate::PhysicsUnavailable => 1,
            MotorPreparationGate::CandidateThreshold => 2,
            MotorPreparationGate::NoEligibleInputs => 3,
            MotorPreparationGate::EligibleThreshold => 4,
            MotorPreparationGate::Ready => 5,
        };
        metrics.motor_gates[index] = metrics.motor_gates[index].saturating_add(1);
        metrics.motor_candidates = metrics.motor_candidates.saturating_add(candidates as u64);
        metrics.motor_eligible = metrics.motor_eligible.saturating_add(eligible as u64);
    }

    fn parallel_physics_queries(&self, candidates: usize) -> bool {
        let runtime = self.0.borrow();
        let minimum = runtime.settings.physics_min_queries;
        minimum != 0 && candidates >= minimum.max(2) && runtime.pool.total_workers() > 1
    }

    fn parallel_visibility(&self, queries: usize) -> bool {
        let runtime = self.0.borrow();
        let minimum = runtime.settings.physics_min_queries;
        minimum != 0 && queries >= minimum.max(2) && runtime.pool.total_workers() > 1
    }

    fn parallel_motor_sweeps(&self, candidates: usize) -> bool {
        let runtime = self.0.borrow();
        let minimum = runtime.settings.motor_min_players;
        minimum != 0 && candidates >= minimum.max(2) && runtime.pool.total_workers() > 1
    }

    fn solve_motors(&mut self, jobs: &mut [MotorSolveJob<'_>]) {
        let valid =
            self.0
                .get_mut()
                .run_batch(MOTOR_SWEEPS, jobs, std::mem::size_of_val, |chunk, _| {
                    chunk.iter_mut().for_each(MotorSolveJob::solve)
                });
        if !valid {
            jobs.iter_mut().for_each(MotorSolveJob::discard);
        }
    }

    fn observe_motor_sweeps(&mut self, accepted: usize) {
        self.0.get_mut().motor_accepted += accepted as u64;
    }

    fn run(
        &mut self,
        view: QueryView<'_>,
        queries: &[IndexedQuery],
    ) -> Result<Batch<Vec<IndexedResult>>, QueryBatchError> {
        self.1.set(LOS);
        QueryBatch::new(view, self).run_indexed(queries)
    }

    fn run_for(
        &mut self,
        phase: PhysicsQueryPhase,
        view: QueryView<'_>,
        queries: &[IndexedQuery],
    ) -> Result<Batch<Vec<IndexedResult>>, QueryBatchError> {
        self.1.set(match phase {
            PhysicsQueryPhase::MotorClearance => CLEARANCE,
            PhysicsQueryPhase::ExplosionOcclusion => EXPLOSION,
            PhysicsQueryPhase::VisionZone => VISION_ZONE,
            PhysicsQueryPhase::VisionLine => VISION_LINE,
        });
        match phase {
            PhysicsQueryPhase::VisionZone => {
                self.0.get_mut().metrics.vision_zone_queries += queries.len() as u64;
            }
            PhysicsQueryPhase::VisionLine => {
                self.0.get_mut().metrics.vision_line_queries += queries.len() as u64;
            }
            _ => {}
        }
        let config = sl_physics::query_batch::BatchConfig {
            parallel_at: self.0.borrow().settings.physics_min_queries.max(2),
            ..Default::default()
        };
        let result = QueryBatch::with_config(view, self, config).run_indexed(queries);
        let len = queries.len() as u64;
        match (&phase, &result) {
            (PhysicsQueryPhase::VisionZone, Ok(_)) => {
                self.0.get_mut().metrics.vision_zone_accepted += len;
            }
            (PhysicsQueryPhase::VisionLine, Ok(_)) => {
                self.0.get_mut().metrics.vision_line_accepted += len;
            }
            (PhysicsQueryPhase::VisionZone | PhysicsQueryPhase::VisionLine, Err(_)) => {
                self.0.get_mut().metrics.vision_queries_rejected += len;
            }
            _ => {}
        }
        result
    }

    fn parallel_positions(&self, recipients: usize, targets: usize) -> bool {
        let minimum = self.0.borrow().settings.positions_min_entries;
        recipients >= 2 && minimum != 0 && recipients.saturating_mul(targets) >= minimum
    }

    fn encode_positions(&mut self, packets: &mut [PositionPacket]) {
        self.0.get_mut().run_batch(
            POSITION_PACK,
            packets,
            |chunk| {
                chunk.iter().map(PositionPacket::entry_count).sum::<usize>()
                    * size_of::<(i32, SyncData)>()
            },
            |chunk, _| chunk.iter_mut().for_each(PositionPacket::encode),
        );
    }

    fn parallel_hitboxes(&self, players: usize) -> bool {
        let minimum = self.0.borrow().settings.hitboxes_min_players;
        minimum != 0 && players >= minimum
    }

    fn classify_hitboxes(&mut self, jobs: &mut [HitboxMotionJob<'_>]) {
        self.0
            .get_mut()
            .run_batch(HITBOXES, jobs, std::mem::size_of_val, |chunk, _| {
                chunk.iter_mut().for_each(HitboxMotionJob::classify)
            });
    }
}

impl QueryExecutor for QueryWorker<'_> {
    fn is_parallel(&self) -> bool {
        true
    }

    fn map_indexed<T, F>(&self, count: usize, work: F) -> Vec<(usize, T)>
    where
        T: Send,
        F: Fn(usize) -> T + Sync + Send,
    {
        if count < 2 {
            return SequentialExecutor.map_indexed(count, work);
        }
        let mut results: Vec<Option<T>> = std::iter::repeat_with(|| None).take(count).collect();
        let valid = self.0.borrow_mut().run_batch(
            self.1.get(),
            &mut results,
            std::mem::size_of_val,
            |chunk, offset| {
                for (index, result) in chunk.iter_mut().enumerate() {
                    if result.is_none() {
                        *result = Some(work(offset + index));
                    }
                }
            },
        );
        if !valid || results.iter().any(Option::is_none) {
            return SequentialExecutor.map_indexed(count, work);
        }
        results
            .into_iter()
            .enumerate()
            .filter_map(|(index, result)| result.map(|value| (index, value)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "adaptive-fixed-experiment")]
    #[test]
    fn adaptive_fixed_keeps_quota_but_preserves_adaptive_fraction_bounds() {
        let mut policy = PolicyConfig {
            mode: PolicyMode::BoundedHybrid,
            ..PolicyConfig::default()
        };
        let fraction_bounds = (
            policy.hybrid_bounds.min_fraction,
            policy.hybrid_bounds.max_fraction,
        );
        constrain_adaptive_fixed(&mut policy, 3);
        assert_eq!(
            (
                policy.hybrid_bounds.min_workers,
                policy.hybrid_bounds.max_workers
            ),
            (3, 3)
        );
        assert_eq!(
            (
                policy.hybrid_bounds.min_fraction,
                policy.hybrid_bounds.max_fraction
            ),
            fraction_bounds
        );
        assert!(policy.validate().is_ok());
        let mut scheduler = AdaptiveScheduler::new(
            sl_scheduler::CpuCapacity::new(8, 4_000_000),
            policy,
            Timestamp::default(),
        )
        .unwrap();
        for step in 1..=12 {
            let decision = scheduler.schedule(SchedulerInput {
                now: Timestamp::from_micros(step * 50_000),
                queue: &[],
                completions: &[],
                committed: &[],
                workers: WorkerSnapshot::new(3, 0),
                tick_duration: if step <= 6 {
                    Duration::from_millis(100)
                } else {
                    Duration::ZERO
                },
                deadline_misses: u32::from(step <= 6),
                lock_wait: Duration::ZERO,
            });
            assert_eq!(decision.worker_quota, 3);
        }
    }
    use mirror_proto::component::{ComponentState, SyncVars};
    use sl_net::{
        MirrorServer,
        world::{NetObject, World},
    };

    #[test]
    fn timeline_counts_report_delivered_events_by_stable_id() {
        let mut runtime = fixed_runtime();
        let initial = runtime.timeline_counts();
        assert_eq!(initial.len(), 9);
        assert!(initial.iter().all(|(_, _, count)| *count == 0));
        let mut input = [0; 128];
        assert!(runtime.run_batch(LOS, &mut input, |_| 0, |chunk, _| chunk.fill(1)));
        let after = runtime.timeline_counts();
        assert_eq!(
            after
                .iter()
                .find(|(id, _, _)| *id == u32::from(LOS.clock.get()))
                .unwrap()
                .2,
            1
        );
        assert_eq!(
            after
                .iter()
                .find(|(id, _, _)| *id == u32::from(PACK.clock.get()))
                .unwrap()
                .2,
            0
        );
    }

    #[test]
    fn measured_cost_choice_probes_again_and_invalidates_changed_size() {
        let mut cost = BatchCost::default();
        assert!(!cost.prefer_sequential(64, 2));
        cost.observe_parallel(64, 2, 100, 400);
        for _ in 0..31 {
            assert!(cost.prefer_sequential(64, 2));
        }
        assert!(!cost.prefer_sequential(64, 2));
        assert!(!cost.prefer_sequential(65, 2));
        assert!(!cost.prefer_sequential(64, 4));
        cost.observe_serial(1000);
        assert!(!cost.prefer_sequential(64, 2));
        cost.observe_parallel(64, 2, 1, u64::MAX);
        cost.last_observed = Instant::now()
            .checked_sub(sl_scheduler::cost::DEFAULT_COST_TTL + Duration::from_secs(1));
        assert!(!cost.prefer_sequential(64, 2));
        assert_eq!(cost.parallel_ns, 0);
    }

    #[test]
    fn measured_sequential_fallback_preserves_results_and_skips_speculation() {
        let mut runtime = fixed_runtime();
        runtime.settings.mode = RuntimeMode::Auto;
        runtime.cost[usize::from(LOS.kind.get() - 1)].observe_parallel(64, 2, 1, u64::MAX);
        let mut values = [0; 64];
        assert!(runtime.run_batch(
            LOS,
            &mut values,
            |_| 0,
            |chunk, offset| {
                for (index, value) in chunk.iter_mut().enumerate() {
                    *value = offset + index;
                }
            }
        ));
        assert!(
            values
                .iter()
                .enumerate()
                .all(|(index, value)| index == *value)
        );
        assert_eq!(runtime.metrics().fallback_cost, 1);
        assert_eq!(runtime.metrics().pool.tasks_submitted, 0);

        runtime.cost[usize::from(MOTOR_SWEEPS.kind.get() - 1)].observe_parallel(64, 2, 1, u64::MAX);
        let mut speculative = [false; 64];
        assert!(runtime.run_batch(
            MOTOR_SWEEPS,
            &mut speculative,
            |_| 0,
            |chunk, _| chunk.fill(true)
        ));
        assert_eq!(speculative, [false; 64]);
        assert_eq!(runtime.metrics().fallback_cost, 2);
    }

    #[test]
    fn unknown_task_kinds_do_not_index_outside_cost_cache() {
        let mut runtime = fixed_runtime();
        runtime.settings.mode = RuntimeMode::Auto;
        for kind in [TaskKind::new(0), TaskKind::new(u16::MAX)] {
            let preparation = Preparation { kind, ..LOS };
            let mut values = [0; 128];
            assert!(runtime.run_batch(
                preparation,
                &mut values,
                |_| 0,
                |chunk, offset| {
                    for (index, value) in chunk.iter_mut().enumerate() {
                        *value = offset + index;
                    }
                }
            ));
            assert!(
                values
                    .iter()
                    .enumerate()
                    .all(|(index, value)| index == *value)
            );
        }
    }

    fn fixed_runtime() -> TickRuntime {
        TickRuntime::start(
            RuntimeSettings {
                mode: RuntimeMode::Fixed,
                workers: 2,
                packing_min_bytes: 64 * 1024,
                packing_max_bytes: 1536 * 1024,
                ..RuntimeSettings::default()
            },
            60,
            0,
            sl_scheduler::DetectedCapacity {
                capacity: sl_scheduler::CpuCapacity::new(4, 4_000_000),
                limitations: Vec::new(),
            },
            Vec::new,
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn motor_gate_diagnostics_distinguish_early_exits() {
        let mut runtime = fixed_runtime();
        {
            let mut worker = QueryWorker(RefCell::new(&mut runtime), Cell::new(LOS));
            for gate in [
                MotorPreparationGate::TraceEnabled,
                MotorPreparationGate::PhysicsUnavailable,
                MotorPreparationGate::CandidateThreshold,
                MotorPreparationGate::NoEligibleInputs,
                MotorPreparationGate::EligibleThreshold,
                MotorPreparationGate::Ready,
            ] {
                worker.observe_motor_gate(gate, 20, 3);
            }
        }
        let metrics = runtime.metrics();
        assert_eq!(metrics.motor_gates, [1; 6]);
        assert_eq!(metrics.motor_candidates, 120);
        assert_eq!(metrics.motor_eligible, 18);
        assert_eq!(metrics.pool.tasks_submitted, 0);
    }

    #[test]
    fn deferral_reasons_count_tasks_separately_from_batches() {
        let mut metrics = TickRuntimeMetrics::default();
        metrics.record_deferral(DeferReason::Emergency);
        metrics.record_deferral(DeferReason::Emergency);
        metrics.record_deferral(DeferReason::BudgetExhausted);
        metrics.record_deferral(DeferReason::WorkerLimit);
        assert_eq!(
            (
                metrics.deferred_emergency,
                metrics.deferred_budget,
                metrics.deferred_other
            ),
            (2, 1, 1)
        );
        assert_eq!(metrics.fallback_admission, 0);
    }

    #[test]
    fn busy_compute_phase_preserves_mandatory_work_on_the_owner() {
        let mut runtime = fixed_runtime();
        let phase = std::sync::Arc::new(ComputePhase::default());
        runtime.set_compute_phase(Some(phase.clone()));
        let held = phase.try_gameplay().expect("initial compute lease");
        let mut items = [0; 128];
        assert!(runtime.run_batch(LOS, &mut items, |_| 0, |chunk, _| chunk.fill(1)));
        assert_eq!(items, [1; 128]);
        assert_eq!(runtime.metrics().fallback_compute_phase, 1);
        assert_eq!(runtime.metrics().pool.tasks_submitted, 0);
        drop(held);
        assert!(runtime.run_batch(LOS, &mut items, |_| 0, |chunk, _| chunk.fill(2)));
        assert_eq!(items, [2; 128]);
        assert!(runtime.metrics().pool.tasks_submitted > 0);
        assert!(
            phase.try_gameplay().is_some(),
            "scope releases its lease after joining"
        );
    }

    #[cfg(feature = "phase-aware-cpu-experiment")]
    #[test]
    fn shared_budget_fits_four_rapier_workers_with_owner_and_network() {
        let settings = RuntimeSettings {
            mode: RuntimeMode::Fixed,
            workers: 4,
            rapier_workers: 4,
            phase_aware_cpu: true,
            ..RuntimeSettings::default()
        };
        let capacity = sl_scheduler::CpuCapacity::new(12, 6_000_000)
            .after_reserving(0, 1)
            .unwrap();
        let (rapier, reserved) = start_rapier(settings, capacity).unwrap();
        let rapier = rapier.unwrap();
        assert_eq!(rapier.mode(), PhysicsMode::Parallel { workers: 4 });
        assert!(rapier.compute_phase().is_some());
        assert_eq!(reserved, 0);
        let runtime = TickRuntime::start(
            settings,
            120,
            reserved,
            sl_scheduler::DetectedCapacity {
                capacity,
                limitations: Vec::new(),
            },
            Vec::new,
        )
        .unwrap()
        .unwrap();
        assert_eq!(runtime.metrics().worker_capacity_core_micros, 4_000_000);
        assert_eq!(runtime.pool.total_workers(), 4);
    }

    #[test]
    fn preparation_workers_fit_after_reserving_rapier_and_owner_slots() {
        let runtime = TickRuntime::start(
            RuntimeSettings {
                mode: RuntimeMode::Fixed,
                workers: 12,
                ..RuntimeSettings::default()
            },
            60,
            3,
            sl_scheduler::DetectedCapacity {
                capacity: sl_scheduler::CpuCapacity::new(12, 6_000_000),
                limitations: Vec::new(),
            },
            Vec::new,
        )
        .unwrap()
        .unwrap();
        assert_eq!(runtime.pool.total_workers(), 2);
        let metrics = runtime.metrics();
        assert_eq!(metrics.capacity_core_micros, 6_000_000);
        assert_eq!(metrics.owner_reserved_core_micros, 1_000_000);
        assert_eq!(metrics.rapier_reserved_core_micros, 3_000_000);
        assert_eq!(metrics.worker_capacity_core_micros, 2_000_000);
    }

    #[cfg(feature = "rapier-parallel")]
    #[test]
    fn real_rapier_executor_and_pool_fit_the_same_capacity() {
        let settings = RuntimeSettings {
            mode: RuntimeMode::Fixed,
            workers: 6,
            rapier_workers: 4,
            ..RuntimeSettings::default()
        };
        let capacity = sl_scheduler::CpuCapacity::new(12, 6_000_000);
        let (rapier, reserved) = start_rapier(settings, capacity).unwrap();
        assert_eq!(rapier.unwrap().mode(), PhysicsMode::Parallel { workers: 2 });
        assert_eq!(reserved, 3);
        let runtime = TickRuntime::start(
            settings,
            60,
            reserved,
            sl_scheduler::DetectedCapacity {
                capacity,
                limitations: Vec::new(),
            },
            Vec::new,
        )
        .unwrap()
        .unwrap();
        assert_eq!(runtime.pool.total_workers(), 2);
        assert_eq!(runtime.metrics().rapier_reserved_core_micros, 3_000_000);

        let sequential = RuntimeSettings {
            mode: RuntimeMode::Sequential,
            ..settings
        };
        let (rapier, reserved) = start_rapier(sequential, capacity).unwrap();
        assert_eq!(rapier.unwrap().mode(), PhysicsMode::Parallel { workers: 4 });
        assert_eq!(reserved, 5);
    }

    #[cfg(all(feature = "rapier-parallel", feature = "network-thread-experiment"))]
    #[test]
    fn network_rapier_and_owner_share_six_core_budget() {
        let settings = RuntimeSettings {
            mode: RuntimeMode::Fixed,
            workers: 4,
            rapier_workers: 3,
            ..RuntimeSettings::default()
        };
        let total = sl_scheduler::CpuCapacity::new(12, 6_000_000);
        let remaining = total.after_reserving(0, 1).unwrap();
        let (rapier, reserved) = start_rapier(settings, remaining).unwrap();
        assert_eq!(rapier.unwrap().mode(), PhysicsMode::Sequential);
        assert_eq!(reserved, 1);
        let runtime = TickRuntime::start(
            settings,
            120,
            reserved,
            sl_scheduler::DetectedCapacity {
                capacity: remaining,
                limitations: Vec::new(),
            },
            Vec::new,
        )
        .unwrap()
        .unwrap();
        assert_eq!(runtime.pool.total_workers(), 3);
        assert_eq!(1 + 1 + reserved + runtime.pool.total_workers(), 6);
        assert_eq!(runtime.metrics().worker_capacity_core_micros, 3_000_000);
    }

    #[test]
    fn impossible_rapier_reservation_never_wraps_into_worker_capacity() {
        let runtime = TickRuntime::start(
            RuntimeSettings {
                mode: RuntimeMode::Fixed,
                workers: 4,
                ..RuntimeSettings::default()
            },
            60,
            usize::MAX,
            sl_scheduler::DetectedCapacity {
                capacity: sl_scheduler::CpuCapacity::new(8, 8_000_000),
                limitations: Vec::new(),
            },
            Vec::new,
        )
        .unwrap();
        assert!(runtime.is_none());
    }

    #[test]
    fn live_tickrate_change_updates_the_preparation_window() {
        let mut runtime = fixed_runtime();
        runtime.spent_ns = 400;
        runtime.observe_frame(Duration::from_millis(11), 100);
        assert_eq!(runtime.target_period, Duration::from_millis(10));
        assert_eq!(runtime.previous_frame, Duration::from_millis(11));
        assert_eq!(runtime.spent_ns, 0);
    }

    fn world_with_dirty_state() -> World {
        let mut server = MirrorServer::new(Default::default());
        let mut world = World::new();
        let ids: Vec<_> = (0..64)
            .map(|_| {
                let state = ComponentState::new(SyncVars::new(vec![1], vec![vec![0; 1024]]), 0);
                world.spawn(
                    &mut server,
                    NetObject::new(0, 1, vec![Box::new(state)]),
                    None,
                    0.0,
                )
            })
            .collect();
        for conn in [1, 2] {
            server.on_connected(conn, 0.0);
            world
                .add_player(&mut server, conn, NetObject::new(0, 2, vec![]), 0.0)
                .unwrap();
        }
        for (value, id) in ids.into_iter().enumerate() {
            world.get_mut(id).unwrap().components[0]
                .state_mut()
                .sync_vars
                .set(0, vec![value as u8 + 1; 1024]);
        }
        world
    }

    #[test]
    fn real_pool_prepares_packed_states_without_changing_wire_order() {
        let mut runtime = fixed_runtime();
        let mut sequential = world_with_dirty_state();
        let mut parallel = world_with_dirty_state();
        for conn in [1, 2] {
            let mut expected = Vec::new();
            sequential.entity_states_packed(conn, 1.0, &mut |bytes| expected.push(bytes.to_vec()));
            let mut actual = Vec::new();
            parallel.entity_states_packed_with(conn, 1.0, Some(&mut runtime), &mut |bytes| {
                actual.push(bytes.to_vec())
            });
            assert_eq!(actual.len(), 64);
            assert_eq!(actual, expected);
        }
        assert_eq!(runtime.parallel_batches, 1);
        let stages = runtime.graph.plan();
        assert!(stages.stage_of(PACK.system) < stages.stage_of(EMIT));
        assert!(stages.stage_of(EMIT) < stages.stage_of(LOS.system));
        assert!(stages.stage_of(LOS.system) < stages.stage_of(APPLY_LOS));
    }

    #[test]
    fn indexed_executor_preserves_order_and_falls_back_when_queue_cannot_admit() {
        let mut runtime = fixed_runtime();
        let owner = OwnerToken::new();
        let owner_thread = std::thread::current().id();
        let results = runtime
            .query_executor(&owner)
            .unwrap()
            .map_indexed(128, |index| (index * 2, std::thread::current().id()));
        assert!(
            results
                .iter()
                .any(|(_, (_, thread))| *thread != owner_thread)
        );
        assert!(
            results
                .iter()
                .any(|(_, (_, thread))| *thread == owner_thread)
        );
        assert_eq!(runtime.metrics().owner_assist_chunks, 1);
        for (expected, (index, (value, _))) in results.into_iter().enumerate() {
            assert_eq!((index, value), (expected, expected * 2));
        }

        let mut items = [0; 128];
        assert!(runtime.run_batch(
            LOS,
            &mut items,
            |_| QUEUE_BYTES + 1,
            |chunk, offset| {
                for (index, item) in chunk.iter_mut().enumerate() {
                    *item = offset + index;
                }
            },
        ));
        assert!(runtime.pool.handle().stats().tasks_rejected > 0);
        assert!(runtime.fallback_batches > 0);
        assert!(runtime.metrics().fallback_submission > 0);
        assert!(runtime.metrics().fallback_bytes > 0);
        assert!(
            items
                .into_iter()
                .enumerate()
                .all(|(index, item)| index == item)
        );
    }

    #[test]
    fn owner_assists_disjoint_chunks_before_scope_joins() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut runtime = fixed_runtime();
        let owner = std::thread::current().id();
        let owner_started = AtomicBool::new(false);
        let worker_started = AtomicBool::new(false);
        let overlap = AtomicBool::new(false);
        let mut values = [0; 128];
        assert!(runtime.run_batch(
            LOS,
            &mut values,
            |_| 0,
            |chunk, offset| {
                let (own, other) = if std::thread::current().id() == owner {
                    (&owner_started, &worker_started)
                } else {
                    (&worker_started, &owner_started)
                };
                own.store(true, Ordering::Release);
                let limit = Instant::now() + Duration::from_secs(2);
                while !other.load(Ordering::Acquire) && Instant::now() < limit {
                    std::thread::yield_now();
                }
                if other.load(Ordering::Acquire) {
                    overlap.store(true, Ordering::Relaxed);
                }
                for (index, value) in chunk.iter_mut().enumerate() {
                    *value = offset + index;
                }
            }
        ));
        assert!(overlap.load(Ordering::Relaxed));
        assert!(values.iter().enumerate().all(|(i, value)| i == *value));
        let metrics = runtime.metrics();
        assert_eq!(metrics.owner_assist_chunks, 1);
        assert!(metrics.owner_assist_ns > 0);
        assert_eq!(metrics.pool.scope_joins, 1);
        assert_eq!(metrics.owner_barriers, 1);
        assert!(metrics.owner_barrier_wait_ns > 0);
        assert!(metrics.last_decision.is_some());
    }

    #[test]
    fn owner_assistance_preserves_indexed_results_for_each_worker_count() {
        for (rate, workers) in [60, 120, 255]
            .into_iter()
            .flat_map(|rate| [2, 4, 6].into_iter().map(move |workers| (rate, workers)))
        {
            let mut runtime = TickRuntime::start(
                RuntimeSettings {
                    mode: RuntimeMode::Fixed,
                    workers,
                    ..RuntimeSettings::default()
                },
                rate,
                0,
                sl_scheduler::DetectedCapacity {
                    capacity: sl_scheduler::CpuCapacity::new(8, 8_000_000),
                    limitations: Vec::new(),
                },
                Vec::new,
            )
            .unwrap()
            .unwrap();
            for count in [5, 127, 2048] {
                let mut values = vec![0u64; count];
                assert!(runtime.run_batch(
                    LOS,
                    &mut values,
                    std::mem::size_of_val,
                    |chunk, offset| {
                        for (index, value) in chunk.iter_mut().enumerate() {
                            *value = ((offset + index) as u64).wrapping_mul(31).wrapping_add(7);
                        }
                    }
                ));
                assert!(values.iter().enumerate().all(|(index, value)| {
                    *value == (index as u64).wrapping_mul(31).wrapping_add(7)
                }));
            }
            assert!(runtime.metrics().owner_assist_chunks > 0);
        }
    }

    #[test]
    fn disabled_experiment_retains_worker_only_dispatch() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut runtime = fixed_runtime();
        runtime.experiment = false;
        let owner = std::thread::current().id();
        let owner_ran = AtomicBool::new(false);
        let mut values = [0; 128];
        assert!(runtime.run_batch(
            LOS,
            &mut values,
            |_| 0,
            |chunk, offset| {
                if std::thread::current().id() == owner {
                    owner_ran.store(true, Ordering::Relaxed);
                }
                for (index, value) in chunk.iter_mut().enumerate() {
                    *value = offset + index;
                }
            }
        ));
        assert!(!owner_ran.load(Ordering::Relaxed));
        assert_eq!(runtime.metrics().owner_assist_chunks, 0);
        assert!(
            values
                .iter()
                .enumerate()
                .all(|(index, value)| index == *value)
        );
    }

    #[test]
    fn undeclared_worker_access_reports_reason_and_runs_on_owner() {
        let mut runtime = fixed_runtime();
        let mut values = [0; 128];
        let undeclared = Preparation {
            system: PLUGIN_COMMAND,
            ..LOS
        };
        assert!(runtime.run_batch(
            undeclared,
            &mut values,
            |_| 0,
            |chunk, offset| {
                for (index, value) in chunk.iter_mut().enumerate() {
                    *value = offset + index;
                }
            }
        ));
        let metrics = runtime.metrics();
        assert_eq!(metrics.fallback_access, 1);
        assert_eq!(metrics.pool.tasks_submitted, 0);
        assert!(
            values
                .iter()
                .enumerate()
                .all(|(index, value)| index == *value)
        );
    }

    #[test]
    fn owner_assist_panic_drains_workers_and_rejects_speculation() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut runtime = fixed_runtime();
        let owner = std::thread::current().id();
        let worker_finished = AtomicBool::new(false);
        let mut values = [false; 128];
        let valid = runtime.run_batch(
            MOTOR_SWEEPS,
            &mut values,
            |_| 0,
            |chunk, _| {
                if std::thread::current().id() == owner {
                    panic!("owner preparation failed");
                }
                chunk.fill(true);
                worker_finished.store(true, Ordering::Release);
            },
        );
        assert!(!valid);
        assert!(worker_finished.load(Ordering::Acquire));
        assert_eq!(runtime.metrics().pool.tasks_in_flight, 0);
        assert_eq!(runtime.metrics().fallback_scope, 1);
        assert_eq!(runtime.metrics().owner_assist_chunks, 1);
    }

    #[test]
    fn rejected_speculation_leaves_the_authoritative_work_to_the_owner() {
        let mut runtime = fixed_runtime();
        let mut items = [false; 16];
        runtime.run_batch(
            MOTOR_SWEEPS,
            &mut items,
            |_| QUEUE_BYTES + 1,
            |chunk, _| chunk.fill(true),
        );
        assert_eq!(items, [false; 16]);
        assert_eq!(runtime.motor_prepared, 0);
        assert!(runtime.fallback_batches > 0);
    }
}
