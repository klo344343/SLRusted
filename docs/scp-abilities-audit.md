# SCP abilities audit — 14.2.9

Audit of the original SCP role abilities against the SLRusted port, from the decompiled
`Assembly-CSharp.dll` of the installed dedicated server (14.2.9) and the extracted
`data/world/roles.json` (subroutine lists in `SubroutineManagerModule.AllSubroutines` order;
`SyncIndex` = list position + 1).

All SCP abilities travel as `PlayerRoles.Subroutines.SubroutineMessage` (a custom Mirror
message, not per-ability RPCs): `SyncIndex` byte, owner player id, role byte, length-prefixed
payload. The server's confirmation is the same message with the subroutine's `ServerWriteRpc`
payload. Cooldowns are `AbilityCooldown` (`WriteCooldown`: f64 `NextUse`, f64 `InitialTime`,
absolute `NetworkTime.time`).

Status legend: **implemented** = server path present and autotested; **partial** = part of the
mechanic; **missing** = not ported. "Autotested" means unit + integration tests pass; no role
here is client-verified (the owner tests with the game client).

## SCP-049 (`Scp049Role`, role id 5) — implemented

Subroutines (SyncIndex): 1 `Scp049ResurrectIndicators`, 2 `Scp049AttackAbility`,
3 `Scp049ResurrectAbility`, 4 `Scp049SenseAbility`, 5 `Scp049CallAbility`,
6 `Scp049ChaseThemeProvider` (client-side music).

| Ability | Original class | Command / RPC payload | Status | Notes |
|---|---|---|---|---|
| Attack | `Scp049AttackAbility` | cmd: target player id; rpc: cooldown + `isInstakill` + `isTarget` bools | implemented | 1.5 s cooldown, 1.728 m, `FpcStateProcessor.Mask` LoS, 0.4 s backtracking; CardiacArrest 21 s (prefab `_statusEffectDuration`), instakill on a second hit |
| Cardiac arrest | `CustomPlayerEffects.CardiacArrest` | effect SyncList | implemented | 8 damage / 1 s tick (`TimeBetweenTicks` from the player prefab), ×3 stamina use, cured by SCP-500/Adrenaline |
| Sense | `Scp049SenseAbility` | cmd: target id (0 = fail); rpc: target id + cooldown + duration | implemented | 20 s duration, 25 s cooldown on loss, 2.5 s on fail; view check `_dotThreshold` 0.88 / `_distanceThreshold` 350 (prefab); sprint speed while held |
| Doctor's Call | `Scp049CallAbility` | cmd: empty; rpc: cooldown + duration | implemented | 20 s duration, 45 s cooldown after it ends; zombie shield regen gate |
| Resurrection | `Scp049ResurrectAbility` (`RagdollAbilityBase`) | cmd: ragdoll net id + component byte (0 = cancel); rpc: ragdoll ref + completion f64 + error byte | implemented | 7 s, `RangeSqr` 3.5, 12 s corpse window (18 s for sense targets), max 2 revivals, +200 HS reward, ground check 1 m |
| Corpse indicators | `Scp049ResurrectIndicators` (`RagdollIndicatorsBase`) | rpc: type byte + net id (or full list) | implemented | add/remove/full-resync to owner + spectators |
| Chase theme | `Scp049ChaseThemeProvider` | client-side | missing | music, no server state |

Values from the prefab: HP 2500, HS curve 700→300 (steps at 0.1..0.9 health), regen 5 %/s after
10 s, walk 4.6 / sprint 5.8.

## SCP-049-2 (`ZombieRole`, role id 10) — implemented

Subroutines: 1 `ZombieAudioPlayer`, 2 `ZombieIndicatorTracker`, 3 `ZombieAttackAbility`,
4 `ZombieConsumeAbility`, 5 `ZombieBloodlustAbility`.

