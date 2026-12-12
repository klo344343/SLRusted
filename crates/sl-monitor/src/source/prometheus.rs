//! Fallback source: parses the existing Prometheus text endpoint (`sl-metrics`).
//!
//! This endpoint predates the structured telemetry contract. It exposes seven frame probes,
//! transport counters and a few gauges. Everything it cannot express stays `None` and gets a
//! note, so the monitor shows `N/A` instead of pretending the server measured zero.

use std::collections::BTreeMap;

use sl_telemetry::schema::*;

use crate::config::ServerConfigView;

#[derive(Clone, Debug, Default)]
struct HistogramReading {
    count: u64,
    sum: f64,
    max: Option<f64>,
    /// Cumulative `le` buckets in seconds, sorted ascending.
    buckets: Vec<(f64, u64)>,
}

#[derive(Clone, Debug, Default)]
struct Readings {
    values: BTreeMap<String, f64>,
    histograms: BTreeMap<String, HistogramReading>,
}

const PROBES: [(&str, &str); 7] = [
    ("slrusted_frame_seconds", "frame"),
    ("slrusted_net_poll_seconds", "net_poll"),
    ("slrusted_events_seconds", "events"),
    ("slrusted_game_tick_seconds", "game_tick"),
    ("slrusted_net_send_seconds", "net_send"),
    ("slrusted_preauth_seconds", "preauth"),
    ("slrusted_round_build_seconds", "round_build"),
];

/// Parses the text and builds the sections the exposition can support.
pub fn snapshot(text: &str, config: &ServerConfigView) -> Result<Snapshot, String> {
    let readings = parse(text)?;
    if readings.values.is_empty() && readings.histograms.is_empty() {
        return Err("the endpoint returned no slrusted metrics".into());
    }
    let mut snapshot = Snapshot::empty();
    snapshot.generated_unix_ms = sl_telemetry::now_unix_ms();
    snapshot.telemetry.schema = Some("prometheus-fallback".into());
    snapshot.server.target_tps = config.target_tps;
    snapshot.server.tickrate = config.tickrate;
    snapshot.runtime = Some(RuntimeSection {
        mode: None,
        mode_requested: config.runtime_mode.clone(),
        worker_pool: None,
        target_rate: config.tickrate,
        scheduler_decision: None,
    });

    fill_tick(&mut snapshot, &readings, config);
    fill_network(&mut snapshot, &readings);
    fill_memory(&mut snapshot, &readings);
    fill_physics(&mut snapshot, &readings);
    fill_profiler(&mut snapshot, &readings, config);

    snapshot.note(
        "source",
        "Prometheus text endpoint: frame probes, transport counters and gauges only",
    );
    snapshot.note(
        "workers",
        "the Prometheus exposition does not include worker-pool gauges or per-worker occupancy",
    );
    snapshot.note(
        "gameplay.timeline",
        "per-system timeline frequencies are not exported by sl-metrics",
    );
    snapshot.note(
        "network.reliable_split",
        "reliable and unreliable message counters are not separated in the exposition",
    );
    snapshot.note(
        "network.replication",
        "replication and serialization timings are not exported as probes",
    );
    Ok(snapshot)
}

