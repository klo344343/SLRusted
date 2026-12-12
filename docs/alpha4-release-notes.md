# Alpha 4 — SCP: Secret Laboratory 14.2.9

`0.1.0-alpha.4` is an unpublished Windows x86-64 client-QA candidate at 120 TPS.
It is the last planned Alpha 4 revision for 14.2.9; 15.0 Public Beta migration
is not part of this change. This is not a claim of full vanilla parity.

- Experimental Weapon Locker: native panel curves, moving colliders, and
  LockerWaypoint attachment. Owner previously accepted Jailbird and 3-X Particle
  Disruptor transport at 120 TPS. Original-client online late join on this
  candidate remains unverified; the server tests verify spawn/assignment/snapshot
  order. Offline late join and stale binding cleanup are still open.
- Ordinary pickups: corrected drop position and prefab rotation, free fall
  (max pre-contact error 0.028 mm), and one snapshot on sleep, silence while
  sleeping and an immediate update on wake. [Keycard first contact](alpha4-pickup-first-contact.md)
  still differs; saved Oracle maximums are 160.2 / 7.0 / 8.7 mm (keycard,
  COM-15, medkit). [Sleep step timing](alpha4-pickup-sleep.md) is not identical.
- SCP-018: local PhysX PGS compatibility before handoff includes tangential and
  angular impulse, verified on poster, PrisonChamber, and BoxCollider controls.
  Gameplay retains KeepTriangle selection, precise direction normalization,
  wider speed and impact-time arithmetic, and the validated reflection order
  (32/32 exact native outgoing velocities). The mesh sweep now recomputes the
  selected triangle's contact with the PhysX reference (hybrid): identical-input
  bit matches rise from 10 to 18 of 81 casts and the seeded exact replay stays
  bitwise equal through segment 7 instead of segment 2. Captured-state injection
  remains diagnostic-only. The handoff now resolves every speculative contact
  in the step's travel (in facility generation order) with mesh normals
  computed in local space, which makes the activation velocity bitwise equal
  in `Vy`/`Vz` on the exact recordings (within 1 ULP in `Vx`). Continuous
  maxima through the gameplay path: `out-actual-cast` 1.2631 → 0.2851 m and
  the exact recording 1.2464 → 0.9291 m after the handoff fix (hybrid values
  in parentheses in the Oracle doc); all replay assertions pass with
  unchanged tolerances. Four recordings still reach ~10–12 m through later
  edge/face boundary contacts. [Oracle details](alpha4-scp018-sphere-cast.md).

| SCP-018 recording | Max position error before → after reflection (m) |
|---|---:|
| `alpha4-handoff-native/out-actual-cast` | 0.3014 → 0.3014 |
| `alpha4-handoff-native/out-exact` | 10.5570 → 10.5570 |
| `alpha4-handoff-native/out` | 0.3850 → 0.3850 |
| `alpha4-cast-native/out` | 6.7043 → 6.7043 |
| `native-contact/out-isolated` | 12.4076 → 12.4076 |
| `native-contact/out` | 10.4705 → 10.4705 |
| `native-contact/isolated/out-regression` | 12.3003 → 12.3003 |

All seven replay assertions passed without changing their tolerances; passing
is not continuous trajectory parity. The exact-state recording measures
0.9291 m through the gameplay path after the handoff fix. Remaining late
sweep differences (seeded exact replay first diverges at segment 7) and the
~10–12 m boundary-contact recordings are documented in the Oracle doc.

## Validation and local package

- Reflection snapshot: 25 targeted SCP-018 tests, seven continuous replays,
  and strict targeted Clippy passed. Prior Oracle and targeted logs are retained
  under `AppData/development/pickup-parity/`.
- Retained validation: 110 physics tests, 16 strict ordinary-pickup integration
  tests, nine throwable integration tests and the dedicated pickup sleep/wake
  unit test passed. Four server-side locker/auth spawn-order checks passed.
  Strict Clippy for affected Rust packages and formatting checks passed.
- LiteNet: an existing harness exits with code 2 before either mode when
  `SL_MANAGED` is absent; this reproduces the missing port/verdict mechanism.
  With `SL_MANAGED` pointing to the local 14.2.9 Managed folder, both interop
  tests passed without a transport change. The old workspace log does not
  record its fixture environment; no new full-workspace pass is claimed.
- Windows local package: `AppData/development/alpha4-final-win120/`. Build and
  verification logs: `AppData/development/alpha4-final-validation/`. This uses
  locally generated game data; neither those data nor original assemblies are
  part of the Git checkpoint. The private SLForge preflight previously stopped
  at missing `SLFORGE_NETHOST`. Online startup and original-client acceptance
  are not covered by an offline smoke.

```powershell
Set-Location 'D:\SLRusted-alpha3\AppData\development\alpha4-final-win120'
.\slrusted.exe --config slrusted.toml -appdatapath AppData
```

Binds to `127.0.0.1:7777`; `online=true`, `refresh_keys=true`, `listing=false`,
`idle_mode_enabled=false`. See `SHA256SUMS.txt` in the local package.


## Pickup retest

