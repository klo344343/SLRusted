# Round 2 — physics query batching audit (agent 06)

## Final status

**READY_FOR_INTEGRATION — as an isolated, stamped query contract only.** The batching layer has no
production call sites, no worker pool of its own and no effect on Rapier's step, hitboxes, the
network protocol or SCP-018 dynamics. Integrators may adopt the `prepare → execute → validate →
commit` contract below; enabling it in gameplay and accepting it in the official client remain
separate changes.

This status is conditional on three restrictions:

1. Apply results only through `Batch::commit` / `Batch::commit_indexed`; never through
   `Batch::results()` directly.
2. Treat `Query::CapsuleCast` / `CapsuleOverlap` as deterministic **sampled approximations**, not as
   exact PhysX sweeps. Do not replace hit detection or movement collision with them until the
   Physics Parity Round confirms the algorithm.
3. Use a concrete generic executor (or an enum wrapper), not `dyn QueryExecutor`: `map_indexed` is
   generic and therefore not object-safe.

- Branch: `arch/round2-06-physics-queries`
- Audit base: `8510958`; initial isolated implementation: `7a21d738e7ec7633eee2228dacbc683c21964734`
- Official game client: **not launched**; all physics claims are server-side and test-based.
- No push, merge, rebase, extractor change or `data/world` regeneration was made.

## Why the first API was not enough

The first implementation returned plain `Vec<T>` from `QueryExecutor::map(count, work)` and relied
on a caller-supplied order. That was unsafe as a contract:

- an executor could return too few results, extra results or values in the wrong slot; the caller had
  no way to tell whether a result belonged to query *i*;
- a panic or an early-returning executor could silently shorten a batch, tempting the caller to
  commit a partial movement/hit-detection pass;
- `QueryView` carried only `revision`, which is not an identity: a clone, a new facility or a round
  restart can have the same revision with completely different colliders;
- `PhysicsWorld.layers` was public and mutable, so `collision_matrix` could be edited without
  bumping the revision;
- `owner: u32` had no generation, so a result prepared for player id 42 could be applied to a new
  player that reused id 42 after a death/rejoin;
- `1 << layer` panicked or shifted incorrectly for layer indices outside Unity's 32-bit mask.

Equality of sequential and batched results is a useful regression check, **not** proof of physical
correctness. The audit therefore adds independent checks of result coverage, world identity,
generation, mutation coverage and concrete edge-case semantics.

## Fixes made in this audit

### `crates/sl-physics/src/query_batch.rs`

| Before | After |
|---|---|
| `map(count, work) -> Vec<T>` | `map_indexed(count, work) -> Vec<(usize, T)>`; jobs report their own index |
| caller trusted result order | `install_indexed` requires exactly one result for every index `0..count`; missing, duplicate, out-of-range and extra results are named errors |
| panics could shorten a batch | each query runs under `catch_unwind`; an executor panic is caught separately; either rejects the whole batch |
| `Vec<QueryResult>` | `Batch<Vec<QueryResult>>` with `BatchStamp { world_id, revision }` |
| `epoch: u64` | `QueryView::stamp()` captures both `world_id` and `revision`; `epoch()` remains for logging |
| plain results applied ad hoc | `commit` checks the stamp against the authoritative world; `commit_indexed` also checks every owner generation before applying anything |
| `IndexedQuery { owner: u32 }` | `QueryOwner { id, generation }` with `new`, `from_id` (generation 0, documented as unsafe against reuse) and `is_current` |
| only `InvalidQuery`, `TooManyQueries` | adds `QueryPanic`, `ExecutorPanic`, `WrongResultCount`, `OutOfRangeIndex`, `DuplicateResult`, `MissingResult`, `StaleBatch`, `StaleOwner` |
| Send/Sync assumed | compile-time assertions for `PhysicsWorld`, `Query`, `QueryResult`, `IndexedQuery`, `IndexedResult`, `Batch<Vec<QueryResult>>` |

A batch is now the unit of validation and application. There is no partial commit path.

### `crates/sl-physics/src/lib.rs`, `dynamics.rs`, `dynamics/geometry.rs`

- `PhysicsWorld` gained a process-wide `world_id`, `world_id()`, `batch_stamp()` and a manual
  `Clone` that assigns a fresh identity. A clone is never allowed to validate a batch prepared for
  the source world.
