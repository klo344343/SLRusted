# Final Engineering Audit & Stabilization

## Release decision

The audit starts from `87ec7f1` on `integration/round45-final`. Use Recommended for staged operation and Safe for the 60 TPS control. Both use the sequential transport and one Rapier worker. Auto preparation, Network Thread, and shared Gameplay/Rapier capacity remain available in explicit test profiles. Loopback protocol clients and Dummy provide reproducible server load. A full live round with 100 real players at 120 TPS and sustained 255 TPS remain unverified. Public rollout under either throughput claim requires manual acceptance with the official client.

| Area | Status | Decision |
| --- | --- | --- |
| Mirror connection lifetime | ACCEPTED | Issue an owner-visible ID per connection incarnation across both transports. |
| Item lifetime | ACCEPTED | Release per-serial state on final destruction and retain it on transfer. |
| Stable Scheduler and Timeline | ACCEPTED | Keep existing admission rules, simulation clock and authoritative fallback. |
| Phase-aware capacity and Network Thread | EXPERIMENTAL_WITH_LIMITATIONS | Keep explicit opt-in and collect live-client evidence before promotion. |
| Compound pickups | REJECTED for default | Fewer contact pairs do not establish trajectory parity. |
| Voice and replication candidates | REJECTED | Prior acceptance found no repeatable win for the voice cache or an additional parallel packing stage. |
| Adaptive Fixed | REJECTED for default | The available controls do not establish a sustained improvement over the existing policies. |
| Process memory across repeated maps | EXPERIMENTAL_WITH_LIMITATIONS | Live Rust allocation is stable in the two short soaks. Private committed memory grows and has no demonstrated plateau. |

## Defects and regression checks

1. A recycled LiteNetLib peer slot could give already queued Mirror commands the address of a new connection. Both drivers now map the slot to an owner-visible ID that increases for each accepted connection. Network Thread still checks transport generations. A regression queues an old Mirror Scene batch, reuses the slot and verifies that the old batch has no destination and a late disconnect cannot touch the new connection.
2. `cleanup items`, a terminal Pocket Dimension action and an invalid or missing pickup during motion sync could remove a world object and its physics body while leaving serial-keyed inventory state. The Owner now retires that state together with locker and Pocket Dimension entries on terminal removal. Transfer and pickup keep their existing serial state. The regression checks an ordinary firearm on the ground and after destruction.
3. `guard_shoots_class_d` selected the first matching HashMap entry. The local fixture has glass with 5, 10, 20, 45 and 120 HP. The test only allows five shots and the results depended on the selected pane. It now selects the authored 45-HP pane and checks both an intact pane after the first shot and its destruction before the shot through the opening.
4. The live server ops fixtures launched asset-heavy startup work concurrently, released unrelated port reservations early and, in the config-path case, wrote the config after starting the child. Server ops now serialize children, reserve the same TCP/UDP port through setup, use process-scoped temporary paths and write configuration before starting the process. The Roaming case retains server output and the socket error or early process exit on failure. The original discarded startup log prevents retrospective attribution to one particular cause. The readiness deadline was not increased.
5. Monitor could display the TOML runtime as active when the server fell back to Sequential or a legacy source supplied no active runtime. Structured telemetry now reports actual and requested mode/workers separately and samples the current shared compute lease owner. The lease owner is an instantaneous value. The Owner usually samples between synchronous phases, so `idle` at a sample cannot be used as evidence that no phase ran. Older snapshots and Prometheus fallback preserve unknown values. Worker occupancy and Rapier stage duration are wall measurements. Unsupported per-worker CPU and unsupported transport CPU remain N/A.
6. Monitor had no reliable ACK and retry counters. LiteNetLib now counts ACK packets that actually retired pending reliable data and retry attempts emitted by a channel before UDP transmission. A repeated ACK that releases no data leaves the count unchanged. Structured telemetry and Prometheus populate both counters in Sequential and Network Thread. Older sources leave both values N/A. These are transport observations and never stand in for application delivery.

## Ownership and the server loop

The Owner still controls `Session`, `World`, timers, Mirror commit, recipient selection and synchronous plugin dispatch. Runtime workers do scoped preparation and return data for ordered validation and commit. Network Thread owns the UDP host, ACK, retransmission and reliable queues. It reaches gameplay through ordered, bounded events and the request/decision handshake. Monitor counters for accepted or handed-off batches are distinct from client delivery. No new worker pool is needed.

