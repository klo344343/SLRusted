# Morning gameplay integration and 14.2.9 audit

Date: 2026-11-30. Branch `integration/morning-gameplay`, baseline
`103520a5b217072f5c304801994ccc02b63dd9d6`.

## Integration

`night/06-scp-group-a` (`4d39312`), `night/07-scp-group-b` (`3fd7973`) and
`night/08-scp-items` (`eea8339`) were merged without conflicts as `1b05324`,
`1b8f9d3` and `e423b04`. The working tree was clean before every merge.

## Audit method

Every changed rule was checked against the read-only 14.2.9 sources under
`D:/SCP14/SCPSL-Unity/Assets/Scripts` and the dedicated-server assets. Only the
original C# was read; comments name the type or member, no decompiled code is
stored in the repository. `data/` stays git-ignored.

`data/world/identities.json` was regenerated in this worktree with the updated
`tools/asset-extract/identities.py` (`pry_block_mask`, `pry_anim_duration`),
using the asset-extract virtual environment on `D:`. The regenerated file is not
committed.

## Gaps found and fixed

### Breakable windows (SCP-173 glass, all window damage)

- `BreakableWindow.health` is serialized per prefab, not a fixed 30. The current
  prefabs use 5, 10, 20, 45 and 120 HP, and `_preventScpDamage` is set on one of
  them. `BreakableWindows::add_from_template` now reads `Health` from the
  extracted behaviour and falls back to the `= 30f` initializer only when the
  prefab omits it.
- `Scp173TeleportAbility.ServerProcessCmd` uses
  `Physics.OverlapSphereNonAlloc(..., 0.8f, ..., 16384)` and breaks every
  `BreakableWindow` hit. The port only compared window pivots. `damage_near`
  now runs `PhysicsWorld::overlap_sphere` on the Glass layer and maps each hit's
  group (the window net id) to its instance, so a large pane whose pivot is
  outside the radius still breaks when its collider is touched. The pivot check
  remains only as the no-collision-world fallback.
- Regression tests: per-window health, and a pane whose pivot is 2 m away but
  whose collider overlaps the 0.8 m sphere.

### SCP-096

- `Scp096TargetsTracker` constants were wrong in the port:
  `Vision096InnerAngle` 0.1 (was 0.52), `VisionTriggerDistance` 60 (was 50),
  `HeadSize` 0.12 (was 0.02) and `PostRageCooldownDuration` 10 (was 6). This
  made 096 much harder to trigger and shortened the post-rage cooldown.
- `Scp096MovementModule.UpdateSpeedAndOverrides`: docile 3.9, Distressed and
  Calming 3.3, Enraged 8, Charging 18.5, PryingGate 3.9. The port used 4.2 for
  docile/prying and 3.9 for the slowed states.
- `LockMovement` is `abilityState - 3 <= TryingNotToCry`, i.e. Charging and
  PryingGate, plus the cry ability's own lock. The port locked
  TryingNotToCry but not Charging; all three now lock.
- PryGate remains as implemented by the night work: command validation, door
  block mask/cooldowns, `RpcPryGate`, 2 s state, the 0.2 m / 200 damage sphere
  and the camera linecast. Note: on a pure dedicated vanilla server the
  `PryingGate` state is only reached through the host-only `ClientProcessRpc`
  path of `Scp096PrygateAbility`; this server sets it directly after
  `TryPryGate` so the documented gate-kill mechanic works without a host
  client. This is a deliberate dedicated-server normalization.
- Client QA is still required for the pry animation, sound and gate-kill
  feedback.

### SCP-106

- `Scp106HuntersAtlasAbility` costs `distance * 0.019` (was 0.015) and
  `min(estimate, distance * 0.019) + 0.15` on arrival.
- `Scp106MovementModule` grants `x1.2` speed after emerging (was 1.175).
- `Scp106SinkholeController` emerges with the last active ability's
  `EmergeTime`: 1.9 s after stalk, 1.0 s after the atlas (the port always used
  1.0 s).
