//! Batched, order-preserving execution of read-only physics queries.
//!
//! This module does not own a thread pool and does not change how the Rapier simulation advances.
//! The authoritative [`PhysicsWorld`] stays the only owner of the geometry: a [`QueryView`] borrows
//! it immutably for the whole batch, so Rust forbids moving doors, chambers, hitboxes or any other
//! collider while tasks are in flight. Each task gets the same shared view and writes no game
//! state; the caller applies the ordered results after the batch returns.
//!
//! An external executor supplies the parallelism through [`QueryExecutor::map_indexed`]. It returns
//! `(index, result)` pairs, and this module rejects a missing, duplicated, out-of-range or extra
//! result before anything can be committed. [`SequentialExecutor`] is the fallback used below the
//! configured threshold and by equivalence tests.
//!
//! The unit of commit is [`Batch<T>`]: it carries a [`BatchStamp`] with the world *instance* and
//! revision. A stamped result is applied only through `Batch::commit`, which re-checks that stamp
//! against the authoritative world; owner generations are checked by `Batch::commit_indexed`.

use std::panic::{AssertUnwindSafe, catch_unwind};

use thiserror::Error;

use crate::math::{Vec3, add, length, scale, sub};
use crate::{Filter, Hit, Overlap, PhysicsWorld};

/// Keep small batches on the owner thread: spawning/scoping work costs more than a few BVH walks.
/// This is a scheduling constant, not a game value.
pub const DEFAULT_PARALLEL_THRESHOLD: usize = 16;
/// A hard bound on one batch. Inputs are borrowed slices, but an unbounded batch would still let a
/// caller retain an immutable world view for an arbitrarily long time.
pub const MAX_BATCH_QUERIES: usize = 8_192;
/// Sample spacing for the sampled capsule helpers, in metres.
const CAPSULE_SAMPLE_SPACING: f32 = 0.25;
/// Upper bound on capsule samples so a malformed query cannot turn into thousands of sweeps.
pub const MAX_CAPSULE_SAMPLES: u8 = 16;
/// Endpoints plus the middle by default: existing movement code sweeps the end spheres, and the
/// middle sample closes the gap for short capsules.
pub const DEFAULT_CAPSULE_SAMPLES: u8 = 3;

#[allow(dead_code)]
fn assert_types_are_send_sync() {
    fn assert<T: Send + Sync>() {}
    assert::<PhysicsWorld>();
    assert::<Query>();
    assert::<QueryResult>();
    assert::<IndexedQuery>();
    assert::<IndexedResult>();
    assert::<Batch<Vec<QueryResult>>>();
}

/// A read-only geometry snapshot. The borrow, not a copied scene, is what keeps the snapshot valid:
/// no `&mut PhysicsWorld` can exist until every view and every result derived from it is dropped.
#[derive(Clone, Copy, Debug)]
pub struct QueryView<'a> {
    world: &'a PhysicsWorld,
    stamp: BatchStamp,
}

impl<'a> QueryView<'a> {
    /// Freezes the current geometry for a batch. Create this after doors, chambers and hitbox poses
    /// have been updated for the frame. The captured stamp identifies both the world instance and
    /// its revision.
    pub fn new(world: &'a PhysicsWorld) -> Self {
        Self {
            world,
            stamp: world.batch_stamp(),
        }
    }

    /// The shared, immutable world every task reads.
    pub fn world(&self) -> &'a PhysicsWorld {
        self.world
    }

    /// Geometry revision captured when the view was made.
    pub fn epoch(&self) -> u64 {
        self.stamp.revision
    }

    /// Complete identity captured when the view was made.
    pub fn stamp(&self) -> BatchStamp {
        self.stamp
    }
}

/// Declarative resources a query touches. All current queries are read-only; `writes` is always
/// empty so a dependency graph can schedule them next to other readers of the same world.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct QueryResources {
    pub static_bvh: bool,
    pub moving_bodies: bool,
    pub animated_panels: bool,
    pub hitbox_world: bool,
}

impl QueryResources {
    fn all() -> Self {
        Self {
            static_bvh: true,
            moving_bodies: true,
            animated_panels: true,
            hitbox_world: true,
        }
    }
}

/// The declared footprint of a query: reads every part of the supplied world, writes nothing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct QueryFootprint {
    pub reads: QueryResources,
    pub writes: QueryResources,
}

/// One independent physics query. All parameters are plain immutable data, so a batch can be
/// prepared before any worker starts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Query {
    /// `Physics.Raycast`.
    Ray {
        origin: Vec3,
        dir: Vec3,
        max: f32,
        filter: Filter,
    },
    /// `Physics.RaycastAll`.
    RayAll {
        origin: Vec3,
        dir: Vec3,
        max: f32,
        filter: Filter,
    },
    /// `Physics.Linecast` (line of sight).
    Line {
        from: Vec3,
        to: Vec3,
        filter: Filter,
    },
    /// `Physics.SphereCast`.
    SphereCast {
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        filter: Filter,
    },
    /// `Physics.SphereCastAll`, including initial overlaps at distance zero.
    SphereCastAll {
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        filter: Filter,
    },
    /// Swept capsule, sampled as sphere casts along the segment. Not an exact PhysX capsule sweep;
    /// it matches the existing movement code's end-sphere approximation and extends it inward.
    CapsuleCast {
        from: Vec3,
        to: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        filter: Filter,
        samples: u8,
    },
    /// Union of sphere overlaps along a capsule segment, deduplicated by instance index.
    CapsuleOverlap {
        from: Vec3,
        to: Vec3,
        radius: f32,
        filter: Filter,
        samples: u8,
    },
    /// `Physics.CheckSphere`.
    SphereCheck {
        center: Vec3,
        radius: f32,
        filter: Filter,
    },
    /// `Physics.OverlapSphere`.
    SphereOverlap {
        center: Vec3,
        radius: f32,
        filter: Filter,
    },
}

impl Query {
    /// What this query reads and writes, for explicit dependency declaration.
    pub fn footprint(&self) -> QueryFootprint {
        QueryFootprint {
            reads: QueryResources::all(),
            writes: QueryResources::default(),
        }
    }

    /// Rejects non-finite parameters, negative distances/radii and invalid sample counts before any
    /// worker is started. A zero direction is allowed: the underlying query returns no hit.
    pub fn is_valid(&self) -> bool {
        let vec = |v: Vec3| v.iter().all(|c| c.is_finite());
        let scalars = |values: &[f32]| values.iter().all(|v| v.is_finite());
        match *self {
            Self::Ray {
                origin, dir, max, ..
            }
            | Self::RayAll {
                origin, dir, max, ..
            } => vec(origin) && vec(dir) && max.is_finite() && max >= 0.0,
            Self::Line { from, to, .. } => vec(from) && vec(to),
            Self::SphereCast {
                origin,
                radius,
                dir,
                max,
                ..
            }
            | Self::SphereCastAll {
                origin,
                radius,
                dir,
                max,
                ..
            } => vec(origin) && vec(dir) && scalars(&[radius, max]) && radius >= 0.0 && max >= 0.0,
            Self::CapsuleCast {
                from,
                to,
                radius,
                dir,
                max,
                samples,
                ..
            } => {
                vec(from)
                    && vec(to)
                    && vec(dir)
                    && scalars(&[radius, max])
                    && radius >= 0.0
                    && max >= 0.0
                    && (2..=MAX_CAPSULE_SAMPLES).contains(&samples)
            }
            Self::CapsuleOverlap {
                from,
                to,
                radius,
                samples,
                ..
            } => {
                vec(from)
                    && vec(to)
                    && radius.is_finite()
                    && radius >= 0.0
                    && (2..=MAX_CAPSULE_SAMPLES).contains(&samples)
            }
            Self::SphereCheck { center, radius, .. }
            | Self::SphereOverlap { center, radius, .. } => {
                vec(center) && radius.is_finite() && radius >= 0.0
            }
        }
    }
}

