# Round 5.2 gameplay parity and stabilization

## Executive summary

The owner reported that movement improved in the graphical client after Round 5.1. The FPC
implementation is preserved at local checkpoint `1620aee` on `integration/round45-final`. This
round fixes the PowerShell diagnostic launch, verifies original LCZ clock and SyncVar behavior,
and resolves room collider ownership through the Unity component key in current extracts.
The graphical LCZ timer report and full gameplay parity remain open.

## Defect resolution

### Diagnostic launcher

Windows PowerShell 5.1 treated redirected native stderr as `ErrorRecord`. The launcher's
`ErrorActionPreference=Stop` interrupted the parent pipeline with `NativeCommandError` after the
first trace. A command that wrote stdout, stderr, then stdout again reproduced the failure with
exit 1 before the fix. PowerShell 7 reached the final line with the same command.

The launcher treats the native process's stderr as text inside a scoped pipeline and returns its
exit code. `-LogPath` appends UTF-8 server output while it is displayed. The smoke fixture checks
Cyrillic, stdout after stderr, `Tee-Object`, and exact exit codes 0 and 101 in both PowerShell
editions. The stock `Tee-Object` in Windows PowerShell may select a different file encoding for
its own output. Use `-LogPath` for the UTF-8 capture.

```powershell
./tools/test-launcher.ps1
./Start-SLRusted.ps1 -Profile Recommended -Tickrate 120 -LogPath ./round52-trace.log
```

A loopback launch through Windows PowerShell 5.1 with the trace switches enabled accepted a
local protocol client, recorded repeated FPC and elevator interaction diagnostics, served a
Monitor snapshot and exited on the console `quit -y` command. Ctrl+C in an isolated console
was also checked in both PowerShell editions. The test game port was released after each exit.

### LCZ decontamination

The LabAPI oracle runs the 14.2.9 `disable`, `enable` and `force` commands on the isolated
reference dedicated server and records `NetworkTime`, Unity real time, round countdown state,
phase deadlines, dirty masks and actual initial and delta SyncVar bytes. `SLORACLE_DECONTAMINATION=1`
selects the delayed initial clock scenario. Add `SLORACLE_DECONTAMINATION_START=enabled` for the
initially enabled scenario. Output is written to the ignored `SLORACLE_OUT` directory.
The earlier [network audit](qa-network-round1.md) and [gameplay audit](qa-gameplay-round2.md)
describe the wire flags and the `ensure_started` fix that this comparison checks.

The original enabled countdown establishes `RoundStartTime` after round start. If LCZ is disabled
in the lobby, `RoundStartTime` remains zero until the first controller update after enabling.
Once set, disabling and enabling preserves the same start and phase deadline. The override is
dirty bit 4. The round start uses bit 1. Initial values appear in schema order.

| Native sequence | Samples | First and last nonzero `RoundStartTime` | First phase deadline |
| --- | ---: | ---: | ---: |
| Initially disabled, then enabled | 13 | 12.902146 s | 54.902146 s |
| Enabled from start | 10 | 8.731473 s | 50.731473 s |

Both traces replay against Rust. The tests compare exact initial and relevant command delta
bytes, including an override delta for an existing observer and current state in the spawn
payload when a client joins or reconnects after a toggle. The existing evacuation, lockdown,
effect and damage regression remains in place. These checks did not reproduce the reported visual
timer failure, so this round does not change `ensure_started`, reset the timer on enable, or
claim to fix the client. The matching dedicated-server assembly exposes the client hook's
signature and SyncVar binding. Its client implementation is absent from that build. The local
graphical client uses IL2CPP and was not run by the agent.

### Same-name collider owners

The audit found 640 resolved room identity references, 10 duplicate hierarchy paths, and no
missing or ambiguous templates. The 112 colliders under the duplicated paths previously relied
on the nearest object by position. In this asset snapshot the nearest owner agreed with the
actual owner for all 112. Current extracts carry the nearest ancestor NetworkIdentity component
key. Rust now resolves the keyed collider through its room instance and component key. Older data
can still use the existing placement lookup. The surface blast door regression exercises the
keyed path without nearest-position candidates.

The regenerated dataset contains 2,434 room collider references resolved by component key,
zero unmapped references and zero non-finite transforms detected by this audit. Regenerate
`mapgen.json`, `colliders.json`, `elevators.json` and `chopper.json` with the `colliders` extractor
target. The previous versions are in ignored `data/research/round52-before-extract`. Run
`python -I tools/asset-extract/integrity_report.py data/world` to reproduce the audit. It checks
room extracts. It does not check network behavior or track runtime collider reparenting.

## Independent Unity evidence

The [Round 5.1 report](round5-1-unity-parity.md) contains the previously captured horizontal
CharacterController runs and the 33 elevator panel assignments. Their exact collider checks and
the 2.5-second permission-gated Noclip behavior remain in the baseline. The new elevator capture
passed the same 33 panel ID and verification point checks on a second Unity map (seed 109992280). This doesn't
identify the cause of the reported red lock or exercise rendering, travel or late join.

