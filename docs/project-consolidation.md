# Project consolidation: evidence ledger

**Scope: development-branch integration, not production acceptance.** Snapshot: 2026-12-03,
`integration/round45-final` at `41320c56ea8d1650ee275b037239670b7d83e4ba`.
The separate candidate worktree is `D:/SLRusted-night/19-consolidation`, branch
`codex/project-consolidation`. Do not infer production acceptance from this snapshot.

## Git inventory

Local `main` is `2b0d15adb3f6d139703e8e20e2350825ca0fcbf5`, the merge base
and an ancestor of the candidate. `git rev-list --left-right --count` reports
0/725 commits, and the merge-base diff reports 575 files, 113072 insertions and
2800 deletions. The baseline is therefore an integration candidate, not an
instruction to merge without review. The remote `main` was checked separately below.

All registered worktrees were inspected with `git status --porcelain`. Dirty
trees include the original checkout, `09-supervisor`, `18-round45-final`,
`round4-monitor`, `round4-runtime-bench-base`, and `round4-simulation`.
Their contents are user-owned and were not modified. The monitor and simulation
changes were checked against the snapshots described below.

Local branches were compared against the integration HEAD with both ancestry and
`git cherry`. Most have no unique patch according to `git cherry`; this is not
proof that later edits preserve every behavior. Exceptions include
`arch/round2-09-adaptive-physics` (3), `codex/round2-worker-hardening` (1), and
`night/01-runtime-opt`, `night/02-rapier-physics`, `night/03-movement-hitbox`,
`night/04-replication`, `night/05-multi-rate` (2/1/1/1/1). These counts include
documentation and changes that may have been rewritten. The worker-hardening
commit has a counterpart `d739976` in the candidate; patch IDs for the worker
runtime and test files are identical. Full commit patch IDs differ and the worker
file has subsequently evolved, so a behavioral review is still needed.
The adaptive-physics branch explicitly marked its implementation
`NOT_READY_FOR_INTEGRATION`. Do not cherry-pick these changes automatically.
Review each commit against current code and tests, including conflicts and regressions.

### Follow-up on non-equivalent branch patches

| Branch | Comparison and disposition |
| --- | --- |
| `codex/round2-worker-hardening` | Worker-runtime and audit-test patch IDs match integrated `d739976`; documentation differs. Already integrated in that scope; later worker changes still need review. |
| `arch/round2-09-adaptive-physics` | Three unique commits include an alternate adaptive rate/backend runtime; its own report says `NOT_READY_FOR_INTEGRATION`. Experimental, do not port wholesale. Current backend selection and deadline policy have evolved. |
| `night/01-runtime-opt` | Scheduler completion scratch and inheritance fast path exist in current `sl-scheduler/src/engine.rs`; `total_workers`, `ExecutionGuard` and scoped barrier exist in live runtime. Integrated and subsequently evolved; no isolated speed claim. |
| `night/02-rapier-physics` | Current `dynamics/adaptive.rs` contains per-backend costs, `ParallelSlower`, guard tests and live frame deadline integration. The old draft report itself had pending checks. Superseded/evolved; do not overwrite current physics. |
| `night/03-movement-hitbox` | Motor offset reuse and indexed-query execution are integrated. Historical shot-wide `TargetPoseCache` is not present: defer this unproven optimization rather than restore it. |
| `night/04-replication` | Current FPC reservation and Batcher prefix reuse exist; late-join replication has evolved. The old `merge_buffers` free list is absent: defer the unmeasured optimization, including its retained-memory cost. Adaptive spawn pacing remains blocked on message ordering. |
| `night/05-multi-rate` | Network clock and `PhaseLocked` schedule exist in current `sl-multirate/src/clock.rs`; subsequent runtime clock work supersedes this checkpoint. Retain current code. |

More specific checks: current worker pool contains `ExecutionGuard`,
`SubmissionCompletion::Barrier` and `ScopeFinish`, and current indexed query path
uses `execute_impl` with validation tests. The historical shot-wide pose cache and
LiteNet reliable merged-buffer free list were not found under their original names;
both are deferred, unaccepted optimization candidates rather than missing features.
Current hit registration calls `current_pose` in its ray path, rather than the old
`TargetPoseCache`, and the old reliable-channel `merge_buffers` field is absent.
They are unported optimization candidates, not known missing gameplay fixes. Do not
port without fresh semantic and memory-lifecycle review: hit/death can invalidate a
pose, and retained buffers affect memory. The later Round 4 report separately rejected
its own hitreg/ballistics alternatives; it does not by itself prove the same verdict
for this earlier patch. The old Batcher header reuse is present; FPC reservation uses
newer receiver-aware accounting.

The monitor dirty tree's complete tracked diff has the same stable patch ID as
`1b44c79`, an ancestor of the candidate. Differences from current files reflect later
commits including `0139a9a`, `e0335a3`, `65cea86` and `ee19c29`; do not reapply.
The simulation tracked diff has the same patch ID as ancestor `6b09717` restricted
to the three tracked files, and both formerly untracked files have identical blob
hashes to that commit. Later physics commits changed `dynamics.rs`; do not overwrite.
The supervisor dirty file is a historical performance appendix; the runtime bench
tree changes synthetic movement and wire fingerprinting. Preserve both; neither is
an automatic production patch.

