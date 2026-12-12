//! Repeated-process benchmark harness with exact percentiles.
//!
//! Usage:
//!   sl-profile-harness [--out DIR] [--label NAME] [--warmup N] [--repeat N]
//!                      [--raw] [--env K=V ...] -- <command> [args...]
//!
//! Each run is a fresh child process. Wall time covers spawn through wait. Child
//! CPU time is the aggregate of all process threads, polled from the OS at most
//! every 200 microseconds and sampled once more after `try_wait`. In a
//! multithreaded process, `wall - aggregate CPU` is not a wait measurement: it
//! can be negative and is exported only as the explicitly named signed
//! `wall_minus_cpu_ns`. Use in-process spans for per-thread wait estimates.

use sl_profiling::clock;
use sl_profiling::report::{json_string, metric_json};
use sl_profiling::stats::MetricSummary;
use std::env;
use std::error::Error;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::process::{Command, ExitStatus};
use std::thread;
use std::time::Duration;

const CPU_POLL_INTERVAL: Duration = Duration::from_micros(200);
const USAGE: &str = "usage: sl-profile-harness [--out DIR] [--label NAME] [--warmup N] \
[--repeat N] [--raw] [--env K=V ...] -- <command> [args...]";

struct Options {
    out: PathBuf,
    label: String,
    warmup: usize,
    repeat: usize,
    raw: bool,
    env: Vec<(String, String)>,
    command: Vec<OsString>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            out: PathBuf::from("target/sl-profile"),
            label: "run".to_owned(),
            warmup: 1,
            repeat: 5,
            raw: false,
            env: Vec::new(),
            command: Vec::new(),
        }
    }
}

fn parse_options() -> Result<Options, Box<dyn Error>> {
    let mut options = Options::default();
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        match text.as_ref() {
            "--out" => {
                options.out = PathBuf::from(next_arg(&mut args, "--out")?);
            }
            "--label" => {
                options.label = next_arg(&mut args, "--label")?
                    .to_string_lossy()
                    .into_owned();
            }
            "--warmup" => {
                options.warmup = parse_count(&next_arg(&mut args, "--warmup")?, "--warmup")?;
            }
            "--repeat" => {
                options.repeat = parse_count(&next_arg(&mut args, "--repeat")?, "--repeat")?;
            }
            "--env" => {
                let pair = next_arg(&mut args, "--env")?.to_string_lossy().into_owned();
                let (key, value) = pair
                    .split_once('=')
                    .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "--env needs K=V"))?;
                if key.is_empty() {
                    return Err(
                        io::Error::new(ErrorKind::InvalidInput, "--env key is empty").into(),
                    );
                }
                options.env.push((key.to_owned(), value.to_owned()));
            }
            "--raw" => options.raw = true,
            "--" => {
                options.command.extend(args);
                break;
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other if other.starts_with('-') => {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    format!("unknown option {other}\n{USAGE}"),
                )
                .into());
            }
            other => {
                // Allow the separator to be omitted: some Windows wrappers strip
                // a bare `--` before native arguments reach the binary.
                options.command.push(OsString::from(other));
                options.command.extend(args);
                break;
            }
        }
    }
    if options.repeat == 0 {
        return Err(io::Error::new(ErrorKind::InvalidInput, "--repeat must be > 0").into());
    }
    if options.command.is_empty() {
        return Err(io::Error::new(ErrorKind::InvalidInput, USAGE).into());
    }
    Ok(options)
}

fn next_arg(
    args: &mut impl Iterator<Item = OsString>,
    option: &str,
) -> Result<OsString, Box<dyn Error>> {
    args.next().ok_or_else(|| {
        io::Error::new(ErrorKind::InvalidInput, format!("{option} needs a value")).into()
    })
}

fn parse_count(value: &OsString, option: &str) -> Result<usize, Box<dyn Error>> {
    let text = value.to_string_lossy();
    text.parse::<usize>().map_err(|_| {
        io::Error::new(
            ErrorKind::InvalidInput,
            format!("{option} needs an integer"),
        )
        .into()
    })
}