/// Result of one query, in the same slot as its input.
#[derive(Clone, Debug, PartialEq)]
pub enum QueryResult {
    Hit(Option<Hit>),
    Hits(Vec<Hit>),
    Flag(bool),
    Overlaps(Vec<Overlap>),
}

/// Identity of the collision world and geometry version a result was computed against. Both are
/// required: a revision alone is meaningless across clones, round restarts or separate worlds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BatchStamp {
    pub world_id: u64,
    pub revision: u64,
}

impl BatchStamp {
    /// Creates a stamp. Prefer `PhysicsWorld::batch_stamp` in application code.
    pub fn new(world_id: u64, revision: u64) -> Self {
        Self { world_id, revision }
    }

    /// Whether two stamps came from the same world instance.
    pub fn is_same_world(self, other: Self) -> bool {
        self.world_id == other.world_id
    }
}

/// Owner id plus the generation of that object at prepare time. The generation comes from the game;
/// `sl-physics` only stores and compares it. A result prepared for generation 1 must not be applied
/// after a destroy/reuse made the same id generation 2.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QueryOwner {
    pub id: u32,
    pub generation: u32,
}

impl QueryOwner {
    /// Tags a query with the current generation of its owner.
    pub fn new(id: u32, generation: u32) -> Self {
        Self { id, generation }
    }

    /// Convenience for subsystems that do not track generations. Such results cannot be protected
    /// against id reuse, so they must use `commit` and manage lifetime outside this API.
    pub fn from_id(id: u32) -> Self {
        Self { id, generation: 0 }
    }

    /// Both the id and its generation must match before results are applied.
    pub fn is_current(self, current: Self) -> bool {
        self == current
    }
}

impl From<u32> for QueryOwner {
    fn from(id: u32) -> Self {
        Self::from_id(id)
    }
}

/// Results plus the stamp required to commit them. Constructed only by `QueryBatch`.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch<T> {
    stamp: BatchStamp,
    results: T,
}

impl<T> Batch<T> {
    /// Attaches a stamp to results. Test/executor adapters can use this; application code receives
    /// batches from `QueryBatch` instead.
    pub fn new(stamp: BatchStamp, results: T) -> Self {
        Self { stamp, results }
    }

    /// The stamp captured before execution.
    pub fn stamp(&self) -> BatchStamp {
        self.stamp
    }

    /// Borrows the ordered results for inspection. Do not use this to apply gameplay effects before
    /// validation; use `commit` so the stamp is re-checked.
    pub fn results(&self) -> &T {
        &self.results
    }

    /// Whether the batch still belongs to `world`.
    pub fn is_current(&self, world: &PhysicsWorld) -> bool {
        self.stamp == world.batch_stamp()
    }

    /// Explicit validation for diagnostics or a caller-owned commit sequence.
    pub fn validate_against(&self, world: &PhysicsWorld) -> Result<(), QueryBatchError> {
        let actual = world.batch_stamp();
        if self.stamp == actual {
            Ok(())
        } else {
            Err(QueryBatchError::StaleBatch {
                expected: self.stamp,
                actual,
            })
        }
    }

    /// Applies `apply` only if the world instance and revision are unchanged. The closure runs on
    /// the calling thread, after every worker has joined and the result set has been verified.
    pub fn commit<R>(
        self,
        world: &PhysicsWorld,
        apply: impl FnOnce(T) -> R,
    ) -> Result<R, QueryBatchError> {
        self.validate_against(world)?;
        Ok(apply(self.results))
    }
}

impl Batch<Vec<IndexedResult>> {
    /// Commit for tagged queries. `current_owner` must resolve the owner id to the generation that
    /// is authoritative *now*, and every result must match it. A stale owner rejects the whole
    /// batch: never apply half a movement pass.
    pub fn commit_indexed<R>(
        self,
        world: &PhysicsWorld,
        mut current_owner: impl FnMut(QueryOwner) -> bool,
        apply: impl FnOnce(Vec<IndexedResult>) -> R,
    ) -> Result<R, QueryBatchError> {
        self.validate_against(world)?;
        for result in &self.results {
            if !current_owner(result.owner) {
                return Err(QueryBatchError::StaleOwner {
                    owner: result.owner,
                });
            }
        }
        Ok(apply(self.results))
    }
}

/// A query tagged with the player/object that prepared it. The tag never influences evaluation; it
/// only lets the caller apply results to the right owner in a deterministic pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IndexedQuery {
    pub owner: QueryOwner,
    pub query: Query,
}

/// The result paired with the original owner tag.
#[derive(Clone, Debug, PartialEq)]
pub struct IndexedResult {
    pub owner: QueryOwner,
    pub result: QueryResult,
}

/// Why a batch was refused.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum QueryBatchError {
    #[error("query batch of {len} exceeds the cap {cap}")]
    TooManyQueries { len: usize, cap: usize },
    #[error("query at index {index} has invalid parameters")]
    InvalidQuery { index: usize },
    #[error("query at index {index} panicked")]
    QueryPanic { index: usize },
    #[error("external query executor panicked")]
    ExecutorPanic,
    #[error("executor returned {actual} results for {expected} queries")]
    WrongResultCount { expected: usize, actual: usize },
    #[error("executor returned an out-of-range index {index}")]
    OutOfRangeIndex { index: usize },
    #[error("executor returned index {index} more than once")]
    DuplicateResult { index: usize },
    #[error("executor did not return index {index}")]
    MissingResult { index: usize },
    #[error("batch was prepared for stamp {expected:?} but the world is now {actual:?}")]
    StaleBatch {
        expected: BatchStamp,
        actual: BatchStamp,
    },
    #[error("owner {owner:?} changed generation before commit")]
    StaleOwner { owner: QueryOwner },
}

/// Sequential/parallel choice, independent of the executor implementation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BatchConfig {
    pub parallel_at: usize,
    pub max_queries: usize,
}

impl Default for BatchConfig {
    fn default() -> Self {
        Self {
            parallel_at: DEFAULT_PARALLEL_THRESHOLD,
            max_queries: MAX_BATCH_QUERIES,
        }
    }
}

impl BatchConfig {
    /// Whether a batch of `len` queries should go to a parallel executor.
    pub fn use_parallel(&self, len: usize, executor_is_parallel: bool) -> bool {
        executor_is_parallel && len >= self.parallel_at.max(1) && len <= self.max_queries
    }
}

/// Supplied by the integration layer's worker pool. Jobs may finish in any order; each job returns
/// its input index with its result. The batch verifies exact coverage before commit. No query-owned
/// pool is created here.
pub trait QueryExecutor {
    /// False for the sequential fallback. Parallel implementations must override this.
    fn is_parallel(&self) -> bool {
        false
    }

    /// Calls `work(i)` for `0..count` and returns exactly one `(i, result)` pair per index. A
    /// missing, duplicate or out-of-range index is a contract violation and rejects the batch.
    fn map_indexed<T, F>(&self, count: usize, work: F) -> Vec<(usize, T)>
    where
        T: Send,
        F: Fn(usize) -> T + Sync + Send;
}

/// The owner-thread fallback. No threads, no queues.
#[derive(Clone, Copy, Debug, Default)]
pub struct SequentialExecutor;

impl QueryExecutor for SequentialExecutor {
    fn map_indexed<T, F>(&self, count: usize, work: F) -> Vec<(usize, T)>
    where
        T: Send,
        F: Fn(usize) -> T + Sync + Send,
    {
        (0..count).map(|index| (index, work(index))).collect()
    }
}

/// Runs a prepared batch against one immutable world view.
pub struct QueryBatch<'a, E: QueryExecutor + ?Sized> {
    view: QueryView<'a>,
    executor: &'a E,
    config: BatchConfig,
}

impl<'a, E: QueryExecutor + ?Sized> QueryBatch<'a, E> {
    pub fn new(view: QueryView<'a>, executor: &'a E) -> Self {
        Self {
            view,
            executor,
            config: BatchConfig::default(),
        }
    }