`SLORACLE_FPC=1` captures the original FpcMotor running on a default Class-D server dummy.
It records state claims, actual Unity frame times, positions, velocity, move direction and
grounding. The Rust regression replays the same inputs and timestep sequence on the same
seed, including the teleport before a 1.5 m fall. The dummy's attempted crouch remained
`Walking`; the crouch-input interval therefore measures slow walking. The capture bypasses
packet dispatch and leaves client prediction and native correction delivery unobserved.

| Target TPS | Effective Hz | Walk / sprint max error (m) | Slow walk / stop max error (m) | Fall max error (m) |
| --- | ---: | ---: | ---: | ---: |
| 60 | 59.99 | 0.0685 / 0.0680 | 0.0600 / 0.0600 | 0.1639 |
| 120 | 119.98 | 0.0673 / 0.0669 | 0.0626 / 0.0615 | 0.0827 |
| 255 | 253.81 | 0.0640 / 0.0640 | 0.0615 / 0.0600 | 0.0600 |

The recorded and replayed grounding flags matched on every sampled frame. The fall fixture
keeps feeding the initial elevated target, and Rust emitted one correction per rate in that
phase. This does not establish a defect in the real client or in the current movement path.
Native and Rust movement across slopes, stairs, elevators, Noclip and dynamic effects still
needs paired inputs and output traces.

This round also adds `passive-pickups-v1.json`. The pickup oracle uses six original pickup
prefabs in controlled drops and tests with horizontal speed and spin. It records rigid body
parameters, transforms, velocities and sleep state at the explicit fixed physics step in a
separate Unity PhysicsScene. The fixture removes gameplay scripts and keeps the original
collider hierarchy and materials. Projectile, fuse, attachment initialization and replication
are outside this experiment.
The passive COM-15 sample passes through the floor, and the uninitialized attachment variant
has no corresponding passive Rust prototype. Both COM-15 cases are skipped. The other ten cases
compare Unity and Rapier at approximately 20 ms per step, using the captured initial pose and
velocities. The replay uses the extracted bodies with prefab mass instead of inventory item
weight, and maps the native non-discrete collision mode to Rapier CCD. Those are comparison
choices, separate from the Rust gameplay drop path.

```powershell
cargo run -p sl-physics --example unity_pickup_replay -- data/research/round52-reference/passive-pickups-v1.json data/world/colliders.json
```

| Passive prefab | Max error, drop (m) | Max error, speed and spin (m) |
| --- | ---: | ---: |
| Janitor keycard | 0.1608 | 0.1604 |
| Medkit | 0.0397 | 0.0634 |
| HE pickup | 0.0982 | 0.7709 |
| Flashbang pickup | 0.2049 | 0.3805 |
| SCP-018 pickup | 0.2751 | 0.8776 |

For example, the medkit drop ended 0.0027 m apart and slept at tick 46 in Unity and tick 56
in Rapier. The large spin and bounce errors remain unresolved. These measurements do not identify
whether the production difference originates in contact solving, inertia, CCD or another part of
the mapping. No solver or gameplay tuning is justified by this comparison alone.

## Interaction timing

The original Mirror installs network receive processing in Unity `EarlyUpdate` and send
processing in `PreLateUpdate`. `InteractionCoordinator.CmdServerInteract` validates its collider
and executes immediately when dispatched. That ordering does not support a blanket rule that
the motor has already applied a position received immediately before a command. Rust likewise
validates using the current authoritative position during the event drain. A paired running
interaction capture is still necessary to compare the frame boundary and actual refusal. No
interaction radius or authority changes were made.

## Verification

| Check | Passed | Failed | Ignored |
| --- | ---: | ---: | ---: |
| Round 5/5.1 baseline workspace | 1,990 | 0 | 3 |
| Final `cargo test --workspace --no-fail-fast` | 1,994 | 0 | 3 |
| Combined-feature server, network, worker pool, scheduler and physics | 337 | 0 | 1 |

`cargo fmt --all -- --check`, strict workspace and combined-feature Clippy, the Python integrity
smoke, release builds, and the LabAPI Oracle build passed. The workspace covered native SLForge
calls. The separately configured managed host and fixture passed lifecycle and callback tests,
the FFI smoke benchmark, and an integration test that changes damage in a real Rust session.
An intermediate workspace run failed to compile because an array in the new FPC diagnostic test
used the wrong formatting trait. The corrected test and the full workspace were rerun.

The three default ignored tests are live Central Server, the registry benchmark and manual UDP
connection-count stress. The full log contains 39 `skipped` messages for early-return tests,
which the test runner includes in its passed count. These cover the unbuilt LiteNet/Mirror
managed harness and its local vectors, absent protocol recording, older Oracle map, spawn,
hitbox, hazard and item fixtures, and optional managed SLForge fixture settings. The two
decontamination traces, the FPC dummy and both elevator snapshots had their fixtures and executed.
The native laboratory traces ran locally without an external service or a graphical client.

## Performance and long-run reliability

The short load pilots used seed 12345, one independent loopback protocol connection, four
seconds to settle and eight seconds of measurement. The test client applies the same follow
movement to its 100 or 200 server dummies. The first attempted pilot used two connections,
which the harness rejects with `--dummy-follow`. Those attempts generated no measurements.

