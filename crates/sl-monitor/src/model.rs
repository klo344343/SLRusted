//! Tabs, history rings, connection state and the value formatting shared by the UI.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use serde::Serialize;
use sl_telemetry::{LogEntry, Snapshot};

/// Default number of one-second samples retained per series (ten minutes at 1 Hz).
pub const HISTORY_CAPACITY: usize = 600;
/// Default bounded log buffer in the monitor.
pub const LOG_CAPACITY: usize = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Overview,
    CpuWorkers,
    Gameplay,
    Physics,
    Network,
    Memory,
    Profiler,
    Logs,
}

impl Tab {
    pub const ALL: [Tab; 8] = [
        Tab::Overview,
        Tab::CpuWorkers,
        Tab::Gameplay,
        Tab::Physics,
        Tab::Network,
        Tab::Memory,
        Tab::Profiler,
        Tab::Logs,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Overview => "Overview",
            Tab::CpuWorkers => "CPU & Workers",
            Tab::Gameplay => "Gameplay",
            Tab::Physics => "Physics",
            Tab::Network => "Network",
            Tab::Memory => "Memory",
            Tab::Profiler => "Profiler",
            Tab::Logs => "Logs",
        }
    }

    pub fn number(self) -> usize {
        Tab::ALL
            .iter()
            .position(|tab| *tab == self)
            .unwrap_or_default()
    }

    pub fn next(self) -> Self {
        Tab::ALL[(self.number() + 1) % Tab::ALL.len()]
    }

    pub fn previous(self) -> Self {
        Tab::ALL[(self.number() + Tab::ALL.len() - 1) % Tab::ALL.len()]
    }

    pub fn from_number(number: usize) -> Option<Self> {
        Tab::ALL.get(number.saturating_sub(1)).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortMode {
    P95,
    P99,
    Max,
    Mean,
    Total,
    Samples,
    Name,
}

impl SortMode {
    pub const ALL: [SortMode; 7] = [
        SortMode::P95,
        SortMode::P99,
        SortMode::Max,
        SortMode::Mean,
        SortMode::Total,
        SortMode::Samples,
        SortMode::Name,
    ];

    pub fn title(self) -> &'static str {
        match self {
            SortMode::P95 => "p95",
            SortMode::P99 => "p99",
            SortMode::Max => "max",
            SortMode::Mean => "mean",
            SortMode::Total => "total",
            SortMode::Samples => "samples",
            SortMode::Name => "name",
        }
    }

    pub fn next(self) -> Self {
        SortMode::ALL[(SortMode::ALL
            .iter()
            .position(|mode| *mode == self)
            .unwrap_or(0)
            + 1)
            % SortMode::ALL.len()]
    }
}

/// One bounded history series. `None` is a gap: the measurement was unavailable, and the graph
/// must not draw it as zero.
#[derive(Clone, Debug)]
pub struct Series {
    values: VecDeque<Option<f64>>,
    capacity: usize,
}

impl Series {
    pub fn new(capacity: usize) -> Self {
        Self {
            values: VecDeque::with_capacity(capacity.max(1)),
            capacity: capacity.max(1),
        }
    }

    pub fn push(&mut self, value: Option<f64>) {
        if self.values.len() >= self.capacity {
            self.values.pop_front();
        }
        self.values.push_back(value);
    }

    pub fn clear(&mut self) {
        self.values.clear();
    }

    pub fn values(&self) -> impl Iterator<Item = Option<f64>> + '_ {
        self.values.iter().copied()
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn last(&self) -> Option<f64> {
        self.values.back().copied().flatten()
    }

    pub fn maximum(&self) -> Option<f64> {
        self.values
            .iter()
            .filter_map(|value| *value)
            .filter(|value| value.is_finite())
            .fold(None, |max: Option<f64>, value| {
                Some(max.map_or(value, |max| max.max(value)))
            })
    }