| Ability | Original class | Command / RPC payload | Status | Notes |
|---|---|---|---|---|
| Spawn health | `ZombieRole.SpawnObject` | public spawn data: u16 max HP + bool confirmation box | implemented | 600 for sense targets, ×0.9 per revival, rounded to tens; HS starts 0 |
| Attack | `ZombieAttackAbility` (`SingleTargetAttackAbility`) | cmd: relative position + **LowPrecisionQuaternion (4×i8/127)** + target list; rpc: `AttackResult` byte | implemented | 40 damage, 1.3 s tolerant cooldown (0.2), 0.7 radius / 0.5 offset sphere, primary target by GetDot, windows/doors destructible. **Fixed:** the quaternion was read as 4×f32, so every real attack overran the payload and disconnected the zombie ("General Error"); now read via `geometry::read_low_precision_quaternion` |
| Consume | `ZombieConsumeAbility` (`RagdollAbilityBase`) | cmd: ragdoll ref; rpc: ragdoll + completion + error | implemented | 7 s, +100 HP, cannot cancel, human corpses only, FullHealth/AlreadyConsumed/BeingConsumed refusals |
| Bloodlust | `ZombieBloodlustAbility` + `ZombieMovementModule` | rpc: bool looking at target | implemented | speed ramps 4.9→5.4 while a human is in view (350 m), 1 s ticks +0.05/−0.1, looking timer 1..5 s; consume forces speed + simulated stare |
| Shield | `ZombieShieldController` | stat sync | implemented | 100 max, 20/s regen only within 10 m of an active Doctor's Call |
| Growl | `ZombieAudioPlayer` | rpc: sound id + relative position | missing | the 14.2.9 prefab's `_sounds` array is empty, so the original never sends it |

## SCP-096 (`Scp096Role`, role id 9) — implemented

Subroutines: 1 `Scp096StateController`, 2 `Scp096AudioPlayer`, 3 `Scp096TargetsTracker`,
4 `Scp096AttackAbility`, 5 `Scp096ChargeAbility`, 6 `Scp096RageManager`, 7 `Scp096PrygateAbility`,
8 `Scp096RageCycleAbility`, 9 `Scp096TryNotToCryAbility`, 10 `Scp096ChaseThemeProvider`.

| Ability | Original class | Command / RPC payload | Status | Notes |
|---|---|---|---|---|
| Face detection | `Scp096TargetsTracker.IsObservedBy` | rpc: target id list | implemented | extracted Head point, 0.1 inner dot, 60 m vision (30 m in fog), `HeadSize` 0.12 |
| Rage cycle | `Scp096RageCycleAbility` + `Scp096RageManager` | cmd: empty; rpc: activation cooldown / enraged time left | implemented | 6.1 s distressed, 20 s base rage + 3 s per extra target (max 35), 5 s calming, 10 s post-rage cooldown, 10 s activation window |
| Attack | `Scp096AttackAbility` | cmd: position + quaternion + nearby targets; rpc: hit result byte (0x40 = left) | implemented | 60 damage to targets only, 0.5 s tolerant cooldown, 1.2 radius / 1.0 offset sphere, alternating left/right, Concussed 2.5 s, 250 door / 500 window |
| Charge | `Scp096ChargeAbility` | cmd: empty; rpc: cooldown + duration | implemented | 1 s at 18.5 m/s, 5 s cooldown, 90/35 damage, 10/4 s concussion, oriented box 0.5×0.9×1.0 |
| Try not to cry | `Scp096TryNotToCryAbility` | cmd: position + quaternion; rpc: empty | implemented | wall validation (ground rays, dot tolerance −0.2, capsule check, 3×3 ray grid), ×2 HS regen |
| Pry gate | `Scp096PrygateAbility` | cmd: door ref; rpc: door ref | missing | 200 damage in the gate, 2 s pry |
| State sync | `Scp096StateController` | rpc: rage byte + ability byte | implemented | Docile/Distressed/Enraged/Calming; None/TryingNotToCry/Attacking/Charging/PryingGate |
| Movement | `Scp096MovementModule` | — | implemented | 3.9 slowed / 4.2 normal / 8 rage / 18.5 charge; shield blocked while enraged |
| Damage target | `Scp096TargetsTracker.AddTargetOnDamage` | — | implemented | an attacker becomes a target |

HP 3000, HS regen 2.5 %/s after 15 s. `Scp096DamageHandler` (id 5) carries the ragdoll velocity
per attack type.

## SCP-173 (`Scp173Role`, role id 0) — implemented (tantrum added)

Subroutines: 1 `Scp173AudioPlayer`, 2 `Scp173BlinkTimer`, 3 `Scp173ObserversTracker`,
4 `Scp173SnapAbility`, 5 `Scp173TantrumAbility`, 6 `Scp173BreakneckSpeedsAbility`,
7 `Scp173TeleportAbility`, 8 `Scp173ChaseThemeProvider`.