The existing multi-rate implementation advances Gameplay and FPC from their simulation-domain schedules, uses wall time for deadlines and keeps network send timing separate. Rapier runs at most four fixed steps in one update. It clips a larger incoming interval, so after an extreme frame physics can advance less than the Gameplay clock. This existing overload behavior bounds debt and is explicitly covered by the fixed-step test. The virtual-clock tests exercise independent domains, catch-up and idle transitions. Differential runs exercise the same synthetic work, while live runs measure wall-clock throughput. Coverage is limited to the gameplay exercised by each fixture.

The native EventBus dispatches handlers synchronously in subscription order, including modify/cancel and the final Owner commit. The in-process SLForge layer validates ABI/version and passes bounded callback contexts. Worker scopes do not call mutable plugin services or hold a reference for a later C# callback. Workspace tests cover the existing in-process contracts. Actual production plugin behavior still depends on the loaded plugin and its input.

## Scheduler, dense physics and previous evidence

The 1,655 counter in the 200-Dummy snapshot is a count of fallback batches. The final decision showed `Emergency` and a quota of one, while individual task telemetry also records `BudgetExhausted`. The final decision cannot classify all preceding batches. Fixed has also recorded exhausted budget. Mandatory work falls back to the Owner, so deferrals cannot be counted as skipped simulation. Earlier paired runs show 120 TPS at 100 following Dummy and variable results at 200/255. Shared capacity did not consistently improve TPS or frame tails and those live pairs did not activate parallel Rapier. The replay can activate both phases without a simultaneous lease. This supports keeping the existing admission policy and opt-in lease. [Round 4.5 real runtime correction](round45-real-runtime-correction.md)

The dense HE workload makes every pickup overlap. With three constituent shapes per body, the upper pair count at spawn is `9 × n × (n − 1) / 2`, matching 44,550 for 100 and 1,122,750 for 500. The prior 500-body first step took 21.609 s with 17.732 s in narrowphase. The 2 m spacing case took 2.816 ms with 367 pairs. The first advance after removing the dense set cleared the pair graph. The contact work and its temporary memory are dominated by the real overlap set. Changing iteration counts, suppressing collisions, weakening CCD or reducing step frequency would change the experiment. Compound colliders reduce broadphase records but change narrowphase manifold grouping and contact ordering. The prior trajectory difference was about 6.6 cm. No equivalence is established for changing the compound representation. [Round 4.5 real runtime correction](round45-real-runtime-correction.md)

The Network report contains the previous 12-second slow-peer fault run, delivery ordering and payload checks, 1.6 million-message soak, concurrent voice profiling and replicated-state measurements. Those checks used protocol clients. Historical transport timings and current production-loop throughput must be interpreted separately from the fixed-work delivery counts. [Round 4 Final Network](round4-final-network-report.md)

## Regression coverage

| Check | Result |
| --- | --- |
| `cargo fmt --all --check` | Pass |
| Strict workspace Clippy, all targets | Pass |
| Strict workspace Clippy with compatible experimental features | Pass |
| `cargo test --workspace --no-fail-fast` | 1,979 passed / 0 failed / 3 ignored |
| Combined-feature tests | 305 unit/integration tests passed, one manual UDP case remained ignored in that run. The separate final doctest pass added one passing test. |
| Release build | `slrusted`, `sl-monitor`, `sl-bot`, separate phase and diagnostic server binaries, and the delivery, replay and profiled physics examples |
| Launcher smoke | Recommended, Performance, Experiment, Diagnostic, Safe and the Sequential alias passed. The two transports and both locales were exercised. |