## Architecture and decisions

The owner thread owns `Session`, `World`, authoritative mutation and synchronous
plugin events. Scoped preparation uses the worker pool; result validation and ordered
commit remain on the owner. Mirror replication builds on LiteNetLib. The optional
network thread owns transport and uses bounded handoff queues. Rapier is the physics
backend; parallel Rapier and network threading are build-time opt-ins. The scheduler,
multi-rate clocks and CPU reservations are present, but reservation accounting is not
measured phase-aware CPU sharing. Monitor exposes telemetry; extractor, oracle and
replay tools provide local evidence, not proof of client rendering parity.

Default Cargo features are empty, and `configs/round45-recommended.toml` specifies
sequential runtime, zero workers and zero Rapier workers. Network threading is
accepted for integrated testing only. Parallel preparation and `rapier-parallel`
remain experimental. Adaptive Fixed is disabled and rejected on existing evidence;
the separate adaptive-physics branch is not ready. Existing benchmark conclusions
and limitations are in `round45-final-report.md`; synthetic clients do not establish
100-human capacity. No new performance benchmark is claimed here.

SLForge has an optional in-process CLR host, synchronous C ABI, minimal Game API,
generational handles, services, lifecycle commands and a limited event set. The Game
API is gated to safe owner-thread contexts. LabAPI/EXILED adapters and complete game
events are not implemented. See `slforge-real-plugin-compatibility.md` and the
Round 2 SLForge report; historical architecture documents may contain stale ABI claims.

## Distribution boundary

`.gitignore` excludes `data/`, translations, local config, game-derived vectors,
archives, decompilations and build output. A tracked-path name scan found no `data/`,
DLL/EXE, decompilation, root config, translation or ZIP paths. This is not a content,
history, license or secret audit. Reference captures, local assets, assemblies,
release binaries, logs and user configs must remain local. Dependency licensing and
the complete Git history remain to be reviewed before distribution.

On 2026-12-03 `git ls-remote origin refs/heads/main` returned the same
`2b0d15adb3f6d139703e8e20e2350825ca0fcbf5` as local `main`. A path-name scan of
objects reachable from local refs found no paths matching `data/`, `Translations/`,
`*.decompiled/`, or DLL/EXE/ZIP/7z suffixes; it is not a binary-content, secret,
unreachable-object or complete license audit. `cargo metadata --locked` reports
364 resolved packages across all targets. Declared licenses include CDLA-Permissive-2.0
for `webpki-roots`, conjunctive Apache-2.0 AND ISC for `ring`, and a choice including
LGPL for `r-efi`; package metadata is not a redistribution-compliance review.
The normal Windows server dependency tree includes `webpki-roots` through
`ureq`/`sl-auth` and `ring` through `rustls`. `r-efi` was not in the queried
Windows `slrusted` normal dependency tree; all-target metadata alone does not imply
it is shipped. Notices, exact selected license alternatives and bundled .NET/runtime
components still need inspection.
The host-target `cargo tree -p slrusted -e normal` resolves 215 distinct named
package/version entries including proc macros. Declared expressions include MIT,
Apache-2.0, Unicode-3.0, BSD, ISC, Zlib, Unlicense, 0BSD and CDLA-Permissive-2.0;
conjunctive terms must be met together, while an `OR` offers a stated choice. This
metadata inventory is not verification of the full text or every bundled artifact.
The repository declares `MIT OR Apache-2.0` in workspace metadata, but the tracked
tree has no root LICENSE or third-party NOTICE files. A local development branch can
retain this as an explicit publication blocker; it does not establish a right to
redistribute the game, derived assets, or original assemblies. Before publishing,
the owner must confirm project licensing and supply applicable license texts and
third-party notices, review bundled native/.NET components and game EULA terms, and
perform a dedicated content and secret audit. The scans here cannot certify that.

A read-only `git cat-file --batch` scan covered 4,787 named blobs reachable from
local refs, skipping no blobs above its 4 MB scan limit. It found zero blobs matching
PEM/OpenSSH private-key headers or a narrow assignment pattern for a Central Server
master key. Only counts were printed. These two patterns cannot identify all secrets,
game-derived content, archives with unusual names or unreachable Git objects.

## Remaining work

This document records Git and architecture evidence. The complete gameplay matrix,
license-notice review and exhaustive secret/content verification remain open; their
limits are distinct from readiness for a local development branch. An isolated default
Release build of server, Monitor and bot passed, as did the `door-damage-restart`
protocol scenario with local extracted data; this also checks startup and join.
Structured loopback telemetry returned a snapshot; optional feature compilation and
several runtime-mode smokes are recorded in `main-integration-plan.md`.
`cargo fmt --all -- --check`, strict workspace Clippy and workspace tests passed,
subject to the fixture limitations in that plan. No graphical client was launched.
This is not evidence of production readiness or permission to merge/push.
