# Round 5.4 gameplay restoration

Baseline `297a86c` on `integration/round45-final`. The implementation was checked with the local
14.2.8 reconstruction, the 14.2.9 dedicated assemblies and a short native Unity
6000.0.43f1 pickup capture. The 14.1.3 client reconstruction and existing Round 5.3 traces remain
the additional reference for the LCZ and elevator display hooks.

| Subsystem | Confirmed discrepancy and fix | Targeted verification |
| --- | --- | --- |
| Pickup and throwable spawn | The 14.2.9 gameplay capture shows sequence 0 at rest for HE, Flashbang and SCP-018 while the actual body already moves at `[0, 3, 15]` m/s. `pickups.rs` and `grenades/mod.rs` now initialize the list before applying launch motion and send the velocity on sequence 1. Inventory throws spawn at the player's position and move the authoritative body to the camera. | Native seed 260866326, `scp_throwables` packet tests, rotated-cabin inventory throw test |
| Timed grenade activation | `grenades/mod.rs` now follows `ThrowableItem.ServerThrow` and `TimeGrenade.ServerActivate`. The spawn carries the unset deadline and activation marks the deadline dirty for current observers. Later observers receive the current deadline in their initial state. | `grenades` verifies the activation delta and fuse in both physics modes |
| Pickup sleep and wake | An active motion RPC replaced the initial SyncList and cleared a pending sleep delta. Periodic RPCs now leave the list alone. The fallback projectile path shares first-update and sleep handling with the Rapier path. | `pickups` verifies the pending delta, `grenades` verifies cadence and fuses |
| SCP-018 | Standard motion used the base RPC before activation. Rust now uses the override throughout, with separate standard snapshots and 19-byte bounce records. The collision sound precedes the first custom physics RPC, including when both are sent on one tick. Custom sweeps use the serialized module radius, ignore triggers and recover from a blocked origin using the previous safe cast origin. | `scp_throwables` includes a narrow-room packet-order regression. SCP-018 unit cases cover contact timing, trigger exclusion, recovery and the bounce queue. |
| LCZ | The server's gas zone check used wall time. It now follows the gameplay simulation clock, as the native coroutine does. Countdown and override SyncVars retain their observed behavior. | Targeted scaled-time, transition, damage and broadcast tests in `decontamination` and `decontamination_broadcast` |
| Elevator dynamic lock | Rust changed the admin lock as soon as the target floor changed. The lock now transfers on arrival while preserving other lock reasons. `elevators.rs` uses the same path for an explicit admin toggle. | `elevator_panel_oracle` tests on two reference seeds, including a separate warhead lock |
| Interactions and generators | Standard verification now requires an active FPC role and honors the SCP-106 stalk blocker. Workstation interactions share this check. Generator colliders must target the generator and its permission check respects the existing authorized admin bypass and either-bit matching. | `scp106`, `workstations`, `generators` |
| Workstation state | Failed occupancy polls delayed the next attempt and a late poll could extend a station after expiry. `workstations.rs` uses the native single wall-clock stopwatch, checks again on any frame after five seconds, and powers down first at thirty seconds. | Unit stopwatch test and extracted workstation transitions |
| Alpha Warhead | Detonation removed all SCP-244 pickups. It now destroys jars inside elevator bounds and retires their pickup state through the existing cleanup path. Live roles without FPC are handled as on the native server. | `warhead` and a unit case with both inside and outside jars and pending search cleanup |
| Mirror scene lifecycle | Commands reached gameplay while the client was not ready. `sl-net` now waits for `Ready` after a scene change, preserving the connection and the existing rate limiter. | `rate_limit`, private session replay |

The reference pickup capture is local at `data/research/round54-reference/gameplay-pickups-v1.json`.
The existing LabAPI Oracle records the initial standard-physics payload and the lock bit in
`SLORACLE_PICKUPS=gameplay` mode. It ran on loopback port 47967 in the isolated copy. The main
game installation and user configuration were untouched.

## Build and verification

The focused checks cover pickups, grenades and SCP throwables, decontamination, elevator panels,
generators, workstations, warhead, SCP-106 eligibility and Mirror scene readiness. Formatting and
strict Clippy for the touched Rust packages' libraries and binaries passed. The Release executable
passed the existing `pickup-drop` and `door-damage-restart` loopback protocol scenarios.

The production-flavor implementation executable is `target/round54/release/round54-production-server.exe`.
`Recommended` still defaults to the Round 5.3 binary, and `Round45` remains available for A/B.
Select the implementation executable explicitly during this stage.

```powershell
.\Start-SLRusted.ps1 -Profile Recommended -BinaryPath .\target\round54\release\round54-production-server.exe -Tickrate 120 -LogPath .\round54-trace.log
```

## Remaining acceptance

- Measure HE and flashbang through first contact, bounce and rest with matching map colliders.
  The current changes cover launch replication and fallback geometry. The PhysX/Rapier contact
  differences measured in Round 5.3 have no new comparison here.
- Replay SCP-018 over its full native lifecycle, including the transition from the ordinary
  rigid body and a late join in the graphical client. Compare COM-15 attachment collider
  initialization in the same fixture.
- Compare the LCZ audio and gas while disabled, and the red elevator icon with all real locks
  clear. On seed 12345, compare LCZ just before and after a phase deadline while disabled, then
  enable it again. Capture each external panel and cabin panel before departure, during travel,
  and after arrival. Apply and clear an admin lock, repeat with a player joining during travel,
  and repeat after a map reload. See the [Round 5.3 manual protocol](round5-3-original-gameplay-restoration.md#j-manual-client-acceptance).
- Complete the paired interaction timing and the broader weapon, respawn, status effect and
  spectator presentation checks. Run the full workspace, feature matrix, Release profiles and
  performance acceptance as a separate stage.
