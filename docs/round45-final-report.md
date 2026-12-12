# Round 4.5 integration and adaptive runtime

## Performance acceptance follow-up

**AUTOMATED SCENARIOS COMPLETE WITH LIMITATIONS; REAL-CLIENT ACCEPTANCE OPEN.** The final
recommendation for integrated testing at 120 TPS is the experimental Network Thread with
sequential gameplay preparation and sequential Rapier. The normal production build remains
Sequential. Adaptive Fixed is **REJECTED for integration**: it did not consistently outperform
Fixed or corrected Auto, and its 200-Dummy p99 was worse than Fixed in all three accepted pairs.
Its existing feature remains disabled for reproducibility. Network Thread is
**ACCEPTED_FOR_INTEGRATED_TESTING**, not production accepted. Parallel gameplay preparation,
Rapier parallel and 255 TPS are **EXPERIMENTAL_WITH_LIMITATIONS**. These decisions do not
establish a 100-human-player capacity.

The operator closed background applications. Before testing, 30 one-second idle samples
averaged 0.567 occupied core equivalents, p95 0.864, max 2.375; no named compiler/server/bot
was active. In advance we required per-run background mean <=1.5 cores, p95 of one-second
windows <=2.5, pair mean difference <=0.5 and no observed concurrent build. The monitor shell
and OS are included in these estimates. Samples were collected over complete processes,
including setup; short process CPU sampling has limitations and can miss brief competitors.
All six UDP pilot pairs and three 100/120 UDP pairs below met these thresholds. Raw reports,
every sampled background value and stdout/stderr are in
`D:/SLRusted-night/18-round45-final-target/acceptance/`; binaries were matched by SHA-256 to
the previously recorded baseline and source, and no builds ran during timed measurements.

### Scheduler, identical fixed work

Each workload had 512 measured + 128 settle ticks, one simulated observer, 20 SCP-1853 Dummy
owners, moving Dummy, 32 pickups and two HE grenades with physics, identical seed and inputs.
The 20/120, 100/120 and 200/255 pilots compared Sequential, Fixed, Auto, BoundedHybrid and
Adaptive Fixed. At 100/120, one pilot per mode produced the following complete-phase wall time;
this is not real-time throughput. The Fixed pilot exceeded the run background limit and is
labelled rejected even though it was quick. Fingerprints matched within each workload for
selected state, geometry and FPC wire and Mirror byte count; they do not cover every game field
or client-delivered message. Firing and successful hits are not covered by this fixture.

| mode | 100/120 wall ms | frame p95 / p99 µs | background cores | pilot status |
| --- | ---: | ---: | ---: | --- |
| Sequential | 1492.235 | 4096 / 5792 | 0.63 | accepted diagnostic |
| Fixed | 1194.318 | 2896 / 3204.9 | 2.15 | rejected background |
| Auto | 1236.554 | 3622.1 / 3622.1 | 0.84 | accepted diagnostic |
| BoundedHybrid | 1195.175 | 2896 / 3191.4 | 0.87 | accepted diagnostic |
| Adaptive Fixed | 1219.455 | 2896 / 3695.9 | 0.50 | accepted diagnostic |

These are histogram estimates, not pooled exact percentiles. Of six alternating Fixed/Adaptive
pairs, accepted 100/120 pairs 1,3,4,5,6 gave Fixed phase-wall medians 1225.994 ms versus
Adaptive 1206.828 ms; pair 2 was rejected because background means differed by 0.62 cores.
For 200/255, accepted pairs 1,4,5 gave Fixed median 2002.759 ms versus Adaptive 2000.738 ms,
but exact per-run p99 medians were 5.345 versus 5.724 ms. Pair 2 and 6 exceeded run background,
pair 3 exceeded pair difference. No convincing, stable benefit supports Adaptive Fixed. Three
alternating baseline-Auto/corrected-Auto/Adaptive sequences at 100/120 and 200/255 also show no
reliable gain attributable solely to the quota fix; the fix remains a correctness change with a
regression test, not a claimed performance optimization.

On 100/120 Fixed, three accepted two-vs-four-worker pairs (2–4) gave phase-wall medians
1317.002 vs 1218.938 ms; pair 1 was rejected for 1.99 background cores on the four-worker
run. This synthetic test had no Network Thread and sequential Rapier. It cannot justify four
gameplay workers plus other reservations on a six-core host. With Network Thread enabled,
the existing six-core reservation test permits at most three preparation workers when one
slot each is held by Owner, Network and the existing sequential Rapier executor; requesting
parallel Rapier alongside preparation is capped by the current policy. Neither worker nor
Rapier CPU time is measured; their wall occupancy must not be interpreted as CPU. Optimal
phase reuse and the CPU budget are not established by this workload.

