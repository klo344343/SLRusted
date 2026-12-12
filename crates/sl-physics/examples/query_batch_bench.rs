//! Reproducible harness for `sl_physics::query_batch`.
//!
//! Run manually when no other agent is building:
//! `cargo run -p sl-physics --release --example query_batch_bench`.
//! `BENCH_REPEATS` (default 3) controls the number of timed passes per case. This example uses a
//! temporary scoped executor only to exercise the external-executor contract; it does not create
//! a persistent pool and is not linked into the server.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use sl_physics::math::{Affine, Vec3};
use sl_physics::query_batch::{
    BatchConfig, IndexedQuery, LosQuery, PlayerQuery, Query, QueryBatch, QueryExecutor, QueryOwner,
    QueryView, SequentialExecutor, prepare_hit_detection_queries, prepare_line_of_sight_queries,
    prepare_movement_queries, prepare_overlap_queries,
};
use sl_physics::{Filter, PhysicsWorld, Placement, Shape};

const SIZES: [usize; 10] = [1, 4, 8, 16, 32, 64, 100, 500, 1000, 10_000];
const PLAYER_COUNTS: [usize; 3] = [20, 64, 100];

/// Same shape as the test adapter: temporary scoped workers, tagged results, no persistent pool.
#[derive(Clone, Copy)]
struct ScopedExecutor {
    threads: usize,
}

impl QueryExecutor for ScopedExecutor {
    fn is_parallel(&self) -> bool {
        self.threads > 1
    }

    fn map_indexed<T, F>(&self, count: usize, work: F) -> Vec<(usize, T)>
    where
        T: Send,
        F: Fn(usize) -> T + Sync + Send,
    {
        let slots: Vec<Mutex<Option<T>>> = (0..count).map(|_| Mutex::new(None)).collect();
        let threads = self.threads.max(1).min(count.max(1));
        let chunk = count.div_ceil(threads);
        std::thread::scope(|scope| {
            for start in (0..count).step_by(chunk) {
                let end = (start + chunk).min(count);
                let slots = &slots;
                let work = &work;
                scope.spawn(move || {
                    for (offset, slot) in slots[start..end].iter().enumerate() {
                        let value = work(start + offset);
                        *slot.lock().expect("benchmark result slot poisoned") = Some(value);
                    }
                });
            }
        });
        slots
            .into_iter()
            .enumerate()
            .map(|(index, slot)| {
                (
                    index,
                    slot.into_inner()
                        .expect("benchmark result slot poisoned")
                        .expect("benchmark result slot not filled"),
                )
            })
            .collect()
    }
}

fn placement(center: Vec3, size: Vec3, layer: u8) -> Placement {
    (
        Shape::Box,
        Affine::from_pose(center, [0.0, 0.0, 0.0, 1.0]).then(&Affine::scaling(size)),
        layer,
        false,
        0,
        0,
    )
}

fn world() -> PhysicsWorld {
    let mut placed = vec![placement([0.0, -0.5, 0.0], [80.0, 1.0, 80.0], 0)];
    for index in 0..240 {
        let x = -30.0 + (index % 12) as f32 * 5.0;
        let z = -30.0 + (index / 12) as f32 * 5.0;
        placed.push(placement([x, 1.0, z], [1.2, 2.0, 1.2], 0));
    }
    let layers = sl_physics::Layers {
        names: vec!["Default".into(), "Hitbox".into()],
        collision_matrix: vec![1, 2],
    };
    PhysicsWorld::new(layers, Vec::new(), placed)
}

fn queries(count: usize, mixed: bool) -> Vec<Query> {
    let filter = Filter::solid(1);
    (0..count)
        .map(|index| {
            let lane = (index % 11) as f32 * 1.7 - 8.5;
            let row = (index / 11) as f32 * 2.1 - 9.0;
            if !mixed {
                return Query::Ray {
                    origin: [lane, 1.4, row],
                    dir: [0.0, 0.0, 1.0],
                    max: 24.0,
                    filter,
                };
            }
            match index % 5 {
                0 => Query::Ray {
                    origin: [lane, 1.4, row],
                    dir: [0.0, 0.0, 1.0],
                    max: 24.0,
                    filter,
                },
                1 => Query::SphereCast {
                    origin: [lane, 1.0, row],
                    radius: 0.35,
                    dir: [0.0, 0.0, 1.0],
                    max: 24.0,
                    filter,
                },
                2 => Query::SphereOverlap {
                    center: [lane, 1.0, row],
                    radius: 0.6,
                    filter,
                },
                3 => Query::CapsuleCast {
                    from: [lane, 0.5, row],
                    to: [lane, 1.5, row],
                    radius: 0.35,
                    dir: [0.0, 0.0, 1.0],
                    max: 24.0,
                    filter,
                    samples: sl_physics::query_batch::DEFAULT_CAPSULE_SAMPLES,
                },
                _ => Query::RayAll {
                    origin: [lane, 1.4, row],
                    dir: [0.0, 0.0, 1.0],
                    max: 24.0,
                    filter,
                },
            }
        })
        .collect()
}

