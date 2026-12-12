# Alpha 4: first contact of the janitor keycard

Baseline: `a875f26527afa7af61d5f77c9b3b076611381775` plus the existing working tree, Windows Debug. Reference: original 14.2.9, Unity 6000.0.43f1; Rapier 0.36.1, sequential replay. No change to the gameplay contact solver. This is a compatibility limit, not a contact or sleep parity pass.

## Paired run

Use the fresh `native-contact/out-isolated/gameplay-pickups-v1.json`, not the older inventory-only dump. Replay takes position, orientation, linear/angular velocity and mass from sample 0 and builds the floor from the extracted map for seed `260866326`. The keycard starts at `(31.3171425, 100.91, 79.23)` at rest; the older case starts at a different X despite having the same seed. Rapier normalizes the recorded quaternion. The two Rapier floor facets under the card are from the extracted `PrisonChamber` mesh. The World Y of their surface (`99.97158`), floor normal (approximately `(-2e-13, 1, -1.63e-7)`), and the three floor-projected capsule contact positions match the Unity readback at the trace precision. This establishes the local contact surface; the Unity callback does not expose cooked triangle IDs or full mesh data, so it is not a bitwise comparison of cooked meshes. At the start of step 21 both runs have Y ≈ `100.08595`, Vy ≈ `−3.924`, and zero angular velocity. The 14.2.8 and 14.1.3 trees corroborate the box and two X capsules and the runtime assignment of `ContinuousSpeculative`; they were not used to obtain the impulse measurements.

Unity reports its contact callback at relative fixed-time index 20, while the resulting motion first appears in sample 21. Here step N denotes the transition from sample N−1 to sample N. The first-impulse step, not the pair-presence step, is the comparison point:

| Engine | Step 21: Vy / Wx | Step 22: Vy / Wx |
|---|---:|---:|
| Unity | −1.696181 m/s / +1.994837 rad/s (first impulse) | −0.345906 m/s / +1.204488 rad/s |
| Rapier before and after adding diagnostics | −4.120203 m/s / 0 rad/s (no solver contact) | +0.003110 m/s / −0.914831 rad/s (first impulse) |

Parts at each engine's first impulse. Gaps are reported at manifold generation; `Lx` is the X component of the **normal** angular impulse about the pickup COM, `Σ[(r × Jn)·X]`, not angular velocity. Unity uses callback points; Rapier uses the frozen solver arms and the actual clustered solver manifolds (raw triangle manifolds do not carry the solved impulses).

| Part | Unity step 21: points; gap; Jn; Lx | Rapier step 22: solver points; gap; Jn; Lx |
|---|---|---|
| Box | 6; +48.876 mm; 0; 0 | 4 of 6 clustered; +4.999 mm; 0.0218101 N·s; −92.95 µN·m·s |
| Lower capsule | 3; +42.329 mm; 0.0242402 N·s; +36.38 µN·m·s | 3 of 3 clustered; −1.547 mm; 0.0213850 N·s; +32.30 µN·m·s |
| Upper capsule | no callback pair | tracked broad-phase pair, no manifold |

The lower capsule gives positive `Lx` in **both** engines. In Rapier the box is loaded asymmetrically across Z: the two points with arm Z ≈ +6.48 mm carry 0.01794 N·s combined, vs. 0.00387 N·s on the opposite side (arm Z ≈ −6.00 mm). This yields net normal `Lx` ≈ −60.64 µN·m·s, enough to explain the direction of the flip. Unity's +36.38 µN·m·s agrees with its measured `ΔWx` and inertia. Rapier's normal moment alone is more negative than its measured angular momentum change (about −16.8 µN·m·s). Do not treat the difference as a per-point friction measurement: Rapier's default `Simplified` solver applies a shared friction constraint, and its writeback exposes the final-substep warm-start tangent/twist values, not the full-step tangential impulse. The trace labels warm-starts separately; zero `jt_first` in this path does not mean no friction.

## Compatibility limit

- **Generation:** At step 21 the Unity `ContinuousSpeculative` run already has capsule and box points beyond the combined 20 mm static contact offsets. Rapier has broad-phase pairs for all three parts but no manifolds; the ordinary resting inventory drop has no hard or soft CCD and uses the fixed 20 mm prediction distance, zero skin. The relevant gap is the one at the start of collision detection, not the one after advancing step 21.
- **Solve:** The next step starts with the capsule already penetrating and the box only ~5 mm away. Rapier clusters the triangle manifolds per collider pair, deduplicates and reduces candidates (max four solver points), and both separate collider pairs now carry load. Its speculative positive-gap velocity term uses `max(dist, 0) / substep_dt`. The rejected soft-CCD trial on the older recording broadened generation using relative linear motion and did give contacts on step 21, but still loaded both pairs (box 0.01771 N·s, capsule 0.02266 N·s), kept `Wx` negative and worsened the keycard's peak trajectory error from 160.2 to 162.4 mm. Thus matching contact onset alone is insufficient. The observable incompatibility is first-step selection/loading of constraints across the compound shape; the closed Unity solver's exact speculative bias, reduction and ordering are not established by these measurements.

No per-item exception, material tuning, collision margin change, or solver replacement was made. Sleep is out of scope. The two traces distinguish the proven impulse/lever-arm cause of the sign from possible internal Unity implementation details.

## Reproduce and compare

From the workspace root with private extracted data and the private Oracle recordings present (do not redistribute):

```sh
p=AppData/development/pickup-parity
cargo build --locked -p sl-game --example unity_gameplay_pickup_replay --jobs 2
replay=target/debug/examples/unity_gameplay_pickup_replay.exe
SLRUSTED_PHYSICS_TRACE=1 SLRUSTED_PHYSICS_CONTACT_TRACE=1 "$replay" \
  "$p/native-contact/out-isolated/gameplay-pickups-v1.json" data \
  > "$p/contact-fresh-paired.log" 2>&1
"$replay" "$p/ordinary-inventory-14.2.9.json" data
```

The opt-in trace reads on the simulation owner thread after solver writeback, before any inventory free-fall correction, and does not rerun collision detection. The replay reuses net ID 1 across scenarios, so use the first case and its relative step indices. `contact-fresh-baseline.log` versus `contact-fresh-paired.log` has identical motion and summary lines (455 lines). The three saved inventory scenarios replay all 903 samples:

| Oracle case | Peak position error before → after | Sleep disagreements before → after |
|---|---:|---:|
| KeycardJanitor | 160.2 → 160.2 mm | 18 → 18 |
| GunCOM15 | 7.0 → 7.0 mm | 11 → 11 |
| Medkit | 8.7 → 8.7 mm | 15 → 15 |

The fresh keycard case on its different starting X has a separate peak position error of 159.8 mm. Do not use the full-run maxima to infer which step or collider diverged.