- Pocket Dimension item lifecycle is now connected to pickups:
  `Scp106PocketItemManager` adds a timer/return position for every pickup that
  sits in the Pocket room, warns three seconds before a return, destroys
  recycled items, returns the rest to a roof position above a player outside
  Pocket (fallback: an HCZ/EZ room), and drops the track when the pickup leaves
  Pocket or is destroyed. The return position uses `FpcStateProcessor`'s mask
  and the original 64-candidate cap. The previous model existed but had no
  callers.
- Client QA: the returned pickup's rigidbody velocity is approximated by a
  teleport (position and rotation are authoritative).

### SCP-939

- `ScpAttackAbilityBase.BaseCooldown` for the claw is 0.8 s; the 0.2 s
  `TolerantAbilityCooldown` tolerance applies to the readiness check, not to
  the triggered duration. The port triggered 0.72 s.
- `Scp939AmnesticCloudInstance` keeps the network object alive for
  `_destroyTime` after the hazard is destroyed (`ServerUpdateDestroyed`) so the
  client can fade it. Both the failed placement and the natural expiry now set
  `destroy_at` and destroy the object after that delay instead of immediately.
- The night work's `PauseAll`, per-attacker `_individualCooldown`, attacker-only
  `AmnesiaVision` clear and lifecycle were re-checked. `OnAttacked` is invoked
  by `ScpAttackAbilityBase.ClientProcessRpc` in vanilla and therefore does not
  reach a dedicated server; the port also pauses the cloud on a claw hit. This
  is kept as the same deliberate dedicated normalization and is noted here
  rather than hidden.
- Mimicry recording/playback and ripple placement remain MISSING (voice relay
  work, no server-side port yet).

### SCP-3114

- `Scp3114Slap.DamageAmount` is 15 (was 20).
- Every slap hit grants 25 Hume Shield
  (`HitHumeShieldReward`), not only a kill, and the port used 175. A hit that
  is not lethal now also triggers the slap line; a kill triggers the kill line.
- Night work on `Scp3114History.ResetObject`/disconnect was re-checked: the
  live connection-to-instance mapping is dropped on disconnect while the
  round-wide history remains.

### SCP-079

- The scanner countdown (20), 3.2 s scan delay, 7.5 s `Scanned` effect and the
  scanner RPC bytes were re-checked against `Scp079ScannerSequence` and the
  night fix is correct.
- The recontainer (`Scp079Recontainer`) was already implemented in the
  baseline: gate locking, generator progress announcements, the last-SCP-death
  path, the activator glass, CASSIE countdown callback, `NoPower` HCZ lockdown
  and the `RecontainmentDamageHandler`. It was re-read against the C# and no
  change was needed.

### SCP-127

- The night cleanup matches `Scp127TierManagerModule.OnAnyPlayerDied` (remove
  the victim's record from every instance and send one Tier1/0 stats RPC per
  existing record) and `OnPlayerRemoved` (no RPC on disconnect). The
  workspace test `scp127_owner_death_resets_the_record` passes.

## Verification

All commands used `CARGO_TARGET_DIR=D:/SLRusted-night/target-claude`,
`CARGO_BUILD_JOBS=2` and TEMP/TMP/TMPDIR on `D:`.

- `cargo fmt --all` — passed.
- `cargo clippy --workspace --all-targets -- -D warnings` — passed.
- `cargo test -p sl-game --lib` (windows, scp096, scp106, scp939, scp3114,
  scp079, pocket) — passed.
- `cargo test -p sl-game --test scp106 --test scp079 --test scp939 --test scp127`
  — passed.
- `cargo test --workspace --no-fail-fast` — 200 result groups, 1821 passed, 0 failed,
  2 ignored (`live_central_server_token_key` and the ignored benchmark). The data-backed
  suites ran against the regenerated `data/world`; nothing was skipped for missing files.
- `cargo build --release -p slrusted` — see the build log of the final run.

## Remaining / client QA

- SCP-939 mimicry and ripples: MISSING.
- SCP-079 recontainer: IMPLEMENTED but never accepted with the real client
  (CASSIE timing, gate animation, activator).
- Client acceptance is required for every visible/audible change in this
  report: window breaking, 096 pry/rage timings, 106 atlas/emergence, 939
  cloud fade and claw cadence, 3114 slap feedback, 127 tier RPCs.
- `data/world/identities.json` must be regenerated with the updated extractor
  in any other checkout.