    pub fn with_config(view: QueryView<'a>, executor: &'a E, config: BatchConfig) -> Self {
        Self {
            view,
            executor,
            config,
        }
    }

    /// Executes the batch, using the executor only when the threshold allows it. Results keep the
    /// input order even when jobs finish out of order. The returned batch must be committed through
    /// `Batch::commit` so its stamp is re-checked against the world.
    pub fn run(&self, queries: &[Query]) -> Result<Batch<Vec<QueryResult>>, QueryBatchError> {
        let parallel = self
            .config
            .use_parallel(queries.len(), self.executor.is_parallel());
        self.execute(queries, parallel)
    }

    /// The same batch on the calling thread, for equivalence checks and small frames.
    pub fn run_sequential(
        &self,
        queries: &[Query],
    ) -> Result<Batch<Vec<QueryResult>>, QueryBatchError> {
        self.execute(queries, false)
    }

    /// Runs tagged queries and keeps their owner tags with the ordered results. Evaluation works
    /// directly on the tagged slice, so no temporary plain-query vector is needed.
    pub fn run_indexed(
        &self,
        queries: &[IndexedQuery],
    ) -> Result<Batch<Vec<IndexedResult>>, QueryBatchError> {
        let parallel = self
            .config
            .use_parallel(queries.len(), self.executor.is_parallel());
        self.execute_indexed(queries, parallel)
    }

    /// Tagged queries on the calling thread, for equivalence checks.
    pub fn run_indexed_sequential(
        &self,
        queries: &[IndexedQuery],
    ) -> Result<Batch<Vec<IndexedResult>>, QueryBatchError> {
        self.execute_indexed(queries, false)
    }

    fn execute(
        &self,
        queries: &[Query],
        parallel: bool,
    ) -> Result<Batch<Vec<QueryResult>>, QueryBatchError> {
        self.execute_impl(queries, parallel, Query::is_valid, evaluate)
    }

    fn execute_indexed(
        &self,
        queries: &[IndexedQuery],
        parallel: bool,
    ) -> Result<Batch<Vec<IndexedResult>>, QueryBatchError> {
        self.execute_impl(
            queries,
            parallel,
            |query| query.query.is_valid(),
            |world, query| IndexedResult {
                owner: query.owner,
                result: evaluate(world, query.query),
            },
        )
    }

    fn execute_impl<Q, R>(
        &self,
        queries: &[Q],
        parallel: bool,
        valid: impl Fn(&Q) -> bool,
        worker_evaluate: impl Fn(&PhysicsWorld, Q) -> R + Sync + Send,
    ) -> Result<Batch<Vec<R>>, QueryBatchError>
    where
        Q: Copy + Sync,
        R: Send,
    {
        self.validate_impl(queries, valid)?;
        // A panicking query becomes an indexed error; it cannot silently shorten the result set.
        // Copy the view out of `self` so the job closure cannot capture the executor type.
        let view = self.view;
        let work = move |index: usize| -> Result<R, QueryBatchError> {
            catch_unwind(AssertUnwindSafe(|| {
                worker_evaluate(view.world(), queries[index])
            }))
            .map_err(|_| QueryBatchError::QueryPanic { index })
        };
        let indexed = if parallel {
            catch_unwind(AssertUnwindSafe(|| {
                self.executor.map_indexed(queries.len(), work)
            }))
            .map_err(|_| QueryBatchError::ExecutorPanic)?
        } else {
            (0..queries.len())
                .map(|index| (index, work(index)))
                .collect()
        };
        let results = Self::install_indexed(queries.len(), indexed)?
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Batch::new(self.view.stamp(), results))
    }

    /// Places tagged results into input slots, rejecting any deviation from the exact index set.
    fn install_indexed<T>(
        count: usize,
        indexed: Vec<(usize, T)>,
    ) -> Result<Vec<T>, QueryBatchError> {
        if indexed.len() != count {
            return Err(QueryBatchError::WrongResultCount {
                expected: count,
                actual: indexed.len(),
            });
        }
        let mut slots: Vec<Option<T>> = (0..count).map(|_| None).collect();
        for (index, value) in indexed {
            let Some(slot) = slots.get_mut(index) else {
                return Err(QueryBatchError::OutOfRangeIndex { index });
            };
            if slot.is_some() {
                return Err(QueryBatchError::DuplicateResult { index });
            }
            *slot = Some(value);
        }
        slots
            .into_iter()
            .enumerate()
            .map(|(index, slot)| slot.ok_or(QueryBatchError::MissingResult { index }))
            .collect()
    }

    fn validate_impl<Q>(
        &self,
        queries: &[Q],
        valid: impl Fn(&Q) -> bool,
    ) -> Result<(), QueryBatchError> {
        if queries.len() > self.config.max_queries {
            return Err(QueryBatchError::TooManyQueries {
                len: queries.len(),
                cap: self.config.max_queries,
            });
        }
        for (index, query) in queries.iter().enumerate() {
            if !valid(query) {
                return Err(QueryBatchError::InvalidQuery { index });
            }
        }
        Ok(())
    }
}

fn lerp(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    add(a, scale(sub(b, a), t))
}

fn capsule_samples(from: Vec3, to: Vec3, radius: f32, requested: u8) -> Vec<Vec3> {
    let span = length(sub(to, from));
    let needed = (span / CAPSULE_SAMPLE_SPACING.max(radius)).ceil() as usize;
    let steps = needed.max(1).min(usize::from(requested) - 1);
    (0..=steps)
        .map(|i| lerp(from, to, i as f32 / steps as f32))
        .collect()
}

fn evaluate(world: &PhysicsWorld, query: Query) -> QueryResult {
    match query {
        Query::Ray {
            origin,
            dir,
            max,
            filter,
        } => QueryResult::Hit(world.raycast(origin, dir, max, filter)),
        Query::RayAll {
            origin,
            dir,
            max,
            filter,
        } => QueryResult::Hits(world.raycast_all(origin, dir, max, filter)),
        Query::Line { from, to, filter } => QueryResult::Flag(world.linecast(from, to, filter)),
        Query::SphereCast {
            origin,
            radius,
            dir,
            max,
            filter,
        } => QueryResult::Hit(world.sphere_cast(origin, radius, dir, max, filter)),
        Query::SphereCastAll {
            origin,
            radius,
            dir,
            max,
            filter,
        } => QueryResult::Hits(world.sphere_cast_all(origin, radius, dir, max, filter)),
        Query::CapsuleCast {
            from,
            to,
            radius,
            dir,
            max,
            filter,
            samples,
        } => {
            let mut best: Option<Hit> = None;
            for center in capsule_samples(from, to, radius, samples) {
                if let Some(hit) = world.sphere_cast(center, radius, dir, max, filter)
                    && best.is_none_or(|b| hit.distance < b.distance)
                {
                    best = Some(hit);
                }
            }
            QueryResult::Hit(best)
        }
        Query::CapsuleOverlap {
            from,
            to,
            radius,
            filter,
            samples,
        } => {
            let mut out = Vec::new();
            for center in capsule_samples(from, to, radius, samples) {
                out.extend(world.overlap_sphere(center, radius, filter));
            }
            out.sort_by_key(|o| o.instance);
            out.dedup_by_key(|o| o.instance);
            QueryResult::Overlaps(out)
        }
        Query::SphereCheck {
            center,
            radius,
            filter,
        } => QueryResult::Flag(world.check_sphere(center, radius, filter)),
        Query::SphereOverlap {
            center,
            radius,
            filter,
        } => QueryResult::Overlaps(world.overlap_sphere(center, radius, filter)),
    }
}

/// A player/object described by immutable physics data. The preparation helpers below need no
/// game state, so they can be called on the owner thread before a batch starts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayerQuery {
    pub owner: QueryOwner,
    /// Capsule centre.
    pub center: Vec3,
    pub camera: Vec3,
    pub forward: Vec3,
    pub radius: f32,
    pub height: f32,
    /// Reach of the movement sweep and the hit-detection ray.
    pub reach: f32,
}

