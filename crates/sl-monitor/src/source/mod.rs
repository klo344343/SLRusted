//! Background polling. The UI thread never performs network or process I/O.

pub mod http;
pub mod prometheus;

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sl_telemetry::{LogEntry, Snapshot, schema::SCHEMA_VERSION};

use crate::config::Options;
use crate::local::{LocalSampler, LocalStats};
use crate::model::SourceKind;

/// One successful poll.
#[derive(Clone, Debug)]
pub struct PollData {
    pub snapshot: Snapshot,
    pub source: SourceKind,
    pub at: Instant,
    pub fetch_ms: u64,
    pub local: LocalStats,
    /// Lines from `--log`; used only when the snapshot carries no server log ring.
    pub log_tail: Vec<LogEntry>,
}

#[derive(Clone, Debug)]
pub enum PollResult {
    Data(Box<PollData>),
    Failure {
        error: String,
        at: Instant,
        local: LocalStats,
        failures: u32,
    },
}

pub struct Poller {
    stop: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    refresh: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Poller {
    pub fn spawn(options: Options, sender: SyncSender<PollResult>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let pause = Arc::new(AtomicBool::new(false));
        let refresh = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let thread_pause = pause.clone();
        let thread_refresh = refresh.clone();
        let handle = thread::Builder::new()
            .name("sl-monitor-poll".into())
            .spawn(move || {
                poll_loop(options, sender, thread_stop, thread_pause, thread_refresh);
            });
        Self {
            stop,
            pause,
            refresh,
            handle: handle.ok(),
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.pause.store(paused, Ordering::Release);
    }

    pub fn is_paused(&self) -> bool {
        self.pause.load(Ordering::Acquire)
    }

    pub fn request_refresh(&self) {
        self.refresh.store(true, Ordering::Release);
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.refresh.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Poller {
    fn drop(&mut self) {
        self.stop();
    }
}

fn poll_loop(
    options: Options,
    sender: SyncSender<PollResult>,
    stop: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    refresh: Arc<AtomicBool>,
) {
    let mut local = LocalSampler::new(options.pid);
    let mut failures = 0u32;
    let mut next_at = Instant::now();
    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }
        if pause.load(Ordering::Acquire) {
            sleep_interruptible(&stop, &refresh, Duration::from_millis(100));
            next_at = Instant::now();
            continue;
        }
        let forced = refresh.swap(false, Ordering::AcqRel);
        if !forced && Instant::now() < next_at {
            let remaining = next_at.saturating_duration_since(Instant::now());
            sleep_interruptible(&stop, &refresh, remaining.min(Duration::from_millis(50)));
            continue;
        }
        let started = Instant::now();
        let fetched = fetch(&options);
        let fetched_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut local_stats = local.sample();
        match fetched {
            Ok((mut snapshot, source, log_tail)) => {
                local.set_pid(snapshot.server.pid);
                if snapshot.server.pid.is_none()
                    && let Some(process) = &local_stats.process
                {
                    snapshot.server.pid = Some(process.pid);
                    snapshot.server.started_unix_ms =
                        Some(process.start_unix_secs.saturating_mul(1_000));
                }
                if snapshot.server.started_unix_ms.is_none() {
                    snapshot.server.started_unix_ms = local_stats
                        .process
                        .as_ref()
                        .filter(|process| Some(process.pid) == snapshot.server.pid)
                        .map(|process| process.start_unix_secs.saturating_mul(1_000));
                }
                fill_local_fallbacks(&mut snapshot, &local_stats);
                let data = PollData {
                    snapshot,
                    source,
                    at: Instant::now(),
                    fetch_ms: fetched_ms,
                    local: local_stats,
                    log_tail,
                };
                failures = 0;
                if send(&sender, PollResult::Data(Box::new(data))).is_err() {
                    break;
                }
                next_at = Instant::now() + options.interval;
            }
            Err(error) => {
                failures = failures.saturating_add(1);
                local_stats.error = Some(error.clone());
                if send(
                    &sender,
                    PollResult::Failure {
                        error,
                        at: Instant::now(),
                        local: local_stats,
                        failures,
                    },
                )
                .is_err()
                {
                    break;
                }
                // Retry quickly at first, then settle at a five-second backoff. The UI stays
                // interactive throughout and keeps the last good snapshot visible.
                let multiplier = failures.min(5);
                next_at = Instant::now() + options.interval * multiplier;
            }
        }
    }
}

fn fill_local_fallbacks(snapshot: &mut Snapshot, local: &LocalStats) {
    // The server's own CPU counters are authoritative when present. Only fill the blanks the
    // Prometheus fallback cannot measure, and never overwrite a server measurement.
    if snapshot.server.pid.is_none()
        && let Some(process) = &local.process
    {
        snapshot.server.pid = Some(process.pid);
        if snapshot.server.started_unix_ms.is_none() {
            snapshot.server.started_unix_ms = Some(process.start_unix_secs.saturating_mul(1_000));
        }
    }
    let matched_process = local
        .process
        .as_ref()
        .filter(|process| Some(process.pid) == snapshot.server.pid);
    let process_cpu = matched_process
        .map(|process| process.cpu_percent)
        .filter(|value| value.is_finite());
    let process_rss = matched_process
        .map(|process| process.rss_bytes)
        .filter(|bytes| *bytes > 0);
    if snapshot.overview.cpu.is_none()
        && let Some(percent) = process_cpu
    {
        snapshot.overview.cpu = Some(sl_telemetry::ProcessCpuSection {
            process_percent: Some(percent),
            ..Default::default()
        });
    }
    if snapshot.overview.memory.is_none()
        && let Some(rss) = process_rss
    {
        snapshot.overview.memory = Some(sl_telemetry::MemorySummary {
            rss_bytes: Some(rss),
            working_set_bytes: None,
        });
    }
    let memory = snapshot.memory.get_or_insert_with(Default::default);
    if memory.rss_bytes.is_none()
        && memory.working_set_bytes.is_none()
        && let Some(rss) = process_rss
    {
        memory.rss_bytes = Some(rss);
    }
    if snapshot.server.uptime_secs.is_none() {
        snapshot.server.uptime_secs = matched_process
            .map(|process| process.start_unix_secs as f64)
            .and_then(|started| {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()?
                    .as_secs_f64();
                Some((now - started).max(0.0))
            });
    }
    if snapshot.server.actual_tps.is_none()
        && let Some(rate) = snapshot.overview.tick.samples
    {
        let _ = rate;
    }
}

/// Fetches one snapshot without starting the UI. Used by `--check` and tests.
pub fn probe_once(options: &Options) -> Result<PollData, String> {
    let started = Instant::now();
    let (mut snapshot, source, log_tail) = fetch(options)?;
    let fetch_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let mut local = LocalSampler::new(options.pid);
    let local_stats = local.sample();
    local.set_pid(snapshot.server.pid);
    fill_local_fallbacks(&mut snapshot, &local_stats);
    Ok(PollData {
        snapshot,
        source,
        at: Instant::now(),
        fetch_ms,
        local: local_stats,
        log_tail,
    })
}

fn fetch(options: &Options) -> Result<(Snapshot, SourceKind, Vec<LogEntry>), String> {
    let mut errors = Vec::new();
    let mut result: Option<(Snapshot, SourceKind)> = None;
    if let Some(url) = &options.telemetry_url {
        match fetch_telemetry(url) {
            Ok(snapshot) => result = Some((snapshot, SourceKind::Telemetry)),
            Err(error) => errors.push(format!("telemetry: {error}")),
        }
    }
    if result.is_none()
        && let Some(url) = &options.metrics_url
    {
        match fetch_prometheus(url, &options.server_config) {
            Ok(snapshot) => result = Some((snapshot, SourceKind::Prometheus)),
            Err(error) => errors.push(format!("prometheus: {error}")),
        }
    }
    let (mut snapshot, source) = result.ok_or_else(|| errors.join("; "))?;
    let log_tail = match &options.log_path {
        Some(path) => tail_log(path, 300).unwrap_or_default(),
        None => Vec::new(),
    };
    if snapshot.logs.is_empty() && !log_tail.is_empty() {
        snapshot.logs = log_tail.clone();
    }
    Ok((snapshot, source, log_tail))
}

fn fetch_telemetry(url: &str) -> Result<Snapshot, String> {
    let parsed = http::parse_http_url(url)?;
    let body = http::get(&parsed)?;
    let snapshot: Snapshot = serde_json::from_slice(&body)
        .map_err(|error| format!("invalid telemetry JSON: {error}"))?;
    if snapshot.schema_version > SCHEMA_VERSION {
        return Err(format!(
            "schema version {} is newer than this monitor ({SCHEMA_VERSION}); update sl-monitor",
            snapshot.schema_version
        ));
    }
    Ok(snapshot)
}

fn fetch_prometheus(
    url: &str,
    config: &crate::config::ServerConfigView,
) -> Result<Snapshot, String> {
    let parsed = http::parse_http_url(url)?;
    let body = http::get(&parsed)?;
    let text = String::from_utf8(body)
        .map_err(|_| "the metrics endpoint returned non-UTF-8 data".to_owned())?;
    prometheus::snapshot(&text, config)
}

fn send(sender: &SyncSender<PollResult>, result: PollResult) -> Result<(), ()> {
    match sender.try_send(result) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(_)) => Ok(()),
        Err(TrySendError::Disconnected(_)) => Err(()),
    }
}

