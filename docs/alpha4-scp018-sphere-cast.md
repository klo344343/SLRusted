# Alpha 4 — SCP-018 prediction: sphere-cast geometry

Scope: only the queries after handoff. The existing SCP-018 handoff and local
PGS code are unchanged. No new Unity samples were collected. Measurements use
the private `AppData/development/pickup-parity/alpha4-handoff-native/out-actual-cast/actual-casts.jsonl`
(43 hits, seed `260866326`, Unity 14.2.9) and the six saved trajectory replays.

## Identical inputs, different impact features

| Query | Unity | Rust (unchanged gameplay) |
|---|---|---|
| 4 | Tunnels / 0, `0.7165333 m`, `[-8.1686e-5, 1, 0]` | Tunnels, exported triangle 0, face, `0.71653324 m`, `[0, 1, 0]` |
| 10 | Tunnels / 22, `1.31758463 m`, `[-0.0007351996, -0.9966039, -0.08234236]` | Tunnels, exported triangle 23, face, `1.31737030 m`, `[0, -1, 0]` |

Reduced tests in `scp018_cast_geometry_tests.rs` use the captured origins,
directions, radius (`0.0467 m`), query limits and the extracted rigid placement
plus uniform scale (`0.72744906`). Original indices are from the mesh export,
not Rust's leaf numbering. Rust's `TriangleMesh::new` reorders triangles for
its own BVH. The native hit indices refer to the source mesh; the capture does
not contain the PhysX cooked BV4 visitation order.

- At #4 the exported triangle is horizontal. Reconstructing the normal from the
  sphere center and closest triangle point, instead of returning the face
  normal, gives `[-4.0843e-5, 1, 0]`: half of the recorded lateral component.
  Changing just the grouping of the closest-point sum did not close the gap.
- At #10 triangles 22 and 23 share a diagonal. Cast against 22 alone, Rust hits
  that edge at `1.31758630 m` and obtains the native normal to the logged
  precision. Against 23 it hits the face about `0.214 mm` earlier than the
  native hit. Reordering the two source triangles does not change the current
  Rust result when both are present. Both exported faces have the same
  opposition score on the recorded input. Thus the large normal error is
  caused by **feature/triangle selection**, not a missing ability to compute
  the edge normal. It is not established why the native cooked query retains
  22 instead of 23, or whether 23 is visited as a candidate in that query.
- #37 selects a different collider in Rust (a drawing instead of the chamber
  floor). This bounds the distance/position error over the 43 calls; it is not
  evidence of a triangle-sweep arithmetic error, and was not changed.

## Local compatibility experiment — not enabled

