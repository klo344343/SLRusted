# Round 4 — SLRusted runtime monitor

## Follow-up in progress: restart, idle and export

The process start epoch was previously recomputed on every snapshot from wall time and
monotonic uptime. Rounding and wall-clock changes therefore changed the identity and reset
history. The bridge now caches the first epoch for its lifetime. The monitor distinguishes
configured TPS from the additive `effective_target_tps`; idle `-1` is uncapped and has no
target. Older snapshots in idle mode show an unknown target. Zero current deadline misses
are no longer colored red. JSON diagnostics omit raw log entries because their contents can
include secrets. Other text fields still require a security audit.

**Not final integration acceptance:** Russian localization, terminal-size and visual audit,
neighbor branch contract review, live restart/reconnect testing, comparable-load overhead
measurement, and complete workspace/release verification remain outstanding. Switching
between telemetry and Prometheus may provide different start-time precision and requires
further identity testing. The test suite checks stable samples, disconnection, reconnection,
and same-PID restart using synthetic snapshots; it is not a live long-running test.


Baseline `572d7bb1f0ab8d1851190f61cbe0ec9d6c4694cf`, branch `feature/round4-runtime-monitor`,
worktree `D:/SLRusted-night/round4-monitor`. This worktree stays independent: the Runtime
branch (`optimization/round4-runtime`) was read for its contract but not merged.

## Follow-up audit (not final acceptance)

* Process identities are compared within each source; source changes with the same PID do not
  compare incompatible epochs. A PID change, changed same-source epoch, or changed OS process
  start for the same PID resets history. OS process start has only second precision; if local
  sampling is unavailable and a previously unseen source appears after a same-PID restart,
  the restart cannot be proven from those observations alone. Local CPU/RSS fallbacks must
  match the snapshot PID.
* The endpoint sets accepted sockets to bounded blocking mode explicitly; Windows can otherwise
  inherit the listener's nonblocking mode and drop a request before it arrives. The client also
  stops reading when the full Content-Length body has arrived.
* The first OS CPU sample is unavailable, rather than zero. A missing latest graph sample is
  displayed as N/A, and an empty graph no longer reports a zero peak. Physics step frequency
  has no inferred gameplay-rate target or overload colour. Body counts are rendered when
  provided, and configured Rapier workers are no longer presented as observed workers.
* Diagnostic export omits raw logs, telemetry notes and dynamic profiler history keys. All
  untrusted string values, URLs, paths and errors are replaced with `[redacted]`; numeric
  readings remain. This deliberately reduces diagnostic detail. Monitor display is unaffected.
* The prior workspace test run failed `sl-game/tests/firearms.rs::guard_shoots_class_d` (glass
  intercepted shots). Its isolated retry passed; no gameplay code was changed.

### Read-only integration contract audit

* Runtime `crates/slrusted/src/tick_runtime.rs::TickRuntime::metrics()` returns
  `TickRuntimeMetrics`: pool `RuntimeStats`, per-worker occupied wall nanoseconds, submitted and
  executed task counters, last scheduler `Decision`, owner assist and barrier wall nanoseconds,
  cumulative fallback reason counters, and capacity/reservations in millionths of a core.
  Map these to `WorkersSection`/`PoolSection`/`OwnerSection` and retain N/A until integrated.
  Occupancy and execution durations are wall time, not CPU time. The owner CPU clock is separate.
  The actual decision may contain multiple deferral reasons; do not reduce it to one number.
* Simulation `Dynamics::active_body_count`, `awake_island_shape`, `advance_phases`,
  `step_counts`, `step_profile`, `physics_mode`, `physics_decision` and `physics_costs` exist
  in the neighboring branch. Inspect each method's scope before mapping to the existing
  `PhysicsSection`; do not equate awake islands with active bodies, nor stage wall costs with CPU.
  Sleeping and kinematic body counts still need a supported accessor. Worker count comes from
  the active `PhysicsMode`, never the configuration fallback.
* Network `sl_metrics::Metrics` includes cumulative and last-tick replication states,
  entity states, payload/packed bytes, shared/uncached states, batches and batch bytes;
  `World::visibility_rebuilds()` and `World::replication_stats()` expose additional counters.
  Integration needs additive schema fields where no matching field exists. Counts and bytes
  handed to the transport do not prove delivery; reliable backlog remains a separate gauge.

A Release live check took 12 consecutive one-second snapshots with one identity, used
`sl-monitor --check` successfully, observed disconnection and a different process identity
on a fresh launch, and issued `idle force`: idle true, target 1 TPS, actual 1 TPS, zero
current misses. The servers exited normally via `quit`. This does not establish a long-running
UI history or reconnect test. UI TestBackend rendered all eight tabs and help at 40x10,
60x14, 80x24, 120x32 and 200x60; human visual review remains open.

