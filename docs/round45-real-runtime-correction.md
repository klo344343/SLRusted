# Round 4.5 real runtime correction

The production loop reproduces both zero eligible motor work and successful scoped work.
Admission diagnostics and the Timeline bridge are **ACCEPTED**. Shared Gameplay/Rapier
capacity is **EXPERIMENTAL_WITH_LIMITATIONS**. It passed scope and replay checks and did
not produce a repeatable gain in the live comparison. Increasing the recommended rate to
255 TPS is **REJECTED** for the measured 200-Dummy workload. The exact cause of the reported
19.64-second frame and 3.34 GiB peak remains open for the owner's session.

The original executable's SHA-256 matched the earlier acceptance binary. It did not include
`physics-profiler`; `profiling` alone also does not collect spans unless `SLRUSTED_PROFILE_OUT`
is set. The Monitor timeline had a concrete defect: nine preparation counters were converted
to an array of seven, always failing the conversion. The corrected bridge records nine and
preserves missing samples. Motor eligibility now records early exits before scheduler admission;
existing fallback counters start only after batch preparation.

Local diagnostic tests used the production server loop, the experimental network thread,
one offline protocol client, seeded Dummy, a locked round, and the diagnostic server with
Rapier counters enabled. Data and reports are private local files in
`D:/SLRusted-night/18-round45-final-target/real-runtime/`; snapshots are alongside that folder.
No original game client was launched. These are isolated functional observations, not paired
performance comparisons and do not establish deterministic equivalence.

* 37 stationary Dummy at 255 TPS: one snapshot showed 3,206 movement checks with no eligible
  inputs, 109 without physics and zero pool tasks. This does not prove what happened in the
  owner's different session.
* 37 following Dummy at 255 TPS: one snapshot showed 3,424 ready updates and 6,848 tasks
  submitted and executed. A prior run ended its round early; it is not a full-window result.
* 100 following Dummy at 120 TPS: one snapshot showed 3,260 submitted and executed tasks.
* 200 following Dummy at 255 TPS: one snapshot showed 203 submitted and executed tasks,
  1,655 admission fallbacks, 126 observed TPS, 87.3% owner CPU and 88.8% process CPU, each
  percent relative to one logical CPU. These samples are not a CPU occupancy measurement.

The load fixture uses real offline RA authentication, the ordinary dummy follow command and
client FPC inputs. It records requested and spawned Dummy and locks the round. It does not yet
verify identical per-player output, sustained follower count or background CPU isolation.
Rapier last-step stage times and contact counts are available with `physics-profiler` and
`SLRUSTED_RAPIER_PROFILE=1`; last-step timing is not a latency distribution. The diagnostic
snapshot for 37 stationary Dummy showed 1,544 contact pairs, not proof of a leak. The reported
extreme frame and 3.34 GiB peak were not reproduced or explained.

`Start-SLRusted.ps1` resolves the selected TOML and data paths without writing AppData; TOML
sections take precedence over gameplay overlay settings and command-line flags take precedence
over both. `-Diagnostic` selects the separately built diagnostic executable and enables Rapier
timers and span export. `Start-Monitor.ps1` connects to loopback telemetry. The scripts use the
Round 4.5 target directory by default and accept explicit paths for another installation.

## Shared compute capacity

`runtime.phase_aware_cpu` requires the `phase-aware-cpu-experiment` server feature. It is off
by default. The owner and optional network thread retain one reserved core each. With six
detected cores and Network Thread, each Gameplay or Rapier phase can use up to four shared
cores. The scheduler still applies its own quota and admission policy. The stable Rapier pool
and the parallel Rapier pool are persistent and only the selected backend runs a given step.

A shared lease covers the Gameplay worker scope through its join, synchronous Rapier steps,
Rapier's initial collision pipeline on the loader thread, and contact cleanup. The world and
the scoped runtime share the same lease across map replacements. When the phase is busy,
Gameplay mandatory work completes on the owner and speculative preparation uses the existing
authoritative fallback. Map JSON decoding and BVH preparation outside Rapier are background
administrative work, outside the managed compute budget. The phase lease does not pin threads
or account for external CPU load. A test covers four requested Rapier workers with network and
owner reservations. Another holds the phase through admission and verifies output equivalence
and the absence of worker submission until the lease is released.

