//! Production-shaped replication stage benchmark with a per-stage split.
//!
//! This example deliberately uses only APIs that exist in the Round 3.5 baseline so the same
//! source can be built against the baseline and the candidate and compared with alternating
//! processes. It does not decode or checksum the outgoing messages: verification belongs to the
//! differential tests, and decoding every message inside the timed region measures the harness,
//! not the server.
//!
//! ```sh
//! cargo run --release -p sl-net --example round4_emit_bench -- 950 100 10 100
//! ```
//!
//! Reported per tick:
//! * `prepare` — first recipient of a fresh `now`: serialize dirty objects, pack once, emit its
//!   states (the sink does nothing).
//! * `emit1` — second recipient of the same `now`: emit only.
//! * `production` — `broadcast_packed` for every ready recipient plus draining the transmit queue,
//!   which is what `NetDriver::poll_send` does before the transport.
//!
//! `prepare - emit1` approximates serialization plus packing; `production` includes batching.

#[path = "common/replication_workload.rs"]
mod workload;

use std::time::Instant;

use workload::{TICKS, WARMUP, Workload, percentile};

fn report(label: &str, samples: &mut [u128], messages: u64, bytes: u64) {
    let p50 = percentile(samples, 50);
    let p95 = percentile(samples, 95);
    let p99 = percentile(samples, 99);
    let max = samples[samples.len() - 1];
    println!(
        "{label}: p50_ns={p50} p95_ns={p95} p99_ns={p99} max_ns={max} sum_ns={} messages={messages} bytes={bytes}",
        samples.iter().sum::<u128>()
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    assert!(
        (3..=5).contains(&args.len()),
        "objects observers dirty% [ticks] [rotate|stable|churn]"
    );
    let objects: usize = args[0].parse().expect("objects");
    let observers: sl_net::ConnectionId = args[1].parse().expect("observers");
    let dirty: usize = args[2].parse().expect("dirty percent");
    let ticks: usize = args
        .get(3)
        .map_or(TICKS, |value| value.parse().expect("ticks"));
    let mode = args.get(4).map_or("rotate", String::as_str);
    assert!(observers >= 2, "the stage split needs two recipients");
    assert!(
        matches!(mode, "rotate" | "stable" | "churn"),
        "mode must be rotate, stable or churn"
    );

    let mut world = Workload::new(objects, observers, 0);
    world.preflight(1.0, 2.0);

    let mut prepare = Vec::with_capacity(ticks);
    let mut emit_one = Vec::with_capacity(ticks);
    let mut production = Vec::with_capacity(ticks);
    let mut messages = 0u64;
    let mut bytes = 0u64;

    for tick in 0..WARMUP + ticks {
        let now = 3.0 + tick as f64;
        if mode == "churn" {
            world.churn(1, tick, now);
        }
        let dirty_count = if mode == "rotate" {
            world.mark_dirty(dirty, tick)
        } else {
            world.mark_dirty_stable(dirty, tick)
        };
        let expected = dirty_count * observers as usize;

        let start = Instant::now();
        let mut first = 0usize;
        world
            .world
            .entity_states_packed(1, now, &mut |_| first += 1);
        let elapsed = start.elapsed();

        let start = Instant::now();
        let mut second = 0usize;
        world
            .world
            .entity_states_packed(2, now, &mut |_| second += 1);
        let emit_elapsed = start.elapsed();
        assert_eq!(first, second, "both recipients observe the same objects");

        let start = Instant::now();
        let mut sent = 0usize;
        let batch = world.server.broadcast_packed(now, |conn, emit| {
            world.world.entity_states_packed(conn, now, emit)
        });
        assert!(batch, "a fresh send tick must broadcast");
        let mut wire = 0usize;
        while let Some(transmit) = world.server.poll_transmit() {
            sent += 1;
            wire += transmit.data.len();
            std::hint::black_box(&transmit.data);
        }
        let production_elapsed = start.elapsed();
        assert!(sent > 0, "batches must reach the transport queue");

        if tick >= WARMUP {
            prepare.push(elapsed.as_nanos());
            emit_one.push(emit_elapsed.as_nanos());
            production.push(production_elapsed.as_nanos());
            messages += expected as u64;
            bytes += wire as u64;
        }
    }
    println!(
        "objects={objects} observers={observers} dirty={dirty}% ticks={ticks} mode={mode} entity_states={messages} wire_bytes={bytes}"
    );
    report("prepare", &mut prepare, 0, 0);
    report("emit1", &mut emit_one, 0, 0);
    report("production", &mut production, messages, bytes);
}