fn parse(text: &str) -> Result<Readings, String> {
    let mut readings = Readings::default();
    let mut lines = 0usize;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((metric, value)) = split_sample(line) else {
            continue;
        };
        let Ok(value) = value.parse::<f64>() else {
            continue;
        };
        if !value.is_finite() {
            continue;
        }
        lines += 1;
        let (name, labels) = split_name_labels(metric);
        if let Some(base) = name.strip_suffix("_bucket") {
            let Some(le) = label_value(labels, "le") else {
                continue;
            };
            let Some(le) = parse_le(le) else {
                continue;
            };
            readings
                .histograms
                .entry(base.to_owned())
                .or_default()
                .buckets
                .push((le, value.max(0.0) as u64));
        } else if let Some(base) = name.strip_suffix("_count") {
            readings
                .histograms
                .entry(base.to_owned())
                .or_default()
                .count = value.max(0.0) as u64;
        } else if let Some(base) = name.strip_suffix("_sum") {
            readings.histograms.entry(base.to_owned()).or_default().sum = value;
        } else if let Some(base) = name.strip_suffix("_max_seconds") {
            // The exporter names the maximum `slrusted_<probe>_max_seconds` while the histogram
            // itself is `slrusted_<probe>_seconds`.
            let key = if base.ends_with("_seconds") {
                base.to_owned()
            } else {
                format!("{base}_seconds")
            };
            readings.histograms.entry(key).or_default().max = Some(value);
        } else {
            readings.values.insert(name.to_owned(), value);
        }
    }
    if lines == 0 {
        return Err("the endpoint returned no numeric samples".into());
    }
    for histogram in readings.histograms.values_mut() {
        histogram.buckets.sort_by(|left, right| {
            left.0
                .partial_cmp(&right.0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    Ok(readings)
}

fn split_sample(line: &str) -> Option<(&str, &str)> {
    let mut split = line.splitn(2, char::is_whitespace);
    let metric = split.next()?;
    let value = split.next()?.split_whitespace().next()?;
    Some((metric, value))
}

fn split_name_labels(metric: &str) -> (&str, &str) {
    match metric.split_once('{') {
        Some((name, labels)) => (name, labels.trim_end_matches('}')),
        None => (metric, ""),
    }
}

fn label_value<'a>(labels: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}=\"");
    let start = labels.find(&needle)? + needle.len();
    let rest = &labels[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn parse_le(text: &str) -> Option<f64> {
    if text == "+Inf" || text == "Inf" {
        return Some(f64::INFINITY);
    }
    text.parse::<f64>().ok().filter(|value| *value >= 0.0)
}

fn quantile(histogram: &HistogramReading, percentile: f64) -> Option<u64> {
    if histogram.count == 0 {
        return None;
    }
    let rank = ((histogram.count as f64 * percentile).ceil() as u64).max(1);
    let mut seen = 0u64;
    for (bound, cumulative) in &histogram.buckets {
        seen = seen.max(*cumulative);
        if seen >= rank {
            if bound.is_finite() {
                return Some((bound * 1e9) as u64);
            }
            return histogram.max.map(|value| (value * 1e9) as u64);
        }
    }
    histogram.max.map(|value| (value * 1e9) as u64)
}

fn mean(histogram: &HistogramReading) -> Option<u64> {
    if histogram.count == 0 {
        return None;
    }
    Some((histogram.sum / histogram.count as f64 * 1e9) as u64)
}

fn maximum(histogram: &HistogramReading) -> Option<u64> {
    histogram.max.map(|value| (value * 1e9) as u64)
}

fn fill_tick(snapshot: &mut Snapshot, readings: &Readings, config: &ServerConfigView) {
    let Some(histogram) = readings.histograms.get("slrusted_game_tick_seconds") else {
        snapshot.note(
            "overview.tick",
            "game_tick histogram missing; enable [metrics] enabled = true or use telemetry",
        );
        return;
    };
    let period_ns = config
        .tickrate
        .map(|rate| (1_000_000_000u64).checked_div(u64::from(rate)).unwrap_or(0))
        .filter(|period| *period > 0);
    let missed_total = period_ns.and_then(|period| missed_from_histogram(histogram, period));
    snapshot.overview.tick = TickSection {
        period_ns,
        mean_ns: mean(histogram),
        p50_ns: quantile(histogram, 0.50),
        p95_ns: quantile(histogram, 0.95),
        p99_ns: quantile(histogram, 0.99),
        max_ns: maximum(histogram),
        samples: Some(histogram.count),
        missed_deadlines: None,
        missed_deadlines_total: missed_total,
        source: Some("metrics histogram (bucket upper bounds)".into()),
    };
    if missed_total.is_none() {
        snapshot.note(
            "overview.missed_deadlines",
            "the target period is unknown (no tickrate in the config), so deadlines cannot be classified",
        );
    } else {
        snapshot.note(
            "overview.missed_deadlines",
            "derived conservatively from histogram bucket bounds; samples inside the boundary bucket are not counted",
        );
    }
}

/// Sums complete buckets whose lower bound is at or above the deadline. The bucket containing
/// the deadline is excluded rather than guessed.
fn missed_from_histogram(histogram: &HistogramReading, period_ns: u64) -> Option<u64> {
    if histogram.count == 0 {
        return None;
    }
    let period_seconds = period_ns as f64 / 1e9;
    let mut previous_bound = 0.0f64;
    let mut previous_cumulative = 0u64;
    let mut missed = 0u64;
    for (bound, cumulative) in &histogram.buckets {
        let count = cumulative.saturating_sub(previous_cumulative);
        if previous_bound >= period_seconds {
            missed = missed.saturating_add(count);
        }
        previous_bound = *bound;
        previous_cumulative = *cumulative;
    }
    Some(missed)
}

fn fill_network(snapshot: &mut Snapshot, readings: &Readings) {
    let get = |name: &str| readings.values.get(name).map(|value| value.max(0.0) as u64);
    let network = NetworkSection {
        transport: get("slrusted_network_transport_thread").map(|threaded| {
            let t = |name: &str| get(&format!("slrusted_network_thread_{name}"));
            sl_telemetry::schema::NetworkTransportSection {
                mode: Some(
                    if threaded == 1 {
                        "Network Thread"
                    } else {
                        "Sequential"
                    }
                    .into(),
                ),
                state: t("state")
                    .and_then(|state| match state {
                        0 => Some("running"),
                        1 => Some("shutting down"),
                        2 => Some("stopped"),
                        3 => Some("failed"),
                        _ => None,
                    })
                    .map(str::to_owned),
                cpu_ns_total: t("cpu_nanoseconds_total"),
                cpu_sample_wall_ns: t("cpu_sample_wall_nanoseconds"),
                work_wall_ns_total: t("work_wall_nanoseconds_total"),
                wait_wall_ns_total: t("wait_wall_nanoseconds_total"),
                command_messages: t("command_queue_messages"),
                command_bytes: t("command_queue_bytes"),
                event_messages: t("event_queue_messages"),
                event_bytes: t("event_queue_bytes"),
                in_flight_messages: t("in_flight_commands"),
                in_flight_bytes: t("in_flight_command_bytes"),
                command_latency_ns_total: t("command_queue_latency_nanoseconds_total"),
                event_latency_ns_total: t("event_queue_latency_nanoseconds_total"),
                commands_processed: t("commands_processed_total"),
                events_processed: t("events_processed_total"),
                stale_commands: t("stale_commands_total"),
                overflows: t("queue_overflows_total"),
                reserved_core_micros: Some(threaded.saturating_mul(1_000_000)),
            }
        }),
        bytes_in_total: get("slrusted_bytes_received_total"),
        bytes_out_total: get("slrusted_bytes_sent_total"),
        datagrams_in_total: get("slrusted_datagrams_received_total"),
        datagrams_out_total: get("slrusted_datagrams_sent_total"),
        ingress_bytes_per_sec: None,
        egress_bytes_per_sec: None,
        packets_in_per_sec: None,
        packets_out_per_sec: None,
        connections: get("slrusted_active_connections"),
        reliable_bytes: get("slrusted_reliable_queue_bytes"),
        effective_acks_total: get("slrusted_reliable_effective_acks_total"),
        reliable_retransmits_total: get("slrusted_reliable_retransmits_total"),
        reliable_messages_total: None,
        unreliable_messages_total: None,
        send_queue_datagrams: get("slrusted_send_queue_datagrams"),
        send_queue_bytes: get("slrusted_send_queue_bytes"),
        pending_requests: get("slrusted_pending_requests"),
        replication_volume: get("slrusted_replication_ticks_total")
            .filter(|ticks| *ticks > 0)
            .map(|_| sl_telemetry::ReplicationVolume {
                visibility_rebuilds: None,
                states: get("slrusted_replication_last_states"),
                entity_states: get("slrusted_replication_last_entity_states"),
                payload_bytes: get("slrusted_replication_last_payload_bytes"),
                packed_bytes: get("slrusted_replication_last_packed_bytes"),
                shared_states: get("slrusted_replication_last_shared_states"),
                uncached_states: get("slrusted_replication_last_uncached_states"),
                batches: get("slrusted_replication_last_batches"),
                batch_bytes: get("slrusted_replication_last_batch_bytes"),
            }),
        replication: None,
        serialization: None,
    };
    let players = get("slrusted_players");
    if let Some(players) = players {
        snapshot.server.players.connected = Some(players.min(u64::from(u32::MAX)) as u32);
    }
    snapshot.network = Some(network);
}

fn fill_memory(snapshot: &mut Snapshot, readings: &Readings) {
    let rss = readings
        .values
        .get("slrusted_resident_bytes")
        .map(|value| value.max(0.0) as u64)
        .filter(|value| *value > 0);
    snapshot.overview.memory = Some(MemorySummary {
        rss_bytes: rss,
        working_set_bytes: None,
    });
    snapshot.memory = Some(MemorySection {
        rss_bytes: rss,
        ..MemorySection::default()
    });
    snapshot.note(
        "memory.rust",
        "live Rust allocations need a profiling build with the counting allocator installed",
    );
    snapshot.note(
        "memory.physics",
        "Rapier arena and contact-graph memory is not exported",
    );
}

fn fill_physics(snapshot: &mut Snapshot, readings: &Readings) {
    let colliders = readings
        .values
        .get("slrusted_physics_bodies")
        .map(|value| value.max(0.0) as u64);
    snapshot.physics = Some(PhysicsSection {
        colliders,
        backend: None,
        profile_source: None,
        ..PhysicsSection::default()
    });
    snapshot.note(
        "physics.bodies",
        "slrusted_physics_bodies counts physics colliders; the exposition has no active/sleeping split",
    );
    snapshot.note(
        "physics.stages",
        "Rapier stage timings are not exported through Prometheus",
    );
    snapshot.note(
        "physics.projectiles",
        "grenade and SCP-018 counters are not exported",
    );
}

fn fill_profiler(snapshot: &mut Snapshot, readings: &Readings, config: &ServerConfigView) {
    let mut rows = Vec::new();
    for (metric, display) in PROBES {
        let Some(histogram) = readings.histograms.get(metric) else {
            continue;
        };
        if histogram.count == 0 {
            continue;
        }
        rows.push(ProfilerRow {
            name: display.to_owned(),
            category: Some("frame".into()),
            source: Some("histogram".into()),
            samples: Some(histogram.count),
            mean_ns: mean(histogram),
            p50_ns: quantile(histogram, 0.50),
            p95_ns: quantile(histogram, 0.95),
            p99_ns: quantile(histogram, 0.99),
            max_ns: maximum(histogram),
            total_ns: mean(histogram).map(|mean| mean.saturating_mul(histogram.count)),
            unit: Some("wall".into()),
            parallel: None,
            deadline_misses: None,
        });
    }
    if let Some(rate) = config.tickrate
        && let Some(row) = rows.iter_mut().find(|row| row.name == "game_tick")
    {
        row.deadline_misses = None;
        let _ = rate;
    }
    snapshot.profiler = Some(ProfilerSection {
        rows,
        window_ns: None,
        note: Some(
            "histogram-derived wall time; exact CPU attribution needs the profiling collector"
                .into(),
        ),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
# TYPE slrusted_game_tick_seconds histogram
slrusted_game_tick_seconds_bucket{le=\"0.001\"} 10
slrusted_game_tick_seconds_bucket{le=\"0.01\"} 90
slrusted_game_tick_seconds_bucket{le=\"+Inf\"} 100
slrusted_game_tick_seconds_sum 0.5
slrusted_game_tick_seconds_count 100
# TYPE slrusted_game_tick_max_seconds gauge
slrusted_game_tick_max_seconds 0.02
slrusted_bytes_received_total 1000
slrusted_bytes_sent_total 2000
slrusted_datagrams_received_total 10
slrusted_players 3
slrusted_active_connections 2
slrusted_resident_bytes 1048576
slrusted_physics_bodies 42
";

    #[test]
    fn parses_histograms_counters_and_gauges() {
        let config = ServerConfigView {
            tickrate: Some(100),
            target_tps: Some(100.0),
            ..ServerConfigView::default()
        };
        let snapshot = snapshot(SAMPLE, &config).unwrap();
        let tick = &snapshot.overview.tick;
        assert_eq!(tick.samples, Some(100));
        assert_eq!(tick.p50_ns, Some(10_000_000));
        assert_eq!(tick.p95_ns, Some(20_000_000));
        assert_eq!(tick.max_ns, Some(20_000_000));
        // The boundary bucket (1..10 ms) is excluded rather than guessed.
        assert_eq!(tick.missed_deadlines_total, Some(10));
        let network = snapshot.network.as_ref().unwrap();
        assert!(network.transport.is_none());
        assert_eq!(network.bytes_in_total, Some(1000));
        assert_eq!(network.connections, Some(2));
        assert_eq!(snapshot.server.players.connected, Some(3));
        assert_eq!(snapshot.memory.as_ref().unwrap().rss_bytes, Some(1_048_576));
        assert_eq!(snapshot.physics.as_ref().unwrap().colliders, Some(42));
    }

    #[test]
    fn transport_metrics_keep_sequential_and_unavailable_distinct() {
        let config = ServerConfigView::default();
        let sequential = snapshot("slrusted_network_transport_thread 0\n", &config).unwrap();
        let transport = sequential.network.unwrap().transport.unwrap();
        assert_eq!(transport.mode.as_deref(), Some("Sequential"));
        assert_eq!(transport.cpu_ns_total, None);
        let threaded = snapshot("slrusted_network_transport_thread 1\nslrusted_network_thread_cpu_nanoseconds_total 500\nslrusted_network_thread_in_flight_commands 3\nslrusted_network_thread_state 0\n", &config).unwrap();
        let transport = threaded.network.unwrap().transport.unwrap();
        assert_eq!(transport.mode.as_deref(), Some("Network Thread"));
        assert_eq!(transport.cpu_ns_total, Some(500));
        assert_eq!(transport.in_flight_messages, Some(3));
        assert_eq!(transport.state.as_deref(), Some("running"));
    }

    #[test]
    fn reliable_activity_preserves_zero_and_unavailable_values() {
        let config = ServerConfigView::default();
        let current = snapshot(
            "slrusted_reliable_effective_acks_total 42\nslrusted_reliable_retransmits_total 0\n",
            &config,
        )
        .unwrap()
        .network
        .unwrap();
        assert_eq!(current.effective_acks_total, Some(42));
        assert_eq!(current.reliable_retransmits_total, Some(0));
        let legacy = snapshot("slrusted_network_transport_thread 0\n", &config)
            .unwrap()
            .network
            .unwrap();
        assert_eq!(legacy.effective_acks_total, None);
        assert_eq!(legacy.reliable_retransmits_total, None);
    }

    #[test]
    fn replication_metrics_preserve_missing_values_and_require_a_send_tick() {
        let config = ServerConfigView::default();
        let no_ticks = snapshot(
            "slrusted_replication_ticks_total 0\nslrusted_replication_last_states 0\n",
            &config,
        )
        .unwrap();
        assert!(no_ticks.network.unwrap().replication_volume.is_none());
        let available = snapshot("slrusted_replication_ticks_total 3\nslrusted_replication_last_states 0\nslrusted_replication_last_batch_bytes 42\n", &config).unwrap();
        let volume = available.network.unwrap().replication_volume.unwrap();
        assert_eq!(volume.states, Some(0));
        assert_eq!(volume.batch_bytes, Some(42));
        assert_eq!(volume.visibility_rebuilds, None);
        assert_eq!(volume.shared_states, None);
    }

    #[test]
    fn rejects_non_metric_input() {
        assert!(snapshot("<html>not metrics</html>", &ServerConfigView::default()).is_err());
    }

    #[test]
    fn unknown_period_leaves_deadlines_unavailable() {
        let config = ServerConfigView::default();
        let snapshot = snapshot(SAMPLE, &config).unwrap();
        assert_eq!(snapshot.overview.tick.missed_deadlines_total, None);
        assert!(snapshot.notes.contains_key("overview.missed_deadlines"));
    }
}
