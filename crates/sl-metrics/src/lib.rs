//! Lightweight measurement for the server: fixed-bucket latency histograms, monotonic
//! counters and named gauges, plus a Prometheus text exposition.
//!
//! Recording is a handful of relaxed atomic operations (no allocation, no locks, no clock
//! formatting); the whole registry is off until [`Metrics::set_enabled`] turns it on, so an
//! unconfigured server pays one relaxed load per probe. Histograms keep every sample in
//! 64 log-spaced buckets from 1 µs to ~18 s, which bounds memory regardless of run length
//! and gives mean/p50/p95/p99/max at bucket resolution.
//!
//! Security: this crate never formats player ids, user ids, addresses or keys. Metric names
//! are compile-time constants; label values, when exported, come from fixed enums only.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

mod export;
pub use export::prometheus;
pub mod http;

/// Histogram bucket count. Bucket `i` covers durations below `2^((i+1)/2)` microseconds
/// (two buckets per octave), from 1 µs up to ~18 s; the last bucket is the overflow.
pub const BUCKETS: usize = 64;

/// The upper bound of bucket `i` in nanoseconds (`+Inf` for the overflow bucket).
pub fn bucket_bound_ns(i: usize) -> u64 {
    if i + 1 >= BUCKETS {
        return u64::MAX;
    }
    // 2^(i/2) µs: even buckets are exact powers of two, odd buckets multiply by sqrt(2)
    // (181/128 ≈ 1.4140625, exact in integer arithmetic so bounds stay strictly monotone).
    let octave = i / 2;
    (1u64 << octave.min(40)) * if i % 2 == 1 { 181_000 } else { 128_000 } / 128
}

