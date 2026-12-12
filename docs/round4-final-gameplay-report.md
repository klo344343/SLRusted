# Round 4 final gameplay parallelism

Branch `optimization/round4-final-gameplay`, baseline `0139a9a` (the final `integration/round4`
commit this worktree was created from). Status: **VISIBILITY_OPTIMIZATION_ACCEPTED; HITREG_AND_BALLISTICS_REJECTED**.
The official game client was not launched. No extracted game data or keys were added.

## Method and workloads

The existing `runtime_session` / `session_bench` fixture was extended with two diagnostic,
opt-in workloads that do not run unless requested: `--shooters N --gun shotgun|rifle|disruptor`
arms the first N Dummy and sends real `AutosyncMessage` shoot commands through
`Session::on_autosync`, and `--scp1853 N` enables the effect on the first N Dummy through the
public test hook. Both are harness-only code.

* Baseline executable: `D:/SLRusted-night/17-baseline-vis.exe`, SHA-256
  `E89E830E433525D1DF7C47624BE050BE1773C706A55A4FE2B081BFD0E48C2A21`. It was built from
  `04f91c7` with only the visibility source changes reverted, so its fixture and command line are
  identical to the candidate.
* Candidate executable: `runtime_session.exe` with the `profiling` feature, SHA-256
  `8965FAD84336D4794E6030DEBC7CF2541647A0FFD1A7C6E3D495B8FFE147AB2E`.
* Release server: `slrusted.exe`, SHA-256
  `965088D4E17F372961F1566D8AA8CE0267193A24DBED3D32AFC019DB6DD91B8E`.
* Runtime mode `Fixed`, four workers, Rapier sequential, 120 or 255 TPS, 32/64 settle ticks and
  128 measured ticks. `SLRUSTED_BENCH_WORKERS=4`; `physics_min_queries=16` in the harness.
  One simulated observer and 0/1/20 SCP-1853 owners on 100/200 Dummy.
* Final alternating baseline/candidate series: no `cargo`, `rustc`, `link` or server process was
  running before or after each series (checked from the process table). Other operating-system
  activity and CPU frequency were not continuously isolated or sampled.

## Findings

The plain stationary 100/200-player workload is dominated by movement, not by the three target
stages. With SCP-1853 active the visibility pass becomes the dominant gameplay cost. At 20 owners
(100 Dummy, four workers, profiling collector), the pass spent 2.155 ms p50 / 5.218 ms p95 before
the change; `vision_targets` alone (the vertical `TryRaycastRoom` probes) cost 0.441 ms p50.
The per-owner line-of-sight scopes were small (up to 128 queries each): the baseline submitted
2240 scopes and 8960 tasks for 160 ticks, and the barrier/scope cost made the prepared path slower
than direct linecasts. This is the repeated small-task and barrier problem seen in earlier rounds.

The firearm stage was measured with 20 Dummy firing through the real command path: at 200 Dummy
the `weapons` scope was 97.1 µs p50 / 176.1 µs p95 (mean 104.2 µs) of a 1.94 ms p50 gameplay
tick, about 5–8%. The synthetic shots were accepted and drained magazines, but did not land in the
scene (aim/occlusion and no animation-pose capture), so this understates hit-specific work. Even
so, a prepared per-shot ray batch would need at least 16 independent rays to open the existing
small-job gate and would add one scope per shot; the possible overall saving is below one percent.

## Accepted: batched SCP-1853 visibility preparation

`Session::update_scp1853` now:

1. Builds the vision target list once, but resolves room zones that miss the room grid as one
   tagged batch of upward/downward `Query::Ray` probes (`PhysicsQueryPhase::VisionZone`).
   Positions whose grid cell already has a zone skip the probes, exactly as `zone_at` does.
2. Applies the cheap camera/range/fog filter per observer, then submits every observer's
   surviving `Query::Line` candidates as one combined batch (`VisionLine`) instead of one scope
   per observer and 128-query chunks.
3. Resolves `ArmedEnemyDanger.IsArmed` once per target per tick instead of once per
   observer-target pair.
4. Validates the physics `BatchStamp`, each query owner's generation and each observer's
   incarnation. A short, rejected, panicking or stale batch falls back to the previous direct
   `zone_at`/`linecast` calls for the affected positions. One rejected chunk never exposes partial
   results.
5. Keeps the old 16-query small-job cutoff and the existing `physics_min_queries` opt-in. With
   zero (the default) or no worker pool, the pass runs on the owner thread exactly as before.