Russian/English localization, live UI history/reconnect validation, paired overhead
measurement, and final workspace acceptance are still open. No neighboring
branch has been merged.

## 1. What was built

* `crates/sl-monitor` — an htop/btop-style terminal application. It is a separate process and
  only reads telemetry.
* `crates/sl-telemetry` — the versioned snapshot schema plus a loopback-only, read-only HTTP
  endpoint. Every measurement is `Option`; `None` renders as `N/A`, never as zero.
* `crates/slrusted/src/monitor_telemetry.rs` — a contained server bridge that publishes one
  snapshot per second. It is disabled unless `SLRUSTED_MONITOR_TELEMETRY` is set.
* Four additive, read-only getters on `TickRuntime`: `pool_stats()`, `runtime_mode()` and
  `fallback_batches()` (plus no behavioural change).

No gameplay, network, physics, protocol, timing or simulation rate was changed. The endpoint
accepts only `GET /v1/snapshot` and `GET /v1/health`; it refuses every other method and path.

### Run

```sh
# server (explicit opt-in; loopback only; off by default)
SLRUSTED_MONITOR_TELEMETRY=127.0.0.1:9700 cargo run --release -p slrusted -- --offline
# equivalent on PowerShell:
#   $env:SLRUSTED_MONITOR_TELEMETRY="127.0.0.1:9700"; cargo run --release -p slrusted -- --offline

# monitor
cargo run --release -p sl-monitor

# one-shot connectivity check (no alternate screen)
cargo run --release -p sl-monitor -- --check
cargo run --release -p sl-monitor -- --check --json
```

Default sources: `http://127.0.0.1:9700/v1/snapshot`, then the configured
`[metrics] prometheus_bind` (or `--metrics URL`) as a fallback. The monitor also samples local
OS counters, so per-core CPU and process memory remain visible without server-side metrics.

### Keys

`1..8` / `Tab` / `→` / `l` switch tabs, `Shift+Tab` / `←` / `h` back, `↑↓ PgUp PgDn Home End`
scroll, `s`/`S` change profiler sort direction and key, `Enter` selects a profiler row,
`p` pauses polling, `e` exports a JSON diagnostic snapshot, `r` refreshes immediately,
`F1`/`?` help, `q`/`F10`/`Ctrl+C` exit the monitor only.

## 2. Architecture

```
slrusted game thread ──1 Hz──► Snapshot (Arc swap) ──► telemetry thread ──HTTP GET──► sl-monitor
        │                         (RwLock<Arc>)             (JSON serialize)          (UI thread)
        └─ per-tick: histogram record + missed counter (no I/O, no allocation)
```

* The game thread only records two cheap histograms per frame/tick and, once per second,
  builds a snapshot from already-live values. JSON serialization and socket I/O run on the
  telemetry thread.
* Publishing swaps one `Arc<Snapshot>` under a short write lock. Readers clone the `Arc` and
  serialize outside the lock.
* Logs go through a bounded ring (300 lines, 512 bytes per line). The monitor keeps its own
  bounded view (2000 lines, substring filter, follow/scroll).
* History in the monitor is bounded to 600 one-second samples per series.
* The poller runs on a background thread with a bounded channel (8), HTTP timeouts of
  0.9–2.5 s, a 4 MiB response cap, and retry backoff. Network failure never clears the last
  good snapshot: the UI shows `STALE`/`DISCONNECTED` and keeps rendering it.
* A server restart is detected from `(pid, started_unix_ms)`; history and the log ring reset,
  and a notice is shown. Reconnection is automatic.
* Counter decreases without a new process identity reset rate baselines instead of producing
  a negative rate.

### Why an endpoint instead of scraping only Prometheus

The existing `[metrics] prometheus_bind` endpoint predates this round. It exposes seven frame
probes, transport counters and a handful of gauges, but no worker pool, no per-worker
occupancy, no physics stages and no runtime decisions. The structured snapshot carries those
fields when the server can measure them. Prometheus remains a supported fallback; the monitor
parses its histogram buckets and says where the value came from.

## 3. Tabs

* **Overview** — actual/target TPS gauge, uptime, real players / dummies / host / slots,
  process and owner CPU, RAM, tick p50/p95/p99/max, missed deadlines (interval and total),
  runtime mode, round state, tick and egress history.
