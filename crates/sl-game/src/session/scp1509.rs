//! `Session` integration for `Scp1509Item`: the melee swing hitreg (`MeleeAutoSync.ServerAttack`,
//! primary target full damage / authored secondary damage), `ServerProcessKill` spectator resurrection with the
//! respawn criteria, the `Scp1509Resurrected` effect (75 HP / 25 AHP) and `ResurrectStatuses` sync.

use mirror_proto::{NetworkWriter, pack};
use sl_net::server::RELIABLE;
use sl_net::world::HOST_CONNECTION;
use sl_net::{ConnectionId, MirrorServer, world::World};

use super::{Log, Session};
use crate::damage::{DamageHandler, Kind, write_hitmarker};
use crate::effects::Effect as StatusEffect;
use crate::geometry::{Vec3, add, dot, length, scale, sub};
use crate::melee::{
    MAX_DOT_PRODUCT, OWNER_BACKTRACK_SECONDS, TARGET_BACKTRACK_SECONDS, camera_forward,
    select_primary_target,
};
use crate::players::Players;
use crate::roles::{role, team};
use crate::scp1509::{self, Scp1509Event, msg};

fn scp1509_trace() -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| std::env::var("SLRUSTED_SCP1509_TRACE").as_deref() == Ok("1"))
}

// PB2 MeleeAutoSync defaults, with no Scp1509Item override.
// Keep shared Jailbird constants unchanged.
const SCP1509_HITREG_RADIUS: f32 = 1.1;
const SCP1509_HITREG_OFFSET: f32 = 0.8;

/// The result of one `Scp1509ServerAttack` hitreg pass.
struct SwingOutcome {
    /// Stock MeleeAutoSync.HitPlayer denotes any accepted destructible hit,
    /// including BreakableGlass; the enum name is historical.
    hit_player: bool,
    hit_wall: bool,
    play_audio: bool,
    direct_hitmarkers: usize,
}

impl Session {
    pub(crate) fn update_scp1509(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        _dt: f32,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        let Some(inv) = &mut self.inventories else {
            return logs;
        };
        let serials: Vec<u16> = inv.scp1509s.instances.keys().copied().collect();
        let mut events = Vec::new();
        for serial in serials {
            for event in inv.scp1509s.update(serial) {
                let owner = inv.owner_of(serial).unwrap_or(HOST_CONNECTION);
                events.push((owner, event));
            }
        }
        for (owner, event) in events {
            let Scp1509Event::Attack { serial } = event;
            logs.extend(self.scp1509_attack(owner, serial, players, world, server, now));
        }
        // `AlwaysUpdate`: CanResurrect follows the cooldown and eligible spectators.
        self.update_scp1509_resurrect_status(players, now);
        logs
    }

    /// `Scp1509Item.CanResurrect` per serial: cooldown elapsed and an eligible spectator exists.
    fn update_scp1509_resurrect_status(&mut self, players: &Players, now: f64) {
        let Some(inv) = &self.inventories else {
            return;
        };
        let eligible = self.order.iter().any(|&c| {
            c != HOST_CONNECTION
                && self
                    .roles
                    .get(&c)
                    .is_some_and(|r| r.role == role::SPECTATOR)
                && inv.scp1509s.is_eligible(c)
        });
        let serials: Vec<u16> = inv.scp1509s.instances.keys().copied().collect();
        let mut updates = Vec::new();
        for serial in serials {
            let Some(inst) = inv.scp1509s.get(serial) else {
                continue;
            };
            let can = inst.next_resurrect_time < now && eligible;
            if inst.can_resurrect != can {
                updates.push((serial, can));
            }
        }
        let Some(inv) = &mut self.inventories else {
            return;
        };
        for (serial, can) in updates {
            let owner = inv.owner_of(serial).unwrap_or(HOST_CONNECTION);
            let mut effects = Vec::new();
            inv.scp1509s.set_can_resurrect(serial, can, &mut effects);
            inv.push_effects(owner, serial, crate::inventory::item::SCP1509, effects);
        }
        let _ = players;
    }

