# Integration matrix

Baseline for all branches: `103520a5b217072f5c304801994ccc02b63dd9d6`.
Integration branch: `integration/night-final-runtime-gameplay`.

| Agent branch | Scope | Owned files (observed) | Expected conflicts | State |
|---|---|---|---|---|
| `night/01-runtime-opt` | worker pool, scheduler, dispatch budgets | `sl-worker-pool/src/runtime.rs`, `sl-scheduler/src/engine.rs`, `slrusted/src/tick_runtime.rs` | `tick_runtime.rs` with 02/03/04/05; scheduler with 05 | NOT MERGED (uncommitted) |
| `night/02-rapier-physics` | adaptive Rapier p99, CCD/kinematic fallback | `sl-physics/src/dynamics.rs`, `dynamics/adaptive.rs` | `sl-physics` with 03; runtime budgets with 01 | NOT MERGED (uncommitted) |
| `night/03-movement-hitbox` | motor sweep/vertical step, hitbox preparation | `sl-game/src/session/{movement,hitreg}.rs`, `sl-physics/src/query_batch.rs` | `sl-physics` with 02; `tick_runtime` with 01; gameplay with 06/07/08 | NOT MERGED (uncommitted) |
| `night/04-replication` | batching, late join, spawn budget | `mirror-proto/src/batch.rs`, `sl-net/src/world.rs` | `world.rs` serialization with 03/06/07/08 | NOT MERGED (uncommitted) |
| `night/05-multi-rate` | clocks, deadlines, rate separation | `sl-multirate/src/{clock,deadlines}.rs` | scheduler/runtime contracts with 01; `tick_runtime` with all runtime agents | NOT MERGED (uncommitted) |
| `night/06-scp-group-a` | 049/049-2, 096, 106 | `sl-proto/src/templates.rs` (first edits) | `sl-game` with 03/07/08; templates with 07 | NOT MERGED (uncommitted) |
| `night/07-scp-group-b` | 173, 939, 079, 3114 | none yet | `sl-game` with 03/06/08 | NOT MERGED (no edits yet) |
| `night/08-scp-items` | SCP-018/244/127, item effects and lifecycle | `sl-game/src/firearms/{mod,scp127}.rs`, `session.rs`, tests, README/STATUS | `session.rs` with 03/06/07; docs with supervisor | NOT MERGED (uncommitted) |

## Rules for merge

- Merge only after a branch is clean, committed and its report exists.
- Review each commit's diff for owner-thread mutations, fixed simulation step, protocol order,
  SLForge synchronous contracts and single CPU budget before merging.
- Keep opt-in/experimental features disabled by default.
- Resolve conflicts only where both sides are understood; otherwise leave both branches
  intact and document the exact conflict in `REMAINING-BLOCKERS.md`.
