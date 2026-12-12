# Night operation checkpoint

This file records the initial launch. See the [recovery inventory](runtime-recovery.md) and
[integration report](FINAL-REPORT.md) for the preserved commits and current state.

Branch: `integration/night-final-runtime-gameplay` at `103520a5b217072f5c304801994ccc02b63dd9d6`.
Run: `D:/SLRusted-night/runs/20261130-005049-050` (started 2026-11-30T00:50 MSK).
Supervisor started at 2026-11-30T00:59 MSK.

## Verified environment

- All eight agents have live `opencode run` processes; their JSONL logs are empty, but
  their worktrees contain files modified after launch. Empty JSONL is not treated as a stall.
- All nine worktrees (eight agents plus supervisor) have identical `tools/run-locked.ps1`
  (SHA-256 `76C17A8E7483D8870370D48A949F9411C8DB5A1E66343E860342AD3DE2F78136`).
  The script serializes commands with the named mutex `Local\SLRustedNightBuild` and sets
  `CARGO_TARGET_DIR`/`CARGO_BUILD_JOBS` while the lock is held. This is the shared build lock.
- Shared target: `D:/SLRusted-night/shared-target`. Build jobs: 2 when invoked by the agents.
- D free space at supervisor start: ~299 GiB. New builds stop below 50 GiB.
- No official client or public server is launched by the supervisor.

## Phase 0: launch verification (complete)

Initial snapshots of process IDs, branches, HEAD and modified files are in
[AGENT-STATUS.md](AGENT-STATUS.md). Monitoring uses bounded PowerShell polling (60–120 s)
of process state, Git status, commits and filesystem mtimes, not repeated log reads.

## Phase 1: monitoring and review (in progress)

No agent has committed yet. Integration waits for clean, committed branches only.
Expected first merge order follows dependency direction: runtime/physics/scheduler,
then movement/replication/timing, then gameplay (SCP groups and items), resolving only
understood conflicts.

## Phase 2: integration and final verification (pending)

Targeted tests, strict Clippy, release build and managed loopback run after integration.
Comparative benchmarks only after other builds/tests stop and workloads are verified equal.
No push and no merge into main.