* **CPU & Workers** — every logical CPU with actual load, process CPU, owner CPU and wall
  wait, timestamped CPU-clock source, pool total/active/parked/quota, queue and byte budget,
  task rates, worker/inline/join wall times, owner assistance and barrier wait, CPU capacity
  and Rapier reservations, fallback reasons, per-worker wall occupancy.
* **Gameplay** — ordered multi-rate schedule if exposed, per-subsystem costs, and explicit
  `N/A` rows for motor, hitboxes, inventory, effects, weapons, SCP abilities, doors and
  elevators with the precise reason.
* **Physics** — actual steps/s from the cumulative step counter, sequential/parallel split,
  Rapier workers, colliders, active/sleeping/kinematic (N/A until exposed), broadphase,
  narrowphase, solver, collision and update last-step timings, adaptive decision and costs,
  separate grenade/SCP-018 rows, steps history.
* **Network** — ingress/egress bytes and packets per second, totals, connections, reliable
  backlog, send queue, pending requests, reliable/unreliable split (N/A), replication and
  serialization phases (N/A), ingress history.
* **Memory** — RSS / working set, system memory, Rust live allocations when a counting
  allocator is active, network buffers, worker queue bytes, packed state cache, physics
  memory (N/A), resident history.
* **Profiler** — sortable rows with n/mean/p50/p95/p99/max/total, source (`telemetry
  histogram`, `metrics histogram`, `runtime`, `last-step`), a per-row trend column and a p95
  history for the selected row.
* **Logs** — bounded server ring or `--log FILE` tail, severity coloring, substring filter,
  follow/scroll/clear.

## 4. Data availability

Every `N/A` in this table is intentional. It means the current build has no trusted
measurement; the monitor never substitutes a zero or an estimate.

| Field | Status | Source / reason |
|---|---|---|
| Actual TPS, target TPS, uptime, round, idle | available | `ServerInfo` |
| Players, dummies, host, slots | available | `Players` (host and virtual dummies excluded from “real”) |
| Tick p50/p95/p99/max, samples | available | telemetry histogram (bucket upper bounds) |
| Tick deadline misses | available | `game tick block > configured period`, idle ticks excluded |
| Process CPU / owner CPU / owner wall wait | available | `GetProcessTimes`/`GetThreadTimes` on Windows; process `/proc/self/stat` on Linux, owner thread N/A there |
| Per-logical-CPU load, system RAM | available | monitor-side `sysinfo` (monitor process only) |
| RSS / working set | available | `process_resident_bytes()` |
| Worker pool gauges and counters | available when `TickRuntime` is armed | baseline `RuntimeStats` |
| Per-worker occupancy, owner assistance, barrier, scope joins, fallback reasons, capacity micros | **N/A in this branch** | need `TickRuntime::metrics()` from the unmerged Runtime branch |
| Per-system schedule frequency | **N/A** | `Timeline` is private to `TickRuntime` |
| Per-subsystem costs (motor/hitbox/inventory/effects/weapons/SCP/doors/elevators) | **N/A** | no metrics probes; exact profiling collector is opt-in and drains on collect |
| Physics step rate, seq/par counts, backend, workers, colliders, decision, costs | available | `Dynamics` |
| Physics active/sleeping/kinematic bodies | **N/A** | `PhysicsLoad` is private to `Dynamics` |
| Broadphase/narrowphase/solver/update | available only with `physics-profiler` | Rapier counters otherwise stay zero, so they are reported as N/A |
| Grenades and SCP-018 active/cost | **N/A** | no per-kind counters in `Session` |
| Bytes/datagrams in/out and rates, queue, reliable backlog, pending requests | available | `sl-metrics` + transport |
| Reliable/unreliable message split | **N/A** | transport counts datagrams, not delivery kinds |
| Replication / serialization phase | **N/A** | no metrics probes; profiling spans only |
| Rust live allocations | N/A by default; available with `profiling` feature + counting allocator | `sl-profiling` |
| Network buffers / worker queue / packed cache | available | transport queue + reliable bytes, pool queue, `World::packed_cache_bytes()` |
| Physics memory | **N/A** | not measured |
| Logs | available | bounded console ring; optional file tail |
| Telemetry build time/overhead | available | measured on the game thread |

## 5. Instrumentation overhead

The per-tick cost is one fixed-bucket histogram record (binary search over 64 bounds plus a
few relaxed atomics) and one comparison against the tick period. There is no allocation, no
lock, no clock formatting and no I/O on the game thread. The snapshot itself is built at most
once per second; JSON serialization is on the telemetry thread.

Measured values are reported by the endpoint itself:

* `telemetry.build_ns` — wall time of the last snapshot build on the game thread.
* `telemetry.overhead_percent` — cumulative build time divided by process uptime.
* `telemetry.ticks_instrumented` — number of ticks recorded.