- `PhysicsWorld.layers` is private; callers read through `LayersView` (`Deref`, no `DerefMut`) and
  edit only through symmetric `set_layer_collision(a, b, collide)`. A real change bumps the
  revision; invalid or no-op edits do not.
- `bump_revision` replaces `wrapping_add(1)`: at `u64::MAX` the world receives a new `world_id` and
  revision `0`, so a stale batch cannot validate after the wrap.
- `Layers::mask`, `Layers::index`, `Filter::active`, Rapier interaction groups and
  `Dynamics::needs_map_collider` use `checked_shl`; unknown or out-of-range layers are ignored
  instead of shifting by `>= 32`.
- All geometry mutators route through `bump_revision`: body add/remove/mesh creation, body pose and
  scale, group enable/trigger, panel registration and progress, and conservative
  `dynamics_mut()`. The static BVH remains immutable after `from_placements`; changing static
  geometry means building another world, which gets another `world_id`.
- Mechanical read-only call-site updates to `physics.layers()` were applied in `sl-game` and its
  tests. No gameplay behaviour was changed there.

## Mutation and identity coverage

| Mutation | What invalidates a prepared batch |
|---|---|
| colliders/poses/scale (`add_body`, `remove_body`, `set_body_pose`, `set_body_transform`) | revision bump; Rapier chamber state updated in the same method |
| doors, lockers, chamber leaves (`set_group_enabled`, `set_group_trigger`, `register_*_panels`, `set_group_progress`) | revision bump only when observable state changes; moving leaves re-pose both query and Rapier colliders |
| layer collision matrix (`set_layer_collision`) | revision bump; symmetric edit; invalid layer indices rejected |
| static BVH / new facility / round restart | new `PhysicsWorld` construction or clone gives a new `world_id` |
| `dynamics_mut()` direct access | conservative revision bump even if the caller only reads |
| revision overflow | new `world_id` with revision `0` |
| hitbox role/model swap | a different private `PhysicsWorld` instance; integrators must validate against that instance, not the movement world |
| player destroy/reuse | external `generation` carried in `QueryOwner`; checked at commit |
| deletion of a prepared input or output object | whole batch rejected; no partial apply |

Doors and elevators must finish their frame mutations **before** `QueryView::new`. The view holds
an immutable borrow of the world for the whole batch, so Rust forbids moving a chamber or flipping
a door while jobs are in flight. Changing a door between prepare and commit is detected by the
stamp, not silently applied.

## Integration contract: prepare → execute → validate → commit

1. Advance doors, chambers, hitbox poses and player generations as the game does today.
2. Create one `QueryView` per world (`QueryView::new(&world)`) and prepare immutable
   `IndexedQuery` values with the current `QueryOwner` generation.
3. Pass the slice to `QueryBatch::with_config(view, &executor, config)`. `run` /
   `run_indexed` use the injected executor only at/above `parallel_at`; `run_sequential` /
   `run_indexed_sequential` are the deterministic fallback.
4. The executor returns `(index, result)` pairs in any order. The batch verifies exact coverage
   and order before returning `Batch<T>`.
5. Apply only with `batch.commit(&world, apply)` or
   `batch.commit_indexed(&world, |owner| registry.is_current(owner), apply)`. Both re-check the
   stamp; `commit_indexed` re-checks every generation. On any error, keep the previous state and
   do not apply any results.
6. Never send `world_id`, `revision` or `BatchStamp` over the network. They are local consistency
   tokens, not game state.

Configuration defaults remain `parallel_at = 16`, `max_queries = 8_192`,
`DEFAULT_CAPSULE_SAMPLES = 3`, `MAX_CAPSULE_SAMPLES = 16`. For 10,000-query benchmarks the harness
raises `max_queries` to 10,000.

## Agent hand-off contract