- The firearm regression passed 24 additional individual runs with local assets installed. All five live Query and configuration cases passed three additional full-suite runs. The explicit local UDP smoke also passed for 1, 20, 50, 64, 100 and 200 independent sockets.
- Managed SLForge checks used the installed .NET 8 host and the C# fixture. The 22 native integration tests and managed in-process invocation passed. The ABI microbenchmark is an isolated round-trip check and does not measure plugin gameplay cost.
- The three standard ignored tests remain opt-in. The live Central Server key check depends on the external service and local reference schema and was left outside this audit. The UDP connection-count test was run separately. The remaining ignore is a manual timing fixture for the systems registry.
- The local schema, identities, items, colliders and map-generation data were present and used for the reported runs. The optional `world/server_roles.json` was absent, so the server used its built-in badge colours. Successful workspace totals include tests that can return early when optional reference data is unavailable.
- Monitor rendering tests cover all eight tabs, compact terminals, both locales and transport modes. Structured snapshots distinguish live settings, local TOML requests and unknown fields. Prometheus fallbacks expose only their available observations. Frame and Gameplay histogram quantiles are bucket upper bounds. The differential fixture can additionally report an exact frame p99 from its own samples.
- The Release server smoke connected a protocol client to each transport with both telemetry endpoints enabled. Effective ACKs rose from zero on both endpoints. Retry attempts stayed at zero on loopback. A separate fragment-drop test confirmed that retries increase on packet loss and that the client reconstructs the original message.

## Fixed-work differential runs

The fixed-seed replay ran 512 measured ticks with one simulated client role, scripted moving Dummy, 100 pickups and 20 SCP-1853 query owners. It uses virtual time and compares Auto with one Rapier worker against Auto with four requested shared workers. Both policies produced the same measured state, geometry and FPC wire fingerprints. Recovery removed the test objects and left zero contact pairs and zero buffered Mirror bytes.

| Dummy / target | Load simulation time | Mirror bytes in each run | Load wall, static to shared | Exact frame p99, static to shared |
| --- | ---: | ---: | ---: | ---: |
| 100 / 120 | 4.2667 s | 329,874 | 1.157 to 1.124 s | 2.995 to 3.789 ms |
| 200 / 255 | 2.0078 s | 333,554 | 2.052 to 2.060 s | 6.574 to 6.485 ms |

These are individual replay observations. Static and shared runs finished with 0/5 and 0/105 parallel Rapier steps respectively. This confirms that shared capacity can do useful parallel physics work in the fixture. The timings do not establish an improvement.

The separate 60 TPS Session fixture executed 512 ticks with 37 Dummy, 100 pickups, eight HE grenades and four SCP-018. It exercised the projectile and item lifecycle. The synthetic shooter commands produced zero logged hits in this mixed fixture. Confirmed damage was tested separately in the firearm and hitreg regressions, including the shot through a destroyed pane. Mixed live-client hitreg remains part of manual acceptance.

## UDP delivery

The direct LiteNetLib fixture sent 256 messages per independent socket with an expected sequence, recipient, length and payload. The client checked all four values and rejected any late duplicate. Both transports delivered every message with zero remaining reliable bytes during the final 250 ms observation interval. Values below are sender-to-client delivery in milliseconds.

| Clients | Messages delivered in each mode | Sequential p50 / p95 / p99 | Network Thread p50 / p95 / p99 |
| ---: | ---: | ---: | ---: |
| 20 | 5,120 | 0.411 / 0.572 / 0.708 | 1.784 / 2.029 / 2.251 |
| 100 | 25,600 | 1.932 / 2.701 / 3.058 | 2.500 / 3.444 / 4.023 |
| 200 | 51,200 | 4.215 / 5.930 / 9.968 | 3.472 / 5.675 / 7.050 |

This fixture keeps one outstanding message per recipient. It allows comparison of delivered work and latency under controlled pacing. Production mirror volume and game TPS are measured separately.

## Profiled Rapier stress

The Release diagnostic fixture used the extracted HE pickup prototype, three fixed steps and CCD. The final separate collider run reproduced the earlier narrowphase bottleneck. A second 100-body spawn reproduced the first-step cost at 197.5 ms, and the contact graph returned to zero after removal. These are direct backend experiments with the same input geometry by row. They do not measure an occurrence rate in ordinary rounds.

| Bodies / spacing / representation | First step | Narrowphase | Tracked pairs | Peak / after removal working set |
| --- | ---: | ---: | ---: | ---: |
| 100 / 0 m / separate shapes | 195.5 ms | 84.6 ms | 44,550 | 342.4 / 163.8 MiB |
| 100 / 0 m / separate shapes, four Rapier workers | 164.4 ms | 67.0 ms | 44,550 | 344.9 / 166.5 MiB |
| 100 / 0 m / compound | 53.9 ms | 32.8 ms | 4,950 | 274.3 / 157.3 MiB |
| 500 / 2 m / separate shapes | 2.545 ms | 0.549 ms | 367 | 159.2 / 159.2 MiB |
| 500 / 0 m / separate shapes | 23.668 s | 19.913 s | 1,122,750 | 5,368.0 / 247.2 MiB |
| 500 / 0 m / separate shapes, four Rapier workers | 18.859 s | 15.836 s | 1,122,750 | 5,371.2 / 249.0 MiB |
| 500 / 0 m / compound | 2.585 s | 1.159 s | 124,750 | 2,453.3 / 170.7 MiB |

