# Round 2.5 validation and measurements

The measured code was `b33db399d3b3bfb906dfec075f7d85b02b5ad568`. The controls
were Round 1.5 `8543b9b3852277b30321ed0a0b20803c8413e80c` and Round 2
`0206a1dcf27df69316c9e9255ebc9d48ea97aedd`. The three independent release builds
used the i5-11400F Windows host with six physical and twelve logical cores.
All 33 local extraction paths and file hashes matched. No builds ran during measurement.
[Session and replication data](COMPARISON.csv) · [Observed server TPS](TPS.csv)

## Timer drift

The old timer advanced its deadline from the actual poll time. The normal gameplay timer now
advances to the next phase-aligned deadline. A late update still receives all elapsed
simulation time and processes one gameplay update, preserving the variable-step owner
path. The idle cadence keeps its old behavior.

Actual GameTick count over five seconds on the offline server, with idle mode disabled:

| Target TPS | Round 1.5 | Round 2 | Round 2.5 |
| ---: | ---: | ---: | ---: |
| 60 | 57.18 | 57.42 | 59.95 |
| 100 | 91.98 | 92.03 | 99.83 |
| 128 | 114.55 | 115.07 | 126.94 |

The TPS sample uses short loopback reads from the existing GameTick Prometheus counter.
This confirms the old error even in an empty scene. It does not establish a busy-server
capacity at 128 TPS or rule out occasional skipped wall deadlines under a stall.

## Synthetic session comparisons

Same original seed, simulated input, timer instrumentation and five seconds of simulated
work at each target rate. Existing frame timing excludes Mirror send, which has its own
columns. The CSV reports the median of three samples after warm-up, p50 through p99, max,
process CPU and peak working set. A fixed four-worker mode explicitly enabled movement
packet offload from 4,096 entries and hitbox classification from 64 players. The harness
does not install captured hitbox poses, so worker session measurements cover movement packets.
Unloaded data also means these measurements cannot establish a hitbox offload gain.

| Scenario | Round 1.5 p95 / p99 (ms) | Round 2 | Round 2.5 sequential | Round 2.5 parallel |
| --- | ---: | ---: | ---: | ---: |
| 20 players, 60 Hz | 0.181 / 0.256 | 0.181 / 0.207 | 0.181 / 0.231 | 0.256 / 0.256 |
| 64 players, 60 Hz | 1.024 / 1.024 | 0.724 / 0.884 | 0.512 / 0.669 | 0.512 / 0.724 |
| 100 players, 60 Hz | 1.374 / 1.374 | 1.448 / 2.048 | 1.024 / 1.024 | 1.024 / 1.300 |
| 100 players, 128 Hz | 1.448 / 1.843 | 1.448 / 2.048 | 1.024 / 1.024 | 1.024 / 1.024 |
| 20 players, 500 pickups, 60 Hz | 5.792 / 8.192 | 5.792 / 8.192 | 5.792 / 8.192 | 5.792 / 8.192 |

Ordinary session wire byte totals matched across all variants. Mixed cases preserve entity
counts and simulation time, but total bytes vary across runs as in Round 2. At 64 and 100
players and 60 Hz, the new worker path completed 1,200 jobs per run. It had higher CPU
cost and no tail advantage over the new sequential path. Some 20-player tail regressions
persist. The exact comparisons should be repeated once the cause of live-lobby variability
is isolated.

## Replication and calibration

All replication and forced packing variants matched bytes, messages and their checksums.
The 950-object, 64-observer full-dirty p95 was 23.38 ms in Round 1.5, 22.24 ms in Round 2
and 22.75 ms in Round 2.5. The candidate improved the 10%-dirty p95 from 2.41 to 2.24 ms.
Full-dirty p99 and max were slower than Round 2 in this sweep.

At 2,048 objects, Round 2.5 sequential p95 was 5.20 ms, versus 5.89 in Round 2 sequential.
Forcing four workers gave 5.46 ms p95 and 0.72 s process CPU, versus 0.64 s CPU sequential.
All 480 jobs ran in each sample. Packing including admission and the barrier consumed a
median 56.9 ms over 120 calls (0.475 ms per call). The remaining broadcast work includes
authoritative serialization, observer selection, batching and harness verification.
The eligible payload approached the 4 MiB packed-state limit. There is no evidence that
starvation caused the missing 2,048-object speedup, and these times do not separate the
contribution of memory bandwidth from fixed scheduling cost.

