# Round 2 — Agent 04: adaptive scheduler audit and hardening

Branch: `arch/round2-04-scheduler`. Audit base: `8b5f8ba` (`Document adaptive scheduler policy engine`).
This report supersedes the implementation-status claims in `docs/round-2/04-scheduler.md`; that
document still describes the original design, while this one describes the audited code.

**Final status: `READY_FOR_INTEGRATION`**, provided that the mandatory integrator actions in the
last section are completed. The crate remains isolated: it is not connected to `slrusted`, owns no
threads and no clock, starts/cancels no tasks and does not change gameplay, physics cadence,
protocol or serialization. If any mandatory action is skipped, treat the status as
`NOT_READY_FOR_INTEGRATION`.

## Audit scope and result

| Area | Scenarios checked | Result |
|---|---|---|
| Capacity detection | 1/2/4/6/8/12/16/32/64 logical CPUs, SMT, hybrid cores, affinity, Linux cpuset, cgroups v1/v2, fractional quota, runtime refresh, multiple instances, conservative fallback | Conservative core-equivalents; limitations exported as diagnostics; host coordinator is required for shared VPS accounting |
| Stability | empty, gradual, flood, spike, sustained, release, periodic, external budget decrease, two instances, EMA, hysteresis, cooldown, rate limits, actuator alternation | Two-window confirmation, separate actuator cooldowns, bounded steps, no endless mode flapping |
| Priorities | Critical/High/Normal/Background, mandatory work, starvation, dependencies, conflict keys, epochs, priority inversion, budget insufficiency, deadlines | Dependency order wins over priority; mandatory work is reserved and diagnosed; starvation guard is bounded |
| Cost | CPU/wall/queue split, cold start, stale estimates, zero durations, huge values, outliers, duplicate completions | Separate EMAs, clamp/TTL, bounded probes and explicit cold-start overruns |
| Policy modes | Auto, BoundedHybrid, Fixed, invalid operator config, admin bounds, external conflict, staged changes, coordinator disappearance | All runtime changes staged to decision boundaries; stale coordinator lease is diagnosed without silently dropping a restrictive budget |
| Validation | malformed timestamps, worker counts, duplicate ids, cycles, queue overflow, untrusted completions | Malformed input is deferred/diagnosed; clock regression admits nothing |
| Tests | unit, integration, virtual-clock simulation, independent invariant model | 19 + 17 + 4 tests, 0 doc tests, all passing |
| Benchmarks | 10/50/100/250/500/1000 systems | Harness added; comparative measurements deliberately not run while other agents work |

## Confirmed defects and fixes

