# Round 5: FPC, physics and interaction investigation

This is the historical Round 5 snapshot. Later changes and remaining limitations are documented
in [Round 5.1](round5-1-unity-parity.md); launcher and elevator-validation details below refer to
the earlier snapshot.

Status: **in progress; client acceptance and Unity parity are not established**. Baseline:
`9fe4b5d` (`integration/round45-final`). The real client was not launched. No game code or
extracted data is included in this report. The owner supplied a 1,765-line manual trace with
148 rejection lines and 26 motor override lines from the reported 120 TPS session. The test deliberately
used Noclip and extreme movement speed; those observations are not evidence of ordinary-walk
failures. The log does not contain `interact trace` records or Noclip flag transitions.

## Movement and Noclip

The 14.2.9 `FpcMotor` clears `MoveDirection` when Noclip is active; it does not call
`CharacterController.Move` in that branch. `FpcNoclip` updates the server position toward the
last received position and refreshes fall-damage immunity. After deactivation its
`RecentlyActive` window changes the native server's handling of the received position for 2.5 s,
while normal vertical simulation resumes. Rust previously kept the old vertical velocity during
Noclip. It now clears that velocity each active frame, while retaining the last grounding result
and refreshing fall-damage immunity. This does not implement the native post-Noclip position
handoff: doing so needs a design that also satisfies this round's server-authority constraint.
It remains a known parity gap and needs an independent client/server capture.
Disabling an old FPC role now clears its active Noclip flag and replicates that change while
keeping the separate permission, matching the native module shutdown. Revoking permission via
the admin command already cleared the active flag.

The native server's `ServerOverridePosition` replaces the motor's last received position and
restarts its cooldown, without resetting its vertical movement. Motor-generated Rust corrections
now also rebase the stored claim and preserve vertical state. A later new illegal position is
still checked. The server-initiated teleport path still resets vertical state and probes grounding;
its differences from Unity are not resolved here.
The native override stopwatch starts when the FPC motor is constructed and uses a strict
greater-than comparison against its single-precision cooldown. Rust now starts the timer at
motor creation and uses that boundary too. Rejected movement remains blocked during the wait.
The Rust correction is sent after its combined movement/vertical solve, whereas the native
`DesiredMove` requests it during its update; exact ordering still needs a Unity comparison.

For `horiz=4.695` and `speed_limit=3.900`, the existing comparison rejects because
`4.695 - 0.5 >= 3.900`. The values alone do not show whether the correction was unexpected:
Noclip, unusually high speed and their transition are relevant. The reported 2.323 m vertical
gap occurs at `now=41.103`, not at the end of the interval: the server is lower by 2.323 m,
with 0.025 m horizontal x difference, and is airborne with no horizontal contact logged. It
reports grounded at `41.169`; by `41.443` the vertical difference is about 0.090 m. From
`40.941` to `41.103`, the server falls about 1.898 m while the received client position falls
about 0.305 m. Shortly before that, `40.863` reports a vertical limit of 8.477 m/s, but the
trace has no direct vertical velocity or Noclip state. Residual motor velocity is a plausible
contributor and is fixed while Noclip is active, but the capture alone cannot prove it was the
cause. Vertical simulation, client motion, grounding and collisions still need a paired capture.

At `20.893` an old claim in waypoint 104 is rejected against a position in waypoint 38; six
further rejection lines precede a later position update. At `49.011` the authoritative position
is near the Class-D spawn, the last claim is still near the surface and the waypoints differ;
the log lacks the server relocation/role event needed to establish why. These are distinct from
the fast-moving Noclip trace and should not be attributed to an elevator without additional data.

