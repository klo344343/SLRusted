//! Command line and a read-only view of the server's `slrusted.toml`.
//!
//! The monitor never writes the server configuration. It only needs the target rate, the
//! execution mode and the configured Prometheus bind address for display and for the fallback
//! source.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

pub const DEFAULT_TELEMETRY_URL: &str = "http://127.0.0.1:9700/v1/snapshot";
pub const DEFAULT_METRICS_URL: &str = "http://127.0.0.1:9091/metrics";
pub const DEFAULT_INTERVAL_MS: u64 = 1000;

/// Fully resolved runtime options.
#[derive(Clone, Debug)]
pub struct Options {
    pub language: crate::locale::Language,
    pub telemetry_url: Option<String>,
    pub metrics_url: Option<String>,
    pub config_path: Option<PathBuf>,
    pub interval: Duration,
    pub export_dir: PathBuf,
    pub pid: Option<u32>,
    pub log_path: Option<PathBuf>,
    pub server_config: ServerConfigView,
    /// Fetch one snapshot, print it, and exit instead of entering the TUI.
    pub check: bool,
    /// With `--check`, print the raw JSON snapshot instead of a summary.
    pub json: bool,
}

/// The parsed server configuration needed for labels and fallbacks.
#[derive(Clone, Debug, Default)]
pub struct ServerConfigView {
    pub path: Option<PathBuf>,
    pub loaded: bool,
    pub error: Option<String>,
    pub target_tps: Option<f64>,
    pub tickrate: Option<u32>,
    pub runtime_mode: Option<String>,
    pub runtime_workers: Option<u32>,
    pub rapier_workers: Option<u32>,
    pub metrics_enabled: Option<bool>,
    pub prometheus_bind: Option<String>,
}

impl ServerConfigView {
    /// A configured Prometheus endpoint, if `[metrics] prometheus_bind` is non-empty.
    pub fn prometheus_url(&self) -> Option<String> {
        let bind = self.prometheus_bind.as_deref()?.trim();
        if bind.is_empty() {
            return None;
        }
        Some(format!("http://{bind}/metrics"))
    }
}

/// What `main` should do after parsing the command line.
pub enum Parsed {
    Run(Box<Options>),
    Help(String),
    Version(String),
    Error(String),
}

