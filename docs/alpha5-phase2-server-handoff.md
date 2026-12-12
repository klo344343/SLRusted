# Alpha 5: server candidate, 11 December 2026

**Not signed off as Phase 2 Server Complete.** This is an unpublished Windows candidate. Original client acceptance is a separate gate scheduled for December 13.

## What was integrated

Local branch `night/alpha5-phase2-server-20261211`, isolated worktree `D:\SLRusted-Phase2-night-20261210\alpha5-server-20261211`. Base: `fbbbfc4091a123434f98c5db7051d6ff7138ffd3` on `feature/scpsl-15.0-migration`. The user checkout, main, remote, tags and prior night worktrees were not modified.

| Local commit | Verified gameplay scope |
|---|---|
| `3fcbbc3` | Carried forward the previously tested change `79c51ad` exactly once: closed Gate A, starting overlaps, grapple yaw and spectator state. |
| `3e48770` | Fixed Standard chamber rotation under nonzero lag; rebind an exiting passenger's stored movement/yaw to the floor; steep door contact cannot lift an already grounded passenger instead of the walkable support. |
| `43fbb94` | Native ChaosCar settings: one bool byte + three little-endian floats (13 bytes). Current ready recipients, including the owner, receive the settings; malformed lengths and stale settings after role exit are rejected. |
| `e9e0bc8` | Strict SCP-173 viewer lifecycle: the last viewer leaves via role change and disconnect, with a second player connection in the fixture, a blink RPC and no fixture skip. |
| `d8f9c45` | Carry the exact victim's ragdoll-creation event/serial when the SCP-953 attacker goes away. No last-corpse lookup; per-recipient terminal ordering and live-join payload checked. |
| `f60e470` | A third client joins an active car: no cached settings/frame on Ready; subsequent settings and movement reached the driver, current observer, and new observer individually. |
| `f6695d6` | Loopback test clients now advertise the loaded schema version, not an unconditional 14.2.9. Assertions read the 15.0 owner-only spawn flags before the spectator data and require the complete RegularRestart payload. No server admission checks changed. |
| `d59b704` | The prefab regression requires 24 native Player components on 15.0 and 25 on 14.2.9 and checks FastRoundRestartController and its exact neighboring indices. |
| `7df372c` | Replaced the door-test tuple with named fields; geometry, sampling and assertions stayed identical. The real map reported 248 animated doors passable when open. |

## Direct tests

**16 distinct focused checks passed** on Windows against the real 15.0.0 schema and world data: two rotation timing checks; one rotated Gate A passenger/door/actual return-trip scenario; two ChaosCar tests; two SCP-173 tests; nine SCP-953 tests. In the Gate A reproducer, a player who had stopped on the landing initially moved upwards by 27.4 cm when a steep door face became the selected support. The fix passed the same positions and tolerances (6 cm, 0.02 degrees), without more player movement packets. The active third-client ChaosCar case is part of the same two tests, not a seventeenth check. This is not a stock-client visual test.

## Server blocker: an already-abandoned grapple on a fresh connection

A new client arriving during an active grapple gets the verified identity pair, then its own terminal messages. That does not cover a client arriving **after** the attacker has left. The native 15.0 new-connection serializer enumerates surviving simulators: for a terminal fate it records the simulator's root position and waypoint-relative rotation. The dedicated server freezes and retains that exact transform. Our detached fate queue does not own that physics state. The attachment point, drag parameters and articulated rigidbody poses are not represented in the current authoritative server state or the 15.0 role export. A corpse position or last camera yaw is not a valid replacement.

Narrow next experiment: record the simulator serial, fate, root position, rotation and waypoint from one isolated 15.0 dedicated-server grapple at release and after freeze. Compare the join snapshot before and after the attacker leaves. Use that trace to implement and test the missing authoritative pose/lifetime; do not mark the active-join regression as a post-abandonment pass.

## Acceptance and artifacts