/// Signed diagnostic only. Aggregate process CPU may exceed wall time when the
/// child uses multiple threads, so this value must never be called "wait".
fn wall_minus_cpu_ns(wall_ns: u64, cpu_ns: u64) -> i128 {
    i128::from(wall_ns) - i128::from(cpu_ns)
}

#[derive(Clone, Debug)]
struct RunSample {
    run: usize,
    wall_ns: u64,
    cpu_ns: Option<u64>,
    wall_minus_cpu_ns: Option<i128>,
    exit_code: Option<i32>,
}

fn run_once(options: &Options, run: usize) -> Result<RunSample, Box<dyn Error>> {
    let mut command = Command::new(&options.command[0]);
    command.args(&options.command[1..]);
    for (key, value) in &options.env {
        command.env(key, value);
    }

    let instant = std::time::Instant::now();
    let mut child = command.spawn()?;
    let pid = child.id();
    let mut last_cpu = clock::process_cpu_ns_by_pid(pid);
    let status = loop {
        if let Some(cpu) = clock::process_cpu_ns_by_pid(pid) {
            last_cpu = Some(cpu);
        }
        match child.try_wait()? {
            Some(status) => break status,
            None => thread::sleep(CPU_POLL_INTERVAL),
        }
    };
    let wall_ns = u64::try_from(instant.elapsed().as_nanos()).unwrap_or(u64::MAX);
    // After try_wait the PID may already be gone on Linux. Windows still allows
    // OpenProcess while the stdlib Child owns the handle, so try once more there.
    let cpu_ns = clock::process_cpu_ns_by_pid(pid).or(last_cpu);
    let wall_minus_cpu_ns = cpu_ns.map(|cpu| wall_minus_cpu_ns(wall_ns, cpu));
    require_success(status, run)?;
    Ok(RunSample {
        run,
        wall_ns,
        cpu_ns,
        wall_minus_cpu_ns,
        exit_code: status.code(),
    })
}

fn require_success(status: ExitStatus, run: usize) -> Result<(), Box<dyn Error>> {
    if status.success() {
        return Ok(());
    }
    Err(io::Error::other(format!("run {run} failed with {status}")).into())
}

fn safe_label(label: &str) -> String {
    let safe: String = label
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect();
    if safe.is_empty() {
        "run".to_owned()
    } else {
        safe
    }
}

fn metric_or_none(mut samples: Vec<u64>) -> Option<MetricSummary> {
    MetricSummary::from_samples(&mut samples)
}

fn summary_csv(label: &str, metrics: &[(&str, Option<&MetricSummary>)]) -> String {
    let mut out = String::from(
        "label,metric,samples,min_ns,p50_ns,p95_ns,p99_ns,max_ns,mean_ns,sum_ns,method\n",
    );
    for (name, metric) in metrics {
        if let Some(metric) = metric {
            let _ = writeln!(
                out,
                "{label},{name},{},{},{},{},{},{},{},{},exact_nearest_rank",
                metric.samples,
                metric.min_ns,
                metric.p50_ns,
                metric.p95_ns,
                metric.p99_ns,
                metric.max_ns,
                metric.mean_ns,
                metric.sum_ns,
            );
        }
    }
    out
}

fn runs_csv(runs: &[RunSample]) -> String {
    let mut out = String::from("run,wall_ns,cpu_ns,wall_minus_cpu_ns,exit_code\n");
    for run in runs {
        let cpu = run
            .cpu_ns
            .map_or_else(String::new, |value| value.to_string());
        let difference = run
            .wall_minus_cpu_ns
            .map_or_else(String::new, |value| value.to_string());
        let code = run
            .exit_code
            .map_or_else(|| "signal".to_owned(), |value| value.to_string());
        let _ = writeln!(out, "{},{},{cpu},{difference},{code}", run.run, run.wall_ns);
    }
    out
}

