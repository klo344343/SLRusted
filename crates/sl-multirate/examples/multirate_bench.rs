//! Reproducible, dependency-free harness for the multi-rate decision engine.
//!
//! Run from the workspace root:
//!
//! ```sh
//! cargo run --release -p sl-multirate --example multirate_bench
//! ```
//!
//! Set `CARGO_TARGET_DIR` to a private directory when other agents are building. The harness
//! uses virtual time only, so results do not depend on machine load except for the measured
//! wall-clock duration of the hot loops.

use std::hint::black_box;
use std::time::Instant;

use sl_multirate::{CatchUp, ClockDomain, Rate, Schedule, SystemId, Timeline, TimerId, Timestamp};

const HZ: u32 = 60;
const STEP_NS: u128 = 1_000_000_000 / HZ as u128;

fn timestamp_nanos(nanos: u128) -> Timestamp {
    Timestamp::from_nanos(nanos)
}

fn fixed_system(id: u16, domain: ClockDomain, hz: u32, max_steps: u16) -> (SystemId, Schedule) {
    (
        SystemId::new(id),
        Schedule::Fixed {
            domain,
            rate: Rate::new(hz).expect("valid benchmark rate"),
            catch_up: CatchUp::new(max_steps),
        },
    )
}

fn measure<F: FnMut()>(label: &str, iterations: u64, mut work: F) {
    let start = Instant::now();
    for _ in 0..iterations {
        work();
    }
    let elapsed = start.elapsed();
    let per_iteration = elapsed.as_nanos() / u128::from(iterations);
    println!("{label:<38} {elapsed:>12?} total, {per_iteration:>8} ns/iteration");
}

fn ready_detection(systems: u16, polls: u64) {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    for id in 0..systems {
        let (id, schedule) = fixed_system(id, ClockDomain::Wall, HZ, 1);
        timeline.register(id, schedule).expect("unique ids");
    }
    let mut out = Vec::with_capacity(usize::from(systems) + 8);
    let mut now = 0;
    measure(
        &format!("ready detection, {systems} systems"),
        polls,
        || {
            now += STEP_NS;
            timeline.advance(timestamp_nanos(now), &mut out);
            let delivered = out.len();
            out.clear();
            black_box(delivered);
        },
    );
}

fn timer_processing(timers: u64, polls: u64) {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let due = timestamp_nanos(u128::from(polls) * STEP_NS);
    for id in 0..timers {
        timeline
            .schedule_timer(TimerId::new(id), due, ClockDomain::Wall)
            .expect("timer capacity");
    }
    let mut out = Vec::with_capacity(timers as usize + 8);
    let mut now = 0;
    measure(&format!("timer poll, {timers} timers"), polls, || {
        now += STEP_NS;
        timeline.advance(timestamp_nanos(now), &mut out);
        let delivered = out.len();
        out.clear();
        black_box(delivered);
    });
}

fn backlog_memory(seconds: u64) {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let (id, schedule) = fixed_system(1, ClockDomain::Wall, HZ, 1);
    timeline.register(id, schedule).expect("unique id");
    let mut out = Vec::with_capacity(8);
    timeline.advance(
        timestamp_nanos(u128::from(seconds) * 1_000_000_000),
        &mut out,
    );
    let capacity = out.capacity();
    out.clear();
    let metrics = timeline.metrics(id).expect("registered clock");
    println!(
        "backlog after {seconds}s at {HZ} Hz, max_steps=1: {} deferred steps, output capacity {}",
        metrics.backlog, capacity
    );
    assert_eq!(out.capacity(), capacity);
    assert!(metrics.backlog > seconds);
}

fn metrics_collection(systems: u16, iterations: u64) {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    for id in 0..systems {
        let (id, schedule) = fixed_system(id, ClockDomain::Simulation, HZ, 1);
        timeline.register(id, schedule).expect("unique ids");
    }
    timeline.advance(timestamp_nanos(STEP_NS), &mut Vec::new());
    measure(
        &format!("collect metrics, {systems} systems"),
        iterations,
        || {
            let mut total = 0.0;
            for id in 0..systems {
                if let Some(metrics) = timeline.metrics(SystemId::new(id)) {
                    total += metrics.actual_hz;
                }
            }
            black_box(total);
        },
    );
}

fn main() {
    println!("sl-multirate dependency-free harness ({HZ} Hz virtual grid)");
    println!("virtual step = {STEP_NS} ns\n");

    for systems in [1_u16, 10, 100, 1_000] {
        ready_detection(systems, 600);
    }
    timer_processing(1_024, 600);
    backlog_memory(300);
    metrics_collection(1_000, 600);
}