| Gate | Result |
|---|---|
| Full frozen Windows workspace, first run (`f60e470`) | **Not green:** 217 harness summaries; libtest reported **2,185 passed, 11 failed, 4 ignored**. There were also **41 explicit skip/fixture warning lines** during this run. They are not 41 additional verified tests, nor a reliable count of distinct silently-returned checks. |
| Targeted reruns, not another full run | Nine of the eleven first-run failures now pass: three sl-bot cases, four server-smoke scenarios, hot reload during a round, and Player template serialization. A new per-schema version test also passed. Two smoke cases initially still failed after fixing the version; the original 15.0 owner-only flags and RegularRestart payload were then asserted and both re-ran green. **No second full workspace run is claimed.** |
| Remaining failing acceptance gates | The strict release preflight cannot find the 15.0 oracle suite (first failure: `data/oracle/extended.json`). Of 23 JSON paths in that preflight, 13 are physically present under the expected data root; oracle items/spawns, elevator and decontamination traces are among those absent. The release replay is missing separately. An authentic 15.0 hitbox capture exists separately; that does not supply the other oracles. The locker curve regression also lacks an appropriate 15.0 Unity trace. The available older trace explicitly identifies itself as **14.2.9**, and was not substituted. |
| Whole-workspace strict Clippy and fmt | **Both passed**: `cargo clippy --frozen --workspace --all-targets --jobs 2 -- -D warnings` and `cargo fmt --all -- --check`. The previously reported tuple lint was fixed without suppressing a warning or changing a pass threshold; the affected strict door test passed against 248 animated doors. |
| Windows x64 release and entry point | **Built and run.** The final EXE embeds `7df372c831f3e903ba7388e2e356e1cf9187a6cb` and is 19,532,288 bytes. `Start-SLRusted.ps1` with `-Offline -Tickrate 120` loaded the actual 15.0.0 schema (347 networked templates), listened only on loopback at configured tickrate 120, and cleanly accepted `quit` (exit 0). This does not claim measured sustained 120 TPS under load. |
| Linux | **Not built or tested for this revision**: the authorized existing physical D: Cargo cache has no compatible Linux target. No extra target/toolchain was created and no previous binary was relabelled. |

Windows EXE SHA-256: `c52854e92b11ea85b8635fffd93c9d1f2203dfe3fe0c2595444955e536a75ba5`.
Local candidate files: `D:\SLRusted-Phase2-night-20261210\alpha5-server-artifacts-20261211`.
Raw local evidence (not part of the Windows handoff): `D:\SLRusted-final-gameplay\target\tmp\alpha5-server-20261211`, files `07-*` (first workspace), `08a-*` through `08f-*` (reruns), `10a-*` through `10c-*` (door/Clippy/fmt), `11-*` (final build), `12-*` (offline startup).


## Reproduce

Use the repository-pinned Rust toolchain, the same compatible Cargo cache on D:, `--jobs 2` and actual 15.0 fixtures. Do not copy 14.2.9 recordings into a 15.0 acceptance run. The data and original game assemblies are not bundled.

```powershell
$env:CARGO_TARGET_DIR = 'D:\SLRusted-final-gameplay\target'
$env:SLRUSTED_STRICT_FIXTURES = '1'
$env:SLRUSTED_TEST_DATA = (Resolve-Path .\data).Path
$env:SL_MANAGED = 'D:\SLRusted-alpha3\AppData\development\migration15\oracle15-server\SCPSL_Data\Managed'
cargo test --frozen --jobs 2 -p sl-game --lib standard_rotation
cargo test --frozen --jobs 2 -p sl-game --test elevator_physics passenger_enters_after_the_door_opens_and_exits_at_surface
cargo test --frozen --jobs 2 -p sl-game --test loadout_commands chaoscar
cargo test --frozen --jobs 2 -p sl-game --test scp173
cargo test --frozen --jobs 2 -p sl-game --test scp953
cargo test --frozen --workspace --jobs 2 --no-fail-fast -- --test-threads=2 --nocapture
cargo clippy --frozen --workspace --all-targets --jobs 2 -- -D warnings
cargo fmt --all -- --check
```

For the stock client's **2026-12-13** run, see [CLIENT_QA_REQUIRED](../CLIENT_QA_REQUIRED.md): camera and intro, appearance/audio, the moving cabin and car and a visible reconnect. Client QA cannot replace the strict server checks or the missing post-abandonment state.