The classification order, target order, effect application order and final `set_state` order are
unchanged. Only preparation moved to workers; the owner applies all danger updates after the
scope drains. No scheduler, pool, tick rate, threshold default or game rule was changed.

## Rejected candidates

* **Parallel per-direction/per-target hitreg ray batch.** A prepared array of (direction, target)
  rays with ordered merge would preserve nearest-hit tie-breaking, but each shot is only 1–12
  directions and the stage is 5–8% of gameplay in the synthetic firing workload. Adding a scope
  per shot would repeat the exact mistake of the earlier small-task paths. Not implemented.
* **Parallel ballistics per pellet/beam.** Same workload and ordering constraints as above;
  buckshot and the disruptor beam are already multi-ray loops with no large independent batch at
  100–200 players. No production change.
* **Movement/motor, lazy direction and the 128-player hitbox gate.** Not retried; these were
  rejected in the previous round and no new technical evidence appeared. Movement remains the
  largest gameplay cost and belongs to its own path, not this task.

## Baseline/candidate results

Game-tick values are the harness histogram mean/p95 in microseconds, median of alternating
baseline/candidate runs; histograms are coarse (microsecond buckets). Stage rows use the exact
profiling collector and are indicative only (see limitations).

| Case | Runs | Baseline mean / p95 | Candidate mean / p95 | Delta mean |
| --- | ---: | ---: | ---: | ---: |
| 120 TPS, 100 Dummy, 20 owners | 3 | 2378 / 2896 | 1885 / 2617 | −20.7% |
| 120 TPS, 200 Dummy, 20 owners | 3 | 3987 / 4916 | 3266 / 4096 | −18.1% |
| 120 TPS, 100 Dummy, 0 owners | 3 | 946 / 1448 | 965 / 1448 | +2.0% |
| 120 TPS, 200 Dummy, 0 owners | 3 × 512 ticks | 1673 / 2896 | 1684 / 2863 | +0.6% |
| 120 TPS, 100 Dummy, 1 owner | 2 | 1443 / 1967 | 1368 / 2006 | −5.2% |
| 120 TPS, 200 Dummy, 1 owner | 2 | 2640 / 3601 | 2393 / 3496 | −9.4% |
| 255 TPS, 200 Dummy, 20 owners | 4 | 3998 / 5172 | 3341 / 4096 | −16.4% |
| 255 TPS, 200 Dummy, 0 owners | 3 × 512 ticks | 1665 / 2896 | 1695 / 2896 | +1.8% |

The 255 TPS / 200 Dummy / 20-owner measured wall time was 0.514 s → 0.438 s (−14.8%); the
255 TPS control was 0.886 s → 0.902 s (+1.8%). Full gameplay-frame p95 follows the same direction
because the send tick is small; raw outputs with frame values are in
`D:/SLRusted-night/17-final-ab.txt`, `17-final-ab2.txt` and `17-control-long.txt`.

Stage profile, 100 Dummy / 20 owners / 120 TPS / four workers:

| Scope | Baseline p50 / p95 / p99 | Candidate p50 / p95 / p99 |
| --- | ---: | ---: |
| SCP-1853 visibility | 2154.9 / 5218.0 / 11342.3 µs | 929.6 / 1390.5 / 2251.5 µs |
| vision target preparation | 440.8 / 926.0 / 2173.8 µs | 274.4 / 380.1 / 555.9 µs |
| gameplay | 3936.0 / 10945.5 / 15667.9 µs | 2287.8 / 2900.0 / 3917.0 µs |

This is a 57% p50 / 73% p95 / 80% p99 reduction of the optimized visibility stage and a 42% p50 /
73% p95 reduction of gameplay in the saturated 20-owner case. The single-owner case is neutral
(one scope was already large enough; the extra zone scope offsets the gain). The control workload
is within the 5% allowance over 512-tick runs; the 128-tick control samples are too noisy to use.

## Worker activity

Same 100 Dummy / 20 owners / 120 TPS / 128-tick run:

| Counter | Baseline | Candidate |
| --- | ---: | ---: |
| Parallel batches | 2240 | 320 |
| Tasks executed | 8960 | 1280 |
| Rejected tasks | 0 | 0 |
| Fallback batches | 0 | 0 |
| Owner barrier wall | 93.4 ms | 86.5 ms |
| Scope join wall | 92.4 ms | 86.3 ms |
| Worker execution wall | 187.8 ms | 263.0 ms |
| Per-worker occupied wall | 48.8–49.6 ms | 65.0–67.8 ms |
| Visibility zone / line queries | not measured | 32,320 / 62,720 accepted, 0 rejected |

