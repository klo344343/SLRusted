//! `Session` integration for `JailbirdItem`: the melee swing hitreg (`MeleeAutoSync.ServerAttack`
//! with the Jailbird sphere), charge movement override, `JailbirdDamageHandler` with `Flashed` +
//! `Concussed`, and the broken-charge `ExplosionType.Jailbird` explosion.

use mirror_proto::{NetworkWriter, pack};
use sl_net::server::RELIABLE;
use sl_net::world::HOST_CONNECTION;
use sl_net::{ConnectionId, MirrorServer, world::World};

use super::{Log, Session};
use crate::damage::{DamageHandler, Kind, Outcome, write_hitmarker};
use crate::effects::Effect as StatusEffect;
use crate::geometry::{Vec3, add, dot, length, scale, sub};
use crate::jailbird::JailbirdEvent;
use crate::melee::{
    MAX_DOT_PRODUCT, OWNER_BACKTRACK_SECONDS, TARGET_BACKTRACK_SECONDS, camera_forward,
};
use crate::players::Players;
use crate::roles::is_enemy;

/// The result of one `JailbirdServerAttack` hitreg pass.
struct SwingOutcome {
    hit_player: bool,
    /// Damage dealt by ordinary melee swings (charge damage does not count towards wear).
    melee_dealt: f32,
}

impl Session {
    pub(crate) fn update_jailbird(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        dt: f32,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        let Some(inv) = &mut self.inventories else {
            return logs;
        };
        let serials: Vec<u16> = inv.jailbirds.instances.keys().copied().collect();
        let mut events = Vec::new();
        for serial in serials {
            let (effects, bird_events) = inv.jailbirds.update(serial, dt, now);
            let owner = inv.owner_of(serial).unwrap_or(HOST_CONNECTION);
            inv.push_effects(owner, serial, crate::inventory::item::JAILBIRD, effects);
            for event in bird_events {
                events.push((owner, event));
            }
        }
        for (owner, event) in events {
            match event {
                JailbirdEvent::Attack { serial, charge } => {
                    logs.extend(
                        self.jailbird_attack(owner, serial, charge, players, world, server, now),
                    );
                }
                JailbirdEvent::Explode { serial } => {
                    logs.extend(self.jailbird_explode(owner, serial, players, world, server, now));
                }
                JailbirdEvent::Remove { serial } => {
                    if let Some(inv) = &mut self.inventories {
                        inv.consume(owner, serial, players, world, server, now);
                    }
                }
            }
        }
        logs
    }

    /// `JailbirdServerAttack`: the melee hitreg, the AttackPerformed RPC, wear recheck and
    /// the broken-charge explosion.
    #[allow(clippy::too_many_arguments)]
    fn jailbird_attack(
        &mut self,
        owner: ConnectionId,
        serial: u16,
        charge: bool,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        let outcome = self.jailbird_swing(owner, serial, charge, players, world, server, now);
        let Some(inv) = &mut self.inventories else {
            return logs;
        };
        let mut effects = Vec::new();
        let follow = inv.jailbirds.finish_attack(
            serial,
            charge,
            outcome.melee_dealt,
            outcome.hit_player,
            &mut effects,
        );
        inv.push_effects(owner, serial, crate::inventory::item::JAILBIRD, effects);
        if outcome.hit_player {
            // `Hitmarker.SendHitmarkerDirectly(owner, 1f)`.
            let mut w = NetworkWriter::new();
            write_hitmarker(&mut w, 1.0);
            server.send_packed(
                owner,
                &pack(self.network.hitmarker_id, w.as_bytes()),
                RELIABLE,
                now,
            );
            logs.push(format!(
                "connection {owner} jailbirded{} (serial {serial})",
                if charge { " with a charge" } else { "" }
            ));
        }
        for event in follow {
            if let JailbirdEvent::Explode { serial } = event {
                logs.extend(self.jailbird_explode(owner, serial, players, world, server, now));
            }
        }
        logs
    }