    /// `Scp1509ServerAttack`: the melee hitreg, the HitFlesh/HitWall/HitMissed RPC and hitmarker.
    #[allow(clippy::too_many_arguments)]
    fn scp1509_attack(
        &mut self,
        owner: ConnectionId,
        serial: u16,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        let outcome = self.scp1509_swing(owner, serial, players, world, server, now);
        let Some(inv) = &mut self.inventories else {
            return logs;
        };
        let mut effects = Vec::new();
        inv.scp1509s.finish_attack_with_feedback(
            serial,
            outcome.hit_player,
            outcome.hit_wall,
            outcome.play_audio,
            &mut effects,
        );
        inv.push_effects(owner, serial, crate::inventory::item::SCP1509, effects);
        if scp1509_trace() {
            // One line per completed swing: the flesh RPC and the direct hitmarker are distinct.
            eprintln!(
                "scp1509 trace now={now:.6} owner={owner} serial={serial} result={} flesh_audio={} direct_hitmarkers={}",
                if outcome.hit_player {
                    "flesh"
                } else if outcome.hit_wall {
                    "wall"
                } else {
                    "miss"
                },
                outcome.play_audio,
                outcome.direct_hitmarkers,
            );
        }
        if outcome.hit_player {
            logs.push(format!(
                "connection {owner} struck with SCP-1509 (serial {serial})"
            ));
        }
        logs
    }