pub fn parse<I, S>(args: I) -> Parsed
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let args: Vec<String> = args.into_iter().map(Into::into).collect();
    let mut telemetry_url = std::env::var("SLRUSTED_MONITOR_TELEMETRY_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| Some(DEFAULT_TELEMETRY_URL.to_owned()));
    let mut metrics_url: Option<String> = std::env::var("SLRUSTED_MONITOR_METRICS_URL")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let mut config_path = std::env::var_os("SLRUSTED_MONITOR_CONFIG").map(PathBuf::from);
    let mut interval_ms = DEFAULT_INTERVAL_MS;
    let mut export_dir = PathBuf::from(".");
    let mut pid = std::env::var("SLRUSTED_MONITOR_PID")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());
    let mut log_path = std::env::var_os("SLRUSTED_MONITOR_LOG").map(PathBuf::from);
    let mut language = crate::locale::Language::English;
    let mut no_telemetry = false;
    let mut no_metrics = false;
    let mut check = false;
    let mut json = false;

    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        let mut take_value = |name: &str| -> Result<String, String> {
            index += 1;
            args.get(index)
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match arg {
            "--help" | "-h" => return Parsed::Help(usage()),
            "--version" | "-V" => return Parsed::Version(version()),
            "--lang" => match take_value("--lang") {
                Ok(value) if value == "en" => language = crate::locale::Language::English,
                Ok(value) if value == "ru" => language = crate::locale::Language::Russian,
                Ok(_) => return Parsed::Error("--lang must be en or ru".into()),
                Err(error) => return Parsed::Error(error),
            },
            "--telemetry" => match take_value("--telemetry") {
                Ok(value) => telemetry_url = Some(value),
                Err(error) => return Parsed::Error(error),
            },
            "--metrics" => match take_value("--metrics") {
                Ok(value) => metrics_url = Some(value),
                Err(error) => return Parsed::Error(error),
            },
            "--config" => match take_value("--config") {
                Ok(value) => config_path = Some(PathBuf::from(value)),
                Err(error) => return Parsed::Error(error),
            },
            "--interval-ms" => match take_value("--interval-ms") {
                Ok(value) => match value.parse::<u64>() {
                    Ok(parsed) if (100..=60_000).contains(&parsed) => interval_ms = parsed,
                    Ok(_) => return Parsed::Error("--interval-ms must be 100..=60000".into()),
                    Err(_) => return Parsed::Error("--interval-ms needs an integer".into()),
                },
                Err(error) => return Parsed::Error(error),
            },
            "--export-dir" => match take_value("--export-dir") {
                Ok(value) => export_dir = PathBuf::from(value),
                Err(error) => return Parsed::Error(error),
            },
            "--pid" => match take_value("--pid") {
                Ok(value) => match value.parse::<u32>() {
                    Ok(parsed) => pid = Some(parsed),
                    Err(_) => return Parsed::Error("--pid needs a process id".into()),
                },
                Err(error) => return Parsed::Error(error),
            },
            "--log" => match take_value("--log") {
                Ok(value) => log_path = Some(PathBuf::from(value)),
                Err(error) => return Parsed::Error(error),
            },
            "--no-telemetry" => no_telemetry = true,
            "--no-metrics" => no_metrics = true,
            "--check" => check = true,
            "--json" => json = true,
            other => return Parsed::Error(format!("unknown argument {other:?}; see --help")),
        }
        index += 1;
    }

    if no_telemetry {
        telemetry_url = None;
    }
    if no_metrics {
        metrics_url = None;
    }
    if telemetry_url.is_none() && metrics_url.is_none() {
        return Parsed::Error("both telemetry and metrics sources are disabled".into());
    }

    if config_path.is_none() {
        let default = PathBuf::from("slrusted.toml");
        if default.is_file() {
            config_path = Some(default);
        }
    }
    let server_config = match &config_path {
        Some(path) => load_server_config(path),
        None => ServerConfigView {
            error: Some("no slrusted.toml found; use --config to point at one".into()),
            ..ServerConfigView::default()
        },
    };
    if metrics_url.is_none() {
        metrics_url = server_config.prometheus_url();
    }
    if metrics_url.is_none() && metrics_configured(&server_config) {
        metrics_url = Some(DEFAULT_METRICS_URL.to_owned());
    }

    Parsed::Run(Box::new(Options {
        language,
        telemetry_url,
        metrics_url,
        config_path,
        interval: Duration::from_millis(interval_ms),
        export_dir,
        pid,
        log_path,
        server_config,
        check,
        json,
    }))
}

fn metrics_configured(view: &ServerConfigView) -> bool {
    view.metrics_enabled.unwrap_or(false)
        || view
            .prometheus_bind
            .as_deref()
            .is_some_and(|bind| !bind.trim().is_empty())
}

