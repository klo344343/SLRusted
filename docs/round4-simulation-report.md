# Round 4 — parallel physics and simulation

Baseline commit `572d7bb1f0ab8d1851190f61cbe0ec9d6c4694cf` (branch
`optimization/round4-simulation`). Worktree `D:/SLRusted-night/round4-simulation`.
Target dir `D:/SLRusted-night/round4-target-simulation`, `CARGO_BUILD_JOBS=2`, release.
Host: i5-11400F (6C/12T), Windows 11, Rust 1.99.1. Other agents were building on the same
host during part of the session; the numbers below are medians over repeated process
invocations of one interleaved run per configuration. Treat them as comparable within this
report, not as production capacity.

Sequential execution and separate pickup colliders remain the defaults. Nothing in this round
changes the simulation rate, trajectories, contact settings, damage, timing or protocol. The
parallel path is still opt-in (`runtime.rapier_workers >= 2` **and** the `rapier-parallel`
Cargo feature); the sequential fallback is always available and is what the default build runs.

## 1. What was asked, what was done

| Task | Outcome |
|---|---|
| 1. Parallel Rapier execution | Measured on four item populations and two grenade layouts. Parallel wins 1.6–3.4× on distributed/clustered loads and is neutral on a pathological coincident pile. |
| 2. Island distribution / independent work | Investigated. Rapier 0.36 keeps **one** awake solve island and colours constraints inside it; the host cannot partition further. Evidence in §4.5. |
| 3. Overhead at few bodies | Measured: at 16 awake bodies parallel is 18 % *slower*; at 32 it breaks even; at 8 it is noise. The policy now keeps scenes below 48 awake bodies on the sequential backend (was 64). |
| 4. Safe adaptive selection | `PhysicsPolicy` gains an immediate first decision for a heavy scene (no 250 ms sequential window) and measured break-even thresholds with hysteresis plus the existing regression guard. |
| 5. Parallel preparation of grenades / SCP-018 | Investigated and **rejected**: the projectile path is ordered, mutating and clock-driven; SCP-018 is not a Rapier body at all. Evidence in §6.5. |
| 6. Parallel independent spatial queries | Already covered by `query_batch` phases (LOS, hitbox, clearance, explosion occlusion). No new measurable win found in the physics-owned queries; see §6.6. |
| 7. Authoritative application stays sequential | Untouched. All changes are inside `sl-physics` plus a benchmark; the game thread still owns every commit. |
| 8. Memory release after mass destruction | Verified over 4- and 8-wave spawn/despawn cycles: live bytes and RSS return to a flat plateau, the contact graph is released, no growth per wave. §5. |

## 2. Instrumentation added (diagnostics only)

All three are read-only additions to `sl-physics`; none runs in the default hot path.

- `Dynamics::advance_phases() -> AdvancePhases { prescan, step, postscan }` — where an
  `advance` update spends its wall time outside Rapier's stage counters. Compiled only with
  `physics-profiler`; zero otherwise.
- `StepProfile::final_broad_phase` — the end-of-step AABB refresh for moved colliders, split
  out of `collision` so a large awake population can be attributed.
- `Dynamics::awake_island_shape() -> (islands, largest)` — persistent island count and the
  size of the largest one, for the island investigation. Never call per tick.

`crates/sl-game/examples/physics_bench/round4.rs` is a new isolated A/B harness
(`physics_bench round4 ...`): it spawns `n` bodies in a `grid`, `cluster` or `dense` layout,
steps them at the fixed rate, reports per-step p50/p95/p99/max, the mean Rapier stage split,
the advance split, the awake island shape, a state fingerprint, live bytes and RSS before,
after and after removal, and can repeat spawn/measure/remove waves.

```sh
cargo build --release -p sl-game --example physics_bench \
  --features profiling,physics-profiler,sl-physics/rapier-parallel
physics_bench round4 --n 1000 --layout grid --steps 120 --settle 5 --kick 10 \
  --physics-mode seq|par:4|par:6
physics_bench round4 --n 500 --layout cluster --asset he --steps 40 --physics-mode par:6
physics_bench round4 --n 200 --layout grid --steps 30 --waves 8 --physics-mode seq
```