Speed is recomputed from role, requested movement, stamina, inventory and effects every update.
The divergence threshold uses the current speed, so lowering the allowed speed can make a
previously accepted separation exceed the threshold. For example, at `30.650` the gap is 3.935 m
and at `30.668` it is 1.085 m after a large server-position jump. Similar cycles recur during
extreme motion. The existing Noclip implementation uses interpolation below a 5 m separation and
snaps above it, matching the native Noclip mechanism; this is consistent with those cycles. The
trace is bucketed and omits the intervening updates and active flag, so it cannot prove the exact
threshold crossing or identify every speed transition. A distinct override occurs at `30.703`
after rejection, and is not the same event as the preceding Noclip-style jumps.
Unity CharacterController sweep, slopes, steps, moving platforms and 60/120/255 TPS still need
independent reference traces; the Rust client-shaped sweep tests are not Unity evidence.
An independent harness is feasible on the locally installed official dedicated server: extend
the existing LabAPI oracle to record timestamped FPC inputs and Unity motor/controller outputs,
then replay the same inputs and map seed in Rust. Captures must include fixed/frame deltas,
relative waypoint poses, Noclip and speed modifiers, grounded state, contacts, and overrides;
record the server build and asset hashes alongside them. Dynamic-body trajectories additionally
need initial transforms, velocities, forces and material identifiers. This harness and its
reference captures have not been built or validated in this round.

## Elevators and interactions

The old production log `elevator not ready` was emitted for every failed elevator call, including
out-of-range, locks and player eligibility. It cannot establish the cause of the two failed calls.
The log contains two failures and three successful calls. Around the first successful call the
adjacent movement lines show 0.067–0.084 m total divergence. This does not prove that divergence
caused either failed call. The old trace has no interaction diagnostics, so chamber, distance,
locks and the actual cause of either failure cannot be reconstructed. New logs say `rejected`
and the opt-in trace distinguishes the current Rust checks.
It does not contain an FPC packet sequence or arrival timestamp, nor every rejection path for
lockers, pickups and SCP-914; those diagnostic requirements remain open.

In the Rust owner loop, an incoming FPC message stores the claim; an interaction event reads
the continuous `role.position` immediately, while the motor runs later in the gameplay update.
Thus an FPC packet immediately before a command in the same event drain does not itself advance
the interaction position. This is a possible timing factor, not a diagnosis of the reported
rejections. Compare the original server's message/update order and capture the actual event
timing before changing validation or trusting the received claim.

The native `ElevatorPanel` selects the disabled material from the relevant door's `ActiveLocks`
when stationary; it gets the chamber by group and listens for sequence/lock changes. Chamber
initial/delta SyncVars are assigned group, destination and waypoint. The red panel, earlier
client exceptions, spawn timing, late join, every elevator type and repeat journeys remain
unresolved; no blanket unlock was added. Trace output shows the actual stored SyncVar bytes,
not an assertion that the client has received or applied them.

The current elevator interaction path still approximates panel reach from the door/chamber
origin and does not validate the supplied collider ID or its verification offset. The correct
`StandardDistanceVerification` point must be derived for external and moving internal panels,
including their transforms. The command now rejects an invalid payload length, but this does not
close the collider-validation gap. Door, locker, pickup and SCP-914 paths need separate audits;
the elevator trace must not be interpreted as covering them.

## Physics and monitoring

`physics.steps_total` is cumulative for the current dynamics world; `step_rate_hz` is the change
between successive telemetry samples divided by elapsed time. The dynamics loop deliberately
skips stepping when no relevant dynamic body is active, so zero rate with 2729 historical steps
is possible. Without the surrounding snapshots, the reported JSON cannot distinguish this case
from an instrumentation problem. It is not evidence that the metric is absent.

Independent PhysX/Rapier trajectory comparisons for pickups, grenades and SCP-018 are still
needed, including material combination, inertia, damping, CCD, sleeping, collision masks,
physics rate and replication. No compound substitution or general optimization was performed.

## Server-side verification