The baseline numbers are per-owner LOS scopes (`charged-player visibility`); the candidate runs
320 visibility scopes (two per tick) and uses larger tasks. Candidate worker wall is higher because
32,320 zone probes moved from the owner to workers; the total gameplay wall still falls. All values
are wall time from the pool/runtime counters, not CPU time. With `--scp1853 0` the candidate reports
0 jobs and 0 scopes, proving the control path executes no hidden worker work.

## Telemetry

Added preparation ids `16`/`17`, clocks `16`/`17` and kinds `8`/`9`, so Monitor gets `visibility
zone probes` and `visibility line of sight` timeline rows. `TickRuntimeMetrics` and the runtime
report expose cumulative prepared and accepted zone/line query counts and rejected query counts,
in addition to the existing pool submitted/executed/rejected, fallback-reason, owner-assist,
barrier and scope counters. `timeline_delivered` has nine entries. Counters are deltas of wall
observations, not CPU utilization, and queries executed below the parallel threshold are still
counted as accepted. The contract document records the addition.

## Correctness

* `batched_visibility_matches_the_direct_path`: 21 live players, 4 ticks, prepared vs direct
  `update_scp1853`; danger intensity and `danger_info` text match on every tick, and the test
  proves both zone-probe and line-of-sight queries reached the executor.
* `a_rejected_batch_falls_back_to_the_direct_path`: a rejecting executor produces the same
  intensity/text as the direct path over 3 ticks.
* Existing `tests/scp1853.rs` still passes; eight scp1853 library tests pass.
* REPLAY state/geometry/FPC-wire fingerprints matched baseline/candidate for 100/20, 200/20 and
  100/0 moving-Dummy runs (load: `92cddd1b97629b6b`/`8490bcc605c914d7`/`d976d56469189a28` at 100;
  `5bc2917cd7cf3137`/`8490bcc605c914d7`/`9508ec6e7834ef68` at 200). These fingerprints cover
  roles, positions, FPC state, geometry revision and FPC wire, but not every effect/danger field;
  the unit comparison covers the danger/effect output.
* Stale-generation handling is validated by the batch stamp/owner checks before any effect is
  applied; no partial result is used.
| Visibility zone / line queries | not measured | 32,320 / 62,720 accepted, 0 rejected |

The baseline numbers are per-owner LOS scopes (`charged-player visibility`); the candidate runs
320 visibility scopes (two per tick) and uses larger tasks. Candidate worker wall is higher because
32,320 zone probes moved from the owner to workers; the total gameplay wall still falls. All values
are wall time from the pool/runtime counters, not CPU time. With `--scp1853 0` the candidate reports
0 jobs and 0 scopes, proving the control path executes no hidden worker work.

## Telemetry

Added preparation ids `16`/`17`, clocks `16`/`17` and kinds `8`/`9`, so Monitor gets `visibility
zone probes` and `visibility line of sight` timeline rows. `TickRuntimeMetrics` and the runtime
report expose cumulative prepared and accepted zone/line query counts and rejected query counts,
in addition to the existing pool submitted/executed/rejected, fallback-reason, owner-assist,
barrier and scope counters. `timeline_delivered` has nine entries. Counters are deltas of wall
observations, not CPU utilization, and queries executed below the parallel threshold are still
counted as accepted. The contract document records the addition.

## Correctness

* `batched_visibility_matches_the_direct_path`: 21 live players, 4 ticks, prepared vs direct
  `update_scp1853`; danger intensity and `danger_info` text match on every tick, and the test
  proves both zone-probe and line-of-sight queries reached the executor.
* `a_rejected_batch_falls_back_to_the_direct_path`: a rejecting executor produces the same
  intensity/text as the direct path over 3 ticks.
* Existing `tests/scp1853.rs` still passes; eight scp1853 library tests pass.
* REPLAY state/geometry/FPC-wire fingerprints matched baseline/candidate for 100/20, 200/20 and
  100/0 moving-Dummy runs (load: `92cddd1b97629b6b`/`8490bcc605c914d7`/`d976d56469189a28` at 100;
  `5bc2917cd7cf3137`/`8490bcc605c914d7`/`9508ec6e7834ef68` at 200). These fingerprints cover
  roles, positions, FPC state, geometry revision and FPC wire, but not every effect/danger field;
  the unit comparison covers the danger/effect output.
