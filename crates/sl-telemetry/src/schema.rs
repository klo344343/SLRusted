//! The versioned snapshot exchanged between a running SLRusted server and `sl-monitor`.
//!
//! Every measurement is optional. `None` means *not measured by this build or this server
//! configuration*, never zero. A zero is only sent when the server actually observed zero.
//! That rule is what lets the monitor print `N/A` instead of inventing a value.
//!
//! All durations are nanoseconds of wall time unless a field says `cpu`. Wall and CPU time are
//! deliberately separate: a worker holding a task while it waits is occupied, not running, and
//! the owner barrier is wall time, not CPU time.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Bumped on an incompatible field change. The monitor tolerates unknown fields and older
/// snapshots because every section is optional.
pub const SCHEMA_VERSION: u32 = 1;

/// The whole diagnostic snapshot. Sections are optional because a server may not have the
/// relevant runtime, feature or measurement compiled in.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub schema_version: u32,
    /// Wall-clock milliseconds since the Unix epoch when the server built this snapshot.
    pub generated_unix_ms: Option<u64>,
    pub server: ServerSection,
    pub overview: OverviewSection,
    pub runtime: Option<RuntimeSection>,
    pub workers: Option<WorkersSection>,
    pub gameplay: Option<GameplaySection>,
    pub physics: Option<PhysicsSection>,
    pub network: Option<NetworkSection>,
    pub memory: Option<MemorySection>,
    pub profiler: Option<ProfilerSection>,
    /// Bounded ring of the most recent server console lines, oldest first.
    pub logs: Vec<LogEntry>,
    /// Why a section or a single value is unavailable. Keys are stable, human-readable paths
    /// such as `workers.occupied` or `network.reliable_split`.
    pub notes: BTreeMap<String, String>,
    pub telemetry: TelemetrySection,
}

impl Snapshot {
    pub fn empty() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            ..Self::default()
        }
    }

    /// Records an unavailable measurement with its reason. Duplicate keys keep the first text.
    pub fn note(&mut self, key: impl Into<String>, text: impl Into<String>) {
        self.notes.entry(key.into()).or_insert_with(|| text.into());
    }
}

/// Identity, configuration and uptime of the server process.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerSection {
    pub pid: Option<u32>,
    pub name: Option<String>,
    pub version: Option<String>,
    /// Unix milliseconds of process start, when the platform exposes it.
    pub started_unix_ms: Option<u64>,
    pub uptime_secs: Option<f64>,
    /// Configured simulation/network rate (`ServerStatic.ServerTickrate`).
    pub target_tps: Option<f64>,
    /// Current gameplay target; absent when unknown or idle is uncapped.
    pub effective_target_tps: Option<f64>,
    /// The same value as an integer, for display.
    pub tickrate: Option<u32>,
    /// Completed gameplay ticks in the trailing real-time second.
    pub actual_tps: Option<f64>,
    pub idle: Option<bool>,
    pub round_started: Option<bool>,
    pub round_timer_secs: Option<i64>,
    pub rounds_completed: Option<u32>,
    pub players: PlayersSection,
    /// `sequential`, `fixed`, `auto` or `bounded_hybrid`.
    pub runtime_mode: Option<String>,
    /// `sequential` or `parallel:<workers>`.
    pub physics_backend: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayersSection {
    /// Every connection, including the local host and dummies.
    pub connected: Option<u32>,
    /// Network players, excluding the local host and dummies.
    pub real: Option<u32>,
    pub dummies: Option<u32>,
    /// The local host connection, when present.
    pub host: Option<u32>,
    pub max: Option<u32>,
}

/// The at-a-glance page. Rates are computed by the server over its own sample interval.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverviewSection {
    pub tick: TickSection,
    pub cpu: Option<ProcessCpuSection>,
    pub memory: Option<MemorySummary>,
    pub missed_deadlines: Option<u64>,
    pub missed_deadlines_total: Option<u64>,
    pub ingress_bytes_per_sec: Option<f64>,
    pub egress_bytes_per_sec: Option<f64>,
}

