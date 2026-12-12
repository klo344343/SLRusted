# Round 5.3 gameplay restoration and client parity

## A. Fixed defects

An activated HE or flashbang on Rapier waited up to 250 ms for its first motion RPC. The spawn
carried sequence zero, then Rust set the next deadline to `spawn + 0.25 s`. Native 14.2.9
`PickupStandardPhysics.UpdateServer` schedules the first active update immediately and starts
the 250 ms interval from that send. The native pickup implementation in 14.1.3 and 14.2.8 uses
the same order. Rust now shares that initialization between normal pickups and projectiles.

In `rapier_projectiles_use_one_solver_and_he_pushes_only_uncovered_pickups`, a flashbang launches
at `t=5.000`. Round 5.2 fails the assertion for a motion RPC at `5.020`. Round 5.3 receives that
RPC and still suppresses another at `5.150`. Both assertions inspect packets emitted by the Mirror
server. The independent native gameplay probe observed initial sequence zero (next counter one)
and a nonzero deadline within the first update for all six cases. In the retained fixture the
first send was scheduled 4.70 ms after HE spawn and 5.89 ms after flashbang spawn. The fix changes
transmission timing. The underlying trajectory differences are measured in section D.

After an authorized exit from Noclip in air, the native motor can still enter the grounded
branch for one frame. It rebases to the received position, moves at the native stick-to-ground
speed (−10 m/s), detects the missing floor and clears the vertical component. Gravity starts in
the following update. Rust applied half a frame of gravity immediately and omitted the first
stick step. The regression fixture measured 0.002724 m of downward motion before the fix at
60 TPS. After the fix it matches the native 0.1667 m step within 2 mm. The next update resumes
ordinary gravity. The regression also verifies an override for an illegal claim after permission
revocation. The change applies to an authorized recent Noclip rebase with retained grounding.

Fresh fixtures also exposed two test setup defects. The room test now compares native
`RoomName`, `FacilityZone`, and `RoomShape` by their schema values. The host test decodes the
native server's configured pastebin and capacity, random salt, and startup clock before checking
the complete replicated component bytes. Seed 12345 matches all three room classifications on
the 101 rooms. Both tests reproduced their failures with the old setup and passed with the correction.

## B. Reference versions and isolation

The 14.1.3 reconstruction in `D:/SCP14/SCPSL-Unity` and 14.2.8 reconstruction in
`D:/SCP14/1428/SCP-Secret-Laboratory-Decompilation` were read locally. Their LCZ clock, phase loop,
motion update cadence, and elevator panel lock inputs guided the comparison. The reconstructions
differ in the client-side LCZ timer and visual hooks. The 14.2.9 dedicated assembly confirms
server-side control flow and generated serializers. Its client rendering hooks are stripped.

LabAPI Oracle ran in the existing isolated dedicated copy under `data/research/round51-oracle`,
bound to loopback with offline authentication and query disabled. The new native output records
game version `14.2.9`. The gameplay pickup trace also records Unity `6000.0.43f1`. Ports 47951
and 47963–47965 used isolated configuration folders. Original binaries, main configuration, and
the owner's LabAPI installation were untouched. Native dumps and extracted data remain local.

Build the probe against the local 14.2.9 assemblies and place `SLOracle.dll` in the isolated
copy's `AppData/SCP Secret Laboratory/LabAPI/plugins/global` directory. Set `SLORACLE_OUT` to an
empty local output directory and `SLORACLE_QUIT=1` for cooperative shutdown. Use a fresh process
for each mode.

```powershell
$env:SL_MANAGED = 'D:\SCP Secret Laboratory Dedicated Server\SCPSL_Data\Managed'
dotnet build tools/oracle-plugin/oracle-plugin.csproj -c Release
```

| Trial | Environment in addition to the common settings | Output |
| --- | --- | --- |
| LCZ phase boundaries | `SLORACLE_DECONTAMINATION=1` `SLORACLE_DECONTAMINATION_START=enabled` `SLORACLE_DECONTAMINATION_BOUNDARIES=1` | `decontamination-boundaries-v1.json` |
| Inventory drops and throws | `SLORACLE_PICKUPS=gameplay` | `gameplay-pickups-v1.json` |
| Elevator locks and trip | `SLORACLE_ELEVATORS=transitions` | `elevator-transitions-v1.json` |
| Authorized Noclip exit | `SLORACLE_FPC=noclip` | `fpc-noclip-v1.json` |

