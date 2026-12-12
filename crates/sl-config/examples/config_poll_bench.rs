//! Reproducible microbenchmark for the config watcher's per-tick poll.
//!
//! ```sh
//! cargo run --release -p sl-config --example config_poll_bench -- 20000
//! ```
//!
//! The "every tick" lane stats all files every synthetic tick (the old behaviour). The
//! "100 ms gate" lane uses the same `PollGate` interval as the server. Both lanes use the
//! same `sl_config::reload::stamps` helper and synthetic timestamps, so no sleeps or game
//! data are needed and the only difference is the gate. It samples the mtime+size stamp, not
//! the full reload (which reads and validates files only when the watcher fires).

use std::hint::black_box;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use sl_config::reload::{PollGate, stamps};

fn main() {
    let checks: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(20_000);
    let dir = std::env::temp_dir().join(format!("slrusted-poll-bench-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let files: Vec<PathBuf> = (0..3)
        .map(|i| dir.join(format!("config_{i}.txt")))
        .collect();
    for (i, file) in files.iter().enumerate() {
        std::fs::write(file, format!("key: {i}\n")).unwrap();
    }

    let base = Instant::now();
    let mut found = 0usize;
    let started = Instant::now();
    for _ in 0..checks {
        found += stamps(black_box(&files))
            .iter()
            .filter(|m| m.len.is_some())
            .count();
    }
    let every_tick = started.elapsed();

    let started = Instant::now();
    let mut gate = PollGate::new(Duration::from_millis(100));
    let mut polls = 0usize;
    let mut found_gated = 0usize;
    for tick in 0..checks {
        if gate.due(base + Duration::from_millis(tick)) {
            polls += 1;
            found_gated += stamps(black_box(&files))
                .iter()
                .filter(|m| m.len.is_some())
                .count();
        }
    }
    let gated = started.elapsed();

    println!("files={} synthetic ticks={checks}", files.len());
    println!(
        "every tick: {:>9.3} ms ({checks} polls, {found} stamps)",
        every_tick.as_secs_f64() * 1000.0
    );
    println!(
        "100 ms gate: {:>8.3} ms ({polls} polls, {found_gated} stamps)",
        gated.as_secs_f64() * 1000.0
    );
    println!(
        "ratio: {:.2}x",
        every_tick.as_secs_f64() / gated.as_secs_f64().max(f64::MIN_POSITIVE)
    );

    let _ = std::fs::remove_dir_all(&dir);
}