| Agent | Required use of this API |
|---|---|
| 01 / Runtime Monitor | Export counters and timings listed in the metrics section. Do not add a label per `world_id`; expose it as a gauge. Alert on any nonzero `stale_batch`, `stale_owner`, `query_panic`, `executor_panic` or index-violation counter. |
| 02 / Movement | Prepare `PlayerQuery` after movement-affecting geometry is synced. Use `QueryOwner::new(player_id, generation)` and `commit_indexed`. Keep the current movement path behind an A/B switch; never commit half a player pass. |
| 03 / Hit registration and vision | Transform each ray into the target model's space before preparing it, as `Hitboxes::raycast` does. Validate against the *hitbox* world's stamp; do not mix it with the movement world's stamp. Backtracking data must carry the owner generation. |
| 04 / Doors, elevators, hitbox poses | Finish mutations before the view is created. Use body-relative coordinates for chamber poses; register panel groups so query and Rapier colliders move together. A round restart or rebuilt facility must produce a new world identity. |
| 05 / Items, pickups, SCP-018 | This audit does **not** change pickup/Rapier dynamics or SCP-018. If these subsystems prepare queries, they use the same stamped commit. SCP-018's prediction/RPCs stay read-only here; see below. |
| 08 / Networking and protocol | No wire changes. RPC hashes, `RelativePosition` encoding and Mirror channels are untouched. Do not serialise stamps or owner generations. |
| 09 / Testing and QA | Run the seeded property tests and the benchmark harness on isolated hardware, then let the owner accept changes in the official client. Tests needing `data/` must skip when it is absent. |

## Regression and property tests added

Tests live in `crates/sl-physics/src/query_batch.rs` and use seeded generators, so a failure names
a reproducible seed. They check facts beyond sequential/parallel equality:

- `executor_must_return_exactly_one_result_per_input_index`: short, long, duplicate and panicking
  executors are rejected with specific errors;
- `out_of_range_and_missing_slots_are_named`, `query_error_from_a_job_aborts_the_whole_batch`:
  index-set validation and job errors reject the whole batch;
- `stale_world_stamp_and_owner_generation_reject_commit`: mutation and generation reuse reject
  commit without running `apply`;
- `clones_and_revision_overflow_change_world_identity`: clones and `u64::MAX` overflow are stale;
- `layer_collision_edits_invalidate_results_and_are_symmetric`: layer edits bump the stamp,
  unknown/out-of-range layers are refused;
- `shuffled_queries_keep_their_exact_owner_results`: twelve seeded shuffles of 16 tagged rays,
  with a reverse-order executor, keep each owner's hit;
- `property_batches_are_complete_ordered_and_stamp_checked`: 24 seeded worlds with mixed query
  types, filters, layer masks, triggers, thin walls and varying capsule samples; verifies exact
  count, input order, parallel/sequential equality and stale stamps;
- `invalid_inputs_are_rejected_without_running_jobs`: NaN/Infinity, negative distance/radius and
  invalid sample counts fail before dispatch;
- `edge_case_queries_have_explicit_results`: zero-length rays, zero-radius casts, radius below the
  old 0.05 m cut-off, unnormalised directions, 1e6-speed casts, starting inside a collider,
  `SphereCastAll` distance 0, equal-distance ordering by instance, trigger interaction and layer
  masks;
- `sampled_capsule_can_miss_a_thin_collider_between_centres`: a documented false-negative
  reproducer (capsule `[0,1,0] → [1,1,0]`, radius `0.35`, sphere collider at
  `[0.5,1,0.43]` radius `0.1`): default samples miss, denser samples hit. This is the reason the
  sampled capsule is not promoted to an exact sweep.

Existing equivalence tests for 20/64/100 players, corners, hitbox order, rotating panels and
moving platforms still pass and now commit through the stamped API.

## Benchmark harness

`crates/sl-physics/examples/query_batch_bench.rs` is compiled but was **not run** in this audit,
to avoid competing with other agents' builds. Run it manually when the machine is free:

```sh
cargo run -p sl-physics --release --example query_batch_bench
```

It emits CSV-like lines (`case,prepare_us,p50_ns,p95_ns,p99_ns`) for query counts
`1, 4, 8, 16, 32, 64, 100, 500, 1000, 10000`, both homogeneous rays and mixed workloads, with
sequential and temporary scoped executors, plus tagged workloads for `20/64/100` players.
`BENCH_REPEATS` defaults to 3. The harness uses no persistent pool and is not linked into the
server. These are harness capabilities, not measured performance claims.

