//! Common owned-message replication workload for comparing two source revisions.
//! Each observer is a real ready player. Timings include encoding, but not UDP.
//!
//! ```sh
//! cargo run --release -p sl-net --example replication_compare
//! ```

#[path = "common/replication_workload.rs"]
mod workload;

use workload::run;

fn main() {
    // Optional single-scenario form for focused local runs:
    //   replication_compare <objects> <observers> <dirty%> [hidden%] [churn%]
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        assert!((3..=5).contains(&args.len()), "expected 3..5 arguments");
        let objects = args[0].parse().expect("objects");
        let observers = args[1].parse().expect("observers");
        let dirty = args[2].parse().expect("dirty percent");
        let hidden = args
            .get(3)
            .map_or(0, |v| v.parse().expect("hidden percent"));
        let churn = args.get(4).map_or(0, |v| v.parse().expect("churn percent"));
        let scenario = if hidden > 0 {
            format!("visibility={hidden}")
        } else if churn > 0 {
            format!("churn={churn}")
        } else {
            String::new()
        };
        run(objects, observers, dirty, hidden, churn, &scenario, false);
        return;
    }

    // The original comparison grid, kept first and unchanged for baseline diffs.
    for &(objects, observers) in &[(450, 1), (950, 40)] {
        for dirty in [0, 10, 100] {
            run(objects, observers, dirty, 0, 0, "", false);
        }
    }

    // Extended dirty fractions and observer counts.
    for &(objects, observers) in &[
        (450, 1),
        (450, 20),
        (450, 50),
        (450, 100),
        (950, 1),
        (950, 20),
        (950, 40),
        (950, 50),
        (950, 100),
    ] {
        for dirty in [1, 50] {
            run(objects, observers, dirty, 0, 0, "", false);
        }
    }

    // Interest management: half the objects are force-hidden before the players join.
    for &(objects, observers) in &[(450, 40), (950, 40)] {
        for dirty in [0, 10, 100] {
            run(objects, observers, dirty, 50, 0, "visibility=50", false);
        }
    }

    // Lifecycle churn: 1% of visible objects are destroyed and respawned every tick.
    for &(objects, observers) in &[(450, 1), (950, 40)] {
        for dirty in [0, 10, 100] {
            run(objects, observers, dirty, 0, 1, "churn=1", false);
        }
    }
}