fn bucket_of(ns: u64) -> usize {
    // Binary search over the monotone bounds; 6 comparisons, no floating point.
    let mut lo = 0;
    let mut hi = BUCKETS - 1;
    while lo < hi {
        let mid = (lo + hi) / 2;
        if ns < bucket_bound_ns(mid) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

/// One latency histogram: count, sum and max exactly; the distribution per bucket.
#[derive(Debug)]
pub struct Histogram {
    buckets: [AtomicU64; BUCKETS],
    count: AtomicU64,
    sum_ns: AtomicU64,
    max_ns: AtomicU64,
}

impl Default for Histogram {
    fn default() -> Self {
        Self {
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            count: AtomicU64::new(0),
            sum_ns: AtomicU64::new(0),
            max_ns: AtomicU64::new(0),
        }
    }
}

impl Histogram {
    pub fn record_ns(&self, ns: u64) {
        self.buckets[bucket_of(ns)].fetch_add(1, Relaxed);
        self.count.fetch_add(1, Relaxed);
        self.sum_ns.fetch_add(ns, Relaxed);
        self.max_ns.fetch_max(ns, Relaxed);
    }

    pub fn record(&self, d: Duration) {
        self.record_ns(d.as_nanos().min(u64::MAX as u128) as u64);
    }

    pub fn snapshot(&self) -> HistogramSnapshot {
        let count = self.count.load(Relaxed);
        let sum_ns = self.sum_ns.load(Relaxed);
        let buckets: [u64; BUCKETS] = std::array::from_fn(|i| self.buckets[i].load(Relaxed));
        // Approximate percentile: the upper bound of the bucket containing the rank.
        let percentile = |p: f64| -> u64 {
            if count == 0 {
                return 0;
            }
            let rank = ((count as f64 * p).ceil() as u64).max(1);
            let mut seen = 0u64;
            for (i, &n) in buckets.iter().enumerate() {
                seen += n;
                if seen >= rank {
                    return bucket_bound_ns(i).min(self.max_ns.load(Relaxed).max(1));
                }
            }
            self.max_ns.load(Relaxed)
        };
        HistogramSnapshot {
            count,
            mean_ns: sum_ns.checked_div(count).unwrap_or(0),
            p50_ns: percentile(0.50),
            p95_ns: percentile(0.95),
            p99_ns: percentile(0.99),
            max_ns: self.max_ns.load(Relaxed),
            buckets,
        }
    }
}

/// A point-in-time reading of a [`Histogram`]. Percentiles are bucket upper bounds.
#[derive(Clone, Debug)]
pub struct HistogramSnapshot {
    pub count: u64,
    pub mean_ns: u64,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
    pub max_ns: u64,
    pub buckets: [u64; BUCKETS],
}

impl HistogramSnapshot {
    /// `name: mean ... p50 ... p95 ... p99 ... max ... (n samples)`, microseconds.
    pub fn format_us(&self, name: &str) -> String {
        let us = |ns: u64| ns as f64 / 1000.0;
        format!(
            "{name}: mean {:.1} p50 {:.1} p95 {:.1} p99 {:.1} max {:.1} us (n={})",
            us(self.mean_ns),
            us(self.p50_ns),
            us(self.p95_ns),
            us(self.p99_ns),
            us(self.max_ns),
            self.count
        )
    }
}

/// A monotonic counter.
#[derive(Debug, Default)]
pub struct Counter(AtomicU64);

impl Counter {
    pub fn inc(&self) {
        self.add(1);
    }
    pub fn add(&self, n: u64) {
        self.0.fetch_add(n, Relaxed);
    }
    pub fn get(&self) -> u64 {
        self.0.load(Relaxed)
    }
}

/// A named gauge set by the owner each tick (queue depth, object count, memory...).
#[derive(Debug, Default)]
pub struct Gauge(AtomicU64);

impl Gauge {
    pub fn set(&self, v: u64) {
        self.0.store(v, Relaxed);
    }
    pub fn get(&self) -> u64 {
        self.0.load(Relaxed)
    }
}

/// The probe scopes: one histogram per measured region of the frame. Keep this list in
/// sync with [`Metrics::histograms`] and the names in `docs/observability.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    /// The whole game frame (poll, events, gameplay, send tick).
    Frame,
    /// Transport + Mirror receive and event translation (`NetDriver::poll`).
    NetPoll,
    /// Draining and handling Mirror server events (game message routing).
    Events,
    /// The gameplay simulation block (`Session::update_with_doors` and doors).
    GameTick,
    /// Mirror send tick: entity states, batching, transport flush.
    NetSend,
    /// Preauthentication processing (`Preauth::tick` and challenge decisions).
    Preauth,
    /// One round rebuild (`build_round`).
    RoundBuild,
}

pub const PROBES: [Probe; 7] = [
    Probe::Frame,
    Probe::NetPoll,
    Probe::Events,
    Probe::GameTick,
    Probe::NetSend,
    Probe::Preauth,
    Probe::RoundBuild,
];

impl Probe {
    pub fn name(self) -> &'static str {
        match self {
            Probe::Frame => "frame",
            Probe::NetPoll => "net_poll",
            Probe::Events => "events",
            Probe::GameTick => "game_tick",
            Probe::NetSend => "net_send",
            Probe::Preauth => "preauth",
            Probe::RoundBuild => "round_build",
        }
    }
}

