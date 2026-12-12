//! Reproducible microbenchmark harness for `sl-dependencies`.
//!
//! It is an example (not a Criterion benchmark) so it builds on stable Rust without extra
//! dependencies. The generator is deterministic: the same seed always produces the same
//! declarations, which makes results comparable between integrator machines.
//!
//! ```text
//! cargo run --release -p sl-dependencies --example plan_benchmark -- --all
//! cargo run --release -p sl-dependencies --example plan_benchmark -- \
//!     --sizes 10,50,100 --scenarios build,cache-hit,stage-of \
//!     --iterations 200 --seed 12345
//! ```
//!
//! Output is CSV: `size,scenario,iterations,total_ns,ns_per_operation,checksum`.

use std::hint::black_box;
use std::time::{Duration, Instant};

use sl_dependencies::{
    AccessMode, DependencyGraph, ExecutionContext, GraphCache, ResourceAccess, ResourceDecl,
    ResourceId, SystemDecl, SystemId,
};

const DEFAULT_SIZES: [usize; 6] = [10, 50, 100, 250, 500, 1000];
const DEFAULT_SEED: u64 = 0x51_72_55_ED;
const DEFAULT_ITERATIONS: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scenario {
    Build,
    CacheHit,
    StageOf,
    BlockReason,
}

impl Scenario {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "build" => Ok(Self::Build),
            "cache-hit" => Ok(Self::CacheHit),
            "stage-of" => Ok(Self::StageOf),
            "block-reason" => Ok(Self::BlockReason),
            other => Err(format!(
                "unknown scenario {other:?}; expected build, cache-hit, stage-of or block-reason"
            )),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::CacheHit => "cache-hit",
            Self::StageOf => "stage-of",
            Self::BlockReason => "block-reason",
        }
    }
}

struct Options {
    sizes: Vec<usize>,
    scenarios: Vec<Scenario>,
    iterations: usize,
    seed: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            sizes: DEFAULT_SIZES.to_vec(),
            scenarios: vec![
                Scenario::Build,
                Scenario::CacheHit,
                Scenario::StageOf,
                Scenario::BlockReason,
            ],
            iterations: DEFAULT_ITERATIONS,
            seed: DEFAULT_SEED,
        }
    }
}

fn parse_args() -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--all" => {}
            "--sizes" => {
                let value = args.next().ok_or("--sizes needs a comma-separated list")?;
                options.sizes = value
                    .split(',')
                    .map(|item| item.trim().parse::<usize>().map_err(|e| e.to_string()))
                    .collect::<Result<Vec<_>, _>>()?;
            }
            "--scenarios" => {
                let value = args
                    .next()
                    .ok_or("--scenarios needs a comma-separated list")?;
                options.scenarios = value
                    .split(',')
                    .map(|item| Scenario::parse(item.trim()))
                    .collect::<Result<Vec<_>, _>>()?;
            }
            "--iterations" => {
                let value = args.next().ok_or("--iterations needs a number")?;
                options.iterations = value
                    .parse::<usize>()
                    .map_err(|e| format!("invalid iteration count: {e}"))?;
            }
            "--seed" => {
                let value = args.next().ok_or("--seed needs a number")?;
                options.seed = value
                    .parse::<u64>()
                    .map_err(|e| format!("invalid seed: {e}"))?;
            }
            "--help" | "-h" => return Err("help".to_owned()),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }

    if options.sizes.is_empty() {
        return Err("at least one size is required".to_owned());
    }
    if options.scenarios.is_empty() {
        return Err("at least one scenario is required".to_owned());
    }
    if options.iterations == 0 {
        return Err("--iterations must be greater than zero".to_owned());
    }
    if let Some(&largest) = options.sizes.iter().max()
        && !(1..=1000).contains(&largest)
    {
        return Err("system count must be between 1 and 1000".to_owned());
    }
    Ok(options)
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn system_name(id: u32) -> &'static str {
    Box::leak(format!("bench_system_{id}").into_boxed_str())
}

fn resource_name(index: u32) -> &'static str {
    Box::leak(format!("bench_resource_{index}").into_boxed_str())
}