| # | Severity | Defect found | Fix | Regression coverage |
|---|---|---|---|---|
| 1 | High | Headroom was charged twice: once in `CpuCapacity::effective` and again in `Controller::fraction`. With 15% headroom the usable budget was silently almost halved. | `effective` no longer applies headroom; it is charged once in `Controller::fraction`. | `effective_capacity_respects_external_budget_without_double_headroom` |
| 2 | High | Logical processors were treated as full cores. SMT/hybrid hosts and cgroup quotas could overstate capacity. | Linux topology and cpuset parsing, cgroup v1/v2 quota, conservative `logical/2` fallback, named limitation constants. | `injected_topology_never_counts_smt_threads_as_full_cores`, `detect_never_reports_zero_capacity`, `resource_scenarios_for_logical_cpu_counts_are_bounded` |
| 3 | High | A high-priority task could be admitted before its lower-priority dependency, and missing/stale-epoch dependencies were silently treated as satisfied. | Topological admission, priority inheritance using the numerically larger (less urgent) rank, cycle detection, epoch equality check. | `mandatory_task_waits_for_its_low_priority_dependency`, `missing_and_stale_epoch_dependencies_are_never_silently_ignored`, `conflict_keys_and_cycles_are_diagnosed_without_dropping_tasks` |
| 4 | High | External budget updates, capacity refreshes and admin mode/config changes could take effect inside a decision window. | All are staged and applied only on a decision boundary; mode changes reinitialize the controller there. | `external_budget_is_staged_revision_checked_and_removable`, `mode_changes_are_staged_to_a_decision_boundary`, `fixed_and_bounded_hybrid_modes_respect_external_caps` |
| 5 | Medium | One pressure spike or threshold oscillation could flip health repeatedly. | Pressure EMA, two-window confirmation, three-state hysteresis, recovery streak, one actuator per window. | `single_spike_is_held_without_changing_the_actuator`, `hysteresis_prevents_flapping_at_the_threshold`, `overload_needs_two_windows_and_stabilises_after_relief` |
| 6 | Medium | Idle downshift could prevent recovery from overload; fraction and worker changes could suppress one another. | Idle only applies at `Health::Normal`; recovery uses quiet windows; fraction/worker cooldowns are separate and alternate unless health worsens. | `idle_downshifts_after_several_windows_but_not_during_recovery`, `rate_limit_and_cooldown_hold_the_actuator`, `overload_followed_by_quiet_windows_stabilises` |
| 7 | Medium | Wall time, queue wait and CPU time shared one EMA; stale/zero/huge samples were not bounded. | Separate CPU/wall/wait EMAs, outlier clamp, TTL expiry on owner clock, `Duration::ZERO` mapped to 1 ns, saturation on overflow. | `learns_cpu_and_wall_cost_separately`, `zero_and_huge_samples_are_bounded`, `stale_estimates_expire_on_the_owner_clock` |
| 8 | Medium | Unknown-cost tasks were free and could consume the whole window; cold-start mandatory work was indistinguishable from a zero-cost task. | Bounded unknown-cost probes with diagnostics; mandatory cold start reserves a decision-interval estimate and reports `MandatoryOverrun`. | `measured_cost_replaces_bounded_unknown_cost_probes`, `mandatory_work_is_admitted_even_when_its_cost_overruns_the_budget` |
| 9 | Medium | Mandatory work could be deferred behind optional work and had no dedicated diagnostic. | Mandatory slot reservation, mandatory priority floor, `MandatoryDeferred` diagnostic; emergencies defer only optional work. | `mandatory_work_is_admitted_even_when_its_cost_overruns_the_budget`, simulation invariant that every deferred mandatory task is diagnosed |
| 10 | Medium | Conflicting tasks with the same owner key could be admitted together. | `conflict_key` is enforced per decision window. | `conflict_keys_and_cycles_are_diagnosed_without_dropping_tasks`, simulation conflict invariant |
| 11 | Medium | Deadlines were represented but not used except in ordering. | `DeadlineAtRisk` from remaining slack; hard mandatory deadlines promote to `Critical`. | `deadline_risk_uses_remaining_slack_not_only_priority_changes` |
| 12 | Medium | A disappearing host coordinator left no trace; an explicit `None` was the only removal path. | Optional budget lease emits `ExternalBudgetStale` once. The last known budget stays in force so a lost coordinator cannot silently oversubscribe a shared host. | `coordinator_disappearance_is_diagnosed_without_silently_changing_budget` |
| 13 | Medium | Invalid config, duplicate task ids, `busy > total`, duplicate/unknown completions and clock regression could corrupt accounting. | `PolicyConfig::validate`, duplicate deferral, invalid-worker diagnostic, untrusted completion diagnostic, empty decision on clock regression. | `config_validates_bounds_and_windows`, `duplicate_task_ids_are_deferred_not_executed_twice`, `untrusted_completions_are_ignored_with_a_diagnostic`, `clock_regression_never_dispatches_work` |
| 14 | Low | Diagnostics were unbounded. | Capped at 96 entries with `suppressed_diagnostics` in `Decision`. | Simulation invariant `diagnostics.len() <= 96` |
| 15 | Low | Queue overflow was reported but not attributed to individual tasks. | Tasks above `max_queue_depth` are deferred with `QueueOverflow`; limit remains owner-owned. | Simulation invariant across flood windows |
| 16 | Low | No reproducible simulation or benchmark harness existed. | Virtual-clock deterministic LCG simulation with 12 seeds and independent invariant checks; std-only benchmark harness for six system counts. | `tests/simulation.rs`, `benches/scheduler_hot_path.rs` |

## Model and invariants verified by simulation

The virtual-clock model generates empty, gradual, flood, spike, sustained and periodic queues;
injects CPU/wall/wait completions; and stages external budget, capacity, mode and coordinator
changes. An independent owner-side model checks each `Decision`:

- every queued task is either admitted exactly once or deferred exactly once;
- `Admission.sequence` is dense, unique and used as the commit order;
- dependencies are admitted earlier in the same window when queued in the same epoch;
- equal `conflict_key` tasks are never admitted together;
- every deferred mandatory task has a `MandatoryDeferred` diagnostic;
- fraction changes respect `max_change_per_step` except on an explicit boundary change;
- `allocated_core_micros <= available_core_micros`, quota and diagnostics stay bounded.

Replay with the same seed produces identical decisions. The full logical-CPU matrix uses
`logical/2` core-equivalents when topology is unknown, which is the conservative fallback.

## Validation performed

```text
cargo fmt -p sl-scheduler
cargo clippy -p sl-scheduler --all-targets -- -D warnings
cargo test -p sl-scheduler
git diff --check
```

Results: formatting clean; clippy clean with `-D warnings`; 19 unit tests, 17 integration tests
and 4 simulation tests passed (0 failed, 0 doc tests). A separate `CARGO_TARGET_DIR` and
`CARGO_BUILD_JOBS=2` were used. The full workspace was not rerun, comparative benchmarks were
not executed, and no game client was launched — all by design for this isolated audit.

