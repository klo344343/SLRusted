# Item implementation status

This page tracks item mechanics for SCP:SL 14.2.9. Regenerate the local item and prefab metadata
with these extractor modes.

```text
tools/asset-extract/.venv/Scripts/python -I tools/asset-extract/extract.py <SCPSL_Data> data/world items
tools/asset-extract/.venv/Scripts/python -I tools/asset-extract/extract.py <SCPSL_Data> data/world identities
```

## Implemented mechanics

| Items | Behavior |
|---|---|
| Standard/custom keycards, Surface Access Pass | Serial, held permissions, drop/pickup; custom detail payloads, configured text/colors/printed serial/rank/wear and late-join synchronization. `givecard` creates configured cards. `NametagDetail` follows the three write paths: a map pickup draws a `People` fake name (`Names914` inside SCP-914), an inventory card writes the owner `DisplayName`, a custom card writes the configured holder, each with the prefab prefix (`_fallbackPrefix`, or the `_roleBasedPrefixes` override for the owner role). The Surface Access Pass grants the extracted ExitGates permission, refuses to close an open door, is consumed by a successful use and removes itself after 2.38 s or on holster; a used pass is destroyed instead of dropped. |
| COM-15/18/45, FSP-9, Crossvec, E-11-SR, AK, Logicer, FR-MG-0, A7 | Automatic action, attachments, magazine/chamber/action state, reload/unload, ADS state sync and hitscan damage. The held weapon applies its prefab's weight-based sprint and stamina modifiers where present. Magazine, chamber and attachments survive drop, collection by another player and late joining. The weapon flashlight toggles with its 0.5 s cooldown, resets when the firearm is dropped and reaches late joiners; reflex-sight reticles are stored per serial, change only near an online workstation and are re-sent to the owner's spectators. |
| 9 mm, 5.56, 7.62, .44, 12 gauge ammo | Reserve synchronization, partial pickup, remaining box count, dropping and armor-dependent capacity. |
| Light/combat/heavy armor | Collection replaces the old vest, damage efficacy, wearable synchronization, ammo and category capacity. Excess items/ammo are dropped on capacity loss. Worn armor applies movement and stamina penalties, with SCP-1853 immunity. |
| Micro-HID | The full cycle (wind-up, primary beam, charge sustain/overcharge, broken cone), energy drain, SCP-914 states and the SCP-079 reward are ported, with prefab-driven movement cap 5.4 m/s and sprint stamina cost ×1.30. The controller order, 30° broken cone, overcharge handler byte (`PrimaryFire`, `Disintegrate = true`), death-path reward, backtrack validation, the player-hit hitmarker and the beam handler's `Disintegrate = false` byte match 14.2.9. The beam also damages breakable windows on the `Glass` mask with an `AttackMask` line-of-sight check and sends the same direct hitmarker as C# for each destructible hit. The pedestal registers its pickup serial and includes it in the late-join snapshot like `DrawAndInspectorModule`; `WindupSyncModule` in 14.2.9 has no late-join replay, only future deduplicated windup changes. The prefab's windup/winddown/firing source ranges are parsed and selected by phase; doors are force-opened by the charge beam and damaged only by the overcharge explosion, as in C#. Outside the item subsystem, SCP-939's custom visibility controller (the consumer of those ranges) is still not ported. |
| Radio | Enable/range, idle and transmit battery drain, voice relay, transmitter position, state across owner changes, ground visuals and late-join snapshot. In SCP-914, OneToOne and Fine refill the battery to 100% without changing enabled/range/loudspeaker mode: a held radio sends the native status diff on the same serial, a ground radio moves in place with no status message. Rough/Coarse destroy it and VeryFine follows the extracted flashlight/SCP-1576 outputs. |
| Flashlight, lantern | Authorized held-item toggle and late-join synchronization. |
| Coin | Server-generated flip result and cooldown. |
| Debug ragdoll mover | Client-only `RagdollMover`: its movement is never simulated by the server. Remote Admin can `give <player> 60`; the drop path consumes it without spawning a pickup, as `RagdollMover.ServerDropItem` does. |
| Medkit | Server-timed use/cancel, 65 HP healing capped at role maximum, single consumption, cures Burned. |
| Painkillers | Server-timed activation/cancel/consumption and asset-curve regeneration (50 HP over approximately 15 s), cures Concussed. |
| SCP-500 | Pickup/drop, server-timed activation/cancel/consumption, immediate 100 HP healing and asset-curve regeneration (100 HP over approximately 10 s), cures Burned, Concussed and Deafened. |
| Adrenaline | 40 AHP, full stamina, eight seconds of Invigorated, cures Concussed and cardiac arrest, and disables SCP-939's `AmnesiaVision` overlay (`Adrenaline.OnEffectsActivated`). |
| SCP-207 | Pickup/drop, server-timed consumption, 30 HP and full stamina on activation, four intensities with the extracted stack damage and movement multipliers, no sprint stamina cost, SCP-500 cure. `Vitality` suppresses its damage ticks (`Scp207.OnTick`), while the heal and stacks remain. Mixing it with Anti-SCP-207 disables the fresh drink and explodes the drinker after 1.05 s. |
| Anti-SCP-207 | Pickup/drop, server-timed consumption, the extracted stack healing at full or missing health and the growing persistent AHP process once full, speed penalty, SCP-500 cure. The damage modifier is ported: a lethal hit leaves the drinker at 1 HP with the AHP processes cleared and the effect disabled (with the break sound), and the following 0.75 s take no damage while tesla damage stays zeroed for 2 s; the cola's own translations and the 1509 handler are never saved from. `Vitality` returns the speed multiplier to 1. |
| SCP-1576 | Pickup/drop, four-second use with spectator start/stop warnings, 30 s transmission, receivers within 110 units of an active headset, effect intensity following the remaining time and a 120 s per-serial cooldown. |
| SCP-1853 | Danger stacks, the SCP-207 and Anti-SCP-207 conflicts, Poisoned damage and weapon, search and use modifiers. All eight dangers are fed: the warhead, `CardiacArrest`, being an SCP-096 rage target, pocket corrosion, damage taken, SCP/zombie/armed-enemy sightings. |
| SCP-268 | Timed use, Invisibility, the `Scp268Hat` wearable bit, a personal cooldown and forced holstering when the effect expires. |
| SCP-330 | Bowl, six-candy bag, individual or full-bag drops, partial transfers, server-timed eating, the standard color effects and `addcandy`. The third take applies SeveredHands. The Christmas `CandyBagGift` rolls 10% Black and then independently 5% Pink; a Pink miss takes a fresh normal candy that replaces even the Black one. |
| SCP-1344 | Inspection, staged equipping, wearable and status synchronization, blindness decay, cancelable removal and SeveredEyes damage. |
| SCP-244a/b | Timed deployment, tipped-jar activation, chance-based HCZ spawn for SCP-244b, fog growth, room and door transfer, longer searches of deployed jars, and fog lingering after retrieval or blast destruction. Hypothermia accounts for exposure, temperature, damage, movement, searching and automatic firearm draw/reload/ADS speed. A timed Remote Admin effect can force exposure. |
| SCP-018 and SCP-2176 | Throws, contacts, activation and explosion or shatter. SCP-2176 also triggers flashes, local lockdown and Tesla overload. |
| HE and flashbang | Pin, weak/full throw, cancel, drop after pin pull, synchronized fuse and motion, blast cover, damage and timed effects. The blast also damages breakable windows (`_playerDamageOverDistance` with line-of-sight blockers) and damageable doors (`_doorDamageOverDistance`, no line-of-sight check). A dropped HE or flashbang (a `TimedGrenadePickup`) within 40 % of the blast radius and in line of sight is destroyed and replaced by its activated projectile owned by the explosion's attacker, so it explodes on its own fuse. |
| Snowball, coal, SCP-2536 special coal | Pin, weak/full throw and cancel. The whole flight is precomputed at the throw (`TrajectoryPhysics`: a sphere cast every 0.1 s against the static world), synced as start/end time, start/end waypoint positions and the start vertical velocity, and the pickup is swept every frame with a capsule (`OverlapCapsule` from the previous position to the current one, radius 0.1). The first player hitbox touched takes the effect once per projectile and only when `HitboxIdentity.IsDamageable` (`_friendlyFireInteraction`): the snowball deals 15 direct health damage (no AHP/hume shield) doubled on a headshot and doubled again when cooked (primed over four seconds), applies `Snowed` for 5 s and pushes the victim 15 m/s horizontally and 2 m/s up along `TrajPhysics.LastVelocity`; the plain coal consumes the hit; the special coal moves a hit human onto the nearest first-person SCP (SCP-1507 roles outside the SCP team excluded) and zeroes the look angles. The thrower is immune for `_selfDamageDelay` (1 s snowball/coal, 0.3 s special coal), the pickup is removed `_destroyTime` after the landing point (2/3/5 s) and the sweep stops at the destination while the server keeps flying (the original's `_stopProjectileOnImpact` only stops clients). |

Search reservations, distance/role checks and cancellation apply to supported pickups.
Supported equipment keeps its serial when dropped on death or recovered after escape.
Keycard inspect start/stop and firearm `SimpleInspectorModule` requests now receive their
native Autosync responses. The keycard snapshot includes inspection start times for late
joiners. Firearm inspect completion follows the extracted controller's timed idle transition;
if a transition cannot be resolved, completion relies on client animation and holstering.
The Surface Access Pass prefab does not enable inspect. These paths require graphical client QA.
Doors now emit keycard use feedback after a permission check, including denials subject to the
door's cooldown. Chaos cards also receive the requester's permission flags and name; unnamed
connector doors can currently fall back to `Door_UNKNOWN`. Surface Access Pass permissions are
resolved against the interacting door's `TargetState`; non-door requesters have no closing
restriction.
Protected locker chambers, generator unlocks and the warhead reader also send the standard
card-use feedback. Their requester signatures are not in the extracted data, so the Chaos card's
additional detailed display message is not sent for those interactions yet.

## Still unfinished

- The seasonal projectiles' leftovers: the extractor now records `_collisionMask`,
  `_destroyedObject` with rigidbody fragments, `SnowballItem._cookedSettings` and the `_bonk`
  clip, but `data/world/items.json` must be regenerated and the fields wired into the runtime.
  Until then the flight casts against the `Grenade` layer's collision mask, no fragments spawn and
  a cooked snowball only doubles its damage while keeping the base throw velocity. The client-only
  `RpcStopProjectile`/`RpcBonk` audio and particle hooks are not sent; `Snowed` only exists while a
  holiday that enables it is active (the stock server has none, so its effect call is ignored like
  the original's missing component).
- SCP-244: fog respects the door's `IsConsideredOpen()` threshold, and `SpawnProtected`
  suppresses exposure like `Vitality`. The prefab's `_consideredOpenThreshold` is not
  extracted (the port uses the C# default `0.7`), and the Unity `StreamedClip` curve is
  approximated by endpoint poses, so the exact crossing time is still client QA. The
  `Scp244Lid` pressure effect is not ported. Drops use the owner's yaw only:
  `FpcMouseLook.TargetHubRotation` is yaw-only and pitch lives in `PlayerCameraReference`.
- The exact ordering of the nested modifier re-application inside `AntiScp207`'s simulation
  (the probe applies the handler once with the other modifiers, not twice).
- The seasonal candy behaviours (the ordinary outcomes, including black candy's teleport through
  `Scp106PocketExitFinder`/`SafeLocationFinder`, are ported). SCP-021-J now disables the full
  12-effect whitelist, raises `MarshmallowEffect` to state 1 and sends the public evil RPC to held
  marshmallows. The Marshmallow Man swing/RPC/hitreg/damage core, SCP death CASSIE and the evil
  cackle (public RPC with native cooldown doubles and `TraumatizedByEvil` within 5 m on Halloween),
  direct AHP-on-kill (+100, unclamped), 3 HP/s evil regeneration, auto-select, interaction
  blockers, the `AllowDropping` gate, the public holster RPC and the evil `ScpOverride` door
  permission are ported. An active `MarshmallowEffect` applies 0.75 damage, 1.55 movement and no
  sprint, and its `1 -> 255` transition at `TimeLeft <= 1.1` requests the equipped item's holster;
  the effect-driven item removal lifecycle, friendly-fire modifier, cackle audio and exact collider
  order are still open.
- The effects the stock server never enables (`Asphyxiated`, `Ensnared`, `Exhausted`,
  `SilentWalk`), the Halloween
  SCP-330 candies and the remaining Marshmallow Man effects (`Metal`, `SugarHigh`,
  `SugarRush`, `Spicy`, `OrangeCandy`, `WhiteCandy`, `SlowMetabolism`, `Prismatic` and
  `SugarCrave`), the cackle audio/visual playback, remaining cures, and wearable combinations
  beyond armor.
- Exact PhysX parity for the existing Rapier pickup simulation, dynamic item spawns (SCP-079
  cameras, pocket escapes), search latency compensation and final verification in the official
  graphical client with multiple players.

## Verification

`cargo test --workspace --no-fail-fast` covers item transfers, ammo conservation, armor swaps,
medicine timers and role resets. `special_items` exercises SCP-330 and SCP-244, and
`client_messages` covers the SCP-1344 status protocol, equipping and removal. Grenade tests
check throws, fuses, cover and friendly fire against the extracted settings. The `flyby` test
throws a snowball and the SCP-2536 coal down a corridor: the snowball damages a scientist but
never the thrower, the pickup disappears two seconds after landing, and the coal moves the struck
human onto the SCP sitting across the room. Tests requiring
extracted assets or oracle fixtures skip when those files are absent. Graphical client testing
of appearance, animations and sounds remains open.