| Pilot | Dummies | Observed gameplay TPS | Frame p95 / p99 (ms) | Gameplay p95 / p99 (ms) | Background cores before launch |
| --- | ---: | ---: | ---: | ---: | ---: |
| Round 4.5 at 60 | 100 | 59.9 | 8.192 / 11.584 | 11.584 / 11.584 | 1.453 |
| Round 5.2 at 60 | 100 | 60.0 | 8.192 / 8.192 | 8.192 / 11.584 | 1.015 |
| Round 4.5 at 120 | 100 | 117.2 | 11.584 / 11.584 | 11.584 / 11.584 | 0.453 |
| Round 5.2 at 120 | 100 | 120.0 | 5.792 / 5.792 | 5.792 / 8.192 | 1.124 |
| Round 5.2 experimental at 120 | 100 | 119.9 | 8.192 / 8.192 | 8.192 / 11.584 | 1.999 |
| Round 5.2 experimental at 255 | 200 | 87.4 | 16.384 / 16.384 | 16.384 / 16.384 | 1.967 |

Percentiles are histogram bucket upper bounds. The experimental runs exceeded the previous
1.5-core background allowance before launch. The 120 TPS pair differed by more than 0.5 cores
before launch. All rows are exploratory, including the 60 TPS pair, because they lack continuous
per-process background attribution and replicated pairs. They are unsuitable for accepting a
performance gain or regression. The 255 TPS setting remains experimental. The runs used one
protocol client and server dummies. Ending reliable queues ranged from 0 to 1,650 bytes across
these runs, with no reported poll errors and no undecodable bot messages.

The diagnostic build completed 100 cooperative map replacements in an empty private lobby at
60 requested TPS. Samples were taken 0.55 s after the door collider groups were ready. The
Monitor's independently scheduled snapshots sometimes still represented map construction.
Restricting to snapshots with a populated physics world kept 62 of 101 samples. Private Bytes
rose from 164.68 MiB at startup to 206.39 MiB at the end. Median Private Bytes were 201.29,
201.79, 205.76 and 203.41 MiB in loaded snapshots from cycles 20–39, 40–59, 60–79 and 80–99.
Median live Rust allocation was 153.03–153.42 MiB across those windows. End working set was
211.57 MiB. Pending requests, reliable queue bytes and packed replication cache remained zero
in the empty lobby. The late samples show no monotonic growth in this fixture. They do not prove
a plateau with active players or identify which allocator retained committed memory. The prior
dense overlapping-body limitation still applies.

A separate 65-second lifecycle run used four independent protocol sockets at 120 requested TPS.
It completed four map replacements and seven reconnects. All four clients stayed connected
outside the planned churn. There were no poll errors, duplicate spawns or stale objects.
The recovery sample had zero active connections, reliable queue bytes and pending requests.
This mixed lifecycle run did not measure long-run process memory with players.

## Release profiles and manifest

`Start-SLRusted.ps1` resolves the Round 5.2 release binaries under `target/round52/release`.
`Recommended` and `Safe` use the production build. `Performance` and `Experiment` use the
experimental build, while `Diagnostic` selects the build with profiler features. `Round45`
continues to use the preserved production binary in the original Round 4.5 release directory.
All six profiles passed a loopback start and cooperative stop using their existing presets. The
monitor uses the new release by default and has a `Round45` profile. An explicit `-DataPath`
can select a preserved reference dataset for a controlled comparison.

The local `data/research/round52-build-manifest.json` records the delivery checkpoint, worktree
status, executable and data file hashes, features, binary timestamps and configuration paths.
The release directories and original game data are outside Git. Existing user TOML files
were not edited.

## Remaining manual acceptance

1. With the graphical client, join before the round. Disable LCZ, start the round, then enable
   LCZ. Record the displayed time and video or screenshots of the first status change. Repeat with
   LCZ enabled at start, disable mid-countdown for 30 seconds, then re-enable. Compare both sequences
   on the reference server. A second client should join during disabled and after re-enable, then
   reconnect and repeat the check after a map change.
2. At Gate A, Gate B, the four LCZ lifts, the Nuke lifts, SCP-049 and Server Room, record the
   interior and exterior panel display before motion, while in transit and after arrival. Note
   the group, floor and seed, and compare the locks with `SLRUSTED_INTERACT_TRACE=1`. Repeat during
   late join. Check whether each failure occurs during moving, lock, reach or collider resolution.
3. Use a short `SLRUSTED_MOTOR_PACKET_TRACE=1` capture with the selected connection and run past a
   door, a stationary lift panel and an open locker. The trace's ordinal and dispatch timestamp
   are server values. Compare with the native timing before changing authoritative movement or
   interaction order. Check motion at 60, 120 and 255 requested TPS and record the actual rates.
4. On the same floor and wall, compare an actual spawned COM-15 with its default attachments and a
   spinning thrown medkit, then compare HE, Flashbang and SCP-018 in their active projectile forms.
   Observe impact timing and trajectory separately from client interpolation.
