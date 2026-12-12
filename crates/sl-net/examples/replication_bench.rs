//! Microbenchmark of the per-tick replication path with real observers: every observer is a
//! ready player with a player object, so `World::entity_states` has non-empty observer sets.
//! Both the legacy owned-Message path and the packed path used by `broadcast_packed` are measured.
//!
//! ```sh
//! cargo run --release -p sl-net --example replication_bench
//! ```

use std::time::{Duration, Instant};

#[path = "common/replication_workload.rs"]
mod workload;

use workload::Workload;

const TICKS: usize = 2000;

fn measure(
    objects: usize,
    observers: i32,
    dirty_percent: usize,
    packed: bool,
) -> (f64, usize, usize) {
    let mut workload = Workload::new(objects, observers, 0);
    workload.preflight(1.0, 2.0);
    let mut total = Duration::ZERO;
    let mut messages = 0;
    let mut bytes = 0;
    for tick in 0..TICKS {
        let now = 3.0 + tick as f64;
        let dirty = workload.mark_dirty(dirty_percent, tick);
        let start = Instant::now();
        let metrics = if packed {
            workload.collect_broadcast(now)
        } else {
            workload.collect(now)
        };
        total += start.elapsed();
        assert_eq!(
            metrics.messages,
            dirty * observers as usize,
            "one state per dirty object per observer"
        );
        messages += metrics.messages;
        bytes += metrics.bytes;
    }
    (
        total.as_secs_f64() * 1e6 / TICKS as f64,
        messages / TICKS,
        bytes / TICKS,
    )
}

fn main() {
    // Optional single-scenario form: replication_bench <objects> <observers> <dirty%>
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        assert!(
            args.len() == 3,
            "expected objects, observers and dirty percent"
        );
        let objects = args[0].parse().expect("objects");
        let observers = args[1].parse().expect("observers");
        let dirty = args[2].parse().expect("dirty percent");
        let (owned, owned_messages, owned_bytes) = measure(objects, observers, dirty, false);
        println!(
            "objects={objects} observers={observers} dirty={dirty}% path=owned {owned:.1} us/tick messages={owned_messages} bytes={owned_bytes}"
        );
        let (packed, packed_messages, packed_bytes) = measure(objects, observers, dirty, true);
        println!(
            "objects={objects} observers={observers} dirty={dirty}% path=packed {packed:.1} us/tick messages={packed_messages} bytes={packed_bytes}"
        );
        return;
    }

    for &(objects, observers) in &[(450, 1), (450, 20), (450, 40), (950, 40)] {
        for dirty in [0, 1, 10, 50, 100] {
            let (owned, owned_messages, owned_bytes) = measure(objects, observers, dirty, false);
            println!(
                "objects={objects} observers={observers} dirty={dirty}% path=owned {owned:.1} us/tick messages={owned_messages} bytes={owned_bytes}"
            );
            let (packed, packed_messages, packed_bytes) = measure(objects, observers, dirty, true);
            println!(
                "objects={objects} observers={observers} dirty={dirty}% path=packed {packed:.1} us/tick messages={packed_messages} bytes={packed_bytes}"
            );
        }
    }
}
