//! Server-side bridge from live game state to the `sl-telemetry` snapshot.
//!
//! Enabled only by `SLRUSTED_MONITOR_TELEMETRY` (loopback address or `1`/`on`/`true` for
//! `127.0.0.1:9700`). Disabled is the default and costs one environment lookup at startup.
//!
//! The game thread publishes one snapshot per second. Everything else (JSON serialization and
//! HTTP) happens on the telemetry thread. No game state is mutated and no command is accepted.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use sl_config::{Config, RuntimeMode};
use sl_game::admin;
use sl_game::players::Players;
use sl_game::session::Session;
use sl_metrics::{Histogram, Metrics, Probe};
#[cfg(not(feature = "network-thread-experiment"))]
use sl_net::driver::NetDriver;
#[cfg(feature = "network-thread-experiment")]
use sl_net::thread_transport::ThreadNetDriver as NetDriver;
use sl_net::world::World;
use sl_physics::dynamics::{ComputePhase, ComputePhaseOwner, PhysicsMode};
use sl_telemetry::{
    BudgetSection, FallbackSection, GameplaySection, LogRing, MemorySection,
    MotorEligibilitySection, NetworkSection, OwnerSection, PhysicsDecisionSection, PhysicsSection,
    PoolSection, ProfilerRow, ProfilerSection, ReplicationVolume, RuntimeSection, ServerSection,
    Snapshot, SystemRow, TelemetrySection, TickSection, WorkersSection, now_unix_ms,
};

use crate::tick_runtime::{PREPARATION_COUNT, TickRuntime};

const PUBLISH_INTERVAL: Duration = Duration::from_secs(1);
const LOG_CAPACITY: usize = 300;
const DEFAULT_ENDPOINT: &str = "127.0.0.1:9700";