For 500 overlapping separate bodies, the first advance after removal took 588.5 ms. Pairs fell to zero and live Rust allocations fell from 5,362.7 MiB after the first step to 239.4 MiB after contact cleanup. The fixture began with 145.4 MiB of live Rust allocations. The residual includes live world structures and retained capacity. Per-component native allocations are unavailable. Compound is materially faster in this case and still fails the required trajectory equivalence for a default change.

The explicit four-worker Rapier control shortened the 500-body first step by about 20% in this run. It processed the same first-step pair count and used comparable peak memory. More workers do not remove the all-pairs cost. The observed 18.9-second frame is still outside any server deadline, and this direct backend test does not justify overriding production admission or the original collider representation.

## Production-loop comparisons

The original and final Release binaries ran alternating A/B and B/A with one loopback protocol client, the same seed, following Dummy, Auto, three requested Gameplay workers and one Rapier worker. The fixture waited eight seconds for settling, then measured 15 seconds. The TPS calculation uses the Gameplay histogram sample count in the load interval. Reported latencies are histogram bucket upper bounds. Deadline differences and CPU percentages are sampled from Monitor. One logical CPU is 100%. The remaining CPU activity is measured with Windows system CPU time minus the bot and server CPU time. No compilers or compression processes run during the measurements. The same exclusion thresholds as the preceding acceptance apply: background mean above 1.5 core equivalents, p95 above 2.5, or a difference in pair means above 0.5.

| Dummy / target / pair | TPS, original to final | Gameplay p50 / p95 / p99, ms | Frame p50 / p95 / p99, ms | Deadline misses | Result |
| --- | ---: | --- | --- | ---: | --- |
| 100 / 120 / 1 | 120.01 → 120.05 | 4.096/4.096/5.792 → 4.096/4.096/5.792 | 0.091/4.096/4.096 → 0.016/4.096/4.096 | 1 → 0 | Within background thresholds |
| 100 / 120 / 2 | 120.00 → 119.96 | 4.096/5.792/5.792 → 4.096/4.096/5.792 | 0.091/4.096/5.792 → 0.091/4.096/4.096 | 2 → 0 | Excluded, background means 1.268 and 0.754 |
| 200 / 255 / 1 | 175.33 → 211.24 | 4.096/8.192/8.192 → 4.096/5.792/5.792 | 5.792/8.192/8.192 → 4.096/5.792/5.792 | 1,239 → 831 | Within background thresholds |
| 200 / 255 / 2 | 109.97 → 179.10 | 8.192/11.584/11.584 → 4.096/5.792/8.192 | 8.192/11.584/11.584 → 4.096/5.792/8.192 | 1,551 → 1,230 | Within background thresholds |

| Accepted pair | Owner / network / process CPU, % | Peak working set, MiB | Worker jobs completed | Worker wall occupancy, core equivalents |
| --- | --- | ---: | ---: | ---: |
| 100 / 120 / 1 | 36.7/1.0/51.2 → 38.7/0.6/48.0 | 170.6 → 170.7 | 3,604 → 3,366 | 0.124 → 0.093 |
| 200 / 255 / 1 | 76.2/1.7/107.1 → 70.9/2.0/98.7 | 172.1 → 172.0 | 4,474 → 5,857 | 0.302 → 0.220 |
| 200 / 255 / 2 | 85.4/1.1/86.7 → 74.6/0.8/106.2 | 172.0 → 172.5 | 0 → 5,010 | 0.000 → 0.263 |

At 200/255 the final binaries sustained more ticks and shorter tails in both accepted pairs. Neither build sustained 255 TPS. The original build itself ranged from 110 to 175 TPS, with 193 and 2,666 sampled Emergency deferrals. The final runs had no sampled Emergency deferrals and 1 and 8 budget deferrals. The code changes do not isolate the cause of the timing difference, and the fixture does not hold executed tick count constant. The run with zero worker jobs kept the Owner busy in fallback and still advanced Gameplay, as designed.