## C. LCZ decontamination

Both reconstructions calculate local elapsed time from Mirror `NetworkTime`, `RoundStartTime`
and `TimeOffset`. Their server branch returns when the override is active. The shared client
phase path can continue evaluating deadlines after the visual timer is hidden. In 14.1.3 the
override hook also clears gas and updates the timer and elevator text. The 14.2.8 reconstruction
moves elapsed-time display into a separate timer that returns early on Disabled, and its visual
hook handles Forced differently. These differences leave the target client's gas behavior open.

Round 5.2 original traces showed that disabling before round start leaves the clock unset until
the first enabled update. Repeated Disable/Enable in an active round preserves its start.
`decontamination-boundaries-v1.json` now records the original crossing its first and final elapsed
deadlines while disabled. At about 43.35 s and 706.42 s the next server phase remains zero and
`IsDecontaminating` is false. Enable preserves elapsed time. The server advances one phase per
frame and enters Forced with `IsDecontaminating=true` on frame seven. The offset resets the native
announcement cooldown to 9 s. The replay verifies exact initial SyncVars, command deltas, elapsed
time, no server announcement during this short catch-up, and the same frame for Finish.

The existing Disable, Enable, Force, late-join, damage, reset and elevator-lock tests remain in
place. Client-local sound, text and gas while disabled, including late join near a phase boundary,
still need matched runs in the graphical client. Server-side parity gives no basis for resetting
the clock, altering authored phase thresholds, or sending a synthetic RPC.

## D. Physics

### Passive rigid bodies

Independent Unity traces use isolated native pickup prototypes with gameplay scripts removed.
The measurements below are maximum position errors, in metres, for 100 fixed steps on the
same local floor fixture. The second run supplied the measured native centre of mass and inertia
tensor to a temporary collider extract. This experiment did not go into the release.

| Item | Input | Baseline | Native mass properties supplied |
| --- | --- | ---: | ---: |
| Janitor keycard | Drop | 0.1608 | 0.1608 |
| Janitor keycard | Velocity and spin | 0.1604 | 0.1604 |
| Medkit | Drop | 0.0397 | 0.0397 |
| Medkit | Velocity and spin | 0.0634 | 0.0634 |
| HE pickup | Drop | 0.0982 | 0.0982 |
| HE pickup | Velocity and spin | 0.7709 | 0.7712 |
| Flash pickup | Drop | 0.2049 | 0.2048 |
| Flash pickup | Velocity and spin | 0.3805 | 0.3804 |
| SCP-018 pickup | Drop | 0.2751 | 0.2751 |
| SCP-018 pickup | Velocity and spin | 0.8776 | 0.8776 |

COM-15 has no usable passive prototype with the scripts stripped. Native `FirearmPickup.Start`
instantiates the world model. The real drop started with zero colliders and then had five. The
gameplay probe captures the attachment code so the replay selects the corresponding Rust geometry.

### Inventory drops and activated throws

`SLORACLE_PICKUPS=gameplay` drives real inventory APIs on a Class-D server dummy. The trace
contains the spawn inputs, fixed-step poses, velocities and sleep state, the current native
physics module, collider count, and standard motion sequence and deadline. It respawns the dummy
at its original position if an earlier trial kills it. The original seed for the table is
`260866326`. HE and flashbang were destroyed by their normal fuses after approximately 3.5 s
and 2.8 s. SCP-018 changed to `Scp018Physics` during the trace. Native HE and flash start motion
with the same extracted launch settings used by the Rust server.

`unity_gameplay_pickup_replay` regenerates the seed, runs standard Rust rigid bodies from native
launch state, and stops its comparison at a native physics module change. It uses extracted map
collisions. Its coverage excludes native dynamic actors, full moving geometry, time-dependent
changes in collider topology, and post-activation logic. These limits apply to attribution of
contact error. Round 5.3 uses the same solver path as Round 5.2, so the table applies to both.