The owner reported 11/14 PASS on `ed7c82b0`, with ordinary launch direction,
excess sliding (including unprimed grenades), and SCP-018 still open. This retest
changes only the inherited velocity of ordinary inventory throws. Native 14.2.9
`Inventory.CmdDropItem` reads `FpcMotor.Velocity` (displacement in one motor frame);
Alpha 3 and the initial Alpha 4 instead read the two most recent distinct pose
samples. A stopped player could therefore still add a sideways component before
any contact. The new field records stationary frames and clears on server moves;
it does not change motor positions or active projectile launch.

- Native camera pitch clamps to ±88°. The regression measures 108 initial motions
  across four real pickup prefabs and three yaw values, including the encoded
  pitch endpoints. It is not a new native throw capture or a client retest.
- The saved flat-box sliding control ends at 0.4868 m in PhysX and 0.5046 m with
  the existing Rust contact model (1.0141 m without its patch-friction adaptation).
  Neither the material mapping nor that contact model changed since Alpha 3;
  this control does not reproduce or resolve the reported pickup sliding. The
  free-fall position correction does not run for throws and stops at contact.
- SCP-018 and its previously validated fixes are unchanged. No shared cause for
  the client report has been established.

### Shallow throws — paired replays

Saved 14.2.9 / Unity 6000.0.43f1, seed 260866326, 20 ms fixed step.
Each replay starts from the same recorded pose, linear/angular velocities and
mass for that case. Five real prefabs × 2 pitches (3°, 12°) × 2 surfaces,
301 samples each. The free-floor set uses a passive clone of the actual thrown
pickup; the facility set includes wall impacts. The Alpha 3 and Alpha 4 replay
summaries are identical for both sets (this comparison starts **after** launch).

| Free floor, 3° | Unity final horizontal displacement, m | Alpha 3 / Alpha 4, m |
|---|---:|---:|
| KeycardJanitor | 4.2022 | 4.3380 |
| GunCOM15 | 3.9817 | 3.8431 |
| Medkit | 3.9517 | 3.8623 |
| GrenadeHE | 7.8452 | 7.9209 |
| GrenadeFlash | 8.5925 | 7.5393 |

This is not uniformly excessive travel. The HE grenade at 3° sleeps at step
170 in Unity but not within 300 steps in Rust. Principal inertias agree to
within 0.1% on the free-floor set; the first detectable upward impulse in Unity
arrives 1–2 steps earlier and without measurable horizontal impulse on this
floor, unlike Rapier. For example the 3° keycard receives about 0.00994 N·s
normal impulse at step 25 in Unity, versus 0.04178 N·s at step 26 in Rapier;
angular speed after those steps is 28.88 versus 45.47 rad/s. These are body
velocity differences with gravity removed, not per-contact friction estimates.
Unity uses ContinuousSpeculative; Rapier's moving inventory path uses hard CCD
and has a different contact response as well as a timing difference. Matching
mass moments or changing only the launch cannot establish contact parity.

Two native mechanisms were missing from the Rapier inventory path. Unity
clamps angular velocity to `maxAngularVelocity` (7 rad/s on these prefabs)
during velocity integration, before the contact solve; a contact may exceed
the limit within its step, and the next step clamps back. `CmdDropItem` also
raises the limit to the imparted throw spin when that spin is larger.
Separately, PhysX sleeps a body by kinetic energy per unit mass
(`sleep_energy_threshold` 0.005 here), while Rapier's gate needs the
farthest-point drift below 0.05 m/s for 0.5 s, which a slowly rolling body
essentially never satisfies. Rapier kept inventory bodies spinning at
20–45 rad/s and, for grenades, awake past step 300; the client therefore
kept receiving and locally simulating motion the native body had stopped.

The completed port applies both, scoped to ordinary inventory-drop bodies:
the per-body limit `max(7, |spawn spin|)` is clamped before each step, and a
body whose kinetic energy per unit mass stays below the extracted threshold
for Rapier's existing sustained interval is put to sleep. No friction,
inertia, solver settings or tolerances changed. On the paired facility
replays (same recorded initial pose/velocities) the 3° keycard final error
improved from 0.650 m to 0.134 m and its sleep tick from 98 to 64 (Unity 65);
the 3° COM-15 final error improved from 0.881 m to 0.104 m. Free-floor
sleep disagreements for HE 3° fell from 131 to 49 and Flash 3° from 121 to
35. Residuals remain: free-floor HE 3° final error grows from 0.076 m to
0.505 m (its sleep now occurs at step 219 instead of never; Unity 170), the
free-floor HE 12° body still never sleeps in Rapier (rolling without slipping
dissipates nothing there), and the facility 12° medkit peak error rises from
0.208 m to 0.427 m. Ordinary drops from rest are unchanged (keycard peak
159.8 mm, sleep disagreements 17–18). This still needs original-client
acceptance; the paired tables above are the pre-fix baseline. Private logs
are under
`AppData/development/pickup-parity/{shallow-oracle,autonomous,autonomous2}/`.

Autonomous candidate: `AppData/development/alpha4-autonomous-win120/` built
from this branch (Windows x64, 120 TPS, `online=true`, `refresh_keys=true`,
`listing=false`, `idle_mode_enabled=false`; see `SHA256SUMS.txt` there for the
executable hash). Offline loopback smoke on a separate port/config generated
106 rooms, bound UDP at 120 TPS and exited cleanly on `quit`. No original
client or online mode was exercised in this pass.
