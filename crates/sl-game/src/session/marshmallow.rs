//! `Session` integration for `MarshmallowItem`: the backtracked `ServerAttack` sphere, the
//! `MarshmallowDamageHandler` hit, the public swing/hit RPCs and the owner's direct hitmarker.

use mirror_proto::{NetworkWriter, pack};
use sl_net::server::RELIABLE;
use sl_net::world::HOST_CONNECTION;
use sl_net::{ConnectionId, MirrorServer, world::World};

use super::{Log, Session};
use crate::damage::{DamageHandler, Kind, Outcome, write_hitmarker};
use crate::effects::Effect as StatusEffect;
use crate::firearms::{Effect as ItemEffect, To};
use crate::geometry::{Vec3, add, length, scale, sub};
use crate::inventory::item;
use crate::marshmallow::{
    CACKLE_EFFECT_DURATION, CACKLE_RADIUS, EVIL_AHP_ON_KILL, holster_rpc_payload,
};
use crate::melee::{OWNER_BACKTRACK_SECONDS, TARGET_BACKTRACK_SECONDS, camera_forward};
use crate::players::Players;
use crate::roles::{is_enemy, is_fpc};

impl Session {
    /// Resolve every swing queued by `MarshmallowItem.ServerProcessCmd` this frame.
    pub(crate) fn update_marshmallow(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        dt: f32,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        let dt = dt.max(0.0);
        // `Inventory.UpdateObserverItems` calls `AlwaysUpdate()` on every owned item, so every
        // held evil marshmallow heals its owner by 3 HP/s, not just the equipped one.
        let healing: Vec<(ConnectionId, f32)> = self
            .inventories
            .as_ref()
            .map(|inv| {
                self.order
                    .iter()
                    .copied()
                    .map(|conn| {
                        let rate: f32 = inv
                            .marshmallow_serials(conn)
                            .iter()
                            .filter_map(|serial| inv.marshmallows.heal_rate(*serial))
                            .sum();
                        (conn, rate * dt)
                    })
                    .filter(|(_, heal)| *heal > 0.0)
                    .collect()
            })
            .unwrap_or_default();
        for (owner, heal) in healing {
            let healed = {
                let Some(health) = self.health.get_mut(&owner) else {
                    continue;
                };
                let prior = health.health;
                health.health = (health.health + heal.abs()).min(health.max_health);
                health.health - prior
            };
            if healed > 0.0 {
                self.send_health(owner, players, server, now);
            }
        }
        // `MarshmallowItem.OnAdded` and `AlwaysUpdate` call `ServerSelectItem(ItemSerial)` on the
        // server. `AlwaysUpdate` runs for every held marshmallow, so each one reselects itself;
        // `ServerSelectItem` is a no-op when it is already the current item.
        let mut selections = self
            .inventories
            .as_mut()
            .map_or_else(Vec::new, |inv| inv.take_auto_selects());
        if let Some(inv) = &self.inventories {
            selections.extend(self.order.iter().copied().flat_map(|conn| {
                inv.marshmallow_serials(conn)
                    .into_iter()
                    .map(move |serial| (conn, serial))
            }));
        }
        for (conn, serial) in selections {
            let Some(inv) = &mut self.inventories else {
                break;
            };
            inv.select_serial(conn, serial, players, world);
        }

        let mut pending = Vec::new();
        if let Some(inv) = &mut self.inventories {
            for serial in inv.marshmallows.take_attacks() {
                let owner = inv.owner_of(serial).unwrap_or(HOST_CONNECTION);
                let attack = inv
                    .marshmallows
                    .get_mut(serial)
                    .and_then(|instance| instance.pending_attack.take());
                if let Some(attack) = attack {
                    pending.push((owner, serial, attack));
                }
            }
        }
        for (owner, serial, attack) in pending {
            logs.extend(
                self.marshmallow_attack(owner, serial, &attack, players, world, server, now),
            );
        }
        let cackles = self
            .inventories
            .as_mut()
            .map_or_else(Vec::new, |inv| inv.marshmallows.take_cackles());
        for serial in cackles {
            logs.extend(self.marshmallow_cackle(serial, players, world, now));
        }
        // `MarshmallowItem.ServerRequestHolster`: `ServerSendPublicRpc` with `RpcType.Holster`
        // and no arguments. The client plays the 1.1 s turn-back animation; the server does not
        // invent a removal delay.
        let holsters = self
            .inventories
            .as_mut()
            .map_or_else(Vec::new, |inv| inv.marshmallows.take_holsters());
        for serial in holsters {
            let Some(inv) = &mut self.inventories else {
                break;
            };
            let Some(owner) = inv.owner_of(serial) else {
                continue;
            };
            inv.push_effects(
                owner,
                serial,
                item::MARSHMALLOW,
                vec![ItemEffect::SerialRpc {
                    serial,
                    item_type: item::MARSHMALLOW,
                    to: To::All,
                    payload: holster_rpc_payload(),
                }],
            );
        }
        logs
    }