| Native gameplay input | Samples compared | Max position, m | Max angular velocity, rad/s |
| --- | ---: | ---: | ---: |
| Janitor keycard drop | 301 / 301 | 0.0868 | 12.7376 |
| COM-15 drop | 301 / 301 | 0.0295 | 4.2352 |
| Medkit drop | 301 / 301 | 0.0294 | 0.9682 |
| HE full throw | 176 / 176 | 0.9498 | 20.9332 |
| Flashbang full throw | 141 / 141 | 1.2379 | 77.6422 |
| SCP-018 before module change | 8 / 301 | 0.0103 | <0.0001 |

The replay shows substantial differences after contact, including 49 frames with different
sleep flags for flashbang. The mass-property substitution did little in the passive matrix.
The current data do not isolate restitution, CCD, friction patch order or room fixture effects
from each other. No production physics parameters were tuned to fit these samples.

```powershell
.\target\round53\release\examples\unity_pickup_replay.exe data/research/round52-reference/passive-pickups-v1.json data/world/colliders.json
.\target\round53\release\examples\unity_gameplay_pickup_replay.exe data/research/round53-reference/active-native-final/gameplay-pickups-v1.json data
```

## E. Elevator and interaction

Both reconstructions derive the external stationary lock from the floor door's `ActiveLocks`
and the cabin stationary lock from the destination door. `RefreshPanel` responds to sequence
changes and lock events after chamber assignment. Native server eligibility checks distinguish
the external door's lock from the destination door's lock, and require `IsReadyForUserInput`.

The new native transition run at seed 12345 recorded 102 snapshots from all 11 groups. Every
chamber completed a trip. In `LczA01` an admin lock changed the two door masks from 0 to 8, and
unlock restored 0. Each change set the door's SyncVar bit 2. The destination request changed the
chamber's SyncVar bit 2, while travel advanced through DoorClosing, MovingAway, Arriving,
DoorOpening and Ready without additional chamber deltas on that sample. Existing Rust native
snapshot replays cover chamber assignment, collider registration, and initial panel state on two
seeds. The transition probe is a server-side observation. Red icon rendering, late subscription,
and retention across a map reload remain possible places for a visual fault and require capture.

The checked Mirror receive path dispatches commands during EarlyUpdate. The native collider
lookup and validation run during dispatch and use the registered collider's verification point.
Rust already uses the authoritative pose and exact elevator panel target/offset, including moving
chamber transforms. The 0.07–0.08 m of divergence near a successful call and an independent
`elevator not ready` rejection explain why FPC error alone does not classify the observed refusal.
Standing and moving elevator scenarios have automated Rust tests. A paired running approach on
the original dispatch path remains open, as do paired edge-of-range checks for doors, lockers,
pickup search, SCP-914, workstations and generators. Existing authority and checks are preserved.

## F. Client simulation and FPC

Round 5.3 reviewed the LCZ clock and presentation hooks, the elevator panel's lock and travel
branches, and pickup client extrapolation and freeze inputs. The cadence correction addresses
the missing initial motion sample. Headless measurements cover native CharacterController and
the existing FpcMotor dummy replay at 60/120/255 TPS. The released CharacterController replay's
largest position error was 0.086 mm, and wall contact counts matched at each rate. Rust tests retain
coverage for authorized
RecentlyActive, permission revocation, noclip exit in air, role change, teleport, stair geometry,
yaw corrections, and recovery after packet gaps. The dummy trace is a server-input fixture.
Client prediction, the mislabeled crouch segment in the old trace, and the fall trace's stationary
elevated claim limit what it can establish about real in-air motion after noclip. Door, elevator,
item and damage presentation still need targeted end-to-end trials.

This delivery leaves the systematic client audit open for warhead and round/respawn clocks,
SCP-914 and SCP-079 presentation, generators, stamina and status effects, weapon and item-use
animations, environmental effects and CASSIE audio. Existing Rust regressions cover parts of
their server behavior. Those tests have no client renderer or audio engine.

`SLORACLE_FPC=noclip` records native permission, exit, grounding, accepted position, velocity,
and expiry at each tick. The native first-frame downward speed was 10.00 m/s at all three
rates. On the first normal frame, `MoveDirection.y` had already returned to zero. The dummy
walked the current server pose forward as its input during the window. Expiry is measured from
the toggle, which can occur one frame after the last active update refreshed the stopwatch.
Initial heights differ because the dummy spent a fixed number of frames moving before each
toggle. Landing time in this table includes that difference in initial pose.

