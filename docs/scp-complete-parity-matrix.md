# SCP parity matrix — SCP:SL 14.2.9

> Historical audit: later changes invalidate some rows, including SCP-096 PryGate
> and SCP-106 dispatch. See [the consolidation matrix](gameplay-coverage-matrix.md)
> for the current scoped findings and unresolved verification.

**Source audit branch:** `fix/scp-full-parity-1429` (historical; integration corrections follow)
**Integration base:** `1ba09620ebebd5ba641bd8b994e0e6e4887ea7ed`
**Game build:** 14.2.9 Release (Unity 6000.0.43f1)

## Method and sources

This matrix is a static, code-level audit. The source of truth is the decompiled
14.2.9 `Assembly-CSharp.dll` (`GameCore/Version.cs` confirms 14/2/9), the extracted
`data/schema/schema.json`, `data/world/*.json`, the Rust implementation and the
existing tests. Documentation in the repository was treated as a hint, never as
evidence: `docs/scp-abilities-audit.md`, `docs/scp-abilities-implementation.md`,
`PLAN.md` and parts of `README.md` still describe SCP-079 and SCP-3114 as unstarted,
although both are implemented in `crates/sl-game`.

Status meanings:

- **IMPLEMENTED** — the original class/method has a direct Rust counterpart, with
  activation, timers, state transitions, RPC/SyncVar or dirty-bit replication and
  cleanup covered by code and at least a unit test or an extracted-data test.
- **PARTIAL** — the main mechanic works, but at least one confirmed original
  behaviour is absent, approximated or unverified.
- **MISSING** — no counterpart exists in the server.
- **CLIENT_QA_REQUIRED** — server logic may be correct, but visual, audio or
  client-prediction behaviour can only be accepted with the official Unity client.
  The owner must run that check; this audit never launches the game client.

The original interaction checklist in the task was truncated after the word
“SCP”. The audit therefore covers every SCP role, every SCP-related item and every
facility SCP object found in 14.2.9 code and extracted assets; if the owner meant a
narrower extra checklist, that part is **BLOCKED — checklist text incomplete**.

## Playable SCP roles

| Role | Original 14.2.9 classes | Rust implementation | Implemented behaviour | Missing / partial behaviour | RPC / SyncVar / dirty bits | Timers / conditions | Status |
|---|---|---|---|---|---|---|---|
| SCP-173 | `PlayerRoles.Scp173Role`, `Scp173Role.ServerDoOverlay`, blink/twitches | `crates/sl-game/src/scp173.rs`, `session.rs` (routing and lifecycle) | movement lock under observation, blink/twitch state, speed, attack gating, target tracking | exact client camera-cone/line-of-sight tolerance and animation timing are not client-verified | role ability state, blink RPC, target list; dirty bits emitted on state change | observation → locked; blink cooldown from prefab; attack timing | **IMPLEMENTED**, `CLIENT_QA_REQUIRED` |
| SCP-106 | `PlayerRoles.Scp106Role`, `Scp106StateController`, pocket dimension | `scp106.rs`, `session/scp106.rs`, `scp021_j.rs` (marshmallow interaction) | stalking, sinking, pocket exit finder, corrosion, exit delays, respawn, Hunter cap | base `0.15` precondition for Atlas/exit calculations is omitted in one path; exact pocket visuals require client | state RPCs, position-based exit RPC, corrosion timer | `PD exit count`, warp cooldown, corrosion interval | **PARTIAL**, `CLIENT_QA_REQUIRED` |
| SCP-049 | `PlayerRoles.Scp049Role`, `Scp049Game` / cure target selection | `scp049.rs`, `session/scp049.rs` | cure targeting, charge, cooldown, revive into 049-2, kill credit, doctor AI hooks | motion-based target preview is server approximation | ability meter, target RPC, cure RPC | charge time from prefab, cooldown, revive delay | **IMPLEMENTED**, `CLIENT_QA_REQUIRED` |
| SCP-049-2 | `PlayerRoles.Scp0492Role`, zombie hunger/regeneration | `scp0492.rs`, `session/scp0492.rs` | zombie speed, damage, hunger, regeneration from corpses, team/role synchronisation | corpse-selection quirks on crowded bodies not client-tested | ability/hunger state, regeneration RPC | hunger decay, regeneration tick | **IMPLEMENTED**, `CLIENT_QA_REQUIRED` |
| SCP-079 | `PlayerRoles.Scp079Role`, camera/turret/lockdown/elevator/facility systems | `session/scp079.rs`, `main.rs` (camera/turret/door integration), `docs/scp079-implementation.md` | experience, tier upgrades, camera teleport, speakers, room/airlock lockdown, elevators, turrets, Tesla, blinking lights, doors, blackout, reclaim, recontainer | some access-list edge cases and client camera transition remain to verify; docs still call it unstarted | tier/experience autosync, ability cooldowns, camera/door/turret RPCs, interactable ownership | tier costs, cooldowns, AP regen, blackout duration | **IMPLEMENTED**, `CLIENT_QA_REQUIRED` |
| SCP-096 | `PlayerRoles.Scp096Role`, `Scp096StateController`, `Scp096TargetsTracker`, prygate | `scp096.rs`, `session/scp096.rs` | distressed/enraged/charging states, face tracking, targets tracker, charge movement, damage, door destruction, try-not-to-cry, command hooks | prygate (`PryGate`) interaction not ported | rage/ability SyncVars, `Rpc` indices 1,3,5,8 etc., target list RPC with dirty bit | cry duration, charge speed/cooldown, target decay | **PARTIAL**, `CLIENT_QA_REQUIRED` |
| SCP-939 | `PlayerRoles.Scp939Role`, amnestic cloud, vocalizations/lunge | `scp939.rs`, `session/scp939.rs` | lunge, amnestic cloud, damage/effect application, cooldown, role state | exact sound projection and cloud visuals are client-side only | ability/cloud RPCs, effect autosync | lunge/cooldown from prefab, cloud duration | **IMPLEMENTED**, `CLIENT_QA_REQUIRED` |
| SCP-3114 | `PlayerRoles.Scp3114Role`, `Scp3114Disguise`, knife/tackle | `scp3114.rs`, `scp3114_history.rs`, `session/scp3114.rs` | disguise identity, role history, animation/state, knife/tackle, death cleanup, target selection | residual per-player histories/ragdoll timers on disconnect; disguise visuals need client QA | disguise RPC, target/state autosync, history replay on late join | disguise duration, attack cooldown, ragdoll removal delay | **PARTIAL**, `CLIENT_QA_REQUIRED` |