/// Gameplay tick latency. Percentiles come from a fixed log-spaced histogram; `samples` is the
/// number of ticks observed since the server started.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TickSection {
    pub period_ns: Option<u64>,
    pub mean_ns: Option<u64>,
    pub p50_ns: Option<u64>,
    pub p95_ns: Option<u64>,
    pub p99_ns: Option<u64>,
    pub max_ns: Option<u64>,
    pub samples: Option<u64>,
    /// Ticks in the sampling interval whose gameplay block exceeded `period_ns`.
    pub missed_deadlines: Option<u64>,
    pub missed_deadlines_total: Option<u64>,
    /// Where the numbers came from, e.g. `telemetry histogram` or `metrics histogram`.
    pub source: Option<String>,
}

/// Process-wide and owner-thread CPU. Percentages are of one logical CPU, so a fully busy
/// four-thread process can report 400 %. Zero here is a real measured zero.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProcessCpuSection {
    pub process_percent: Option<f64>,
    pub owner_percent: Option<f64>,
    /// Wall time minus owner CPU time over the interval: an upper bound on waits, preemption
    /// and sleeps, not a measurement of any specific barrier.
    pub owner_wait_percent: Option<f64>,
    pub process_cpu_ns_total: Option<u64>,
    pub owner_cpu_ns_total: Option<u64>,
    pub interval_ns: Option<u64>,
    pub clock_source: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemorySummary {
    pub rss_bytes: Option<u64>,
    pub working_set_bytes: Option<u64>,
}

/// The owner-thread execution mode and its CPU accounting frame.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeSection {
    pub mode: Option<String>,
    pub mode_requested: Option<String>,
    /// Whether the scoped worker pool exists. The sequential mode still arms the timeline and
    /// owner loop; it simply submits nothing.
    pub worker_pool: Option<bool>,
    pub target_rate: Option<u32>,
    /// Last scheduler decision text, when the runtime exposes it.
    pub scheduler_decision: Option<String>,
}

/// Worker pool gauges and cumulative counters. Gauges are instantaneous; counters are
/// monotonic since pool construction. The monitor turns counter deltas into rates.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkersSection {
    pub mode: Option<String>,
    pub pool: PoolSection,
    pub owner: OwnerSection,
    pub budget: BudgetSection,
    pub fallback: FallbackSection,
    pub motor_eligibility: Option<MotorEligibilitySection>,
    pub last_decision: Option<String>,
}

