# Item parity audit (SCP:SL 14.2.9)

> Historical item inventory. Later gameplay changes and open verification are tracked
> in [the consolidation matrix](gameplay-coverage-matrix.md); individual claims below
> are not a current client-acceptance verdict.

Audit of every `ItemType` of the 14.2.9 `ItemType` enum present in the extracted
`data/world/items.json` (70 prefabs). Statuses are static and test evidence, not client
acceptance: every client-visible behaviour still needs a graphical client pass, marked
`CLIENT_QA_REQUIRED` in the last column.

## Legend

| Status | Meaning |
|---|---|
| IMPLEMENTED | Spawn, pickup, serialization, use, owner data, transfer, drop, death, role change, reconnect, late join, restart, effect cleanup and wire sync are ported where the prefab uses them. |
| PARTIAL | A named mechanic is missing or approximated (see the note). |
| MISSING | No server-side implementation. |

## Item types

| Id | Prefab | Item | Status | Evidence | Notes | Client QA |
|---|---|---|---|---|---|---|
| 0 | `KeycardJanitor` | Janitor keycard | IMPLEMENTED | keycards.rs, tests/keycard_nametag.rs, tests/keycard_commands.rs | Nametag prefix fallback `Jan.`; three write paths. | CLIENT_QA_REQUIRED |
| 1 | `KeycardScientist` | Scientist keycard | IMPLEMENTED | keycards.rs, tests/keycard_nametag.rs | Role prefix `Dr.`. | CLIENT_QA_REQUIRED |
| 2 | `KeycardResearchSupervisor` | Research Supervisor keycard | IMPLEMENTED | keycards.rs | Prefix `R.S.`. | CLIENT_QA_REQUIRED |
| 3 | `KeycardZoneManager` | Zone Manager keycard | IMPLEMENTED | keycards.rs | No `NametagDetail` in the prefab. | CLIENT_QA_REQUIRED |
| 4 | `KeycardGuard` | Facility Guard keycard | IMPLEMENTED | keycards.rs | Prefix `Ofc.`. | CLIENT_QA_REQUIRED |
| 5 | `KeycardPrivate` | MTF Private keycard | IMPLEMENTED | keycards.rs | Prefix `Pvt.`. | CLIENT_QA_REQUIRED |
| 6 | `KeycardContainmentEngineer` | Containment Engineer keycard | IMPLEMENTED | keycards.rs | Prefix `Eng.`. | CLIENT_QA_REQUIRED |
| 7 | `KeycardOperative` | MTF Operative keycard | IMPLEMENTED | keycards.rs | Role prefixes override Specialist (`Spec.`) and Sergeant (`Sgt.`). | CLIENT_QA_REQUIRED |
| 8 | `KeycardCaptain` | MTF Captain keycard | IMPLEMENTED | keycards.rs | Prefix `Cpt.`. | CLIENT_QA_REQUIRED |
| 9 | `KeycardFacilityManager` | Facility Manager keycard | IMPLEMENTED | keycards.rs | No `NametagDetail` in the prefab. | CLIENT_QA_REQUIRED |
| 10 | `KeycardChaos` | Chaos Insurgency keycard | IMPLEMENTED | keycards.rs | No `NametagDetail` in the prefab. | CLIENT_QA_REQUIRED |
| 11 | `KeycardO5` | O5 keycard | IMPLEMENTED | keycards.rs | No `NametagDetail` in the prefab. | CLIENT_QA_REQUIRED |
| 12 | `Radio` | Radio | IMPLEMENTED | inventory.rs radios, scp914.rs, session/scp914.rs, tests/scp914/session.rs, tests/voice.rs | Battery, range, relay and late join. SCP-914 OneToOne/Fine runs `RadioItem.ServerOnUpgraded`: battery to 100%, enabled/range/loudspeaker unchanged, serial kept and status diff sent; a ground radio refills without a status message. `_fireUpgradeTrigger` now reads Unity's integer 1. | CLIENT_QA_REQUIRED |
| 13 | `GunCom15` | COM-15 | IMPLEMENTED | firearms/, tests/firearms.rs, tests/flashlight.rs | No reflex sight. | CLIENT_QA_REQUIRED |
| 14 | `Medkit` | Medkit | IMPLEMENTED | tests/medicines.rs |  | CLIENT_QA_REQUIRED |
| 15 | `Flashlight` | Flashlight | IMPLEMENTED | inventory.rs lights | Held toggle + late-join snapshot. | CLIENT_QA_REQUIRED |
| 16 | `MicroHID` | Micro HID | PARTIAL | microhid.rs, session/microhid.rs, tests/microhid.rs, tests/scp079.rs | Full cycle, both beams, overcharge, SCP-914 and SCP-079 reward ported. Controller order, 30° broken cone, overcharge handler byte, death-path cooldown and backtrack validation now match C#. `BacktrackerModule` now parses every victim pair, expires after 0.5 s, rejects unknown owner waypoints, clamps the owner with 0.1 s backtrack/0.15 s forecast and each victim with 0.4 s backtrack, and the charge beam damages every detected victim. The pedestal pickup serial is registered and included in the late-join snapshot like `DrawAndInspectorModule`; `WindupSyncModule` has no late-join replay in 14.2.9, so a new client receives only future deduplicated windup changes. The beam now damages breakable windows on the `Glass` mask with an `AttackMask` line-of-sight check and sends the direct hitmarker from `HitregUtils.ServerDealDamage`. Prefab emission ranges are parsed by phase (`AudioController.TryGetSoundEmissionRange`); doors are force-opened by the beam and damaged only by the overcharge explosion, as in C#. The SCP-939 visibility controller that consumes those ranges is outside the item subsystem and is not ported. Beam kills now serialize `Disintegrate = false` (`MicroHidDamageHandler(FiringModeControllerModule, ...)`), as in C#. | CLIENT_QA_REQUIRED |
| 17 | `Scp500` | SCP-500 | IMPLEMENTED | tests/medicines.rs |  | CLIENT_QA_REQUIRED |
| 18 | `Scp207` | SCP-207 | IMPLEMENTED | tests/cola.rs, scp1853.rs | `Vitality.CheckPlayer` now suppresses each damage tick; healing, stack growth and speed stay active. Use-speed modifiers are still sampled at request time (see Open gaps). | CLIENT_QA_REQUIRED |
| 19 | `Ammo12ga` | 12 gauge ammo | IMPLEMENTED | tests/ammo_armor.rs, tests/ammo_drops.rs, tests/reserve_ammo.rs | Drop splits at the prefab's `MaxAmmo` (28) and uses its 14-round `SavedAmmo` weight. | CLIENT_QA_REQUIRED |
| 20 | `GunE11SR` | E-11-SR | IMPLEMENTED | tests/firearms.rs |  | CLIENT_QA_REQUIRED |
| 21 | `GunCrossvec` | Crossvec | IMPLEMENTED | tests/firearms.rs |  | CLIENT_QA_REQUIRED |
| 22 | `Ammo556x45mm` | 5.56 ammo | IMPLEMENTED | tests/ammo_armor.rs, tests/ammo_drops.rs | Drop splits at 80; half-stack minimum 20. | CLIENT_QA_REQUIRED |
| 23 | `GunFSP9` | FSP-9 | IMPLEMENTED | tests/firearms.rs |  | CLIENT_QA_REQUIRED |
| 24 | `GunLogicer` | Logicer | IMPLEMENTED | tests/firearms.rs |  | CLIENT_QA_REQUIRED |
| 25 | `GrenadeHE` | HE grenade | IMPLEMENTED | tests/grenades.rs, grenade_chain.rs |  | CLIENT_QA_REQUIRED |
| 26 | `GrenadeFlash` | Flashbang | IMPLEMENTED | tests/grenades.rs |  | CLIENT_QA_REQUIRED |
| 27 | `Ammo44cal` | .44 ammo | IMPLEMENTED | tests/ammo_armor.rs, tests/ammo_drops.rs | Drop splits at 24; half-stack minimum 3. | CLIENT_QA_REQUIRED |
| 28 | `Ammo762x39mm` | 7.62 ammo | IMPLEMENTED | tests/ammo_armor.rs, tests/ammo_drops.rs | Drop splits at 60; half-stack minimum 15. | CLIENT_QA_REQUIRED |
| 29 | `Ammo9x19mm` | 9 mm ammo | IMPLEMENTED | tests/ammo_armor.rs, tests/ammo_drops.rs, tests/reserve_ammo.rs | Drop splits at 75; half-stack minimum 7; each pickup gets a generated serial (`PickupSyncInfo` replaces the constructor's 0). | CLIENT_QA_REQUIRED |
| 30 | `GunCOM18` | COM-18 | IMPLEMENTED | tests/firearms.rs, tests/reflex_sight.rs |  | CLIENT_QA_REQUIRED |
| 31 | `Scp018` | SCP-018 | IMPLEMENTED | grenades/scp018.rs, session/scp_throwables.rs, tests/scp_throwables.rs | `ProcessCollision` sends `RpcPlayBounce` (57336, 4-byte speed squared) before the activation check. After activation the overridden `SendPhysicsModuleRpc` (25953) carries 19-byte `Scp018Physics.BounceData` and replaces the standard pickup physics RPC. Exact prediction around colliders is still client QA. | CLIENT_QA_REQUIRED |
| 32 | `Scp268` | SCP-268 | IMPLEMENTED | tests/scp268.rs | `IsWorn` sets `WearableElements.Scp268Hat` (bit 1) in the `WearableSyncMessage` flags for the duration of the invisibility; the hat has no wearable syncvars of its own. | CLIENT_QA_REQUIRED |
| 33 | `Adrenaline` | Adrenaline | IMPLEMENTED | tests/medicines.rs | `Adrenaline.OnEffectsActivated` disables `AmnesiaVision` after `UseMedicalItem`. | CLIENT_QA_REQUIRED |
| 34 | `Painkillers` | Painkillers | IMPLEMENTED | tests/medicines.rs |  | CLIENT_QA_REQUIRED |
| 35 | `Coin` | Coin | IMPLEMENTED | inventory.rs, tests/inventory.rs | Server flip; client animation pending QA. | CLIENT_QA_REQUIRED |
| 36 | `ArmorLight` | Light armor | IMPLEMENTED | tests/ammo_armor.rs |  | CLIENT_QA_REQUIRED |
| 37 | `ArmorCombat` | Combat armor | IMPLEMENTED | tests/ammo_armor.rs |  | CLIENT_QA_REQUIRED |
| 38 | `ArmorHeavy` | Heavy armor | IMPLEMENTED | tests/ammo_armor.rs |  | CLIENT_QA_REQUIRED |
| 39 | `GunRevolver` | Revolver | IMPLEMENTED | tests/revolver_shotgun.rs | Cylinder ammo module; withheld rounds are refunded on holster. | CLIENT_QA_REQUIRED |
| 40 | `GunAK` | AK | IMPLEMENTED | tests/firearms.rs |  | CLIENT_QA_REQUIRED |
| 41 | `GunShotgun` | Shotgun | IMPLEMENTED | tests/revolver_shotgun.rs |  | CLIENT_QA_REQUIRED |
| 42 | `Scp330` | SCP-330 | PARTIAL | special_items.rs, tests/special_items.rs | Ordinary outcomes ported; Halloween candies and their effects are not. | CLIENT_QA_REQUIRED |
| 43 | `Scp2176` | SCP-2176 | IMPLEMENTED | tests/scp_throwables.rs |  | CLIENT_QA_REQUIRED |
| 44 | `Scp244a` | SCP-244-A | PARTIAL | scp244/, doors.rs, tests/special_items.rs, tests/door_physics.rs | Fog waits for `IsConsideredOpen` (`GetExactState() > 0.7`); `Vitality`/`SpawnProtected` suppress exposure. Remaining: the prefab's `_consideredOpenThreshold` is not extracted and the Unity `StreamedClip` curve is approximated by endpoint poses. | CLIENT_QA_REQUIRED |
| 45 | `Scp244b` | SCP-244-B | PARTIAL | scp244/, doors.rs, tests/special_items.rs, tests/door_physics.rs | Same fog gate and exposure immunity as 44; HCZ spawn and jar lifecycle ported. Same extracted-data limitations. | CLIENT_QA_REQUIRED |
| 46 | `Scp1853` | SCP-1853 | IMPLEMENTED | tests/scp1853.rs |  | CLIENT_QA_REQUIRED |
| 47 | `ParticleDisruptor` | Particle Disruptor | IMPLEMENTED | firearms/disruptor.rs, tests/disruptor.rs | The eight firing clips are registered after `_eventClips` (single 7..10, rapid 11..14); `AllowHolster` follows `DeleteOnDrop` (false while firing and on a spent weapon). Remaining: the pickup-side simulation of shots dropped on holster and `DrawPlayback`'s first-pickup clip. | CLIENT_QA_REQUIRED |
| 48 | `GunCom45` | COM-45 | IMPLEMENTED | tests/firearms.rs |  | CLIENT_QA_REQUIRED |
| 49 | `Scp1576` | SCP-1576 | IMPLEMENTED | tests/scp1576.rs, scp1576_drop.rs | `SpectatorWarningMessage` (id 33967) is sent in the last 2 s of the use and one update after the last serial stops, only to `SpectatorRole` clients; starts are deduplicated by serial across overlapping headsets. | CLIENT_QA_REQUIRED |
| 50 | `Jailbird` | Jailbird | IMPLEMENTED | jailbird.rs, tests/jailbird.rs |  | CLIENT_QA_REQUIRED |
| 51 | `AntiScp207` | Anti-SCP-207 | IMPLEMENTED | tests/cola.rs, tests/scp1853.rs |  | CLIENT_QA_REQUIRED |
| 52 | `GunFRMG0` | FR-MG-0 | IMPLEMENTED | tests/firearms.rs |  | CLIENT_QA_REQUIRED |
| 53 | `GunA7` | A7 | IMPLEMENTED | tests/firearms.rs |  | CLIENT_QA_REQUIRED |
| 54 | `Lantern` | Lantern | IMPLEMENTED | inventory.rs lights |  | CLIENT_QA_REQUIRED |
| 55 | `Scp1344` | SCP-1344 | IMPLEMENTED | tests/client_messages.rs, tests/inventory.rs |  | CLIENT_QA_REQUIRED |
| 56 | `Snowball` | Snowball | PARTIAL | tests/flyby.rs, tests/seasonal_projectile_data.rs | The extractor now records the collision mask, destroyed object/fragments, `_cookedSettings` and `_bonk`; regenerate `data/world/items.json` and wire them into the runtime. Client `RpcStopProjectile`/`RpcBonk` hooks are not sent. | CLIENT_QA_REQUIRED |
| 57 | `Coal` | Coal | PARTIAL | tests/flyby.rs, tests/seasonal_projectile_data.rs | Same extractor output and regeneration pending; runtime still uses the `Grenade` mask and no fragments. | CLIENT_QA_REQUIRED |
| 58 | `Scp2536_2` | SCP-2536 special coal | PARTIAL | scp2536.rs, tests/flyby.rs, tests/seasonal_projectile_data.rs | Same extractor output and regeneration pending; runtime still uses the `Grenade` mask and no fragments. | CLIENT_QA_REQUIRED |
| 59 | `TapePlayer` | Tape player | IMPLEMENTED | tests/scp1507.rs |  | CLIENT_QA_REQUIRED |
| 60 | `DebugRagdollMover` | Debug ragdoll mover | IMPLEMENTED | inventory.rs::on_before_drop, tests/debug_ragdoll_mover.rs | Client-only `RagdollMover`: no server effects; RA `give 60` is accepted, and `ServerDropItem`/`ServerDropEverything` destroy it without a pickup. Stock gameplay never spawns it. | CLIENT_QA_REQUIRED |
| 61 | `SurfaceAccessPass` | Surface Access Pass | IMPLEMENTED | inventory.rs, doors.rs, session/admin.rs, tests/surface_access_pass.rs | `SingleUseKeycardItem` from the extracted prefab: ExitGates only, no closing of an open door, consumed on a successful use, removed after `_timeToDestroy` (2.38 s) or on holster, and no pickup after a used pass is dropped. | CLIENT_QA_REQUIRED |
| 62 | `GunSCP127` | SCP-127 | IMPLEMENTED | scp127.rs, tests/scp127.rs |  | CLIENT_QA_REQUIRED |
| 63 | `KeycardCustomTaskForce` | Custom Task Force keycard | IMPLEMENTED | keycards.rs, tests/keycard_nametag.rs | `_customNametag` writes the holder. | CLIENT_QA_REQUIRED |
| 64 | `KeycardCustomSite02` | Custom Site-02 keycard | IMPLEMENTED | keycards.rs |  | CLIENT_QA_REQUIRED |
| 65 | `KeycardCustomManagement` | Custom Management keycard | IMPLEMENTED | keycards.rs |  | CLIENT_QA_REQUIRED |
| 66 | `KeycardCustomMetalCase` | Custom Metal Case keycard | IMPLEMENTED | keycards.rs |  | CLIENT_QA_REQUIRED |
| 67 | `MarshmallowItem` | Marshmallow Man item | PARTIAL | marshmallow.rs, session/marshmallow.rs, inventory.rs, session.rs, damage.rs, cassie.rs, announcements.rs, tests/marshmallow.rs | Swing command parsing, 0.7 s tolerant cooldown, backtracked sphere, strict client-claimed hitbox, 90 damage with handler 22 (full friendly fire, no detector report), hit/swing RPCs, direct hitmarker, hold/drop cleanup and evil serial sync (including late join) are ported. SCP deaths now queue `CassieScpTerminationAnnouncement` with the handler's `TERMINATED BY MARSHMALLOW MAN` line, `SCP` + `TerminatedByMarshmallowMan` subtitle parts, priority -1 and the one-second wait; victims dying within that second merge into one announcement. An empty autosync from an evil instance triggers the cackle: a public RPC byte 4 with the native non-tolerant `AbilityCooldown` doubles (`NextUse`, `InitialTime`, 7 s) and `TraumatizedByEvil` for 5 s on every first-person player within 5 m not holding an evil marshmallow; SCP-500 heals that effect. An evil kill adds the unclamped `EvilAHPOnKill = 100` directly to the owner's evil AHP process, and every held evil marshmallow heals its owner by `Time.deltaTime * 3` up to max health (`UpdateObserverItems` calls `AlwaysUpdate` on all items). `OnAdded` and `AlwaysUpdate` reselect every held marshmallow; `AllowHolster = false` makes `AllowDropping` false while equipped, so a client drop is ignored and admin clears still destroy it. `BlockedInteractions` (`OpenInventory`, `BeDisarmed`, `GrabItems`, values 2/4/8 from the schema) block item selection, disarming and pickup search for as long as the item is held. An evil marshmallow grants `ScpOverride` (1024) through `GetPermissions`, and `ServerRequestHolster` sends public RPC byte 2 with no arguments; `HolsterAnimTime = 1.1` is the client animation, not a server delay. While `MarshmallowEffect` is enabled the victim takes 0.75x damage, cannot sprint and moves at 1.55x; its 0.5 speed limit is gated on `IsLocalPlayer` and is not copied to the server. `OnEffectUpdate` raises intensity to 255 once `TimeLeft <= 1.1`, and only `IntensityChanged(prev != 0, 255)` requests the current item's holster. Deferred: the SCP-021-J effect-driven item removal lifecycle, `IFriendlyFireModifier`, cackle audio, exact Unity collider order and flamingo/death-handler CASSIE for other handlers. | CLIENT_QA_REQUIRED |
| 68 | `Scp1509` | SCP-1509 | IMPLEMENTED | scp1509.rs, session/scp1509.rs, tests/scp1509.rs |  | CLIENT_QA_REQUIRED |
| 69 | `Scp021J` | SCP-021-J | PARTIAL | session/scp021_j.rs, tests/scp268.rs, tests/marshmallow.rs | The 12-effect whitelist, `MarshmallowEffect` state 1, persistent 450/450 AHP process, `ReleaseEvil` RPC and marking of held marshmallows as evil match C#. The evil process is healed by 100 on each evil marshmallow kill; held evil marshmallows regenerate 3 HP/s. `SugarCrave`, item creation and the Christmas holiday gate are not ported. | CLIENT_QA_REQUIRED |

## Cross-cutting mechanics

| Mechanic | Status | Evidence |
|---|---|---|
| Spawn (`give`, loadout, map pickup, SCP-914, gifts) | IMPLEMENTED | `inventory.rs`, `tests/inventory.rs`, `tests/scp914/` |
| Pickup/search reservation, distance and role checks | IMPLEMENTED | `searches.rs`, `tests/searches.rs` |
| Item serialization (detail payloads, custom cards) | IMPLEMENTED | `keycards.rs`, `tests/keycard_nametag.rs` |
| Inventory capacity, transfers, partial ammo pickups | IMPLEMENTED | `tests/ammo_armor.rs`, `tests/ammo_drops.rs`, `tests/inventory.rs` |
| Use timers, cancellation and consumption | IMPLEMENTED | `tests/medicines.rs`, `tests/special_items.rs` |
| Owner data (card owner/role, reticles, flashlight, radio, jailbird wear) | IMPLEMENTED | `inventory.rs`, `firearms/attachments.rs`, `jailbird.rs` |
| Transfer, drop and death | IMPLEMENTED | `tests/inventory.rs`, `tests/item_states.rs` |
| Role change and escape | IMPLEMENTED | `tests/escape.rs`, `session.rs` |
| Reconnect and late join | IMPLEMENTED | `send_firearm_sync`, `item_snapshots`, `keycard_nametag.rs` |
| Server restart / round restart | IMPLEMENTED | `tests/round_lifecycle.rs` |
| Effect cleanup | IMPLEMENTED | `effects.rs`, `tests/cola.rs` |
| Wire sync (Autosync RPCs, AttachmentCode, reserve ammo, spectator HUD) | IMPLEMENTED | `firearms/`, `tests/firearms.rs`, `tests/flashlight.rs`, `tests/reflex_sight.rs`, `tests/reserve_ammo.rs` |
| Reserve ammo lifecycle (set/add/clamp, drop minimum and split, death/disarm, capacity overflow, spectator HUD) | IMPLEMENTED | `inventory.rs`, `pickups.rs`, `tests/ammo_armor.rs`, `tests/ammo_drops.rs`, `tests/reserve_ammo.rs` |
| Christmas SCP-2536 `CandyBagGift` roll | IMPLEMENTED | `scp330.rs::bag_gift_roll`, `session/seasonal_objects.rs` |

## Ammunition lifecycle audit

Sources: `InventoryExtensions.ServerSetAmmo/ServerAddAmmo/ServerDropAmmo/ServerDropEverything`,
`Inventory.CmdDropAmmo`, `AmmoSearchCompletor`, `ReserveAmmoSync`, `AmmoPickup`,
`InventoryLimits`, `BodyArmorUtils` and the five `AmmoPickup` prefab fields in `items.json`.
`tests/ammo_drops.rs` covers the cases that previously diverged.

| Scenario | Official server | SLRusted | Evidence |
|---|---|---|---|
| `CmdDropAmmo` wire input | `byte ammoType`, `ushort amount`, no extra payload | Reads both with `NetworkReader` and rejects trailing bytes | `inventory.rs::CMD_DROP_AMMO`, `session.rs::on_drop_ammo` |
| Small manual drop | `checkMinimals: true` raises `amount` to `floor(PickupDropModel.SavedAmmo / 2)` when the reserve is larger | Same, from `data/world/items.json` (7 / 3 / 20 / 15 / 7) | `tests/ammo_drops.rs::command_drop_applies_check_minimals_and_clamps_to_the_reserve` |
| Amount above reserve | Clamped to the reserve, not rejected | Clamped; a stale client HUD still drops what the player has | same test |
| Pickup stack size | `while (amount > 0)` spawns `min(amount, AmmoPickup.MaxAmmo)` per pickup | Same; `MaxAmmo` is extracted from `_maxDisplayedValue` (75 / 80 / 24 / 60 / 28) | `tests/ammo_drops.rs::dropped_ammo_is_split_at_the_pickup_max_and_weighs_the_prefab_default` |
| Pickup weight | `AmmoItem.Weight = 0.25 + PickupDropModel.SavedAmmo * 0.01` | Uses the prefab value, not the dropped count | same test |
| Pickup serial | `PickupSyncInfo(ammoType, weight, 0)` for every dropped stack; the constructor replaces 0 with `ItemSerialGenerator.GenerateNext()` (`PickupSyncInfo.cs:22`) | Each stack gets the next generated serial | `tests/ammo_drops.rs::dropped_ammo_is_split_at_the_pickup_max_and_weighs_the_prefab_default` |
| Reserve after drop | `ReserveAmmo[type] = value - min(amount, value)` and `SendAmmoNextFrame` | `remove_ammo` sends `TargetRefreshAmmo` with the new arrays | `inventory.rs::remove_ammo/send` |
| Zero reserve entry | Kept in `ReserveAmmo` with value 0 | Removed from the Rust vector; the client's `TargetRefreshAmmo` clears and rebuilds its dictionary, so this is not observable | `inventory.rs::add_ammo`, `Inventory.UserCode_TargetRefreshAmmo` |
| Death / disarm / strip | `ServerDropEverything` calls `ServerDropAmmo(type, ushort.MaxValue)` with `checkMinimals: false` | `drop_ammo_all` does the same; one pickup per `MaxAmmo` | `tests/ammo_drops.rs::whole_inventory_drop_does_not_raise_small_stacks` |
| Armor capacity shrink | `BodyArmorUtils` drops only the excess with `checkMinimals: false` | `take_capacity_overflow` feeds `drop_ammo_all` with the exact excess | `tests/ammo_armor.rs` |
| Search start with a full reserve | `AmmoSearchCompletor.ValidateAny` rejects at `CurrentAmmo >= MaxAmmo` | `can_collect` rejects ammo at the same limit | `inventory.rs::can_collect` |
| Partial pickup | `min(current + SavedAmmo, limit) - current`; unsampled rounds stay on the ground | Same; the remaining `SavedAmmo` SyncVar is rewritten and the pickup stays on the floor unreserved | `tests/ammo_armor.rs` |
| Empty pickup | `SavedAmmo == 0` is destroyed even though it gives no rounds | Destroyed on completion instead of leaving a floor pickup | `tests/ammo_drops.rs::an_empty_ammo_pickup_is_destroyed_on_collection` |
| `ServerSetAmmo` | Clamps to `[0, 65535]` | `add_ammo` clamps to the same range | `inventory.rs::add_ammo` |
| Spectator HUD delta | `(sbyte type, byte min(reserve, 255), RecyclablePlayerId)`, one cached `LastSent` per owner | Same format; cached per `(owner, type, amount)`; spectators only | `tests/reserve_ammo.rs`, `session/firearms.rs` |
| New spectator / disconnect | `SendAllToNewSpectator` on a non-alive role; `OnPlayerRemoved` clears `LastSent` | Snapshot on role change; cache cleared on disconnect | `session.rs::set_role/on_disconnected` |

Known differences left open: the native `MaxAmmoAlreadyReached` / `MaxAmmoReached` hints are not
sent (the hint subsystem is not ported), and LabApi's `OnDroppingAmmo` / `OnDroppedAmmo` events
have no plugin host yet. Neither changes the amount or the wire state.

## Open gaps

- Marshmallow Man item (67): the swing/RPC/hitreg/damage core, death/C.A.S.S.I.E. text and the
  evil cackle are ported. `TraumatizedByEvil` is present in the prefab and schema (Halloween only)
  and is healed by SCP-500, so no extractor change is needed; the cackle's audio/visual playback
  remains client-side. Auto-select on add and every frame, the `BlockedInteraction` blockers,
  the `AllowDropping` gate, the public holster RPC and the evil `ScpOverride` door permission are
  ported; `HolsterAnimTime = 1.1` is only the client turn-back animation. The enabled
  `MarshmallowEffect` now applies the 0.75 damage modifier, 1.55 movement multiplier and
  `SprintingDisabled`, and raises its intensity to 255 at `TimeLeft <= 1.1` to request the
  equipped item's holster; the 0.5 speed limit stays client-local. The effect-driven item
  removal lifecycle, `IFriendlyFireModifier`, cackle audio and exact Unity collider order remain
  open. SCP-021-J still lacks `SugarCrave`, item creation and the Christmas holiday gate; the
  effect state and evil RPC are already sent.
- SCP-330 Halloween candies and the effects the stock server never enables.
- Micro-HID: the cycle, both beams, the player and destructible hitmarkers, breakable-window beam
  damage, the pedestal pickup-serial RPC (including late join) and prefab sound emission ranges
  are ported. `WindupSyncModule` intentionally does not replay windup to late joiners in 14.2.9;
  the charge beam only force-opens doors, with 350 damage reserved for the overcharge. The
  SCP-939 visibility controller that consumes the emission ranges is outside item parity.
- SCP-244: the door state gate is implemented; extract `_consideredOpenThreshold` from the
  door prefabs and decode Unity's `StreamedClip` to reproduce the exact crossing time. The
  `Scp244Lid` client/pressure effect is not ported. Drops already use the owner's rotation:
  `FpcMouseLook.TargetHubRotation` is yaw-only and pitch lives in `PlayerCameraReference`,
  so the server's yaw quaternion is correct (`session/scp244.rs`).
- Seasonal projectile leftovers: regenerate `data/world/items.json` with the updated extractor,
  then use the exported collision mask and cooked settings in the runtime. Fragments and the
  `RpcStopProjectile`/`RpcBonk` client hooks are still not produced by the server.
- `UsableItemsController.Update` recomputes `GetSpeedMultiplier` every frame; the server here
  samples SCP-1853's modifier once at request time. `Metal`, `SlowMetabolism` and `AmnesiaItems`
  are not ported, so their `IUsableItemModifierEffect` multipliers (medical ×0.5, SCP-330 ×3,
  zero for blocked medical items) are missing. The generic `ItemCooldownMessage` is not sent.
- Graphical client verification of every item above.