fn report_json(
    options: &Options,
    runs: &[RunSample],
    wall: &MetricSummary,
    cpu: Option<&MetricSummary>,
) -> String {
    let mut out = String::with_capacity(2048 + runs.len() * 128);
    out.push('{');
    json_string(&mut out, "schema");
    out.push_str(":\"sl-profile-harness/2\",");
    json_string(&mut out, "label");
    out.push(':');
    json_string(&mut out, &options.label);
    out.push(',');
    json_string(&mut out, "command");
    out.push_str(":[");
    for (index, arg) in options.command.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        json_string(&mut out, &arg.to_string_lossy());
    }
    out.push_str("],");
    json_string(&mut out, "env");
    out.push_str(":{");
    for (index, (key, value)) in options.env.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        json_string(&mut out, key);
        out.push(':');
        json_string(&mut out, value);
    }
    out.push_str("},");
    let _ = write!(
        out,
        "\"warmup\":{},\"repeat\":{},",
        options.warmup, options.repeat
    );
    json_string(&mut out, "percentile");
    out.push_str(":\"exact_nearest_rank\",");
    json_string(&mut out, "clocks");
    out.push_str(":{");
    json_string(&mut out, "wall");
    out.push_str(":\"std::time::Instant\",");
    json_string(&mut out, "cpu");
    out.push(':');
    json_string(&mut out, clock::cpu_clock_source());
    out.push(',');
    json_string(&mut out, "cpu_resolution_ns");
    match clock::cpu_clock_resolution_ns() {
        Some(resolution) => {
            let _ = write!(out, ":{},", resolution);
        }
        None => out.push_str(":null,"),
    }
    json_string(&mut out, "cpu_scope");
    out.push_str(":\"aggregate_process_threads\",");
    json_string(&mut out, "cpu_sampling");
    out.push_str(":\"poll_at_most_200us_then_final_sample_after_wait\"},");
    json_string(&mut out, "wait");
    out.push_str(":{");
    json_string(&mut out, "measured");
    out.push_str(":false,");
    json_string(&mut out, "note");
    out.push_str(":\"wall_minus_aggregate_cpu_is_not_a_wait_measurement\"},");
    // This describes the harness process, not the benchmarked child: the
    // harness cannot observe the child's compile-time features.
    json_string(&mut out, "harness_profiling_feature");
    out.push_str(if sl_profiling::is_enabled() {
        ":true,"
    } else {
        ":false,"
    });
    json_string(&mut out, "summary");
    out.push_str(":{");
    json_string(&mut out, "wall_ns");
    out.push(':');
    metric_json(&mut out, wall);
    out.push(',');
    json_string(&mut out, "cpu_ns");
    out.push(':');
    match cpu {
        Some(metric) => metric_json(&mut out, metric),
        None => out.push_str("null"),
    }
    out.push_str("},");
    json_string(&mut out, "runs");
    out.push(':');
    if options.raw {
        out.push('[');
        for (index, run) in runs.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            let _ = write!(
                out,
                "{{\"run\":{},\"wall_ns\":{},\"cpu_ns\":",
                run.run, run.wall_ns
            );
            push_optional_number(&mut out, run.cpu_ns);
            out.push_str(",\"wall_minus_cpu_ns\":");
            push_optional_signed(&mut out, run.wall_minus_cpu_ns);
            match run.exit_code {
                Some(code) => {
                    let _ = write!(out, ",\"exit_code\":{code}}}");
                }
                None => out.push_str(",\"exit_code\":null}"),
            }
        }
        out.push(']');
    } else {
        out.push_str("null");
    }
    out.push('}');
    out
}

fn push_optional_number(out: &mut String, value: Option<u64>) {
    match value {
        Some(value) => {
            let _ = write!(out, "{value}");
        }
        None => out.push_str("null"),
    }
}

