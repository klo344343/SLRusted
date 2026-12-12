# Round 5.5 gameplay restoration

Baseline `40bca14ab875117df6d4b9e33a9ea5223a15767f` on `integration/round45-final`.
The 14.2.8 reconstruction supplied the server control flow. The 14.1.3 reconstruction
supplied client hooks. The dedicated assemblies and the existing LabAPI Oracle checked the
installed 14.2.9 behavior on Unity 6000.0.43f1.

## Changes and evidence

| Area | Change and check |
| --- | --- |
| SCP-018 and SCP-2176 | Native inventory throws set an 80 s or 10 s deadline immediately. The first hard SCP-018 bounce replaces the module and resets the deadline. The Rust spawn still carries the unset fuse and publishes the activated deadline as a delta. Targeted integration tests cover the first launch, collision reset, Ghostlight shatter and despawn. |
| Projectile contacts | The standard sweep takes the serialized collider layer and uses the exported fixed step when present. Its restitution uses the authored collider and surface combine rules when geometry is available. The custom SCP-018 module uses the serialized root layer. Seasonal trajectory items use their authored world mask. |
| SCP-018 after activation | Prediction owns the position and damage sweep after the handoff. The previous sweep endpoint resolves against its current waypoint, and the impulse uses world-space motion. The replay now follows both native modules from one native launch, and the moving-cabin unit case checks the two coordinates separately. |
| Firearm pickup geometry and SCP-914 | COM-15 had zero attached colliders at spawn and five on the first fixed step in the native sample. Rust attaches the selected pickup geometry before simulation. A same-serial attachment change replaces collider geometry on the existing body, preserving mass, motion and CCD. The physics regression and existing SCP-914 session cases cover the update. |
| LCZ and SCP-079 | Local subtitles follow the current camera room for SCP-079, including an observer watching that role. The decontamination integration checks the camera and its spectator alongside the ordinary LCZ and HCZ players. The gas check continues to use the player's last known body zone. |
| Spectator | Selection checks the visibility manager for a target with a spectatable module. The network regression verifies that a hidden target is unavailable to a spectator and available to Overwatch. |
| Consumables | The activation stopwatch captures the starting speed. Cancellation and completion use level time and the current usage speed. The tests cover the two clocks, medicine consumption and SCP-1853. |
| Respawn waves | Automatic selection waits for a timed pause and respects the Deadman Switch during its sequence before detonation. Paused timers can advance up to the final thirty seconds. Existing wave and round lifecycle tests plus a new combined pause regression cover the boundary. |

The native trace is `data/research/round55-reference/gameplay-pickups-v1.json`. The isolated
dedicated copy used loopback port 47968, seed 260866326, offline mode and cooperative shutdown.
The capture includes seven real inventory operations with collider counts, detection mode,
fuse deadlines and rigid-body state.

## Physics comparison

The same native launches were replayed with each experimental setting. Values are maximum
position errors in metres. The retained build uses the existing Rapier CCD and spin behavior.

| Rapier replay | HE | Flashbang |
| --- | ---: | ---: |
| Existing hard CCD | 0.676 | 1.282 |
| Speculative prediction trial | 0.585 | 1.747 |
| Authored angular limit before each step, trial | 0.701 | 2.914 |

Native HE first reversed its wall-normal velocity from 15 to −4.5 m/s at sample 7.
The existing Rapier replay produced the same normal rebound at sample 8. The Flashbang diverged
in lateral and angular velocity at the wall. Unity applies its [angular velocity cap before each step](https://docs.unity.com/en-us/engine/6000.0/script-reference/unityengine/rigidbody/maxangularvelocity).
The native bodies used `ContinuousSpeculative`. The Rapier trial changed contact prediction,
which only approximates Unity's [speculative CCD](https://docs.unity.com/en-us/engine/6000.0/script-reference/unityengine/collisiondetectionmode/continuousspeculative).

For SCP-018, the Rust replay reached the custom module on the same captured frame with the
exported fixed interval. It compared 293 custom-module samples over the six-second capture.
The maximum position error was 12.54 m. The module-switch regression verifies that the standard
integrator stays stopped throughout the comparison. Contact and full-duration parity remain open.

```powershell
cargo test -p sl-game --lib replay_native_scp018_through_the_physics_switch -- --nocapture
```

## Coverage matrix

| Subsystem | Status | Scope still open |
| --- | --- | --- |
| HE and Flashbang contact physics | Partially implemented | First-contact timing, lateral response and multi-point contacts in Rapier |
| SCP-018 and SCP-2176 | Corrected | Full trajectory, passive pickup impact activation and graphical late join |
| COM-15, firearm attachments and SCP-914 | Corrected | Paired gameplay capture of live attachment changes and all attachment variants |
| Pickup sleep, wake and spawn replication | Implemented | Broader pairing with official-client interpolation and moving geometry |
| Elevator panels and LCZ client effects | Blocked | Resolve red panel rendering with both sides of the lock state recorded. Compare gas and audio across Disable, late join and reload in the target client. |
| LCZ server, SCP-079 camera routing and spectator eligibility | Corrected | Client audio and spectator presentation |
| Other SCP-079 abilities and generators | Awaiting verification | Paired operation of blackout, recontainment, camera props and facility interactions |
| Weapons, ammo, inventory, reload and equip | Partially implemented | Per-weapon and per-attachment client animation and late-join matrix |
| Medical items and consumables | Corrected | Activation, cancellation and ownership edge cases outside the medicine fixtures |
| Other SCP items and SCP abilities | Partially implemented | SCP-106 Pocket transitions, SCP-3114 inventory limits, and the broader role ability matrix |
| SCP-939 mimicry and ripples | Missing | Remaining mimicry and ripple sources documented in the project status |
| Human roles, role transitions, effects, stamina, damage and ragdolls | Awaiting verification | Matched timing, target-dependent presentation and cleanup |
| Respawn waves and round lifecycle | Corrected | Paired force, restart and late-join runs across all wave types |
| Alpha Warhead, CASSIE and environmental effects | Partially implemented | Remaining CASSIE termination variants, playback durations and client effects |
| Doors, lockers, exact interaction routing and object lifecycle | Awaiting verification | Paired sprint and movement scenarios, reference initialization order and scene reload |
| LabAPI and SLForge | Partially implemented | Existing event paths and hosts remain in use. Full LabAPI modify/cancel coverage is outside these checkpoints. |

## Candidate build

The focused checks covered projectile physics and packets, firearm collider updates, SCP-914,
LCZ and elevator state, spectator eligibility, medicines, SCP-1853, respawn and round lifecycle.
Formatting and strict Clippy for the touched Rust packages' libraries and binaries passed. The
Release executable passed the existing `door-damage-restart` loopback scenario.

`target/round55/release/round55-production-server.exe` is the implementation build.
`Recommended` still defaults to the Round 5.3 artifact. The archived profiles remain available.

```powershell
.\Start-SLRusted.ps1 -Profile Recommended -BinaryPath .\target\round55\release\round55-production-server.exe -Tickrate 120 -LogPath .\round55-trace.log
```

The full workspace, long load tests, large A/B runs and graphical acceptance are deferred.
The [Round 5.3 manual protocol](round5-3-original-gameplay-restoration.md#j-manual-client-acceptance)
covers the matching LCZ and elevator client repros.