Rapier's regular step already uses its dedicated `ThreadPool::install`. The separate collision
pipeline calls narrow-phase parallel iterators without using that pool. Both collision-only
entry points now install their work on the existing dedicated pool, which also prevents the
collision-world loader from starting Rayon work outside the capacity limit.

The saved 200/255 Auto decision had `health=Emergency`, `worker_quota=1` and two
`Emergency` deferrals. The aggregate 1,655 counter measures admission fallback batches.
It cannot attribute each earlier batch to the last decision. Telemetry now distinguishes
individual task deferrals for Emergency, budget exhaustion and other causes. Fixed also
recorded `BudgetExhausted` in a later pilot. The policy is unchanged.

## Contact stress and memory

The standalone Rapier fixture spawned the same HE prototype with CCD enabled and the original
collider representation. Distributed objects had 2 m spacing. Each case used three fixed steps
before removing all test bodies. Results are wall times, counts and Windows working set.

| Objects / spacing | First step | Broad / narrow / solver | Contact pairs after first step | Working set before / after steps / after removal |
| --- | ---: | ---: | ---: | ---: |
| 100 / 2 m | 1.106 ms | 0.433 / 0.187 / 0.097 ms | 67 | 154.8 / 156.3 / 156.4 MiB |
| 500 / 2 m | 2.816 ms | 1.146 / 0.553 / 0.215 ms | 367 | 154.5 / 159.3 / 159.3 MiB |
| 100 / 0 m | 190.515 ms | 4.918 / 83.545 / 94.112 ms | 44,550 | 155.3 / 342.5 / 163.8 MiB |
| 500 / 0 m | 21,608.585 ms | 178.631 / 17,731.601 / 3,432.601 ms | 1,122,750 | 154.7 / 5,358.9 / 247.9 MiB |

Reported CCD stage wall time was zero for the first step of these stationary spawns. The 500
overlapping case temporarily reached 5,362.8 MiB of live Rust allocations. The first advance
after removal took 600.270 ms and left zero tracked pairs and 239.5 MiB live Rust allocation.
The fixture retained one kinematic body and the map. This verifies contact cleanup and quantifies
residual allocation without establishing unbounded growth. It gives a reproducible cause of a
seconds-long frame in the fixture. The owner's 19.64-second frame remains unattributed because
there is no profile from that frame. Raw files are under `real-runtime/physics/` in the target directory.

The production server additionally ran one offline client, 100 following Dummy and one or five
waves of normal inventory drops at 120 TPS. The server acknowledged 100 and 500 drop actions.
In the 500-drop run, one-second samples showed up to 498 awake bodies and 5,857 last-step
contact pairs. The working set moved from 192.4 to 205.2 MiB and then to 201.0 MiB after
`cleanup items`. Live Rust allocations moved from 176.8 to 189.5 and back to 176.4 MiB. The
500-drop window delivered 1,437 ticks in 12 seconds. Frame p95/p99 were both in the 8.192 ms
bucket. Rapier ran sequential throughout this scenario under its existing constraint policy.
The diagnostic span recording reached its cap and reported dropped samples. Use the histogram
window and body samples for this comparison. The dense projectile fixture accounts for the
worst step without relying on the bounded server span report.

## Live throughput and equivalence

The live comparisons use one offline client, 100 or 200 following Dummy, the same Release
binary and seed, 7 seconds to settle and a 12-second measurement window. Each pair compares
Auto with three Gameplay workers and one Rapier worker against Auto with three Gameplay workers
and four shared Rapier workers. The run order alternates. Windows `GetSystemTimes` minus the
server and bot process CPU times estimates competing CPU load. A run is excluded from timing
interpretation if the background average exceeds 1.5 core equivalents, its p95 exceeds 2.5,
or the pair average differs by more than 0.5. Windows process and thread CPU times use one
logical core as 100%. The monitor deadline counts cover the captured steady-state samples.

Live throughput uses a wall window. Different numbers of executed ticks can change useful
work. The separate replay fixture executes 512 measured ticks with a fixed seed, virtual clock,
100 distributed pickups and 20 SCP-1853 query owners. The replay has no live network clients.
It checks selected role/FPC state, geometry revision and the movement wire fingerprint when
movement is enabled. The checks do not cover every game state field or client-delivered packet.