/// An independent line-of-sight pair.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LosQuery {
    pub owner: QueryOwner,
    pub from: Vec3,
    pub to: Vec3,
}

/// Ground/movement sweeps for each player, in input order.
pub fn prepare_movement_queries(players: &[PlayerQuery], filter: Filter) -> Vec<IndexedQuery> {
    players
        .iter()
        .flat_map(|p| {
            let half = (p.height * 0.5).max(p.radius);
            let from = [p.center[0], p.center[1] - half + p.radius, p.center[2]];
            let to = [p.center[0], p.center[1] + half - p.radius, p.center[2]];
            [
                IndexedQuery {
                    owner: p.owner,
                    query: Query::SphereCast {
                        origin: p.center,
                        radius: p.radius,
                        dir: [0.0, -1.0, 0.0],
                        max: p.height,
                        filter,
                    },
                },
                IndexedQuery {
                    owner: p.owner,
                    query: Query::CapsuleCast {
                        from,
                        to,
                        radius: p.radius,
                        dir: p.forward,
                        max: p.reach,
                        filter,
                        samples: DEFAULT_CAPSULE_SAMPLES,
                    },
                },
            ]
        })
        .collect()
}

/// Area overlaps around each player.
pub fn prepare_overlap_queries(players: &[PlayerQuery], filter: Filter) -> Vec<IndexedQuery> {
    players
        .iter()
        .map(|p| IndexedQuery {
            owner: p.owner,
            query: Query::SphereOverlap {
                center: p.center,
                radius: p.radius,
                filter,
            },
        })
        .collect()
}

/// Hitscan/hit-detection rays for each player. For role hitboxes the caller first transforms the
/// ray into that model's space; the query itself stays independent of other players.
pub fn prepare_hit_detection_queries(players: &[PlayerQuery], filter: Filter) -> Vec<IndexedQuery> {
    players
        .iter()
        .map(|p| IndexedQuery {
            owner: p.owner,
            query: Query::Ray {
                origin: p.camera,
                dir: p.forward,
                max: p.reach,
                filter,
            },
        })
        .collect()
}