/// Cumulative motor preparation checks before a batch reaches the scheduler.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MotorEligibilitySection {
    pub trace_enabled: Option<u64>,
    pub physics_unavailable: Option<u64>,
    pub candidate_threshold: Option<u64>,
    pub no_eligible_inputs: Option<u64>,
    pub eligible_threshold: Option<u64>,
    pub ready: Option<u64>,
    pub candidates: Option<u64>,
    pub eligible: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PoolSection {
    pub total: Option<u64>,
    pub active: Option<u64>,
    pub parked: Option<u64>,
    pub waiting: Option<u64>,
    pub quota: Option<u64>,
    pub in_flight: Option<u64>,
    pub queue_depth: Option<u64>,
    pub queued_bytes: Option<u64>,
    pub queue_byte_budget: Option<u64>,
    pub tasks_submitted: Option<u64>,
    pub tasks_executed: Option<u64>,
    pub tasks_rejected: Option<u64>,
    pub tasks_failed: Option<u64>,
    pub overloads: Option<u64>,
    pub inline_executions: Option<u64>,
    pub nested_tasks: Option<u64>,
    pub steals: Option<u64>,
    pub failed_steals: Option<u64>,
    pub queue_wait_ns_total: Option<u64>,
    /// Inclusive wall time of all jobs, including inline execution.
    pub execution_ns_total: Option<u64>,
    /// Inclusive wall time of jobs executed by workers; nested jobs can overlap a parent.
    pub worker_execution_ns_total: Option<u64>,
    /// Inclusive wall time of jobs executed inline on the submitting thread.
    pub inline_execution_ns_total: Option<u64>,
    pub scope_join_ns_total: Option<u64>,
    pub scope_joins: Option<u64>,
    /// Cumulative wall time each stable worker held at least one job. This is occupancy, not
    /// per-thread CPU usage; a worker waiting inside a held job remains occupied.
    pub worker_occupied_ns: Vec<u64>,
    pub worker_occupied_ns_total: Option<u64>,
    pub worker_idle_ns_total: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OwnerSection {
    /// CPU time the owner thread actually ran.
    pub cpu_percent: Option<f64>,
    pub cpu_ns_total: Option<u64>,
    /// Owner wall time that was not owner CPU time in the interval (upper bound).
    pub wait_percent: Option<f64>,
    /// Admitted chunks the owner executed while workers ran disjoint chunks.
    pub assist_chunks: Option<u64>,
    pub assist_ns: Option<u64>,
    /// Wall time between finishing submission/assistance and returning from the scope.
    pub barrier_wait_ns: Option<u64>,
    pub barriers: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BudgetSection {
    /// Detected capacity, owner and Rapier reservations in millionths of a logical core.
    pub capacity_core_micros: Option<u32>,
    pub owner_reserved_core_micros: Option<u32>,
    pub rapier_reserved_core_micros: Option<u32>,
    pub worker_capacity_core_micros: Option<u32>,
    /// Zero requests automatic capacity detection.
    pub gameplay_workers_requested: Option<u32>,
    pub logical_cpus: Option<u32>,
    pub rapier_workers: Option<u32>,
    pub rapier_workers_requested: Option<u32>,
    pub phase_aware_cpu: Option<bool>,
    /// Instantaneous holder of the shared capacity lease, when sharing is enabled.
    pub compute_phase_owner: Option<String>,
    /// CPU budget for one tick, derived from the target rate.
    pub tick_budget_ns: Option<u64>,
}

/// Sequential-fallback reasons. `total` is the coarse counter available without the runtime
/// experiment; the individual reasons appear when the expanded contract is integrated.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FallbackSection {
    pub total: Option<u64>,
    pub small_input: Option<u64>,
    pub timeline: Option<u64>,
    pub admission: Option<u64>,
    pub compute_phase_busy: Option<u64>,
    /// Deferred task counts, distinct from admission fallback batch counts.
    pub deferred_emergency: Option<u64>,
    pub deferred_budget: Option<u64>,
    pub deferred_other: Option<u64>,
    pub worker_control: Option<u64>,
    pub undeclared_access: Option<u64>,
    pub submission: Option<u64>,
    pub queue_full: Option<u64>,
    pub byte_budget: Option<u64>,
    pub shutdown: Option<u64>,
    pub other_submission: Option<u64>,
    pub scope_failure: Option<u64>,
    pub measured_cost: Option<u64>,
}

/// Multi-rate schedule and gameplay-subsystem cost. Frequencies and per-system costs live
/// behind the runtime timeline; a baseline server leaves this section `None`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameplaySection {
    /// Ordered schedule as driven by the server's timeline.
    pub systems: Vec<SystemRow>,
    /// Per-subsystem work, when the profiling collector labels it reliably.
    pub subsystems: Vec<SubsystemRow>,
    pub source: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemRow {
    pub id: Option<u32>,
    pub name: String,
    /// Configured rate in Hz.
    pub rate_hz: Option<f64>,
    /// Rate actually delivered over the last sampling interval.
    pub observed_hz: Option<f64>,
    pub last_due_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubsystemRow {
    pub name: String,
    pub category: Option<String>,
    pub cost_ns: Option<u64>,
    pub p95_ns: Option<u64>,
    pub samples: Option<u64>,
    /// `wall` or `cpu`; the monitor prints the unit beside the value.
    pub unit: Option<String>,
    /// Sequential vs parallel attribution, only when the measurement supports it.
    pub parallel: Option<bool>,
}

/// Rapier stage and adaptive-policy data. Stage durations are the last measured step, not a
/// percentile, unless the row says otherwise.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhysicsSection {
    pub backend: Option<String>,
    pub rapier_workers: Option<u32>,
    /// Fixed integration steps per real second, from the cumulative step counter.
    pub step_rate_hz: Option<f64>,
    pub steps_total: Option<u64>,
    pub sequential_steps: Option<u64>,
    pub parallel_steps: Option<u64>,
    pub active_bodies: Option<u64>,
    pub sleeping_bodies: Option<u64>,
    pub kinematic_bodies: Option<u64>,
    pub moving_kinematic: Option<u64>,
    /// Physics colliders in the world (`sl_metrics::Metrics::physics_bodies`). This is not the
    /// dynamic body count.
    pub colliders: Option<u64>,
    pub broad_phase_ns: Option<u64>,
    pub narrow_phase_ns: Option<u64>,
    pub solver_ns: Option<u64>,
    pub ccd_ns: Option<u64>,
    pub collision_ns: Option<u64>,
    pub update_ns: Option<u64>,
    pub contact_pairs: Option<u64>,
    pub profile_source: Option<String>,
    pub decision: Option<PhysicsDecisionSection>,
    pub grenades: Option<ProjectileRow>,
    pub scp018: Option<ProjectileRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhysicsDecisionSection {
    pub backend: Option<String>,
    pub rate: Option<String>,
    pub reason: Option<String>,
    pub changed: Option<bool>,
    pub sequential_cost_ns: Option<u64>,
    pub parallel_cost_ns: Option<u64>,
    pub sequential_samples: Option<u64>,
    pub parallel_samples: Option<u64>,
    pub cpu_budget_ns: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectileRow {
    pub active: Option<u64>,
    pub steps_per_sec: Option<f64>,
    pub cost_ns: Option<u64>,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkSection {
    pub transport: Option<NetworkTransportSection>,
    pub bytes_in_total: Option<u64>,
    pub bytes_out_total: Option<u64>,
    pub datagrams_in_total: Option<u64>,
    pub datagrams_out_total: Option<u64>,
    pub ingress_bytes_per_sec: Option<f64>,
    pub egress_bytes_per_sec: Option<f64>,
    pub packets_in_per_sec: Option<f64>,
    pub packets_out_per_sec: Option<f64>,
    pub connections: Option<u64>,
    pub reliable_bytes: Option<u64>,
    /// Valid ACK packets that removed at least one pending reliable packet.
    pub effective_acks_total: Option<u64>,
    /// Channel retry attempts before socket transmission and datagram merging.
    pub reliable_retransmits_total: Option<u64>,
    pub reliable_messages_total: Option<u64>,
    pub unreliable_messages_total: Option<u64>,
    pub send_queue_datagrams: Option<u64>,
    pub send_queue_bytes: Option<u64>,
    pub pending_requests: Option<u64>,
    /// Last completed send tick counts; these are not delivered datagrams.
    pub replication_volume: Option<ReplicationVolume>,
    pub replication: Option<PhaseRow>,
    pub serialization: Option<PhaseRow>,
}

/// Optional transport measurements. Counters are cumulative, durations are nanoseconds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkTransportSection {
    pub mode: Option<String>,
    pub state: Option<String>,
    pub cpu_ns_total: Option<u64>,
    pub cpu_sample_wall_ns: Option<u64>,
    pub work_wall_ns_total: Option<u64>,
    pub wait_wall_ns_total: Option<u64>,
    pub command_messages: Option<u64>,
    pub command_bytes: Option<u64>,
    pub event_messages: Option<u64>,
    pub event_bytes: Option<u64>,
    /// The full dequeued batch remains charged until processing finishes.
    pub in_flight_messages: Option<u64>,
    pub in_flight_bytes: Option<u64>,
    pub command_latency_ns_total: Option<u64>,
    pub event_latency_ns_total: Option<u64>,
    pub commands_processed: Option<u64>,
    pub events_processed: Option<u64>,
    pub stale_commands: Option<u64>,
    pub overflows: Option<u64>,
    pub reserved_core_micros: Option<u64>,
}

/// Owner-side volume for the latest send tick and cumulative visibility rebuild count.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplicationVolume {
    pub visibility_rebuilds: Option<u64>,
    pub states: Option<u64>,
    pub entity_states: Option<u64>,
    pub payload_bytes: Option<u64>,
    pub packed_bytes: Option<u64>,
    pub shared_states: Option<u64>,
    pub uncached_states: Option<u64>,
    pub batches: Option<u64>,
    pub batch_bytes: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhaseRow {
    pub count: Option<u64>,
    pub mean_ns: Option<u64>,
    pub p50_ns: Option<u64>,
    pub p95_ns: Option<u64>,
    pub p99_ns: Option<u64>,
    pub max_ns: Option<u64>,
    pub unit: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemorySection {
    /// Platform resident set size (Linux `/proc/self/status`).
    pub rss_bytes: Option<u64>,
    /// Windows working set.
    pub working_set_bytes: Option<u64>,
    pub rust_live_bytes: Option<u64>,
    pub rust_allocations: Option<u64>,
    pub rust_deallocations: Option<u64>,
    /// Whether the counting allocator is compiled in *and* installed.
    pub allocator_active: Option<bool>,
    pub allocator_scope: Option<String>,
    pub physics_bytes: Option<u64>,
    /// Transport transmit queue plus queued/in-flight reliable bytes.
    pub network_buffers_bytes: Option<u64>,
    pub worker_queue_bytes: Option<u64>,
    pub packed_cache_bytes: Option<u64>,
}

/// Exact or histogram-derived rows for the profiler tab. `source` says which.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfilerSection {
    pub rows: Vec<ProfilerRow>,
    /// Sampling interval used for this snapshot.
    pub window_ns: Option<u64>,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfilerRow {
    pub name: String,
    pub category: Option<String>,
    /// `histogram`, `profiling`, `runtime` or `last-step`.
    pub source: Option<String>,
    pub samples: Option<u64>,
    pub mean_ns: Option<u64>,
    pub p50_ns: Option<u64>,
    pub p95_ns: Option<u64>,
    pub p99_ns: Option<u64>,
    pub max_ns: Option<u64>,
    /// Total measured wall/CPU time contributing to this row over its window.
    pub total_ns: Option<u64>,
    /// `wall` or `cpu`.
    pub unit: Option<String>,
    pub parallel: Option<bool>,
    pub deadline_misses: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogEntry {
    pub seq: u64,
    pub unix_ms: Option<u64>,
    /// `INFO`, `WARN`, `ERROR` or `RAW`; the server console has no severity channel, so this is
    /// a conservative classification of the first token.
    pub level: String,
    pub text: String,
}

/// Self-accounting of the telemetry path itself, so the monitor can show its own overhead.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TelemetrySection {
    /// Snapshot build time on the game thread for the last publish.
    pub build_ns: Option<u64>,
    pub builds_total: Option<u64>,
    pub build_ns_total: Option<u64>,
    /// Share of one second spent building snapshots, in percent.
    pub overhead_percent: Option<f64>,
    /// Histogram count for the per-tick instrumentation.
    pub ticks_instrumented: Option<u64>,
    pub schema: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_is_not_zero_in_json() {
        let snapshot = Snapshot::empty();
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(json.contains("\"schema_version\":1"));
        assert!(!json.contains("\"workers\":{"));
        assert!(!json.contains("\"physics\":{"));
        let mut snapshot = Snapshot::empty();
        snapshot.network = Some(NetworkSection {
            datagrams_in_total: Some(0),
            ..NetworkSection::default()
        });
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(json.contains("\"datagrams_in_total\":0"));
    }

    #[test]
    fn replication_volume_round_trips_and_old_snapshots_remain_unavailable() {
        let old: NetworkSection = serde_json::from_str("{}").unwrap();
        assert!(old.transport.is_none());
        assert!(old.replication_volume.is_none());
        let expected = ReplicationVolume {
            visibility_rebuilds: Some(9),
            states: Some(3),
            entity_states: Some(5),
            payload_bytes: Some(123),
            packed_bytes: Some(88),
            shared_states: Some(2),
            uncached_states: Some(1),
            batches: Some(4),
            batch_bytes: Some(155),
        };
        let network = NetworkSection {
            replication_volume: Some(expected.clone()),
            ..NetworkSection::default()
        };
        let json = serde_json::to_string(&network).unwrap();
        let decoded: NetworkSection = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.replication_volume, Some(expected));
    }

    #[test]
    fn network_transport_round_trips_without_inventing_unavailable_metrics() {
        let network = NetworkSection {
            transport: Some(NetworkTransportSection {
                mode: Some("Network Thread".into()),
                cpu_ns_total: Some(123),
                in_flight_messages: Some(2),
                ..Default::default()
            }),
            ..Default::default()
        };
        let json = serde_json::to_string(&network).unwrap();
        let decoded: NetworkSection = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, network);
        assert_eq!(decoded.transport.unwrap().event_bytes, None);
    }

    #[test]
    fn unknown_fields_are_tolerated_for_forward_compatibility() {
        let json = r#"{"schema_version":2,"future_field":{"x":1},"server":{"pid":7}}"#;
        let snapshot: Snapshot = serde_json::from_str(json).unwrap();
        assert_eq!(snapshot.schema_version, 2);
        assert_eq!(snapshot.server.pid, Some(7));
    }

    #[test]
    fn notes_are_stable_and_first_wins() {
        let mut snapshot = Snapshot::empty();
        snapshot.note("network.reliable_split", "not exposed");
        snapshot.note("network.reliable_split", "other");
        assert_eq!(
            snapshot.notes.get("network.reliable_split").unwrap(),
            "not exposed"
        );
    }
}