/// Network-thread snapshot. Durations are cumulative nanoseconds; CPU is unavailable
/// until the platform clock supplies a sample. Queue sizes are point-in-time values.
#[derive(Clone, Copy, Debug, Default)]
pub struct NetworkThreadSnapshot {
    pub state: u64,
    pub commands: u64,
    pub command_bytes: u64,
    pub events: u64,
    pub event_bytes: u64,
    pub commands_processed: u64,
    pub events_processed: u64,
    pub command_latency_ns: u64,
    pub event_latency_ns: u64,
    pub work_ns: u64,
    pub wait_ns: u64,
    pub cpu_ns: Option<u64>,
    pub cpu_sample_wall_ns: Option<u64>,
    pub stale_commands: u64,
    pub overflows: u64,
}
/// The server's metric registry. Construct once, share by reference; every method is safe
/// to call while disabled and costs one relaxed atomic load in that case.
#[derive(Debug)]
pub struct Metrics {
    enabled: AtomicBool,
    pub network_transport_thread: Gauge,
    pub network_thread_in_flight_commands: Gauge,
    pub network_thread_in_flight_bytes: Gauge,
    network_thread: std::sync::Mutex<Option<NetworkThreadSnapshot>>,
    histograms: [Histogram; 7],
    // Network counters.
    pub datagrams_in: Counter,
    pub datagrams_out: Counter,
    pub bytes_in: Counter,
    pub bytes_out: Counter,
    pub batches_in: Counter,
    pub batches_out: Counter,
    pub messages_in: Counter,
    pub messages_out: Counter,
    /// Message events delivered from Mirror to its consumer, not completed gameplay handlers.
    pub message_events_delivered: Counter,
    pub malformed_disconnects: Counter,
    pub fragments_dropped: Counter,
    pub fragment_timeouts: Counter,
    pub send_queue_drops: Counter,
    pub reliable_queue_overflows: Counter,
    pub reliable_effective_acks: Counter,
    pub reliable_retransmits: Counter,
    pub preauth_rejected: Counter,
    pub preauth_challenges: Counter,
    pub auth_failed: Counter,
    pub auth_ok: Counter,
    pub connections: Counter,
    pub disconnections: Counter,
    pub round_restarts: Counter,
    pub rate_limited: Counter,
    // Replication, accumulated once per Mirror send tick from `last_send_stats` and the prepared
    // tick plan. A cumulative counter and a per-tick gauge are both reported: the counter is
    // rate-calculable, the gauge is the most recent tick.
    pub replication_ticks: Counter,
    pub replication_states: Counter,
    pub replication_entity_states: Counter,
    pub replication_payload_bytes: Counter,
    pub replication_packed_bytes: Counter,
    pub replication_shared_states: Counter,
    pub replication_uncached_states: Counter,
    pub replication_batches: Counter,
    pub replication_batch_bytes: Counter,
    // Gauges, refreshed by the owner.
    pub players: Gauge,
    /// Current Mirror connections, excluding the local server host.
    pub active_connections: Gauge,
    pub net_objects: Gauge,
    pub physics_bodies: Gauge,
    pub send_queue_datagrams: Gauge,
    pub send_queue_bytes: Gauge,
    pub reliable_queue_bytes: Gauge,
    pub pending_requests: Gauge,
    pub fragment_assemblies: Gauge,
    pub resident_bytes: Gauge,
    /// Objects with a delta in the last prepared send tick.
    pub replication_last_states: Gauge,
    /// Entity states the last send tick put into reliable batchers.
    pub replication_last_entity_states: Gauge,
    /// Serialized owner+observer payload bytes of the last prepared tick.
    pub replication_last_payload_bytes: Gauge,
    /// Cached packed bytes of the last prepared tick (bounded by the packed-cache budget).
    pub replication_last_packed_bytes: Gauge,
    /// Entries whose owner and observer variants are the same bytes.
    pub replication_last_shared_states: Gauge,
    /// Entries over the packed-cache bound, encoded on emit.
    pub replication_last_uncached_states: Gauge,
    /// Batches the last send tick handed to the transport.
    pub replication_last_batches: Gauge,
    pub replication_last_batch_bytes: Gauge,
    /// Highest single-peer reliable backlog seen since start (bytes queued plus in flight).
    pub reliable_peer_peak_bytes: Gauge,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            network_thread: std::sync::Mutex::new(None),
            network_transport_thread: Gauge::default(),
            network_thread_in_flight_commands: Gauge::default(),
            network_thread_in_flight_bytes: Gauge::default(),
            histograms: std::array::from_fn(|_| Histogram::default()),
            datagrams_in: Counter::default(),
            datagrams_out: Counter::default(),
            bytes_in: Counter::default(),
            bytes_out: Counter::default(),
            batches_in: Counter::default(),
            batches_out: Counter::default(),
            messages_in: Counter::default(),
            messages_out: Counter::default(),
            message_events_delivered: Counter::default(),
            malformed_disconnects: Counter::default(),
            fragments_dropped: Counter::default(),
            fragment_timeouts: Counter::default(),
            send_queue_drops: Counter::default(),
            reliable_queue_overflows: Counter::default(),
            reliable_effective_acks: Counter::default(),
            reliable_retransmits: Counter::default(),
            preauth_rejected: Counter::default(),
            preauth_challenges: Counter::default(),
            auth_failed: Counter::default(),
            auth_ok: Counter::default(),
            connections: Counter::default(),
            disconnections: Counter::default(),
            round_restarts: Counter::default(),
            rate_limited: Counter::default(),
            replication_ticks: Counter::default(),
            replication_states: Counter::default(),
            replication_entity_states: Counter::default(),
            replication_payload_bytes: Counter::default(),
            replication_packed_bytes: Counter::default(),
            replication_shared_states: Counter::default(),
            replication_uncached_states: Counter::default(),
            replication_batches: Counter::default(),
            replication_batch_bytes: Counter::default(),
            players: Gauge::default(),
            active_connections: Gauge::default(),
            net_objects: Gauge::default(),
            physics_bodies: Gauge::default(),
            send_queue_datagrams: Gauge::default(),
            send_queue_bytes: Gauge::default(),
            reliable_queue_bytes: Gauge::default(),
            pending_requests: Gauge::default(),
            fragment_assemblies: Gauge::default(),
            resident_bytes: Gauge::default(),
            replication_last_states: Gauge::default(),
            replication_last_entity_states: Gauge::default(),
            replication_last_payload_bytes: Gauge::default(),
            replication_last_packed_bytes: Gauge::default(),
            replication_last_shared_states: Gauge::default(),
            replication_last_uncached_states: Gauge::default(),
            replication_last_batches: Gauge::default(),
            replication_last_batch_bytes: Gauge::default(),
            reliable_peer_peak_bytes: Gauge::default(),
        }
    }
}