    /// A compact unicode trend line for a table cell. Gaps are `·`.
    pub fn trend(&self, width: usize) -> String {
        const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
        let width = width.max(1);
        let samples: Vec<Option<f64>> = self
            .values
            .iter()
            .rev()
            .take(width)
            .rev()
            .copied()
            .collect();
        if samples.is_empty() {
            return String::new();
        }
        let max = samples
            .iter()
            .filter_map(|value| *value)
            .filter(|value| value.is_finite())
            .fold(0.0_f64, f64::max);
        samples
            .iter()
            .map(|value| match value {
                None => '·',
                Some(value) if !value.is_finite() => '·',
                Some(value) if max <= 0.0 => BLOCKS[0],
                Some(value) => {
                    let normalized = (value.max(0.0) / max).clamp(0.0, 1.0);
                    BLOCKS[((normalized * (BLOCKS.len() - 1) as f64).round() as usize)
                        .min(BLOCKS.len() - 1)]
                }
            })
            .collect()
    }
}

/// All history graphs, each bounded to [`HISTORY_CAPACITY`] samples.
#[derive(Clone, Debug)]
pub struct History {
    pub tps: Series,
    pub tick_p50: Series,
    pub tick_p95: Series,
    pub tick_p99: Series,
    pub cpu_process: Series,
    pub cpu_owner: Series,
    pub owner_wait: Series,
    pub rss: Series,
    pub net_in: Series,
    pub net_out: Series,
    pub physics_hz: Series,
    pub queue_depth: Series,
    pub profiler: std::collections::BTreeMap<String, Series>,
}

impl Default for History {
    fn default() -> Self {
        Self::new(HISTORY_CAPACITY)
    }
}

impl History {
    pub fn new(capacity: usize) -> Self {
        Self {
            tps: Series::new(capacity),
            tick_p50: Series::new(capacity),
            tick_p95: Series::new(capacity),
            tick_p99: Series::new(capacity),
            cpu_process: Series::new(capacity),
            cpu_owner: Series::new(capacity),
            owner_wait: Series::new(capacity),
            rss: Series::new(capacity),
            net_in: Series::new(capacity),
            net_out: Series::new(capacity),
            physics_hz: Series::new(capacity),
            queue_depth: Series::new(capacity),
            profiler: std::collections::BTreeMap::new(),
        }
    }

    pub fn clear(&mut self) {
        for series in [
            &mut self.tps,
            &mut self.tick_p50,
            &mut self.tick_p95,
            &mut self.tick_p99,
            &mut self.cpu_process,
            &mut self.cpu_owner,
            &mut self.owner_wait,
            &mut self.rss,
            &mut self.net_in,
            &mut self.net_out,
            &mut self.physics_hz,
            &mut self.queue_depth,
        ] {
            series.clear();
        }
        self.profiler.clear();
    }

    /// Keeps only rows present in the current snapshot; bounded by `MAX_PROFILER_HISTORY`.
    pub fn sync_profiler_rows(&mut self, names: &[String], capacity: usize) {
        const MAX_PROFILER_HISTORY: usize = 32;
        self.profiler
            .retain(|name, _| names.iter().any(|current| current == name));
        for name in names.iter().take(MAX_PROFILER_HISTORY) {
            self.profiler
                .entry(name.clone())
                .or_insert_with(|| Series::new(capacity));
        }
        if self.profiler.len() > MAX_PROFILER_HISTORY {
            while self.profiler.len() > MAX_PROFILER_HISTORY {
                if let Some(key) = self.profiler.keys().next().cloned() {
                    self.profiler.remove(&key);
                }
            }
        }
    }
}

/// What the poller last managed to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Telemetry,
    Prometheus,
    FileLog,
}

impl SourceKind {
    pub fn title(self) -> &'static str {
        match self {
            SourceKind::Telemetry => "telemetry",
            SourceKind::Prometheus => "prometheus",
            SourceKind::FileLog => "log file",
        }
    }
}