* Stale-generation handling is validated by the batch stamp/owner checks before any effect is
  applied; no partial result is used.

## Validation and limitations

`cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, the feature
combination clippy (`profiling`, `round4-runtime-experiment`, `round4-pool-experiment`,
`rapier-parallel`), and `cargo test --workspace --jobs 2` completed successfully (207 test suites
reported ok, final log outside the repository). The release server built and the isolated
`tools/smoke/server-smoke.ps1` run passed (log, UDP readiness and graceful console quit; report at
`D:/SLRusted-night/17-smoke-report.md`). The official client was not launched.

Limitations: all measurements use simulated sessions without UDP clients, Unity, real animation
poses or the oracle hitbox capture (`data/oracle-hitboxes` is absent here). The profiling
collector exceeded its sample cap in the stage runs (`complete=false`; 63,079 baseline and 49,159
candidate samples dropped), so stage percentiles are over retained samples; the histogram A/B
series is coarse and has only 2–4 alternating repetitions. No per-process or per-thread CPU
sampling and no core isolation were available. The 20-owner SCP-1853 case is a saturation stress,
not a typical round; one owner is neutral. Hitreg was exercised through real commands but its
synthetic shots did not land, so hit-specific geometry is not proven small at 200 players; it is
only bounded by the measured 5–8% firearm stage share. 255 TPS results are experimental and have
less headroom than 120 TPS.

## Integration notes

Integrate the visibility commit after the runtime and physics changes; it uses only the existing
`TickRuntime`, `GameplayPreparation`/`LineOfSightBatch`, `QueryView`, `BatchStamp`, worker pool
and scheduler. Enable workers and a non-zero `physics_min_queries` for the parallel path; the
defaults keep the exact former owner-thread path. Network, Simulation, replication, recipient
packing and transport were not touched. The owner must still apply danger/effect state after the
scope, as before. No push, merge or Network integration was performed.

## Local commits

* `04f91c7` Add diagnostic firearm and visibility benchmark workloads
* `c46fdfc` Aim diagnostic shots and skip firearm setup without shooters
* `a32b2bb` Batch SCP-1853 visibility queries across observers
* The commit containing this report is the final documentation commit on the branch.

## Validation and limitations

`cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, the feature
combination clippy (`profiling`, `round4-runtime-experiment`, `round4-pool-experiment`,
`rapier-parallel`), and `cargo test --workspace --jobs 2` completed successfully (207 test suites
reported ok, final log outside the repository). The release server built and the isolated
`tools/smoke/server-smoke.ps1` run passed (log, UDP readiness and graceful console quit; report at
`D:/SLRusted-night/17-smoke-report.md`). The official client was not launched.

Limitations: all measurements use simulated sessions without UDP clients, Unity, real animation
poses or the oracle hitbox capture (`data/oracle-hitboxes` is absent here). The profiling
collector exceeded its sample cap in the stage runs (`complete=false`; 63,079 baseline and 49,159
candidate samples dropped), so stage percentiles are over retained samples; the histogram A/B
series is coarse and has only 2–4 alternating repetitions. No per-process or per-thread CPU
sampling and no core isolation were available. The 20-owner SCP-1853 case is a saturation stress,
not a typical round; one owner is neutral. Hitreg was exercised through real commands but its
synthetic shots did not land, so hit-specific geometry is not proven small at 200 players; it is
only bounded by the measured 5–8% firearm stage share. 255 TPS results are experimental and have
less headroom than 120 TPS.

## Integration notes

Integrate the visibility commit after the runtime and physics changes; it uses only the existing
`TickRuntime`, `GameplayPreparation`/`LineOfSightBatch`, `QueryView`, `BatchStamp`, worker pool
and scheduler. Enable workers and a non-zero `physics_min_queries` for the parallel path; the
defaults keep the exact former owner-thread path. Network, Simulation, replication, recipient
packing and transport were not touched. The owner must still apply danger/effect state after the
scope, as before. No push, merge or Network integration was performed.

## Local commits

* `04f91c7` Add diagnostic firearm and visibility benchmark workloads
* `c46fdfc` Aim diagnostic shots and skip firearm setup without shooters
* `a32b2bb` Batch SCP-1853 visibility queries across observers
* The commit containing this report is the final documentation commit on the branch.
