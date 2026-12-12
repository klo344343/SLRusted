# Runtime integration report

Branch `integration/night-final-runtime-gameplay`. Source baseline `103520a`.
See [recovered checkpoints](runtime-recovery.md) for the original night work and preserved drafts.
The figures below apply to the runtime-only checkpoint. The combined gameplay/runtime audit is
tracked in the [Round 2.5 final audit](round25-final-audit.md).

## Integration decisions

| Area | Candidate behavior |
| --- | --- |
| Worker pool | One state lock grants the group permit and records busy depth. Scoped jobs share a completion barrier. Rejected jobs drop their captures, and accepted jobs release the permit before signalling the barrier. Scope lifetime is invariant. Nested inline scopes suspend their permit before waiting. Worker stacks and scheduler scratch reuse memory. |
| CPU capacity | The owner and Rapier reserve slots from the same detected core estimate before any preparation workers are created. The scheduler uses its quota, measured worker duration and configured stage thresholds. |
| Rapier | The live frame deadline supplies the remaining allowance at physics dispatch. Per-backend averages, load hysteresis and an immediate overrun guard govern backend selection. CCD, moving kinematics and moving chambers keep the stable solver. The existing fixed timestep, per-update stall clamp and contact sampling are preserved. |
| Movement | Horizontal and vertical solver inputs remain stamped by geometry and owner state. The owner validates before commit. Indexed query batches avoid an input copy and restore ordinal order. Hitbox jobs contain eligible inputs only. Hits still sample the current pose after the broad-phase test on each ray. |
| Replication | Batcher length prefixes and the late-join player lookup reuse work. FPC history reserves only for targets that can be inserted. The proposed ACK buffer free list was held outside the candidate because it retained memory outside the reliable queue accounting. |
| Publication | Spawn stays synchronous. The [Adaptive Spawn Budget design](adaptive-spawn-budget.md) requires complete RPC reference and delivery tracking before any partial publication experiment. |
| Clocks | Active gameplay is phase-locked to a rational wall grid and integrates elapsed scaled simulation time. Mirror polling and sending follow their existing network clock. Preparation samples the clock appropriate to the caller. Variable Rapier cadence stays experimental. |

## Acceptance

Validation uses the initially empty `D:/SLRusted-night/target-codex`, two Cargo build
jobs and temporary paths on D. The validated source ends at `499b4bd`. Data-dependent
tests use local extracted assets. Conditional skips where a capture is missing do not
appear as ignored in the standard test summary.

| Check | Result |
| --- | --- |
| Formatting and whitespace | Passed |
| Workspace strict Clippy | Passed with default and all features |
| Workspace default test | 1,828 passed, 0 failed, 2 ignored |
| Workspace all-features test | 1,857 passed, 0 failed, 2 ignored |
| Profiling-only and Rapier-only all-target checks | Passed |
| Release | Default server and bot, Rapier example and combined profiling/Rapier server and example built |
| Managed release loopback | .NET 8.0.25, two offline connections, reconnect, reload/unload/load, stale handles, foreign-thread rejection and graceful exit |
| Deterministic behavior | Exact scheduler replay, ordered query results, equal packed bytes, and bit-equal solver fixtures passed. Full mixed-session equality is evaluated in the benchmark. |

Timed acceptance waits for the separate gameplay build/test processes.

## Gameplay handoff

Architecture changes and recovery commits are local. The gameplay worktree is separate.
At the observed gameplay revision `e423b04`, both sides touch `crates/sl-game/src/session.rs`,
`README.md`, `PLAN.md` and `STATUS.md`. Reconcile the runtime deadline and FPC history
edits with gameplay lifecycle edits when the final gameplay report is available. Run the
same clean-target feature and loopback checks on the integrated revision. Official Unity
client QA is required for the resulting combined build.