Method: each configuration is one process (fresh map import), spawn, 5 settle steps, then the
measured window. Every 10 measured steps all bodies get a 1.5 m/s upward impulse, so roughly
100 % of the population stays awake — without it, resting bodies sleep and the step costs tens
of microseconds, which hides the workload this round is about. The impulse is identical for
both backends. The state fingerprint (FNV-1a over position, rotation, linear and angular
velocity and the sleep bit of every spawned body) is compared between them. "he" is the
extracted HE projectile (three colliders, the pathological case); "pickup" is an ordinary item
prototype (one collider per body).

## 3. Sequential vs parallel, distributed items

Grid layout, 1 m spacing on extracted floor spots, 120 measured steps, median of 3 runs,
times in microseconds per step.

| N | mode | mean | p50 | p95 | p99 | max | collision | broad | final broad | narrow | solver | islands | update |
|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 100 | seq | 748.8 | 656.2 | 1282.0 | 1762.4 | 2133.4 | 363.6 | 36.3 | 33.5 | 293.6 | 85.4 | 11.0 | 16.3 |
| 100 | par:4 | 482.6 | 446.2 | 865.1 | 1094.0 | 1116.7 | 234.6 | 39.8 | 34.4 | 160.1 | 79.2 | 11.7 | 18.7 |
| 100 | par:6 | 469.2 | 443.8 | 794.9 | 946.3 | 989.2 | 230.1 | 43.9 | 35.1 | 152.8 | 77.8 | 11.3 | 18.3 |
| 500 | seq | 2989.9 | 2464.4 | 5934.9 | 6988.0 | 7523.4 | 1351.3 | 278.3 | 87.3 | 987.2 | 320.7 | 49.7 | 100.5 |
| 500 | par:4 | 1174.9 | 1024.2 | 1915.6 | 3237.0 | 3674.7 | 580.0 | 136.5 | 76.7 | 366.5 | 190.3 | 31.7 | 76.1 |
| 500 | par:6 | 1156.9 | 1034.8 | 1862.6 | 3161.7 | 3984.8 | 571.1 | 158.8 | 79.0 | 331.2 | 196.2 | 35.3 | 84.4 |
| 1000 | seq | 4508.0 | 4126.0 | 6779.7 | 8499.1 | 9046.8 | 1817.6 | 383.0 | 196.1 | 1214.4 | 463.1 | 67.0 | 183.0 |
| 1000 | par:4 | 1931.8 | 1759.9 | 2978.3 | 4293.7 | 4619.0 | 921.8 | 253.0 | 179.4 | 489.1 | 302.5 | 66.5 | 104.2 |
| 1000 | par:6 | 1905.0 | 1736.9 | 2868.2 | 3764.4 | 4509.2 | 922.9 | 276.2 | 183.2 | 463.1 | 314.8 | 73.2 | 119.0 |
| 1600 | seq | 6179.0 | 5923.0 | 8994.2 | 11634.1 | 12247.1 | 2286.2 | 501.8 | 301.8 | 1487.6 | 642.0 | 98.6 | 277.0 |
| 1600 | par:4 | 2850.7 | 2579.5 | 4533.7 | 5494.2 | 6044.3 | 1319.0 | 377.3 | 299.5 | 641.8 | 422.2 | 95.5 | 177.6 |
| 1600 | par:6 | 2449.5 | 2239.6 | 4075.3 | 5077.0 | 5137.4 | 1191.2 | 373.8 | 300.0 | 523.1 | 389.7 | 95.6 | 144.5 |

Speedups (mean / p95 / p99), par:6 vs seq:

| N | mean | p95 | p99 |
|---:|---:|---:|---:|
| 100 | 1.60× | 1.61× | 1.86× |
| 500 | 2.59× | 3.19× | 2.21× |
| 1000 | 2.37× | 2.36× | 2.26× |
| 1600 | 2.52× | 2.21× | 2.29× |