## SCP items and throwables

| Item | Original 14.2.9 classes | Rust implementation | Implemented behaviour | Missing / partial behaviour | RPC / autosync | Timers / conditions | Status |
|---|---|---|---|---|---|---|---|
| SCP-127 | `GunSCP127`, `Scp127ActionModule`, `Scp127MagazineModule`, `Scp127TierManagerModule`, `Scp127HumeModule`, nine `Scp127*VoiceTrigger` classes | `firearms/scp127.rs`, `firearms/scp127_voice.rs`, `firearms/animator.rs`, `firearms/mod.rs`, `cassie.rs`, `inventory.rs`, `session.rs` | auto archetype, prefab tier stats, regeneration, XP from damage/kill/passive, Hume ceiling, kill/rank-up ammo, drop/pickup ownership; native `OwnerRegistered`/`PlayLine` RPCs, extracted translations/priorities, friendship gating, late-join replay, all nine triggers including the Pickup/Chamber animation event | audible clip selection, 3D spatial framing and subtitle display are client-side and not verified here; the integrated implementation suppresses kill lines for LowRewardRoles, matching ServerTryProcessLethalDamageAward | autosync `[tier_manager,0] + u16 tier/xp`; voice uses an autosync RPC with the extracted manager subcomponent, owner id or `trigger, translation, priority[, dropped owner]` | re-equip within `10 s`, BadAim after `0.8 × AmmoMax` misses, IdleChatter `2..3 min`, CASSIE lines after announcement finishes, kill/rank-up/wave/termination hooks | **IMPLEMENTED** (server-side voice and gameplay), `CLIENT_QA_REQUIRED` |
| SCP-018 | `Scp018Projectile`, `Scp018Physics` | `grenades/scp018.rs` | activation threshold, bounce velocity, fuse, capped speed, precalculated trajectory, prediction RPCs, collision/detonation | exact client trajectory/prediction and out-of-range destruction unverified; possible parallel Client QA work in `D:\SLRusted-client-qa` | `RpcPlayBounce` hash `57336` (`f32 velSqr`), `SendPhysicsModuleRpc` hash `25953` (19-byte `BounceData`) | speed² ≥ 16, 80 s fuse, `PRECALC_TIME=0.2`, step `0.1`, margin `0.04` | **PARTIAL**, `CLIENT_QA_REQUIRED` |
| SCP-2176 | `Scp2176Grenade` / infection effect | `grenades/scp2176.rs`, `session/scp_throwables.rs` | grenade explosion, infection effect, status integration, duration | visual/audio infection effects client-only | grenade spawn/explosion RPC, effect autosync | infection duration from prefab | **IMPLEMENTED**, `CLIENT_QA_REQUIRED` |
| SCP-1499 | `Scp1499`/gas mask logic | none | — | no item, no pickup, no teleport/swap mechanic | — | — | **MISSING** |
| SCP-1509 | `Scp1509` grenade / effect | `scp1509.rs`, `session/scp1509.rs` | effect application, Hume interaction, cleanup | client visuals | effect RPC | effect duration | **IMPLEMENTED**, `CLIENT_QA_REQUIRED` |
| SCP-1853 | `Scp1853Hitscan`/firearm modifier | `scp1853.rs`, `session/scp1853.rs` | damage/shield interaction, hook integration | firing FX client-only | firearm RPCs / autosync | weapon cooldown | **IMPLEMENTED**, `CLIENT_QA_REQUIRED` |
| SCP-244 | `Scp244`, gas cloud | `scp244.rs`, `pickups/scp244.rs`, `session/scp244.rs` | pickup, activation, cloud duration, damage/effect | cloud visuals client-only | pickup + cloud RPC | duration from prefab | **IMPLEMENTED**, `CLIENT_QA_REQUIRED` |
| SCP-268 | `Scp268`, invisibility/effect | `scp268.rs`, `session/scp268.rs` | effect, duration, interaction blocking | visual cloak client-only | effect autosync | duration | **IMPLEMENTED**, `CLIENT_QA_REQUIRED` |
| SCP-939 amnestic cloud | see SCP-939 role | `scp939.rs` | see role row | — | effect RPC | — | **IMPLEMENTED**, `CLIENT_QA_REQUIRED` |
| SCP-021-J | marshmallow interaction | `session/scp021_j.rs` | held marshmallow marked evil, SCP-106 interaction | visual marker client-only | item state RPC | — | **PARTIAL**, `CLIENT_QA_REQUIRED` |
| SCP-1344 | status message handler | `session/scp1344.rs`, `slrusted/tests/smoke.rs` | status message round-trip | full gameplay effect outside SCP scope | `Scp1344StatusMessage` | — | **IMPLEMENTED** (wire), `CLIENT_QA_REQUIRED` |
| Micro-HID | `MicroHidItem`, energy/overload | firearm/effect modules | charge, fire, overload, SCP-079 reward hook | client FX | energy autosync, fire RPC | charge/overload timers | **IMPLEMENTED**, `CLIENT_QA_REQUIRED` |