### UDP, same wall window

Each entry below is a single 20-second live loopback pilot after all connections and an
eight-second settling period. Both server binaries used sequential gameplay preparation;
the threaded binary was compiled with the existing experimental features and includes its
sequential Rapier executor/reservation. Frame p95/p99 are histogram upper bounds in ms; TPS
is game-tick histogram count divided by the recorded load interval. The 100/120 case additionally
has three alternating pairs: Sequential 120.0/120.0/120.0 TPS, p95 5.792/5.792/5.792 ms;
Network Thread 120.0/119.9/120.0 TPS, p95 4.096/4.096/4.096 ms. All six 100/120 runs met
the background criterion. A rate difference changes Mirror output work, and the fixture does
not establish message-by-message causal equivalence, so the results do not prove equal useful
work or production readiness.

| clients / target | Sequential TPS; frame p95 / p99 | Network Thread TPS; frame p95 / p99 |
| --- | --- | --- |
| 20 / 120 | 120.0; 2.896 / 2.896 | 120.0; 2.896 / 2.896 |
| 20 / 255 | 254.6; 2.896 / 4.096 | 254.8; 2.896 / 2.896 |
| 100 / 120 | 120.0; 5.792 / 5.792 | 120.0; 4.096 / 4.096 |
| 100 / 255 | 162.3; 8.192 / 8.192 | 230.6; 4.096 / 5.792 |
| 200 / 120 | 93.0; 16.384 / 16.384 | 120.0; 8.192 / 8.192 |
| 200 / 255 | 93.8; 11.584 / 16.384 | 160.8; 8.192 / 8.192 |

At 100/120, Network Thread CPU from the OS thread clock increased by 20.5–22.7% of one
logical CPU over the interval. Sequential has no network-thread CPU, not zero measured thread
CPU. Network-thread command queue bytes at the sample endpoint were zero, event queue bytes
19–38, reliable backlog 23–4210 bytes; Sequential reliable endpoint was 22102–22902 bytes.
These are snapshots, not a global memory high-water mark or proof of draining. The server
reports handed-to-transport message totals, not client acknowledgements: 100/120 varied
489,777–610,747 Sequential vs 490,896–611,260 Network Thread across runs. Bots observed
7,348–10,656 vs 8,418–9,573 RPC events including startup; those totals are not paired by cause.
One Sequential run sampled a zero-player baseline before the local host appeared, so its old
player-based recovery check falsely returned N/A. The corrected bot now measures active UDP
connections, excluding the host. For these existing runs, successful bot status and sampled
player recovery must not be presented as memory recovery or guaranteed delivery. RSS remained
approximately 179.6–183.0 MB at start/end; this does not prove post-load memory reclamation.
Monitor's final 20-client smoke measured 87.4% process CPU and 26.5% owner CPU in one sample,
separate from cumulative Network CPU. Owner barrier, per-worker CPU, Rapier CPU, exact max,
deadline misses and physics-step rates are not supplied by these UDP reports and remain N/A.

### Actual delivery and fixture correction

The deterministic transport fixture checks exact reliable payloads, ordering and duplicates;
one run per mode returned:

| clients | mode | sent = received | delivery latency p50 / p95 / p99 µs | drain ms |
| ---: | --- | ---: | --- | ---: |
| 100 | Sequential | 12800 | 2340 / 3431 / 4386 | 251 |
| 100 | Network Thread | 12800 | 2481 / 3261 / 3681 | 250 |
| 200 | Sequential | 25600 | 4330 / 6048 / 8208 | 251 |
| 200 | Network Thread | 25600 | 3512 / 5266 / 6205 | 250 |

For 200 clients, all disconnections were observed and backlog remained zero after an additional
eight seconds. The one-process fixture includes client polling in latency; it does not prove
end-to-end game message equivalence. CPU/RSS samples for that whole process are in `delivery-*`.

The first long lobby-voice runs falsely reported missing entire waves in both transports. A
preserved server log confirmed that the lobby countdown had started the round while the bot
continued sending `PreGameLobby` voice; the game correctly stops allowing that channel. The bot
fixture now sets an explicit long lobby countdown, reports and rejects an unexpected round start,
and has a regression test. Old reports are retained and are invalid for delivery conclusions.
After the fix, four-speaker runs had zero missing, duplicates, unexpected frames and overflows:
100 clients Sequential 56232/56232, Network Thread 55440/55440; 200 clients Sequential
111440/111440, Network Thread 109052/109052. Wave counts differ with actual run scheduling.
The run-level tracker checks synthetic payload and sequence sets, not arrival ordering, codec,
or actual in-round proximity/radio delivery. In the final Monitor smoke the corrected active
connection recovery gauge returned to zero in 202 ms, with 5700/5700 voice copies and graceful
shutdown. This is connection recovery, not RSS recovery.