Method for acceptance on an idle host: run the server for 60 s at the configured rate, read
`/v1/snapshot`, record `build_ns`, `overhead_percent` and `ticks_instrumented`, and compare the
`game_tick` histogram with the same server without telemetry. The target is **< 1 % of tick
time**; the design budget is orders of magnitude below that. Fill in the observed numbers
below before quoting them:

Measured on this worktree (debug binary, Windows host; a release build removes the debug
overhead):

| Observation | Value |
|---|---|
| One tick instrumentation (`Histogram::record` + comparison) | **57 ns/tick** (100k iterations) |
| Share of a 16.67 ms tick | **≈0.00034 %** |
| Snapshot build on the game thread | **64–166 µs**, mean ≈89 µs over 91 builds |
| Cumulative telemetry share of uptime | **0.0088 %** |
| Ticks instrumented / expected | 11,262 ticks recorded at the configured rate; no gaps |
| Combined design budget (tick + frame + build) | **≈0.015 %**, well below the 1 % target |

The per-tick number comes from a deterministic test in `monitor_telemetry.rs`
(`cargo test -p slrusted --bin slrusted monitor_telemetry -- --nocapture`). The snapshot cost
is self-reported by the endpoint (`telemetry.build_ns`, `telemetry.overhead_percent`,
`telemetry.builds_total`).

A paired tick histogram with and without telemetry was **not** accepted: concurrent agent
builds (`cargo.exe`/`rustc.exe`) were visible during the telemetry run, and the observed TPS
differed between the two windows. The direct cost measurement above is not sensitive to that
contention; the paired timing is discarded rather than quoted. The Runtime report already had
to discard samples for the same reason.

Live smoke check (debug binary, no clients):

* `GET /v1/health` → `{"ok":true,"read_only":true}`; `GET /v1/snapshot` → schema 1, pid, 60
  target TPS, tick histogram, CPU clocks from `GetProcessTimes`/`GetThreadTimes`, 7940
  colliders, pool/budget section, 19 log lines and 12 explicit notes.
* `sl-monitor --check` reported `source=telemetry fetch=5ms`, schema 1, the live pid and the
  tick/player snapshot.
* `sl-monitor --check --no-telemetry --metrics .../metrics` parsed the Prometheus fallback;
  `pid` was filled from the local process, and the missing player split/worker data stayed
  N/A.
* After stopping the server both sources failed with exit code 1; after a restart the same
  checks succeeded again.

## 6. Integration instructions (Runtime branch)

The monitor already understands the full Runtime contract. The bridge deliberately fills only
what the current tree can measure. After the Runtime branch is reviewed and merged:

1. Replace the three baseline getters in `crates/slrusted/src/tick_runtime.rs` with the
   existing `TickRuntime::metrics()` snapshot.
2. In `monitor_telemetry.rs`, map:
   * `metrics.pool` → `PoolSection`, including `worker_execution_ns_total`,
     `inline_execution_ns_total`, `scope_join_ns_total`, `scope_joins`,
     `worker_occupied_ns`, `worker_occupied_ns_total`;
   * `metrics.owner_*` → `OwnerSection` (`assist_chunks`, `assist_ns`,
     `barrier_wait_ns`, `barriers`);
   * `metrics.capacity_core_micros`, `owner_reserved_core_micros`,
     `rapier_reserved_core_micros`, `worker_capacity_core_micros` → `BudgetSection`;
   * `metrics.fallback_*` → the matching `FallbackSection` fields (small, timeline, admission,
     worker control, access, submission split, scope, cost);
   * `metrics.last_decision` → `WorkersSection.last_decision` (Debug form is safe: it contains
     ids, priorities and counts, not player data).
   The per-worker occupancy is wall time, not CPU time; keep the label and do not convert it.
3. For **Gameplay** frequencies, add one read-only accessor on `TickRuntime` that walks its
   `Timeline` (`Timeline::clock(id)` gives rate/schedule) and returns
   `(id, name, configured Hz, observed Hz)`. Map it into `GameplaySection.systems`. Do not
   compute a “cost” from frequency.
4. For **Gameplay** costs, either add named `sl-metrics` probes around the existing
   `sl-profiling` scopes or expose a non-draining summary from the collector. `collect_records`
   drains samples and would steal a ReportGuard’s data; do not call it from the monitor bridge.
5. For **Physics** bodies, expose `PhysicsLoad` (`awake`, `sleeping`, `kinematic`,
   `moving_kinematic`) through a read-only `Dynamics` accessor; map to
   `PhysicsSection.active_bodies` etc. Enable `physics-profiler` only when stage timings are
   wanted; the monitor already labels the source and otherwise shows N/A.