/// Reads the small subset of the server configuration the monitor displays.
pub fn load_server_config(path: &Path) -> ServerConfigView {
    let mut view = ServerConfigView {
        path: Some(path.to_path_buf()),
        ..ServerConfigView::default()
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            view.error = Some(format!("{}: {error}", path.display()));
            return view;
        }
    };
    let file: FileConfig = match toml::from_str(&text) {
        Ok(file) => file,
        Err(error) => {
            view.error = Some(format!("{}: {error}", path.display()));
            return view;
        }
    };
    view.loaded = true;
    view.tickrate = file.network.tickrate;
    view.target_tps = view.tickrate.map(f64::from);
    view.runtime_mode = file.runtime.mode;
    view.runtime_workers = file.runtime.workers;
    view.rapier_workers = file.runtime.rapier_workers;
    view.metrics_enabled = file.metrics.enabled;
    view.prometheus_bind = file.metrics.prometheus_bind;
    view
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FileConfig {
    network: NetworkSection,
    runtime: RuntimeSection,
    metrics: MetricsSection,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct NetworkSection {
    tickrate: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RuntimeSection {
    mode: Option<String>,
    workers: Option<u32>,
    rapier_workers: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct MetricsSection {
    enabled: Option<bool>,
    prometheus_bind: Option<String>,
}

pub fn version() -> String {
    format!("sl-monitor {}", env!("CARGO_PKG_VERSION"))
}

pub fn usage() -> String {
    format!(
        "{version}\n\
Interactive, read-only runtime monitor for a local SLRusted server.\n\n\
USAGE:\n  sl-monitor [OPTIONS]\n\n\
OPTIONS:\n\
  --lang en|ru        Interface language (default en)\n\
  --telemetry URL     Structured telemetry snapshot (default {DEFAULT_TELEMETRY_URL})\n\
  --metrics URL       Prometheus text endpoint used as a fallback\n\
  --no-telemetry      Do not try the structured endpoint\n\
  --no-metrics        Do not fall back to Prometheus\n\
  --config FILE       Server slrusted.toml (default: ./slrusted.toml if present)\n\
  --check             Fetch one snapshot and print a summary, then exit\n\
  --json              With --check, print the raw JSON snapshot\n\
  --interval-ms N     Refresh interval, 100..=60000 (default {DEFAULT_INTERVAL_MS})\n\
  --export-dir DIR    Where `e` writes diagnostic snapshots (default .)\n\
  --pid PID           Prefer this server process for local CPU/RSS sampling\n\
  --log FILE          Tail a server log file in the Logs tab\n\
  -h, --help          Show this help\n\
  -V, --version       Show the version\n\n\
ENVIRONMENT:\n\
  SLRUSTED_MONITOR_TELEMETRY_URL, SLRUSTED_MONITOR_METRICS_URL,\n\
  SLRUSTED_MONITOR_CONFIG, SLRUSTED_MONITOR_PID, SLRUSTED_MONITOR_LOG\n\n\
KEYS: 1..8/Tab tabs, F1 help, s/S sort, p pause, e export, r refresh, q/F10 quit",
        version = version(),
        DEFAULT_TELEMETRY_URL = DEFAULT_TELEMETRY_URL,
        DEFAULT_INTERVAL_MS = DEFAULT_INTERVAL_MS,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn parses_explicit_sources_and_interval() {
        let parsed = parse([
            "--telemetry",
            "http://127.0.0.1:1234/v1/snapshot",
            "--no-metrics",
            "--interval-ms",
            "500",
        ]);
        let Parsed::Run(options) = parsed else {
            panic!("expected run");
        };
        assert_eq!(
            options.telemetry_url.as_deref(),
            Some("http://127.0.0.1:1234/v1/snapshot")
        );
        assert!(options.metrics_url.is_none());
        assert_eq!(options.interval, Duration::from_millis(500));
    }

    #[test]
    fn rejects_both_sources_disabled() {
        assert!(matches!(
            parse(["--no-telemetry", "--no-metrics"]),
            Parsed::Error(_)
        ));
    }

    #[test]
    fn loads_the_monitor_fields_and_ignores_the_rest() {
        let path = std::env::temp_dir().join("sl-monitor-config-test.toml");
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(
            file,
            "[network]\ntickrate = 120\nport = 7777\n[metrics]\nenabled = true\nprometheus_bind = \"127.0.0.1:9100\"\n[runtime]\nmode = \"auto\"\nworkers = 4\nrapier_workers = 2\n[unknown]\nx = 1"
        )
        .unwrap();
        let view = load_server_config(&path);
        let _ = std::fs::remove_file(&path);
        assert!(view.loaded);
        assert_eq!(view.tickrate, Some(120));
        assert_eq!(view.target_tps, Some(120.0));
        assert_eq!(view.runtime_mode.as_deref(), Some("auto"));
        assert_eq!(
            view.prometheus_url().as_deref(),
            Some("http://127.0.0.1:9100/metrics")
        );
    }
}