### Operator profiles and manual checks

The ordinary build and `[runtime] mode = "sequential"`, `rapier_workers = 0`, remain the safe
default. For the 120 TPS integrated test use Network Thread, sequential gameplay and Rapier;
the loopback results support testing, not a guarantee under 100 human players. An initial
six-core budget is one slot for Network, one for Owner, one for the existing sequential Rapier
executor and the remaining three uncommitted; if investigating preparation, request at most
three workers and use `physics_min_queries = 16` as a **test threshold**, not a validated
universal crossover. Leave all other preparation thresholds at zero. For 255 TPS use the same
configuration as an experiment; the 100- and 200-client tests missed 255 TPS. Hardware with a
different core count needs fresh calibration; do not treat SMT siblings as full cores.

Example PowerShell, replacing the data and config paths with local files. The first command is
the exact integrated server binary tested here; it does not change the default build:

```powershell
$target = 'D:\SLRusted-night\18-round45-final-target'
$env:SLRUSTED_MONITOR_TELEMETRY = '127.0.0.1:9700'
@'
[network]
tickrate = 120
[runtime]
mode = "sequential"
workers = 0
rapier_workers = 0
physics_min_queries = 0
'@ | Set-Content -Encoding utf8 .\round45-test.toml
& "$target\round45-combined-server.exe" --config .\round45-test.toml --data 'D:\path\to\data'
```

In a second PowerShell session, run
`& 'D:\SLRusted-night\18-round45-final-target\release\sl-monitor.exe' --telemetry http://127.0.0.1:9700/v1/snapshot --lang ru`.
For 255 change only `tickrate` and treat it as
experimental. For the safe fallback run `$target\round45-sequential-server.exe` with the
same config. Do not set `SLRUSTED_ADAPTIVE_FIXED`. On the owner's original client, check join,
roles, proximity/radio voice, movement and teleport, actual hits, physics, replication,
disconnect/reconnect, map restart, plugin ordering and graceful shutdown; then run an isolated
100-human-player round with TPS, end-to-end acknowledgements, tail latency, backlog, deadlines,
CPU and memory recovery. No official client was started by this work.

The bot-only fixes passed five unit tests, strict `sl-bot` Clippy, formatting and release build;
the final server/Monitor smoke passed with structured and Prometheus sources. The server source
was unchanged in this follow-up, so the earlier full workspace verification was not repeated.
The corrected bot SHA-256 is `E531FA0B000AE3184279502722BA3934B9827A26F09B25C8077BF6F4964420A7`.
Prometheus still lacks real ACK/retransmission counts, verified client delivery and per-thread
worker/Rapier CPU. The mixed UDP load fixture cannot simultaneously reproduce real movement,
live voice, active physics and verified hit registration; those limitations remain open.

## Historical status at integration

The following status was recorded before the performance acceptance follow-up above.
**PARTIAL_INTEGRATION; PERFORMANCE ACCEPTANCE OPEN.** Gameplay and Network are integrated,
the scheduler unit error is corrected and the experimental configuration is testable. This is
not a production or 100-real-player acceptance. The requested isolated comparison of all five
policies, budget distributions and mixed 20/100/200 UDP workloads is not complete. Measured
background activity prevented acceptance of the pilot timings below. No process was killed and
no official game client was launched.

The common base was `0139a9ad4de67efc4ae74797023452fbeb876fd6`, Gameplay
`89292cce59aea0fe6be6636b7f0db97984eeebdb`, and Network
`65cea866544c0504948bf08886e08383e6e40769`. The clean, pre-scheduler integration baseline
is merge commit `1fa69fefaa396546794c0a5c80ad21302262ce7c`; the source worktrees were not
modified. Its first parent incorporates Gameplay and its second Network. Histories and prior
measurements remain in [Gameplay](round4-final-gameplay-report.md),
[Network](round4-final-network-report.md), [Runtime](round4-runtime-report.md) and
[Simulation](round4-simulation-report.md).

## Architecture and decisions

Session, World, MirrorServer, authoritative mutations and synchronous plugin events stay on the
owner. Existing scoped preparation uses one persistent worker pool and validates batch stamps,
generations and revisions before ordered owner commit. The optional Network Thread owns the UDP
host, transport timers and ACK/retransmission state; handoff queues are bounded and reliable
backlog is subject to existing budgets. Graceful shutdown is deadline bounded. Existing Rapier
executor and runtime worker pool retain their separate, already established implementations;
no new pool or affinity policy was introduced.