6. For grenades/SCP-018, add per-kind active counters and, if cheap, a step/cost counter in
   `Session`/`Grenades`; the schema already has `grenades` and `scp018` rows.
7. For **Network**, add reliable/unreliable message counters to `litenet`/`sl-metrics` and
   replication/serialization probes if they are cheap. The schema fields are already present
   and render automatically.
8. For **Memory**, add Rapier arena/contact memory if it can be measured without walking the
   world each frame; otherwise keep N/A.

No schema change is required for steps 1–8: the fields are `Option` and the monitor shows them
as soon as they are populated. Bump `SCHEMA_VERSION` only for an incompatible change; additive
fields are tolerated.

### Enabling telemetry as a config option later

This round keeps the endpoint behind an environment variable precisely because `sl-config`
is a shared file and the handoff requires a coordinated integration commit for shared API.
If the owner promotes it to `slrusted.toml`, the natural shape is:

```toml
[monitor]
# Loopback only; empty disables.
telemetry_bind = ""
```

The bridge only needs the parsed address in `MonitorTelemetry::start`; no other change.

## 7. Verification

Commands (all with `CARGO_TARGET_DIR=D:/SLRusted-night/round4-target-monitor`,
`CARGO_BUILD_JOBS=2`, `CARGO_INCREMENTAL=0`):

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p sl-telemetry -p sl-monitor
cargo run -p sl-monitor -- --check
```

Results in this worktree:

* `cargo fmt --all -- --check` — clean.
* `cargo clippy --workspace --all-targets -- -D warnings` — clean (after the final edits).
* `cargo test --workspace` — exit 0; every suite passed. The targeted suites below also pass
  on their own after the final edits.
* `sl-telemetry`: 9 tests pass (schema round-trip, unknown fields, bounded log ring, UTF-8
  truncation, loopback refusal, read-only method/path handling, publish replacement).
* `sl-monitor`: 21 tests pass (rate derivation, stale-state retention, restart history reset,
  bounded series, log filter/restart, HTTP content-length and chunked parsing, Prometheus
  histogram parsing, live telemetry probe and disconnect, export).
* `slrusted` binary: 21 tests pass, including the 57 ns/tick instrumentation measurement.
* Live server, `--check` (structured and Prometheus), stop/restart and failure-path checks:
  done on the debug binary; results are in §5.
* `cargo test -p slrusted --bin slrusted monitor_telemetry -- --nocapture`: 2 tests pass
  (57 ns per tick record, tick period conversion).

## 8. Limitations and risks

* The Runtime branch is not merged, so worker occupancy, owner assistance, barrier time,
  fallback reasons, timeline frequencies and the full CPU budget remain N/A. They are not
  estimated.
* The Gameplay tab deliberately lists expected subsystems as N/A. This is a gap in the
  current build, not a claim that they cost nothing.
* Histogram percentiles are bucket upper bounds, not exact nearest-rank values. The source
  string says so. The existing `sl-metrics` design is unchanged.
* Prometheus fallback cannot split players into real/dummy, cannot report a start time, and
  cannot report worker or physics data. The fallback labels are explicit.
* The owner “wait” percentage is `100 − owner CPU` over the interval: an upper bound that
  includes preemption, sleeps and blocking syscalls. Barrier time itself is N/A until the
  Runtime metrics are integrated.
* Per-worker occupancy is wall time while a job is held, not CPU time; a worker waiting
  inside a job counts as occupied. The UI says “wall occupancy”.
* Logs may contain player nicknames, chat or secrets. Raw log entries are omitted from
  diagnostic exports; untrusted text values and dynamic map keys are also redacted or omitted.
* The monitor assumes a local server. It binds nothing and opens only outbound loopback HTTP.
* Linux owner-thread CPU is N/A (the process clock is read from `/proc/self/stat`); Windows is
  the target host and uses `GetThreadTimes`.
* Telemetry requires an explicit environment variable; there is no automatic discovery and no
  public management interface.

## 9. Local commits

```
77c2917 Add versioned loopback telemetry endpoint
2719320 Add sl-monitor terminal runtime monitor
fcc4ffa Publish server runtime telemetry for the monitor
117cc38 Document round 4 runtime monitor
```

The final tree was re-checked after these commits: `cargo fmt --all -- --check` clean,
`cargo clippy --workspace --all-targets -- -D warnings` clean, `cargo test --workspace`
exit 0 (206 test binaries / result groups, no failures). No push, merge or stash was
performed. `data/` and extracted assets are untouched and not committed.
