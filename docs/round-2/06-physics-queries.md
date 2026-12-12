# Round 2 — physics query batching (agent 06)

## Status

**Isolated and verified locally; not integrated into gameplay.** The new API lives in
`sl_physics::query_batch` and is deliberately not called from `sl-game`, `slrusted` or any other
production path. Rapier's mode, fixed step and the network protocol are unchanged.

> A later audit tightened this API: `map_indexed`, `BatchStamp { world_id, revision }`,
> `QueryOwner` generations and stamped commit are documented in
> [06-physics-queries-audit.md](06-physics-queries-audit.md). The tables below describe the first
> implementation and are kept as history; use the audit for integration.

- Branch: `arch/round2-06-physics-queries`
- Base SHA: `8543b9b3852277b30321ed0a0b20803c8413e80c`
- Implementation SHA: `7a21d738e7ec7633eee2228dacbc683c21964734`
- Official game client: **not launched**; this is a server-side structural and equivalence change.

## Goal and boundaries

Prepare many read-only `Physics.*`-style queries so an integration layer can execute them on an
external executor while keeping one authoritative world:

- no copied scene per thread and no second hitbox/map world;
- no `Mutex<Session>`, no global mutable query state and no query-owned permanent worker pool;
- immutable prepared inputs, one shared read-only view, results applied in a stable order;
- unchanged simulation frequency, Rapier configuration, wire protocol and production call sites.

## Changes

### `crates/sl-physics/src/query_batch.rs` (new)

A self-contained batching layer with the following public surface:

| Item | Purpose |
|---|---|
| `Query` | Immutable query description: `Ray`, `RayAll`, `Line`, `SphereCast`, `SphereCastAll`, `CapsuleCast`, `CapsuleOverlap`, `SphereCheck`, `SphereOverlap`. |
| `QueryResult` | `Hit`, `Hits`, `Flag` or `Overlaps`, kept in the input slot. |
| `QueryView<'a>` | `&'a PhysicsWorld` plus the geometry revision captured at construction (`epoch()`). |
| `QueryExecutor` | Injected callback `map(count, work)`; it must return one result per index, in order. `is_parallel()` selects the parallel path. |
| `SequentialExecutor` | Owner-thread fallback. No threads and no queues. |
| `BatchConfig` | `parallel_at` and `max_queries`; defaults are `16` and `8_192`. |
| `QueryBatch` | `run`, `run_sequential`, `run_indexed` and `run_indexed_sequential`. All return results in input order. |
| `IndexedQuery` / `IndexedResult` | Attaches an opaque `owner: u32` tag. The tag is never used during evaluation; it only lets the caller apply results deterministically. |
| `QueryFootprint` / `QueryResources` | Conservative declaration: every current query reads the static BVH, moving bodies, animated panels and hitbox world, and writes nothing. |
| `QueryBatchError` | `InvalidQuery { index }` or `TooManyQueries { len, cap }`. |
| `prepare_movement_queries` | Ground sphere cast and capsule sweep per player. |
| `prepare_overlap_queries` | Sphere overlap per player. |
| `prepare_hit_detection_queries` | Hitscan ray per player, in the caller's coordinate space. |
| `prepare_line_of_sight_queries` | Tagged linecast per observer/target pair. |

`QueryView` does not copy the scene. Its `&PhysicsWorld` borrow is what forbids moving doors,
chambers or hitboxes while tasks run; the epoch is an additional frame-identity check for callers.
There is no `&mut PhysicsWorld` available to a worker.

### `crates/sl-physics/src/lib.rs`

Added `PhysicsWorld::revision()` and a `u64` revision increment in every geometry mutator:
mesh/body creation and removal, body poses, group enable/trigger changes, body and group panel
registration, panel progress and access through `dynamics_mut()`. The counter uses wrapping
addition and only wraps after 2^64 mutations. `query_batch` is exported as a module; no existing
query implementation was replaced.

## Scheduling and validation rules

- Batches below `DEFAULT_PARALLEL_THRESHOLD = 16` stay on the calling thread even when the
  injected executor claims to be parallel.