/// Builds a sparse DAG with an access pattern that creates some, but not all, conflicts.
fn make_case(system_count: usize, seed: u64) -> (Vec<ResourceDecl>, Vec<SystemDecl>) {
    let mut rng = Rng::new(seed ^ (system_count as u64));
    let resource_count = (system_count / 4).clamp(4, 64);

    let resources = (1..=resource_count as u32)
        .map(|id| ResourceDecl::new(ResourceId::new(id), resource_name(id)))
        .collect::<Vec<_>>();

    let systems = (1..=system_count as u32)
        .map(|id| {
            let mut dependencies = Vec::new();
            // Earlier ids only: a guaranteed DAG whose density stays low (about 1 edge/system).
            for earlier in 1..id {
                if rng.below(16) == 0 {
                    dependencies.push(SystemId::new(earlier));
                }
            }

            let mut accesses = Vec::new();
            for resource in 1..=resource_count as u32 {
                if rng.below(8) == 0 {
                    let mode = if rng.below(3) == 0 {
                        AccessMode::Write
                    } else {
                        AccessMode::Read
                    };
                    accesses.push(ResourceAccess::new(ResourceId::new(resource), mode));
                }
            }

            let context = if rng.below(5) == 0 {
                ExecutionContext::Owner
            } else {
                ExecutionContext::Worker
            };
            SystemDecl::new(
                SystemId::new(id),
                system_name(id),
                context,
                accesses,
                dependencies,
            )
        })
        .collect();

    (resources, systems)
}

fn elapsed_ns(duration: Duration) -> u128 {
    duration.as_nanos()
}

fn run_case(size: usize, scenario: Scenario, iterations: usize, seed: u64) -> (u128, u64) {
    let (resources, systems) = make_case(size, seed);
    let mut checksum = 0_u64;
    let start = Instant::now();

    match scenario {
        Scenario::Build => {
            for _ in 0..iterations {
                let graph = DependencyGraph::build(black_box(&resources), black_box(&systems))
                    .expect("generated declarations must be valid");
                checksum = checksum.wrapping_add(graph.plan().len() as u64);
            }
        }
        Scenario::CacheHit => {
            let mut cache = GraphCache::new();
            cache
                .get_or_build(&resources, &systems)
                .expect("generated declarations must be valid");
            for _ in 0..iterations {
                let graph = cache
                    .get_or_build(black_box(&resources), black_box(&systems))
                    .expect("cached declarations must stay valid");
                checksum = checksum.wrapping_add(graph.plan().len() as u64);
            }
        }
        Scenario::StageOf => {
            let graph = DependencyGraph::build(&resources, &systems)
                .expect("generated declarations must be valid");
            for _ in 0..iterations {
                for decl in &systems {
                    checksum =
                        checksum.wrapping_add(
                            graph.plan().stage_of(black_box(decl.id)).unwrap_or(0) as u64,
                        );
                }
            }
        }
        Scenario::BlockReason => {
            let graph = DependencyGraph::build(&resources, &systems)
                .expect("generated declarations must be valid");
            let probe = SystemId::new(1);
            for _ in 0..iterations {
                for other in 2..=size as u32 {
                    checksum = checksum.wrapping_add(
                        graph
                            .block_reasons(black_box(probe), black_box(SystemId::new(other)))
                            .map_or(0, |reasons| reasons.len() as u64),
                    );
                }
            }
        }
    }

    (elapsed_ns(start.elapsed()), checksum)
}

fn print_help() {
    println!("Usage: plan_benchmark [OPTIONS]");
    println!("  --all                     use the default sizes, scenarios, iterations and seed");
    println!(
        "  --sizes N,N,...           system counts (1..=1000), default 10,50,100,250,500,1000"
    );
    println!("  --scenarios A,B,...       build, cache-hit, stage-of, block-reason");
    println!(
        "  --iterations N            operations per measurement, default {DEFAULT_ITERATIONS}"
    );
    println!("  --seed N                  deterministic generator seed, default {DEFAULT_SEED:#x}");
}

fn main() {
    let options = match parse_args() {
        Ok(options) => options,
        Err(message) if message == "help" => {
            print_help();
            return;
        }
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };

    println!("size,scenario,iterations,total_ns,ns_per_operation,checksum");
    for &size in &options.sizes {
        for scenario in &options.scenarios {
            let (total_ns, checksum) = run_case(size, *scenario, options.iterations, options.seed);
            let operations = match scenario {
                Scenario::StageOf => options.iterations * size,
                Scenario::BlockReason => options.iterations * size.saturating_sub(1),
                Scenario::Build | Scenario::CacheHit => options.iterations,
            };
            let ns_per_operation = if operations == 0 {
                0
            } else {
                total_ns / operations as u128
            };
            println!(
                "{size},{},{},{total_ns},{ns_per_operation},{}",
                scenario.as_str(),
                options.iterations,
                checksum
            );
        }
    }
}