| Target TPS | Effective Hz | First grounded after exit, s | RecentlyActive ended after toggle, s |
| ---: | ---: | ---: | ---: |
| 60 | 59.35 | 0.384 | 2.484 |
| 120 | 120.00 | 0.358 | 2.492 |
| 255 | 254.29 | 0.268 | 2.498 |

## G. Performance and memory

The local load series compares the preserved Round 5.2 and Round 5.3 production binaries with
seed 12345, the same data, sequential runtime, requested 120 TPS, default transport and Rapier.
Each run used one protocol client, 20 following server dummies, and three waves totalling 60 item
drops. The first two pairs ran in A/B and B/A order after six seconds of settling and measured
18 seconds each. The third pair ran A/B for 30 seconds per build with the same setup. The moving
workload and churn/restart workload run separately because the harness isolates pickup waves from
planned reconnects and restarts.

| Trial | Build | TPS | Gameplay p50/p95/p99, ms | Frame p95/p99, ms | Background mean/p95, cores |
| --- | --- | ---: | --- | --- | --- |
| 1A | 5.2 | 120.06 | 2.896 / 2.896 / 4.096 | 2.896 / 4.096 | 1.24 / 3.42 |
| 1B | 5.3 | 120.00 | 2.896 / 2.896 / 4.096 | 2.896 / 2.896 | 0.65 / 1.45 |
| 2B | 5.3 | 120.00 | 2.048 / 2.896 / 4.096 | 2.896 / 2.896 | 0.85 / 3.58 |
| 2A | 5.2 | 120.00 | 2.896 / 2.896 / 4.096 | 2.896 / 4.096 | 0.69 / 2.00 |
| 3A | 5.2 | 120.03 | 2.896 / 2.896 / 4.096 | 2.896 / 4.096 | 0.61 / 1.31 |
| 3B | 5.3 | 119.97 | 2.896 / 2.896 / 4.096 | 2.896 / 4.096 | 0.69 / 2.23 |

Latency percentiles are histogram bucket upper bounds. The acceptance limits are 1.5 background
cores on average, 2.5 at p95 and 0.5 difference in pair means. Pairs 1 and 2 exceeded these
limits. Pair 3 stayed within them and both builds landed in the same gameplay and frame buckets.
Server CPU averaged 0.31 and 0.30 core equivalents. At the final in-window sample, Private Bytes
were 165.53 and 166.39 MiB and working set was 172.10 and 170.49 MiB. Both runs delivered 292
application events and completed all 60 drops. Ending reliable queues were 68 and 0 bytes.
A single accepted pair at this workload gives limited coverage. Exact latency maxima, owner-only
CPU, deadline misses, live Rust allocation and physics contact counts were outside the fixture.
Raw bot reports and system samples are local under `data/research/round53-reference/load`.

The 105-second lifecycle trial kept four independent clients connected outside planned churn,
with 12 reconnects, seven map replacements and zero poll errors, duplicate spawns or stale
objects. Gameplay p50/p95/p99 were 2.048/4.096/5.792 ms, and frame p95/p99 were 2.896/4.096 ms.
The interval averaged about 93 gameplay ticks/s including map replacement. Process Private Bytes
went from 164.76 to 173.83 MiB and working set went from 168.82 to 177.54 MiB. This trial was run
on the motion-replication checkpoint while the background workspace checks were active. The
CPU and memory samples are exploratory. They establish neither a comparative performance effect
nor a long-run memory plateau. The trace lacks continuous allocation, contact and owner CPU data.

## H. Verification