fn players(count: usize) -> Vec<PlayerQuery> {
    (0..count)
        .map(|index| {
            let lane = (index % 10) as f32 * 2.0 - 9.0;
            let row = (index / 10) as f32 * 3.0 - 6.0;
            PlayerQuery {
                owner: QueryOwner::new(index as u32 + 1, 1),
                center: [lane, 1.0, row],
                camera: [lane, 1.6, row],
                forward: [0.0, 0.0, 1.0],
                radius: 0.35,
                height: 1.8,
                reach: 12.0,
            }
        })
        .collect()
}

fn indexed_queries(count: usize) -> Vec<IndexedQuery> {
    let filter = Filter::solid(1);
    let players = players(count);
    let mut out = prepare_movement_queries(&players, filter);
    out.extend(prepare_overlap_queries(&players, filter));
    out.extend(prepare_hit_detection_queries(&players, filter));
    let pairs: Vec<LosQuery> = players
        .iter()
        .map(|p| LosQuery {
            owner: p.owner,
            from: p.camera,
            to: [p.camera[0], p.camera[1], p.camera[2] + p.reach],
        })
        .collect();
    out.extend(prepare_line_of_sight_queries(&pairs, filter));
    out
}

fn percentile(mut samples: Vec<f64>, q: f64) -> f64 {
    samples.sort_by(f64::total_cmp);
    let index = ((samples.len() - 1) as f64 * q).round() as usize;
    samples[index]
}

fn repeats() -> usize {
    std::env::var("BENCH_REPEATS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|&value: &usize| value > 0)
        .unwrap_or(3)
}

fn report(label: &str, prepare: Duration, samples: &[Duration]) {
    let ns: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1e9).collect();
    println!(
        "{label},prepare_us={:.1},p50_ns={:.0},p95_ns={:.0},p99_ns={:.0}",
        prepare.as_secs_f64() * 1e6,
        percentile(ns.clone(), 0.50),
        percentile(ns.clone(), 0.95),
        percentile(ns, 0.99),
    );
}

#[allow(clippy::too_many_arguments)]
fn bench_queries<E: QueryExecutor>(
    world: &PhysicsWorld,
    config: BatchConfig,
    executor: &E,
    name: &str,
    count: usize,
    kind: &str,
    queries: &[Query],
    prepare: Duration,
    repeats: usize,
) {
    let batch = QueryBatch::with_config(QueryView::new(world), executor, config);
    let mut samples = Vec::with_capacity(repeats);
    for _ in 0..repeats {
        let start = Instant::now();
        let results = batch.run(queries).expect("generated queries are valid");
        let applied = results.commit(world, |results| results.len());
        std::hint::black_box(applied.expect("stamp is current"));
        samples.push(start.elapsed());
    }
    report(
        &format!("queries={count},kind={kind},executor={name}"),
        prepare,
        &samples,
    );
}

fn main() {
    let world = world();
    let config = BatchConfig {
        parallel_at: 16,
        max_queries: 10_000,
    };
    let sequential = SequentialExecutor;
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 8));
    let parallel = ScopedExecutor { threads };
    let repeats = repeats();

    println!("case,prepare_us,p50_ns,p95_ns,p99_ns");
    for &count in &SIZES {
        for mixed in [false, true] {
            let kind = if mixed { "mixed" } else { "ray" };
            let generated = Instant::now();
            let queries = queries(count, mixed);
            let prepare = generated.elapsed();
            bench_queries(
                &world,
                config,
                &sequential,
                "sequential",
                count,
                kind,
                &queries,
                prepare,
                repeats,
            );
            bench_queries(
                &world, config, &parallel, "parallel", count, kind, &queries, prepare, repeats,
            );
        }
    }

    for &count in &PLAYER_COUNTS {
        let generated = Instant::now();
        let queries = indexed_queries(count);
        let prepare = generated.elapsed();
        let batch = QueryBatch::with_config(QueryView::new(&world), &sequential, config);
        let mut samples = Vec::with_capacity(repeats);
        for _ in 0..repeats {
            let start = Instant::now();
            let results = batch
                .run_indexed(&queries)
                .expect("generated queries are valid");
            let applied = results.commit_indexed(
                &world,
                |owner| owner.generation == 1,
                |results| results.len(),
            );
            std::hint::black_box(applied.expect("stamp and owners are current"));
            samples.push(start.elapsed());
        }
        report(
            &format!("players={count},executor=sequential"),
            prepare,
            &samples,
        );
    }
}