    /// `MeleeAutoSync.ServerAttack` + `Scp1509Item.ApplyDamage`: the primary target takes full
    /// `MeleeDamage`, every other detected destructible its authored secondary damage.
    #[allow(clippy::too_many_arguments)]
    fn scp1509_swing(
        &mut self,
        owner: ConnectionId,
        serial: u16,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> SwingOutcome {
        let mut result = SwingOutcome {
            hit_player: false,
            hit_wall: false,
            play_audio: false,
            direct_hitmarkers: 0,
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
            .and_then(|inv| inv.scp1509s.template.clone())
        else {
            return result;
        };
        let packet = self
            .inventories
            .as_ref()
            .and_then(|inv| inv.scp1509s.get(serial))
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
        let center = add(camera, scale(forward, SCP1509_HITREG_OFFSET));
        let linecast_mask = self.physics.as_ref().map(|p| {
            p.layers()
                .mask(&["Default", "InvisibleCollider", "Fence", "Door", "Glass"])
        });
        let ff_on = self.config.friendly_fire;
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
            let half_segment = (height / 2.0 - pradius).max(0.0);
            let dy = (center[1] - target_center[1]).clamp(-half_segment, half_segment);
            let closest = [target_center[0], target_center[1] + dy, target_center[2]];
            if length(sub(center, closest)) > SCP1509_HITREG_RADIUS + pradius {
                continue;
            }
            let delta = sub(target_center, camera);
            let dist = length(delta);
            if dist > 1e-5 && dot(scale(delta, 1.0 / dist), forward) <= MAX_DOT_PRODUCT {
                continue;
            }
            if !ff_on && !crate::roles::is_enemy(self.team_of(owner), self.team_of(conn)) {
                continue;
            }
            if let (Some(p), Some(mask)) = (&self.physics, linecast_mask)
                && (p.linecast(camera, target_center, mask) || p.linecast(camera, r.position, mask))
            {
                continue;
            }
            candidates.push((conn, target_center));
        }
        // PB2 MeleeAutoSync.DetectDestructibles includes the Glass layer,
        // deduplicates NetworkId and ignores Glass in the dedicated LOS
        // mask for a breakable target. Collect before damage changes physics.
        let mut glass = Vec::new();
        if let Some(p) = &self.physics {
            let los = p
                .layers()
                .mask(&["Default", "InvisibleCollider", "Fence", "Door"]);
            let overlaps =
                p.overlap_sphere(center, SCP1509_HITREG_RADIUS, p.layers().mask(&["Glass"]));
            for overlap in overlaps {
                let Some(window) = self
                    .windows
                    .windows
                    .get(&overlap.group)
                    .filter(|window| !window.broken)
                else {
                    continue;
                };
                let delta = sub(window.position, camera);
                let dist = length(delta);
                if dist <= f32::EPSILON
                    || dot(scale(delta, 1.0 / dist), forward) <= MAX_DOT_PRODUCT
                    || p.linecast(camera, window.position, los)
                {
                    continue;
                }
                if !glass.contains(&overlap.group) {
                    glass.push(overlap.group);
                }
            }
        }
        let primary = select_primary_target(camera, forward, &candidates);
        for (conn, target_center) in candidates {
            let is_primary = Some(conn) == primary;
            let damage = if is_primary {
                tmpl.melee_damage
            } else {
                tmpl.secondary_target_damage
            };
            let handler = DamageHandler {
                attacker: Some(attacker.clone()),
                damage,
                kind: Kind::Scp1509 {
                    move_direction: sub(target_center, camera),
                },
            };
            let (_, _applied, landed) = self.deal_damage_with_acceptance(
                conn,
                handler,
                Some(owner),
                players,
                world,
                server,
                now,
            );
            // Stock ApplyDamage checks hitmarker permissions after damage,
            // when the victim's current role (and stolen identity) is known.
            // The final flesh RPC uses the last ApplyDamage audio flag, while
            // each permitted hit gets its own direct marker.
            result.hit_player |= landed;
            result.play_audio = landed
                && !self.scp3114_prevents_hitmarker(
                    conn,
                    self.roles.get(&owner).map_or(role::NONE, |r| r.role),
                );
            if result.play_audio {
                self.scp1509_hitmarker(owner, &mut result, server, now);
            }
        }
        // A non-hub destructible is never the primary target. A successful
        // window hit gets the normal marker and the same stock final Flesh
        // result; preserve the usual window HP, permissions and collider state.
        let attacker_is_scp = self.team_of(owner) == i32::from(team::SCPS);
        for group in glass {
            let landed = self.windows.apply_damage_by(
                group,
                tmpl.secondary_target_damage,
                attacker_is_scp,
                Some(owner),
                &self.schema,
                world,
                self.physics.as_mut(),
            );
            result.hit_player |= landed;
            result.play_audio = landed;
            if landed {
                self.scp1509_hitmarker(owner, &mut result, server, now);
            }
        }
        // `HitResult.HitWall`: a Default/Glass raycast within the hitreg radius.
        if !result.hit_player
            && let Some(p) = &self.physics
        {
            let mask = p.layers().mask(&["Default", "Glass"]);
            if p.raycast(camera, forward, SCP1509_HITREG_RADIUS, mask)
                .is_some()
            {
                result.hit_wall = true;
            }
        }
        result
    }

    fn scp1509_hitmarker(
        &self,
        owner: ConnectionId,
        result: &mut SwingOutcome,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let mut w = NetworkWriter::new();
        write_hitmarker(&mut w, 1.0);
        server.send_packed(
            owner,
            &pack(self.network.hitmarker_id, w.as_bytes()),
            RELIABLE,
            now,
        );
        result.direct_hitmarkers += 1;
    }

    /// `ServerProcessKill`: resurrect an eligible spectator as the victim's faction role.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_scp1509_kill(
        &mut self,
        victim: ConnectionId,
        killer: Option<ConnectionId>,
        handler: &DamageHandler,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        // Only a SCP-1509 kill resurrects (`Scp1509DamageHandler`).
        if !matches!(handler.kind, Kind::Scp1509 { .. }) {
            return;
        }
        let Some(killer) = killer else {
            return;
        };
        let Some(inv) = &self.inventories else {
            return;
        };
        let Some((serial, item)) = inv.current(killer) else {
            return;
        };
        if item != crate::inventory::item::SCP1509 {
            return;
        }
        let Some(killer_role) = self.roles.get(&killer).map(|r| r.role) else {
            return;
        };
        let Some(victim_state) = self.roles.get(&victim).copied() else {
            return;
        };
        let victim_role = victim_state.role;
        let victim_team = self
            .spawnpoints
            .team(victim_role as i32)
            .unwrap_or(team::DEAD as i32) as u8;
        // The round counts for the ClassD/Scientist criteria.
        let (start_class_ds, start_scientists, escaped_class_ds, escaped_scientists) = self
            .summary
            .as_ref()
            .map(|s| {
                (
                    s.end.starting.class_ds(),
                    s.end.starting.scientists(),
                    s.end.escaped_class_ds,
                    s.end.escaped_scientists,
                )
            })
            .unwrap_or((0, 0, 0, 0));
        let living_class_ds = self.count_role(role::CLASS_D);
        let living_scientists = self.count_role(role::SCIENTIST);
        let respawn_role = scp1509::respawn_role_with_counts(
            killer_role,
            victim_role,
            victim_team,
            start_class_ds,
            start_scientists,
            escaped_class_ds,
            escaped_scientists,
            living_class_ds,
            living_scientists,
        );
        let mut effects = Vec::new();
        // The KilledPlayer RPC and cooldown bookkeeping (the criteria already resolved the role).
        let Some(inv) = &mut self.inventories else {
            return;
        };
        let cooldown_ok = inv
            .scp1509s
            .get(serial)
            .is_some_and(|i| i.next_resurrect_time <= now);
        inv.scp1509s.mark_ineligible(victim);
        effects.push(scp1509::Scp1509s::kill_rpc(serial));
        if respawn_role == role::NONE || !cooldown_ok {
            inv.push_effects(killer, serial, crate::inventory::item::SCP1509, effects);
            return;
        }
        // Flamingo victims respawn as the killer's faction flamingo.
        let respawn_role = if victim_team == team::FLAMINGOS || victim_role == role::ZOMBIE_FLAMINGO
        {
            match crate::roles::team_of(killer_role) {
                team::FOUNDATION_FORCES | team::SCIENTISTS => role::NTF_FLAMINGO,
                team::CHAOS_INSURGENCY | team::CLASS_D => role::CHAOS_FLAMINGO,
                _ => role::NONE,
            }
        } else {
            respawn_role
        };
        if respawn_role == role::NONE {
            inv.push_effects(killer, serial, crate::inventory::item::SCP1509, effects);
            return;
        }
        // Pick the eligible spectator (longest spectating, faction preference).
        let respawn_team = crate::roles::team_of(respawn_role);
        let candidates: Vec<(ConnectionId, f64)> = self
            .order
            .iter()
            .copied()
            .filter(|&c| {
                c != HOST_CONNECTION
                    && self
                        .roles
                        .get(&c)
                        .is_some_and(|r| r.role == role::SPECTATOR)
            })
            .map(|c| {
                let active = self.role_started_at.get(&c).map_or(0.0, |t| now - t);
                (c, active)
            })
            .collect();
        let Some(revived) = inv
            .scp1509s
            .pick_spectator(respawn_role, respawn_team, &candidates)
        else {
            inv.push_effects(killer, serial, crate::inventory::item::SCP1509, effects);
            return;
        };
        let revive_cooldown = inv
            .scp1509s
            .template
            .as_ref()
            .map_or(30.0, |t| t.revive_cooldown);
        if let Some(inst) = inv.scp1509s.get_mut(serial) {
            inst.next_resurrect_time = now + revive_cooldown;
            inst.revived_players.push(revived);
        }
        inv.push_effects(killer, serial, crate::inventory::item::SCP1509, effects);
        self.scp1509_resurrect(
            killer,
            serial,
            victim,
            revived,
            respawn_role,
            victim_team,
            victim_role,
            players,
            world,
            server,
            now,
        );
    }

