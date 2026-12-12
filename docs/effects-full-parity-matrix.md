# Status effects: full parity matrix (14.2.9)

> Historical inventory and snapshot of evidence. Current open effects work is recorded
> in [the consolidation matrix](gameplay-coverage-matrix.md); historical counts do not
> establish current completeness.

This matrix inventories all **73** status effects in the extracted 14.2.9 schema and records
the server-side parity of each one. Facts come from the locally generated `data/schema/schema.json`,
`data/world/identities.json` (the `Player` prefab's `PlayerEffectsController`), and the locally
decompiled `Assembly-CSharp` sources. No game-derived files are committed.

Statuses:

- **IMPLEMENTED** — the server-observable lifecycle, modifiers and actions are ported and
  covered by a test or a dedicated integration module.
- **PARTIAL** — a server path exists, but a documented condition, modifier, interaction or
  network case is still missing.
- **MISSING** — no vanilla server activation or gameplay modifier exists in Rust; only the enum
  entry, availability and SyncList byte are present.
- **CLIENT_QA_REQUIRED** — the 14.2.9 server has no gameplay action beyond availability and the
  SyncList byte; visual/audio acceptance can only be checked with the official client.

`ID (None/Christmas/Halloween/AprilFools)` is the index in
`PlayerEffectsController._syncEffectsIntensity`, taken from the factory's filtered `AllEffects`
list. Holiday effects are excluded from `AllEffects` for the active holiday, so their ID is `-`.
Stock 14.2.9 compiles `HolidayType.None`: 56 available effects; Christmas 62, Halloween 69,
AprilFools 60.

Counts: **45 IMPLEMENTED**, **17 PARTIAL**, **5 MISSING**, **6 CLIENT_QA_REQUIRED**.

| # | Effect (Rust variant) | Script | ID (N/C/H/A) | Status | Evidence / gap |
|---:|---|---|---|---|---|
| 1 | `Scp1853` | `CustomPlayerEffects.Scp1853` | 0 / 0 / 0 / 0 | IMPLEMENTED | Danger stacks, the 4..20 byte, weapon/search/usable modifiers and conflicts are ported in `session/scp1853.rs`; Overwatch text needs the client. |
| 2 | `AmnesiaVision` | `CustomPlayerEffects.AmnesiaVision` | 1 / 1 / 1 / 1 | CLIENT_QA_REQUIRED | Lifecycle, availability and SyncList index only; the game has no server action (`LastActive` is client-side). |
| 3 | `AmnesiaItems` | `CustomPlayerEffects.AmnesiaItems` | 2 / 2 / 2 / 2 | PARTIAL | Lifecycle and sync are ported; `_blockedUsableItems`/`_blockDelay` are not in `identities.json`, so blocked-usable/reload pulses cannot be reproduced. |
| 4 | `Asphyxiated` | `CustomPlayerEffects.Asphyxiated` | 3 / 3 / 3 / 3 | PARTIAL | 5% stamina per tick, the zero-stamina 2 damage hit, `RainbowTaste` scaling and stamina-regen gate are ported; no in-game drowning activation source is wired. |
| 5 | `Scp1344` | `CustomPlayerEffects.Scp1344` | 4 / 4 / 4 / 4 | PARTIAL | Lifecycle and sync are ported; wearables, the X-ray provider and the invisibility bypass flag are client-side and not verified. |
| 6 | `Scp1344Detected` | `CustomPlayerEffects.Scp1344Detected` | 5 / 5 / 5 / 5 | PARTIAL | Active visors mark nearby enemy first-person players, including behind walls, and exclude stalking SCP-106. Client rendering and sound require verification. |
| 7 | `Bleeding` | `CustomPlayerEffects.Bleeding` | 6 / 6 / 6 / 6 | IMPLEMENTED | Tick interval from prefab, damage halving/clamp, medkit heal, SCP-500 damage reset and pulses to the owner plus spectators. |
| 8 | `Blurred` | `CustomPlayerEffects.Blurred` | 7 / 7 / 7 / 7 | CLIENT_QA_REQUIRED | Client post-process effect: availability, prefab order and SyncList byte are correct. |
| 9 | `Burned` | `CustomPlayerEffects.Burned` | 8 / 8 / 8 / 8 | IMPLEMENTED | A7 cone and candy activation, additive duration, medkit/SCP-500 healing, the `1 + 0.25 * RainbowTaste.CurrentMultiplier` damage modifier and `Spicy` application are ported. |
| 10 | `Concussed` | `CustomPlayerEffects.Concussed` | 9 / 9 / 9 / 9 | IMPLEMENTED | Healing by SCP-500/adrenaline/painkillers and additive Jailbird duration are ported; visuals need the client. |
| 11 | `Corroding` | `CustomPlayerEffects.Corroding` | 10 / 10 / 10 / 10 | PARTIAL | Tick damage, the `Vitality` gate and the stamina-regen gate are ported; `StaminaDrainPercentage` has no extracted/serialized value. |
| 12 | `PocketCorroding` | `CustomPlayerEffects.PocketCorroding` | 11 / 11 / 11 / 11 | PARTIAL | Pocket teleport, tick damage and movement penalties are wired; `_startingDamage` is absent from the extracted data. |
| 13 | `Deafened` | `CustomPlayerEffects.Deafened` | 12 / 12 / 12 / 12 | IMPLEMENTED | Flashbang/HE additive duration and SCP-500 healing are ported; mixer audio needs the client. |
| 14 | `Decontaminating` | `CustomPlayerEffects.Decontaminating` | 13 / 13 / 13 / 13 | IMPLEMENTED | Tick damage escalates by `max_health / 10 + 5 * ticks`; lifecycle and zone disable are covered. |
| 15 | `Disabled` | `CustomPlayerEffects.Disabled` | 14 / 14 / 14 / 14 | IMPLEMENTED | Speed multiplier with `RainbowTaste`, pocket-exit additive duration and expiry are ported. |
| 16 | `Ensnared` | `CustomPlayerEffects.Ensnared` | 15 / 15 / 15 / 15 | PARTIAL | `IMovementSpeedModifier` (multiplier/limit 0) and the sprint lock are ported; no vanilla activation source is wired. |
| 17 | `Exhausted` | `CustomPlayerEffects.Exhausted` | 16 / 16 / 16 / 16 | PARTIAL | One-shot stamina clamp to 0.5 on 0→nonzero and the 0/0.5 regen multiplier by current stamina are ported; no vanilla activation source is wired. |
| 18 | `Flashed` | `CustomPlayerEffects.Flashed` | 17 / 17 / 17 / 17 | IMPLEMENTED | Additive duration from flashbang/Jailbird/Orange candy, the `Blindness` conflict and `IntensityChanged`'s `intensity * 0.1f` time are ported; visuals need the client. |
| 19 | `Hemorrhage` | `CustomPlayerEffects.Hemorrhage` | 18 / 18 / 18 / 18 | PARTIAL | Sprinting tick damage with `RainbowTaste` and the `Bleeding` translation are ported; no vanilla activation source is wired. |
| 20 | `Hypothermia` | `InventorySystem.Items.Usables.Scp244.Hypothermia.Hypothermia` | 19 / 19 / 19 / 19 | PARTIAL | Exposure accumulation, forced state and the subeffect weapon/search/movement/HUME curves are partly ported; `_cooldownMultiplierPerExposure` is not extracted. |
| 21 | `Invigorated` | `CustomPlayerEffects.Invigorated` | 20 / 20 / 20 / 20 | IMPLEMENTED | Stamina usage multiplier, candy/adrenaline additive duration and expiry are ported. |
| 22 | `Poisoned` | `CustomPlayerEffects.Poisoned` | 21 / 21 / 21 / 21 | IMPLEMENTED | 2/4/8/16/20 tick curve, SCP-500 heal and pulses to owner plus spectators are ported. |
| 23 | `Scp207` | `CustomPlayerEffects.Scp207` | 22 / 22 / 22 / 22 | IMPLEMENTED | Stack table from `items.json`, state damage, speed, stamina, cola conflicts and SCP-500 heal are ported. |
| 24 | `AntiScp207` | `CustomPlayerEffects.AntiScp207` | 23 / 23 / 23 / 23 | IMPLEMENTED | Healing/AHP process, the one-shot lethal save at 1 HP, the 0.75 s damage and 2 s tesla immunity windows, the translation exclusions and the cooldown are covered by `tests/cola.rs`. |
| 25 | `Invisible` | `CustomPlayerEffects.Invisible` | 24 / 24 / 24 / 25 | IMPLEMENTED | SCP-268 activation, visibility flags and interaction cancellation are ported; model fade needs the client. |
| 26 | `Sinkhole` | `CustomPlayerEffects.Sinkhole` | 25 / 25 / 25 / 25 | MISSING | No `SinkholeEnvironmentalHazard` spawn path in Rust; `_slowAmount` and footstep clips are not extracted either. |
| 27 | `Stained` | `CustomPlayerEffects.Stained` | 26 / 26 / 26 / 26 | IMPLEMENTED | Tantrum speed multiplier and sprint lock are ported; footstep clips need the client. |
| 28 | `SeveredHands` | `CustomPlayerEffects.SeveredHands` | 27 / 27 / 27 / 27 | IMPLEMENTED | Item drop, prefab tick damage and interaction block are wired in `session.rs`/`scp330.rs`. |
| 29 | `RainbowTaste` | `CustomPlayerEffects.RainbowTaste` | 28 / 28 / 28 / 28 | IMPLEMENTED | Intensity table is applied to Bleeding damage, Disabled speed, Hemorrhage and Asphyxiated ticks; spectator text needs the client. |
| 30 | `BodyshotReduction` | `CustomPlayerEffects.BodyshotReduction` | 29 / 29 / 29 / 29 | IMPLEMENTED | Body-only `1/0.95/0.9/0.875/0.85` modifier is ported. |
| 31 | `DamageReduction` | `CustomPlayerEffects.DamageReduction` | 30 / 30 / 30 / 30 | IMPLEMENTED | Whole-body `1 - 0.005 * intensity` modifier and purple-candy additive duration are ported. |
| 32 | `MovementBoost` | `CustomPlayerEffects.MovementBoost` | 31 / 31 / 31 / 31 | IMPLEMENTED | `(100 + intensity)/100` speed multiplier and yellow-candy stacking are ported. |
| 33 | `Vitality` | `CustomPlayerEffects.Vitality` | 32 / 32 / 32 / 32 | IMPLEMENTED | Negative-effect gate (including Corroding), green-candy additive duration and SCP-021-J clearing are ported. |
| 34 | `Traumatized` | `CustomPlayerEffects.Traumatized` | 33 / 33 / 33 / 33 | IMPLEMENTED | Marker and spawn-protection gate, role-change deactivation and the global clear when the last SCP-106 dies are ported. |
| 35 | `CardiacArrest` | `CustomPlayerEffects.CardiacArrest` | 34 / 34 / 34 / 34 | IMPLEMENTED | First tick on the enable frame, 8 damage per second from the stored attacker, stamina usage and SCP-500/adrenaline heal. |
| 36 | `SoundtrackMute` | `CustomPlayerEffects.SoundtrackMute` | 35 / 35 / 35 / 35 | IMPLEMENTED | `Scp939FocusAbility.Update` mirrors `TargetState` into the effect on the server; the audio itself needs the client. |
| 37 | `SpawnProtected` | `CustomPlayerEffects.SpawnProtected` | 36 / 36 / 36 / 36 | IMPLEMENTED | Config-driven activation, damage cancellation, attacker-side zeroing without a pulse, owner + spectator pulses and the spawn-protection gate are ported. |
| 38 | `InsufficientLighting` | `CustomPlayerEffects.InsufficientLighting` | 37 / 37 / 37 / 37 | MISSING | `FpcStandardRoleBase.InsufficientLight` reads room darkness and the flashlight, which the dedicated server does not simulate; only enum and SyncList byte exist. |
| 39 | `Scanned` | `CustomPlayerEffects.Scanned` | 38 / 38 / 38 / 38 | IMPLEMENTED | SCP-079 breach-scanner activation is wired in `session/scp079.rs`; audio muting needs the client. |
| 40 | `Strangled` | `CustomPlayerEffects.Strangled` | 39 / 39 / 39 / 39 | IMPLEMENTED | SCP-3114 hold, `OpenInventory` block, `ServerSelectItem(0)`, hard zero speed limit, sprint lock and the strangle tick damage are covered by `tests/scp3114.rs`; the local look override has no server equivalent. |
| 41 | `MarshmallowEffect` | `InventorySystem.Items.MarshmallowMan.MarshmallowEffect` | - / 40 / 40 / - | IMPLEMENTED | Inventory drop, damage/speed/sprint modifiers, turn-back intensity, `SugarCrave` kill/turn-back and disabled-effect aftermath are ported. |
| 42 | `Ghostly` | `CustomPlayerEffects.Ghostly` | 40 / 41 / 41 / 40 | MISSING | `IFpcCollisionModifier.ProcessColliders` is a Unity collider override; no server activation or equivalent, only enum and SyncList byte. |
| 43 | `SilentWalk` | `CustomPlayerEffects.SilentWalk` | 41 / 42 / 42 / 41 | MISSING | `IFootstepEffect.ProcessFootstepOverrides` is client audio; only enum and SyncList byte exist. |
| 44 | `FogControl` | `CustomPlayerEffects.FogControl` | 42 / 43 / 43 / 42 | MISSING | No vanilla fog call site; `MaxIntensity = 13` and the SyncList byte are correct. |
| 45 | `Slowness` | `CustomPlayerEffects.Slowness` | 43 / 44 / 44 / 43 | IMPLEMENTED | `1 - intensity/100` speed with sprint disabled exactly at intensity 100. |
| 46 | `BecomingFlamingo` | `CustomPlayerEffects.BecomingFlamingo` | - / 45 / - / 44 | IMPLEMENTED | Holiday availability and the SCP-1507 role-change keep/clear split are covered by a unit test. |
| 47 | `Blindness` | `CustomPlayerEffects.Blindness` | 44 / 46 / 45 / 45 | IMPLEMENTED | Flashed conflict and SCP-500 intensity reduction to 15 are ported; visuals need the client. |
| 48 | `SeveredEyes` | `CustomPlayerEffects.SeveredEyes` | 45 / 47 / 46 / 46 | PARTIAL | Tick damage and prefab damage value exist; the `Scp1344HumanXrayProvider` source and client X-ray are not wired. |
| 49 | `PitDeath` | `CustomPlayerEffects.PitDeath` | 46 / 48 / 47 / 47 | PARTIAL | Extracted room and Nuke/Cargo elevator volumes activate `PitDeath` on entry. Fall damage is suppressed until the player lands or the effect reaches its fallback delay. The elevator sends the squish sound RPC. The animated Chaos vehicle trigger and client sound verification are pending. |
| 50 | `Scp559Effect` | `Scp559Effect` | - / 49 / - / 48 | PARTIAL | Holiday availability, ID 49 at Christmas, movement/stamina modifiers and the 0.8 reload / 0.7 draw / 1.1 recoil weapon parameters are ported; prefab visual/voice fields are not extracted. |
| 51 | `Scp956Target` | `Scp956Target` | - / 50 / - / 49 | IMPLEMENTED | Holiday availability, 2.2 s/10 s delay by intensity, movement lock and item selection are ported. |
| 52 | `Snowed` | `Snowed` | - / 51 / - / 50 | IMPLEMENTED | Snowball flight applies the effect with the prefab duration; visuals need the client. |
| 53 | `Scp1576` | `CustomPlayerEffects.Scp1576` | 47 / 52 / 48 / 51 | IMPLEMENTED | Remaining time mirrors into the intensity byte in `session.rs`, including spectator transmission state. |
| 54 | `Fade` | `CustomPlayerEffects.Fade` | 48 / 53 / 49 / 52 | CLIENT_QA_REQUIRED | Client render fade: availability and SyncList byte are correct. |
| 55 | `Lightweight` | `CustomPlayerEffects.Lightweight` | 49 / 54 / 50 / 53 | IMPLEMENTED | `1 + intensity/100` jump multiplier is ported. |
| 56 | `HeavyFooted` | `CustomPlayerEffects.HeavyFooted` | 50 / 55 / 51 / 54 | IMPLEMENTED | `max(1 - intensity/100, 0)` jump multiplier is applied to players and dummies together with `Lightweight`. |
| 57 | `SugarRush` | `CustomPlayerEffects.SugarRush` | - / - / 52 / - | IMPLEMENTED | Red-candy 15 s activation, 1.5 speed, zero stamina usage and the 100 instant stamina grant are ported; forced sprint, movement override and soundtrack are client-side. |
| 58 | `Spicy` | `CustomPlayerEffects.Spicy` | - / - / 53 / - | IMPLEMENTED | Red Halloween candy sets 10 s; each tick damages in the 0.7 m/5 m cone with the Hume shield formula and applies 60 s of `Burned`. |
| 59 | `Prismatic` | `CustomPlayerEffects.Prismatic` | - / - / 54 / - | PARTIAL | Rainbow candy spawns a 30 s cloud, grants 3 s to the eater, heals 5 per tick, saves at 1 HP and sends the break message with 0.25 s/2 s immunities; the cloud's unextracted volume fields prevent per-occupant application. |
| 60 | `Metal` | `CustomPlayerEffects.Metal` | - / - / 55 / - | PARTIAL | Gray candy sets 30 s; 0.2 damage, fall behaviour (<35 → 0, else 0.05 plus `80 + 0.4 * damage` in 2 m), `GrayCandyDamageHandler`, pulses and the 0.75 speed modifier are ported; the 4x FPC gravity and medical-use speed are Unity-side. |
| 61 | `SugarHigh` | `CustomPlayerEffects.SugarHigh` | - / - / 56 / - | IMPLEMENTED | Green Halloween candy sets 20 s, adds 200 max HP, heals 200, ticks 6 HP and decays the bonus by 20/s after expiry. |
| 62 | `SugarCrave` | `CustomPlayerEffects.SugarCrave` | - / 56 / 57 / - | IMPLEMENTED | Blue candy clears the non-whitelisted effects, installs the 450 AHP process and full stamina, drains 1/15 stamina per second, refills on kills and starts the marshmallow turn-back. |
| 63 | `OrangeCandy` | `CustomPlayerEffects.OrangeCandy` | - / - / 58 / - | IMPLEMENTED | Orange Halloween candy sets 20 s with additive duration, mutual exclusion and per-frame blinding of enemies that look at the eater. |
| 64 | `OrangeWitness` | `CustomPlayerEffects.OrangeWitness` | - / - / 59 / - | IMPLEMENTED | Every enemy that sees the eater receives additive `1.15 * dt`, plus `Flashed` within 4.4 m; covered by an integration test. |
| 65 | `TraumatizedByEvil` | `CustomPlayerEffects.TraumatizedByEvil` | - / - / 60 / - | IMPLEMENTED | Distinct effect with SCP-500 healing and Halloween availability. |
| 66 | `WhiteCandy` | `CustomPlayerEffects.WhiteCandy` | - / - / 61 / - | PARTIAL | White candy sets 25 s, conflicts with orange/metal and starts a 3 s `TemporaryBypass` on disable or expiry; the collision/intercom blocker and model visuals are not ported. |
| 67 | `SlowMetabolism` | `CustomPlayerEffects.SlowMetabolism` | - / - / 62 / - | PARTIAL | Purple candy sets 40 s with the 330/330/8.25 AHP process; 0.9 speed, SCP-500 healing and the 10 Hz stamina-driven intensity are ported; the 3x SCP-330 eating speed is absent. |
| 68 | `TemporaryBypass` | `CustomPlayerEffects.TemporaryBypass` | - / - / 63 / - | IMPLEMENTED | `WhiteCandy.Disabled` sets intensity 2 for 3 s; intensity 1 grants `ScpOverride`, intensity 2 grants `All` door permissions, both tested. |
| 69 | `Scp1509Resurrected` | `CustomPlayerEffects.Scp1509Resurrected` | 51 / 57 / 64 / 55 | IMPLEMENTED | Resurrection activation, 75 max HP, 25 max AHP with a 25 AHP process and the 3 s post-enable damage-immunity window are ported. |
| 70 | `NightVision` | `CustomPlayerEffects.NightVision` | 52 / 58 / 65 / 56 | CLIENT_QA_REQUIRED | Client ambient boost: availability and SyncList byte are correct. |
| 71 | `FocusedVision` | `CustomPlayerEffects.FocusedVision` | 53 / 59 / 66 / 57 | CLIENT_QA_REQUIRED | Client-only SCP-939 focus: availability and SyncList byte are correct. |
| 72 | `AnomalousRegeneration` | `CustomPlayerEffects.AnomalousRegeneration` | 54 / 60 / 67 / 58 | IMPLEMENTED | The SCP-2536 `HumeShieldRefresh` gift enables it for 20 s, fills the Hume shield immediately and bypasses the regen cooldown. |
| 73 | `AnomalousTarget` | `CustomPlayerEffects.AnomalousTarget` | 55 / 61 / 68 / 59 | CLIENT_QA_REQUIRED | Client-only particles: availability, prefab order and SyncList byte are correct. |

## Cross-cutting notes

- Lifecycle: `StatusEffectBase.Intensity` raising is gated by `AllowEnabling`, lowering is
  unconditional, `ForceIntensity` clamps to `MaxIntensity` (`FogControl` 13, `Scp1853` 20).
- Duration: `ServerChangeDuration(addDuration: true)` accumulates at flashbang, explosion,
  Jailbird, candy, adrenaline and pocket-dimension call sites; plain `EnableEffect` replaces it.
- Ticks: one per frame per effect, expiry runs before `OnEffectUpdate`, `CardiacArrest` ticks on
  the frame it is enabled. `WhiteCandy.Disabled` also runs on expiry.
- Conflicts: `Blindness`/`Flashed`, the three colas, and `OrangeCandy`/`WhiteCandy`/`Metal` are
  resolved once on the 0→nonzero transition, not on a duration extension.
- Pulses: `TargetRpcReceivePulse` reaches the owner and all spectators for Bleeding, Poisoned,
  SpawnProtected and Metal; AmnesiaItems still needs the unextracted prefab fields.
- Sync bytes always come from `PlayerFactory::effect_index`, the position in that holiday's
  filtered `AllEffects`; unavailable effects are never written.
- Client-only presentation (volumes, post-process, audio, models, HUD strings) is never counted
  as server IMPLEMENTED: it is listed as CLIENT_QA_REQUIRED or named as a gap in the row.
- Data-blocked rows stay PARTIAL/MISSING: `AmnesiaItems`, `Hypothermia`, `PocketCorroding`,
  `Sinkhole`, `SeveredEyes`, `Scp559Effect`, `Prismatic` cloud
  volume, `WhiteCandy` collision/item blocker and `InsufficientLighting`.