Recovered the local LiteNet managed harness and Mirror/auth vectors generated against the installed
14.2.9 assembly. The targeted transport, Mirror, auth and crypto suites passed. A private Rust
loopback session replay accepted 245 control messages with zero violations. A protocol client
also joined the original offline server and received 478 objects at seed 12345. It stayed
connected through the capture window while the native elevator probe ran. Restored native seed
12345 layout, spawn, item, extended query and hitbox traces, plus a separate always-spawn hazard
trace. The restored checks matched 64 item weights bit for bit, 30 HCZ door wall masks, and
603 of 606 native ray query results under the existing tolerance. All recovered fixtures remain
ignored by Git. The extractor audit resolved 640 identity
records and 2,434 collider owners by source key, with zero wrong nearest owners or unmapped owner
sources. The pre-existing 10 duplicate paths and 112 ambiguous name-only fallback candidates
were reported. Python extractor tests passed with the current extracts.

Windows PowerShell and PowerShell 7 both preserved UTF-8 output and exit status 0/101 in the
launcher fixture. All eight profiles, including both archived releases, started and stopped on
loopback. Recommended passed a protocol join and a `Start-Monitor.ps1` telemetry query. The
three release configurations, Monitor, both replay applications and the Unity replay examples
built, and the Oracle built with zero warnings. A running Round 5.2 Monitor held its binary open on
Windows. The new Monitor was rebuilt from a separate Cargo target and installed under Round 5.3.

Final `cargo fmt --all -- --check` and both strict Clippy invocations passed.

| Suite | Reported passed | Failed | Ignored | Early returns included in passed |
| --- | ---: | ---: | ---: | ---: |
| Default workspace | 1,995 | 0 | 3 | 5 |
| Combined-feature server, game, physics and networking | 1,390 | 0 | 2 | 2 |

The early returns concern optional SLForge setup. Four default cases were exercised separately with the .NET fixture,
including the real-session damage check and repeated host restart. The only remaining missing
fixture is the legacy managed ABI. Native SLForge and the separately configured managed in-process
and unified host smoke passed. The ignored tests are live Central Server, the registry benchmark,
and the manual UDP connection-count stress test. The external test was left outside the isolated
local run by design.

Intermediate verification exposed the two stale fixture assumptions in section A, a strict
Clippy borrow in the new replay, and a Windows file lock on the archived Monitor. The corrected
checks were rerun. The first active Unity trial accidentally threw from a spectator after an HE
kill. The retained native trace respawns the dummy and includes all three activated throws.

## I. Release manifest

`target/round53/release` contains the production, performance and diagnostic servers, Monitor,
SLOracle, protocol replay and the Unity replay tools. Recommended, Safe and Sequential use the
production binary. Performance and Experiment use the feature build. Diagnostic adds profiling.
Round45 and Round52 use their preserved production binaries. Use `-DataPath` for an archived
dataset when it differs from the current `data` directory. User configurations were preserved.
The local `data/research/round53-build-manifest.json` records final Git HEAD, worktree status,
feature sets, SHA-256, timestamps, configurations and hashes for each reference dataset.

```powershell
.\Start-SLRusted.ps1 -Profile Recommended -Tickrate 120 -LogPath .\round53-trace.log
```

## J. Manual client acceptance

1. Run the original and Rust on separate loopback ports with seed 12345. Join each before round
   start. Start enabled, run `decontamination disable` shortly before an LCZ announcement deadline,
   wait at least 30 seconds, then run `decontamination enable`. Repeat with a second client joining
   during Disabled. Capture screen,
   audio, gas, subtitle, and round timestamps separately. The verified server expectation is
   frozen phase processing and no server gas damage while Disabled, then one-phase-per-frame
   catch-up. Compare the client's rendering and audio to the original under the same timing.
2. Start in LCZ and Gate A, then repeat for each group listed in the native transition trace.
   Capture stationary external and cabin panels before, during and after a trip. Apply and clear
   an admin lock through the same command on both servers. Join during a trip and repeat after
   a map change. The stationary external icon should follow the floor
   door's lock; the cabin icon should follow the current destination's lock. A direction icon
   during travel and an explicit not-ready refusal are compatible with the native server.
3. Approach the same panel and door at full sprint and interact immediately, then repeat after
   stopping. Record the contact frame plus `MOTOR_TRACE` and `INTERACT_TRACE` on Rust. Compare
   refusal reason, collider ID, verification point, server pose, and door or chamber state.
   Repeat a timed noclip exit in air and a normal teleport while recording vertical position,
   grounding and corrections. Only the matching native-client comparison can establish the
   rendering frame and predicted position the owner observes.