fn push_optional_signed(out: &mut String, value: Option<i128>) {
    match value {
        Some(value) => {
            let _ = write!(out, "{value}");
        }
        None => out.push_str("null"),
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let options = parse_options()?;
    for run in 0..options.warmup {
        let _ = run_once(&options, run)?;
    }
    let mut runs = Vec::with_capacity(options.repeat);
    for run in 0..options.repeat {
        runs.push(run_once(&options, run)?);
    }

    let wall = metric_or_none(runs.iter().map(|run| run.wall_ns).collect())
        .ok_or_else(|| io::Error::other("no successful runs"))?;
    let cpu = metric_or_none(runs.iter().filter_map(|run| run.cpu_ns).collect());

    fs::create_dir_all(&options.out)?;
    let file_label = safe_label(&options.label);
    let json_path = options.out.join(format!("{file_label}.json"));
    let csv_path = options.out.join(format!("{file_label}.csv"));
    fs::write(
        &json_path,
        report_json(&options, &runs, &wall, cpu.as_ref()),
    )?;
    fs::write(
        &csv_path,
        summary_csv(
            &options.label,
            &[("wall_ns", Some(&wall)), ("cpu_ns", cpu.as_ref())],
        ),
    )?;
    if options.raw {
        let runs_path = options.out.join(format!("{file_label}.runs.csv"));
        fs::write(&runs_path, runs_csv(&runs))?;
        println!("runs: {}", runs_path.display());
    }
    println!("summary: {}", csv_path.display());
    println!("json: {}", json_path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_label_replaces_separators() {
        assert_eq!(safe_label("load/10 players"), "load_10_players");
        assert_eq!(safe_label(""), "run");
    }

    #[test]
    fn summary_csv_marks_exact_percentiles() {
        let wall = MetricSummary::from_samples(&mut [10, 20]).unwrap();
        let csv = summary_csv("load", &[("wall_ns", Some(&wall))]);
        assert!(csv.contains("load,wall_ns,2,10,10,20,20,20,15,30,exact_nearest_rank"));
    }

    #[test]
    fn wall_minus_cpu_is_signed_and_not_named_wait() {
        assert_eq!(wall_minus_cpu_ns(20, 10), 10);
        assert_eq!(wall_minus_cpu_ns(10, 20), -10);
        assert_eq!(wall_minus_cpu_ns(10, 10), 0);
    }

    #[test]
    fn runs_csv_labels_the_signed_difference() {
        let runs = [RunSample {
            run: 1,
            wall_ns: 10,
            cpu_ns: Some(15),
            wall_minus_cpu_ns: Some(-5),
            exit_code: Some(0),
        }];
        let csv = runs_csv(&runs);
        assert!(csv.starts_with("run,wall_ns,cpu_ns,wall_minus_cpu_ns,exit_code\n"));
        assert!(csv.contains("1,10,15,-5,0"));
        assert!(!csv.contains("wait_ns"));
    }

    #[test]
    fn report_json_keeps_the_signed_difference_negative() {
        let options = Options {
            raw: true,
            ..Options::default()
        };
        let runs = [RunSample {
            run: 1,
            wall_ns: 10,
            cpu_ns: Some(15),
            wall_minus_cpu_ns: Some(-5),
            exit_code: Some(0),
        }];
        let wall = MetricSummary::from_samples(&mut [10]).unwrap();
        let json = report_json(&options, &runs, &wall, None);
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["runs"][0]["wall_minus_cpu_ns"], -5);
        assert!(parsed["runs"][0].get("wait_ns").is_none());
    }

    #[test]
    fn report_json_has_valid_metadata_objects() {
        let options = Options {
            label: "check".to_owned(),
            command: vec![OsString::from("cmd")],
            ..Options::default()
        };
        let wall = MetricSummary::from_samples(&mut [10]).unwrap();
        let json = report_json(&options, &[], &wall, None);
        assert!(json.contains("\"schema\":\"sl-profile-harness/2\""));
        assert!(json.contains("\"label\":\"check\""));
        assert!(json.contains("\"env\":{}"));
        assert!(json.contains("\"runs\":null"));
        assert!(json.contains("\"wait\":{\"measured\":false"));
        assert!(json.contains("\"cpu_ns\":null"));
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["schema"], "sl-profile-harness/2");
        assert_eq!(parsed["wait"]["measured"], false);
        assert!(parsed["summary"]["cpu_ns"].is_null());
        assert!(parsed.get("profiling_feature").is_none());
        assert!(parsed.get("harness_profiling_feature").is_some());
    }
}