/// Line-of-sight checks, each with its own owner tag.
pub fn prepare_line_of_sight_queries(pairs: &[LosQuery], filter: Filter) -> Vec<IndexedQuery> {
    pairs
        .iter()
        .map(|pair| IndexedQuery {
            owner: pair.owner,
            query: Query::Line {
                from: pair.from,
                to: pair.to,
                filter,
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::math::Affine;
    use crate::{PanelMotion, Shape};

    /// A test-only adapter: it borrows the caller's scope, chunks indices and writes each result
    /// into its own slot. It is deliberately not a persistent pool and is not exported.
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
                        // Reverse order inside a chunk: completion order must not leak into results.
                        for (offset, slot) in slots[start..end].iter().enumerate().rev() {
                            let value = work(start + offset);
                            *slot.lock().expect("result slot poisoned") = Some(value);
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
                            .expect("result slot poisoned")
                            .expect("result slot not filled"),
                    )
                })
                .collect()
        }
    }

    fn box_placement(center: Vec3, size: Vec3, layer: u8) -> crate::Placement {
        (
            Shape::Box,
            Affine::from_pose(center, [0.0, 0.0, 0.0, 1.0]).then(&Affine::scaling(size)),
            layer,
            false,
            0,
            0,
        )
    }

    fn layer_world() -> crate::Layers {
        crate::Layers {
            names: vec!["Default".into(), "Hitbox".into()],
            collision_matrix: vec![1, 2],
        }
    }

    fn with_group(mut placement: crate::ColliderPlacement, group: u32) -> crate::ColliderPlacement {
        let (shape, transform, layer, trigger, _, owner) = placement.geometry;
        placement.geometry = (shape, transform, layer, trigger, group, owner);
        placement
    }

    fn fixture(objects: usize) -> PhysicsWorld {
        let mut placed = Vec::new();
        placed.push(box_placement([0.0, -0.5, 0.0], [80.0, 1.0, 80.0], 0));
        for index in 0..objects {
            let x = -30.0 + (index % 12) as f32 * 5.0;
            let z = -30.0 + (index / 12) as f32 * 5.0;
            placed.push(box_placement([x, 1.0, z], [1.2, 2.0, 1.2], 0));
        }
        // A hitbox-like collider in a query-only layer; it never enters Rapier.
        placed.push((
            Shape::Sphere {
                center: [3.0, 1.4, 3.0],
                radius: 0.4,
            },
            Affine::IDENTITY,
            1,
            false,
            0,
            7,
        ));
        PhysicsWorld::new(layer_world(), Vec::new(), placed)
    }

    fn workload(players: usize) -> Vec<PlayerQuery> {
        (0..players)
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

    fn all_queries(players: &[PlayerQuery]) -> Vec<IndexedQuery> {
        let solid = Filter::solid(1);
        let mut out = prepare_movement_queries(players, solid);
        out.extend(prepare_overlap_queries(players, solid));
        out.extend(prepare_hit_detection_queries(players, solid));
        let pairs: Vec<LosQuery> = players
            .iter()
            .map(|p| LosQuery {
                owner: p.owner,
                from: p.camera,
                to: add(p.camera, scale(p.forward, p.reach)),
            })
            .collect();
        out.extend(prepare_line_of_sight_queries(&pairs, solid));
        out
    }

    fn committed<T>(world: &PhysicsWorld, batch: Batch<T>) -> T {
        batch
            .commit(world, |results| results)
            .expect("batch stamp is current")
    }

    fn assert_batches_match(world: &PhysicsWorld, queries: &[IndexedQuery]) {
        let executor = ScopedExecutor { threads: 3 };
        let view = QueryView::new(world);
        let batch = QueryBatch::new(view, &executor);
        let parallel = committed(world, batch.run_indexed(queries).expect("valid workload"));
        let sequential = committed(
            world,
            batch
                .run_indexed_sequential(queries)
                .expect("valid workload"),
        );
        assert_eq!(parallel, sequential);
        assert_eq!(queries.len(), parallel.len());
        for (input, output) in queries.iter().zip(&parallel) {
            assert_eq!(input.owner, output.owner);
        }
        assert_eq!(batch.view.stamp(), world.batch_stamp());
    }

    #[test]
    fn threshold_keeps_small_batches_on_the_owner_thread() {
        let config = BatchConfig::default();
        assert!(!config.use_parallel(DEFAULT_PARALLEL_THRESHOLD - 1, true));
        assert!(config.use_parallel(DEFAULT_PARALLEL_THRESHOLD, true));
        assert!(!config.use_parallel(DEFAULT_PARALLEL_THRESHOLD, false));
        assert!(!config.use_parallel(MAX_BATCH_QUERIES + 1, true));
        assert_eq!(config.max_queries, MAX_BATCH_QUERIES);
    }

    #[test]
    fn invalid_queries_are_rejected_before_execution() {
        let world = fixture(4);
        let executor = SequentialExecutor;
        let batch = QueryBatch::new(QueryView::new(&world), &executor);
        let bad = Query::Ray {
            origin: [f32::NAN, 0.0, 0.0],
            dir: [1.0, 0.0, 0.0],
            max: 1.0,
            filter: Filter::solid(1),
        };
        assert_eq!(
            batch.run(&[bad]).err(),
            Some(QueryBatchError::InvalidQuery { index: 0 })
        );
        assert_eq!(
            batch
                .run(&vec![
                    Query::Line {
                        from: [0.0; 3],
                        to: [1.0; 3],
                        filter: Filter::solid(1),
                    };
                    MAX_BATCH_QUERIES + 1
                ])
                .err(),
            Some(QueryBatchError::TooManyQueries {
                len: MAX_BATCH_QUERIES + 1,
                cap: MAX_BATCH_QUERIES,
            })
        );
    }

    #[test]
    fn indexed_invalid_query_is_rejected_before_execution() {
        let world = small_world();
        // A panicking executor proves validation happens before any job is dispatched.
        let executor = BrokenExecutor { mode: "panic" };
        let batch = QueryBatch::new(QueryView::new(&world), &executor);
        let queries = [
            IndexedQuery {
                owner: QueryOwner::new(1, 1),
                query: ray_at(0.0, 1.0),
            },
            IndexedQuery {
                owner: QueryOwner::new(2, 1),
                query: Query::Ray {
                    origin: [f32::NAN, 0.0, 0.0],
                    dir: [0.0, 0.0, 1.0],
                    max: 1.0,
                    filter: Filter::solid(1),
                },
            },
        ];
        let expected = Some(QueryBatchError::InvalidQuery { index: 1 });
        assert_eq!(batch.run_indexed(&queries).err(), expected);
        assert_eq!(batch.run_indexed_sequential(&queries).err(), expected);
    }

    #[test]
    fn batches_match_sequential_for_20_64_and_100_players() {
        for count in [20, 64, 100] {
            let world = fixture(240);
            let players = workload(count);
            assert_batches_match(&world, &all_queries(&players));
        }
    }

    #[test]
    fn corners_overlaps_and_hitboxes_keep_their_order() {
        let world = fixture(240);
        let players = workload(20);
        let filter = Filter::solid(1);
        let mut queries = all_queries(&players);
        for player in &players {
            queries.push(IndexedQuery {
                owner: player.owner,
                query: Query::SphereCastAll {
                    origin: player.center,
                    radius: player.radius,
                    dir: player.forward,
                    max: player.reach,
                    filter,
                },
            });
            queries.push(IndexedQuery {
                owner: player.owner,
                query: Query::RayAll {
                    origin: player.camera,
                    dir: player.forward,
                    max: player.reach,
                    filter,
                },
            });
            queries.push(IndexedQuery {
                owner: player.owner,
                query: Query::CapsuleOverlap {
                    from: player.center,
                    to: add(player.center, [0.0, 1.0, 0.0]),
                    radius: player.radius,
                    filter,
                    samples: DEFAULT_CAPSULE_SAMPLES,
                },
            });
        }
        assert_batches_match(&world, &queries);

        // Query-only hitbox layer: a ray and an overlap both find the same collider.
        let hitbox = Filter::from(2);
        let hitbox_queries = [
            Query::Ray {
                origin: [3.0, 1.4, 0.0],
                dir: [0.0, 0.0, 1.0],
                max: 10.0,
                filter: hitbox,
            },
            Query::SphereOverlap {
                center: [3.0, 1.4, 3.0],
                radius: 0.5,
                filter: hitbox,
            },
        ];
        let executor = ScopedExecutor { threads: 2 };
        let batch = QueryBatch::new(QueryView::new(&world), &executor);
        let results = committed(
            &world,
            batch.run(&hitbox_queries).expect("valid hitbox queries"),
        );
        assert!(matches!(results[0], QueryResult::Hit(Some(_))));
        match &results[1] {
            QueryResult::Overlaps(list) => {
                assert_eq!(list.len(), 1);
                assert_eq!(list[0].layer, 1);
                assert_eq!(list[0].owner, 7);
            }
            other => panic!("expected overlaps, got {other:?}"),
        }
    }

    #[test]
    fn revisions_track_moving_platforms_and_animated_doors() {
        let mut chamber =
            crate::ColliderPlacement::from(box_placement([0.0, 0.0, 0.0], [1.0, 2.0, 1.0], 0));
        chamber.path = "Chamber/Leaf".into();
        let mut door = with_group(
            crate::ColliderPlacement::from(box_placement([1.0, 1.0, -6.0], [1.0, 2.0, 0.2], 0)),
            42,
        );
        door.panel_motions = vec![PanelMotion {
            delta: [0.0, 0.0, 3.0],
            base: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            pivot: [0.0; 3],
        }];
        door.panel_center = [0.0; 3];
        let mut world = PhysicsWorld::from_placements(layer_world(), Vec::new(), [chamber, door]);
        world.add_body(
            9000,
            vec![box_placement([0.0, 0.0, 0.0], [1.0, 2.0, 1.0], 0)],
        );
        world.set_body_pose(9000, [10.0, 1.0, 10.0], [0.0, 0.0, 0.0, 1.0]);
        world.register_body_panels(9000);
        world.register_group_panels(42);

        let ray = Query::Ray {
            origin: [0.0, 1.0, 0.0],
            dir: [1.0, 0.0, 0.0],
            max: 20.0,
            filter: Filter::solid(1),
        };
        let door_ray = Query::Ray {
            origin: [1.0, 1.0, -10.0],
            dir: [0.0, 0.0, 1.0],
            max: 8.0,
            filter: Filter::solid(1),
        };
        let executor = ScopedExecutor { threads: 2 };
        let (epoch, before) = {
            let view = QueryView::new(&world);
            let batch = QueryBatch::new(view, &executor);
            (
                batch.view.epoch(),
                committed(&world, batch.run(&[ray, door_ray]).expect("valid queries")),
            )
        };
        assert!(matches!(before[0], QueryResult::Hit(None)));
        assert!(matches!(before[1], QueryResult::Hit(Some(_))));

        assert!(world.set_body_pose(9000, [2.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]));
        world.set_group_progress(42, 1.0);
        world.set_group_trigger(42, true);
        world.set_group_enabled(42, false);
        let (moved_epoch, after) = {
            let view = QueryView::new(&world);
            let batch = QueryBatch::new(view, &executor);
            (
                batch.view.epoch(),
                committed(&world, batch.run(&[ray, door_ray]).expect("valid queries")),
            )
        };
        assert!(moved_epoch > epoch);
        assert!(matches!(after[0], QueryResult::Hit(Some(_))));
        // A disabled group is invisible.
        assert!(matches!(after[1], QueryResult::Hit(None)));

        world.set_group_enabled(42, true);
        // Closing keeps the leaf as a trigger: solid queries skip it, trigger queries see it.
        let (_, trigger_view) = {
            let view = QueryView::new(&world);
            let batch = QueryBatch::new(view, &executor);
            (
                batch.view.epoch(),
                committed(
                    &world,
                    batch
                        .run(&[Query::Ray {
                            origin: [1.0, 1.0, -10.0],
                            dir: [0.0, 0.0, 1.0],
                            max: 8.0,
                            filter: Filter::from(1),
                        }])
                        .expect("valid queries"),
                ),
            )
        };
        assert!(matches!(trigger_view[0], QueryResult::Hit(Some(_))));
        world.set_group_trigger(42, false);
        let solid_view = {
            let view = QueryView::new(&world);
            let batch = QueryBatch::new(view, &executor);
            committed(&world, batch.run(&[ray, door_ray]).expect("valid queries"))
        };
        assert!(matches!(solid_view[1], QueryResult::Hit(Some(_))));
        assert!(world.remove_body(9000));
        assert!(QueryView::new(&world).epoch() > moved_epoch);
    }

    #[test]
    fn rotating_panel_sweep_stays_consistent_between_sequential_and_batched_reads() {
        let mut panel = with_group(
            crate::ColliderPlacement::from(box_placement([1.0, 1.0, 0.0], [1.0, 2.0, 1.0], 0)),
            7,
        );
        panel.panel_motions = vec![PanelMotion {
            delta: [0.0; 3],
            base: [0.0; 3],
            rotation: [
                0.0,
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
                std::f32::consts::FRAC_1_SQRT_2,
            ],
            pivot: [0.0; 3],
        }];
        let mut world = PhysicsWorld::from_placements(layer_world(), Vec::new(), [panel]);
        world.register_group_panels(7);
        let ray_at = |x: f32| Query::Ray {
            origin: [x, 1.0, -5.0],
            dir: [0.0, 0.0, 1.0],
            max: 12.0,
            filter: Filter::solid(1),
        };
        // Twenty rays cross the threshold, so the comparison really exercises the external
        // executor rather than only the sequential fallback.
        let rays: Vec<IndexedQuery> = (0..20)
            .map(|i| IndexedQuery {
                owner: QueryOwner::new(i as u32, 1),
                query: ray_at(0.5 + i as f32 * 0.05),
            })
            .collect();
        for progress in [0.0, 0.25, 0.5, 0.75, 1.0] {
            world.set_group_progress(7, progress);
            assert_batches_match(&world, &rays);
        }
        world.set_group_progress(7, 0.0);
        let closed = QueryView::new(&world).world().raycast(
            [1.0, 1.0, -5.0],
            [0.0, 0.0, 1.0],
            12.0,
            Filter::solid(1),
        );
        world.set_group_progress(7, 1.0);
        let open = QueryView::new(&world).world().raycast(
            [1.0, 1.0, -5.0],
            [0.0, 0.0, 1.0],
            12.0,
            Filter::solid(1),
        );
        assert!(closed.is_some() && open.is_none());
    }

    /// A deterministic generator so every reported failure has a reproducible seed.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u32 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            (x >> 32) as u32
        }

        fn unit(&mut self) -> f32 {
            (self.next() >> 8) as f32 / (1u32 << 24) as f32
        }

        fn range(&mut self, lo: f32, hi: f32) -> f32 {
            lo + self.unit() * (hi - lo)
        }

        fn pick<T: Copy>(&mut self, values: &[T]) -> T {
            values[self.next() as usize % values.len()]
        }
    }

    fn owned_box(center: Vec3, size: Vec3, layer: u8, group: u32, owner: u32) -> crate::Placement {
        let (shape, transform, _, _, _, _) = box_placement(center, size, layer);
        (shape, transform, layer, false, group, owner)
    }

    struct BrokenExecutor {
        mode: &'static str,
    }

    impl QueryExecutor for BrokenExecutor {
        fn is_parallel(&self) -> bool {
            true
        }

        fn map_indexed<T, F>(&self, count: usize, work: F) -> Vec<(usize, T)>
        where
            T: Send,
            F: Fn(usize) -> T + Sync + Send,
        {
            let mut out: Vec<(usize, T)> = (0..count).rev().map(|i| (i, work(i))).collect();
            match self.mode {
                "short" => {
                    out.pop();
                }
                "long" => out.push((count, work(0))),
                "duplicate" => {
                    if !out.is_empty() {
                        out[0].0 = out[out.len() - 1].0;
                    }
                }
                "panic" => panic!("executor failed"),
                _ => {}
            }
            out
        }
    }

    fn small_world() -> PhysicsWorld {
        PhysicsWorld::new(layer_world(), Vec::new(), vec![])
    }

    fn ray_at(z: f32, max: f32) -> Query {
        Query::Ray {
            origin: [0.0, 0.0, z],
            dir: [0.0, 0.0, 1.0],
            max,
            filter: Filter::solid(1),
        }
    }

    #[test]
    fn executor_must_return_exactly_one_result_per_input_index() {
        let world = small_world();
        let queries = [ray_at(0.0, 1.0), ray_at(1.0, 1.0)];
        let view = QueryView::new(&world);
        let config = BatchConfig {
            parallel_at: 1,
            ..BatchConfig::default()
        };

        for (mode, expected) in [
            (
                "short",
                QueryBatchError::WrongResultCount {
                    expected: 2,
                    actual: 1,
                },
            ),
            (
                "long",
                QueryBatchError::WrongResultCount {
                    expected: 2,
                    actual: 3,
                },
            ),
            ("duplicate", QueryBatchError::DuplicateResult { index: 0 }),
        ] {
            let executor = BrokenExecutor { mode };
            let batch = QueryBatch::with_config(view, &executor, config);
            assert_eq!(batch.run(&queries).err(), Some(expected), "{mode}");
        }

        let executor = BrokenExecutor { mode: "panic" };
        let batch = QueryBatch::with_config(view, &executor, config);
        assert_eq!(
            batch.run(&queries).err(),
            Some(QueryBatchError::ExecutorPanic)
        );
    }

    #[test]
    fn out_of_range_and_missing_slots_are_named() {
        assert_eq!(
            QueryBatch::<SequentialExecutor>::install_indexed(2, vec![(0, 1), (2, 2)]).err(),
            Some(QueryBatchError::OutOfRangeIndex { index: 2 })
        );
        assert_eq!(
            QueryBatch::<SequentialExecutor>::install_indexed(
                2,
                vec![(0, Err::<u8, _>(QueryBatchError::QueryPanic { index: 1 }))],
            )
            .err(),
            Some(QueryBatchError::WrongResultCount {
                expected: 2,
                actual: 1
            })
        );
    }

    #[test]
    fn query_error_from_a_job_aborts_the_whole_batch() {
        let indexed = vec![
            (0, Ok(QueryResult::Flag(true))),
            (
                1,
                Err::<QueryResult, _>(QueryBatchError::QueryPanic { index: 1 }),
            ),
        ];
        let results = QueryBatch::<SequentialExecutor>::install_indexed(2, indexed)
            .and_then(|results| results.into_iter().collect::<Result<Vec<_>, _>>());
        assert!(results.is_err_and(|err| err == QueryBatchError::QueryPanic { index: 1 }));
    }

    #[test]
    fn stale_world_stamp_and_owner_generation_reject_commit() {
        let mut world = small_world();
        let executor = SequentialExecutor;
        let owner = QueryOwner::new(42, 1);
        let queries = [IndexedQuery {
            owner,
            query: ray_at(0.0, 1.0),
        }];
        let batch = QueryBatch::new(QueryView::new(&world), &executor)
            .run_indexed(&queries)
            .expect("valid query");
        assert!(batch.is_current(&world));

        let stale = world.batch_stamp();
        world.set_group_enabled(7, false);
        assert_eq!(
            batch.validate_against(&world),
            Err(QueryBatchError::StaleBatch {
                expected: stale,
                actual: world.batch_stamp(),
            })
        );
        assert_eq!(
            batch.commit(&world, |_| "applied"),
            Err(QueryBatchError::StaleBatch {
                expected: stale,
                actual: world.batch_stamp(),
            })
        );

        let fresh = QueryBatch::new(QueryView::new(&world), &executor)
            .run_indexed(&queries)
            .expect("valid query");
        let mut applied = false;
        assert_eq!(
            fresh.clone().commit_indexed(
                &world,
                |current| current.id == 42 && current.generation == 2,
                |_| applied = true,
            ),
            Err(QueryBatchError::StaleOwner { owner })
        );
        assert!(!applied);
        assert_eq!(
            fresh.commit_indexed(
                &world,
                |current| current.id == 42 && current.generation == 1,
                |_| applied = true,
            ),
            Ok(())
        );
        assert!(applied);
    }

    #[test]
    fn clones_and_revision_overflow_change_world_identity() {
        let mut world = small_world();
        let executor = SequentialExecutor;
        let query = ray_at(0.0, 1.0);
        let original = QueryBatch::new(QueryView::new(&world), &executor)
            .run(&[query])
            .expect("valid query");
        let clone = world.clone();
        assert_eq!(clone.revision(), world.revision());
        assert_ne!(clone.world_id(), world.world_id());
        let original_stamp = original.stamp();
        assert_eq!(
            original.commit(&clone, |_| ()),
            Err(QueryBatchError::StaleBatch {
                expected: original_stamp,
                actual: clone.batch_stamp(),
            })
        );

        world.revision = u64::MAX;
        let before = world.batch_stamp();
        let overflowed = QueryBatch::new(QueryView::new(&world), &executor)
            .run(&[query])
            .expect("valid query");
        world.set_group_enabled(8, false);
        assert_ne!(world.batch_stamp(), BatchStamp::new(before.world_id, 0));
        assert_eq!(
            overflowed.commit(&world, |_| ()),
            Err(QueryBatchError::StaleBatch {
                expected: before,
                actual: world.batch_stamp(),
            })
        );
    }

    #[test]
    fn layer_collision_edits_invalidate_results_and_are_symmetric() {
        let mut world = small_world();
        let executor = SequentialExecutor;
        let query = ray_at(0.0, 1.0);
        let batch = QueryBatch::new(QueryView::new(&world), &executor)
            .run(&[query])
            .expect("valid query");
        assert!(world.set_layer_collision(0, 1, true));
        assert_eq!(world.layers().colliding_with(0), 3);
        assert_eq!(world.layers().colliding_with(1), 3);
        assert!(!world.set_layer_collision(0, 1, true));
        assert!(!world.set_layer_collision(0, 32, true));
        let stale = batch.stamp();
        assert_eq!(
            batch.commit(&world, |_| ()),
            Err(QueryBatchError::StaleBatch {
                expected: stale,
                actual: world.batch_stamp(),
            })
        );
    }

    #[test]
    fn shuffled_queries_keep_their_exact_owner_results() {
        let mut placed = Vec::new();
        for owner in 1..=16u32 {
            placed.push(owned_box(
                [owner as f32 - 8.5, 0.0, 3.0],
                [0.8, 2.0, 0.2],
                0,
                0,
                owner,
            ));
        }
        let world = PhysicsWorld::new(layer_world(), Vec::new(), placed);
        let executor = BrokenExecutor { mode: "reverse" };
        let view = QueryView::new(&world);
        let batch = QueryBatch::new(view, &executor);

        let mut rng = Rng(0x5eed);
        for seed in 0..12 {
            let mut queries: Vec<IndexedQuery> = (1..=16u32)
                .map(|owner| IndexedQuery {
                    owner: QueryOwner::new(owner, seed),
                    query: Query::Ray {
                        origin: [owner as f32 - 8.5, 0.0, 0.0],
                        dir: [0.0, 0.0, 1.0],
                        max: 10.0,
                        filter: Filter::solid(1),
                    },
                })
                .collect();
            for i in (1..queries.len()).rev() {
                let j = rng.next() as usize % (i + 1);
                queries.swap(i, j);
            }
            let results = committed(&world, batch.run_indexed(&queries).expect("valid queries"));
            assert_eq!(results.len(), queries.len());
            for (input, output) in queries.iter().zip(&results) {
                assert_eq!(input.owner, output.owner);
                match &output.result {
                    QueryResult::Hit(Some(hit)) => assert_eq!(hit.owner, input.owner.id),
                    other => panic!(
                        "seed {seed}: expected a hit for {:?}, got {other:?}",
                        input.owner
                    ),
                }
            }
        }
    }

    #[test]
    fn property_batches_are_complete_ordered_and_stamp_checked() {
        for seed in 0..24u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let mut placed = vec![box_placement([0.0, -1.0, 0.0], [24.0, 1.0, 24.0], 0)];
            for index in 0..10 {
                let x = rng.range(-8.0, 8.0);
                let z = rng.range(2.0, 12.0);
                let size = [
                    rng.range(0.2, 2.0),
                    rng.range(0.2, 3.0),
                    rng.range(0.05, 1.0),
                ];
                placed.push(owned_box(
                    [x, size[1] * 0.5, z],
                    size,
                    rng.pick(&[0, 1]),
                    0,
                    index as u32 + 1,
                ));
            }
            let mut world = PhysicsWorld::new(layer_world(), Vec::new(), placed);
            world.set_group_trigger(3, seed % 2 == 0);
            let executor = ScopedExecutor { threads: 4 };
            let view = QueryView::new(&world);
            let batch = QueryBatch::new(view, &executor);

            let mut queries = Vec::with_capacity(40);
            for index in 0..40u32 {
                let origin = [
                    rng.range(-6.0, 6.0),
                    rng.range(0.0, 2.0),
                    rng.range(-2.0, 2.0),
                ];
                let dir = [
                    rng.range(-1.0, 1.0),
                    rng.range(-0.3, 0.3),
                    rng.range(0.1, 1.0),
                ];
                let filter = Filter {
                    layers: rng.pick(&[1, 2, 3]),
                    triggers: seed % 3 == 0,
                };
                let query = match index % 8 {
                    0 => Query::Ray {
                        origin,
                        dir,
                        max: rng.range(0.0, 24.0),
                        filter,
                    },
                    1 => Query::RayAll {
                        origin,
                        dir,
                        max: rng.range(0.0, 24.0),
                        filter,
                    },
                    2 => Query::Line {
                        from: origin,
                        to: add(origin, scale(dir, rng.range(0.0, 24.0))),
                        filter,
                    },
                    3 => Query::SphereCast {
                        origin,
                        radius: rng.range(0.01, 0.8),
                        dir,
                        max: rng.range(0.0, 24.0),
                        filter,
                    },
                    4 => Query::SphereCastAll {
                        origin,
                        radius: rng.range(0.01, 0.8),
                        dir,
                        max: rng.range(0.0, 24.0),
                        filter,
                    },
                    5 => Query::CapsuleCast {
                        from: origin,
                        to: add(origin, [0.0, rng.range(0.1, 1.5), 0.0]),
                        radius: rng.range(0.05, 0.5),
                        dir,
                        max: rng.range(0.0, 24.0),
                        filter,
                        samples: rng.pick(&[2, 3, 8, MAX_CAPSULE_SAMPLES]),
                    },
                    6 => Query::CapsuleOverlap {
                        from: origin,
                        to: add(origin, [0.0, rng.range(0.1, 1.5), 0.0]),
                        radius: rng.range(0.05, 0.5),
                        filter,
                        samples: rng.pick(&[2, 3, 8, MAX_CAPSULE_SAMPLES]),
                    },
                    _ => Query::SphereOverlap {
                        center: origin,
                        radius: rng.range(0.01, 1.0),
                        filter,
                    },
                };
                queries.push(IndexedQuery {
                    owner: QueryOwner::new(index % 4 + 1, seed as u32 % 3 + 1),
                    query,
                });
            }

            let parallel_batch = batch.run_indexed(&queries).expect("valid batch");
            let parallel_results_stamp = parallel_batch.stamp();
            let parallel = committed(&world, parallel_batch);
            let sequential = committed(
                &world,
                batch.run_indexed_sequential(&queries).expect("valid batch"),
            );
            assert_eq!(parallel, sequential, "seed {seed}");
            assert_eq!(parallel.len(), queries.len(), "seed {seed}");
            for (input, output) in queries.iter().zip(&parallel) {
                assert_eq!(input.owner, output.owner, "seed {seed}");
            }
            let stamp = view.stamp();
            assert_eq!(stamp, batch.view.stamp());
            world.set_group_enabled(5, false);
            assert_ne!(stamp, world.batch_stamp());
            assert_eq!(
                parallel_results_stamp, stamp,
                "the committed batch must carry the prepare-time stamp"
            );
        }
    }

    #[test]
    fn invalid_inputs_are_rejected_without_running_jobs() {
        let world = small_world();
        let executor = BrokenExecutor { mode: "panic" };
        let batch = QueryBatch::new(QueryView::new(&world), &executor);
        let bad = [
            Query::Ray {
                origin: [f32::INFINITY, 0.0, 0.0],
                dir: [0.0, 0.0, 1.0],
                max: 1.0,
                filter: Filter::solid(1),
            },
            Query::Ray {
                origin: [0.0; 3],
                dir: [0.0, 0.0, 1.0],
                max: -1.0,
                filter: Filter::solid(1),
            },
            Query::SphereCast {
                origin: [0.0; 3],
                radius: -0.1,
                dir: [0.0, 0.0, 1.0],
                max: 1.0,
                filter: Filter::solid(1),
            },
            Query::CapsuleOverlap {
                from: [0.0; 3],
                to: [1.0; 3],
                radius: 0.3,
                filter: Filter::solid(1),
                samples: 1,
            },
            Query::SphereCheck {
                center: [0.0, f32::NAN, 0.0],
                radius: 1.0,
                filter: Filter::solid(1),
            },
        ];
        for (index, query) in bad.iter().enumerate() {
            assert_eq!(
                batch.run(&[*query]).err(),
                Some(QueryBatchError::InvalidQuery { index: 0 }),
                "case {index}"
            );
        }
    }

    #[test]
    fn edge_case_queries_have_explicit_results() {
        let mut world = PhysicsWorld::new(
            layer_world(),
            Vec::new(),
            vec![
                owned_box([0.0, 1.0, 5.0], [4.0, 4.0, 0.05], 0, 0, 100),
                owned_box([-0.5, 1.0, 5.0], [1.2, 2.0, 0.05], 0, 0, 101),
                owned_box([0.5, 1.0, 5.0], [1.2, 2.0, 0.05], 0, 0, 102),
                (
                    Shape::Sphere {
                        center: [3.0, 1.0, 4.0],
                        radius: 0.4,
                    },
                    Affine::IDENTITY,
                    1,
                    false,
                    9,
                    103,
                ),
            ],
        );
        world.set_group_trigger(9, true);
        let executor = ScopedExecutor { threads: 3 };
        let view = QueryView::new(&world);
        let batch = QueryBatch::new(view, &executor);
        let filter = Filter::solid(1);

        let maybe_distance = |query| -> Option<f32> {
            let results = committed(&world, batch.run(&[query]).expect("valid query"));
            match &results[0] {
                QueryResult::Hit(hit) => hit.as_ref().map(|h| h.distance),
                other => panic!("expected a hit result, got {other:?}"),
            }
        };
        let distance = |query| -> f32 { maybe_distance(query).expect("expected a hit") };

        // Zero-length and zero-radius rays: no movement means no front face.
        assert_eq!(
            committed(&world, batch.run(&[ray_at(0.0, 0.0)]).expect("valid")),
            vec![QueryResult::Hit(None)]
        );
        let ray_distance = distance(Query::Ray {
            origin: [0.0, 1.0, 0.0],
            dir: [0.0, 0.0, 1.0],
            max: 10.0,
            filter,
        });
        let zero_radius = distance(Query::SphereCast {
            origin: [0.0, 1.0, 0.0],
            radius: 0.0,
            dir: [0.0, 0.0, 1.0],
            max: 10.0,
            filter,
        });
        assert!((ray_distance - zero_radius).abs() < 1e-5);

        // A sphere smaller than the old 0.05 m cut-off still sweeps and reaches the thin wall.
        let tiny = distance(Query::SphereCast {
            origin: [0.0, 1.0, 0.0],
            radius: 0.025,
            dir: [0.0, 0.0, 1.0],
            max: 10.0,
            filter,
        });
        assert!((tiny - (ray_distance - 0.025)).abs() < 1e-4);
        let unnormalized = distance(Query::Ray {
            origin: [0.0, 1.0, 0.0],
            dir: [0.0, 0.0, 100.0],
            max: 10.0,
            filter,
        });
        assert!((unnormalized - ray_distance).abs() < 1e-5);
        let high_speed = distance(Query::SphereCast {
            origin: [0.0, 1.0, 0.0],
            radius: 0.4,
            dir: [0.0, 0.0, 1_000_000.0],
            max: 10.0,
            filter,
        });
        assert!((high_speed - (ray_distance - 0.4)).abs() < 1e-4);

        // Starting inside a collider: front-face queries ignore it, SphereCastAll reports it at 0.
        let inside = committed(
            &world,
            batch
                .run(&[
                    Query::Ray {
                        origin: [0.0, 1.0, 5.0],
                        dir: [0.0, 0.0, 1.0],
                        max: 10.0,
                        filter,
                    },
                    Query::SphereCast {
                        origin: [0.0, 1.0, 5.0],
                        radius: 0.1,
                        dir: [0.0, 0.0, 1.0],
                        max: 10.0,
                        filter,
                    },
                    Query::SphereCastAll {
                        origin: [0.0, 1.0, 5.0],
                        radius: 0.1,
                        dir: [0.0, 0.0, 1.0],
                        max: 10.0,
                        filter,
                    },
                ])
                .expect("valid queries"),
        );
        assert_eq!(inside[0], QueryResult::Hit(None));
        assert_eq!(inside[1], QueryResult::Hit(None));
        match &inside[2] {
            QueryResult::Hits(hits) => assert!(hits.iter().any(|h| h.distance == 0.0)),
            other => panic!("expected hits, got {other:?}"),
        }

        // Equal distances are ordered by instance, and every collider keeps its own slot.
        let ties = committed(
            &world,
            batch
                .run(&[Query::RayAll {
                    origin: [0.0, 1.0, 0.0],
                    dir: [0.0, 0.0, 1.0],
                    max: 10.0,
                    filter,
                }])
                .expect("valid query"),
        );
        match &ties[0] {
            QueryResult::Hits(hits) => {
                assert!(hits.len() >= 2);
                for pair in hits.windows(2) {
                    assert!(pair[0].distance <= pair[1].distance);
                    if pair[0].distance == pair[1].distance {
                        assert!(pair[0].instance <= pair[1].instance);
                    }
                }
            }
            other => panic!("expected hits, got {other:?}"),
        }

        // Trigger group and layer mask interaction.
        let solid_hit = maybe_distance(Query::Ray {
            origin: [3.0, 1.0, 0.0],
            dir: [0.0, 0.0, 1.0],
            max: 10.0,
            filter,
        });
        let mask_hit = maybe_distance(Query::Ray {
            origin: [3.0, 1.0, 0.0],
            dir: [0.0, 0.0, 1.0],
            max: 10.0,
            filter: Filter::from(2),
        });
        assert!(solid_hit.is_none());
        assert!(mask_hit.is_some_and(|d| d > 0.0));
        assert!(matches!(
            committed(
                &world,
                batch
                    .run(&[Query::SphereCheck {
                        center: [3.0, 1.0, 4.0],
                        radius: 0.01,
                        filter,
                    }])
                    .expect("valid query")
            )[0],
            QueryResult::Flag(false)
        ));
    }

    #[test]
    fn sampled_capsule_can_miss_a_thin_collider_between_centres() {
        let world = PhysicsWorld::new(
            layer_world(),
            Vec::new(),
            vec![(
                Shape::Sphere {
                    center: [0.5, 1.0, 0.43],
                    radius: 0.1,
                },
                Affine::IDENTITY,
                0,
                false,
                0,
                99,
            )],
        );
        // The capsule segment is lateral to the sweep: its true swept volume covers x = 0.5, but
        // the default sample centres are x = 0, 0.5 and 1. The middle sphere starts inside the
        // small collider, so `sphere_cast` ignores it, while the end spheres miss laterally.
        let common = Query::CapsuleCast {
            from: [0.0, 1.0, 0.0],
            to: [1.0, 1.0, 0.0],
            radius: 0.35,
            dir: [0.0, 0.0, 1.0],
            max: 2.0,
            filter: Filter::solid(1),
            samples: DEFAULT_CAPSULE_SAMPLES,
        };
        let executor = SequentialExecutor;
        let batch = QueryBatch::new(QueryView::new(&world), &executor);
        let default_result = committed(&world, batch.run(&[common]).expect("valid capsule"));
        // The wall crosses the mathematical capsule but lies between sampled sphere centres: the
        // first sphere stops short, the middle one starts inside and ignores initial overlap.
        assert_eq!(default_result, vec![QueryResult::Hit(None)]);

        let mut denser = common;
        if let Query::CapsuleCast { samples, .. } = &mut denser {
            *samples = MAX_CAPSULE_SAMPLES;
        }
        let dense_result = committed(&world, batch.run(&[denser]).expect("valid capsule"));
        assert!(matches!(dense_result[0], QueryResult::Hit(Some(_))));
    }
}
