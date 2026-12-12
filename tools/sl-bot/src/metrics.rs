//! Read bounded, local-only server metrics for explicit load runs.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use serde::Serialize;

const READ_LIMIT: u64 = 256 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const GAUGES_AND_COUNTERS: &[&str] = &[
    "slrusted_datagrams_received_total",
    "slrusted_datagrams_sent_total",
    "slrusted_bytes_received_total",
    "slrusted_bytes_sent_total",
    "slrusted_reliable_queue_bytes",
    "slrusted_network_thread_command_queue_messages",
    "slrusted_network_thread_command_queue_bytes",
    "slrusted_network_thread_event_queue_messages",
    "slrusted_network_thread_event_queue_bytes",
    "slrusted_network_thread_commands_processed_total",
    "slrusted_network_thread_events_processed_total",
    "slrusted_network_thread_command_queue_latency_nanoseconds_total",
    "slrusted_network_thread_event_queue_latency_nanoseconds_total",
    "slrusted_network_thread_work_wall_nanoseconds_total",
    "slrusted_network_thread_wait_wall_nanoseconds_total",
    "slrusted_network_thread_cpu_nanoseconds_total",
    "slrusted_network_thread_stale_commands_total",
    "slrusted_network_thread_queue_overflows_total",
    "slrusted_players",
    "slrusted_active_connections",
    "slrusted_net_objects",
    "slrusted_resident_bytes",
    "slrusted_send_queue_datagrams",
    "slrusted_send_queue_bytes",
    "slrusted_pending_requests",
    "slrusted_fragment_assemblies",
    "slrusted_messages_received_total",
    "slrusted_messages_sent_total",
    "slrusted_message_events_delivered_total",
    "slrusted_malformed_disconnects_total",
    "slrusted_fragments_dropped_total",
    "slrusted_fragment_timeouts_total",
    "slrusted_send_queue_drops_total",
    "slrusted_preauth_rejected_total",
    "slrusted_auth_failed_total",
    "slrusted_connections_total",
    "slrusted_disconnections_total",
    "slrusted_round_restarts_total",
    "slrusted_rate_limited_total",
];

#[derive(Clone, Debug, Serialize)]
pub struct Histogram {
    pub count: u64,
    /// Cumulative bucket counts; None means +Inf.
    pub buckets: Vec<(Option<f64>, u64)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Snapshot {
    pub elapsed_ms: u64,
    pub values: BTreeMap<String, u64>,
    #[serde(skip_serializing)]
    pub histograms: BTreeMap<String, Histogram>,
}

#[derive(Debug, Serialize)]
pub struct Percentiles {
    pub samples: u64,
    /// Bucket upper bounds, in milliseconds; None means unavailable or overflow.
    pub p50_upper_ms: Option<f64>,
    pub p95_upper_ms: Option<f64>,
    pub p99_upper_ms: Option<f64>,
}

/// Return bucket upper bounds for the interval, or None for inconsistent snapshots.
pub fn interval(start: &Histogram, end: &Histogram) -> Option<Percentiles> {
    if start.buckets.len() != end.buckets.len() || end.count < start.count {
        return None;
    }
    let count = end.count - start.count;
    if count == 0 {
        return None;
    }
    let mut buckets = Vec::with_capacity(end.buckets.len());
    let mut previous = 0;
    for ((a_bound, a), (b_bound, b)) in start.buckets.iter().zip(&end.buckets) {
        if a_bound != b_bound || b < a {
            return None;
        }
        let cumulative = b - a;
        if cumulative < previous {
            return None;
        }
        previous = cumulative;
        buckets.push((*b_bound, cumulative));
    }
    if buckets.last().copied() != Some((None, count)) {
        return None;
    }
    let percentile = |percent: u64| {
        let rank = ((count as u128 * percent as u128).div_ceil(100)) as u64;
        buckets
            .iter()
            .find(|(_, cumulative)| *cumulative >= rank)
            .and_then(|(bound, _)| bound.map(|seconds| seconds * 1000.0))
    };
    Some(Percentiles {
        samples: count,
        p50_upper_ms: percentile(50),
        p95_upper_ms: percentile(95),
        p99_upper_ms: percentile(99),
    })
}

/// Parse only the known metric names and validate complete histogram snapshots.
pub fn parse(text: &str, elapsed_ms: u64) -> Snapshot {
    let mut values = BTreeMap::new();
    let mut buckets: BTreeMap<&str, Vec<(Option<f64>, u64)>> = BTreeMap::new();
    let mut counts: BTreeMap<&str, u64> = BTreeMap::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        let Ok(number) = value.trim().parse::<u64>() else {
            continue;
        };
        if GAUGES_AND_COUNTERS.contains(&key) {
            values.insert(key.to_owned(), number);
        }
        for name in ["frame", "game_tick", "net_poll", "net_send"] {
            let prefix = format!("slrusted_{name}_seconds_bucket{{le=\"");
            if let Some(bound) = key
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix("\"}"))
            {
                let bound = if bound == "+Inf" {
                    Some(None)
                } else {
                    bound
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .map(Some)
                };
                if let Some(bound) = bound {
                    buckets.entry(name).or_default().push((bound, number));
                }
            }
            if key == format!("slrusted_{name}_seconds_count") {
                counts.insert(name, number);
            }
        }
    }
    let mut histograms = BTreeMap::new();
    for (name, rows) in buckets {
        let Some(&count) = counts.get(name) else {
            continue;
        };
        let valid = rows.last().copied() == Some((None, count))
            && rows.windows(2).all(|w| {
                w[0].1 <= w[1].1
                    && match (w[0].0, w[1].0) {
                        (Some(a), Some(b)) => a < b,
                        (Some(_), None) => true,
                        _ => false,
                    }
            });
        if valid {
            histograms.insert(
                name.to_owned(),
                Histogram {
                    count,
                    buckets: rows,
                },
            );
        }
    }
    Snapshot {
        elapsed_ms,
        values,
        histograms,
    }
}