The adaptive controller previously treated microcores as whole cores when converting budget
fraction to worker count. On four cores at a 50% budget it selected the maximum four, instead
of two. A regression test fails before the fix and passes afterwards. The correction rounds
up from millionths of a core and is a correctness fix for Auto/BoundedHybrid; Fixed retains its
configured quota and Sequential is unchanged. Controller hysteresis, per-kind costs, mandatory
work and fallback remain in place.

**Adaptive Fixed: EXPERIMENTAL_WITH_LIMITATIONS, not performance accepted.** The feature
`adaptive-fixed-experiment` and explicit environment setting `SLRUSTED_ADAPTIVE_FIXED=1`
constrain the existing BoundedHybrid worker bounds to the startup worker count. Admission,
fraction and cost fallback remain adaptive. The experiment is off by default and creates no
new scheduler. Fixed, Auto and BoundedHybrid remain compatible. Isolated performance evidence
is missing; the experiment must not become a production default on this evidence.

**Network Thread: EXPERIMENTAL_WITH_LIMITATIONS.** Voice cache alternative was rejected in
Round 4; the sequential voice path is retained. The accepted SCP-1853 visibility batching is
integrated, with worker execution requiring an explicit nonzero `physics_min_queries` and pool.
Recipient-parallel replication remains unchanged. Rapier parallel is still opt-in. The measured
hitreg and ballistics alternatives were not accepted; see the original Gameplay report.

## CPU budget and clocks

On the tested i5-11400F, Windows detects 12 logical processors and conservatively estimates six
core equivalents. With network-thread feature on, one is reserved before allocating Owner,
Rapier and preparation capacity. A combined-feature test verifies the six-core case: one
network, one owner, one sequential Rapier executor slot and three preparation workers. A
request for three parallel Rapier workers is reduced to one in this case to preserve preparation
capacity. This is conservative reservation accounting, not affinity or a measured optimum.
It does not dynamically share CPU between the phases or measure Rapier/worker per-thread CPU.
Parallel Rapier and scoped batches execute in different phases but persistent threads can still
be scheduled independently; phase-aware overcommit needs independent measurement and is not
accepted here. Unknown Windows topology uses the existing conservative SMT assumption.

Timeline tests cover event ordering, deferred mandatory steps and replay. A new virtual-clock
test runs Gameplay grids at 60/120/255 Hz while keeping independent Network 30 Hz and Physics
60 Hz simulation grids unchanged for one simulated second. The earlier property tests cover
backlog and simulation-clock independence. The values in this virtual fixture are test inputs,
not changes to production frequencies; they do not prove complete server-wide time behavior.

## Measurements and integrity

All timings below are **rejected for performance acceptance**. The guarded sampler checked for
build processes and sampled `GetSystemTimes` and benchmark process CPU every 250 ms. It reports
system-wide busy time minus the benchmark process, including the monitoring shell and OS; it is
not a per-process attribution. Three alternating pairs with 100 moving Dummy, 20 SCP-1853
owners, 64 settle and 128 measured ticks, 120 TPS, sequential Rapier and four requested workers
had 1.80–3.36 estimated background core equivalents on average and peaks 2.45–4.69. Every case
had the same partial state/geometry/FPC fingerprints and 106,132 Mirror bytes; those fingerprints
do not include all gameplay state or delivered UDP messages. Values are measured phase wall time,
not full round throughput:

A separate five-second idle sample, without the benchmark or named compiler/server/bot
processes, measured 1.44, 1.34, 2.09, 2.82 and 2.00 occupied core equivalents. It includes
the shell and OS, but confirms that host noise is not confined to the benchmark process. No
contending process was stopped.

| Pair | baseline BoundedHybrid ms | Adaptive Fixed ms | baseline / candidate background cores |
| --- | ---: | ---: | ---: |
| 1 | 338.871 | 325.879 | 2.67 / 1.80 |
| 2 | 357.015 | 351.686 | 1.98 / 2.59 |
| 3 | 379.236 | 331.186 | 3.36 / 2.98 |

These numbers do not establish an improvement: background load differs between adjacent runs,
and the short windows do not reproduce the target 100-player round. Raw local data is under
`D:/SLRusted-night/18-round45-final-target/pilots/checked-*`. Earlier network and simulation
figures must not be added as independent speedups. No new uncontaminated policy or CPU-budget
comparison is claimed.