    /// `ServerApplyResurrectEffects`: set the role at the victim's position, the Blurred and
    /// Scp1509Resurrected effects, fill the owner's Hume Shield and the AOE AHP bonus.
    #[allow(clippy::too_many_arguments)]
    fn scp1509_resurrect(
        &mut self,
        killer: ConnectionId,
        serial: u16,
        victim: ConnectionId,
        revived: ConnectionId,
        respawn_role: i8,
        victim_team: u8,
        victim_role: i8,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let victim_position = self.roles.get(&victim).map(|r| r.position);
        let killer_position = self.roles.get(&killer).map(|r| r.position);
        // `ValidGroundLinecast`: the victim's position if there is ground within 1 m, else the owner's.
        let position = match (victim_position, killer_position) {
            (Some(vp), kp) => {
                let ground = self.physics.as_ref().is_some_and(|p| {
                    let mask = p.layers().mask(&["Default"]);
                    p.raycast(vp, [0.0, -1.0, 0.0], 1.0, mask).is_some()
                });
                if ground { vp } else { kp.unwrap_or(vp) }
            }
            (None, Some(kp)) => kp,
            _ => return,
        };
        let mut rng = rand::thread_rng();
        // RoleSpawnFlags.None: no spawnpoint, no inventory assignment.
        let committed = self.set_role_with_flags_and_context(
            revived,
            respawn_role,
            crate::roles::spawn_flags::NONE,
            players,
            world,
            server,
            now,
            &mut rng,
            "scp1509",
            "resurrection",
        );
        if !committed || self.role(revived).is_none_or(|s| s.role != respawn_role) {
            // Plugin cancelled or replaced the resurrection assignment: no teleport,
            // effects, shield fill or particles for a role never assigned.
            return;
        }
        self.teleport(revived, position, server, now);
        let Some(tmpl) = self
            .inventories
            .as_ref()
            .and_then(|inv| inv.scp1509s.template.clone())
        else {
            return;
        };
        // Blurred for RevivedPlayerBlurTime; Scp1509Resurrected unless the victim was a flamingo.
        self.effects.enable(
            revived,
            StatusEffect::Blurred,
            tmpl.revived_blur_time,
            self.simulation_now,
            players,
            world,
        );
        if victim_team != team::FLAMINGOS && victim_role != role::ZOMBIE_FLAMINGO {
            self.apply_scp1509_resurrected(revived, players, world);
        }
        // The owner's Hume Shield fills to HsMax.
        if let Some(stats) = self.health.get_mut(&killer) {
            let hs_max = (tmpl.equipped_hs - stats.ahp.value()).max(0.0);
            stats.hume_shield = hs_max;
        }
        // AOE AHP bonus to previously revived players within range.
        let revived_players = self
            .inventories
            .as_ref()
            .and_then(|inv| inv.scp1509s.get(serial))
            .map(|i| i.revived_players.clone())
            .unwrap_or_default();
        for other in revived_players {
            if other == revived {
                continue;
            }
            let Some(op) = self.roles.get(&other).map(|r| r.position) else {
                continue;
            };
            if crate::geometry::length(sub(op, position)) > tmpl.revived_aoe_distance {
                continue;
            }
            if let Some(stats) = self.health.get_mut(&other) {
                stats.ahp.add_process(
                    tmpl.revived_aoe_bonus_ahp,
                    tmpl.revived_aoe_bonus_ahp,
                    0.0,
                    0.7,
                    0.0,
                    false,
                );
            }
        }
        // SpawnResurrectParticles at the revived player's position.
        if let Some(inv) = &mut self.inventories {
            let mut w = NetworkWriter::new();
            w.write_u8(msg::SPAWN_RESURRECT_PARTICLES);
            w.write_f32(position[0])
                .write_f32(position[1])
                .write_f32(position[2]);
            inv.push_effects(
                killer,
                serial,
                crate::inventory::item::SCP1509,
                vec![crate::firearms::Effect::SerialRpc {
                    serial,
                    item_type: crate::inventory::item::SCP1509,
                    to: crate::firearms::To::All,
                    payload: w.into_bytes(),
                }],
            );
        }
    }

