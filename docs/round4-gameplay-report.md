# Round 4 gameplay investigation

Baseline: `572d7bb1f0ab8d1851190f61cbe0ec9d6c4694cf`, branch `optimization/round4-gameplay`. Status: **INVESTIGATION_COMPLETED_NO_ACCEPTED_OPTIMIZATION**. The investigation is complete for this stage; no performance candidate was accepted and no gameplay or runtime behavior was changed. The official client was not launched.

## Findings and scope

The Round 3 P1b bundle was rejected for p95/p99 regressions; its scratch, ground-cache, crouch and camera changes were not revived. The prior audit identifies movement/spatial queries as substantial at 100–200 Dummy, with 0.518/1.174 ms retained movement p95 respectively, but its worker paths executed no jobs and its profiler lost samples. Round 3 already addressed other gameplay paths; Simulation and Network own their respective Round 4 paths.

| Subsystem | Cadence/dependencies | Cost and opportunity |
| --- | --- | --- |
| Movement, ground and motor sweeps | Gameplay tick; ordered motors, current physics and waypoint state | Per-player capsule/ground queries plus sorted traversal. Existing speculative motor work is read-only and stamp-validated; owner applies in order. |
| Crouch | Gameplay tick, current stance and geometry | Clearance batches only when eligible; do not skip the authoritative cast when needed. |
| Hitbox motion | Gameplay tick after movement; pose assets and role state | Empty poses return immediately. Existing parallel path additionally requires `order.len() <= 128` and executor admission; 200 players cannot use that path as written. Damage and history order must remain intact. |
| Spatial queries, SCP-1853 and explosions | Effect/explosion events, current geometry and roles | Existing preparation batches require eligible inputs. Damage and callbacks remain ordered; unrelated explosions cannot be freely combined. |
| Effects, timers, inventory, weapons and SCP | Tick or event according to subsystem | Prior Round 3 work already avoids some inactive work; individual cost and safe remaining opportunities were not measured here. |
| Projectiles and Rapier | Projectile and fixed physics phases | Separate ownership and measurements in Simulation; preserve exact hit tests and event order. |

## Motor pilot

Used the prebuilt `D:/SLRusted-night/round4-runtime-artifacts/moving-baseline.exe` (SHA-256 `bb95d1ccb1e9e7fe8428a2b2de4da49ec90562e7b799f23d8d612ff1c22dbc4d`) from Runtime's recorded moving-workload overlay, built from the same base. It uses one simulated observer and 100 Dummy, no real UDP clients, and no loaded locomotion poses. `SLRUSTED_P1B_MOVING=1`, `SLRUSTED_BENCH_WALK_ONLY=1`, `SLRUSTED_BENCH_MOTOR_MIN_PLAYERS=16`, `--scenario stress --players 1 --dummies 100 --ticks 128 --settle-ticks 16 --tickrate 120 --physics`; the worker count alternated 0, 4, 4, 0, 0, 4. Threshold 16 was an explicit diagnostic to open the existing gate, not a calibrated recommendation. No production setting was changed.

| Mode | Gameplay p95, microseconds, three individual runs | Frame p95, microseconds | Worker observations |
| --- | --- | --- | --- |
| Sequential | 2048, 2727.5, 2048 | 2048, 2839.1, 2048 | no worker runtime |
| Fixed, 4 workers | 2048, 1697.6, 1919.3 | 2048, 1784.3, 2015.9 | each run: 576 executed jobs, 144 motor batches, 14,544 accepted / 14,544 prepared, zero reported fallback and rejection |

All six load fingerprints matched: state `aa43bdbb83c6e755`, geometry `d0f8fe8cbacbfed7`, FPC wire `88f856ea08f90bd5`. These cumulative fingerprints are limited to the overlay's fields and are not per-tick full-state comparisons. An earlier 32-tick pilot similarly executed 192 jobs in 48 batches, with 4,848 accepted of 4,848 prepared. The counts cover settle and load together: they do not individually enumerate every eligibility failure or prove per-tick admission. The runtime reports execution and accepted outputs, not preparation time, barrier time or per-worker CPU. `fallback batches` does not count every early gate. Histogram values are coarse. This unguarded pilot did not monitor competing CPU continuously; other Cargo processes were later observed. It does not satisfy the isolation, workload matrix, control-regression, tail, or real-client acceptance requirements. No speedup or sustainable live TPS is claimed.

The motor pilot table compares existing execution modes, not two code revisions; the later candidate comparisons are recorded below. Auto, BoundedHybrid, crouch, realistic hitbox poses, effects, weapons, explosions, multiple network recipients, 255 TPS, memory recovery and process CPU were not measured in that pilot. In particular zero work with the old default `motor_min_players=0` is an admission decision, not a finding that parallel execution is inefficient.

## Integration and remaining work