## Integration contract

The scheduler is advisory. The owner remains the only component that owns time, queues, workers
and state. Suggested ownership for the parallel agents (map the numbers to the current Round 2
assignment if it differs from the Round 1.5 ownership):

| Agent / owner | Must supply | Must not do |
|---|---|---|
| 01 — capacity/host facts | `CpuCapacity` from affinity/topology/cgroup detection; `set_capacity` or `refresh_capacity` on runtime changes; host-coordinator budgets with monotonic `revision` and optional `lease` | Assume hyperthreads are full cores; discover other instances inside the crate |
| 02 — server/game loop | One `schedule` call per decision opportunity; `now` from a monotonic owner clock; `tick_duration`, `deadline_misses`, `lock_wait`; drained completions | Call with a moving `now`; treat deferral as cancellation |
| 03 — task state / replication | `depends_on`, `conflict_key`, `epoch`, committed ids; rejection of tasks whose serialized phase forbids execution | Let the scheduler mutate task or world state |
| 05 — worker pool / physics workers | `WorkerSnapshot { total, busy }`; real CPU timers in `Completion::cpu_duration`; dispatch of `Decision::admissions` | Apply `worker_quota` mid-task; cancel running work; merge outputs in completion order |
| 09 — observability / plugin boundary | Diagnostic and `Decision` export through an adapter; stable field names for the Runtime Monitor | Reach into private controller/cost state |
| 10 — config / server operations | Validated `PolicyConfig`, admin-gated `set_config`/`set_mode`, operator bounds, external budget configuration, coordinator disconnect handling via `set_external_budget(None)` | Change mode outside a decision boundary; bypass bounds |

Owner-side commit rule: dispatch only `Decision::admissions`, and merge outputs in increasing
`Admission.sequence`. `schedule()` starts nothing and commits nothing.

## Runtime Monitor telemetry

Every field below is derived from owner input; the crate invents no measurement.

| Metric | Source |
|---|---|
| `mode`, `health`, `budget_fraction`, `budget_ns`, `worker_quota` | Controller output in `Decision` |
| `raw_pressure`, `pressure`, `overload_subsystem` | Owner tick duration, deadline misses, queue wait, measured completions |
| `available_core_micros`, `allocated_core_micros` | Capacity detection plus external budget plus controller fraction |
| `workers_total`, `workers_busy` | `WorkerSnapshot` from the worker-pool owner |
| `scheduling_delay_micros`, `deadline_misses`, `lock_wait_micros` | Owner-supplied queue timestamps and counters |
| `queue_limit_exceeded`, `mandatory_deferred`, `suppressed_diagnostics` | Queue snapshot and admission outcome |
| `Diagnostic` stream | Explainable mode/budget/health/capacity/coordinator/dependency events |

Real CPU timers, the dependency graph, lock timings and worker usage must be supplied by
integrators; the Runtime Monitor adapter itself is outside this crate.

## Complexity and benchmark harness

Per decision with `n` queued tasks and `e` dependency edges: candidate collection `O(n)`,
memoized inheritance and cycle detection `O(n + e)`, sort `O(n log n)`, admission `O(n + k)` for
`k` conflict keys, pressure scan `O(n + c)` for `c` completions. Memory is `O(n + e + inflight)`
with `inflight` capped at 8192 ids. Diagnostics are capped at 96 and queue depth is operator-owned.

`benches/scheduler_hot_path.rs` measures `schedule` with an admission queue and with completions
for 10/50/100/250/500/1000 systems. It is std-only, deterministic and not part of `cargo test`.
No comparative numbers are claimed in this report because measurements were intentionally
deferred until other agents stop competing for the host.

## Remaining limitations and mandatory integrator actions

1. Do not connect the crate to production until items 2–8 are done; it is intentionally isolated.
2. Supply real monotonic timestamps, CPU/wall timers, worker snapshots, queue state and committed ids.
3. Dispatch `Decision::admissions` and commit outputs by `Admission.sequence`; never by completion order.
4. Apply `worker_quota`, budget fraction and mode changes only at a safe execution boundary.
5. Provide a host coordinator for multiple instances: monotonic revisions, optional lease, explicit
   removal on disconnect. A stale lease is diagnosed but does not remove the last budget; decide
   in the host policy whether to keep or clear it.
6. Gate operator config/mode changes through config validation and admin limits; keep bounded hybrid
   bounds inside detected capacity.
7. Expose the telemetry fields and `Diagnostic` stream to the Runtime Monitor adapter; the crate
   does not export metrics by itself.
8. Run the benchmark harness on a quiet host and perform client acceptance after integration. Neither
   was done in this audit.

## Final status

`READY_FOR_INTEGRATION` for the isolated policy crate, with actions 2–8 mandatory before it affects
a running server. No gameplay semantics were changed by this audit.