The narrow phase is where the win is concentrated (1488 → 523 µs at 1600 — the pair work is
dispatched across workers). The solver gains less (642 → 390 µs): with one awake island the
staged solver splits coloured constraint batches (`CHUNK_BATCH = 8`), so only part of its work
is parallel. Broad phase, island bookkeeping and the final AABB refresh hardly scale: they are
bounded by the number of moved colliders, not by contacts. par:6 is never worse than par:4 and
is 14 % better at 1600, so the useful worker range on a 12-thread host is 4–6.

The same configuration on the **default (non-`rapier-parallel`) build**, three runs each:
100 bodies 668 / 695 / 1511 µs mean (median 695), 1000 bodies 5131 / 4354 / 4222 (median
4354), 1600 bodies 6080 / 6181 / 6252 (median 6181). The parallel build's `seq` mode is
therefore within 0–8 % of the production sequential build (a one-worker Rayon pool adds no
measurable per-step cost), which is why the `seq` column above can be compared with `par:N`
directly.

## 4. Small populations, clusters, dense piles, islands

### 4.1 Break-even (grid, 120 steps, median of 2)

| N | seq mean | par:4 mean | parallel effect |
|---:|---:|---:|---|
| 8 | 104.7 | 102.1 | noise |
| 16 | 121.5 | 143.0 | **18 % slower** |
| 32 | 233.1 | 217.5 | 7 % faster |
| 48 | 325.4 | 305.1 | 6 % faster |
| 64 | 462.9 | 348.0 | 25 % faster |

The break-even is ~24–32 awake bodies. Below it the pool dispatch and worker wake-up cost more
than the saved narrow-phase work; at 8 the difference is inside run-to-run noise. This is the
measured basis for keeping the automatic entry threshold at 48 awake bodies (above the tie
with margin) and the exit threshold at 28.

### 4.2 Clustered grenades (8 clumps, HE projectile, 40 steps)

| N | seq mean | par:4 | par:6 | par:6 speedup |
|---:|---:|---:|---:|---:|
| 300 | 1466.2 | 899.9 | 774.3 | 1.89× |
| 500 | 4443.3 | 1368.8 | 1309.2 | 3.39× |
| 1000 | 8449.0 | 3779.2 | 3795.8 | 2.23× |

Narrow phase 4001 → 1452 µs at 1000 clustered grenades.

### 4.3 Dense coincident pile (every body at one point, HE, 3 steps)

| N | seq mean | par:4 mean | seq p50 | par p50 |
|---:|---:|---:|---:|---:|
| 100 | 82.5 ms | 67.2 ms | 78.7 ms | 71.7 ms |
| 300 | 934.4 ms | 927.4 ms | 1036.7 ms | 1000.3 ms |
| 500 | 3.485 s | 3.121 s | 4.336 s | 4.034 s |

Single first step of the 500 pile (measured separately, `--steps 1 --settle 0`): sequential
26.8 / 27.0 s, par:4 26.0 / 26.6 s. This reproduces Round 3's conclusion — in the pathological
pile, `C(3N,2)` narrow-phase pairs dominate and parallel execution does not help (±3 %). It
does **not** reproduce Round 3's 2× *regression* for par:4 (40.4 s vs 21.7 s); on this host
the backends are equal within noise. The policy's measured-regression guard
(`parallel_slowdown_percent = 15 %`, 5 s backoff) stays in place regardless, because a build
or driver difference can change that balance.

### 4.4 Advance split (1600 grid, 60 steps)

| backend | step mean | prescan | Rapier step | postscan |
|---|---:|---:|---:|---:|
| seq | 6153.5 | 5.0 | 6107.9 | 39.7 |
| par:6 | 2695.1 | 4.2 | 2659.4 | 30.6 |

The game bridge inside `advance` (awake scan, kinetic chamber update, motion extraction) is
~45 µs of a 6 ms step: there is no meaningful host-side overhead to remove. Of the 6.1 ms
inside `step`, the stage counters attribute 3.2 ms; the rest is Rapier bookkeeping the counters
do not expose (kinematic velocity interpolation, awake-island maintenance, staged constraint
bookkeeping). That remainder is engine-internal and is not a candidate this round.