* Runtime: integrate its branch separately; retain opt-in experiments and shared CPU budget. Add instrumentation for outer gate, each eligibility reason, submitted/executed chunks, fallback, preparation and barrier wall time; do not describe wall occupancy as CPU. Calibrate thresholds only with isolated, representative comparisons.
* Simulation: preserve its physics ownership and coordinate geometry revision semantics. Test moving doors/elevators and stale results before considering any additional preparation.
* Network: integrate its independent recipient/packing changes and rerun with multiple real transport recipients. This pilot's single in-memory observer cannot validate 100-client network behavior.
* Monitor: expose unavailable values as unavailable and use deltas of actual counters; coordinate its telemetry schema with Runtime rather than adding a second pool.
* Gameplay: load real locomotion poses in a fixture, add deterministic per-tick state and wire differential checks, measure crouch and 100/200 moving players, lifecycle changes and worker admission, then perform isolated alternating A/B comparisons before accepting a candidate. Do not copy the previously rejected P1b bundle or change tick frequency.

No local gameplay optimization commits exist. The report checkpoints are `16972e7` and `ad92e94`; the final status is recorded in the subsequent documentation commit.

## Validation at the preliminary checkpoint

`cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` passed on the unchanged base with `CARGO_BUILD_JOBS=2`, `CARGO_INCREMENTAL=0` and the isolated `D:/SLRusted-night/round4-target-gameplay`. `cargo test --workspace --jobs 2` was started and was still linking at this checkpoint; no test result is asserted. Release build, server smoke and feature-flag checks remain outstanding. No game-derived data or keys are included in this report.

## Follow-up experiments after the preliminary checkpoint

The full `cargo test --workspace --jobs 2` run on the unchanged base subsequently completed successfully. The client was not launched. Three candidate changes were tried independently and removed after their checks; no production optimization is accepted in this branch.

1. **Lazy movement directions.** Camera forward was computed only for equipped Jailbird, and body forward only for its active override. A targeted test verified lazy invocation. Using identical moving-overlay harnesses, three A/B/B/A/A/B repetitions of 128 ticks at 120 Hz produced median gameplay p95 of 1,959.4 → 2,048 µs for 100 moving Dummy sequential, 1,448 → 1,448 µs for 100 moving Dummy with four workers, and 2,896 → 2,896 µs for 200 moving Dummy with four workers. The last case's median frame p99 was 3,488.2 → 3,719.2 µs. Histograms are coarse, system load was not continuously monitored, and the 20-player control was noisy. State, geometry and FPC wire fingerprints matched; they do not prove complete equivalence. No reliable gain or tail acceptance was established. Raw output: `D:/SLRusted-night/round4-gameplay-pilot.txt`.
2. **Lazy hitbox direction.** Deferring yaw rotation until after standing and speed checks passed targeted classification tests, but a synthetic-pose A/B did not show a reliable gain. At 100 stationary Dummy sequential the three baseline/candidate gameplay p95 samples were 1,024/2,048/1,024 versus 1,399.8/1,729.2/1,022.9 µs; at 200 they were 1,827.3/1,797.1/1,936.7 versus 2,048/2,896/1,771.4 µs. This is noisy and does not establish a regression cause. The real oracle capture was absent; the existing oracle-dependent test returned early. Raw output: `D:/SLRusted-night/round4-hitbox-pilot.txt`.
3. **Remove 128-player hitbox gate.** Git history identifies the gate as part of a bounded-batch implementation, not a proven hitbox algorithm limit. With a synthetic standing pose matched to the local Class-D model, the 200-Dummy candidate dispatched 72 tasks in 18 parallel batches, but fell back on 126 of 144 batches. Three candidate gameplay p95 samples were 2,896/3,231.7/3,484.6 µs versus baseline 3,750.8/3,810.9/3,306.7 µs; frame p99 samples were 3,367.5/3,415.9/3,673.6 versus 3,898.8/4,001.4/3,495.0 µs. State, geometry and FPC fingerprints matched but exclude hitbox history. These short uncontrolled synthetic runs are insufficient to accept the change, establish full correctness, or attribute any difference to parallel work. The original bound remains. Raw output: `D:/SLRusted-night/round4-hitbox-cap.txt`.

The synthetic pose is an identity-matrix fixture and is not an authentic animation capture. The first fixture accidentally failed model matching and dispatched zero jobs; it was corrected to assert that the pose survived `set_locomotion_poses` before the reported runs. The benchmark loop does not reproduce full live runtime frame observations and reached `Emergency` scheduler pressure, limiting interpretation of its fallback behavior. For integration, instrument individual hitbox eligibility and ordered outcomes, reproduce the live scheduler inputs, use real pose captures, compare every tick including hitbox history and firing, and retest a bounded chunked design with uncontended repeated controls before changing the gate. No production code, runtime contract or threshold was changed by these experiments.

The checks above are baseline and targeted experiment checks, not final validation of an optimization. Release builds of the diagnostic `runtime_session` example succeeded for the candidate experiments. A final release server build, dedicated production smoke, feature-flag coverage and the full requested workload matrix were not performed; the full baseline workspace test did run server integration tests. No accepted candidate requires post-change validation. The earlier preliminary report was committed as `16972e7`; this follow-up is a separate documentation checkpoint.