Production Scheduler pilots at 200/255 completed in Sequential, Auto, Fixed and BoundedHybrid.
The single BoundedHybrid pilot measured 179.7 TPS, frame p95 5.792 ms and p99 8.192 ms.
The single Fixed pilot measured 162.6 TPS, p95/p99 8.192 ms. The sequential pilot measured
108.3 TPS and p95/p99 11.584 ms. These are exploratory runs without paired evidence. The
sequential Gameplay / configured parallel Rapier pilot is excluded from timing because its
background mean was 1.51 core equivalents. It also stayed on the sequential backend.

| Workload / accepted pair | TPS static → shared | Frame p95 static → shared | Frame p99 static → shared | Sampled misses static → shared |
| --- | ---: | ---: | ---: | ---: |
| 100 / 120, 1 | 120.0 → 120.0 | 4.096 → 4.096 ms | 4.096 → 4.096 ms | 0 → 0 |
| 100 / 120, 2 | 120.0 → 120.0 | 4.096 → 4.096 ms | 5.792 → 4.096 ms | 0 → 0 |
| 100 / 120, 3 | 120.1 → 120.0 | 4.096 → 4.096 ms | 4.096 → 4.096 ms | 0 → 0 |
| 200 / 120, 2 | 120.0 → 120.0 | 5.792 → 5.792 ms | 8.192 → 8.192 ms | 4 → 2 |
| 200 / 120, 3 | 120.0 → 120.0 | 5.792 → 5.792 ms | 5.792 → 8.192 ms | 1 → 1 |
| 200 / 120, 4 | 119.9 → 120.0 | 5.792 → 5.792 ms | 8.192 → 8.192 ms | 6 → 0 |
| 200 / 255, 1 | 137.4 → 128.1 | 8.192 → 11.584 ms | 11.584 → 11.584 ms | 1,643 → 1,223 |
| 200 / 255, 2 | 144.6 → 163.2 | 8.192 → 8.192 ms | 8.192 → 8.192 ms | 1,585 → 1,598 |
| 200 / 255, 4 | 203.5 → 177.4 | 5.792 → 5.792 ms | 5.792 → 8.192 ms | 701 → 944 |

The 200/120 pair 1 and 200/255 pair 3 were excluded for background load. p95 and p99 are
histogram bucket upper bounds. The deadline samples span approximately 11 to 12 complete
seconds and miss counts depend on the ticks processed. Raw samples are under `real-runtime/ab/`
and the per-run summary is `real-runtime/ab-summary.jsonl`. The accepted 200/255 snapshots
include both Emergency and budget-exhaustion deferrals, with no compute-phase contention.
All live pairs recorded zero parallel Rapier steps. Shared capacity did not produce a repeatable
TPS or tail-latency improvement. The opt-in profile is for testing further eligible workloads.

The movement replay matched state, geometry and FPC wire fingerprints for all three pairs
at each load. Load-phase Mirror bytes matched at 329,874 for 100/120 and 333,554 for 200/255.
The replay can run both pools in different scopes. At 200/255, accepted pairs 1 and 3 measured
1.927/1.792 s and 1.893/1.880 s, static/shared. Exact frame p99 was 6.561/4.740 ms and
6.287/6.049 ms. The candidate performed 5 and 4 parallel Rapier steps in those two runs.
Pair 2 reached 113 parallel steps but exceeded the background p95 limit. The initial 100/120
replay pairs passed fingerprint checks and exceeded the pair background difference limit.
The replay does not establish a production timing improvement.

After the collision-only executor fix, six additional replay pairs matched every measured
fingerprint and the same Mirror byte totals. Five pairs exceeded the background threshold and
are used only for equivalence. In the clean 100/120 pair, phase wall time was 1.113/1.104 s and
exact frame p99 was 3.224/2.811 ms, static/shared. The production loop and replay are validated
at different levels. The production load does not use a virtual clock or replay a fixed sequence
of accepted inputs. The replay does not measure live UDP throughput.

## Launch on Windows