- Batches above `MAX_BATCH_QUERIES = 8_192` are rejected before dispatch.
- Every query is validated before execution: finite vectors/scalars, non-negative radius and
  distance, and `2..=MAX_CAPSULE_SAMPLES (16)` samples. A zero direction is allowed and simply
  produces no hit.
- The executor is borrowed, never owned. A parallel implementation must preserve index order even
  when tasks finish out of order; it must not expose or mutate game state.
- Capsule helpers are deterministic sphere sampling, not an exact PhysX capsule sweep. Sample
  centres are spaced at `max(0.25 m, radius)`, capped by the requested sample count; overlaps are
  sorted and deduplicated by instance index. Defaults match the existing movement code's two end
  spheres plus one middle sample.

The only test executor uses `std::thread::scope` and per-slot `Mutex<Option<T>>` values. It is a
test-only adapter, not a persistent pool, and the mutex protects result slots rather than game
state.

## Sequential vs batched comparison

The comparison is **semantic and ordering equivalence**, not a wall-clock benchmark. No
performance claim is made: throughput and tick-cost measurement require an integration harness
with the real executor and real facility data.

| Test | Coverage |
|---|---|
| `threshold_keeps_small_batches_on_the_owner_thread` | 15 queries stay sequential; 16 go parallel only with a parallel executor; over-cap batches never go parallel. |
| `invalid_queries_are_rejected_before_execution` | NaN origin and an over-cap batch fail before any work is dispatched. |
| `batches_match_sequential_for_20_64_100_players` | A 240-box fixture with a query-only hitbox sphere; 5 queries/player (100, 320 and 500 queries), three test threads, exact result and owner-order equality. |
| `corners_overlaps_and_hitboxes_keep_their_order` | Adds `RayAll`, `SphereCastAll` and `CapsuleOverlap` at corners and verifies a separate hitbox layer returns the expected instance and owner. |
| `revisions_track_moving_platforms_and_animated_doors` | Moving body, sliding door progress, trigger/disable toggles, closing and removal change both the epoch and the observed rays. |
| `rotating_panel_sweep_stays_consistent_between_sequential_and_batched_reads` | Twenty rays cross the parallel threshold at panel progress 0.0, 0.25, 0.5, 0.75 and 1.0; closed/open ray results stay correct. |

Verification commands (separate target directory, two build jobs):

```sh
CARGO_TARGET_DIR=target-agent06 CARGO_BUILD_JOBS=2 cargo fmt --all
CARGO_TARGET_DIR=target-agent06 CARGO_BUILD_JOBS=2 cargo clippy --workspace --all-targets -- -D warnings
CARGO_TARGET_DIR=target-agent06 CARGO_BUILD_JOBS=2 cargo test -p sl-physics --lib
CARGO_TARGET_DIR=target-agent06 CARGO_BUILD_JOBS=2 cargo test --workspace
```

Results on this checkout: `cargo fmt` clean; clippy clean with `-D warnings`; `sl-physics`
library 50 passed / 0 failed; full workspace passed with no failures.

## Integration guidance (deferred)

A future integrator should, in one frame:

1. advance doors, chambers and hitbox poses as today;
2. create one `QueryView`, record `epoch()`, and prepare immutable `IndexedQuery` values;
3. pass the slice to an existing bounded executor through `QueryBatch`;
4. verify the world revision still equals the epoch if the application path can mutate geometry;
5. apply `IndexedResult` values in returned order, after the batch finishes.

Likely first consumers are `crates/sl-game/src/session/movement.rs`, `session/hitreg.rs`,
`vision.rs`, `hitboxes.rs` and the SCP vision/LOS helpers. For role hitboxes, the caller must keep
transforming rays into the target model's space before preparing them, as `Hitboxes::raycast`
already does; the batch API does not move hitbox geometry into the movement world.

## Limitations / not yet

- No production call site uses this API; there is no runtime switching between old and batched
  query paths.
- No wall-clock comparison, tick-budget test, real facility benchmark or client acceptance.
- Capsule sweep/overlap remains sampled rather than exact; sample-count tuning needs gameplay QA.
- `QueryFootprint` is conservative: it declares all world readers for every query, so it is not yet
  a fine-grained dependency graph.
- The injected executor is responsible for bounded queues, cancellation and shutdown. This module
  creates no worker pool and owns no tasks.
