# Night Operation 02 — Rapier adaptive backend regression

_Status: draft; results are filled after the locked verification commands finish._

## Scope

- Worktree: `D:\SLRusted-night\02-rapier`, branch `night/02-rapier-physics`.
- Base SHA: `103520a5b217072f5c304801994ccc02b63dd9d6`.
- Code SHA: `PENDING`.
- Scope: physics backend only. No runtime, gameplay, scheduler, network or configuration changes.

## Problem

`docs/round-2-5/RESULTS.md` records an exploratory profile at `cf0b993` with 64 synthetic
players, 500 pickups, 100 TPS, 500 updates and 250 fixed steps. 226 fixed steps ran in the
parallel backend. Rapier fixed-step wall time regressed from p99 `4.946 ms` (sequential) to
`17.464 ms` with two gameplay plus two Rapier workers.

Root causes found in the existing controller:

1. `PhysicsPolicy` kept one `cost_ema` for both backends. Cheap sequential samples and expensive
   parallel samples were mixed, so the budget guard compared the wrong cost.
2. `Dynamics::select_adaptive_solver` passed `stepped_time * workers` as the CPU budget. At two
   workers that is about `40 ms` for a `20 ms` step, so a `17 ms` regression never tripped the
   guard.
3. `current_regime()` treated an active `PhysicsBackend::Parallel` as heavy, so the slow backend
   remained sticky.

## Changes

### `crates/sl-physics/src/dynamics/adaptive.rs`

- Per-backend cost EMAs and sample counts. `PhysicsLoad` now carries the backend that produced
  `step_cost`.
- Budget guard compares the cost of the backend that actually ran.
- New `PhysicsDecisionReason::ParallelSlower`.
- A parallel regression is armed only by a fresh parallel sample and requires four samples on
  both backends plus a still-heavy snapshot. It forces sequential and holds for
  `parallel_backoff` (default `5 s`); expiry allows one probe, and another slow parallel sample
  re-arms the hold.
- `PhysicsPolicy::reset` and `PhysicsCostStats` for restart boundaries and diagnostics.
- New controller parameters `parallel_slowdown_percent` (default `15`) and `parallel_backoff`;
  these are controller parameters, not game data.

### `crates/sl-physics/src/dynamics.rs`

- `set_physics_cpu_budget` / `clear_physics_cpu_budget` expose the owner's single managed CPU
  budget. `Duration::ZERO` forces the stable/sequential path.
- Without an owner budget the conservative default is one half of the stepped simulation time,
  not `stepped_time * workers`.
- `physics_decision()` and `physics_costs()` expose the last decision and per-backend histories.
- Emptying the body set resets adaptive history, so a scene restart cannot inherit old timings.
- Fixed-step accumulator, `MAX_STEPS_PER_UPDATE`, CCD/moving-kinematic/moving-chamber overrides,
  owner-thread mutation order, network order and SLForge contracts are unchanged. No global Rayon
  is introduced; the dedicated `PhysicsPool` remains opt-in.

## Behavior preserved

- Default server mode is still sequential; adaptive mode remains opt-in through
  `runtime.rapier_workers` / `PhysicsExecutor`.
- Non-stable `PhysicsRate` values remain experimental and unchanged.
- No mandatory fixed step is skipped when a budget is exhausted or exceeded: the backend is
  downgraded, not the simulation.

## Verification

All Cargo commands used `./tools/run-locked.ps1 -TargetDirectory D:/SLRusted-night/shared-target
-BuildJobs 2`.

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | PENDING |
| `cargo clippy --workspace --all-targets -- -D warnings` | PENDING |
| `cargo clippy -p sl-physics --all-targets --features rapier-parallel -- -D warnings` | PENDING |
| `cargo test --workspace --no-fail-fast` | PENDING |
| `cargo test -p sl-physics --features rapier-parallel` | PENDING |

Data-dependent tests: none added or changed by this work, so no suite was skipped for missing
`data/`.

Deterministic tests added:

- budget guard uses the cost of the backend that ran;
- measured parallel regression forces sequential and is held;
- backoff allows one probe and re-arms on a fresh slow sample;
- explicit zero budget keeps sequential and still executes every fixed step;
- explicit budget does not change the fixed-step accumulator;
- removing the last body resets adaptive cost history;
- existing bit-equal sequential/adaptive trajectory and CCD fallback test remains in place.

No timed benchmark was executed during concurrent agent activity.

## Reproducible benchmark for exclusive final execution

Build the release `runtime_session` with `rapier-parallel`, then run the paired harness:

```powershell
./tools/run-locked.ps1 -Executable cargo -CommandArguments @('build','--release','-p','slrusted','--example','runtime_session','--features','rapier-parallel') -TargetDirectory D:/SLRusted-night/shared-target -BuildJobs 2
python tools/round25-physics-bench.py D:/SLRusted-night/shared-target/release/examples/runtime_session.exe --gameplay-workers 2 --rapier-workers 2 --repeat 3 --output D:/SLRusted-night/temp/02-rapier/02-rapier-bench.csv
```

The profile workload from the regression report is:

```powershell
$env:SLRUSTED_BENCH_WORKERS = '0'          # sequential variant; 2 for the mixed variant
$env:SLRUSTED_BENCH_RAPIER_WORKERS = '2'   # 0 for the sequential variant
$env:SLRUSTED_PROFILE_OUT = 'D:/SLRusted-night/temp/02-rapier/sl-profile'
& D:/SLRusted-night/shared-target/release/examples/runtime_session.exe --physics --players 64 --pickups 500 --ticks 500 --tickrate 100
```

`RAPIER_STEP` span p99 must be compared with the baseline `4.946 / 17.464 ms`. The paired
harness must report one equal-work signature per workload; otherwise the case is unpaired and
must not be used as a performance claim.

## Integration dependencies / next steps

- Runtime has not been changed: `Session::update_pickup_dynamics` still relies on the default
  budget. The owner may call `Dynamics::set_physics_cpu_budget` with the remaining shared CPU
  budget; no second scheduler or worker pool may be started.
- If a live profile shows the guard too sensitive or too permissive, tune
  `parallel_slowdown_percent` / `parallel_backoff` through `PhysicsPolicyConfig` rather than
  changing fixed-step behavior.
- Run the exclusive benchmark above before enabling adaptive Rapier for more users.
- README/PLAN wording should be updated by the integration owner when the runtime budget hook is
  added; this change deliberately keeps the documented default sequential.
