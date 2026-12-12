//! Fixed workload for comparing feature-off, feature-on and collection-on cost.
//!
//! Set `SLRUSTED_PROFILE_COLLECT=1` to start a bounded session; the optional
//! `SLRUSTED_PROFILE_MAX_SAMPLES` cap changes only retention, not the workload.

mod common;

use sl_profiling::collector;
use std::env;

fn main() {
    let iterations = env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(20_000);
    let collecting = env::var_os("SLRUSTED_PROFILE_COLLECT").is_some();
    let _session =
        collecting.then(|| collector::start_collection(collector::configured_sample_limit()));

    common::run(iterations);

    if collecting {
        eprintln!(
            "limit={} dropped={}",
            collector::sample_limit(),
            collector::dropped_samples()
        );
    }
}