## Facility SCP objects

| Object | Original 14.2.9 classes | Rust implementation | Implemented behaviour | Missing / partial behaviour | RPC / SyncVar / dirty bits | Timers / conditions | Status |
|---|---|---|---|---|---|---|---|
| SCP-914 | `Scp914Item`/`Scp914Machine`, processing modes, bell/controls | `scp914.rs`, `session/scp914.rs`, `main.rs` | controls, cycle timing, door/audio events, player transport, inventory upgrade path | custom processors unsupported; mode hardcoded in one path; `rand::random::<f32>()` instead of deterministic server RNG; upgrade table partial | machine state RPC, bell/control events, inventory mutations | cycle duration per mode, cooldown | **PARTIAL**, `CLIENT_QA_REQUIRED` |
| SCP-330 | `Scp330Bag`/`Scp330Cabinet`, candy selection, bowl, transfers | `scp330.rs`, `session/scp330.rs` | bowl, individual candy pick/eat/transfer, common and Halloween candy effects, bag refresh, chamber controls | Halloween interactions require client QA | bowl/bag autosync, candy RPC | cooldown, bag refresh | **PARTIAL**, `CLIENT_QA_REQUIRED` |
| SCP-079 facility | cameras, speakers, turrets, doors, elevators, Tesla | `session/scp079.rs`, `main.rs`, Tesla/door/elevator modules | camera network, AP/tier economy, lockdowns, turret control, elevator recall, speaker selection, blackout, reward hooks | some CASSIE/Tesla divergence; access edge cases | camera/turret/door RPCs, ability state, interactable IDs | AP regen, cooldowns, blackout | **PARTIAL**, `CLIENT_QA_REQUIRED` |
| SCP-106 pocket | pocket dimension, exit finder | `scp106.rs`, `session/scp106.rs` | pocket spawn, exit points, exit count config, corrosion | base `0.15` precondition and exact exit visuals | pocket RPCs, player position autosync | exit delay, corrosion | **PARTIAL**, `CLIENT_QA_REQUIRED` |
| SCP-049-2 revive | doctor cure chain | `scp049.rs`, `scp0492.rs` | see roles | — | cure/revive RPC | cure/cooldown | **IMPLEMENTED**, `CLIENT_QA_REQUIRED` |
| Tesla gate | `TeslaGate` SCP-079/106 hooks | Tesla module in `main.rs`/`sl-game` | shock, cooldown, power state, role hooks | CASSIE divergence noted in audit | gate state RPC | proximity trigger, cooldown | **PARTIAL**, `CLIENT_QA_REQUIRED` |
| SCP-559 | SCP-559 effect | `scp559.rs`, `session/scp_throwables.rs` | effect integration | limited gameplay surface | effect autosync | duration | **PARTIAL**, `CLIENT_QA_REQUIRED` |
| SCP-956 | SCP-956 effect | `scp956.rs` | effect integration | visuals client-only | effect autosync | duration | **PARTIAL**, `CLIENT_QA_REQUIRED` |
| SCP-1576 | SCP-1576 effect | `scp1576.rs` | effect integration | visuals client-only | effect autosync | duration | **PARTIAL**, `CLIENT_QA_REQUIRED` |
| SCP-2536 | SCP-2536 effect | `scp2536.rs` | effect integration | visuals client-only | effect autosync | duration | **PARTIAL**, `CLIENT_QA_REQUIRED` |
| Flamingos | flamingo roles/revival | `sl-game` flamingo modules, `session.rs` | spawn, role variants, revival | residual `flamingo_revival` records on disconnect | role autosync | revival delay | **PARTIAL**, `CLIENT_QA_REQUIRED` |