/// Scrape the built-in HTTP endpoint. The limit and timeout bound external input.
pub fn scrape(addr: SocketAddr, elapsed_ms: u64) -> Result<Snapshot, String> {
    if !addr.ip().is_loopback() {
        return Err("metrics endpoint must be loopback".into());
    }
    let mut stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|e| e.to_string())?;
    stream
        .write_all(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .map_err(|e| e.to_string())?;
    let mut response = String::new();
    stream
        .take(READ_LIMIT + 1)
        .read_to_string(&mut response)
        .map_err(|e| e.to_string())?;
    if response.len() as u64 > READ_LIMIT {
        return Err("metrics response too large".into());
    }
    let (headers, body) = response
        .split_once("\r\n\r\n")
        .ok_or("invalid metrics HTTP response")?;
    if !headers.starts_with("HTTP/1.1 200 ") {
        return Err("metrics endpoint returned an error".into());
    }
    Ok(parse(body, elapsed_ms))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_uses_difference_of_cumulative_buckets() {
        let a = Histogram {
            count: 2,
            buckets: vec![(Some(0.001), 1), (Some(0.002), 2), (None, 2)],
        };
        let b = Histogram {
            count: 6,
            buckets: vec![(Some(0.001), 3), (Some(0.002), 5), (None, 6)],
        };
        let p = interval(&a, &b).unwrap();
        assert_eq!(p.samples, 4);
        assert_eq!(p.p50_upper_ms, Some(1.0));
        assert_eq!(p.p95_upper_ms, None);
        assert_eq!(p.p99_upper_ms, None);
        assert!(interval(&b, &a).is_none());
    }

    #[test]
    fn invalid_or_inconsistent_histograms_do_not_produce_percentiles() {
        let valid = "slrusted_players 3\nslrusted_active_connections 2\nslrusted_message_events_delivered_total 7\nslrusted_fragment_assemblies 4\nslrusted_game_tick_seconds_bucket{le=\"0.001\"} 1\nslrusted_game_tick_seconds_bucket{le=\"+Inf\"} 2\nslrusted_game_tick_seconds_count 2\n";
        let snap = parse(valid, 10);
        assert_eq!(snap.values["slrusted_players"], 3);
        assert_eq!(snap.values["slrusted_active_connections"], 2);
        assert_eq!(snap.values["slrusted_message_events_delivered_total"], 7);
        assert_eq!(snap.values["slrusted_fragment_assemblies"], 4);
        assert_eq!(snap.histograms["game_tick"].count, 2);
        assert!(
            parse(&valid.replace("seconds_count 2", "seconds_count 3"), 10)
                .histograms
                .is_empty()
        );
        assert!(
            parse(&valid.replace("+Inf", "NaN"), 10)
                .histograms
                .is_empty()
        );
    }
}
