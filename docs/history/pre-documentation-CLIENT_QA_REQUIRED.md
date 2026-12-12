> Historical snapshot from the Alpha 3 source archive. Statements below may be superseded by the current root documents. Relative Markdown links have been rebased; original code examples and prose are retained.

# CLIENT_QA_REQUIRED — SCP-127 voice events

Server-side event selection and delivery are covered by automated tests. The official client must
confirm the audible and visual result: SLRusted sends only the original 14.2.9 Autosync RPCs and
translation ids from `data/world/items.json`; it does not generate voice or replace it with chat
messages.

## Setup

1. Use a freshly extracted `data/world/items.json` and `data/world/cassie.json`. No extractor
   regeneration is required for this change.
2. Join at least three clients: an SCP-127 owner (Class-D is used by the automated tests), a
   second observer in the same round, and one player who joins after the owner already holds the
   weapon.
3. Give SCP-127 through `/give`, a map pickup, a locker, an SCP-914 result and a role loadout.
   Each path must produce one `OwnerRegistered` for the new holder, received by the owner and by
   observers.
4. Confirm the wire payload is `[sync id 15, RpcType 0, ReferenceHub player id]`. On late join the
   new client receives only that registration for each existing SCP-127; older clients are not
   re-sent it.

## Owner and observer audio

- [ ] The owner hears every selected line with the native SCP-127 voice and sees the matching
      subtitle/translation.
- [ ] A second observer hears the same line from the weapon/owner position, with native range
      falloff and without duplication.
- [ ] A late joiner hears subsequent lines after receiving `OwnerRegistered`, with no stale owner.
- [ ] Dropping the weapon sends the dropped greeting with the previous owner in the extra data;
      the new holder gets a fresh owner registration.
- [ ] Owner death, disconnection, destruction and round restart leave no voiced line addressed to
      a former owner; a new round is silent until the gun is picked up again.

## Triggers and timing

Each item below must fire at most once per queued event, with the extracted translation and
priority; repeated lines must not repeat until the collection's pool is exhausted.

- [ ] Draw and chamber animation events (`Play(voice_collection)`), including the pickup draw.
- [ ] First-equip greeting, locker greeting when taken from a locker, re-equip greeting, holster
      greeting on the third frame after holstering, and dropped greeting.
- [ ] Bad aim only after the configured fraction of the magazine has been fired without a
      chambered round; taking damage resets the counter.
- [ ] Idle chatter after the extracted two-to-three-minute interval, reset by any other voice line.
- [ ] Owner's death, a kill (victim role selects the line), and a tier/rank-up.
- [ ] Spawn-wave line only after the matching CASSIE announcement finishes, including NTF and
      Chaos mini waves; the faction must match the announced wave.
- [ ] SCP termination commentary only after the matching CASSIE announcement finishes.
- [ ] Firing, magazine regeneration, tier progression and Hume Shield behaviour are unchanged by
      the voice events.

## Reporting

Record the client build, round seed, who held SCP-127, the exact trigger attempted, whether the
owner and each observer heard it, and any subtitle or positional-audio mismatch. If a line is
missing, include the server timestamp and the client-side Autosync payload `[sync id, RpcType,
trigger, translation, priority, extra]`; the server tests already prove the sequence up to that
envelope.

---

# CLIENT_QA_REQUIRED — 30.11.2026 gameplay audit

These changes are server-tested (`cargo test -p sl-game --lib/--test ...`) but have not been
accepted with the official 14.2.9 client. Use a freshly extracted `data/world` with the updated
`tools/asset-extract/identities.py` (`Health`, `pry_block_mask`, `pry_anim_duration`).

## Combined runtime and network

- [ ] On the same map seed, repeat join, late join, disconnect/reconnect and three scene restarts.
      Check Spawn/TargetRpc order, ownership, inventory and entity state after each join.
- [ ] Walk, sprint, crouch and jump on stairs and in moving lifts. Verify passenger position,
      carried pickups and grenade trajectories before, during and after shaft transitions.
- [ ] Fire several pellets at one target before and after teleport, death and role change.
      Compare local and observer FPC updates and hit feedback.
- [ ] Repeat at 60 and 120 TPS with idle entry and wakeup. Compare wall-time timers, position
      replication and CCD. Collect client frame timings and server tick histograms with real players.
- [ ] Compare sequential and opt-in Rapier on the same seed, pickup count and client actions.
      Record slow backend transitions and any contact or CCD mismatch.

## Breakable windows / SCP-173

- [ ] Every window keeps its prefab HP (5/10/20/45/120) and breaks after the same number of hits
      as the official server.
- [ ] SCP-173 blinking next to a large pane breaks it when the 0.8 m sphere touches any part of
      the collider, even if the window pivot is farther away.
- [ ] The one `_preventScpDamage` window survives SCP-173 and SCP attacks but still takes
      firearm/explosion damage.
- [ ] Broken windows stop blocking movement and bullets; the client plays the shard animation.

## SCP-096

- [ ] Face detection uses the 0.1 dot cone, a 60 m trigger (30 m in fog), the 0.12 head radius
      and the 10 s post-rage cooldown: viewers at the cone edge and near 30 m are detected.
- [ ] Docile speed 3.9 m/s, distressed/calming 3.3 m/s, enraged 8 m/s, charging 18.5 m/s and
      3.9 m/s while prying. Charging locks ordinary input and still moves the player forward.
      Check collisions, position corrections and charge hits during a complete dash.
- [ ] PryGate: the RPC plays the pry animation and sound on clients, the gate opens after the
      extracted duration, the block mask/cooldown refuse locked or moving gates, and a human in
      the 0.2 m sphere at `gate + up * 1.5` takes the 200 gate-kill damage with a hitmarker.
- [ ] The client shows `PryingGate` for exactly 2 s and the movement-module animation.

## SCP-106

- [ ] Hunter's Atlas costs `min(estimate, distance * 0.019) + 0.15` vigor on arrival; a long
      jump can consume more than the estimate but never more than the distance cost plus the
      base cost.
- [ ] Emerging after stalk takes 1.9 s, after the atlas 1.0 s, and the x1.2 speed boost lasts the
      transition plus 5 s.
- [ ] Pocket items: a pickup dropped in Pocket warns 3 s before it is either destroyed (rarity
      0.5/0.7/1.0 recycle chance) or returned above a player outside Pocket (HCZ/EZ fallback).
      Check the pickup pose, physics drop and the warning sound from the SCP-106 prefab.
- [ ] A returned item is not duplicated and its serial/ammo survive the round trip.

## SCP-939

- [ ] Claw cadence matches 0.8 s (the 0.2 s tolerance only affects the readiness check).
- [ ] A destroyed or failed amnestic cloud fades on clients for the prefab `_destroyTime`.
      Start a second attempt while the first fades. Test death, role change and disconnect
      during spawning and after placement, including an observer who joins mid-fade.
- [ ] PauseAll clears `AmnesiaVision` for everyone in the cloud; a hit on the cloud owner clears
      only the attacker and does not re-apply amnesia to that attacker during `_pauseDuration`.
- [ ] A successful lunge landing pauses the cloud. A claw hit leaves the dedicated server's
      cloud running. Compare the owner and observer view with the official dedicated server.

## SCP-3114

- [ ] A slap deals 15 damage and grants 25 Hume Shield on every hit (not only a kill); a kill
      plays the kill line and a non-lethal hit plays the slap line.
- [ ] Disguise/reveal, strangle damage, dance and the identity history still behave as before;
      disconnect drops the live history mapping but keeps the round history.
