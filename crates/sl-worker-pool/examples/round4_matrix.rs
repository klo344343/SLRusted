//! Synthetic scoped-work comparison, not a server tick benchmark.
use std::hint::black_box;
use std::time::Instant;

use sl_worker_pool::{Runtime, RuntimeConfig};

const SAMPLES: usize = 500;
const ITEMS: usize = 192;

fn calculate(index: usize, rounds: usize) -> u64 {
    let mut value = index as u64 + 1;
    for _ in 0..rounds {
        value = black_box(value)
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1);
    }
    value
}

fn percentile(sorted: &[u128], percent: usize) -> u128 {
    sorted[(sorted.len() * percent).div_ceil(100) - 1]
}

fn main() {
    println!(
        "mode,workers,rounds,p50_ns,p95_ns,p99_ns,mean_queue_wait_ns,mean_execution_ns,checksum"
    );
    for rounds in [16, 512, 8192] {
        let expected: Vec<_> = (0..ITEMS).map(|i| calculate(i, rounds)).collect();
        for (workers, owner_assists) in [
            (0, false),
            (2, false),
            (2, true),
            (4, false),
            (4, true),
            (6, false),
            (6, true),
        ] {
            let runtime = if workers == 0 {
                Runtime::sequential().unwrap()
            } else {
                Runtime::new(RuntimeConfig::default().with_workers(workers)).unwrap()
            };
            let handle = runtime.handle();
            let mut values = vec![0; ITEMS];
            let mut samples = Vec::with_capacity(SAMPLES);
            for sample in 0..SAMPLES + 20 {
                let start = Instant::now();
                if workers == 0 {
                    for (i, value) in values.iter_mut().enumerate() {
                        *value = calculate(i, rounds);
                    }
                } else {
                    let size = ITEMS.div_ceil(workers);
                    handle
                        .scope(|scope| {
                            for (chunk_index, chunk) in values.chunks_mut(size).enumerate() {
                                if owner_assists && chunk_index == workers - 1 {
                                    for (index, value) in chunk.iter_mut().enumerate() {
                                        *value = calculate(chunk_index * size + index, rounds);
                                    }
                                    continue;
                                }
                                scope
                                    .spawn(move || {
                                        for (index, value) in chunk.iter_mut().enumerate() {
                                            *value = calculate(chunk_index * size + index, rounds);
                                        }
                                    })
                                    .unwrap();
                            }
                        })
                        .unwrap();
                }
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(values, expected);
                if sample >= 20 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            let stats = handle.stats();
            let tasks = stats.tasks_executed.max(1);
            println!(
                "{},{},{},{},{},{},{},{},{}",
                if workers == 0 {
                    "sequential"
                } else if owner_assists {
                    "owner_assists"
                } else {
                    "parallel"
                },
                workers,
                rounds,
                percentile(&samples, 50),
                percentile(&samples, 95),
                percentile(&samples, 99),
                stats.queue_wait_ns_total / tasks,
                stats.execution_ns_total / tasks,
                values
                    .iter()
                    .fold(0u64, |sum, value| sum.wrapping_add(*value))
            );
        }
    }
}