The final shared-capacity binary also ran one exploratory 200/255 control under each policy. They used the same inputs and requested four Rapier workers.

| Policy | TPS | Frame p95 / p99 | Sampled misses | Jobs | Budget deferrals | Timing status |
| --- | ---: | --- | ---: | ---: | ---: | --- |
| Auto | 118.51 | 11.584 / 11.584 ms | 1,517 | 763 | 2,599 | Within background thresholds |
| Fixed | 188.53 | 5.792 / 8.192 ms | 1,018 | 5,282 | 0 | Excluded, background p95 2.649 |
| BoundedHybrid | 184.06 | 5.792 / 8.192 ms | 998 | 5,168 | 0 | Within background thresholds |

No control recorded parallel Rapier steps or shared-lease contention. One Auto snapshot at quota three showed a 13.331 ms window budget, admitted one task with an estimated 2.080 ms cost and deferred two with `BudgetExhausted`. Admission checks both the remaining total and priority-class budgets. The snapshot does not distinguish which one was exhausted. A separate static baseline at quota one recorded `Emergency` twice at the same decision. These mechanisms explain distinct classes of rejection, while the historical 1,655 fallback batches cannot be partitioned retrospectively. The evidence does not establish that relaxing either gate improves production deadlines, so the existing safeguards remain.

The 60 TPS control finished at 60.08 TPS with one offline client and 37 stationary Dummy. Frame p95 and p99 were both 2.896 ms and the sampled deadline-miss delta was zero.

## Voice and lifecycle in the live loop

The transport-only voice comparison held Gameplay Sequential and ran eight simultaneous lobby voice senders at a configured 120 TPS. Every receiver checked source and payload sequence. Different numbers of voice waves can run during the same wall interval.

| Clients | Sequential received / expected | Network Thread received / expected | Frame p95/p99, Sequential to Network Thread |
| ---: | ---: | ---: | --- |
| 20 | 17,024 / 17,024 | 17,024 / 17,024 | 2.896/2.896 → 2.048/2.896 ms |
| 100 | 87,912 / 87,912 | 88,704 / 88,704 | 4.096/5.792 → 2.048/2.896 ms |
| 200, initial pair | 178,304 / 178,304 | 181,488 / 181,488 | Timing excluded for background load. |
| 200, reversed repeat | 175,120 / 175,120 | 176,712 / 176,712 | Timing excluded for background load. |

No receiver reported missing, duplicate, unexpected or overflow frames. At 100 clients the Owner used 46.1% versus 24.5% of one logical CPU. Network Thread used 26.0% and process CPU was 46.2% versus 50.9%. This shifts work out of the Owner and improves its frame tails in the observed run. It does not show lower total CPU, game-client audio fidelity or new scope for parallel voice routing. All routing and plugin decisions still run on the Owner.

The eight voice runs had zero preauthentication rejections, rate-limited requests and failed authentications. The fixtures used distinct local addresses for independent peers and kept production admission limits. The earlier 112 rejections preserve no per-request reason. The historical same-address control established the rate-limit mechanism, while these runs establish clean setup for the new voice checks.

The diagnostic inventory run acknowledged 500 drops in five waves with 100 following Dummy. After settling, live Rust allocation was 180.6 MiB and working set 191.3 MiB. They peaked at 193.6 and 204.6 MiB with 640 tracked pickup bodies. Cleanup reduced them to 179.8 and 200.6 MiB, and the moving/sleeping body census reached zero. The remaining working set is not implied by the live Rust count. The initial cleanup also removed pre-existing map pickups. This run exceeded the background threshold and provides lifecycle evidence only.

The 150-second combined reconnect/map soak kept four protocol clients alive through ten map replacements and seventeen reconnects. There were zero duplicate spawns, stale objects or decode failures. The final recovery sample showed zero connections, no pending requests and zero reliable, socket-send, command and event queue bytes. Five stale transport commands were rejected during churn. At the ends of rounds 0–8 with all four clients ready, live Rust allocation stayed between 171.4 and 173.4 MiB. Working set went from 190.3 to 205.1 MiB. This rules out a similar increase in the measured Rust allocation census over that interval. Working set alone cannot identify the retained Windows or native allocations.