fn sleep_interruptible(stop: &AtomicBool, refresh: &AtomicBool, duration: Duration) {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if stop.load(Ordering::Acquire) || refresh.load(Ordering::Acquire) || duration.is_zero() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

/// Reads at most the last 128 KiB of a log file and returns the last `max_lines` lines.
fn tail_log(path: &Path, max_lines: usize) -> Result<Vec<LogEntry>, String> {
    const MAX_BYTES: u64 = 128 * 1024;
    let mut file =
        std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let length = file
        .metadata()
        .map_err(|error| format!("{}: {error}", path.display()))?
        .len();
    let start = length.saturating_sub(MAX_BYTES);
    file.seek(SeekFrom::Start(start))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        // The first line is likely a partial read.
        lines.remove(0);
    }
    let lines = &lines[lines.len().saturating_sub(max_lines)..];
    Ok(lines
        .iter()
        .enumerate()
        .map(|(index, line)| LogEntry {
            seq: (index + 1) as u64,
            unix_ms: None,
            level: classify_line(line),
            text: truncate(line, 512),
        })
        .collect())
}

fn classify_line(line: &str) -> String {
    let lower = line.trim_start().to_ascii_lowercase();
    if lower.starts_with("error") || lower.starts_with("err") {
        "ERROR".into()
    } else if lower.starts_with("warn") {
        "WARN".into()
    } else if lower.starts_with("info") {
        "INFO".into()
    } else {
        "RAW".into()
    }
}