Packing calibration tested 2, 4 and 6 workers against sequential with 128/512/1024/2048
objects. None met the requirement of at least 10% better p95 and no more than 5% worse p99
while doing equal work. It saved sequential mode to a local TOML file. Commit
`473de2b01fbb39bcdeb94bbe22bc0472c0e70ad2` gates movement packets, hitbox classification
and entity packing behind explicit thresholds. The measured benchmark paths continue
to opt into the same thresholds. The default server remains sequential.

The isolated transport checks cover held reliable bytes through acknowledgment,
fragment admission, queue overflow and resource release. Mirror benchmark timing does
not include live UDP. The remaining live acceptance should verify concurrent slow
receivers and high-observer bursts. Adaptive Spawn Budget requires explicit pending
observer semantics because TargetRpc can bypass observers and delivery channels have
independent order.

## Empty lobby and active IdleMode

Each cell is the median process CPU milliseconds in a five-second window, with three
alternating runs. The empty-lobby series repeats the previous post-collision-readiness
measurement. The separate IdleMode series shortens the initial preauth hold equally for
every revision and starts timing only after the server logs its transition.

| Condition | Round 1.5 | Round 2 | Round 2.5 sequential | Round 2.5 worker mode |
| --- | ---: | ---: | ---: | ---: |
| Empty lobby | 703.13 | 640.63 | 656.25 | 687.50 |
| IdleMode entered | 46.88 | 31.25 | 31.25 | 15.63 |

The earlier +29.4% Round 2 CPU result did not reproduce in the repeated empty-lobby pairs.
The old runs never reached IdleMode. Runtime-generated structures vary across launches
even with a fixed map seed, reflected in differing collider counts in the
[raw aggregate inputs](IDLE.csv). That is a confounder and does not establish a cause.
Active-IdleMode samples have coarse process CPU tick resolution. These data do not justify
an idle performance claim or a causal attribution for the first measurements.

## Reproduce the measured workloads

Build with `tools/run-locked.ps1` and separate cargo targets. Round 1.5 and Round 2 use
their release `session_bench` executable. Round 2.5 uses the release `runtime_session`
executable over the same original benchmark. Set `SLRUSTED_BENCH_WORKERS=0` for
sequential and `4` for the measured worker variant. Supply
`--players N --ticks (5 * rate) --tickrate rate`. The mixed case also uses
`--pickups 500 --physics`. Use the same data directory contents in each checkout
and one warm-up plus three alternated samples per variant.

Use `replication_compare_packed 950 64 DIRTY` for the default Mirror A/B. Append
`0 1` for 1% object churn at the 10% dirty ratio. The forced packing sweep uses
`runtime_packing WORKERS OBJECTS 1 0 4194304` on Round 2.5 and omits its last two
arguments on Round 2. Check equal bytes, message counts and checksums before using
these timing comparisons. The calibration command in the README provides a separate
safe threshold check and produces a config fragment that can be reviewed before use.

## Physics and movement profiling

An exploratory `cf0b993` release profile drove 64 synthetic players and 500 pickups
at 100 TPS for 500 updates. Both variants integrated 250 fixed steps. The two-worker
adaptive solver executed 226 of them in its parallel backend. All spans were retained
in the samples below. CPU attributed to the owner span excludes the Rapier worker
threads, so the table uses wall time.

| Scope | Sequential p50 / p95 / p99 (ms) | Two gameplay plus two Rapier workers (ms) |
| --- | ---: | ---: |
| Movement | 0.667 / 0.842 / 0.970 | 0.651 / 0.912 / 1.132 |
| Rapier fixed step | 0.430 / 4.034 / 4.946 | 0.419 / 5.134 / 17.464 |

These runs support prioritizing collision work in movement and Rapier. They do not
support enabling the experimental solver by default. The strict physics-session
matrix found varying wire bytes even across runs of the same sequential binary.
It stopped at the first such case. `tools/round25-physics-bench.py --diagnostic`
is available to retain those cases with `equal_work=0` and the minimum and maximum
wire totals. The earlier comparison and the bitwise synthetic solver test retain
their original reported scope.