| Ability | Original class | Status | Notes |
|---|---|---|---|
| Observation | `Scp173ObserversTracker` | implemented | vision + reference-point LoS |
| Blink / teleport | `Scp173BlinkTimer`, `Scp173TeleportAbility` | implemented | 3 s baseline, 8 m, breakneck ×1.8 |
| Snap | `Scp173SnapAbility` | implemented | 1.5 m ray, backtracking |
| Breakneck | `Scp173BreakneckSpeedsAbility` | implemented | 40 s recharge, 10 s stare limit |
| Tantrum | `Scp173TantrumAbility` + `TantrumEnvironmentalHazard` | implemented | 30 s cooldown, refused while observed/sustain, 3 m ground ray, spawn at ground+1.25; Stained ×0.8 speed / no sprint (intensity 1 enter/stay, 2 exit), 2 m / 0.55 m area, 180 s fade, explosion (5.25 m / 5 m) and tesla-burst destruction, +400 HS stained-kill reward (+100 flamingos) |
| Hitboxes | `Scp173CharacterModel` | partial | upright capsule approximation; the per-bone hitbox precision is not ported |

## SCP-106 (`Scp106Role`, role id 3) — implemented

Subroutines: 1 `Scp106SinkholeController`, 2 `Scp106Attack`, 3 `Scp106StalkAbility`,
4 `Scp106StalkVisibilityController`, 5 `Scp106HuntersAtlasAbility`, 6 `Scp106Breathing`,
7 `Scp106ChaseThemeProvider`.

| Ability | Original class | Command / RPC payload | Status | Notes |
|---|---|---|---|---|
| Attack | `Scp106Attack` | cmd: target id + target relpos + owner cam quat + owner relpos; rpc: f64 nextAttack | implemented | 40 damage + Corroding 20 s first hit, pocket capture on a corroding target, Traumatized instakill, 1.25 s hit / 0 miss cooldown, 0.35 s backtrack, maxRangeSqr 2.1, dotOverDistance curve, AttackMask LoS, +0.3 vigor, −5 s sinkhole cooldown |
| Corroding | `CustomPlayerEffects.Corroding` | effect SyncList | implemented | 2.1 damage / 1 s tick from the stored attacker, stamina regen 0 |
| Stalk | `Scp106StalkAbility` | cmd: empty; rpc: byte type (0 active / 1 inactive + pos / 2 notEnoughVigor) | implemented | 0.35 min vigor, 0.06/s stationary / 0.09/s moving drain, 0.03/s regen while moving (5 m / 2 s detector), ends at vigor 0 grounded |
| Sinkhole | `Scp106SinkholeController` | rpc: bool submerged + f32 transition + cooldown | implemented | 3.1 s stalk / 2 s atlas submerge, 1.9 s stalk emerge / 1 s atlas emerge, 5 s emerge cooldown, movement locked during animation |
| Hunter's Atlas | `Scp106HuntersAtlasAbility` | cmd: room relpos + 2×i16 offset/50; rpc: bool + pos | implemented | 0.019/m + 0.15 base cost, 0.25 min vigor, 100 m height tolerance, safe door search, emergence teleport |
| Pocket dimension | `PocketDimensionTeleport` / `PocketCorroding` | — | implemented | triggers register at round build (`pd_exit_count`), capture teleports to Pocket +1.5, escalating decay (1.0 +0.15/tick) only inside Pocket, zone-based exit (`Scp106PocketExitFinder`), Disabled 10 s + Traumatized on exit |
| Shield | `Scp106HumeShieldController` | stat sync | implemented | regen = rate × HsMax only while stalking and hidden |
| Movement | `Scp106MovementModule` | — | implemented | stalk 7.0, walk 4.6, slowdown 2.0 through passable doors/glass, ×1.2 boost for transition+5 s after emerge |
| Vigor | `VigorStat` | stat sync_id 5 | implemented | byte ceil(v×255), max 255 |

HP 2300, HS rate 0.1 / cooldown 10 s. `Scp106PocketItemManager` (item recycle/return) is wired
to spawned pickups: 90–240 s timer, rarity recycle chance 0.5/0.7/1.0, a 3 s warning, and a roof
return above a player outside Pocket (HCZ/EZ fallback); the returned pickup's velocity is a
teleport approximation.