### 4.5 Island shape

| scene | persistent islands | largest |
|---|---:|---:|
| 1600 grid, awake | 1600 | 1 |
| 300 dense pile | 1 | 300 |

Rapier 0.36 merges every awake body into **one** awake solve island
(`IslandManager::awake_island`), regardless of how many contact-graph components exist; the
staged solver then colours and chunks constraints inside that island (`CHUNK_BATCH = 8`,
dispatched across `rayon::current_num_threads()`). There is no host API to give Rapier more
independent islands, so "island distribution" cannot be improved from `sl-physics`. What the
host *can* do is choose the sequential backend when the work is too small to colour — that is
what the policy change does.

## 5. Memory after mass destruction

Cluster of 500 HE projectiles, 4 spawn/measure/remove waves per process (`--waves 4`):

| wave | Rust live after removal | RSS after removal |
|---:|---:|---:|
| 0 | 142.9 MiB | 157.6 MiB |
| 1 | 142.9 MiB | 158.1 MiB |
| 2 | 143.0 MiB | 158.6 MiB |
| 3 | 143.0 MiB | 159.0 MiB |

Eight waves of 200 items plateau exactly: live 140.2 MiB from wave 1 on, RSS 152.7 MiB with
+0.0 MiB from wave 3 to wave 8. After removal the census drops from 3003 tracked pairs to 0 and
the release advance (the zero-duration Rapier step plus arena replacement from Round 3) costs
17–22 ms for a dense 100-body wave. No per-wave growth was observed in either backend; the
4–5 MiB retained above the pre-spawn baseline is the fixed prototype/geometry set plus retained
hash-map capacity, not per-wave growth.

## 6. Accepted and rejected candidates

### Accepted

1. **Break-even-aware automatic backend** (`dynamics/adaptive.rs`).
   `PhysicsPolicyConfig::default()` now enters the heavy regime at 48 awake bodies and leaves
   it at 28 (was 64/32), documented against §4.1; `heavy_cost` stays at 200 µs, which the same
   table places at ~30 bodies. The hysteresis keeps a scene at the boundary from flapping.
2. **Immediate first decision for a heavy scene.** A scene's first snapshot with 48+ awake
   bodies (or ≥200 µs) no longer waits out the 250 ms decision window before switching to the
   parallel backend; it still records real per-backend costs afterwards, so the regression
   guard and the cooldown are unaffected. This removes ~12 sequential heavy steps per scene
   start (≈40 ms at 1600 bodies).
3. **Diagnostics** in §2 (advance split, final broad phase, island shape) and the isolated A/B
   harness. They are compile-time gated or explicitly non-per-tick and change no behaviour.
4. **Test coverage**: a 16-body scene with a parallel executor must stay sequential and record
   zero parallel steps; the first-heavy decision skips the window exactly once; the advance
   split is recorded and bounded by the step time. All Rust tests in `sl-physics` pass with and
   without `rapier-parallel`.

### Rejected (with evidence)

1. **Compound collider for composite pickups.** Unchanged: still opt-in
   (`SLRUSTED_COMPOUND_PICKUPS=1`), off by default. Round 3 measured a 4.4–4.8× first-step win
   on dense HE piles but 6.6 cm of sliding drift over 4.8 s. Nothing in this round removes that
   drift, so the owner/QA decision is still required.
2. **Splitting the solver by island.** Not expressible: Rapier merges awake bodies into one
   awake island (§4.5). A custom splitter would mean replacing Rapier's island manager and
   solver, which is out of scope and would change contact ordering.
3. **Lowering the parallel threshold below 32 bodies.** Measured 18 % slower at 16 (§4.1).
4. **Parallel narrow phase as a fix for the pathological pile.** Equal to sequential within
   noise at 100–500 coincident HE (§4.3). The fix for that case is fewer pairs (compound
   colliders), not more threads.