fn truncate(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_process_fallback_never_uses_another_pid() {
        let mut snapshot = Snapshot::empty();
        snapshot.server.pid = Some(22);
        let local = LocalStats {
            process: Some(crate::local::LocalProcess {
                pid: 11,
                cpu_percent: 70.0,
                rss_bytes: 4096,
                start_unix_secs: 1,
            }),
            ..Default::default()
        };
        fill_local_fallbacks(&mut snapshot, &local);
        assert!(snapshot.overview.cpu.is_none());
        assert!(snapshot.overview.memory.is_none());
        assert!(snapshot.server.uptime_secs.is_none());
    }

    #[test]
    fn tails_only_the_requested_number_of_lines() {
        let path = std::env::temp_dir().join("sl-monitor-tail-test.log");
        let content: String = (0..50).map(|index| format!("line {index}\n")).collect();
        std::fs::write(&path, content).unwrap();
        let entries = tail_log(&path, 10).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(entries.len(), 10);
        assert_eq!(entries[9].text, "line 49");
    }

    #[test]
    fn probe_reads_a_live_snapshot_and_reports_a_lost_server() {
        use crate::config::{Options, ServerConfigView};
        use sl_telemetry::{Snapshot, TelemetryServer};
        let server = TelemetryServer::start("127.0.0.1:0".parse().unwrap()).unwrap();
        let mut published = Snapshot::empty();
        published.server.pid = Some(4242);
        published.server.name = Some("test server".into());
        server.publish(published);
        let options = Options {
            language: crate::locale::Language::English,
            telemetry_url: Some(format!("http://{}/v1/snapshot", server.address())),
            metrics_url: None,
            config_path: None,
            interval: Duration::from_millis(1000),
            export_dir: std::env::temp_dir(),
            pid: None,
            log_path: None,
            server_config: ServerConfigView::default(),
            check: true,
            json: false,
        };
        let data = probe_once(&options).unwrap();
        assert_eq!(data.snapshot.server.pid, Some(4242));
        assert_eq!(data.source, SourceKind::Telemetry);
        drop(server);
        let error = probe_once(&options).unwrap_err();
        assert!(error.contains("telemetry"), "{error}");
    }

    #[test]
    fn missing_log_is_an_error_not_a_panic() {
        assert!(tail_log(Path::new("definitely-missing.log"), 10).is_err());
    }
}