## SCP-939 (`Scp939Role`, role id 16) — core combat implemented

Subroutines: 1 `Scp939ClawAbility`, 2 `Scp939FocusAbility`, 3 `Scp939FocusKeySync`,
4 `Scp939LungeAbility`, 5 `Scp939DamagedEffect`, 6 `Scp939AmnesticCloudAbility`, 7–10 mimicry,
11–23 ripples, 24 `Scp939BreathController`, 25 `Scp939ChaseThemeProvider`.

| Ability | Original class | Command / RPC payload | Status | Notes |
|---|---|---|---|---|
| Claw | `Scp939ClawAbility` (`ScpAttackAbilityBase`) | cmd: position + low-precision quat + targets; rpc: AttackResult byte | implemented | 40 damage, 0.8 s cooldown (0.2 s tolerance only for readiness), 1.0 radius / 0.8 offset sphere, primary by GetDot with the rest splitting, 75% body-armor penetration, windows/doors |
| Focus | `Scp939FocusAbility` + `Scp939FocusKeySync` | cmd: bool held; rpc: i16 frozen rot + waypoint | implemented | Ctrl key, 0.5/s transition, frozen rotation, 45° lunge angle limit, speed slowdown (×(1−state), −0.13 tolerance, 0 after 3.5 s) |
| Lunge | `Scp939LungeAbility` | cmd: position + target id + target relpos; rpc: state byte | implemented | 120 target / 30 secondary (6.5 m²), tolerance checks, AttackMask LoS, landing states, pitch-based speed curves |
| Amnestic cloud | `Scp939AmnesticCloudAbility` + `Scp939AmnesticCloudInstance` | cmd: bool; rpc: bool + cooldown + duration | implemented | 1.2–3.2 s hold, range/duration curves, 2.5 s AmnesiaVision inside, 80 s placed / 4 s failed cooldown, pause on attack, hazard object SyncVars |
| Damaged effect | `Scp939DamagedEffect` | rpc: random byte (0..254) | implemented | **Fixed:** added the `ShieldOverHealth` curve-match condition (`Mathf.Approximately(HsCurrent+AbsorbedHumeDamage, curve(CurValue+DealtHealthDamage))`) that fires on every shield-only hit; shield-break and high-damage (90, 10 s) triggers, 3 s absolute cooldown, 80/s decay; no RPC on lethal damage |
| Mimicry | `MimicryRecorder`/`MimicryTransmitter`/`EnvironmentalMimicry`/`MimicPointController` | — | missing | voice recording/playback; the Mimicry channel and privacy flags are stored |
| Ripples | `RipplePlayer` + the ripple triggers | — | missing | sound-source visualization |

HP 2500, HS regen 5 %/s after 10 s, walk 4.6 / sprint 6.4. `Scp939DamageHandler` (id 13) carries
the damage type and the LungeSecondary hit position. **Fixed:** the hit position was written as a
12-byte `Vector3`; the original writes a `RelativePosition` (waypoint + 3×i16), so a secondary
lunge kill desynced every ragdoll reader. The focus RPC now carries the owner's real waypoint
(was a placeholder 0).

## SCP-079 (`Scp079Role`, role id 7) — not started

Not a supported role yet (`is_supported` excludes it; it has no FPC body). Cameras
(`Scp079Camera`), aux energy (`Scp079AuxManager`), tiers (`Scp079TierManager`), the
door/elevator/tesla/blackout/lockdown/ping/speaker abilities and the recontainer are all
missing. This is a large multi-subsystem role (33 source files) requiring a camera network,
an energy economy and facility-control integration; it is deliberately left whole rather than
stubbed. AdminToys' `Scp079CameraToy` is a separate admin object, not the role's camera system.

## SCP-3114 (`Scp3114Role`, role id 23) — not started

Holiday-only spawn chance in this build (`spawn_chance` returns 0 off-holiday). Identity
(`Scp3114Identity`), disguise (`Scp3114Disguise`), the fake-model manager, strangle, dance, slap
and the ragdoll-to-bones converter are missing. The disguise/identity system is tightly coupled
to the model and inventory subsystems; it is deliberately left whole rather than stubbed.

## Seasonal

SCP-1507 (flamingos), SCP-956, SCP-2536: not roles in the normal round; their damage handlers
exist in `DamageHandlers.DefinedConstructors` but the objects are not ported.