#[derive(Clone, Debug)]
pub enum Connection {
    Connecting,
    Live {
        since: Instant,
    },
    Degraded {
        error: String,
        failures: u32,
        since: Instant,
    },
    Disconnected {
        error: String,
        failures: u32,
        since: Instant,
    },
}

impl Connection {
    pub fn is_live(&self) -> bool {
        matches!(self, Connection::Live { .. })
    }

    pub fn label(&self) -> String {
        match self {
            Connection::Connecting => "connecting".to_owned(),
            Connection::Live { .. } => "live".to_owned(),
            Connection::Degraded { failures, .. } => format!("stale (failure {failures})"),
            Connection::Disconnected { failures, .. } => {
                format!("disconnected (retry {failures})")
            }
        }
    }

    pub fn detail(&self) -> Option<(&str, u32)> {
        match self {
            Connection::Degraded {
                error, failures, ..
            }
            | Connection::Disconnected {
                error, failures, ..
            } => Some((error.as_str(), *failures)),
            _ => None,
        }
    }

    pub fn since(&self) -> Option<Instant> {
        match self {
            Connection::Live { since }
            | Connection::Degraded { since, .. }
            | Connection::Disconnected { since, .. } => Some(*since),
            Connection::Connecting => None,
        }
    }
}

/// Derived rates and per-worker occupancy computed from counter deltas. Kept separate from the
/// snapshot so a missing delta stays `None` rather than overwriting a server measurement.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Derived {
    pub network_cpu_percent: Option<f64>,
    pub tick_rate: Option<f64>,
    pub net_in_bps: Option<f64>,
    pub net_out_bps: Option<f64>,
    pub packets_in_ps: Option<f64>,
    pub packets_out_ps: Option<f64>,
    pub physics_hz: Option<f64>,
    pub tasks_per_sec: Option<f64>,
    pub executed_per_sec: Option<f64>,
    pub rejections_per_sec: Option<f64>,
    pub fallbacks_per_sec: Option<f64>,
    pub scope_joins_per_sec: Option<f64>,
    pub owner_assist_per_sec: Option<f64>,
    pub missed_deadlines_interval: Option<f64>,
    /// Wall occupancy of each stable worker over the last interval, percent (not CPU).
    pub worker_occupancy_percent: Vec<Option<f64>>,
    pub interval_secs: Option<f64>,
}

/// The last received measurement and everything derived from it.
#[derive(Clone, Debug)]
pub struct TelemetryState {
    pub snapshot: Snapshot,
    pub received_at: Option<Instant>,
    pub source: Option<SourceKind>,
    pub fetch_ms: Option<u64>,
    pub tick_rate_from_samples: Option<f64>,
}

impl Default for TelemetryState {
    fn default() -> Self {
        Self {
            snapshot: Snapshot::empty(),
            received_at: None,
            source: None,
            fetch_ms: None,
            tick_rate_from_samples: None,
        }
    }
}

/// Bounded log view with a substring filter and follow-tail mode.
#[derive(Clone, Debug)]
pub struct LogView {
    pub entries: VecDeque<LogEntry>,
    pub capacity: usize,
    pub filter: String,
    pub editing_filter: bool,
    pub follow: bool,
    pub scroll: u16,
    last_server_seq: u64,
}

impl Default for LogView {
    fn default() -> Self {
        Self {
            entries: VecDeque::with_capacity(LOG_CAPACITY),
            capacity: LOG_CAPACITY,
            filter: String::new(),
            editing_filter: false,
            follow: true,
            scroll: 0,
            last_server_seq: 0,
        }
    }
}

impl LogView {
    pub fn append_server(&mut self, entries: &[LogEntry]) {
        let restart = entries
            .iter()
            .any(|entry| entry.seq <= self.last_server_seq && self.last_server_seq > 0);
        if restart {
            self.entries.clear();
            self.last_server_seq = 0;
        }
        for entry in entries {
            if entry.seq > self.last_server_seq {
                self.last_server_seq = entry.seq;
                self.push(entry.clone());
            }
        }
    }