    /// `MeleeAutoSync.ServerAttack` + `DetectDestructibles` with the Jailbird sphere
    /// (`_hitregOffset`, `_hitregRadius`) and `JailbirdItem.ApplyDamage`.
    #[allow(clippy::too_many_arguments)]
    fn jailbird_swing(
        &mut self,
        owner: ConnectionId,
        serial: u16,
        charge: bool,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> SwingOutcome {
        let mut result = SwingOutcome {
            hit_player: false,
            melee_dealt: 0.0,
        };
        let Some(state) = self.roles.get(&owner).copied().filter(|r| r.is_alive()) else {
            return result;
        };
        let Some(attacker) = self.attacker(owner, players) else {
            return result;
        };
        let Some(tmpl) = self
            .inventories
            .as_ref()
            .and_then(|inv| inv.jailbirds.template.clone())
        else {
            return result;
        };
        // The claimed attack (owner position + camera rotation + target claims), if any.
        let packet = self
            .inventories
            .as_ref()
            .and_then(|inv| inv.jailbirds.get(serial))
            .and_then(|i| i.pending_attack.clone());
        let claimed_pos = packet
            .as_ref()
            .map(|p| self.waypoints.world(&p.owner_position));
        let position = match claimed_pos {
            Some(claim) => self
                .recent_bounds(owner, state.position, OWNER_BACKTRACK_SECONDS, now)
                .closest_point(claim),
            None => state.position,
        };
        let camera_height = self.camera_height(owner, state.role);
        let camera = add(position, [0.0, camera_height, 0.0]);
        let forward = match packet.as_ref() {
            Some(p) => camera_forward(p.claimed_rotation),
            None => self.camera(owner, &state).forward(),
        };
        // `DetectDestructibles`: the sphere at camera + forward * offset.
        let center = add(camera, scale(forward, tmpl.hitreg_offset));
        let radius = tmpl.hitreg_radius;
        let linecast_mask = self.physics.as_ref().map(|p| {
            p.layers()
                .mask(&["Default", "InvisibleCollider", "Fence", "Door", "Glass"])
        });
        let breakable_mask = self.physics.as_ref().map(|p| {
            p.layers()
                .mask(&["Default", "InvisibleCollider", "Fence", "Door"])
        });
        let ff_on = self.config.friendly_fire;
        // Candidates: players whose capsule overlaps the sphere, in front, with line of sight.
        let mut candidates: Vec<(ConnectionId, Vec3)> = Vec::new();
        for &conn in &self.order {
            if conn == HOST_CONNECTION || conn == owner {
                continue;
            }
            let Some(r) = self.roles.get(&conn).filter(|r| r.is_alive()) else {
                continue;
            };
            let stats = self.spawnpoints.stats(r.role as i32);
            let (pradius, height) = stats.map_or((0.36, 1.8), |s| (s.radius, s.height));
            // Backtrack the claimed target position into its recent bounds.
            let mut target_center = r.position;
            if let Some(p) = &packet {
                let pid = players.get(conn).map(|h| h.player_id);
                if let Some((_, rel)) = p.targets.iter().find(|(id, _)| Some(*id) == pid) {
                    let claim = self.waypoints.world(rel);
                    target_center = self
                        .recent_bounds(conn, r.position, TARGET_BACKTRACK_SECONDS, now)
                        .closest_point(claim);
                }
            }
            // Sphere vs capsule: clamp the sphere centre to the capsule segment, then test.
            let half_segment = (height / 2.0 - pradius).max(0.0);
            let dy = (center[1] - target_center[1]).clamp(-half_segment, half_segment);
            let closest = [target_center[0], target_center[1] + dy, target_center[2]];
            if length(sub(center, closest)) > radius + pradius {
                continue;
            }
            // `MaxDotProduct`: the target must be in front of the camera.
            let delta = sub(target_center, camera);
            let dist = length(delta);
            if dist > 1e-5 && dot(scale(delta, 1.0 / dist), forward) <= MAX_DOT_PRODUCT {
                continue;
            }
            // `HitboxIdentity.IsDamageable`: enemies only unless friendly fire is on.
            if !ff_on && !is_enemy(self.team_of(owner), self.team_of(conn)) {
                continue;
            }
            // Line of sight to the centre of mass and to the position.
            if let (Some(p), Some(mask)) = (&self.physics, linecast_mask)
                && (p.linecast(camera, target_center, mask) || p.linecast(camera, r.position, mask))
            {
                continue;
            }
            candidates.push((conn, target_center));
        }
        // `GetPrimaryTarget` picks the most-centred candidate, but `JailbirdItem.ApplyDamage`
        // does not branch on it: every detected target takes the same damage.
        for (conn, target_center) in candidates {
            let damage = if charge {
                tmpl.charge_damage
            } else {
                tmpl.melee_damage
            };
            let handler = DamageHandler {
                attacker: Some(attacker.clone()),
                damage,
                kind: Kind::Jailbird {
                    move_direction: sub(target_center, camera),
                },
            };
            let (outcome, applied) =
                self.deal_damage(conn, handler, Some(owner), players, world, server, now);
            if outcome == Outcome::Nothing {
                continue;
            }
            result.hit_player = true;
            if charge {
                // `ApplyDamage`: a charge hit flashes and concusses (addDuration).
                // `JailbirdItem.ApplyDamage`: both effects use addDuration: true.
                self.effects.extend_state(
                    conn,
                    StatusEffect::Flashed,
                    1,
                    tmpl.flashed_duration,
                    self.simulation_now,
                    players,
                    world,
                );
                self.effects.extend_state(
                    conn,
                    StatusEffect::Concussed,
                    1,
                    tmpl.concussion_duration,
                    self.simulation_now,
                    players,
                    world,
                );
            } else {
                result.melee_dealt += applied;
            }
        }
        // `BreakableWindow` detections in the sphere take the melee damage too.
        let attacker_is_scp = crate::roles::is_scp(state.role);
        let windows: Vec<(u32, Vec3)> = self
            .windows
            .windows
            .values()
            .filter(|w| !w.broken && length(sub(w.position, center)) <= radius)
            .map(|w| (w.net_id, w.position))
            .collect();
        for (net_id, position) in windows {
            let delta = sub(position, camera);
            let dist = length(delta);
            if dist > 1e-5 && dot(scale(delta, 1.0 / dist), forward) <= MAX_DOT_PRODUCT {
                continue;
            }
            if let (Some(p), Some(mask)) = (&self.physics, breakable_mask)
                && p.linecast(camera, position, mask)
            {
                continue;
            }
            let damage = if charge {
                tmpl.charge_damage
            } else {
                tmpl.melee_damage
            };
            if self.windows.apply_damage(
                net_id,
                damage,
                attacker_is_scp,
                &self.schema,
                world,
                self.physics.as_mut(),
            ) {
                result.hit_player = true;
            }
        }
        result
    }

    /// `ExplosionUtils.ServerExplode(owner, ExplosionType.Jailbird)`: the HE settings at the
    /// owner's position with the owner as the attacker.
    #[allow(clippy::too_many_arguments)]
    fn jailbird_explode(
        &mut self,
        owner: ConnectionId,
        serial: u16,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        let Some(position) = self.roles.get(&owner).map(|r| r.position) else {
            return logs;
        };
        let Some(attacker) = self.attacker(owner, players) else {
            return logs;
        };
        self.explode_consumable(
            position,
            crate::damage::explosion_type::JAILBIRD,
            owner,
            &attacker,
            players,
            world,
            server,
            now,
        );
        logs.push(format!(
            "connection {owner} broke the Jailbird (serial {serial})"
        ));
        logs
    }

    /// Whether the held Jailbird overrides movement input (the charge lock).
    pub(crate) fn jailbird_movement_override(&self, conn: ConnectionId) -> bool {
        let Some(inv) = &self.inventories else {
            return false;
        };
        let Some((serial, item)) = inv.current(conn) else {
            return false;
        };
        item == crate::inventory::item::JAILBIRD && inv.jailbirds.movement_override(serial)
    }
}
