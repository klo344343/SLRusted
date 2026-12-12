# Main integration plan

Candidate: `codex/project-consolidation`, based on `41320c56ea8d1650ee275b037239670b7d83e4ba`.
`main` remains unchanged. The owner defines main as the shared development baseline;
this is not a production-release or full gameplay-parity decision.

## Readiness decision

The baseline contains the integrated server, SLForge Stage 1, Monitor, test and
diagnostic tools. Sequential is the conservative default, and experimental execution
remains opt-in. The dirty Monitor/simulation snapshots are already integrated;
`TargetPoseCache`, reliable-buffer recycling and alternate adaptive physics are deferred
experiments, not required transfers. The fixture-backed workspace run completed as
recorded below. This supports a local development baseline, subject to the stated
verification limits. Full gameplay coverage, client
acceptance, PhysX parity and release licensing remain subsequent work; merge and push
still require a separate owner instruction.

1. Review the unique patch branches and the dirty monitor/simulation worktrees listed
   in `project-consolidation.md`, including merge-base diffs, current call sites,
   tests, rejected experiments and conflicts. Record each decision before applying it.
2. Audit tracked content, history and dependency licenses; retain local generated data,
   captures, user configuration, original assemblies and binaries outside Git.
3. Keep the scoped gameplay matrix and client-only verification gaps current; full
   mechanic-by-mechanic parity is subsequent development, not a local-main gate.
4. Build the ordinary server, Monitor and tooling in an isolated target; verify optional
   feature combinations, workspace formatting, strict Clippy and tests. Record skips.
5. On isolated ports and configuration, test server startup, protocol join, telemetry,
   shutdown and relevant runtime modes. No real client is started by the agent.
6. Publish a manifest with source revision, feature flags, commands, binary hashes,
   local data requirements and observed results. Preserve existing release artifacts
   and leave the launcher's Recommended selection untouched.
7. Ask the owner for a separate decision on merging into `main`; never push implicitly.

The independent candidate checks and remaining limits are recorded below. A scoped
unresolved gameplay question or publication restriction is not, by itself, a reason
to block the owner from selecting this as the local development baseline.

## Fresh default build

`cargo build --release --locked -p slrusted -p sl-monitor -p sl-bot --target-dir
D:/SLRusted-night/19-consolidation-target` passed on 2026-12-03. No optional features
were enabled. The local artifacts are in `D:/SLRusted-night/19-consolidation-target/release`:

| Artifact | SHA-256 |
| --- | --- |
| `slrusted.exe` | `45B2523910B0CB64C0DB9037024E72D1A717B411C3851F3C97393174143E3A47` |
| `sl-monitor.exe` | `EF2B1BB6A4E8855321C9B0FE1F9D4CCAE6A292626DBBB0CEB52322461374B68E` |
| `sl-bot.exe` | `3DDF430127D3E885BE8E62C167B2F26B19BB1C4FB9A3D48B27B28668D6D5725A` |

The bot ran `door-damage-restart.toml` against this server and the local Round 5.5
data: all 18 steps passed, including startup, join and restart. This is a private
offline protocol smoke, not a Unity client or full gameplay acceptance. Recommended
was not changed. A second isolated run exposed `/v1/snapshot` over loopback and
returned a structured snapshot while the same scenario completed and shut down.
This checks endpoint availability, not every Monitor field or its visual interface.
`cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked
--target-dir D:/SLRusted-night/19-consolidation-target -- -D warnings` passed.
`cargo check --locked -p slrusted --all-targets` also passed with all of
`network-thread-experiment,round4-runtime-experiment,round4-pool-experiment,rapier-parallel,adaptive-fixed-experiment,phase-aware-cpu-experiment,physics-profiler,profiling`.
This establishes compilation of that combination only, not runtime acceptance.
`cargo test --workspace --locked --jobs 2 --target-dir
D:/SLRusted-night/19-consolidation-target` completed with exit code 0 on 2026-12-03.
This new worktree has no local `data/`; tests with early returns for missing optional
fixtures may be counted as passed. The truncated tool output does not establish an
accurate total of passed or skipped tests.

A separate opt-in Release build with `network-thread-experiment`,
`round4-runtime-experiment`, `round4-pool-experiment` and `rapier-parallel`
is at `D:/SLRusted-night/19-consolidation-feature-target/release/slrusted.exe`.
SHA-256: `0C6E6E7FE417CED33B0177BB02B4AC11827E873B07C1B9B36FB1F22751FECCBA`.
The same offline join/door/damage/restart scenario passed on this binary. Network
threading is selected at build time; a successful smoke is not production acceptance
or evidence that parallel Rapier was active.
Using temporary scenario configurations, `auto`, `fixed` and `bounded_hybrid` with
two requested workers and zero Rapier workers each passed the same scenario. This
checks startup and basic behavior in those configurations, not worker utilization,
parallel gameplay correctness under load, or performance.

With the locally installed .NET host and Round 5.5 managed fixture, the separate
`slforge-inprocess` library test binary reported 22 passed and zero failed. One of
those 22 returns early because the optional legacy managed ABI fixture was not
configured; 21 exercised their test bodies. This supplements, but does not prove,
LabAPI or EXILED compatibility.

For the fixture-backed workspace rerun, local schema, world, oracle and selected
research traces were copied under ignored `data/`, and local mirror/auth vectors and
the LiteNet harness were placed in their ignored paths. The first attempt failed two
interop tests because `SL_MANAGED` was unset; the corrected run supplied the installed
Dedicated Server managed directory and exited 0: 2003 reported passed, 0 failed,
3 ignored across 208 test suites. Six tests explicitly reported fixture-related early
returns: four managed-host tests, one managed-session damage test, and one local
protocol recording test. Thus at most 1997 of the reported passed tests exercised
their bodies; some tests use silent early returns, so the exact count actually executed
cannot be established from the harness output. No graphical client was started.
The managed-session damage test and the repeated SLForge host-restart test were then
rerun separately with the local managed fixture: 1/1 passed in each invocation.
The separate 21-body `slforge-inprocess` run above also exercises three managed-host
tests that returned early in the workspace run; it does not supply the legacy fixture.
After copying the existing local protocol recording into ignored `target/`, the replay
test ran separately and passed 1/1. Of the six explicitly reported early returns, only
the legacy ABI test still lacks its fixture; possible silent returns remain uncounted.

## Proposed integration and rollback after explicit approval

This is conditional on reviewing the current checks and rechecking remote and local
state. The consolidation documents are committed on the candidate; subsequent
verification updates must also be committed before integration.

1. Record `git status --short --branch`, candidate HEAD, local `main` and
   `git ls-remote origin refs/heads/main`. Confirm the owner-selected worktree is
   clean and that local and remote `main` still equal the recorded base.
2. Verify `git merge-base --is-ancestor main codex/project-consolidation` and
   review `git diff --stat main..codex/project-consolidation`, full sensitive-path
   and license findings, release manifest and unresolved client risks.
3. Before any approved fast-forward, preserve the old SHA in a local backup branch
   (for example `backup/main-before-consolidation`, after checking that name is free).
4. With the owner in control of the main checkout, use
   `git merge --ff-only codex/project-consolidation`. Stop if it cannot fast-forward;
   do not reset, rebase or force an unexpected state. Pushing remains a separate decision.
5. To undo a published integration, prepare and review a revert of the actual integrated
   changes rather than rewriting shared history. Before publication the recorded backup
   branch preserves the former base; any movement of `main` back to it needs a separate
   owner decision and must not discard new work.