Run the server and Monitor in separate PowerShell windows. The scripts use an absolute path for
the resolved TOML and assets and leave AppData in place. To keep the current Runtime settings,
pass the existing TOML with `-ConfigPath`. `-Tickrate` is optional and takes CLI precedence.

```powershell
Set-Location 'D:\SLRusted-night\18-round45-final'
.\Start-SLRusted.ps1 -Profile Recommended -Tickrate 120
.\Start-Monitor.ps1 -Profile Recommended -Language ru

.\Start-SLRusted.ps1 -Profile Experiment -Tickrate 120
.\Start-Monitor.ps1 -Profile Experiment -Language ru

.\Start-SLRusted.ps1 -Profile Experiment -Diagnostic -Tickrate 120
```

The recommended executable is built with Cargo defaults. The experimental build uses
`network-thread-experiment,round4-runtime-experiment,round4-pool-experiment,phase-aware-cpu-experiment`.
The diagnostic build adds `physics-profiler,profiling`. In the target's `release` folder,
the corresponding server names are `round45-production-server.exe`, `round45-phase-server.exe`
and `round45-diagnostic-server.exe`. The launch scripts print the selected executable and TOML.

| Release server | SHA-256 |
| --- | --- |
| Production | `7E8FCC088D0F992AAF76E3501028A59E7D38745062A4F0FDE381A2F7BAD3298A` |
| Phase sharing | `9B7C47CB1138FE6532E0B2C9DEB525276B56A3B85C8BE32733ED5237A8D18844` |
| Diagnostic | `B7090175447042C549273B280DC90FD54D0177CF5C81294568EBECC677D7AFF1` |

For a private local load with phase sharing, use the Release `sl-bot` with
`load --data <private-data> --binary <round45-phase-server.exe> --clients 1 --dummies 200
--dummy-follow --seconds 12 --settle-seconds 7 --tickrate 255 --runtime-mode auto
--runtime-workers 3 --rapier-workers 4 --phase-aware-cpu --physics-min-queries 16
--motor-min-players 16 --metrics --report <output-directory>`. For the static control, omit
`--phase-aware-cpu` and set `--rapier-workers 1`. For a live physics recovery sample, select
the diagnostic binary and use `--dummies 100 --pickup-waves 5 --tickrate 120` with the
diagnostic environment set by the launcher. Each wave must be confirmed by the server log.

## Verification

The final strict Clippy checks passed for the workspace and the combined experimental features.
The combined tests passed (211 tests across the server, physics, bot and Monitor), and the
Worker Pool integration suite passed all 17 tests. Two tests failed in the first verification pass.
One compared two different snapshots of an instantaneous worker gauge. The other allowed
host wall time to select the heavy-cost regime while testing the independent body-count gate.
The corrected tests exercise the original assertions without either race in the fixture.

The final workspace run also reproduced the existing `guard_shoots_class_d` failure at
`the window took the glass shots`. In 16 isolated repetitions per binary, the same assertion
failed once in each of two archived pre-correction test binaries and twice in the current one.
That comparison reproduces the failure before this change. The Roaming-config server test also
timed out waiting for its local query endpoint in the full run. It passed in isolation and in
the serial `server_ops` rerun. The serial rerun of the firearms target passed all 8 tests and
the serial rerun of `server_ops` passed all 5. The final `cargo test --workspace --no-fail-fast`
result was 1,973 passed, 2 failed and 3 ignored across 207 targets and documentation suites.
The full workspace invocation therefore exited with status 101. Its UDP join, round reload and
voice smoke tests all passed. Raw logs include the two serial reruns.

After binding the collision-only pipeline to its dedicated pool, the Release smoke ran two
clients against the normal server and two against the phase-sharing server. Both shut down
gracefully. Monitor fetched live snapshots in both transport modes, and both experimental
clients survived two round restarts. Smoke reports and final command logs are under
`real-runtime/smoke/` and `real-runtime/checks/` in the target directory.

A separate diagnostic smoke with two clients sampled memory through two round replacements.
Steady live Rust allocation was 150.4 / 149.8 / 150.3 MiB across the three scenes, falling
to 28.4 and 26.2 MiB between scenes. The Windows working set after each build was
167.7 / 171.4 / 173.6 MiB. This short run shows release of the previous scenes' Rust allocations.
The longer-term residual working set and native allocations are outside this check.
