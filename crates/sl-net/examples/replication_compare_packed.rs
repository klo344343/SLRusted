//! Reproducible benchmark of the actual production replication path: `broadcast_packed` plus
//! `poll_transmit`. No UDP is used; entity messages, batches and wire bytes are counted after
//! unbatch. Run in release and compare with `replication_compare` from the baseline commit.
//!
//! ```sh
//! cargo run --release -p sl-net --example replication_compare_packed
//! ```

#[path = "common/replication_workload.rs"]
mod workload;

use workload::run;

fn main() {
    // Optional single-scenario form for focused local runs:
    //   replication_compare_packed <objects> <observers> <dirty%> [hidden%] [churn%]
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
        run(objects, observers, dirty, hidden, churn, &scenario, true);
        return;
    }

    for &(objects, observers) in &[(450, 1), (950, 40)] {
        for dirty in [0, 1, 10, 50, 100] {
            run(objects, observers, dirty, 0, 0, "", true);
        }
    }

    for &(objects, observers) in &[
        (450, 20),
        (450, 50),
        (450, 100),
        (950, 20),
        (950, 50),
        (950, 100),
    ] {
        for dirty in [0, 10, 100] {
            run(objects, observers, dirty, 0, 0, "", true);
        }
    }

    for &(objects, observers) in &[(450, 40), (950, 40)] {
        for dirty in [0, 10, 100] {
            run(objects, observers, dirty, 50, 0, "visibility=50", true);
        }
    }

    for &(objects, observers) in &[(450, 1), (950, 40)] {
        for dirty in [0, 10, 100] {
            run(objects, observers, dirty, 0, 1, "churn=1", true);
        }
    }
}
