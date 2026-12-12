# Alpha 4: ordinary pickup sleep and SCP-018

Unity 14.1.3 and 14.2.8 set `m_SleepThreshold = 0.005`; the 14.2.9 extraction stores its f32 value `0.004999999888241291`. This is a kinetic-energy threshold per unit mass, not a linear velocity cutoff. Rapier's activation also depends on velocities, pose drift, and an accumulated quiet interval (`0.5 s`). The opt-in trace records kinetic energy per mass and the activation timer after solver writeback, before the inventory free-fall correction. No global solver settings or item-specific sleep timers changed.

| Ordinary drop | First Unity sleep sample | First Rapier sleep sample (saved / fresh) | Max position error, saved / fresh |
|---|---:|---:|---:|
| KeycardJanitor | 48 | 66 / 68 | 160.2 / 159.8 mm |
| GunCOM15 | 39 | 50 / 50 | 7.0 / 3.9 mm |
| Medkit | 35 | 50 / 50 | 8.7 / 8.7 mm |

The saved Rapier energy enters its sustained below-threshold range around samples 39, 24 and 22, respectively. Contacts and stabilization still affect the actual transition. Matching the configured scalar does not imply matching PhysX's activation or the sleep sample.

14.2.9 `PickupStandardPhysics` and the Rust network regressions cover one final sleep snapshot, no repeated sleeping updates, immediate update on wake and a 0.25 s active update interval. Physics regressions cover owner-thread wake from a nonzero impulse, no wake from a zero impulse, and explicit wake of retained pickups. Previous validation: 110 physics tests, 16 strict drop tests and the targeted pickup network unit test passed.

## SCP-018

`TrySphereCast` adds a locally computed `normal * radius - direction * margin` offset to the world-space hit point before waypoint quantization. The previous Rust expression performed two world-scale additions/subtractions and could round twice. The regression exercises a world coordinate where the two expressions differ. No shared query or solver settings changed.

The explicit 14.2.9 interval capture (`native-contact/out-isolated/gameplay-pickups-v1.json`, seed 260866326) gave zero observed handoff position/activation delay, 0.2363 m first-flight sample error, and 7.9277 m maximum position error over six seconds, unchanged by the offset correction. Evaluating the native interval endpoints at the recorded horizontal phase reproduced the interpolation within 9 micrometers (291 samples); unaligned frame timestamps are not a direct contact-error measure. The first compared predicted endpoints agree; later contacts still diverge (notably the tunnel ceiling near 2.58 s, after which the native trajectory gains a lateral component). This is not full SCP-018 trajectory parity. See also [the earlier normal investigation](alpha2-physics.md).

For client acceptance use the isolated 120 TPS candidate, verify the server is listening on loopback, then compare the three ordinary inventory drops and an SCP-018 throw separately (handoff, first bounce, later rebounds). No original client was launched. Strict release preflight remains blocked by private SLForge fixtures; local offline smoke does not establish online or plugin readiness.

## Local Windows candidate

- Directory: `AppData/development/alpha4-pickup-sleep-scp018-win120/`.
- Built with `cargo build --locked --release -p slrusted --jobs 2` from `a875f26527afa7af61d5f77c9b3b076611381775` plus uncommitted changes.
- `slrusted.exe` SHA-256: `58c429bf6cdb9526979d541838950e4604cc191d7a0ff644189fc36d6e60fd29`.
- From that directory run `slrusted.exe --config slrusted.toml -appdatapath AppData` and connect to `127.0.0.1:7777`.
- Config: `online=true`, `refresh_keys=true`, `listing=false`, `idle_mode_enabled=false`, `tickrate=120`. Offline smoke used a separate port and AppData; it generated 106 rooms, bound UDP at 120 TPS and exited cleanly on `quit` (code 0). Online startup and the original client were not tested.
- SCP-018 suite: 17 unit tests including the explicit native replay; `scp_throwables`: 9 integration tests. Workspace Clippy `-D warnings`, format and diff checks passed. Strict preflight with workspace data and 14.2.9 Managed still stops at `SLFORGE_NETHOST`.

## Follow-up differential verification

The installed 14.2.9 assembly was decompiled with ILSpy: the prediction and contact-offset operation order agrees with the 14.2.8 reference. The existing isolated capture shows the following outgoing velocity differences (Euclidean norm) and Rust-minus-native endpoint time differences; these are prediction endpoints, not render-frame timestamps.

| Endpoint time (s) | Velocity difference (m/s) | Time difference (ms) |
|---:|---:|---:|
| 0.977082 | 0.000003 | <0.001 |
| 0.987911 | 0.000004 | <0.001 |
| 1.223524 | 0.000003 | <0.001 |
| 1.466979 | 0.005536 | <0.001 |
| 1.694895 | 0.005590 | 0.0092 |
| 1.934005 | 0.005640 | 0.0201 |
| 2.163527 | 0.005697 | 0.3874 |
| 2.178720 | 0.005744 | 0.0292 |
| 2.403442 | 0.005793 | 0.3344 |
| 2.582517 | 1.760510 | 0.3584 |
| 2.760401 | 1.776666 | -0.8100 |

The first measurable contact discrepancy is already documented in the Alpha 2 investigation; the ceiling event is not the first divergence. No new validated correction was established. Two historical captures replayed successfully with maximum sampled errors 7.9545 m and 0.5754 m respectively. The independent seed 507630272 capture fails the existing handoff vertical-speed assertion, so it is not a pass. Existing candidate hashes reverified; no new executable produced in this follow-up. The existing release smoke and strict-fixture limitations above continue to apply.

## SCP-018 handoff: controlled 14.2.9 contacts

The saved seed `507630272` starts the ball at 0.5 kg with zero angular velocity. A new native capture reports a diagonal inertia tensor of `0.000435356429 kg m²`, and the projectile material has static and dynamic friction 0.3. At the handoff the native body has vertical velocity `1.022341 m/s` and angular velocity `21.864311 rad/s` about X; the simplified Rust path starts prediction at `1.430401 m/s` and does not resolve a tangential angular impulse.

The first native callback in the saved capture names `PrisonChamber`, whereas Rust's closest sweep hits a poster in front of it. An opt-in native contact-event capture at the same launch point observed both pairs in one fixed step. In a separate Unity physics scene containing the same sphere and cloned world mesh colliders, the poster alone reproduced the native outgoing vertical and angular velocities; the chamber alone gave `1.430396 m/s` and almost zero rotation, and both together gave the poster result. Thus a second collider is not required for this discrepancy. With a box instead of the poster and the same close gap, the outgoing vertical velocity was `1.259268 m/s`: a single fixed friction correction is not supported by these observations.

No gameplay fix is claimed. The handoff replay assertion remains enabled, now reporting the seed and both measured velocities on failure. The extracted meshes and native captures remain private under `AppData/development/pickup-parity/`.

An isolated 14.2.9 dedicated-server probe also intercepted actual `TrySphereCast` calls. In a new seed `260866326` throw, the cast from approximately `(31.3203125, 100.592186, 73.26172)` used incoming velocity `(-0.0000364305, -12.5532188, 10.6917114)` and returned the `Tunnels` collider, triangle index 0, distance `0.7165333 m`, and normal `(-0.000081686, 1, 0)`. This is a different incoming velocity and a different normal from the earlier isolated cast, so it does not establish parity for the older prediction. The returned hit point had already been offset by `TrySphereCast`; the probe did not establish the cooked triangle vertices or the native closest-point calculation. A general sphere-cast correction remains open.