References: PhysX 4.1 [`GuSweepSphereTriangle.cpp`](https://github.com/NVIDIAGameWorks/PhysX/blob/4.1/physx/source/geomutils/src/sweep/GuSweepSphereTriangle.cpp),
[`GuSweepTriangleUtils.cpp`](https://github.com/NVIDIAGameWorks/PhysX/blob/4.1/physx/source/geomutils/src/sweep/GuSweepTriangleUtils.cpp),
[`GuSweepsMesh.cpp`](https://github.com/NVIDIAGameWorks/PhysX/blob/4.1/physx/source/geomutils/src/mesh/GuSweepsMesh.cpp).
The experiment was scoped to the SCP-018 prediction call: selected one feature
from the shifted-plane barycentric region instead of trying all edge capsules,
used the documented near-hit alignment rule, and reconstructed the final
normal from the closest point. It kept Rust's BVH and primitive routines, so
it is not a port of PhysX cooking or traversal. No mesh/seed exceptions.

All 43 queries hit before and after. RMS normal-vector error was `0.013798 →
0.012569` (12 improved, 29 unchanged within `1e-8`, 2 worsened). Maximum
normal-vector error stayed `0.082416` (#10). The maximum absolute distance
and adjusted-point errors stayed `1.1133 mm` and `1.1127 mm`, respectively
(#37). #43 improved from `0.036780` to `0.000165` normal-vector error.

| Saved scenario | Seed | Maximum position error, baseline → experiment |
|---|---:|---:|
| `alpha4-handoff-native/out-actual-cast` | 260866326 | 12.2470 → 12.2472 m |
| `alpha4-handoff-native/out-exact` | 507630272 | 10.5571 → 10.3443 m |
| `alpha4-handoff-native/out` | 507630272 | 0.3850 → 0.4726 m |
| `alpha4-cast-native/out` | 260866326 | 6.7043 → 0.2732 m |
| `native-contact/out-isolated` | 260866326 | 7.9277 → 7.9257 m |
| `native-contact/out` | 507630272 | 10.4706 → 10.2680 m |

All six existing replay tests passed their original checks in both runs.
Those checks are not full-trajectory acceptance criteria. Since the
experiment leaves #10 unresolved and regresses an independent recording,
only the geometry tests remain in the source tree. The experimental diff and
logs are stored under `AppData/development/pickup-parity/sphere-sweep/`.
No new Release was produced. To distinguish native candidate pruning from
rounding or cooked vertex/winding differences, the missing evidence is which
of 22 and 23 each reaches the native narrow-phase callback and with what
transformed vertices and alignment score. The existing managed hit capture
cannot provide that internal state.

## Follow-up: keepTriangle retained; impact reconstruction rejected

The previous closest-point experiment was archived in
`AppData/development/pickup-parity/sphere-sweep/group-impact-reverted.patch` and
removed from the active path. Only candidate selection remains: the accepted
hit retains the original sweep's distance, point and normal. The reduced tests
cover the native scale, baked scale, vertex cycles, both triangle orders, and
an additional native cast at the continuous Rust input near bounce #10.

- **A — identical inputs.** The 43-hit capture has normal RMS `0.000976381`
  with KeepTriangle. At #10 the normal and adjusted point match; the distance
  differs by `+1.669 µm`. At #4 the point and rounded waypoint match, but the
  planar Rust normal omits the native lateral component. A trial using ordered
  world transforms and the PhysX scalar closest-point reconstruction for face
  hits matched #4's normal on both native inputs, preserved #10 on the 43-hit
  capture, and reduced that capture's RMS to `0.000024897`. It did **not** pass
  continuous-trajectory comparison and is archived as `resume-face-fixed.patch`.
- **B — continuous state.** For `out-actual-cast`, the first captured cast
  already starts with different `Vx` (`−3.5405e−5` Unity, `0 m/s` Rust). The
  missing fourth-contact lateral normal is the first clearly amplified response
  difference; using the exact Unity input it changes outgoing `Vx` by about
  `0.00207 m/s` without changing the rounded waypoint. In `out-isolated` the
  first material `Vy` mismatch is at the same floor bounce, `1.466979 s`:
  `12.670933` versus `12.667404 m/s`. At the ceiling (`2.163527 s` native),
  the rounded Z differs by one step (`3.906 mm`). The retained Rust path still
  selects the native edge at the tenth contact on its continuous input, as
  verified by replaying that input in the native mesh Oracle.
- The separate `out-regression` capture (39 hits) also exposes a **different**
  #10 input: origin Z `77.742455` instead of `77.73855`. On the identical
  `out-regression` input, the Rust and native distances and rounded waypoints
  agree but the returned normals differ (`Nx +0.030944` versus `−0.071253`);
  the face-only trial does not fix this. Agreement on one #10 input is not
  sufficient evidence for the neighboring-contact calculation. Rust's leaf
  order is not Unity's source triangle numbering.

| Saved scenario | KeepTriangle retained, max m | Face-only trial, max m | First observed continuous discrepancy |
|---|---:|---:|---|
| `alpha4-handoff-native/out-actual-cast` | 0.3014 | 12.5553 | Initial `Vx`; amplified by floor bounce #4 |
| `alpha4-handoff-native/out-exact` | 10.5570 | 10.3443 | At `1.519754 s`: waypoint X `+19.531 mm`, outgoing `Vy −0.014857 m/s` |
| `alpha4-handoff-native/out` | 0.3850 | 0.4000 | At `1.961671 s`: outgoing `Vy −0.008525 m/s` with matching waypoint |
| `alpha4-cast-native/out` | 6.7043 | 0.2652 | At `2.279665 s`: waypoint X `+31.250 mm` before the later velocity divergence |
| `native-contact/out-isolated` | 12.4076 | 14.0081 | Floor bounce #4, before the ceiling and edge contacts |
| `native-contact/out` | 10.4705 | 10.2680 | At `1.519754 s`: same discrepancy pattern as `out-exact` |

The six replays passed unchanged assertions in both runs; their maximum errors
are not acceptance thresholds. The table locates observed state divergences,
not independent-query causes where no exact cast capture exists. Full logs
and patches are under `sphere-sweep/resume-*`; no new Release was produced.

## Waypoint quantization follow-up

The 14.2.9 `RelativePosition` constructor multiplies the waypoint-relative
coordinates by 256 and casts to `short` (truncation toward zero). Both a hit and
a missed 0.1f cast store this compressed result; the next cast starts at the
decoded position. The hit-time increment is a float division promoted to a
double; missed steps add the exact double representation of `0.1f`. These
rules already match Rust. The separately verified interpolation fix squares
elapsed before applying half gravity, matching `GetFreefallHeight`; it does
not change prediction state and did not materially change the measured paths.

- On identical inputs, none of the 43 main or 39 additional hit queries changed
  the packed waypoint. Replaying the intervening misses from the native hit
  point and normal reproduced the native next origin in all 79 inferable
  intervals. The main capture boundary after hit #33 is not one such interval.
- Substituting only the Rust contact point did not change those origins.
  Substituting the Rust normal changed the next origin after hit #29 in the
  main capture (`X +39.0625 mm`) and after hit #10 in the additional capture
  (`X +171.875 mm`, `Y −11.71875 mm`). Hit #4 has the same packed waypoint
  and yields the same next origin when tested independently; it nevertheless
  changes outgoing velocity, which carries through subsequent bounces.
- In the continuous `out-regression` replay, the ceiling approach starts
  after hit #6 at the same packed waypoint. On the first miss the two raw Y
  values (`101.334389` vs `101.334030 m`) straddle a cell boundary: Unity
  packs Y as 347, Rust as 346. The second miss preserves the one-cell gap
  (651 vs 650). A regression captures this with both recorded velocities.
  Quantization amplifies the velocity difference; changing its rules would
  not fix the cause. The prior normal reconstruction remains inactive.

| Recording | Maximum position error, m |
|---|---:|
| `alpha4-handoff-native/out-actual-cast` | 0.3014 |
| `alpha4-handoff-native/out-exact` | 10.5570 |
| `alpha4-handoff-native/out` | 0.3850 |
| `alpha4-cast-native/out` | 6.7043 |
| `native-contact/out-isolated` | 12.4076 |
| `native-contact/out` | 10.4705 |
| `native-contact/isolated/out-regression` | 12.3003 |

All seven existing replay checks passed without looser tolerances; the
remaining trajectory errors above prevent release validation. Logs and
reproduction script: `AppData/development/pickup-parity/sphere-sweep/quant-pass/gaps-final/`.

## Diagnostic PhysX 4.1 scalar mesh sweep

`sl-physics/src/physx_sphere_reference.rs` ports the single-sided sphere mesh
query: vertex-space bounds, unscaled local versus scaled world narrow phase,
reflected winding, sphere–triangle face/edge/vertex tests, candidate selection,
and closest-point reconstruction at the impact center. Scalar expressions
follow the public PhysX 4.1 source (`GuMidphaseBV4`, `GuBV4_SphereSweep`,
`GuSweepsMesh`, `GuSweepSphereTriangle`, `GuIntersectionRayCapsule`, and
`GuSweepTriangleUtils`). The diagnostic works with the exported affine and
Rust BVH; it does **not** reproduce the cooked BV4 stream, the original separate
pose/scale inputs, or the native compiler's arithmetic reassociation.

Captured queries run both implementations on the same decoded `f32` inputs.
The new diagnostic prints `to_bits()` for the managed inputs, applied maximum
distance, and outputs (distance, adjusted point, normal), including signed zero.
The archives use `Single.ToString("R")`; they do not contain a raw native query
or raw native hit point before the managed offset. Direction normalization is
reconstructed from the 14.2.9 managed wrapper, not observed in the binary.

| Captured queries | Normal RMS, current → reference | All output bits equal, current → reference |
|---|---:|---:|
| `out-actual-cast` (43) | 0.000976381 → 0.012568587 | 13 → 23 |
| `out-regression` (39) | 0.011417981 → 0.000075825 | 11 → 21 |

Both paths returned a hit on all 82 inputs. On the main #4 the normal error
halves (`8.1686e−5` → `4.0843e−5`), without changing the point or distance.
On the main #10 the reference picks the planar hit (distance error `−214.338 µm`)
instead of the native edge; current KeepTriangle returns the exact normal and
`+1.669 µm` distance error. The additional #10 shows the reverse: the reference
matches the native distance, adjusted point and normal bit for bit on that input.

Run the identical-input and continuous diagnostics with
`AppData/development/pickup-parity/sphere-sweep/reference-pass/replay.sh`.
`SLRUSTED_ORACLE_018_REFERENCE_MESH=1` selects the alternate mesh sweep only in
the Rust **unit-test** prediction loop. No runtime switch selects this sweep.
Maximum continuous position error, measured over the seven saved recordings:

| Recording | Current, m | Reference, m |
|---|---:|---:|
| `alpha4-handoff-native/out-actual-cast` | 0.3014 | 12.2472 |
| `alpha4-handoff-native/out-exact` | 10.5570 | 10.3443 |
| `alpha4-handoff-native/out` | 0.3850 | 0.4726 |
| `alpha4-cast-native/out` | 6.7043 | 0.2732 |
| `native-contact/out-isolated` | 12.4076 | 7.9257 |
| `native-contact/out` | 10.4705 | 10.2680 |
| `native-contact/isolated/out-regression` | 12.3003 | 7.9875 |

All 14 runs passed unchanged replay assertions. The results reject enabling the
reference in gameplay: better aggregate bit equality and five improved
trajectories do not compensate for the main #10 and its continuous regression.
The active KeepTriangle, handoff, PGS, and quantization are unchanged. No Release
was built. The experiment checkpoint, individual replay logs and summary are
under `sphere-sweep/reference-pass/`.

## Earliest state mismatch (precise direction retained)

The first exact query of `exact-260866326-v2` already has a different
handoff state, before the prediction has used a sweep result. The positions
match bitwise. `Vx` is `0xb8147fff` (−35.405 µm/s) in Unity and zero in Rust;
`Vy` is `0x3fb71737` versus `0x3fb71760` (+4.888 µm/s in Rust). The initial
clock differs by one `f64` ULP. This identifies the stage, not a proven defect
in the PGS solver; its inputs, contact calculation and handoff are unchanged.

An opt-in Rust unit replay (`SLRUSTED_ORACLE_018_SEED_PREDICTION=1`, paired
with `SLRUSTED_NATIVE_018_CAST_BITS`) replaces the constructor's starting pose,
velocity and clock with the exact first cast after verifying that it is the
recorded handoff. The normal Rust update and all later casts still run. The
probe and bit logging are excluded from production.

- On identical velocities, the old magnitude matched 68/81 managed cast
  limits and directions. Computing the sum and square root in `f64` before
  rounding magnitude to `f32` matches 81/81. The first old mismatch is query
  #4, before any bounce (`maxDis`: `0x3fbd274c` vs `0x3fbd274d`). This does
  not change the separate native-query normalization or KeepTriangle.
- Native miss transitions match the existing gravity and `f64` clock
  increment 48/48. On 32 hits followed by another captured request, dividing
  distance by magnitude in `f64` matches the next clock 32/32, versus 0/32
  for the old `f32` quotient widened to `f64`.
- With exact initialization and those two fixes, the first nine request
  states match bitwise. At request #10 (after the first contact), the clock
  and origin still match, but outgoing `Vy` and `Vz` are each one ULP off.
  This separates reflected velocity arithmetic from free flight and handoff.

The bit audit, scripts, and individual logs are under
`AppData/development/pickup-parity/sphere-sweep/hybrid-pass/state-bits/`.

## Alpha 4 closeout: reflection

On exact native input, the managed reflection and rebound speed operation
order matches 32/32 outgoing velocities. The retained implementation rounds
the reflection factor and each component to `f32` after their wider expressions
and uses the existing wider magnitude. A regression checks the first exact
native rebound bitwise. The seven continuous replays passed their existing
assertions with unchanged maximum errors at the reported 0.1 mm precision;
the exact unseeded and diagnostic seeded replays both still measure 0.9291 m.
The remaining continuous divergence is not fixed. See
[Alpha 4 release notes](alpha4-release-notes.md) for the measurements.
The control source, experimental patch, status files and per-replay logs remain
local in `sphere-sweep/hybrid-pass/state-bits/{final,reflection}` and its parent.

## Hybrid sweep in gameplay

The first divergence after the reflection fix is cast #13: the prediction
sweep returns normal `[0, -0.99999994, 0]` instead of the native `[0, -1, 0]`,
so request #14 outgoing `Vy` is 2 ULP off. On identical captured inputs the
hybrid sweep (prediction triangle selection, PhysX reference contact
recomputation) matches 18 of 81 casts bitwise with roughly ten times lower
normal RMS than the prediction sweep, and in the seeded exact replay its
bounced segments stay bitwise equal through segment 7 instead of segment 2
(first difference: a 1 µs / 1 ULP endpoint at 2.178750 s). The gameplay
`TrySphereCast` path therefore now uses the hybrid sweep; the plain
prediction sweep remains only in the diagnostic legacy-direction entry point.
The reduced fourth-bounce fixture pins the native adjusted point and normal
bits, which the prediction sweep does not reproduce.

Continuous maxima over the seven recordings plus the exact-state recording
were re-measured through the gameplay path (all replay assertions pass,
unchanged tolerances): prediction → hybrid is 6.7043 → 0.5501 m
(`alpha4-cast-native`), 0.3014 → 1.2631 m (`out-actual-cast`), 0.9291 →
1.2464 m (exact seeded recording), and within 0.22 m on the remaining five,
whose ~10–12 m errors come from the earlier handoff state divergence, not
the sweep. The reference-only sweep is still not used in gameplay: it picks
the wrong feature on cast main #10/#31 where hybrid keeps the prediction
selection. Private logs are under `pickup-parity/autonomous2/scp018-hybrid/`.

## Handoff: all speculative contacts, local mesh normals

The first bitwise divergence was the handoff state itself: at the first exact
cast the native activation velocity is `[-35.405e-6, 1.430396, -14.700001]`
while Rust produced `[0, 1.4304008, -14.700001]`. Two causes were confirmed
with controlled captures and same-step queries:

- PhysX generates speculative contacts for every pair within the step's
  travel and resolves them in actor order. At the seed 260866326 handoff both
  the poster (gap 0.0435 m, normal `[0,0,-1]`) and the PrisonChamber mesh
  behind it (gap 0.0539 m) are in swept range; the native outgoing velocity
  is the chamber contact's response. In the seed 507630272 facility the
  generation order is reversed (poster instance before chamber) and the
  native outcome is correspondingly the poster's friction response
  (`Vy = 1.022341`). The Rust handoff now collects all cast hits, resolves
  them in facility generation order with per-contact restitution and the
  existing PGS friction model, and only then activates prediction.
- Mesh contact normals are generated in local space. The chamber triangle's
  world-space face normal is `[-1.96e-6, 0, -1]` (f32 cancellation at world
  magnitudes ~31–102 m), while the local face normal rotated to world is
  `[-1.192e-6, -1.63e-7, -1]`, which reproduces the native lateral velocity
  components. `PhysicsWorld::mesh_contact_normal` computes the normal in
  local space (face normal for interior features, centre-to-closest delta
  otherwise) and rotates it by the instance linear part.

With both fixes the activation velocity on the exact and actual-cast
recordings is bitwise equal in `Vy`/`Vz` and within 1 ULP in `Vx`
(`0xb8148000` vs native `0xb8147fff`); the poster-friction recording
(`out-exact`) keeps its small residual (`Vy` 1.0223688 vs native 1.022341,
inside the existing controlled-probe tolerance).

Continuous maxima through the gameplay path, hybrid-only → hybrid+handoff
(all replay assertions pass, unchanged tolerances):

| Recording | Hybrid | + handoff fix |
|---|---:|---:|
| `alpha4-handoff-native/out-actual-cast` | 1.2631 | **0.2851** |
| `sphere-sweep/.../exact-260866326-v2/out` | 1.2464 | **0.9291** |
| `alpha4-handoff-native/out` | 0.4000 | 0.4147 |
| `alpha4-cast-native/out` | 0.5501 | 0.7998 |
| `alpha4-handoff-native/out-exact` | 10.3443 | 10.3443 |
| `native-contact/out-isolated` | 12.4059 | 12.4068 |
| `native-contact/out` | 10.2680 | 10.2680 |
| `native-contact/isolated/out-regression` | 12.2985 | 12.2995 |

Remaining residuals, measured on identical inputs: the seeded exact replay
still first diverges at segment 7 (cast #26, t ≈ 2.178750 s, distance 130 ULP
below native in both the prediction and reference world-space sweeps). A
fused-multiply-add vertex transform matches that cast within 2 ULP but breaks
cast #31 (TUNNELS edge, plain transform bitwise native) by -15 ULP, so no
single vertex-transform grouping reproduces the native compiler's
reassociation on both; the plain form is retained. The ~10–12 m recordings
diverge materially at later edge/face boundary casts (e.g. the floor bounce
at 1.466979 s in `out-isolated`, outgoing `Vy` off by 0.0035 m/s), where the
native feature choice itself flips between runs at the same inputs within
displayed precision. Private logs are under
`pickup-parity/autonomous2/`.
