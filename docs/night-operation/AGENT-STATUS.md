# Agent status — night operation

Snapshot: 2026-11-30T00:59 MSK. Run `20261130-005049-050`. All agents started from
`103520a5b217072f5c304801994ccc02b63dd9d6`. JSONL logs were empty at the snapshot,
while source files were being modified, so RUNNING is based on live processes and mtimes.

| Agent | PID (launcher / CLI) | Worktree | Branch | HEAD | Uncommitted work at snapshot |
|---|---|---|---|---|---|
| 01-runtime | 9572 / 7212 | `D:/SLRusted-night/01-runtime` | `night/01-runtime-opt` | `103520a` | scheduler engine/tests, worker-pool runtime/bench, `tick_runtime.rs` |
| 02-rapier | 9156 / 1988 | `D:/SLRusted-night/02-rapier` | `night/02-rapier-physics` | `103520a` | `dynamics.rs`, `dynamics/adaptive.rs` |
| 03-movement | 26820 / 9764 | `D:/SLRusted-night/03-movement` | `night/03-movement-hitbox` | `103520a` | `hitreg.rs`, `session/movement.rs`, `query_batch.rs` |
| 04-replication | 18876 / 26936 | `D:/SLRusted-night/04-replication` | `night/04-replication` | `103520a` | `mirror-proto/src/batch.rs`, `sl-net/src/world.rs` |
| 05-multirate | 15280 / 3092 | `D:/SLRusted-night/05-multirate` | `night/05-multi-rate` | `103520a` | `sl-multirate/src/clock.rs`, `deadlines.rs` |
| 06-scp-a | 16220 / 10628 | `D:/SLRusted-night/06-scp-a` | `night/06-scp-group-a` | `103520a` | `sl-proto/src/templates.rs` |
| 07-scp-b | 10084 / 26692 | `D:/SLRusted-night/07-scp-b` | `night/07-scp-group-b` | `103520a` | none yet (reading original source) |
| 08-items | 11184 / 9332 | `D:/SLRusted-night/08-items` | `night/08-scp-items` | `103520a` | SCP-127 firearms/session/tests, README/STATUS drafts |

Status legend: RUNNING (live process + recent file edits), COMMITTED (clean branch with a
new local commit), BLOCKED (explicit report or stopped process), INTEGRATED (merged here).

## Monitoring notes

- At 00:59 an agent-owned `cargo fmt --all -- --check` was running under the shared
  Cargo target. The supervisor did not start competing builds.
- No agent had produced `docs/night-operation/<agent>-REPORT.md` yet at the snapshot.
- No processes were terminated, no other worktree was modified.