    /// `MarshmallowItem.ServerProcessCackle`: the cooldown doubles are public, then every
    /// nearby first-person player holding a non-evil marshmallow (or no marshmallow) gets
    /// `TraumatizedByEvil` for five seconds. A missing holiday effect component is a no-op.
    fn marshmallow_cackle(
        &mut self,
        serial: u16,
        players: &Players,
        world: &mut World,
        now: f64,
    ) -> Vec<Log> {
        let Some(inv) = &mut self.inventories else {
            return Vec::new();
        };
        let Some(owner) = inv.owner_of(serial) else {
            return Vec::new();
        };
        let Some((next_use, initial_time)) =
            inv.marshmallows.get(serial).map(|i| i.cackle_cooldown())
        else {
            return Vec::new();
        };
        let payload = crate::marshmallow::cackle_rpc_payload(next_use, initial_time);
        inv.push_effects(
            owner,
            serial,
            item::MARSHMALLOW,
            vec![ItemEffect::SerialRpc {
                serial,
                item_type: item::MARSHMALLOW,
                to: To::All,
                payload,
            }],
        );
        let Some(owner_role) = self.roles.get(&owner).copied().filter(|r| is_fpc(r.role)) else {
            return Vec::new();
        };
        let effect_present = players
            .factory
            .effect_index(StatusEffect::TraumatizedByEvil.script())
            .is_some();
        let mut victims = Vec::new();
        for &conn in &self.order {
            if conn == owner || conn == sl_net::world::HOST_CONNECTION {
                continue;
            }
            let Some(r) = self
                .roles
                .get(&conn)
                .copied()
                .filter(|r| is_fpc(r.role) && r.is_alive())
            else {
                continue;
            };
            if length(sub(r.position, owner_role.position)) > CACKLE_RADIUS {
                continue;
            }
            let holds_evil = inv.current(conn).is_some_and(|(held, item_type)| {
                item_type == item::MARSHMALLOW
                    && inv
                        .marshmallows
                        .get(held)
                        .is_some_and(|instance| instance.evil)
            });
            if holds_evil {
                continue;
            }
            victims.push(conn);
        }
        if effect_present {
            for conn in victims {
                self.effects.enable(
                    conn,
                    StatusEffect::TraumatizedByEvil,
                    CACKLE_EFFECT_DURATION,
                    now,
                    players,
                    world,
                );
            }
        }
        vec![format!("connection {owner} cackled (serial {serial})")]
    }

    /// `MarshmallowItem.ServerAttack`: damage the first valid destructible, then send the hit
    /// RPC, the owner's hitmarker and the conditional swing RPC in that order.
    #[allow(clippy::too_many_arguments)]
    fn marshmallow_attack(
        &mut self,
        owner: ConnectionId,
        serial: u16,
        attack: &crate::marshmallow::Attack,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        let hit = self.marshmallow_swing(owner, serial, attack, players, world, server, now);
        let mut effects = Vec::new();
        if hit {
            effects.push(crate::firearms::Effect::SerialRpc {
                serial,
                item_type: item::MARSHMALLOW,
                to: crate::firearms::To::All,
                payload: vec![crate::marshmallow::msg::HIT],
            });
        }
        // `ServerSendConditionalRpc(hub => hub != owner)`: the swing is sent even on a miss.
        effects.push(crate::firearms::Effect::SerialRpc {
            serial,
            item_type: item::MARSHMALLOW,
            to: crate::firearms::To::AllButOwner,
            payload: vec![crate::marshmallow::msg::ATTACK_START],
        });
        if let Some(inv) = &mut self.inventories {
            inv.push_effects(owner, serial, item::MARSHMALLOW, effects);
        }
        if hit {
            // `Hitmarker.SendHitmarkerDirectly(base.Owner, 1f)`.
            let mut w = NetworkWriter::new();
            write_hitmarker(&mut w, 1.0);
            server.send_packed(
                owner,
                &pack(self.network.hitmarker_id, w.as_bytes()),
                RELIABLE,
                now,
            );
            logs.push(format!(
                "connection {owner} hit with the marshmallow (serial {serial})"
            ));
        }
        logs
    }

