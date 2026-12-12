//! End-to-end example of spans, allocation counters and report export.
//!
//! Run with `cargo run -p sl-profiling --features profiling --example profiling_demo -- DIR [N]`.

use sl_profiling::{
    ProfileData, begin, collector, count_copy, mark_counting_allocator_installed, scopes,
};
use std::mem::size_of;
use std::path::PathBuf;

#[global_allocator]
static ALLOC: sl_profiling::CountingAllocator = sl_profiling::CountingAllocator;

fn main() {
    // A dedicated profiling binary owns both opt-ins: the allocator announcement
    // describes this process, and the session actually enables span recording.
    mark_counting_allocator_installed();
    let _collection = collector::start_collection(collector::configured_sample_limit());

    let out = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/sl-profile"));
    let iterations = std::env::args()
        .nth(2)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(2_000);

    for _ in 0..iterations {
        let _frame = begin(scopes::FRAME);
        {
            let _tick = begin(scopes::GAME_TICK);
            let mut buffer = Vec::with_capacity(256);
            for index in 0..256_u64 {
                buffer.push(index);
            }
            count_copy(buffer.len() * size_of::<u64>());
            std::hint::black_box(&buffer);
        }
        {
            let _replica = begin(scopes::REPLICA);
            let mut payload = vec![0_u8; 512];
            payload[0] = 1;
            count_copy(payload.len());
            std::hint::black_box(&payload);
        }
    }

    let data = ProfileData::collect();
    match data.write_files(&out, "profiling_demo", true) {
        Ok((json, csv)) => println!(
            "wrote {} spans to {} (JSON), {} (CSV)",
            data.records.len(),
            json.display(),
            csv.display()
        ),
        Err(error) => {
            eprintln!("failed to write profiling report: {error}");
            std::process::exit(1);
        }
    }
}