`cargo test --workspace --jobs 2` passed after the motor and role changes. The later opt-in
diagnostic additions were followed by all 11 `motor_timing` tests and four `slrusted` network
smoke tests; the final split of player-blocked diagnostic reasons was added while the smoke
binary was running. Strict workspace Clippy passed after the additions; the combined network-thread,
runtime, pool, Rapier, adaptive, CPU, physics-profiler and profiling feature build passed strict
Clippy and 43 server unit tests. Tests that require unavailable reference fixtures may skip;
these results do not establish graphical-client acceptance or PhysX parity.
With tracing enabled for connection 1, focused tests emitted Noclip transitions and two
server-assigned packet ordinals, and an elevator round-trip emitted chamber, readiness, lock,
distance and stored SyncVar fields. The test-side direct calls do not provide a collider ID or
owner-loop timestamp, so those fields were `None` in that test.

## Reproduction and manual acceptance

From this worktree, use the Round 5 binary explicitly; the existing launcher defaults to the
older Round 4.5 binary. For the recommended profile at 120 TPS:

```powershell
.\Start-SLRusted.ps1 -Profile Recommended -Tickrate 120 -BinaryPath .\target\release\round5-production-server.exe
.\Start-Monitor.ps1 -Profile Recommended -Language ru -BinaryPath .\target\release\sl-monitor.exe
```

Run the monitor in a second PowerShell session. `round5-diagnostic-server.exe` is the separately
built experimental/profiling variant; use it only with an intentional diagnostic configuration.
The commands do not change the existing TOML configuration or replace the Round 4.5 binaries.

Set `SLRUSTED_MOTOR_TRACE=1` and optionally `SLRUSTED_MOTOR_TRACE_CONN=<connection-id>`.
This also records Noclip flag transitions and the motor's previous vertical state. To record each
processed FPC message, additionally set `SLRUSTED_MOTOR_PACKET_TRACE=1` and specify
`SLRUSTED_MOTOR_TRACE_CONN`; without a valid selected connection packet logging stays off. Its
per-motor receive ordinal is assigned on the server and is not a wire sequence number;
`dispatch_now` is the owner loop's sampled clock, not the socket arrival timestamp. This trace
can be verbose and must be enabled only for the short reproduction.
Set `SLRUSTED_INTERACT_TRACE=1` and optionally
`SLRUSTED_INTERACT_TRACE_CONN=<connection-id>` to filter elevator lines. Other existing
interaction traces are not filtered by that variable. Both traces are opt-in. The elevator
trace reports chamber/group, last arrived level, destination, sequence and elapsed time,
queue/readiness, relevant lock flags, player and approximation point/distance, the collider ID
in the preceding line, any registered door verification point/distance, and stored wire fields.
The verification point is diagnostic only; the elevator path still checks the approximation.
`cooldown=none` describes the current elevator
interaction path; it does not claim that every related door or client has no cooldown.

The owner should capture both traces and test normal walking/sprinting and abrupt turns first,
then Noclip at ordinary and extreme speeds, enabling/disabling in air and on floors, changing
speed, and rides through each elevator in both directions. Check panels, late joins, map changes,
join during travel, floor and internal buttons, doors, lockers, pickups and SCP-914. Record the
same scenarios on the official server where possible. Do not treat these server tests as client
acceptance. Avoid sharing credentials or cached keys in logs.

For example, if the selected player is connection 1, start a short diagnostic run from a fresh
PowerShell session as follows. Adjust the connection ID after checking the server log:

```powershell
$env:SLRUSTED_MOTOR_TRACE = '1'
$env:SLRUSTED_MOTOR_TRACE_CONN = '1'
$env:SLRUSTED_MOTOR_PACKET_TRACE = '1'
$env:SLRUSTED_INTERACT_TRACE = '1'
$env:SLRUSTED_INTERACT_TRACE_CONN = '1'
.\Start-SLRusted.ps1 -Profile Recommended -Tickrate 120 -BinaryPath .\target\release\round5-production-server.exe 2>&1 | Tee-Object -FilePath .\round5-trace.log -Append
```
