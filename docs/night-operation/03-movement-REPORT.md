# Night operation 03 — movement, hitbox and query-batch optimization

## Scope and baseline

- Baseline: `103520a5b217072f5c304801994ccc02b63dd9d6` (`103520a`).
- Branch: `night/03-movement-hitbox`.
- Goal: reduce repeated work in the integrated motor vertical step, hitbox preparation and
  independent physical queries without changing authoritative ordering, exact inputs, or the
  shared-pool/backend contracts.

Only three source files are changed:

- `crates/sl-game/src/session/movement.rs`
- `crates/sl-game/src/session/hitreg.rs`
- `crates/sl-physics/src/query_batch.rs`

No game assets, extracted data, decompiled code, credentials, or cached keys are touched.

## Implemented changes

### 1. Motor step offset is computed once per frame

`Session::solve_motor` now calls `capsule.step_offset(rise, jump_speed)` once and reuses the value
for both the horizontal sweep and `Vertical::step`. The inputs are unchanged: the same `rise`,
`jump_speed`, capsule, body, gravity and `dt` are passed as before. This removes the possibility
of the two passes disagreeing after a future refactor and avoids one repeated offset calculation
on every motor solve.

### 2. Hitbox poses are prepared once per shot and refreshed only when invalidated

`Session::fire` now builds a `TargetPoseCache` before the ray loop. It stores one owned pose per
target, preserving the existing target order. `ray_capsule` filtering, model lookup, scale, yaw,
wall distance and ray direction still use the same values and the same order as before.

After `deal_damage`, only the victim whose role may have changed on death is refreshed. The new
role is read from `self.roles`, falling back to the role captured in the target list when no role
entry exists; other prepared poses remain valid for the remaining pellets or rays. Owned matrices
keep the `LocomotionPoses` borrow out of the mutable `deal_damage` call.

The `Disruptor` single-shot early return still happens before pose-cache preparation, so its
SCP-specific path is unchanged.

### 3. Parallel hitbox preparation sends only eligible inputs

The full `self.order` list is preserved for commits, including inactive players that still need
`None` cached. Only active `MotionInput` values are sent to `GameplayPreparation::classify_hitboxes`.
The `ordinal` field is retained and the reorder sort is restored before results are matched back to
the full list, so an executor that finishes chunks out of order cannot break commit order. The
public `GameplayPreparation` contract and `GameplayPreparation::default` path are unchanged.

### 4. Indexed query batches evaluate tagged queries directly

`QueryBatch::run_indexed` and `run_indexed_sequential` no longer allocate a temporary
`Vec<Query>`. They call a shared generic `execute_impl` that validates `IndexedQuery` values,
evaluates the tagged query directly, preserves owner tags, keeps panic reporting indexed by the
original position, and keeps the batch stamp and ordered results. `run` and `run_sequential` use
the same shared execution path for plain queries. The public `QueryBatch`, `IndexedQuery`,
`IndexedResult`, `QueryExecutor` and shared-pool contracts are unchanged.

## Invariants preserved

- Owner-thread commit order is unchanged; `HitboxMotionJob.ordinal` guards executor reordering.
- Role changes, death/reroll pose invalidation, stairs/elevator motor inputs, and invalidation
  timings are unchanged.
- Validation still rejects malformed queries before dispatch and returns
  `QueryBatchError::InvalidQuery { index }` with the original index.
- Panicking queries still become `QueryBatchError::QueryPanic { index }` and cannot shorten the
  result set.
- Worker jobs still receive a copied `QueryView` rather than capturing the executor type.
- No SCP-specific mechanic was changed. The `Disruptor` early return precedes the new cache work.
- No changes were made to `crates/slrusted/src/tick_runtime.rs`, `crates/sl-game/src/session.rs`,
  `crates/sl-game/src/motor.rs`, `README.md` or `PLAN.md`.

## Tests added

- `target_pose_cache_refreshes_invalidated_slot` — verifies cache miss, store, invalidation,
  refresh for one slot, isolation of other slots, and rejection of out-of-range indices.
- `indexed_invalid_query_is_rejected_before_execution` — uses a panicking executor to prove that
  an invalid indexed query is rejected before any job is dispatched, for both parallel and
  sequential indexed paths.

## Verification

All commands were run through `tools/run-locked.ps1` with `D:/SLRusted-night/shared-target` and
`BuildJobs=2`.

- `cargo fmt --all -- --check`: passed.
- `cargo clippy --workspace --all-targets -- -D warnings`: passed with no warnings.
- `cargo test --workspace --no-fail-fast`: passed; 0 failed.

Targeted skip evidence:

- `session::hitreg::tests::hitscan_uses_locomotion_poses_and_resets_on_teleport` printed
  `skipped: need extracted player data and SLORACLE_HITBOXES capture` and returned ok. The missing
  capture is `data/oracle-hitboxes/hitbox_poses.json`; no data was generated or committed.

A transient `missing fields pry_anim_duration and pry_block_mask` error appeared once during
verification from a stale shared-target artifact produced by another worktree. Refreshing mtimes
under `crates/sl-proto/src` with no content changes resolved it; the final checks above passed.

No official game client was launched. No public server was started. No process was killed. No
independent timed benchmark was run, and no unmeasured acceleration claim is made.

## Risks and integration dependencies

- The pose cache assumes `deal_damage` is the only operation between pellets that can invalidate a
  victim pose; the existing code path is unchanged in that respect. The victim-only refresh covers
  the death/reroll case.
- Executor reordering is now guarded by re-sorting eligible jobs by `ordinal`; any future executor
  change must continue to populate `ordinal` semantics through `classify_hitboxes`.
- Data-dependent hitbox validation remains skipped until the oracle capture is available. This
  optimization preserves the existing pose inputs, but full capture-backed equivalence is not
  claimed here.
- No external integration changes are required for the current `GameplayPreparation` and
  `QueryExecutor` implementations. The optimization is internal to the three files listed above.

## Proposed shared-document updates (not applied)

These are proposals only; shared `README.md`, `PLAN.md` and `STATUS` were not modified.

- README, “What works”: note that motor step-offset reuse, per-shot hitbox pose caching, and
  direct indexed query evaluation are implemented without changing authoritative ordering.
- README, console commands: no new command.
- PLAN, phase 03: mark the movement/hitbox/query optimization as implemented in code; keep
  client-side and oracle-capture validation as remaining integration work.