    /// `Scp1509Resurrected.Enabled`: 100 max HP, 25 max AHP and a 25 AHP process.
    fn apply_scp1509_resurrected(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
    ) {
        if let Some(stats) = self.health.get_mut(&conn) {
            stats.max_health = scp1509::REVIVED_MAX_HP;
            stats.health = stats.health.min(scp1509::REVIVED_MAX_HP);
            stats.ahp.max_override = Some(scp1509::REVIVED_MAX_AHP);
            stats.ahp.add_process(
                scp1509::REVIVED_MAX_AHP,
                scp1509::REVIVED_MAX_AHP,
                0.0,
                0.7,
                0.0,
                false,
            );
        }
        self.effects.enable_until_disabled(
            conn,
            StatusEffect::Scp1509Resurrected,
            self.simulation_now,
            players,
            world,
        );
        self.scp1509_save_at.insert(conn, self.simulation_now);
    }

    /// `RoundSummary.CountRole`: living players with the given role.
    fn count_role(&self, r: i8) -> i32 {
        self.roles
            .values()
            .filter(|state| state.is_alive() && state.role == r)
            .count() as i32
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    use crate::player::{PlayerConfig, PlayerFactory};
    use crate::session::SessionConfig;
    use crate::spawnpoints::{HumanRoleData, RoleSpawnpoints};
    use crate::waypoints::Waypoints;
    use sl_mapgen::{MapGenData, MapGenerator};
    use sl_net::ServerConfig;
    use std::path::Path;
    use std::sync::Arc;

    #[test]
    fn resurrection_uses_pb2_health_and_shield_caps_without_healing() {
        let players = Players::test_roster(&[(1, 10)]);
        let mut world = World::new();
        for (initial_hp, expected_hp) in [(120.0, 100.0), (62.0, 62.0)] {
            let mut session = super::super::view_yaw_tests::test_session();
            session.health.insert(
                1,
                crate::damage::Health {
                    health: initial_hp,
                    max_health: 120.0,
                    ..Default::default()
                },
            );
            session.apply_scp1509_resurrected(1, &players, &mut world);
            let stats = session.health(1).unwrap();
            assert_eq!(stats.max_health, 100.0);
            assert_eq!(stats.health, expected_hp);
            assert_eq!(stats.ahp.max(), 25.0);
            assert_eq!(stats.ahp.value(), 25.0);
        }
    }

    #[test]
    fn resurrection_effect_blocks_damage_only_during_its_immunity_window() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let paths = [
            "schema/schema.json",
            "world/identities.json",
            "world/mapgen.json",
            "world/roles.json",
        ]
        .map(|name| root.join(name));
        if paths.iter().any(|path| !path.exists()) {
            eprintln!("skipped: extracted data missing");
            return;
        }
        let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
        let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
        let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
            .unwrap()
            .generate(12345);
        let roles: Vec<HumanRoleData> =
            serde_json::from_slice(&std::fs::read(&paths[3]).unwrap()).unwrap();
        let spawnpoints = RoleSpawnpoints::new(&roles, &facility, &mut rand::thread_rng());
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let factory =
            PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
        let mut players = Players::new(factory, "scp1509-integration".into());
        players.spawn_host(&mut world, &mut server, 0.0).unwrap();
        server.on_connected(1, 0.0);
        players
            .on_add_player(&mut world, &mut server, 1, 0.0)
            .unwrap();
        let mut session = Session::new(
            SessionConfig::default(),
            schema,
            spawnpoints,
            Waypoints::default(),
            None,
            20,
        );
        session.on_player_added(1);
        session.set_role(
            1,
            role::CLASS_D,
            &players,
            &mut world,
            &mut server,
            0.0,
            &mut rand::thread_rng(),
        );
        session.apply_scp1509_resurrected(1, &players, &mut world);
        assert_ne!(session.effect_intensity(1, "Scp1509Resurrected"), 0);
        let damage =
            || crate::damage::DamageHandler::universal(10.0, crate::damage::translation::UNKNOWN);
        let (outcome, dealt) =
            session.deal_damage(1, damage(), None, &players, &mut world, &mut server, 0.1);
        assert_eq!(outcome, crate::damage::Outcome::Nothing);
        assert_eq!(dealt, 0.0);
        session.simulation_now += crate::scp1509::DAMAGE_IMMUNITY_TIME + 0.1;
        let (outcome, _) =
            session.deal_damage(1, damage(), None, &players, &mut world, &mut server, 4.0);
        assert_ne!(outcome, crate::damage::Outcome::Nothing);
    }
}
