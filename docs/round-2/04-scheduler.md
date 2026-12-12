# Round 2 — Agent 04: adaptive scheduler policy engine

Branch: `arch/round2-04-scheduler`. Base: `8543b9b3852277b30321ed0a0b20803c8413e80c`.
Original implementation/test SHA: `91db28518deb24b36827e989e097c95056c72484`.
A later audit hardening pass changed the crate on top of `8b5f8ba`; the confirmed defects, fixes,
tests and integration contract are documented in [04-scheduler-audit.md](04-scheduler-audit.md).
Where this document describes the pre-audit API, the audit report takes precedence.

## Scope and result

A new workspace crate `crates/sl-scheduler` provides a deterministic policy engine for a
future bounded scheduler. It is **not connected** to `slrusted`, the game loop, the worker
pool, gameplay state or the network protocol. No console command, tick rate, physics cadence,
gameplay rule or serialization format changes.

The crate owns no threads and starts no tasks. The owner supplies monotonic timestamps, a
queue snapshot, measured completions and worker availability; `AdaptiveScheduler::schedule`
returns an ordered admission plan plus budget/quota advisories and diagnostics. The owner
dispatches admitted tasks to its existing executor and commits outputs in `Admission.sequence`
order.

`CpuCapacity::detect()` reads process affinity and, on Linux, cgroup v2 `cpu.max`/cpuset or
cgroup v1 quota files once at construction. That is the only filesystem access in the crate;
`schedule()` performs no clock, file or thread calls.

## Implemented components

| File | Contents |
|---|---|
| `crates/sl-scheduler/src/types.rs` | Value types, priorities, deadlines, queue/completion/worker snapshots, deferrals and diagnostics |
| `crates/sl-scheduler/src/capacity.rs` | `CpuCapacity`, cgroup/cpuset detection, `ExternalCpuBudget`, `EffectiveCapacity` |
| `crates/sl-scheduler/src/cost.rs` | Per-`TaskKind` execution/wait EMA fed only by measured completions |
| `crates/sl-scheduler/src/policy.rs` | `PolicyMode`, `Health`, `PolicyConfig`, `Controller`, hysteresis, cooldown, rate limits, idle/recovery |
| `crates/sl-scheduler/src/engine.rs` | `AdaptiveScheduler`, pressure measurement, admission ordering, mandatory/starvation handling, diagnostics |
| `crates/sl-scheduler/src/lib.rs` | Public module and type re-exports |
| `crates/sl-scheduler/tests/policy_engine.rs` | Public-API integration tests |
| `Cargo.lock`, `.gitignore` | New workspace member and isolated target-directory ignore rule |

Control constants in `policy.rs` are tunables of the control loop, not gameplay values.
Defaults: decision interval 50 ms, cooldown 200 ms, headroom 15%, degradation at 70% pressure,
emergency at 90%, recovery below 35%, rate limit 12.5 percentage points per step, four idle
windows, three recovery windows, priority reserve 40/30/20/10%, subsystem cap 40%, queue limit
4096 and four unknown-cost probes. Cost EMA alpha is 25%.

## Invariants

1. No task is skipped, dropped, cancelled or force-stopped by the engine. Every non-admission
   is returned as a `Deferral` with an auditable `DeferReason`.
2. A non-duplicate mandatory task is admitted whenever a worker slot exists. If its measured
   estimate exceeds the remaining budget, the engine emits `Diagnostic::MandatoryOverrun`; it
   never substitutes a drop or a lower TPS metric for an omitted game operation.
3. At most one actuator (budget fraction or worker quota) changes per decision window. Health
   degrades immediately and recovers only after stable windows and cooldown.
4. `PolicyMode::Fixed` freezes automatic actuators; measurements and diagnosis remain active.
   `BoundedHybrid` clamps every actuator to operator bounds.
5. Admission order is deterministic: effective priority, deadline, original priority,
   subsystem, kind, id and snapshot position. The owner must commit outbox/results by
   `Admission.sequence`, not by completion order.
6. Equal input histories produce equal `Decision` values. The engine never calls
   `Instant::now()`, spawns threads, locks peripheral locks or touches game state.
7. A regressed owner clock admits nothing and emits `ClockRegression`; malformed worker
   snapshots, duplicate ids and queue overflow are reported without panicking.
8. Host-coordinator budgets are applied only at a decision boundary, never mid-task.
9. Unknown task kinds are admitted only as a bounded number of zero-estimate probes. After a
   measured completion the estimate comes from the EMA, never from a hardcoded cost table.
10. No gameplay, network, physics-frequency or CLR/Rust execution guarantees are implied:
    budget and quota values are advisories for the owner to apply at a safe boundary.

## Public interfaces

Owner-facing entry points:

```rust
AdaptiveScheduler::new(capacity: CpuCapacity, config: PolicyConfig, now: Timestamp)
    -> Result<Self, ConfigError>;
AdaptiveScheduler::schedule(&mut self, input: SchedulerInput<'_>) -> Decision;
AdaptiveScheduler::set_config(&mut self, config: PolicyConfig) -> Result<(), ConfigError>;
AdaptiveScheduler::set_external_budget(&mut self, budget: Option<ExternalCpuBudget>);
CpuCapacity::detect() -> CpuCapacity;
CpuCapacity::effective(self, external, headroom, window) -> EffectiveCapacity;
ExternalCpuBudget::new(fraction, max_workers, revision) -> Result<Self, ConfigError>;
ExternalCpuBudget::share(fraction, revision) -> Result<Self, ConfigError>;
PolicyConfig::validate(&self) -> Result<(), ConfigError>;
CostModel::observe(&mut self, completion: &Completion);
CostModel::estimate(&self, kind: TaskKind) -> Option<CostEstimate>;
```

`Timestamp` is microseconds on the owner's monotonic timeline; `Fraction` is fixed-point with
`1_000_000 == 1.0`. `Decision::admissions`, `deferrals`, `diagnostics`, `budget_ns`,
`budget_fraction`, `worker_quota`, `mode`, `health`, `pressure`, `overload_subsystem`,
`queue_limit_exceeded` and `suppressed_diagnostics` are all public. `Decision` derives
`PartialEq`/`Eq` for regression tests. No type in this crate is `Copy` across threads and no
global mutable state is used.

## Actions required from an integrator

1. Call `CpuCapacity::detect()` once at startup or construct an explicit capacity. Never use
   the engine to set affinity, priority or cgroup limits.
2. Choose `PolicyMode::Auto`, a clamped `BoundedHybrid`, or `PolicyMode::Fixed`, then call
   `config.validate()` (also done by `AdaptiveScheduler::new`).
3. Own the queue. Snapshot it together with a monotonically increasing `Timestamp`; pass only
   completions drained since the previous `schedule()` call.
4. Dispatch only `Decision::admissions` to the already existing worker pool. Do not create a
   second pool from this crate.
5. Commit task outputs in `sequence` order. Preserve all mandatory operations even when
   `health == Emergency` or `budget_ns` is exceeded.
6. Apply `budget_fraction`/`worker_quota` advisories only at a safe execution boundary:
   outside plugin dispatch, replication serialization, damage commits and barred phases from
   the multirate design.
7. If a future host coordinator publishes a per-instance share, call
   `set_external_budget(...)`; it takes effect on the next decision window. `None` removes it.
8. Export `Diagnostic` values to logs/metrics if desired. The vector is capped at 64 events;
   `suppressed_diagnostics` tells the owner how many were omitted.

## Tests actually run

Environment: `CARGO_TARGET_DIR=D:\SLRusted-round2\04-scheduler\.target-sl-scheduler`,
`CARGO_BUILD_JOBS=2`. The directory is git-ignored.

| Command | Result |
|---|---|
| `cargo fmt -p sl-scheduler` | Clean formatting |
| `cargo clippy -p sl-scheduler --all-targets -- -D warnings` | No warnings |
| `cargo test -p sl-scheduler` | 15 unit + 8 integration + 0 doc tests passed |
| `cargo clippy --workspace --all-targets -- -D warnings` | No warnings across the workspace |
| `cargo test --workspace` | Exit 0; all unit, integration and doc suites passed |

Integration coverage: identical histories and split queues, mandatory admission under
emergency overrun, starvation guard, measured cost replacing probes, bounded unknown probes,
external budget timing, fixed/bounded-hybrid reporting and clock regression. Unit coverage:
EMA, cgroup/cpuset parsing, capacity arithmetic, hysteresis, cooldown/rate limit, idle,
recovery and config validation.

No game client was launched. No benchmarks were run. No process was killed. No push, merge or
rebase was performed and `main` was not changed.

## Limitations and risks

- The crate is isolated groundwork; it does not improve current runtime performance by itself.
  No production path consumes `Decision` yet.
- It does not implement preemption, cancellation or forced stopping of Rust/CLR code. Running
  tasks finish through their existing safe boundaries.
- Mandatory admission can still exceed the wall-clock budget. The engine reports the overrun;
  it cannot guarantee a deadline without executor cooperation.
- Cost granularity is microseconds. Sub-microsecond completions are recorded as zero, and the
  EMA alpha is currently a fixed control constant.
- Pressure is a heuristic over owner-loop busy time, deadline misses, queue depth and wait
  relative to measured cost (full pressure after eight costs). It is not a calibrated model
  of the official server and needs measurements before any production use.
- Capacity detection is advisory. Windows has only `available_parallelism`; several instances
  on one VPS require an external coordinator to publish fair shares.
- `set_config()` changes controller state at call time; the owner must call it at a safe
  boundary. The `ModeChanged` diagnostic is emitted on the next decision window.
- Duplicate task ids are deferred for owner correction, not deduplicated by the engine.
- Diagnostics beyond 64 events in one window are suppressed and counted.
- There is no client acceptance, load test or proof that a future multithreaded dispatch is
  safe for gameplay. Those decisions remain outside this change.

## Commit map

- `41d1560` — Add isolated adaptive scheduler policy crate.
- `91db285` — Cover adaptive scheduler with integration tests. Final implementation/test SHA.
- Documentation-only commit on top: report plus README/PLAN status notes.