5. **Parallel preparation of grenade / SCP-018 physics.** SCP-018 is a custom `Prediction`
   simulation, not a Rapier body, and `Grenades::update` interleaves read-only sphere casts
   with ordered world mutation, RPC emission and per-projectile catch-up clocks; batching the
   casts would have to reproduce the exact per-substep ordering, and Round 3's measurement is
   that the projectile stage is dominated by the exact `ray_capsule` flyby test, not by Rapier
   queries. No measurable physics-side win was available to justify the ordering risk, so this
   stays unimplemented. The conservative AABB prefilter, the exact `ray_capsule` and the
   collect-then-apply order are untouched.
6. **New parallel query phase for projectiles.** The existing `query_batch` phases already run
   the independent gameplay queries (LOS, hitbox, clearance, explosion occlusion); players are
   not in the query world for the capsule test, so it cannot be expressed as a `Query`. No new
   phase was added.
7. **Tuning Rapier's contact settings or solver iteration counts.** Changes contact behaviour
   and therefore gameplay; forbidden by the round's constraints.

## 7. Determinism and equivalence

- For every A/B pair in §3–§4 the full-body state fingerprint is **identical** between
  sequential, par:4 and par:6 (e.g. 1600 grid `bb725c802e7e5e99`, 1000 cluster
  `3ca617350111192d`, 300 dense `4bfe00ebddc456b5`). This is a final-state hash, not a per-step
  diff; the existing `pool_size_does_not_change_bit_patterns` test does compare every
  intermediate step bit-for-bit for a mixed pile and still passes.
- `sl-physics` tests: 95 pass without `rapier-parallel`, 102 with it (including the parallel
  pool, adaptive fallback, compound and cleanup suites).
- No gameplay, protocol, timing or trajectory code was changed; the only behavioural change is
  *which backend runs the same step*, and only when the operator opts into parallel workers.

## 8. Integration instructions

1. Files touched: `crates/sl-physics/src/dynamics.rs`,
   `crates/sl-physics/src/dynamics/adaptive.rs`, `crates/sl-game/examples/physics_bench.rs`
   (new `round4` subcommand and its module `crates/sl-game/examples/physics_bench/round4.rs`).
   No shared interface, `Session`, network, inventory or motor code changed.
2. API deltas (all additive except the policy defaults): `StepProfile` gained
   `final_broad_phase`; new `AdvancePhases`, `Dynamics::advance_phases()`,
   `Dynamics::awake_island_shape()`; `PhysicsPolicyConfig` defaults changed (48/28 awake,
   everything else identical). If any out-of-tree code builds a `StepProfile` literal, it must
   add the field.
3. To use the parallel backend the server must be built with `-p slrusted --features
   rapier-parallel` and configured with `runtime.rapier_workers = 4..6` (it reserves
   `workers + 1` cores). With the default `0` the process runs the sequential backend and the
   adaptive policy is not even instantiated.
4. With parallel enabled, expect: sequential below ~48 awake bodies, parallel above, back to
   sequential under CCD, moving kinematic bodies or moving chambers, and when the sustained
   parallel cost exceeds the owner-supplied CPU budget or the measured sequential cost.
   `Dynamics::physics_decision()` / `physics_costs()` expose the last decision for diagnostics.
5. Do not enable `SLRUSTED_COMPOUND_PICKUPS` by default.
6. Verify with `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D
   warnings`, `cargo test --workspace`, and one `physics_bench round4` A/B per layout on the
   target host before accepting numbers.

## 9. Risks and open items

- Official-client acceptance was not performed; no client is part of this round.
- Measurements were taken while other agents built on the same host; one 100-body default run
  spiked 2.2×, which the medians absorb but which shows how sensitive sub-millisecond windows
  are. Re-measure on an idle host before quoting absolute numbers.
- The regression guard needs four samples per backend before it can disqualify parallel; a
  scene that goes parallel once on a pathological load pays that one step. Measured cost of
  that step is a tie, not a regression (§4.3).
- Adaptive behaviour is only active with `rapier_workers >= 2`; the default server path is
  unchanged sequential code.
- `guard_shoots_class_d` remains the known random-sensitive test; it is unrelated to this work.
- Round 3's inventory serial-state, network backpressure and teleport acceptance remain open
  and are untouched here.