    /// Replaces the buffer with a file tail. Used when the server has no in-process ring.
    pub fn replace_file_tail(&mut self, entries: Vec<LogEntry>) {
        self.entries.clear();
        for entry in entries {
            self.push(entry);
        }
    }

    pub fn push(&mut self, entry: LogEntry) {
        if self.entries.len() >= self.capacity {
            self.entries.pop_front();
            if self.scroll > 0 {
                self.scroll = self.scroll.saturating_sub(1);
            }
        }
        self.entries.push_back(entry);
        if self.follow {
            self.scroll = 0;
        }
    }

    pub fn filtered(&self) -> Vec<&LogEntry> {
        let needle = self.filter.trim().to_lowercase();
        self.entries
            .iter()
            .filter(|entry| {
                needle.is_empty()
                    || entry.text.to_lowercase().contains(&needle)
                    || entry.level.to_lowercase().contains(&needle)
            })
            .collect()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.last_server_seq = 0;
    }

    pub fn scroll_up(&mut self) {
        self.follow = false;
        self.scroll = self.scroll.saturating_add(1);
    }

    pub fn scroll_down(&mut self) {
        if self.scroll == 0 {
            self.follow = true;
        } else {
            self.scroll = self.scroll.saturating_sub(1);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Formatting
// ---------------------------------------------------------------------------------------------

pub const NA: &str = "N/A";

/// A one-colour message line for panels.
pub fn message(text: impl Into<String>, color: Color) -> Line<'static> {
    Line::from(Span::styled(text.into(), Style::default().fg(color)))
}

/// A label whose value is unavailable.
pub fn na_line(label: &'static str) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            format!("{label:<18} "),
            Style::default().fg(Color::Rgb(118, 138, 148)),
        ),
        Span::styled(
            NA.to_owned(),
            Style::default().fg(Color::Rgb(118, 138, 148)),
        ),
    ])
}

pub fn fmt_ns(value: Option<u64>) -> String {
    let Some(ns) = value else {
        return NA.to_owned();
    };
    let ns = ns as f64;
    if ns < 1_000.0 {
        format!("{ns:.0} ns")
    } else if ns < 1_000_000.0 {
        format!("{:.1} µs", ns / 1_000.0)
    } else if ns < 1_000_000_000.0 {
        format!("{:.2} ms", ns / 1_000_000.0)
    } else {
        format!("{:.2} s", ns / 1_000_000_000.0)
    }
}

pub fn fmt_bytes(value: Option<u64>) -> String {
    let Some(bytes) = value else {
        return NA.to_owned();
    };
    let bytes = bytes as f64;
    const KIB: f64 = 1024.0;
    if bytes < KIB {
        format!("{bytes:.0} B")
    } else if bytes < KIB * KIB {
        format!("{:.1} KiB", bytes / KIB)
    } else if bytes < KIB * KIB * KIB {
        format!("{:.1} MiB", bytes / (KIB * KIB))
    } else {
        format!("{:.2} GiB", bytes / (KIB * KIB * KIB))
    }
}

pub fn fmt_rate(value: Option<f64>) -> String {
    value.map_or_else(
        || NA.to_owned(),
        |value| format!("{}/s", fmt_bytes(Some(value.max(0.0) as u64))),
    )
}

pub fn fmt_percent(value: Option<f64>) -> String {
    value.map_or_else(|| NA.to_owned(), |value| format!("{value:.1}%"))
}

pub fn fmt_count(value: Option<u64>) -> String {
    value.map_or_else(|| NA.to_owned(), format_count)
}

pub fn format_count(value: u64) -> String {
    if value < 1_000 {
        value.to_string()
    } else if value < 1_000_000 {
        format!("{:.1}k", value as f64 / 1_000.0)
    } else {
        format!("{:.2}M", value as f64 / 1_000_000.0)
    }
}