impl Metrics {
    /// Replace the latest experimental network-thread sample.
    pub fn set_network_thread(&self, snapshot: NetworkThreadSnapshot) {
        if self.enabled() {
            *self
                .network_thread
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(snapshot);
        }
    }

    pub fn network_thread(&self) -> Option<NetworkThreadSnapshot> {
        *self
            .network_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Relaxed);
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Relaxed)
    }

    pub fn histogram(&self, probe: Probe) -> &Histogram {
        &self.histograms[probe as usize]
    }

    /// Records a duration when enabled.
    pub fn record(&self, probe: Probe, d: Duration) {
        if self.enabled() {
            self.histogram(probe).record(d);
        }
    }

    /// Times a scope: returns the elapsed time whether enabled or not (the caller may need
    /// it), recording it only while enabled.
    pub fn timed(&self, probe: Probe, start: Instant) -> Duration {
        let d = start.elapsed();
        self.record(probe, d);
        d
    }

    /// All histograms with their probe names, for reports.
    pub fn histograms(&self) -> impl Iterator<Item = (Probe, HistogramSnapshot)> + '_ {
        PROBES
            .into_iter()
            .map(|p| (p, self.histogram(p).snapshot()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_bounds_are_monotone() {
        for i in 1..BUCKETS {
            assert!(bucket_bound_ns(i) > bucket_bound_ns(i - 1), "bucket {i}");
        }
        assert_eq!(bucket_bound_ns(0), 1000); // 1 µs
        assert_eq!(bucket_bound_ns(1), 1414); // ~sqrt(2) µs (181/128)
        assert_eq!(bucket_bound_ns(2), 2000);
        assert_eq!(bucket_bound_ns(BUCKETS - 1), u64::MAX);
    }

    #[test]
    fn percentiles_and_mean() {
        let h = Histogram::default();
        for _ in 0..98 {
            h.record_ns(10_000); // 10 us
        }
        h.record_ns(1_000_000); // 1 ms
        h.record_ns(50_000_000); // 50 ms
        let s = h.snapshot();
        assert_eq!(s.count, 100);
        assert_eq!(s.max_ns, 50_000_000);
        assert!(s.mean_ns > 10_000 && s.mean_ns < 600_000);
        assert!(s.p50_ns <= 20_000, "p50 {}", s.p50_ns);
        assert!(s.p99_ns >= 1_000_000, "p99 {}", s.p99_ns);
        // The percentile is clamped to the observed max, not the bucket bound.
        assert!(s.p99_ns <= s.max_ns);
    }

    #[test]
    fn disabled_metrics_do_not_record() {
        let m = Metrics::default();
        m.record(Probe::Frame, Duration::from_micros(100));
        assert_eq!(m.histogram(Probe::Frame).snapshot().count, 0);
        m.set_enabled(true);
        m.record(Probe::Frame, Duration::from_micros(100));
        assert_eq!(m.histogram(Probe::Frame).snapshot().count, 1);
        // Counters and gauges work regardless (they are cheap and always meaningful).
        m.connections.inc();
        assert_eq!(m.connections.get(), 1);
    }

    #[test]
    fn empty_snapshot_is_zero() {
        let s = Histogram::default().snapshot();
        assert_eq!((s.count, s.mean_ns, s.p99_ns, s.max_ns), (0, 0, 0, 0));
    }
}
