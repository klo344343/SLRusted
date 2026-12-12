# SCP-3114 and seasonal SCP audit (SCP:SL 14.2.9)

Source: decompiled `Assembly-CSharp.dll` of the 14.2.9 Dedicated Server
(`C:\Program Files (x86)\Steam\steamapps\common\SCP Secret Laboratory Dedicated Server`),
the extracted `data/schema/schema.json`, `data/world/roles.json`, `data/world/identities.json`.
Everything below was read from the game, not from memory. The decompilation is local and
git-ignored; nothing derived from it is committed.

## 1. SCP-3114 (`RoleTypeId.Scp3114 = 23`)

### 1.1 Role object

`PlayerRoles.PlayableScps.Scp3114.Scp3114Role : FpcStandardScp` implements
`IHumeShieldedRole, IInventoryRole, ISubroutinedRole, IHudScp, ICustomNicknameDisplayRole,
IDamageHandlerProcessingRole, IHitmarkerPreventer, ISpawnableScp`.

- Prefab `Scp3114` (roles.json): `_maxHealth = 2300`, no armor, spawnpoint handler
  `ScpStandardSpawnpoint` (room `Lcz173 = 7`, LCZ, local point `[7, 12.4, 5]`).
- `HumeShieldModule`: the prefab serializes `PercentageHumeShieldController`
  (curve 700→350 over health 10%→90%, regen 5%/s, cooldown 10 s, break sound).
  `Scp3114HumeShieldController : DynamicHumeShieldController` only suppresses the break
  sound while disguised.
- Movement: `Scp3114MovementModule` — walk 4.6, sprint 5.8, sneak 1.6, jump 4.9,
  radius 0.36, height 1.8. Its `FpcStateProcessor` is built with `DefaultUseRate`
  (0.05) **even though it is an SCP**: SCP-3114 drains stamina. `IStaminaModifier`
  multiplies usage by **1.8 while `SkeletonIdle`** (no disguise). While disguised the
  walk/sprint speeds are copied from the stolen `HumanRole`'s movement module.
- Seasonal spawn: `SupportedHolidays = [Halloween, Christmas]`;
  `EnableSpawning => SupportedHolidays.IsAnyHolidayActive()`;
  `GetSpawnChance = EnableSpawning ? 1 : 0`, `RespectPreferences`/`AllowFallback`
  likewise. **14.2.9 compiles `Version.ActiveHoliday = HolidayType.None`**, so in the
  stock build SCP-3114 never spawns in a normal round; Remote Admin `forcerole` is not
  gated by the holiday.
- `IInventoryRole`:
  - `CanPickupItem`: blacklisted categories `SCPItem`, `SpecialWeapon`; blacklisted
    items `KeycardO5`, `KeycardFacilityManager`. Everything else is pickable.
  - `AllowDisarming(detainer)`: only while `Disguised`, and the stolen role's faction
    must differ from the detainer's.
  - `AllowUndisarming(releaser)`: `releaser.IsHuman()`.
- Doors: `GetPermissions` — while disguised with a held `IDoorPermissionProvider`,
  the item's permissions; otherwise `FpcStandardScp`'s `DoorPermissionFlags.ScpOverride`.
- Nickname: `ICustomNicknameDisplayRole.WriteNickname` is **empty** (no overhead
  nickname in either form); `NicknameColor` is the stolen human role's color while
  disguised, else the role color (red). This is client-side display driven by the
  identity sync; the server sends no nickname text for SCP-3114.
- `TryPreventHitmarker(attacker)`: while disguised, suppress the attacker's hitmarker
  when `!HitboxIdentity.IsDamageable(attacker.Role, stolenRole)`.
- `ProcessDamageHandler` → `Scp3114DamageProcessor`.

### 1.2 Subroutines (`SubroutineManagerModule.AllSubroutines`, SyncIndex = index + 1)

From roles.json, in order:

| SyncIndex | Class | Server-relevant serialized fields |
|---|---|---|
| 1 | `Scp3114Identity` | `_disguiseDurationSeconds = 150`, `_warningTimeSeconds = 30` |
| 2 | `Scp3114DamageProcessor` | `_explosionDamageMultiplier = 0.8`, `_disguisedHumeShieldDamageMultiplier = 1`, `_disguisedBaseHealthDamageMultiplier = 1` |
| 3 | `Scp3114Disguise` | (RangeSqr 3.5, Duration 5 are C# constants) |
| 4 | `Scp3114FakeModelManager` | client-only visuals (bone mapping, material fade) |
| 5 | `Scp3114Inventory` | interaction blockers (constants) |
| 6 | `Scp3114Slap` | `_detectionRadius = 1.0`, `_detectionOffset = 0.8`, `_swingSoundRange = 7` |
| 7 | `Scp3114Strangle` | `_targetAcquisitionMinDot = 1`, `_targetAcquisitionMaxDistance = 1.8`, `_stranglePositionOffset = 1`, `_strangleSqrCutoffHorizontal = 6`, `_strangleAbsCutoffVertical = 4`, `_onReleaseCooldown = 1`, `_onInterruptedCooldown = 3`, `_onKillCooldown = 5`, `_maxKeyHoldTime = 1`, `_attackerDamageImmunityTime = 0.6` |
| 8 | `Scp3114StrangleAudio` | `_killSoundRange = 15`, `_killEventTimeSeconds = 30`, pitch adjust 0.008..0.1 |
| 9 | `Scp3114Reveal` | HoldDuration 0.65 (C# constant, client-side) |
| 10 | `Scp3114History` | server log only |
| 11 | `Scp3114Indicators` | `_showDelay 0.16`, `_fullOpacityDistance 4`, `_visibleDistance 6.5` (client visuals) |
| 12 | `Scp3114RagdollToBonesConverter` | `_boneParts` (client visuals) |
| 13 | `Scp3114Dance` | `_danceVariants = 7`, `_secretCode = "gingerbread"`, `_cameraAdjustSpeed 6`, `_cameraMaxDistance 2` |
| 14 | `Scp3114VoiceLines` | per-line chance/min-idle/max-duration, `_idleCycleTime = 30` |
| 15 | `Scp3114ChaseThemeProvider` | client audio |

All ability traffic is `PlayerRoles.Subroutines.SubroutineMessage` (no Mirror
Cmd/Rpc hashes): `SyncIndex u8`, owner `RecyclablePlayerId`, `RoleTypeId i8`,
payload length (u8, 255 → +u16), payload. Command = `ClientWriteCmd`,
confirmation = `ServerWriteRpc`. `AbilityCooldown.WriteCooldown` = `NextUse f64`,
`InitialTime f64`; `Clear` = (0, 1). `TolerantAbilityCooldown` (slap) adds a 0.2 s
tolerance to `IsReady` and stacks `NextUse += cooldown` when not ready.

### 1.3 Identity and disguise

`Scp3114Identity` (StandardSubroutine):
- `StolenIdentity { Ragdoll: BasicRagdoll, UnitNameId: byte, Status: None|Equipping|Active }`.
- `RemainingDuration: AbilityCooldown` — triggered with 150 s when status becomes
  Active; cleared otherwise. Server `Update`: while Active and the cooldown is ready,
  force reveal (status None + `ServerResendIdentity`).
- `ServerWriteRpc`: cooldown, `WriteNetworkBehaviour(Ragdoll)` (netId u32 +
  componentIndex u8; null = u32 0), `UnitNameId u8`, `Status u8`.
- `OnPlayerAdded` → send the identity RPC to the new player (late join).
- `RagdollManager.OnRagdollRemoved`: if the removed ragdoll is the identity's,
  status → None (each client runs this locally; no resend).
- Warning audio below 30 s remaining is client-side.

`Scp3114Disguise : RagdollAbilityBase<Scp3114Role>` (shared with SCP-049):
- Key: Interact. `RangeSqr = 3.5` (both the client raycast distance and the
  squared proximity check against any linked rigidbody), `Duration = 5`.
- Command payload: `WriteNetworkBehaviour(ragdoll)`; null = cancel.
- RPC payload: `WriteNetworkBehaviour(CurRagdoll)`, `completionTime f64`
  (0 = not in progress), `errorCode u8`, then `Cooldown` (AbilityCooldown).
- `ServerValidateBegin`: ragdoll's role must be a `HumanRole`; its handler must not
  be `Scp3114DamageHandler { Subtype: SkinSteal }`; the role must not already be
  disguised. Error codes (`Scp3114HudTranslation`): 4 PreviouslyUsed,
  5 AlreadyDisguised, 6 NotHuman; 0 = success hint.
- Server update: while in progress, re-check proximity every frame; at
  `completionTime` run `ServerComplete`: if `Cooldown.IsReady`, set `Disguised`
  (identity Active + resend) and, for a `DynamicRagdoll`,
  `Scp3114RagdollToBonesConverter.ServerConvertNew`.
- The 5 s cancel cooldown is triggered in `OnProgressSet`, which on a dedicated
  server only runs through the client path; the server's own cancel path does not
  trigger it (mirrored as-is).
- `_prevUnitIds`: on every ragdoll creation of a human role, remember its
  `UnitNameId`; the disguise copies it into the identity.

`Scp3114Inventory`: on **any** identity status change the server runs
`inventory.ServerDropEverything()`. Blockers: skeleton → `OpenInventory | GrabItems`;
disguised → `ItemPrimaryAction` (can carry and open doors, cannot use/shoot).

`Scp3114Reveal`: key Reload held ≥ 0.65 s client-side, then an empty command;
server sets `Disguised = false` (identity None + resend). No server hold check.

`Scp3114FakeModelManager`, `Scp3114Model`, `Scp3114FpsAnimator`,
`Scp3114SpectatableModule`, `Scp3114Indicators`, `Scp3114ChaseThemeProvider`:
pure client visuals/audio driven by the synced identity/dance/strangle state.
The fake model is the stolen role's `CharacterModelTemplate` with bones mapped to
the skeleton; SCP teammates see through the disguise (`_teammateProgressMultiplier
0.4`). Nothing of this is server state beyond what the RPCs already carry.

### 1.4 Combat

`Scp3114Slap : ScpAttackAbilityBase` (SingleTarget via overridden `DamagePlayers`):
- `DamageAmount = 20`, `AttackDelay = 0.3`, `BaseCooldown = 0.5`
  (TolerantAbilityCooldown, 0.2 s tolerance), SelfRepeating.
- Blocked while strangle has a target or identity status ≠ None.
- Command: `RelativePosition` of the owner; waypoint 0 = "attack triggered"
  (swing animation only, RPC with empty payload). Otherwise: owner RelativePosition,
  `LowPrecisionQuaternion` of the camera, then pairs (ReferenceHub, RelativePosition)
  for every enemy within `(offset + radius)²`.
- Server: `FpcBacktracker` (owner 0.1 s + 0.15 s forecast, targets 0.4 s),
  `OverlapSphere(camera + forward * 0.8, 1.0)` on `Hitbox | Glass`, LOS via
  `PlayerRolesUtils.AttackMask` (Default, Door, Glass); `IDestructible` hits damage
  windows/doors; enemy players collected, **primary target** = max `GetDot`
  (camera-local position shrunk by radius·0.5 / height·0.5), ties → closest.
- Damage: `Scp3114DamageHandler(owner, 15, Slap)`. Any hit → hume shield +25 (capped); a kill adds the kill event.
- RPC: empty when triggered, else `AttackResult` byte (None 0, AttackedObject 1,
  AttackedPlayer 2, KilledPlayer 6). Clients play the hitmarker themselves.

`Scp3114Strangle : KeySubroutine` (key Zoom):
- `StrangleTimer: AbilityCooldown` — 12 s (`StrangleTimerOnDisguise`) after a reveal;
  held at 0 remaining while disguised.
- Command: empty = release; else target ReferenceHub + target RelativePosition +
  attacker RelativePosition.
- `ProcessAttackRequest`: requires `Cooldown.IsReady`, slap cooldown ready,
  `StrangleTimer.IsReady`, no current target; backtracks both hubs;
  `ValidateTarget`: enemy, FPC role, distance ≤ 1.8 m, linecast
  (attacker camera → target camera) clear on Default/Door/Glass.
  Enables `Strangled` on the target, moves the attacker 1 m toward the target
  (`CharController.Move`), stores `StrangleTarget { target, targetPos, attackerPos }`.
- RPC types: 0 TargetResync, 1 TargetKilled, 2 AttackInterrupted, 3 AttackCancelled,
  4 OutOfRange, 5 StrangleTimer. Payload: type byte; type 5 → StrangleTimer cooldown;
  else Cooldown + optional target (ReferenceHub + 2 RelativePositions).
  Cooldowns triggered by type: interrupted 3, killed 5, cancelled 1, timer 12.
- Server update: vertical separation > 4 or horizontal² > 6 → OutOfRange.
  Attacker damaged → interrupt unless the target's `Strangled` elapsed < 0.6 s.
  Target removed/role changed → TargetKilled.
- `CustomPlayerEffects.Strangled` (on the victim): locks movement and interactions
  (`ItemUsage | OpenInventory`), disables sprint, forces `ServerSelectItem(0)`,
  deals `Scp3114DamageHandler(attacker, (5 + 5·elapsed)·dt, Strangulation)` every
  frame; server keeps a 0.5 s line-of-sight tolerance (FpcStateProcessor.Mask)
  between the cameras and disables itself when the attacker vanishes.
  `AllowEnabling => !SpawnProtected`.

`Scp3114Dance`:
- Command: bool (true = start). Start requires `SkeletonIdle`; server picks
  `Random.Range(0, 255)` dance id, stores the start position. RPC: bool + id byte;
  clients take `id % 7` variants. Server stops the dance when the player moves
  more than √2.5 m from the start. Client cancels on movement keys after ≥ 0.5 s.
  Camera/thirdperson handling is client-side.

`Scp3114StrangleAudio`: RPC type 0 ChokeSync (f64 estimated kill time, 0 = stop)
every 0.2 s while strangling; type 1 Kill (RelativePosition of the attacker).
`EstimatedTimeToKill = (−rate + √(rate² + 10·(hp+ahp))) / 5`.

`Scp3114VoiceLines`: RPC byte line name + u16 clip index; server draws with
per-line chance/min-idle (table in roles.json), idle cycle 30 s while undisguised.
`Scp3114VoiceModule`: primary ScpChat; **Proximity only while disguised**
(alt voice key), validated server-side in `ValidateSend`.

### 1.5 Damage handler and ragdolls

`Scp3114DamageHandler : AttackerDamageHandler, IRagdollInspectOverride`
(`DamageHandlers.DefinedConstructors` index **14**):
- `HandlerType { Slap 0, Strangulation 1, SkinSteal 2 }`, `StartingRagdoll bool`.
- Wire: id 14, velocity (3×i16 cm/s), attacker RecyclablePlayerId, subtype byte,
  starting bool, and for SkinSteal the **replaced handler** (`WriteDamageHandler`).
- Death translations: Slap → `Scp3114Slap` (26), Strangulation → `Asphyxiated` (4),
  SkinSteal → Unknown (3). `CassieDeathAnnouncement` is empty (no CASSIE).
- `ProcessRagdoll` (client): SkinSteal → `ConvertExisting` (bones); StartingRagdoll →
  rigidbodies get `Physics.gravity` velocity.
- Ragdoll ctor `(ragdoll, isStarting)`: starting → Slap + StartingRagdoll;
  else SkinSteal wrapping the previous handler, inheriting its StartingRagdoll.

`Scp3114RagdollToBonesConverter`:
- `ServerConvertNew`: rewrites `ragdoll.NetworkInfo` with the SkinSteal handler
  (same role/pose/nickname/creation time), stores the ragdoll, RPC
  `WriteNetworkBehaviour(ragdoll)` to everyone. Clients replace the human model
  with bone parts; the rewritten SyncVar makes late joiners convert too.
- Reuse rule: a ragdoll whose handler is SkinSteal can never be disguised again
  (`Scp3114Disguise.AnyValidateBegin`, `Scp3114Indicators`).

`Scp3114Ragdoll : DynamicRagdoll` (prefab "SCP-3114 Ragdoll", asset 3721192489):
- Extra SyncVar `_disguiseRole: RoleTypeId` (dirty bit 2, second after `Info`).
  On creation set to the owner's stolen role when disguised, else None.
  Client plays the reveal animation (human ragdoll fading into the skeleton).

`Scp3114InitialRagdollSpawner` (static):
- Once per round, on the first SCP-3114 role set: in room `Lcz173` spawn a Scientist
  ragdoll at local `[2.05, 12.5, 1.74]`, Euler `[25.5, −35.5, −9.4]`, and a ClassD at
  `[2.9, 12.5, 1.74]`, Euler `[22.2, −1.3, 11.8]`, both with
  `Scp3114DamageHandler(ragdoll, isStarting: true)`, nickname of the SCP-3114 player,
  owner null. Reset on `RoleAssigner.OnBeforePlayersSpawned`.

`Scp3114History`: server log of identity changes per round (ClassChange module).

## 2. Seasonal content

### 2.1 Holiday activation

`GameCore.Version.ActiveHoliday` is a compile-time constant; **14.2.9 ships None**.
`HolidayUtils.GetActiveHoliday(mustBeForced)` reads it. `HolidaySpawner` (scene
`GameManager/Holidays Spawner`, not networked) runs at `Start` with
`new System.Random(SeedSynchronizer.Seed)` and spawns its `Spawnables` whose
`AvailableHolidays` match (mustBeForced: true):

| Spawnable | Holidays | Base chance | Fail increment |
|---|---|---|---|
| `SCP-559 & SCP-956 Group` (HolidaySpawnableGroup → SCP-559 Cake + SCP-956) | Christmas | 50 | 0 |
| `SCP-2536 Tree` | Christmas | 100 | 0 |
| `Snowpile` | (extracted) | | |
| `Hubert Moon` | Halloween | 10 | 1 |

Seed 53845 forces every spawn. Chance resets to base on success, else += increment.
Holiday room variants (`SpawnableRoom.HolidayVariants`) replace rooms at generation;
`ClutterSpawner` destroys seasonal holders when no holiday matches (already ported
for the None case — ghost geometry fix).

### 2.2 SCP-1507 (flamingos) — a role, not an object

`Scp1507Role : FpcStandardScp, IHolidayRole` — `TargetHolidays [Christmas,
AprilFools]`, `Team` serialized (`OtherAlive` for the base prefab; flamingo variants
use their teams), `RoleTypeId` 25–29 (`Flamingo`, `AlphaFlamingo`, `ZombieFlamingo`,
`NtfFlamingo`, `ChaosFlamingo`). `WritePublicSpawnData` prepends a
`RoleChangeReason` byte; `MaxHealth ×0.5` when revived. Not an `ISpawnableScp`:
never picked at round start.

`Scp1507Spawner` (static state machine): started by `TapeItem` (Christmas item,
`ItemType` tape): Idle → WaitForRespawnCycle (waits `WaveManager.State == Idle`,
then sets every wave timer to 240 s, miniwaves ×0.5) → WaitForSpectators (≥ 7 s,
ready spectators ≥ 30% of hubs−2, or 180 s timeout; enables `BecomingFlamingo` on
the alpha) → Spawning (5 s) → Spawned: alpha → AlphaFlamingo, every ready spectator
→ Flamingo, `ServerDropEverything` on the alpha, nuke elevators to floor 1; after a
detonation spawns at `[124, 288.85, 27]` and opens `ESCAPE_FINAL`. Restore on round
restart or alpha disconnect.

Abilities (subroutines): `Scp1507AttackAbility` (peck: `_damage` serialized,
cooldown 0.6, distance 1.728, ×2 vs SCPs, door damage 20 `DoorDamageType.Scp096`
or opens interactable doors, `Scp1507DamageHandler` id 15, translation
`Scp1507Peck` 29); `Scp1507VocalizeAbility` (key Flashlight, cooldown 5, Concussed
2 s within 3 m of enemies, RPC cooldown + RelativePosition, triggers
`Scp1507Ragdoll` revival); `Scp1507SwarmAbility` (flock size = connected nearby
flamingos of the same team within 7.5 m, two hops; RPC byte; regen flock×1 hp/s
after 0.7 s combat cooldown; movement +0.2/ally capped +1.4).
`Scp1507Ragdoll`: revival progress +1/12 per vocalize within √15 m (alpha ×2),
12 s window, owner must be a ready spectator; at ≥ 1 revives with
`RoleChangeReason.Revived`. Voice: primary channel `Scp1507` (10).

### 2.3 SCP-956 — a NetworkIdentity, not a role

Prefab "SCP-956" (asset 2657863153), `Scp956Pinata : NetworkBehaviour`.
SyncVars: `_spawned bool`, `_syncPos Vector3`, `_syncRot float`, `_flying bool`,
`_carpincho byte` (67 = capybara visual). RPC `RpcAttack()` (hash 535).
Serialized: `_changePositionCooldown 15`, `_huntingTime 20`, `_pinataRadius 0.5`,
`_doorOffset 0.75`, `_raycastRange 12`, `_raycastHeight 0.575`, `_minDistance 1`,
`_floorHeight 0.9`, `_targettingThickness 0.105`, `_targettingRange 10`,
`_heightTolerance 0.4`, `_spawnableZones [LCZ, HCZ, EZ]`.

AI: targets humans with `Scp559Effect` (Child, intensity 254) or an SCP-330 bag
(HasCandy, 255) within 10 m, visible (CheckCapsule 0.105, player mask), not in an
elevator. `Scp956Target` effect locks the target after 2.2 s (candy) / 10 s (child).
Spawn position: zone with the most children, behind a random `BreakableDoor` of
that zone, spherecast to a wall, out of everyone's sight. Hunt sequence: rotate
1–5 s, move 6–13 s (fly when heights differ > 0.4), `RpcAttack` at 13.3 s, kill at
13.5 s with `Scp956DamageHandler` (id 16, KillValue, velocity (dir·3+up)·9) which
scatters 20 SCP-330 candy pickups (one guaranteed pink). Despawn when unobserved
after the hunting time; `SpawnBehindTarget` for the Naughty gift.

### 2.4 SCP-559 — cake object

Prefab "SCP-559 Cake" (asset 689741320), `Scp559Cake : NetworkBehaviour,
IServerInteractable`. SyncVars `_remainingSlices byte`, `_isSpawned bool`,
`_hasPedestal bool`, `_position Vector3` (hook SetPosition). `_maxSlices 10`,
`_spawnedDuration 120`, `_respawnTime 30`, `_cakeRadius 0.35`. Spawns at
`Scp559Spawnpoint`s in Christmas room variants, in the room with the most humans
without the effect; interaction: human, spawned, slices > 0, not already affected
→ slice−1, `Scp559Effect` on (movement ×1.05, stamina ×0.5, reload ×0.8, draw ×0.7,
recoil ×1.1, healed by SCP-500; holidays Christmas/AprilFools).

### 2.5 SCP-2536 — Christmas tree object

Prefab "SCP-2536 Tree" (asset 1205960739): `Scp2536Controller` +
`Scp2536GiftController` (both NetworkBehaviour, no SyncVars). RPCs:
`RpcMoveTree(Vector3, Quaternion, byte)` (hash from signature), `RpcHideTree()`,
`RpcPlayDisappear()`, `RpcPlayTeamSpawn(Team, Vector3)`;
gift `RpcSetGiftState(int, bool)`.
Controller coroutine: wait round start + 60 s; every 10 s find a target (teams
ClassD/Scientists/FoundationForces/ChaosInsurgency, every 5th manifestation SCPs
guaranteed; not SCP-1507, not 049-2, not already served) near a
`Scp2536Spawnpoint` (Christmas rooms; distance² 2..300, nearest); play team spawn
sound, 3 s, prepare gifts, move tree, 20 s visible, disappear, 1.3 s, hide, 60 s.
Gift interaction (`CmdServerInteract`, collider id = gift box): human or SCP
(anomalous gifts only, once per SCP globally), box wrapped, inventory < 8,
0.7 s cooldown → unwrap RPC + random gift from 25 gift classes ordered by urgency
(items, effects, anomalies; `Naughty` after > 3 gifts at 50%: coal/flash/HE/3×
SCP-018/SCP-021-J/none→956 behind target). RA commands `gift`/`tptree`.

### 2.6 What is intentionally not in scope

Revolver/Shotgun/SCP-127/Micro-HID/Jailbird/SCP-1509 (agent 7), SCP-079 (agent 8),
SCP-939 mimicry/ripples and SCP-049-2/106/939 fixes (agent 6). SCP-049 revival is
not ported in this base; the ragdoll interface added for SCP-3114 keeps the
existing `Ragdolls` lifecycle intact so SCP-049 can reuse it later.
