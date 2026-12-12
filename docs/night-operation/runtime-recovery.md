# Runtime recovery

Integration branch `integration/night-final-runtime-gameplay` started at supervisor checkpoint
`2877762`. Its runtime source baseline is `103520a`. The source worktrees are independent.

| Source | Preserved tip | Retained files |
|---|---|---|
| 01 runtime | `0a165a5` | Runtime and scheduler implementation, regression tests, benchmark and report |
| 02 Rapier | `f1431e7` | Adaptive backend code, tests in the modules and the untracked draft report |
| 03 movement | `7862e38` | Movement, hitbox and indexed queries, tests and report |
| 04 replication | `12becc0` | Batcher, late join, transport and FPC edits, tests and the untracked draft report |
| 05 multi-rate | `a9b4cbb` | Clock, timeline and timer edits, including the untracked `network_domain.rs` tests |

The three recovered tips contain only the inventoried source, tests and reports. The agent's
terminal summary for 05 is unrelated to the implementation. The 02 and 04 reports leave test
results pending. Validation in this worktree uses an initially empty
`D:/SLRusted-night/target-codex`, two Cargo build jobs, and temporary paths on D.

The separate gameplay worktree is awaiting its final report.