Guarded local UDP **correctness smokes**, not accepted performance comparisons, used four lobby
voice speakers and 15 seconds after a five-second settle. Network Thread + BoundedHybrid +
Adaptive Fixed received 10,640/10,640 voice copies at 20, 56,628/56,628 at 100 and
109,848/109,848 at 200 connections: zero missing, duplicates, unexpected frames or tracker
overflows. The 200-client run used target 255 TPS; 20/100 used 120. It is not a codec,
arrival-order, live-client or in-round proximity/radio test. The tracker performs a two-second
drain; its histogram window includes that drain, so histogram counts must not be divided by
the nominal 15 seconds as though that were the measured interval. Background estimates for
these runs averaged approximately 2.6–3.1 core equivalents before correction of the shell
sampler's integer rounding; they are not accepted as performance results.

Actual-round smoke: both Sequential and combined transport kept 200/200 local clients connected
at configured 255 TPS; combined kept 100/100 at configured 120 TPS. One 20-client combined run
completed three reconnects and two round restarts, zero bot failures/poll errors and graceful
shutdown. This is static bot and role-change traffic, not the requested full mixed workload.
The bot does not prove complete message delivery, successful hit registration, physical load,
worker CPU, network end-to-end latency or post-load RSS recovery. Reports and raw stdout are
under `D:/SLRusted-night/18-round45-final-target/pilots/`. Do not infer the 120 TPS project goal
or 255 TPS capability from them.

## Monitor and checks

The existing Monitor receives the network thread's actual CPU and sample time separately from
wall work/wait, handoff queue messages/bytes, in-flight, reliability backlog, stale commands,
overflow and reservation. Structured and Prometheus smoke passed in Sequential and combined
threaded modes; old snapshot compatibility and both UI languages are covered by prior tests.
ACK/retransmission counts, verified client delivery, per-worker CPU and Rapier CPU remain N/A.
Queue latency is a lifetime mean to dequeue, not end-to-end latency. The existing display of
Scheduler decision and quota describes the bounded-hybrid mode; it does not explicitly identify
the opt-in fixed-quota experiment. Prometheus does not export every runtime measurement, and
clock/decision coverage is not a complete implementation of the requested Monitor contract.

`cargo fmt --all --check`, strict workspace Clippy, strict Clippy with Network Thread, runtime,
pool, Rapier, profiling and adaptive-fixed features, `cargo test --workspace --jobs 2`,
Scheduler/Multi-rate tests, 37 combined-feature server tests and threaded sl-net tests passed.
The workspace test ran with 7 local fixture files; asset-dependent tests without their inputs
may skip or use fallback. Additional local fixture files were added only after that run. Changes
to the bot and the final clock test were individually tested afterwards; the entire workspace
was not rerun after those test-harness-only additions. Release server, Monitor and bot builds
and loopback server/Monitor smokes passed. One manual UDP stress test remains ignored.

## Configuration and manual acceptance

Safe default: ordinary release build, `[runtime] mode = "sequential"`, no network-thread
feature and `rapier_workers = 0`. A 120 TPS validation profile may set `[network] tickrate = 120`
on the existing sequential path. A 255 TPS profile is experimental only. There is no validated
recommendation for a worker or Rapier count on six cores or other hosts; start with conservative
sequential settings and use measured budgets before enabling parallelism. Experimental combined
build: `cargo build --release -p slrusted --features network-thread-experiment,round4-runtime-experiment,round4-pool-experiment,rapier-parallel,adaptive-fixed-experiment`.
Then explicitly configure bounded_hybrid, workers and `physics_min_queries` and set
`SLRUSTED_ADAPTIVE_FIXED=1` only for an experiment. Revert by unsetting the variable, setting
sequential mode and deploying the ordinary binary; the network-thread choice is build-time.
Set `SLRUSTED_MONITOR_TELEMETRY=127.0.0.1:9700` for the read-only local endpoint and run
`sl-monitor --telemetry http://127.0.0.1:9700/v1/snapshot --lang ru`. Prometheus fallback
requires the existing metrics configuration and `--metrics` URL.

Owner-led client acceptance must verify joins, roles, voice channels, movement and teleport,
combat and actual hits, physics, replication, disconnect/reconnect, map restart, plugin event
ordering and graceful shutdown. Then conduct an isolated full 100-real-player round, record
input events and acknowledged deliveries, TPS, deadline distribution, owner/network CPU,
queue/reliable backlog and RSS recovery, and repeat promising configurations in alternating
order. Establish capacity on other machines from physical cores and actual reservations, not
logical-thread counts. The requested multi-configuration, 100/200-client mixed load, validated
CPU-budget calibration, and real-client/100-player acceptance remain open.
