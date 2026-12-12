# Round 5.6 gameplay correction candidate — 2026-12-03

## Local review status

Commit `647b7db` preserves this isolated candidate. The
archive's SCP-018 changes were removed because the predicted out-of-bounds flag was used to
despawn the projectile, causing the existing fuse/explosion regression to fail.
The 14.2.9 `Scp018Physics.ServerUpdatePrediction` uses the flag to stop predicting;
waypoint zero is not equivalent to `RelativePosition.OutOfRange`. The arbitrary
prediction cap and minimum step were also not retained without native parity evidence.
The source archive remains unchanged. Regenerate local `data/world/roles.json` using
the roles extractor before testing Environmental Mimicry; never commit that data.
Local follow-up also rejects trailing mimicry command bytes and invalid environmental
sequence indices, and names the point RPC variants using the schema values. The native
recorder compares `Stopwatch.Elapsed.Seconds` as a whole-second component; its boundary
is covered by local unit tests. Multiple stored attack footprints and full packet,
consent, lifecycle and stock-client behavior still require differential verification.

The regenerated roles extraction contains the Environmental Mimicry sequence count;
the data-dependent regression verifies it and asks for regeneration when absent.
The 569 passing `sl-game` library tests and the affected SCP integration suites were
run during review; the SCP-018 fuse regression failed with the archive patch and passed
after that patch was removed. These results do not replace a final workspace run after
all review edits. The four extractor unit tests passed.

After the final mimicry validation edits, six focused mimicry library tests passed,
strict workspace Clippy passed, and the isolated Release server passed the offline
`door-damage-restart` and `late-join-reconnect` protocol scenarios. The integration
test for trailing Environmental Mimicry command bytes passed through the session
handler with regenerated local fixtures. All 15 SCP-939 integration tests passed.
The graphical client and live voice recording remain open.

On 2026-12-04 the workspace run with the regenerated roles, native harness and local
protocol recording exited 0. Cargo reported 2,014 passed, 0 failed and 3 ignored across
208 suites. Five tests logged fixture-related early returns and were counted as passes.
Four of those passed when rerun separately with the local .NET host and fixture plugin.
The legacy managed ABI fixture was unavailable during that run. It later passed
separately with the synthetic fixture built by `slforge/tests/run-inprocess.ps1`.
Silent early returns are possible, so the workspace tally does not establish an exact
count of exercised assertions.

The inspection snapshot for a newly connected observer still needs direct evidence.
The assembly confirms the bool RPC on state changes and the client-side spectator
cache, which by themselves do not establish that the candidate's late-join snapshot
matches the original server.

Local Windows Release build: `D:/SLRusted-night/20-round56-release/release/slrusted.exe`.
SHA-256: `19E13061DA4124D401584B2212D64BD4FDB090271879FC5BC415FB6503100AF4`.
The build uses default features and base commit `f5a4fb9` with the Round 5.6 review changes.

Base: supplied `SLRusted-review-2026-12-03-final.zip` source snapshot. Target: SCP:SL 14.2.9. Reference: supplied 14.2.8 client/server decompilation, with 14.1.3 available for historical comparison. The 14.2.9 dedicated-server data was supplied; its assembly and Unity assets were not fully re-extracted or decompiled in this environment. No official game binaries, decompiled source or newly generated game data are included.

## Implementation and remaining gaps

| Area | Candidate change | Remaining verification / work |
|---|---|---|
| SCP-939 | Server-authorized mimicry recording grants after recent damage and eligible death; consent and mute validation, acknowledgement and revocation; transmitter stop; mimic point placement/removal/distance/late join; environmental mimicry command and cooldown; surface and firearm ripples. Audio remains client-side; existing voice forwarding is retained. | Actual recording/playback, spectators, privacy changes, and payloads need stock-client tests. Footstep and pickup collision ripple triggers are not ported. Other local ripple effects need client verification. Environmental mimicry needs regenerated roles.json. |
| SCP-3114 | Reject item selection while undisguised; recheck interaction restrictions before completion of pending pickup/toy searches; fail closed if role state missing. | Test disguised primary/secondary actions, holstering, pickup and role transitions. No claim of full inventory parity. |
| SCP-106 | Correct PocketCorroding activation from RA/effect path; capture location, 1.5 m entrance offset, non-teleport intensity 106; lifecycle cleanup on role changes, death, disconnect, effect removal; use simulation clock and one damage tick per update; track last known room. | Test entry, escape, death, cancellation, fog and item behavior with real map and client. |
| SCP-018 | Archive changes rejected; current worktree retains the prior implementation. | Quantitative PhysX/Rapier trajectory discrepancy and safe handling of zero-distance contacts remain open. |
| Elevators | Diagnostic expected panel material based on phase, direction and target door locks; interaction trace and phase tests. | Existing SyncVar replication retained. Actual client panel rendering and lock display are not fixed or confirmed by diagnostic alone. |
| LCZ | Expose expected gas hook state and extend existing override tests; retain stock-client countdown/audio and existing lock/phase SyncVars. | No client-side gas/audio/visual change proven. Check start, cancel, resume, forced and late join against official client. |
| SCP-079 | Keep AP at zero while signal is lost; reject Tesla and zone blackout during lockout. Regression test. | Other ability parity remains unverified. |
| Firearms | Replay active inspect state to new clients, reject repeated inspect start, cancel inspection when item usage becomes blocked. | Full weapon animator/attachment/event parity remains unverified. |

## Verification reported by the archive author

- Source-level comparison of the touched behavior and native counterparts.
- `git diff --check` (CRLF-aware) and `python -m py_compile tools/asset-extract/roles.py`.
- Patch application and archive integrity checks (see delivery notes).
- Rust compilation, formatting, Clippy, automated Rust tests, generated fixture tests, server smoke and original-client QA were **not run**. No Rust toolchain, .NET or Unity extraction dependencies are available in this environment. This is a source candidate, not a release or a claim that the eight systems are complete. No commit/push/merge to the original repository.

## Required local checks

From the project's root with the usual locally generated data and the 14.2.9 installation:

```powershell
$SL = 'C:/Program Files (x86)/Steam/steamapps/common/SCP Secret Laboratory Dedicated Server/SCPSL_Data'
& tools/asset-extract/.venv/Scripts/python.exe -I tools/asset-extract/extract.py $SL data/world roles
cargo fmt --all
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --jobs 1
cargo build --release -p slrusted
```

Use a separate branch/worktree. Confirm the executable used by the launch script is the candidate build; the historical Recommended profile may select a Round 5.3 binary. Verify the client with the scenarios above, including the 939 consent settings, spectating and late joining. Missing or stale fixtures must not be interpreted as passing gameplay parity. Do not deploy until the compile/test gates and real-client QA pass.