## Runtime Monitor metrics for integration

| Metric | Type | Meaning |
|---|---|---|
| `sl_physics_batch_queries_total` | counter | Queries accepted into batches |
| `sl_physics_batch_execute_seconds` | histogram | Prepare/execute/commit phases as separate labels; never one opaque batch time |
| `sl_physics_batch_size` | histogram | Actual query count per batch |
| `sl_physics_batch_mode{sequential,parallel}` | counter | Threshold decisions |
| `sl_physics_batch_rejections_total{reason}` | counter | `too_many`, `invalid_query`, `query_panic`, `executor_panic`, `wrong_count`, `out_of_range`, `duplicate`, `missing` |
| `sl_physics_batch_stale_total{kind}` | counter | `batch`, `owner` — nonzero means a frame was dropped safely |
| `sl_physics_batch_index_violations_total{kind}` | counter | Executor contract violations by index error kind |
| `sl_physics_batch_capsule_samples` | histogram | Requested sample count; high values indicate workarounds for the sampling limitation |
| `sl_physics_world_id`, `sl_physics_world_revision` | gauges | Identity of the authoritative world, not labels |

A batched frame must not be considered faster until `execute + commit` is measured against the
existing path on real facility data. Dropping a stale batch is correct behaviour and must be
visible rather than hidden by a retry loop.

## SCP-018: read-only observations and remaining oracle work

No SCP-018 code, dynamics, RPC or client behaviour was changed. The following facts were read from
the current server implementation and the earlier QA report, not treated as an established cause
of any client discrepancy:

- `Scp018Physics.PrecalcTime = 0.2` and `PrecomputeNextBounce` steps at `0.1 s`
  (`PREDICTION_STEP`);
- `TrySphereCast` casts `maxDis + 0.04 m` (`CAST_MARGIN`) and offsets the recorded point back;
- `SendPhysicsModuleRpc` serialises `BounceData { double Time, RelativePosition RelPos, float
  VerticalSpeed }` through `WriteArraySegmentAndSize`; `RpcPlayBounce` sends only `velSqr`;
- `RelativePosition.Accuracy = 256` (16-bit fixed point relative to waypoints, including elevator
  chambers sampled at the physics pose);
- earlier QA measured 188 physics RPCs in 18.175 s before a prediction fix and 9 points in about
  10 s after it; this audit neither repeats nor explains that measurement.

Oracle work still open for the Physics & Simulation Parity Round: capture per-bounce `time`,
relative position, vertical speed and RPC order from the official server; compare trajectories at
the same fixed timestep and high-speed sphere-cast radii; confirm whether the client's predicted
bounce queue, interpolation and waypoint choice match. The cause of any divergence is **not**
declared established here. The client was not launched and prediction/dynamics were not rewritten.

## Verification performed

Targeted checks only, using a separate target directory and two build jobs. The full workspace was
not rebuilt in this audit; the earlier implementation report records the previous full-suite run.

- `cargo fmt --all` — clean;
- `cargo check -p sl-physics --all-targets` and
  `cargo check -p sl-physics --example query_batch_bench` — clean;
- `cargo test -p sl-physics --lib` — 61 passed, 0 failed;
- `cargo check -p sl-game --lib --tests` — clean after the read-only `layers()` call-site update;
- `cargo clippy -p sl-physics --all-targets -- -D warnings` — clean;
- `cargo clippy -p sl-game --all-targets -- -D warnings` — clean;
- `git diff --check` — no errors (only Git's LF → CRLF notices for touched files on this Windows
  checkout).

The first background `sl-game` check failed because an external process removed the temporary
target directory; it was rerun in a fresh directory and passed.

## Limitations / not yet

- No production call site uses this API; enabling it is a separate integration change.
- No measured wall-clock win: the benchmark harness is ready but was not run.
- Capsule cast/overlap remains sampled; the false-negative reproducer is deliberately retained.
- `QueryFootprint` still declares all world readers for every query rather than a fine dependency
  graph.
- `QueryExecutor` is not object-safe; integrators need a concrete generic executor or an enum.
- `QueryOwner::from_id` uses generation `0` and is only safe where id reuse is managed elsewhere.
- Official-client acceptance, including SCP-018 and high-speed movement, remains with the owner.