fn timeline_sample(items: &[(u32, &'static str, u64)]) -> Option<[u64; PREPARATION_COUNT]> {
    let mut counts = [0; PREPARATION_COUNT];
    if items.len() != counts.len() {
        return None;
    }
    for (count, item) in counts.iter_mut().zip(items) {
        *count = item.2;
    }
    Some(counts)
}

/// The server's console ring, installed once when telemetry starts.
static LOG_RING: OnceLock<Arc<LogRing>> = OnceLock::new();

/// Appends a console line to the monitor ring. One `OnceLock` load when telemetry is off.
pub(crate) fn note_log(text: &str) {
    if let Some(ring) = LOG_RING.get() {
        ring.push(text);
    }
}

/// The optional live telemetry bridge.
pub(crate) struct MonitorTelemetry {
    server: sl_telemetry::TelemetryServer,
    log_ring: Arc<LogRing>,
    tick_histogram: Histogram,
    frame_histogram: Histogram,
    missed_total: u64,
    target_period: Duration,
    cpu: CpuAccounting,
    previous: Option<PreviousSample>,
    origin: Instant,
    started_unix_ms: Option<Option<u64>>,
    last_publish: Option<Instant>,
    builds: u64,
    build_ns_total: u64,
    capacity_core_micros: u32,
    logical_cpus: u32,
    owner_reserved_core_micros: u32,
    rapier_reserved_core_micros: u32,
    rapier_executor_workers: u32,
    compute_phase: Option<Arc<ComputePhase>>,
}

#[derive(Clone, Copy, Default)]
struct SampleCounters {
    bytes_in: u64,
    bytes_out: u64,
    datagrams_in: u64,
    datagrams_out: u64,
    steps: u64,
    timeline_counts: Option<[u64; PREPARATION_COUNT]>,
}

#[derive(Clone, Copy)]
struct PreviousSample {
    at: Instant,
    counters: SampleCounters,
    missed: u64,
}

impl MonitorTelemetry {
    /// Starts the endpoint when explicitly enabled. A parse or bind failure leaves telemetry
    /// off and logs one line; it never aborts server startup.
    pub(crate) fn start(
        config: &Config,
        rapier_reserved_cores: usize,
        rapier_executor_workers: usize,
        compute_phase: Option<Arc<ComputePhase>>,
    ) -> Option<Self> {
        let endpoint = endpoint_from_env()?;
        let log_ring = Arc::new(LogRing::new(LOG_CAPACITY));
        let _ = LOG_RING.set(log_ring.clone());
        let server = match sl_telemetry::TelemetryServer::start(endpoint) {
            Ok(server) => server,
            Err(error) => {
                crate::log(format!(
                    "monitor telemetry not started on {endpoint}: {error}"
                ));
                return None;
            }
        };
        crate::log(format!(
            "monitor telemetry on http://{}/v1/snapshot (read-only, loopback)",
            server.address()
        ));
        let capacity = sl_scheduler::CpuCapacity::detect_with_limitations().capacity;
        let rapier_micros = u32::try_from(rapier_reserved_cores)
            .unwrap_or(u32::MAX)
            .saturating_mul(1_000_000);
        Some(Self {
            server,
            log_ring,
            tick_histogram: Histogram::default(),
            frame_histogram: Histogram::default(),
            missed_total: 0,
            target_period: period_for(config.network.tickrate),
            cpu: CpuAccounting::default(),
            previous: None,
            origin: Instant::now(),
            started_unix_ms: None,
            last_publish: None,
            builds: 0,
            build_ns_total: 0,
            capacity_core_micros: capacity.core_micros,
            logical_cpus: u32::try_from(capacity.logical_cpus).unwrap_or(u32::MAX),
            owner_reserved_core_micros: 1_000_000,
            rapier_reserved_core_micros: rapier_micros,
            rapier_executor_workers: u32::try_from(rapier_executor_workers).unwrap_or(u32::MAX),
            compute_phase,
        })
    }

    /// One gameplay tick. Called only when the simulation block actually ran. Idle-mode ticks
    /// run at a reduced rate, so they are recorded but never counted as missed deadlines of the
    /// configured rate.
    pub(crate) fn note_game_tick(&mut self, duration: Duration, idle: bool) {
        self.tick_histogram.record(duration);
        if !idle && duration > self.target_period {
            self.missed_total = self.missed_total.saturating_add(1);
        }
    }

    /// One whole frame, for the frame row in the profiler tab.
    pub(crate) fn note_frame(&mut self, duration: Duration) {
        self.frame_histogram.record(duration);
    }

    /// Builds and publishes at most one snapshot per second.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn maybe_publish(
        &mut self,
        config: &Config,
        server_info: &admin::ServerInfo,
        players: &Players,
        session: &Session,
        world: &World,
        driver: &NetDriver,
        metrics: &Metrics,
        tick_runtime: Option<&TickRuntime>,
    ) {
        if self
            .last_publish
            .is_some_and(|last| last.elapsed() < PUBLISH_INTERVAL)
        {
            return;
        }
        self.target_period = period_for(server_info.tickrate);
        let previous = self.previous;
        let dt = previous.map(|previous| previous.at.elapsed().as_secs_f64());
        let missed_interval = self
            .missed_total
            .saturating_sub(previous.map_or(self.missed_total, |previous| previous.missed));
        let started = Instant::now();
        let (mut snapshot, counters) = self.build(
            config,
            server_info,
            players,
            session,
            world,
            driver,
            metrics,
            tick_runtime,
            previous,
            dt,
            missed_interval,
        );
        let build_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.builds = self.builds.saturating_add(1);
        self.build_ns_total = self.build_ns_total.saturating_add(build_ns);
        let elapsed_ns = u64::try_from(self.origin.elapsed().as_nanos())
            .unwrap_or(u64::MAX)
            .max(1);
        snapshot.telemetry = TelemetrySection {
            build_ns: Some(build_ns),
            builds_total: Some(self.builds),
            build_ns_total: Some(self.build_ns_total),
            overhead_percent: Some(self.build_ns_total as f64 / elapsed_ns as f64 * 100.0),
            ticks_instrumented: Some(self.tick_histogram.snapshot().count),
            schema: Some(format!("sl-telemetry/{}", sl_telemetry::SCHEMA_VERSION)),
        };
        self.server.publish(snapshot);
        self.last_publish = Some(Instant::now());
        self.previous = Some(PreviousSample {
            at: Instant::now(),
            counters,
            missed: self.missed_total,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        &mut self,
        config: &Config,
        server_info: &admin::ServerInfo,
        players: &Players,
        session: &Session,
        world: &World,
        driver: &NetDriver,
        metrics: &Metrics,
        tick_runtime: Option<&TickRuntime>,
        previous: Option<PreviousSample>,
        dt: Option<f64>,
        missed_interval: u64,
    ) -> (Snapshot, SampleCounters) {
        let tick = self.tick_histogram.snapshot();
        let frame = self.frame_histogram.snapshot();
        let cpu = self.cpu.sample();
        let dynamics = session.physics().and_then(|physics| physics.dynamics());
        let steps = dynamics.map(|dynamics| dynamics.step_counts());
        let steps_total = steps
            .map(|steps| steps.sequential.saturating_add(steps.parallel))
            .unwrap_or(0);
        let configured_runtime = runtime_mode_name(config.runtime.mode);
        let actual_runtime =
            tick_runtime.map_or(RuntimeMode::Sequential, TickRuntime::runtime_mode);
        let actual_runtime = runtime_mode_name(actual_runtime);
        let timeline = tick_runtime.map(TickRuntime::timeline_counts);
        let timeline_counts = timeline.as_deref().and_then(timeline_sample);
        let counters = SampleCounters {
            timeline_counts,
            bytes_in: metrics.bytes_in.get(),
            bytes_out: metrics.bytes_out.get(),
            datagrams_in: metrics.datagrams_in.get(),
            datagrams_out: metrics.datagrams_out.get(),
            steps: steps_total,
        };
        let previous_counters = previous.map(|previous| previous.counters);
        let rate =
            |current: u64, previous: Option<u64>| -> Option<f64> { rate(current, previous, dt) };

        let mut snapshot = Snapshot::empty();
        snapshot.generated_unix_ms = now_unix_ms();
        let uptime = server_info.started.elapsed();
        let started_unix_ms = stable_start_epoch(&mut self.started_unix_ms, now_unix_ms(), uptime);
        snapshot.server = ServerSection {
            pid: Some(std::process::id()),
            name: Some(server_info.server_name.clone()),
            version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            started_unix_ms,
            uptime_secs: Some(uptime.as_secs_f64()),
            target_tps: Some(f64::from(server_info.tickrate)),
            effective_target_tps: effective_target_tps(
                server_info.idle,
                server_info.tickrate,
                config.idle.idle_mode_tickrate,
            ),
            tickrate: Some(server_info.tickrate),
            actual_tps: Some(server_info.tps),
            idle: Some(server_info.idle),
            round_started: Some(session.round.started()),
            round_timer_secs: Some(i64::from(session.round.timer())),
            rounds_completed: Some(server_info.rounds),
            players: player_counts(players, server_info),
            runtime_mode: Some(actual_runtime.to_owned()),
            physics_backend: dynamics.map(|dynamics| backend_name(dynamics.physics_mode())),
        };

        let tick_samples = tick.count;
        let period_ns = self.target_period.as_nanos().min(u128::from(u64::MAX)) as u64;
        snapshot.overview.tick = TickSection {
            period_ns: Some(period_ns),
            mean_ns: (tick_samples > 0).then_some(tick.mean_ns),
            p50_ns: (tick_samples > 0).then_some(tick.p50_ns),
            p95_ns: (tick_samples > 0).then_some(tick.p95_ns),
            p99_ns: (tick_samples > 0).then_some(tick.p99_ns),
            max_ns: (tick_samples > 0).then_some(tick.max_ns),
            samples: Some(tick_samples),
            missed_deadlines: Some(missed_interval),
            missed_deadlines_total: Some(self.missed_total),
            source: Some("telemetry histogram (bucket upper bounds)".into()),
        };
        snapshot.overview.cpu = Some(cpu.clone());
        let rss = process_memory();
        snapshot.overview.memory = Some(sl_telemetry::MemorySummary {
            rss_bytes: rss.0,
            working_set_bytes: rss.1,
        });
        snapshot.overview.missed_deadlines = Some(missed_interval);
        snapshot.overview.missed_deadlines_total = Some(self.missed_total);
        let ingress = rate(counters.bytes_in, previous_counters.map(|c| c.bytes_in));
        let egress = rate(counters.bytes_out, previous_counters.map(|c| c.bytes_out));
        snapshot.overview.ingress_bytes_per_sec = ingress;
        snapshot.overview.egress_bytes_per_sec = egress;

        snapshot.runtime = Some(RuntimeSection {
            mode: Some(actual_runtime.to_owned()),
            mode_requested: Some(configured_runtime.to_owned()),
            worker_pool: Some(tick_runtime.is_some()),
            target_rate: Some(server_info.tickrate),
            scheduler_decision: None,
        });

        let budget = BudgetSection {
            capacity_core_micros: Some(self.capacity_core_micros),
            owner_reserved_core_micros: Some(self.owner_reserved_core_micros),
            rapier_reserved_core_micros: Some(self.rapier_reserved_core_micros),
            worker_capacity_core_micros: Some(
                self.capacity_core_micros
                    .saturating_sub(self.owner_reserved_core_micros)
                    .saturating_sub(if cfg!(feature = "network-thread-experiment") {
                        1_000_000
                    } else {
                        0
                    })
                    .saturating_sub(self.rapier_reserved_core_micros),
            ),
            gameplay_workers_requested: Some(
                u32::try_from(config.runtime.workers).unwrap_or(u32::MAX),
            ),
            logical_cpus: Some(self.logical_cpus),
            rapier_workers: Some(self.rapier_executor_workers),
            rapier_workers_requested: Some(
                u32::try_from(config.runtime.rapier_workers).unwrap_or(u32::MAX),
            ),
            phase_aware_cpu: Some(config.runtime.phase_aware_cpu),
            compute_phase_owner: self.compute_phase.as_ref().map(|phase| {
                match phase.owner() {
                    ComputePhaseOwner::Idle => "idle",
                    ComputePhaseOwner::Gameplay => "Gameplay",
                    ComputePhaseOwner::Rapier => "Rapier",
                }
                .to_owned()
            }),
            tick_budget_ns: Some(period_ns),
        };
        let mut pool_bytes = None;
        if let Some(runtime) = tick_runtime {
            let runtime_metrics = runtime.metrics();
            let stats = &runtime_metrics.pool;
            let mut budget = budget;
            // TickRuntime sees capacity after the network reservation; show the original
            // capacity alongside the separate reservation in Monitor.
            budget.capacity_core_micros =
                Some(runtime_metrics.capacity_core_micros.saturating_add(
                    if cfg!(feature = "network-thread-experiment") {
                        1_000_000
                    } else {
                        0
                    },
                ));
            budget.owner_reserved_core_micros = Some(runtime_metrics.owner_reserved_core_micros);
            budget.rapier_reserved_core_micros = Some(runtime_metrics.rapier_reserved_core_micros);
            budget.worker_capacity_core_micros = Some(runtime_metrics.worker_capacity_core_micros);
            let decision = runtime_metrics
                .last_decision
                .as_ref()
                .map(|value| format!("{value:?}"));
            if let Some(section) = snapshot.runtime.as_mut() {
                section.scheduler_decision = decision.clone();
            }
            pool_bytes = Some(stats.queued_bytes as u64);
            snapshot.workers = Some(WorkersSection {
                mode: Some(runtime_mode_name(runtime.runtime_mode()).to_owned()),
                pool: PoolSection {
                    total: Some(stats.workers_total as u64),
                    active: Some(stats.workers_active as u64),
                    parked: Some(stats.workers_parked as u64),
                    waiting: None,
                    quota: Some(stats.active_worker_budget as u64),
                    in_flight: Some(stats.tasks_in_flight as u64),
                    queue_depth: Some(stats.queue_depth as u64),
                    queued_bytes: Some(stats.queued_bytes as u64),
                    queue_byte_budget: Some(stats.queue_byte_budget as u64),
                    tasks_submitted: Some(stats.tasks_submitted),
                    tasks_executed: Some(stats.tasks_executed),
                    tasks_rejected: Some(stats.tasks_rejected),
                    tasks_failed: Some(stats.tasks_failed),
                    overloads: Some(stats.overloads),
                    inline_executions: Some(stats.inline_executions),
                    nested_tasks: Some(stats.nested_tasks),
                    steals: Some(stats.steals),
                    failed_steals: Some(stats.failed_steals),
                    queue_wait_ns_total: Some(stats.queue_wait_ns_total),
                    execution_ns_total: Some(stats.execution_ns_total),
                    worker_execution_ns_total: Some(stats.worker_execution_ns_total),
                    inline_execution_ns_total: Some(stats.inline_execution_ns_total),
                    scope_join_ns_total: Some(stats.scope_join_ns_total),
                    scope_joins: Some(stats.scope_joins),
                    worker_occupied_ns: stats.worker_occupied_ns.clone(),
                    worker_occupied_ns_total: Some(stats.worker_occupied_ns_total),
                    worker_idle_ns_total: Some(stats.worker_idle_ns_total),
                },
                owner: OwnerSection {
                    cpu_percent: cpu.owner_percent,
                    cpu_ns_total: cpu.owner_cpu_ns_total,
                    wait_percent: cpu.owner_wait_percent,
                    assist_chunks: Some(runtime_metrics.owner_assist_chunks),
                    assist_ns: Some(runtime_metrics.owner_assist_ns),
                    barrier_wait_ns: Some(runtime_metrics.owner_barrier_wait_ns),
                    barriers: Some(runtime_metrics.owner_barriers),
                },
                budget,
                fallback: FallbackSection {
                    total: Some(runtime.fallback_batches()),
                    small_input: Some(runtime_metrics.fallback_small),
                    timeline: Some(runtime_metrics.fallback_timeline),
                    admission: Some(runtime_metrics.fallback_admission),
                    compute_phase_busy: Some(runtime_metrics.fallback_compute_phase),
                    deferred_emergency: Some(runtime_metrics.deferred_emergency),
                    deferred_budget: Some(runtime_metrics.deferred_budget),
                    deferred_other: Some(runtime_metrics.deferred_other),
                    worker_control: Some(runtime_metrics.fallback_worker_control),
                    undeclared_access: Some(runtime_metrics.fallback_access),
                    submission: Some(runtime_metrics.fallback_submission),
                    queue_full: Some(runtime_metrics.fallback_queue_full),
                    byte_budget: Some(runtime_metrics.fallback_bytes),
                    shutdown: Some(runtime_metrics.fallback_shutdown),
                    other_submission: Some(runtime_metrics.fallback_other_submission),
                    scope_failure: Some(runtime_metrics.fallback_scope),
                    measured_cost: Some(runtime_metrics.fallback_cost),
                },
                motor_eligibility: Some(MotorEligibilitySection {
                    trace_enabled: Some(runtime_metrics.motor_gates[0]),
                    physics_unavailable: Some(runtime_metrics.motor_gates[1]),
                    candidate_threshold: Some(runtime_metrics.motor_gates[2]),
                    no_eligible_inputs: Some(runtime_metrics.motor_gates[3]),
                    eligible_threshold: Some(runtime_metrics.motor_gates[4]),
                    ready: Some(runtime_metrics.motor_gates[5]),
                    candidates: Some(runtime_metrics.motor_candidates),
                    eligible: Some(runtime_metrics.motor_eligible),
                }),
                last_decision: decision,
            });
        } else {
            snapshot.workers = Some(WorkersSection {
                mode: Some(actual_runtime.to_owned()),
                pool: PoolSection {
                    total: Some(0),
                    ..PoolSection::default()
                },
                budget,
                ..WorkersSection::default()
            });
            snapshot.note(
                "workers.pool",
                if config.runtime.mode == RuntimeMode::Sequential {
                    "runtime.mode is sequential; no scoped worker pool exists"
                } else {
                    "configured worker runtime unavailable; owner executes preparation sequentially"
                },
            );
        }

        if let Some(dynamics) = dynamics {
            let profile = dynamics.step_profile();
            let profile_any = profile.update != Duration::ZERO
                || profile.collision != Duration::ZERO
                || profile.broad_phase != Duration::ZERO
                || profile.narrow_phase != Duration::ZERO
                || profile.solver != Duration::ZERO;
            let decision = dynamics.physics_decision();
            let costs = dynamics.physics_costs();
            let counts = steps.unwrap_or_default();
            let bodies = dynamics.profiling_enabled().then(|| dynamics.body_census());
            let colliders = session
                .physics()
                .map_or(0, |physics| physics.instances().len());
            snapshot.physics = Some(PhysicsSection {
                backend: Some(backend_name(dynamics.physics_mode())),
                rapier_workers: Some(
                    u32::try_from(dynamics.physics_mode().workers()).unwrap_or(u32::MAX),
                ),
                step_rate_hz: rate(steps_total, previous_counters.map(|c| c.steps)),
                steps_total: Some(steps_total),
                sequential_steps: Some(counts.sequential),
                parallel_steps: Some(counts.parallel),
                active_bodies: bodies.map(|(active, _, _)| active as u64),
                sleeping_bodies: bodies.map(|(_, sleeping, _)| sleeping as u64),
                kinematic_bodies: bodies.map(|(_, _, kinematic)| kinematic as u64),
                moving_kinematic: None,
                colliders: Some(colliders as u64),
                broad_phase_ns: profile_any.then(|| duration_ns(profile.broad_phase)),
                narrow_phase_ns: profile_any.then(|| duration_ns(profile.narrow_phase)),
                solver_ns: profile_any.then(|| duration_ns(profile.solver)),
                ccd_ns: profile_any.then(|| duration_ns(profile.ccd)),
                collision_ns: profile_any.then(|| duration_ns(profile.collision)),
                update_ns: profile_any.then(|| duration_ns(profile.update)),
                contact_pairs: profile_any.then_some(profile.contact_pairs as u64),
                profile_source: profile_any.then(|| "last Rapier step (physics-profiler)".into()),
                decision: decision.map(|decision| PhysicsDecisionSection {
                    backend: Some(format!("{:?}", decision.backend)),
                    rate: Some(format!("{:?}", decision.rate)),
                    reason: Some(format!("{:?}", decision.reason)),
                    changed: Some(decision.changed),
                    sequential_cost_ns: costs.map(|costs| duration_ns(costs.sequential)),
                    parallel_cost_ns: costs.map(|costs| duration_ns(costs.parallel)),
                    sequential_samples: costs.map(|costs| costs.sequential_samples as u64),
                    parallel_samples: costs.map(|costs| costs.parallel_samples as u64),
                    cpu_budget_ns: None,
                }),
                grenades: None,
                scp018: None,
            });
            if bodies.is_none() {
                snapshot.note(
                    "physics.bodies",
                    "body census is enabled with Rapier profiling",
                );
            }
            if !profile_any {
                snapshot.note(
                    "physics.stages",
                    "build with physics-profiler and set SLRUSTED_RAPIER_PROFILE=1 to collect Rapier stage timers",
                );
            }
            snapshot.note(
                "physics.projectiles",
                "grenade and SCP-018 per-kind counters are not exposed by Session",
            );
            snapshot.note(
                "physics.budget",
                "the physics CPU budget is owned by TickRuntime and is not yet published",
            );
        } else {
            snapshot.note("physics", "this server has no dynamics world");
        }

        let transport_snapshot = driver.transport_snapshot();
        let (send_datagrams, send_bytes) = (transport_snapshot.datagrams, transport_snapshot.bytes);
        let reliable_bytes = transport_snapshot.reliable_bytes;
        let send = driver.mirror.last_send_stats();
        let replication = world.replication_stats();
        snapshot.network = Some(NetworkSection {
            transport: Some(network_transport(driver)),
            bytes_in_total: Some(counters.bytes_in),
            bytes_out_total: Some(counters.bytes_out),
            datagrams_in_total: Some(counters.datagrams_in),
            datagrams_out_total: Some(counters.datagrams_out),
            ingress_bytes_per_sec: ingress,
            egress_bytes_per_sec: egress,
            packets_in_per_sec: rate(
                counters.datagrams_in,
                previous_counters.map(|c| c.datagrams_in),
            ),
            packets_out_per_sec: rate(
                counters.datagrams_out,
                previous_counters.map(|c| c.datagrams_out),
            ),
            // Virtual dummies and the local host are not UDP peers; `real` is the network
            // player count. The metrics gauge is kept for the Prometheus fallback.
            connections: Some(snapshot.server.players.real.map_or(0, u64::from)),
            reliable_bytes: Some(reliable_bytes as u64),
            effective_acks_total: Some(transport_snapshot.effective_acks),
            reliable_retransmits_total: Some(transport_snapshot.reliable_retransmits),
            reliable_messages_total: None,
            unreliable_messages_total: None,
            send_queue_datagrams: Some(send_datagrams as u64),
            send_queue_bytes: Some(send_bytes as u64),
            pending_requests: Some(transport_snapshot.pending_requests as u64),
            replication_volume: (send.tick > 0).then_some(ReplicationVolume {
                visibility_rebuilds: Some(world.visibility_rebuilds()),
                states: Some(replication.states as u64),
                entity_states: Some(send.entity_states),
                payload_bytes: Some(replication.payload_bytes as u64),
                packed_bytes: Some(replication.packed_bytes as u64),
                shared_states: Some(replication.shared_states as u64),
                uncached_states: Some(replication.uncached_states as u64),
                batches: Some(send.batches),
                batch_bytes: Some(send.batch_bytes),
            }),
            replication: None,
            serialization: None,
        });
        snapshot.note(
            "network.reliable_split",
            "sl-metrics counts datagrams, not reliable/unreliable message kinds",
        );
        snapshot.note(
            "network.replication",
            "replication and serialization phases are not exposed as metrics probes",
        );

        let (rss_bytes, working_set_bytes) = process_memory();
        #[allow(unused_mut)]
        let mut memory = MemorySection {
            rss_bytes,
            working_set_bytes,
            physics_bytes: None,
            network_buffers_bytes: Some((send_bytes as u64).saturating_add(reliable_bytes as u64)),
            worker_queue_bytes: pool_bytes,
            packed_cache_bytes: Some(world.packed_cache_bytes() as u64),
            ..MemorySection::default()
        };
        #[cfg(feature = "profiling")]
        {
            let allocation = sl_profiling::allocation_snapshot();
            memory.allocator_active = Some(allocation.active());
            memory.allocator_scope = Some(allocation.census.to_owned());
            if allocation.active() {
                memory.rust_live_bytes = Some(allocation.live_bytes);
                memory.rust_allocations = Some(allocation.allocations);
                memory.rust_deallocations = Some(allocation.deallocations);
            } else {
                snapshot.note(
                    "memory.rust",
                    "profiling feature is compiled in, but the counting allocator is not installed",
                );
            }
        }
        #[cfg(not(feature = "profiling"))]
        snapshot.note(
            "memory.rust",
            "live Rust allocations need a build with the profiling feature and the counting allocator",
        );
        snapshot.note(
            "memory.physics",
            "Rapier arena and contact-graph memory is not measured",
        );
        snapshot.memory = Some(memory);

        snapshot.gameplay = Some(GameplaySection {
            systems: timeline.as_ref().map_or_else(Vec::new, |items| {
                items
                    .iter()
                    .enumerate()
                    .map(|(index, (id, name, count))| SystemRow {
                        id: Some(*id),
                        name: (*name).to_owned(),
                        rate_hz: None, // These clocks are event-driven, not periodic.
                        observed_hz: rate(
                            *count,
                            previous_counters
                                .and_then(|sample| sample.timeline_counts)
                                .and_then(|values| values.get(index).copied()),
                        ),
                        last_due_unix_ms: None,
                    })
                    .collect()
            }),
            source: timeline
                .as_ref()
                .map(|_| "event deliveries per wall second".to_owned()),
            ..GameplaySection::default()
        });
        if timeline.is_none() {
            snapshot.note(
                "gameplay.timeline",
                "sequential mode has no TickRuntime preparation clocks",
            );
        }
        snapshot.note(
            "gameplay.costs",
            "per-subsystem exact costs need the profiling collector; frame probes are under Profiler",
        );

        let mut rows = Vec::new();
        if tick_samples > 0 {
            rows.push(histogram_row(
                "game_tick",
                Some("gameplay"),
                "telemetry histogram",
                tick.mean_ns,
                tick.p50_ns,
                tick.p95_ns,
                tick.p99_ns,
                tick.max_ns,
                tick_samples,
                Some(self.missed_total),
            ));
        }
        if frame.count > 0 {
            rows.push(histogram_row(
                "frame",
                Some("main-loop"),
                "telemetry histogram",
                frame.mean_ns,
                frame.p50_ns,
                frame.p95_ns,
                frame.p99_ns,
                frame.max_ns,
                frame.count,
                None,
            ));
        }
        if metrics.enabled() {
            for (probe, snapshot) in metrics.histograms() {
                if matches!(probe, Probe::GameTick | Probe::Frame) || snapshot.count == 0 {
                    continue;
                }
                rows.push(histogram_row(
                    probe.name(),
                    Some("frame"),
                    "metrics histogram",
                    snapshot.mean_ns,
                    snapshot.p50_ns,
                    snapshot.p95_ns,
                    snapshot.p99_ns,
                    snapshot.max_ns,
                    snapshot.count,
                    None,
                ));
            }
        }
        snapshot.note(
            "workers.budget",
            "budget reflects detected capacity and startup reservations; the runtime log records any Rapier cap",
        );
        if let Some(workers) = snapshot.workers.as_ref() {
            let pool = &workers.pool;
            if let Some(total) = pool.worker_execution_ns_total
                && total > 0
            {
                rows.push(total_row(
                    "worker_execution",
                    "runtime",
                    total,
                    pool.tasks_executed,
                ));
            }
            if let Some(total) = pool.inline_execution_ns_total
                && total > 0
            {
                rows.push(total_row(
                    "inline_execution",
                    "runtime",
                    total,
                    pool.inline_executions,
                ));
            }
            if let Some(total) = pool.scope_join_ns_total
                && total > 0
            {
                rows.push(total_row("scope_join", "runtime", total, pool.scope_joins));
            }
        }
        if let Some(physics) = snapshot.physics.as_ref()
            && physics.profile_source.is_some()
        {
            for (name, value) in [
                ("rapier_broad_phase", physics.broad_phase_ns),
                ("rapier_narrow_phase", physics.narrow_phase_ns),
                ("rapier_solver", physics.solver_ns),
            ] {
                if let Some(value) = value.filter(|value| *value > 0) {
                    rows.push(last_step_row(name, value));
                }
            }
        }
        snapshot.profiler = Some(ProfilerSection {
            rows,
            window_ns: dt.map(|seconds| (seconds * 1e9) as u64),
            note: Some(
                "histogram percentiles are bucket upper bounds; worker and Rapier rows are single cumulative or last-step totals"
                    .into(),
            ),
        });

        snapshot.logs = self.log_ring.snapshot();
        (snapshot, counters)
    }
}

fn network_transport(_driver: &NetDriver) -> sl_telemetry::schema::NetworkTransportSection {
    #[cfg(feature = "network-thread-experiment")]
    {
        let s = _driver.stats();
        let sat = |v| u64::try_from(v).unwrap_or(u64::MAX);
        sl_telemetry::schema::NetworkTransportSection {
            mode: Some("Network Thread".into()),
            state: Some(
                if s.failed {
                    "failed"
                } else if s.stopped {
                    "stopped"
                } else if s.shutting_down {
                    "shutting down"
                } else {
                    "running"
                }
                .into(),
            ),
            cpu_ns_total: s.cpu_ns,
            cpu_sample_wall_ns: s.cpu_sample_wall_ns,
            work_wall_ns_total: Some(sat(s.work_ns)),
            wait_wall_ns_total: Some(sat(s.wait_ns)),
            command_messages: Some(s.commands as u64),
            command_bytes: Some(s.command_bytes as u64),
            event_messages: Some(s.events as u64),
            event_bytes: Some(s.event_bytes as u64),
            in_flight_messages: Some(s.in_flight_commands as u64),
            in_flight_bytes: Some(s.in_flight_command_bytes as u64),
            command_latency_ns_total: Some(sat(s.command_latency_ns)),
            event_latency_ns_total: Some(sat(s.event_latency_ns)),
            commands_processed: Some(s.commands_processed),
            events_processed: Some(s.events_processed),
            stale_commands: Some(s.stale_commands),
            overflows: Some(s.overflows),
            reserved_core_micros: Some(1_000_000),
        }
    }
    #[cfg(not(feature = "network-thread-experiment"))]
    {
        sl_telemetry::schema::NetworkTransportSection {
            mode: Some("Sequential".into()),
            reserved_core_micros: Some(0),
            ..Default::default()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn histogram_row(
    name: &str,
    category: Option<&str>,
    source: &str,
    mean: u64,
    p50: u64,
    p95: u64,
    p99: u64,
    max: u64,
    samples: u64,
    deadline_misses: Option<u64>,
) -> ProfilerRow {
    ProfilerRow {
        name: name.to_owned(),
        category: category.map(str::to_owned),
        source: Some(source.to_owned()),
        samples: Some(samples),
        mean_ns: Some(mean),
        p50_ns: Some(p50),
        p95_ns: Some(p95),
        p99_ns: Some(p99),
        max_ns: Some(max),
        total_ns: Some(mean.saturating_mul(samples)),
        unit: Some("wall".into()),
        parallel: None,
        deadline_misses,
    }
}

fn total_row(name: &str, source: &str, total: u64, samples: Option<u64>) -> ProfilerRow {
    ProfilerRow {
        name: name.to_owned(),
        category: Some("scheduler".into()),
        source: Some(source.to_owned()),
        samples,
        mean_ns: samples
            .filter(|samples| *samples > 0)
            .map(|samples| total / samples),
        p50_ns: None,
        p95_ns: None,
        p99_ns: None,
        max_ns: None,
        total_ns: Some(total),
        unit: Some("wall".into()),
        parallel: None,
        deadline_misses: None,
    }
}

fn last_step_row(name: &str, value: u64) -> ProfilerRow {
    ProfilerRow {
        name: name.to_owned(),
        category: Some("physics".into()),
        source: Some("last-step".into()),
        samples: Some(1),
        mean_ns: Some(value),
        p50_ns: Some(value),
        p95_ns: Some(value),
        p99_ns: Some(value),
        max_ns: Some(value),
        total_ns: Some(value),
        unit: Some("wall".into()),
        parallel: None,
        deadline_misses: None,
    }
}

fn player_counts(
    players: &Players,
    server_info: &admin::ServerInfo,
) -> sl_telemetry::PlayersSection {
    let connections = players.connections().len();
    let dummies = players.dummies().len();
    let host = usize::from(players.host().is_some());
    let real = connections.saturating_sub(dummies).saturating_sub(host);
    sl_telemetry::PlayersSection {
        connected: Some(u64_to_u32(connections as u64)),
        real: Some(u64_to_u32(real as u64)),
        dummies: Some(u64_to_u32(dummies as u64)),
        host: Some(u64_to_u32(host as u64)),
        max: Some(server_info.max_players),
    }
}

fn u64_to_u32(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn rate(current: u64, previous: Option<u64>, dt: Option<f64>) -> Option<f64> {
    let previous = previous?;
    let dt = dt?;
    if current < previous || !dt.is_finite() || dt <= 0.0 {
        return None;
    }
    Some((current - previous) as f64 / dt)
}

fn duration_ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn period_for(tickrate: u32) -> Duration {
    let rate = tickrate.max(1);
    Duration::from_secs_f64(1.0 / f64::from(rate))
}

fn runtime_mode_name(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::Sequential => "sequential",
        RuntimeMode::Fixed => "fixed",
        RuntimeMode::Auto => "auto",
        RuntimeMode::BoundedHybrid => "bounded_hybrid",
    }
}

fn backend_name(mode: PhysicsMode) -> String {
    match mode {
        PhysicsMode::Sequential => "sequential".into(),
        PhysicsMode::Parallel { workers } => format!("parallel:{workers}"),
    }
}

/// RSS on Unix, working set on Windows. The pair is always `(rss, working_set)`.
fn process_memory() -> (Option<u64>, Option<u64>) {
    let bytes = crate::process_resident_bytes();
    if cfg!(windows) {
        (None, bytes)
    } else {
        (bytes, None)
    }
}

/// Reads the endpoint from the explicit opt-in environment variable.
fn endpoint_from_env() -> Option<std::net::SocketAddr> {
    let value = std::env::var("SLRUSTED_MONITOR_TELEMETRY").ok()?;
    let value = value.trim();
    if value.is_empty()
        || matches!(
            value.to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    {
        return None;
    }
    let address = if matches!(value.to_ascii_lowercase().as_str(), "1" | "on" | "true") {
        DEFAULT_ENDPOINT
    } else {
        value
    };
    match address.parse::<std::net::SocketAddr>() {
        Ok(address) if address.ip().is_loopback() => Some(address),
        Ok(_) => {
            crate::log("monitor telemetry refused: the endpoint must be loopback");
            None
        }
        Err(error) => {
            crate::log(format!(
                "monitor telemetry refused: {address:?} is not a socket address ({error})"
            ));
            None
        }
    }
}

// ---------------------------------------------------------------------------------------------
// CPU clocks
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct CpuAccounting {
    last: Option<(Instant, Option<u64>, Option<u64>)>,
}

impl CpuAccounting {
    fn sample(&mut self) -> sl_telemetry::ProcessCpuSection {
        let now = Instant::now();
        let process = process_cpu_ns();
        let owner = thread_cpu_ns();
        let mut section = sl_telemetry::ProcessCpuSection {
            process_cpu_ns_total: process,
            owner_cpu_ns_total: owner,
            clock_source: Some(cpu_clock_source().to_owned()),
            ..Default::default()
        };
        if let Some((last_at, last_process, last_owner)) = self.last {
            let wall_ns = now.saturating_duration_since(last_at).as_nanos();
            if wall_ns > 0 {
                section.interval_ns = Some(wall_ns.min(u128::from(u64::MAX)) as u64);
                let wall = wall_ns as f64;
                if let (Some(current), Some(previous)) = (process, last_process) {
                    section.process_percent =
                        Some((current.saturating_sub(previous)) as f64 / wall * 100.0);
                }
                if let (Some(current), Some(previous)) = (owner, last_owner) {
                    let percent = (current.saturating_sub(previous)) as f64 / wall * 100.0;
                    section.owner_percent = Some(percent);
                    section.owner_wait_percent = Some((100.0 - percent).clamp(0.0, 100.0));
                }
            }
        }
        self.last = Some((now, process, owner));
        section
    }
}

fn cpu_clock_source() -> &'static str {
    if cfg!(windows) {
        "GetThreadTimes/GetProcessTimes"
    } else if cfg!(target_os = "linux") {
        "/proc/self/stat (process); thread CPU unavailable"
    } else {
        "unavailable"
    }
}

#[cfg(windows)]
mod win_cpu {
    #[repr(C)]
    pub(super) struct FileTime {
        pub(super) low: u32,
        pub(super) high: u32,
    }

    impl FileTime {
        pub(super) fn ns(self) -> u64 {
            ((u64::from(self.high) << 32) | u64::from(self.low)).saturating_mul(100)
        }
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub(super) fn GetCurrentProcess() -> isize;
        pub(super) fn GetCurrentThread() -> isize;
        pub(super) fn GetProcessTimes(
            process: isize,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        pub(super) fn GetThreadTimes(
            thread: isize,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }
}

#[cfg(windows)]
fn process_cpu_ns() -> Option<u64> {
    let mut creation = win_cpu::FileTime { low: 0, high: 0 };
    let mut exit = win_cpu::FileTime { low: 0, high: 0 };
    let mut kernel = win_cpu::FileTime { low: 0, high: 0 };
    let mut user = win_cpu::FileTime { low: 0, high: 0 };
    let ok = unsafe {
        win_cpu::GetProcessTimes(
            win_cpu::GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    (ok != 0).then(|| kernel.ns().saturating_add(user.ns()))
}

#[cfg(windows)]
fn thread_cpu_ns() -> Option<u64> {
    let mut creation = win_cpu::FileTime { low: 0, high: 0 };
    let mut exit = win_cpu::FileTime { low: 0, high: 0 };
    let mut kernel = win_cpu::FileTime { low: 0, high: 0 };
    let mut user = win_cpu::FileTime { low: 0, high: 0 };
    let ok = unsafe {
        win_cpu::GetThreadTimes(
            win_cpu::GetCurrentThread(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    (ok != 0).then(|| kernel.ns().saturating_add(user.ns()))
}

#[cfg(not(windows))]
fn process_cpu_ns() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
        let close = stat.rfind(')')?;
        let fields: Vec<&str> = stat[close + 1..].split_whitespace().collect();
        let user: u64 = fields.get(11)?.parse().ok()?;
        let system: u64 = fields.get(12)?.parse().ok()?;
        // Linux USER_HZ is 100 on every supported mainstream configuration.
        Some(user.saturating_add(system).saturating_mul(10_000_000))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(not(windows))]
fn thread_cpu_ns() -> Option<u64> {
    None
}

/// Capture once; recomputing mixes adjustable wall time and monotonic uptime.
fn stable_start_epoch(
    cached: &mut Option<Option<u64>>,
    now: Option<u64>,
    uptime: Duration,
) -> Option<u64> {
    *cached.get_or_insert_with(|| {
        now.map(|value| value.saturating_sub(u64::try_from(uptime.as_millis()).unwrap_or(u64::MAX)))
    })
}

/// IdleMode::gameplay_due uses -1 for an uncapped idle cadence.
fn effective_target_tps(idle: bool, normal: u32, idle_rate: i16) -> Option<f64> {
    if !idle {
        Some(f64::from(normal))
    } else if idle_rate == -1 {
        None
    } else {
        Some(f64::from(idle_rate.max(1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_sample_preserves_all_preparation_counters() {
        let rows: Vec<_> = (0..PREPARATION_COUNT)
            .map(|i| (i as u32, "test", i as u64 + 10))
            .collect();
        let sample = timeline_sample(&rows).expect("all preparation counters fit");
        assert_eq!(sample[0], 10);
        assert_eq!(sample[PREPARATION_COUNT - 1], 18);
        assert!(timeline_sample(&rows[..rows.len() - 1]).is_none());
    }

    #[test]
    fn one_tick_instrumentation_is_well_below_a_millisecond() {
        let histogram = Histogram::default();
        let iterations = 100_000u32;
        let started = Instant::now();
        for _ in 0..iterations {
            histogram.record(Duration::from_micros(500));
        }
        let per_record_ns = started.elapsed().as_nanos() / u128::from(iterations);
        // Debug builds are much slower than release. Even this generous bound shows the
        // per-tick record is a tiny fraction of a 16.7 ms tick.
        println!("histogram record: {per_record_ns} ns/tick");
        assert!(per_record_ns < 10_000, "{per_record_ns} ns per record");
        assert_eq!(histogram.snapshot().count, u64::from(iterations));
    }

    #[test]
    fn start_epoch_is_stable_across_clock_and_rounding_changes() {
        let mut cached = None;
        assert_eq!(
            stable_start_epoch(&mut cached, Some(10_000), Duration::from_millis(100)),
            Some(9_900)
        );
        assert_eq!(
            stable_start_epoch(&mut cached, Some(11_002), Duration::from_millis(1_100)),
            Some(9_900)
        );
        assert_eq!(
            stable_start_epoch(&mut cached, Some(5_000), Duration::from_millis(2_100)),
            Some(9_900)
        );
    }

    #[test]
    fn effective_rate_matches_idle_scheduler() {
        assert_eq!(effective_target_tps(false, 60, 1), Some(60.0));
        assert_eq!(effective_target_tps(true, 60, 1), Some(1.0));
        assert_eq!(effective_target_tps(true, 60, 0), Some(1.0));
        assert_eq!(effective_target_tps(true, 60, -1), None);
    }

    #[test]
    fn event_rate_requires_a_valid_previous_sample() {
        assert_eq!(rate(3, None, Some(1.0)), None);
        assert_eq!(rate(1, Some(3), Some(1.0)), None);
        assert_eq!(rate(3, Some(1), Some(0.5)), Some(4.0));
    }

    #[test]
    fn period_is_none_never_zero() {
        assert_eq!(period_for(0), Duration::from_secs(1));
        let period = period_for(60).as_nanos();
        assert!(
            (16_666_666..=16_666_667).contains(&period),
            "unexpected period {period} ns"
        );
    }
}
