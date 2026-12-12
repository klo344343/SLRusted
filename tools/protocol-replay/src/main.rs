//! The protocol-replay command line: `replay` runs fixtures, `compare` diffs two message hex
//! strings, `record` captures a local offline session's batches into a fixture.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use protocol_replay::{Fixture, Record, Verdict, hex_encode};

fn usage() -> ! {
    eprintln!(
        "usage:
  protocol-replay replay --data DIR [--seed N] [--loss P] [--jitter-ms N] [--out REPORT.json] FIXTURE.json...
  protocol-replay compare HEX_A HEX_B
  protocol-replay record --data DIR [--seed N] [--seconds N] [--out FIXTURE.json]
  protocol-replay scenario --data DIR [--binary PATH] [--out REPORT.json] SCENARIO.toml

Replays allowed reference messages against the local decoders and a sans-IO server.
Only synthetic fixtures or locally captured traffic from your own test server."
    );
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(mode) = args.first().map(String::as_str) else {
        usage()
    };
    let mut data = PathBuf::from("data");
    let mut seed = 12345i32;
    let mut seconds = 8.0f64;
    let mut loss_probability = 0.0f64;
    let mut jitter_ms = 0.0f64;
    let mut out: Option<PathBuf> = None;
    let mut binary: Option<PathBuf> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut it = args[1..].iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--data" => data = it.next().map(PathBuf::from).unwrap_or_else(|| usage()),
            "--seed" => {
                seed = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage())
            }
            "--seconds" => {
                seconds = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage())
            }
            "--loss" => {
                loss_probability = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage());
            }
            "--jitter-ms" => {
                jitter_ms = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage());
            }
            "--out" => out = Some(it.next().map(PathBuf::from).unwrap_or_else(|| usage())),
            "--binary" => binary = Some(it.next().map(PathBuf::from).unwrap_or_else(|| usage())),
            "--help" | "-h" => usage(),
            other if other.starts_with('-') => usage(),
            other => positional.push(other.to_string()),
        }
    }
    match mode {
        "scenario" => {
            if positional.len() != 1 {
                usage();
            }
            let path = PathBuf::from(&positional[0]);
            let scenario = sl_bot::Scenario::load(&path).unwrap_or_else(|e| {
                eprintln!("scenario: {e}");
                std::process::exit(2);
            });
            let report = sl_bot::scenario::run(&scenario, &data, binary);
            if let Some(path) = out {
                if path.canonicalize().ok() == PathBuf::from(&positional[0]).canonicalize().ok() {
                    eprintln!("report must not overwrite the scenario");
                    std::process::exit(2);
                }
                let json = serde_json::to_string_pretty(&report.to_json())
                    .expect("serialize scenario report");
                std::fs::write(path, json).unwrap_or_else(|e| {
                    eprintln!("report write failed: {e}");
                    std::process::exit(2);
                });
            }
            eprintln!(
                "{} {} ({} steps; offline sl-bot, not an original client)",
                if report.ok { "PASS" } else { "FAIL" },
                scenario.name,
                report.steps.len()
            );
            std::process::exit(if report.ok { 0 } else { 1 });
        }
        "replay" => {
            if positional.is_empty() {
                usage();
            }
            if out.is_some() && positional.len() != 1 {
                eprintln!("--out requires exactly one fixture");
                std::process::exit(2);
            }
            let schema = sl_proto::Schema::load(&data.join("schema/schema.json"))
                .unwrap_or_else(|e| panic!("schema: {e}"));
            let mut failed = 0;
            for file in &positional {
                let fixture = Fixture::load(&PathBuf::from(file)).unwrap_or_else(|e| panic!("{e}"));
                let options = protocol_replay::ReplayOptions {
                    seed: seed as u64,
                    loss_probability,
                    jitter_ms,
                };
                let report = protocol_replay::replay_with_options(&fixture, &schema, options)
                    .unwrap_or_else(|e| {
                        eprintln!("replay: {e}");
                        std::process::exit(2)
                    });
                if let Some(path) = &out {
                    if path.canonicalize().ok() == PathBuf::from(file).canonicalize().ok() {
                        eprintln!("report must not overwrite the fixture");
                        std::process::exit(2);
                    }
                    let contents = serde_json::to_string_pretty(&report).unwrap_or_else(|_| {
                        eprintln!("report serialization failed");
                        std::process::exit(2)
                    });
                    std::fs::write(path, contents).unwrap_or_else(|e| {
                        eprintln!("report write failed: {e}");
                        std::process::exit(2)
                    });
                }
                eprintln!("=== {} ===", fixture.name);
                for r in &report.records {
                    eprintln!(
                        "  [{}] t={:.3}s channel={:?} {} {} {:?}: {}",
                        r.index,
                        r.delivery_time,
                        r.channel,
                        r.dir,
                        r.label.as_deref().unwrap_or("-"),
                        r.verdict,
                        r.detail
                    );
                }
                if report.ok() {
                    eprintln!(
                        "PASS {} ({} records, {} simulated drops)",
                        fixture.name,
                        report.records.len(),
                        report.dropped
                    );
                } else {
                    eprintln!("FAIL {} ({} violations)", fixture.name, report.violations);
                    failed += 1;
                }
            }
            std::process::exit(if failed == 0 { 0 } else { 1 });
        }
        "compare" => {
            if positional.len() != 2 {
                usage();
            }
            let a =
                protocol_replay::hex_decode(&positional[0]).unwrap_or_else(|| panic!("bad hex A"));
            let b =
                protocol_replay::hex_decode(&positional[1]).unwrap_or_else(|| panic!("bad hex B"));
            let verdict = protocol_replay::compare(&a, &b);
            println!("{verdict:?}");
            std::process::exit(
                if matches!(verdict, Verdict::Violation | Verdict::Different) {
                    1
                } else {
                    0
                },
            );
        }
        "record" => {
            // Capture a local offline session's server-to-client batches as a fixture.
            let schema = sl_proto::Schema::load(&data.join("schema/schema.json"))
                .unwrap_or_else(|e| panic!("schema: {e}"));
            let templates = sl_proto::Templates::load(&schema, &data.join("world/identities.json"))
                .unwrap_or_else(|e| panic!("templates: {e}"));
            let mut options = sl_bot::ServerOptions::new(&data);
            options.seed = seed;
            let server = sl_bot::TestServer::start(options).unwrap_or_else(|e| panic!("{e}"));
            let mut bot =
                sl_bot::Bot::connect(server.addr, schema, templates, Duration::from_secs(40))
                    .unwrap_or_else(|e| panic!("{e}"));
            bot.capture = Some(Vec::new());
            bot.wait_joined(Duration::from_secs(60))
                .unwrap_or_else(|e| panic!("{e}"));
            let deadline = Instant::now() + Duration::from_secs_f64(seconds);
            while Instant::now() < deadline {
                bot.poll().unwrap();
                std::thread::sleep(Duration::from_millis(10));
            }
            let records: Vec<Record> = bot
                .capture
                .take()
                .unwrap_or_default()
                .into_iter()
                .enumerate()
                .map(|(i, message)| Record {
                    dir: "s2c".into(),
                    hex: hex_encode(&message.bytes),
                    timestamp: Some(message.timestamp),
                    label: Some(format!("control {i}")),
                    channel: Some(message.channel),
                    message_type: mirror_proto::Message::decode(&message.bytes)
                        .ok()
                        .flatten()
                        .map(|m| m.type_name().to_owned()),
                    ..Default::default()
                })
                .collect();
            let fixture = Fixture {
                name: format!("local-session-seed-{seed}"),
                description: "Allowlisted control messages from a local offline test server."
                    .into(),
                records,
            };
            let json = serde_json::to_string_pretty(&fixture).unwrap();
            match out {
                Some(path) => {
                    std::fs::write(&path, json).unwrap();
                    eprintln!(
                        "wrote {} ({} sanitized control messages)",
                        path.display(),
                        fixture.records.len()
                    );
                }
                None => println!("{json}"),
            }
            bot.disconnect();
            server.stop().unwrap_or_else(|e| panic!("{e}"));
        }
        _ => usage(),
    }
}