## Network / lifecycle cross-check

| Area | Rust files | Implemented | Missing / partial | Status |
|---|---|---|---|---|
| Player registration / reconnect | `session.rs`, `crates/slrusted/src/main.rs` | `on_player_added` → pending pack/firearm sync; disconnect → re-add → replay | `ServerEvent::Ready` only calls `world.on_ready`; session replay is tied to auth rather than `Ready`, so a clean reconnect can miss SCP/role/firearm replay | **PARTIAL** |
| Ability-state replay | `session.rs:3684-3732`, `session/*.rs` | 079/3114 and some role state replay | most SCP roles have no explicit ability-state replay on late join | **PARTIAL** |
| Dirty bits | `mirror-proto`, `sl-game` autosync | per-object dirty tracking | dirty bits are currently global per tick, not per viewer in every path | **PARTIAL** |
| Subroutine messages | `subroutines.rs` | message parse/route | `SubroutineMessage.target` is not validated against the sender, allowing one player's ability command to target another | **PARTIAL — security** |
| Disconnect cleanup | `session.rs` | player removal and most state cleanup | `scp3114_history`, `scp079_pending_signal_loss`, `flamingo_revival`, `pending_scp3114_ragdoll_removals` can retain records | **PARTIAL** |
| Round restart | `session.rs`, `slrusted/tests/round_lifecycle.rs` | restart path tested | residual state lists must be cleared on restart as well as disconnect | **IMPLEMENTED** with cleanup gap |

## Tests and acceptance limits

- Unit tests for SCP role state machines live in `crates/sl-game/src/scp*.rs` and
  `crates/sl-game/tests/*.rs`; tests requiring extracted data live in
  `crates/*/tests/` and skip when `data/` is absent.
- Wire-level SCP-1344 and generic handshake coverage lives in
  `crates/slrusted/tests/smoke.rs`.
- A successful isolated server smoke test is recorded in
  `docs/night-smoke-report.md`.
- No official Unity client was launched. Every item in this document marked
  `CLIENT_QA_REQUIRED` needs the owner to verify animation, sound, camera, particle
  and prediction behaviour with a stock 14.2.9 client. Green Rust tests are not
  accepted as proof of client compatibility.