pub fn fmt_hz(value: Option<f64>) -> String {
    value.map_or_else(|| NA.to_owned(), |value| format!("{value:.1} Hz"))
}

pub fn fmt_uptime(seconds: Option<f64>) -> String {
    let Some(seconds) = seconds else {
        return NA.to_owned();
    };
    let total = seconds.max(0.0) as u64;
    let days = total / 86_400;
    let hours = (total % 86_400) / 3_600;
    let minutes = (total % 3_600) / 60;
    let secs = total % 60;
    if days > 0 {
        format!("{days}d {hours:02}:{minutes:02}:{secs:02}")
    } else {
        format!("{hours:02}:{minutes:02}:{secs:02}")
    }
}

pub fn fmt_age(seconds: f64) -> String {
    if seconds < 60.0 {
        format!("{seconds:.0}s")
    } else if seconds < 3_600.0 {
        format!("{:.1}m", seconds / 60.0)
    } else {
        format!("{:.1}h", seconds / 3_600.0)
    }
}

pub fn fmt_since(instant: Option<Instant>) -> String {
    instant.map_or_else(
        || NA.to_owned(),
        |instant| fmt_age(instant.elapsed().as_secs_f64()),
    )
}

pub fn fmt_duration(duration: Duration) -> String {
    fmt_ns(Some(u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)))
}

/// A simple block bar: filled part in `█`, remainder in `░`.
pub fn block_bar(fraction: f64, width: usize) -> String {
    let width = width.max(1);
    let filled = ((fraction.clamp(0.0, 1.0)) * width as f64).round() as usize;
    let filled = filled.min(width);
    format!("{}{}", "█".repeat(filled), "░".repeat(width - filled))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn series_is_bounded_and_gaps_stay_gaps() {
        let mut series = Series::new(3);
        series.push(Some(1.0));
        series.push(None);
        series.push(Some(3.0));
        series.push(Some(4.0));
        let values: Vec<_> = series.values().collect();
        assert_eq!(values, vec![None, Some(3.0), Some(4.0)]);
        assert_eq!(series.last(), Some(4.0));
        assert_eq!(series.maximum(), Some(4.0));
        series.push(None);
        assert_eq!(series.last(), None);
    }

    #[test]
    fn trend_marks_unavailable_samples() {
        let mut series = Series::new(4);
        series.push(Some(1.0));
        series.push(None);
        series.push(Some(2.0));
        let trend = series.trend(4);
        assert_eq!(trend.chars().count(), 3);
        assert!(trend.contains('·'));
    }

    #[test]
    fn log_view_handles_server_restart_and_filter() {
        let mut view = LogView::default();
        view.append_server(&[
            LogEntry {
                seq: 1,
                text: "first".into(),
                level: "RAW".into(),
                unix_ms: None,
            },
            LogEntry {
                seq: 2,
                text: "error: boom".into(),
                level: "ERROR".into(),
                unix_ms: None,
            },
        ]);
        assert_eq!(view.entries.len(), 2);
        view.filter = "boom".into();
        assert_eq!(view.filtered().len(), 1);
        // A lower sequence means the server restarted; the old ring must not linger.
        view.append_server(&[LogEntry {
            seq: 1,
            text: "new".into(),
            level: "RAW".into(),
            unix_ms: None,
        }]);
        assert_eq!(view.entries.len(), 1);
        assert_eq!(view.entries[0].text, "new");
    }

    #[test]
    fn formatting_keeps_missing_distinct_from_zero() {
        assert_eq!(fmt_ns(None), "N/A");
        assert_eq!(fmt_ns(Some(0)), "0 ns");
        assert_eq!(fmt_bytes(None), "N/A");
        assert_eq!(fmt_percent(Some(0.0)), "0.0%");
    }
}