    /// `ScpAttackAbilityBase.DetectDestructibles` at `camera + forward * offset` with the
    /// `Hitbox`/`Glass` mask and `PlayerRolesUtils.AttackMask` line of sight. The closest valid
    /// player consumes the swing, then destructible glass in the same sphere is tried.
    #[allow(clippy::too_many_arguments)]
    fn marshmallow_swing(
        &mut self,
        owner: ConnectionId,
        serial: u16,
        attack: &crate::marshmallow::Attack,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let Some(state) = self.roles.get(&owner).copied().filter(|r| r.is_alive()) else {
            return false;
        };
        let Some(attacker) = self.attacker(owner, players) else {
            return false;
        };
        let (template, evil) = match self.inventories.as_ref() {
            Some(inv) => match (inv.marshmallows.template, inv.marshmallows.get(serial)) {
                (Some(template), Some(instance)) => (template, instance.evil),
                _ => return false,
            },
            None => return false,
        };
        // `FpcBacktracker(base.Owner, relativePosition, claimedRot)`: the claim is clamped to
        // positions the server has actually seen in the last 0.1 s.
        let position = if attack.owner_position.waypoint != 0
            && self.waypoints.has(attack.owner_position.waypoint)
        {
            let claim = self.waypoints.world(&attack.owner_position);
            self.recent_bounds(owner, state.position, OWNER_BACKTRACK_SECONDS, now)
                .closest_point(claim)
        } else {
            state.position
        };
        let camera = add(position, [0.0, self.camera_height(owner, state.role), 0.0]);
        let forward = camera_forward(attack.claimed_rotation);
        let center = add(camera, scale(forward, template.detection_offset));
        let los_mask = self
            .physics
            .as_ref()
            .map(|p| p.layers().mask(&["Default", "Door", "Glass"]));
        // `reader.TryReadReferenceHub(out syncTarget)`: an unresolvable id is treated as no
        // target at all. `ServerAttack` only damages the claimed hub's hitbox; without one the
        // swing can still break glass, but no player is hit.
        let sync_target = attack.sync_target.and_then(|(id, _)| {
            self.order
                .iter()
                .copied()
                .find(|&conn| players.get(conn).is_some_and(|hub| hub.player_id == id))
        });
        let mut candidates: Vec<(f32, ConnectionId)> = Vec::new();
        for &conn in &self.order {
            if Some(conn) != sync_target || conn == HOST_CONNECTION || conn == owner {
                continue;
            }
            let Some(r) = self.roles.get(&conn).filter(|r| r.is_alive()) else {
                continue;
            };
            let stats = self.spawnpoints.stats(r.role as i32);
            let (pradius, height) = stats.map_or((0.36, 1.8), |s| (s.radius, s.height));
            let mut target_center = r.position;
            if let Some((_, rel)) = &attack.sync_target
                && self.waypoints.has(rel.waypoint)
            {
                let claim = self.waypoints.world(rel);
                target_center = self
                    .recent_bounds(conn, r.position, TARGET_BACKTRACK_SECONDS, now)
                    .closest_point(claim);
            }
            // Sphere (Hitbox colliders) vs the target's capsule.
            let half_segment = (height / 2.0 - pradius).max(0.0);
            let dy = (center[1] - target_center[1]).clamp(-half_segment, half_segment);
            let closest = [target_center[0], target_center[1] + dy, target_center[2]];
            let distance = length(sub(center, closest));
            if distance > template.detection_radius + pradius {
                continue;
            }
            // `!EvilMode && !MarshmallowEffect.IsEnabled && !HitboxIdentity.IsDamageable`.
            let disguised =
                self.effects
                    .active(conn, StatusEffect::MarshmallowEffect, self.simulation_now);
            if !evil
                && !disguised
                && !self.config.friendly_fire
                && !is_enemy(self.team_of(owner), self.team_of(conn))
            {
                continue;
            }
            if let (Some(p), Some(mask)) = (&self.physics, los_mask)
                && p.linecast(camera, target_center, mask)
            {
                continue;
            }
            candidates.push((distance, conn));
        }
        // `Glass` is in the detection mask: breakable windows in the same sphere are also
        // `IDestructible`s and take the swing's damage.
        let windows: Vec<(u32, Vec3)> = self
            .windows
            .windows
            .values()
            .filter(|w| !w.broken && length(sub(w.position, center)) <= template.detection_radius)
            .map(|w| (w.net_id, w.position))
            .collect();
        candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        let handler = DamageHandler {
            attacker: Some(attacker),
            damage: template.attack_damage,
            kind: Kind::Marshmallow,
        };
        for (_, conn) in candidates {
            let (outcome, _) = self.deal_damage(
                conn,
                handler.clone(),
                Some(owner),
                players,
                world,
                server,
                now,
            );
            if outcome != Outcome::Nothing {
                // `MarshmallowItem.ServerAttack`: SugarCrave.OnKill runs for every kill.
                self.on_sugar_crave_kill(owner);
                // The evil AHP process then grows directly by `EvilAHPOnKill`, unclamped.
                if outcome == Outcome::Death && evil {
                    let owner = self
                        .inventories
                        .as_ref()
                        .and_then(|inv| inv.owner_of(serial));
                    if let Some(owner) = owner
                        && let Some(health) = self.health.get_mut(&owner)
                    {
                        // SCP-021-J leaves exactly one process at index 0 (450/450, efficacy 1,
                        // not decaying) and `ReleaseEvil` binds that process to the item.
                        let before = health.ahp.synced();
                        health.ahp.add_direct(0, EVIL_AHP_ON_KILL);
                        let changed = health.ahp.synced() != before;
                        if changed {
                            self.send_health(owner, players, server, now);
                        }
                    }
                }
                return true;
            }
        }
        let attacker_is_scp = crate::roles::is_scp(state.role);
        for (net_id, _) in windows {
            if self.windows.apply_damage(
                net_id,
                handler.damage,
                attacker_is_scp,
                &self.schema,
                world,
                self.physics.as_mut(),
            ) {
                return true;
            }
        }
        false
    }
}
