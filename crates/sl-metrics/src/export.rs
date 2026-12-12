//! Prometheus text exposition (version 0.0.4) of a [`crate::Metrics`] registry.
//!
//! Every label value here is a compile-time constant (probe names); nothing player-,
//! address- or key-derived ever reaches this output.

use std::fmt::Write;

use crate::{BUCKETS, Metrics, bucket_bound_ns};

/// Renders the registry as Prometheus text. Histograms export cumulative `_bucket` counts
/// with `le` in seconds, plus `_sum`/`_count`; counters and gauges export as-is.
pub fn prometheus(m: &Metrics) -> String {
    let mut out = String::new();
    for (probe, snap) in m.histograms() {
        let name = format!("slrusted_{}_seconds", probe.name());
        let _ = writeln!(out, "# TYPE {name} histogram");
        let mut cumulative = 0u64;
        for (i, &n) in snap.buckets.iter().enumerate() {
            cumulative += n;
            let le = if i + 1 >= BUCKETS {
                "+Inf".to_string()
            } else {
                format!("{:.9}", bucket_bound_ns(i) as f64 / 1e9)
            };
            let _ = writeln!(out, "{name}_bucket{{le=\"{le}\"}} {cumulative}");
        }
        let _ = writeln!(
            out,
            "{name}_sum {:.9}",
            snap.mean_ns as f64 * snap.count as f64 / 1e9
        );
        let _ = writeln!(out, "{name}_count {}", snap.count);
        let _ = writeln!(
            out,
            "# TYPE slrusted_{p}_max_seconds gauge\nslrusted_{p}_max_seconds {v:.9}",
            p = probe.name(),
            v = snap.max_ns as f64 / 1e9
        );
    }
    let counters = [
        ("slrusted_datagrams_received_total", m.datagrams_in.get()),
        ("slrusted_datagrams_sent_total", m.datagrams_out.get()),
        ("slrusted_bytes_received_total", m.bytes_in.get()),
        ("slrusted_bytes_sent_total", m.bytes_out.get()),
        ("slrusted_batches_received_total", m.batches_in.get()),
        ("slrusted_batches_sent_total", m.batches_out.get()),
        ("slrusted_messages_received_total", m.messages_in.get()),
        ("slrusted_messages_sent_total", m.messages_out.get()),
        (
            "slrusted_message_events_delivered_total",
            m.message_events_delivered.get(),
        ),
        (
            "slrusted_malformed_disconnects_total",
            m.malformed_disconnects.get(),
        ),
        (
            "slrusted_fragments_dropped_total",
            m.fragments_dropped.get(),
        ),
        (
            "slrusted_fragment_timeouts_total",
            m.fragment_timeouts.get(),
        ),
        ("slrusted_send_queue_drops_total", m.send_queue_drops.get()),
        (
            "slrusted_reliable_queue_overflows_total",
            m.reliable_queue_overflows.get(),
        ),
        (
            "slrusted_reliable_effective_acks_total",
            m.reliable_effective_acks.get(),
        ),
        (
            "slrusted_reliable_retransmits_total",
            m.reliable_retransmits.get(),
        ),
        ("slrusted_preauth_rejected_total", m.preauth_rejected.get()),
        (
            "slrusted_preauth_challenges_total",
            m.preauth_challenges.get(),
        ),
        ("slrusted_auth_failed_total", m.auth_failed.get()),
        ("slrusted_auth_ok_total", m.auth_ok.get()),
        ("slrusted_connections_total", m.connections.get()),
        ("slrusted_disconnections_total", m.disconnections.get()),
        ("slrusted_round_restarts_total", m.round_restarts.get()),
        ("slrusted_rate_limited_total", m.rate_limited.get()),
        (
            "slrusted_replication_ticks_total",
            m.replication_ticks.get(),
        ),
        (
            "slrusted_replication_states_total",
            m.replication_states.get(),
        ),
        (
            "slrusted_replication_entity_states_total",
            m.replication_entity_states.get(),
        ),
        (
            "slrusted_replication_payload_bytes_total",
            m.replication_payload_bytes.get(),
        ),
        (
            "slrusted_replication_packed_bytes_total",
            m.replication_packed_bytes.get(),
        ),
        (
            "slrusted_replication_shared_states_total",
            m.replication_shared_states.get(),
        ),
        (
            "slrusted_replication_uncached_states_total",
            m.replication_uncached_states.get(),
        ),
        (
            "slrusted_replication_batches_total",
            m.replication_batches.get(),
        ),
        (
            "slrusted_replication_batch_bytes_total",
            m.replication_batch_bytes.get(),
        ),
        ("slrusted_players", m.players.get()),
        ("slrusted_net_objects", m.net_objects.get()),
    ];
    for (name, value) in counters {
        let kind = if name.ends_with("_total") {
            "counter"
        } else {
            "gauge"
        };
        let _ = writeln!(out, "# TYPE {name} {kind}\n{name} {value}");
    }
    let gauges = [
        ("slrusted_active_connections", m.active_connections.get()),
        ("slrusted_physics_bodies", m.physics_bodies.get()),
        (
            "slrusted_send_queue_datagrams",
            m.send_queue_datagrams.get(),
        ),
        ("slrusted_send_queue_bytes", m.send_queue_bytes.get()),
        (
            "slrusted_reliable_queue_bytes",
            m.reliable_queue_bytes.get(),
        ),
        ("slrusted_pending_requests", m.pending_requests.get()),
        ("slrusted_fragment_assemblies", m.fragment_assemblies.get()),
        ("slrusted_resident_bytes", m.resident_bytes.get()),
        (
            "slrusted_replication_last_states",
            m.replication_last_states.get(),
        ),
        (
            "slrusted_replication_last_entity_states",
            m.replication_last_entity_states.get(),
        ),
        (
            "slrusted_replication_last_payload_bytes",
            m.replication_last_payload_bytes.get(),
        ),
        (
            "slrusted_replication_last_packed_bytes",
            m.replication_last_packed_bytes.get(),
        ),
        (
            "slrusted_replication_last_shared_states",
            m.replication_last_shared_states.get(),
        ),
        (
            "slrusted_replication_last_uncached_states",
            m.replication_last_uncached_states.get(),
        ),
        (
            "slrusted_replication_last_batches",
            m.replication_last_batches.get(),
        ),
        (
            "slrusted_replication_last_batch_bytes",
            m.replication_last_batch_bytes.get(),
        ),
        (
            "slrusted_reliable_peer_peak_bytes",
            m.reliable_peer_peak_bytes.get(),
        ),
    ];
    for (name, value) in gauges {
        let _ = writeln!(out, "# TYPE {name} gauge\n{name} {value}");
    }
    let _ = writeln!(
        out,
        "# TYPE slrusted_network_transport_thread gauge\nslrusted_network_transport_thread {}",
        m.network_transport_thread.get()
    );
    if let Some(snapshot) = m.network_thread() {
        let values = [
            ("state", snapshot.state),
            ("command_queue_messages", snapshot.commands),
            ("command_queue_bytes", snapshot.command_bytes),
            (
                "in_flight_commands",
                m.network_thread_in_flight_commands.get(),
            ),
            (
                "in_flight_command_bytes",
                m.network_thread_in_flight_bytes.get(),
            ),
            ("event_queue_messages", snapshot.events),
            ("event_queue_bytes", snapshot.event_bytes),
            ("commands_processed_total", snapshot.commands_processed),
            ("events_processed_total", snapshot.events_processed),
            (
                "command_queue_latency_nanoseconds_total",
                snapshot.command_latency_ns,
            ),
            (
                "event_queue_latency_nanoseconds_total",
                snapshot.event_latency_ns,
            ),
            ("work_wall_nanoseconds_total", snapshot.work_ns),
            ("wait_wall_nanoseconds_total", snapshot.wait_ns),
            ("stale_commands_total", snapshot.stale_commands),
            ("queue_overflows_total", snapshot.overflows),
        ];
        for (name, value) in values {
            let kind = if name.ends_with("_total") {
                "counter"
            } else {
                "gauge"
            };
            let _ = writeln!(
                out,
                "# TYPE slrusted_network_thread_{name} {kind}\nslrusted_network_thread_{name} {value}"
            );
        }
        if let Some(cpu_ns) = snapshot.cpu_ns {
            let _ = writeln!(
                out,
                "# TYPE slrusted_network_thread_cpu_nanoseconds_total counter\nslrusted_network_thread_cpu_nanoseconds_total {cpu_ns}"
            );
        }
        if let Some(wall_ns) = snapshot.cpu_sample_wall_ns {
            let _ = writeln!(
                out,
                "# TYPE slrusted_network_thread_cpu_sample_wall_nanoseconds gauge\nslrusted_network_thread_cpu_sample_wall_nanoseconds {wall_ns}"
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Probe;
    use std::time::Duration;

    #[test]
    fn network_thread_metrics_are_absent_until_sampled() {
        let metrics = Metrics::default();
        metrics.set_enabled(true);
        assert!(!prometheus(&metrics).contains("slrusted_network_thread_"));
        metrics.set_network_thread(crate::NetworkThreadSnapshot {
            commands: 3,
            command_latency_ns: 420,
            cpu_ns: None,
            ..Default::default()
        });
        metrics.network_thread_in_flight_commands.set(7);
        metrics.network_thread_in_flight_bytes.set(99);
        let text = prometheus(&metrics);
        assert!(text.contains("slrusted_network_thread_command_queue_messages 3"));
        assert!(
            text.contains("slrusted_network_thread_command_queue_latency_nanoseconds_total 420")
        );
        assert!(!text.contains("slrusted_network_thread_cpu_nanoseconds_total"));
        assert!(text.contains("slrusted_network_thread_in_flight_commands 7"));
        assert!(text.contains("slrusted_network_thread_in_flight_command_bytes 99"));
    }
    #[test]
    fn exposition_shape() {
        let m = Metrics::default();
        m.set_enabled(true);
        m.record(Probe::Frame, Duration::from_micros(500));
        m.connections.add(3);
        m.message_events_delivered.add(4);
        m.players.set(2);
        m.active_connections.set(1);
        let text = prometheus(&m);
        assert!(text.contains("# TYPE slrusted_frame_seconds histogram"));
        assert!(text.contains("slrusted_frame_seconds_bucket{le=\"+Inf\"} 1"));
        assert!(text.contains("slrusted_frame_seconds_count 1"));
        assert!(text.contains("slrusted_connections_total 3"));
        assert!(text.contains("slrusted_message_events_delivered_total 4"));
        assert!(text.contains("slrusted_players 2"));
        assert!(
            text.contains(
                "# TYPE slrusted_active_connections gauge\nslrusted_active_connections 1"
            )
        );
        // No dynamic label values: every label is the constant `le`.
        for line in text.lines().filter(|l| l.contains('{')) {
            assert!(line.contains("{le=\""), "{line}");
        }
    }
}