The 140-second follow-up sampled Windows Private Bytes with `GetProcessMemoryInfo`, alongside structured telemetry. It completed nine map replacements and sixteen reconnects. Grouping by round and taking medians of the interior ready-client samples limits the effect of reading the two sources during a world replacement. Between round 0 and round 8, median working set rose 188.7 → 205.1 MiB, Private Bytes rose 189.2 → 207.2 MiB, and live Rust allocation moved 172.3 → 173.5 MiB. The Rust medians over all nine sampled groups stayed within 172.0–173.5 MiB. This is a repeatable increase in committed private memory over the window. Allocator-retained capacity and other private allocations cannot be distinguished by these counters. The test did not establish a plateau or localize a leak. The soak is lifecycle evidence, with no timing claim under its background load.

## Windows launch profiles

| Profile | Default target | Runtime | Physics | Executable |
| --- | ---: | --- | --- | --- |
| Recommended | 120 TPS | Sequential | One worker | `round45-production-server.exe` |
| Safe / Sequential | 60 TPS | Sequential | One worker | `round45-production-server.exe` |
| Performance | 120 TPS | Opt-in Auto and Network Thread | One worker | `round45-phase-server.exe` |
| Experiment | 120 TPS | Auto, Network Thread and shared budget | Up to four requested Rapier workers | `round45-phase-server.exe` |
| Diagnostic | 120 TPS | Experiment plus detailed profiling | Same selected backend as Experiment | `round45-diagnostic-server.exe` |

For an i5-11400F use Recommended first. The audit host has six physical cores and twelve logical CPUs. Performance reserves one core equivalent each for Owner, Network Thread and the stable Rapier executor, leaving three for Gameplay preparation at a detected capacity of six. Experiment requests three Gameplay workers and up to four Rapier workers under the mutually exclusive lease. On other machines use automatic detection (`workers = 0`) and verify the applied worker count in Monitor. Where topology is unavailable, the detector makes a conservative physical-core estimate from the available logical CPUs. Gameplay requests are capped by capacity. An excessive non-shared Rapier request produces a startup error. A build without the shared-capacity feature also rejects that setting.

```powershell
.\Start-SLRusted.ps1 -Profile Recommended
.\Start-Monitor.ps1 -Profile Recommended -Language ru
.\Start-SLRusted.ps1 -Profile Diagnostic
```

Use separate PowerShell windows. `-ConfigPath` preserves the explicit TOML's rate unless `-Tickrate` is supplied. For a private local smoke, pass `-Offline -AppDataPath <absolute-path> -Port <unused-port>` and a private `-TelemetryAddress`. `Start-Monitor.ps1 -Check -Json -Telemetry <url>` reads a live snapshot. Normal launch preserves the game's AppData. CLI settings take precedence over the TOML and gameplay overlay. The scripts resolve explicit binary, config and data paths. Diagnostic adds profiling overhead and writes distinct per-run files.

The Windows artifacts are in `D:/SLRusted-night/18-round45-final-target/release/`. Raw logs, CPU samples, launch commands, profile snapshots, copied baseline binaries, and SHA-256 hashes are in `D:/SLRusted-night/18-round45-final-target/engineering-audit/`. The `live` and `fixtures` subdirectories distinguish timed production workloads from deterministic checks. `live-summary.jsonl` contains per-run counts and percentiles. The original measurements remain in `real-runtime` and `acceptance`. The two transient doc-test failures during concurrent source refresh were rerun successfully after the Rust sources stopped changing.

## Remaining manual acceptance

- Start an official game client on the owner's machine and verify preauth, scene loading, ready, respawn, reconnect and map change with both transports. Exercise Remote Admin and plugin command ordering.
- In a mixed round, verify movement corrections at doors and elevators, confirmed hits, throw/drop/pickup and grenade outcomes, voice permissions and audio, and item cleanup with active searches.
- Run a full round with real players under Recommended, then the candidate profile at the same target. Record steady-state TPS, frame tails, deadline counts, transport delivery and memory across successive maps. Require stable 120 TPS with 100 real players before claiming the performance target. Keep the 255 TPS experimental target separate.
- Run a longer map-cycle soak before a public long-running deployment. Track Private Bytes and live Rust bytes after a fixed recovery interval. If private committed memory keeps rising, use an allocation trace to identify the retained region or allocator before changing memory management policy.
