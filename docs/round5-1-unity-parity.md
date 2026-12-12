# Round 5.1: independent Unity parity — work in progress

Baseline: `integration/round45-final`, commit `9fe4b5d1ed97a84b2fd9791aadd03cd65072bb8b`.
Changes in this worktree build on the uncommitted Round 5 changes. The owner tests the game
client; no graphical game client was launched. Extracted game assets, oracle output and server
copies remain local and ignored by Git; do not redistribute them.

## Independent reference and replay

The LabAPI oracle runs inside the local SCP:SL 14.2.9 dedicated server, Unity 6000.0.43f1.
`SLORACLE_CONTROLLER=1` creates controlled boxes and a native Unity `CharacterController`,
records actual input displacement and `Time.deltaTime`, position, derived velocity, grounding,
collision flags and hit normals, and restores the server tick rate. It writes
`controller-v2.json` under `SLORACLE_OUT`. The reference run used a separate local server copy,
loopback-only binding and no graphical client. Set `SLORACLE_QUIT=1` for cooperative shutdown.
Build the plugin with `dotnet build tools/oracle-plugin/oracle-plugin.csproj -c Release
-p:SlManaged=<dedicated-server-managed-directory>` and install it into the isolated server's
LabAPI plugin directory. Enable one oracle mode per run.

Replay an existing trace with:

```powershell
cargo run -p sl-game --example unity_controller_replay -- data/research/round51-reference/controller-v2.json
```

The Rust replay uses Unity's recorded input, not a second run of Rust's sweep as the reference.
This version intentionally rejects vertical or grounded samples: it compares only free
horizontal movement and sliding against one wall, not FpcMotor, gravity, stairs, slopes, waypoints,
teleports, correction causes or all contacts. No claim of full controller parity follows.

| Target TPS | Effective Hz, free / wall | Maximum position error, free / wall | Contact frames, Unity / Rust |
| --- | --- | --- | --- |
| 60 | 60.00 / 60.00 | 0.000001 / 0.000086 m | 0 / 0; 67 / 67 |
| 120 | 119.96 / 119.72 | 0.000003 / 0.000028 m | 0 / 0; 134 / 134 |
| 255 | 242.23 / 248.43 | 0.000003 / 0.000036 m | 0 / 0; 287 / 287 |

The machine did not sustain 255 effective frames per second, so the last row is a target-rate
measurement, not an actual 255 Hz result. Local traces are in `data/research/round51-reference`.

The existing native Rigidbody probe (`SLORACLE_PHYSICS=1`) also produced independent PhysX
records. The existing sphere drop/rest/wake comparison passed with maximum sampled height error
0.039295 m against its 0.055 m test bound. In the existing synthetic friction test, horizontal
travel at fixed tick 240 was 0.4868 m in PhysX, 1.0141 m with native Rapier friction and 0.5046 m
with the project's existing adaptation; selected slope and sliding samples passed their existing
0.05 m and 0.12 m bounds respectively. These adaptations predate this round. This is not a measurement of gameplay pickups,
throwing, rotations, grenades, SCP-018, material combinations, damping, inertia, CCD or collision
filtering. Those comparisons and any resulting corrections remain open.

## Verification and release binaries

The Oracle plugin builds without warnings. `cargo fmt --all -- --check` and strict workspace
Clippy passed; the combined network-thread, runtime, pool, Rapier, adaptive, CPU, profiler and
profiling feature set passed strict Clippy and 43 server tests. `cargo test --workspace --jobs 2`
passed after correcting an older test that interacted with an outside panel from inside a cabin;
the additional chamber serialization assertion was run separately. Tests requiring absent local
fixtures can skip and one live Central Server test is intentionally ignored. The two release server binaries were rebuilt from this worktree; the
Round 4.5 binary was left in place.

| File in `target/release` | SHA-256 |
| --- | --- |
| `round5-production-server.exe` | `405d89ec650c3021bfa2b5a3e141d229817846fb0402cfd71bee0686a60bb533` |
| `round5-diagnostic-server.exe` | `23aafa44a411f66b8297f360a572a4adc1ac90bfb461034fcd548f5a53375358` |
| `sl-monitor.exe` | `68d8438f1beec83ed1861ecb91e08b1ecfc6920777648f01aa7ce56ed87a8e92` |

The working tree contains both the previous Round 5 work and the changes described here; none
has been committed or pushed. The binary hashes identify these uncommitted builds more precisely
than the baseline commit alone.

## Noclip and motor

The original's `RecentlyActive` window is 2.5 seconds since its last active Noclip update.
During the window the original motor rebases to its received position before the normal vertical
move. Rust now implements that window only while the player still holds Noclip permission and
the received waypoint and coordinates are valid. As in the original, regular movement-speed
validation is bypassed inside that authorized grace window; revoking permission restores regular
validation immediately. The permission gate is an intentional security difference from the
original. The window does not justify increasing the general movement tolerance. Server tests
cover transition and gravity, role change, permission revocation and an illegal new claim.
Independent live FpcMotor traces, dynamic speed changes, teleport and correction ordering across
all transition cases still require comparison.

## Elevators and interaction

`SLORACLE_ELEVATORS=1` captured one real generated map with 11 chambers and 33 registered
panels, including 22 outside and 11 inside. The extracted panel locations and IDs now agree with
this independent snapshot within 0.02 m. The extractor previously omitted `ElevatorPanel`;
the server now validates the received ID and actual verification point, transforming cabin panel
coordinates with the moving chamber, instead of checking the center of the cabin or door.
Unknown IDs are rejected. The radius is unchanged.

The same oracle revealed that two HCZ Nuke floor doors have identical hierarchy paths. Previously
the extractor collapsed them and both doors received one sibling's group. The snapshot had two
doors in each Nuke group, whereas Rust had one and three. The extractor now preserves Unity
component identities and uses them to choose the right templates; the oracle test now finds two
per group. When old extracts cannot disambiguate sibling paths, those objects are reported missing
instead of silently choosing a sibling. Regenerate **both** `data/world/identities.json` and
`data/world/mapgen.json` (the `identities` and `colliders` extractor targets); the latter also
regenerates collision and elevator data. The previous local files were backed up under
`data/research/round51-before-extract`.

The native panel chooses the disabled material from the relevant door's `ActiveLocks`, and
refreshes on chamber sequence and elevator lock changes. A wrong Nuke group is a real defect,
but it does not prove the cause of the owner's red lock on other elevators. The oracle test also
checks the initial group, destination and waypoint bytes for each chamber and the destination
dirty mask and delta against the original serialization order. Lock events, actual delivery,
late join, map changes and client rendering still need
end-to-end verification. Collider ownership for other ambiguous same-name hierarchy paths and
collision geometry also needs additional audit. Doors, lockers, pickups and SCP-914, FPC message
versus motor update ordering, and rapid interaction while running are not fully audited.

## Client checks still required

Use the current production build via `Start-SLRusted.ps1 -Profile Recommended`; use
`-Profile Round45` for the preserved Round 4.5 binary. With the owner's graphical client, record
the map seed and connection, then check every floor and cabin panel in both directions, red lock
versus actual door lock, join while stationary and while moving, and repeat after a map change.
Enable `SLRUSTED_INTERACT_TRACE=1` and `SLRUSTED_MOTOR_TRACE=1` for a short run. Reproduce
walking and sprinting interaction, then separately Noclip at ordinary and extreme speeds,
disabling it in the air and on the floor, dynamic speed changes, teleport and role change. Keep
the raw logs locally and compare each refusal reason independently; positional divergence alone
does not establish the cause of an interaction failure.
