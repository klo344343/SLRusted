//! `Session` integration for `Scp018Projectile` (flyby player damage, bounce window/door damage
//! and the `ExplosionType.SCP018` detonation) and `Scp2176Projectile` (`ServerShatter`: room
//! light flicker, `HczTesla` `ServerOverloadTesla`, and `DoorVariant.DoorsByRoom`
//! `Lockdown2176`).

use mirror_proto::{NetworkWriter, message_id, pack};
use sl_net::{ConnectionId, MirrorServer, world::World};

use super::Session;
use crate::damage::{DamageHandler, Kind, explosion_type};
use crate::doors::{DoorOp, damage_type};
use crate::geometry::{Vec3, length, ray_capsule, scale, sub};
use crate::grenades::{Blast, Config, Projectile, Scp018Event, scp018, scp2176};
use crate::inventory::item;
use crate::players::Players;
use crate::roles::is_scp;
use sl_physics::math::Aabb;

/// `MapGeneration.RoomName.HczTesla`.
const ROOM_HCZ_TESLA: i32 = 25;
/// `Scp2176Projectile.LockdownDisableValue`: a light that is already off only flickers this long.
const LOCKDOWN_DISABLE_TIME: f32 = 0.1;

/// Outward slack on the conservative flyby broadphase box so floating-point rounding can never
/// reject a pair the exact [`ray_capsule`] test would accept. Padding only adds candidates.
const FLYBY_FILTER_PAD: f32 = 1e-3;

/// Only run the conservative flyby prefilter when there are enough players to filter out; below
/// this many it cannot reduce exact tests and only adds a slab test. Behaviour is identical.
const FLYBY_FILTER_MIN_PLAYERS: usize = 4;

impl Session {
    /// One step of an activated SCP-018: a bounce damages the windows and doors it touched, a
    /// flyby sweep damages the players it passed through.
    pub(crate) fn apply_scp018_event(
        &mut self,
        event: Scp018Event,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(config) = self.grenades.configs.get(&event.item).cloned() else {
            return;
        };
        let Blast::Scp018(cfg) = &config.blast else {
            return;
        };
        match event.event {
            scp018::Event::Bounce { position, damage } => {
                // `_damagedPlayersSinceLastBounce.Clear()`.
                self.scp018_damaged.remove(&event.net_id);
                self.scp018_bounce(cfg, position, damage, event.attacker.role, world);
            }
            scp018::Event::Flyby {
                from,
                to,
                velocity,
                damage,
                ignore_ff,
            } => {
                self.scp018_flyby(
                    cfg, &event, from, to, velocity, damage, ignore_ff, players, world, server, now,
                );
            }
        }
    }

    /// `Scp018Projectile.RegisterBounce`: `OverlapSphere(point, _bounceHitregRadius)` over
    /// `Door` and `Glass`, damaging `BreakableWindow`s and doors (`_doorDamageMultiplier`).
    fn scp018_bounce(
        &mut self,
        cfg: &scp018::Config,
        point: Vec3,
        damage: f32,
        attacker_role: i8,
        world: &mut World,
    ) {
        let groups: Vec<u32> = {
            let Some(physics) = self.physics.as_ref() else {
                return;
            };
            let mask = physics.layers().mask(&["Door", "Glass"]);
            let mut groups: Vec<u32> = physics
                .overlap_sphere(point, cfg.bounce_hitreg_radius, mask)
                .into_iter()
                .map(|overlap| overlap.group)
                .filter(|group| *group != 0)
                .collect();
            groups.sort_unstable();
            groups.dedup();
            groups
        };
        let scp = is_scp(attacker_role);
        for group in groups {
            if self.windows.handles(group) {
                self.windows.apply_damage(
                    group,
                    damage,
                    scp,
                    &self.schema,
                    world,
                    self.physics.as_mut(),
                );
                continue;
            }
            if self.door_targets.contains_key(&group) {
                self.pending_door_ops.push(DoorOp::DamageByNetId {
                    net_id: group,
                    damage: damage * cfg.door_damage_multiplier,
                    damage_type: damage_type::GRENADE,
                });
            }
        }
    }

    /// `Scp018Projectile.Update`: `OverlapCapsuleNonAlloc(_prevFlybyPos, position,
    /// _flybyHitregRadius)` on the `Hitbox` layer, once per player per bounce.
    #[allow(clippy::too_many_arguments)]
    fn scp018_flyby(
        &mut self,
        cfg: &scp018::Config,
        event: &Scp018Event,
        from: Vec3,
        to: Vec3,
        velocity: Vec3,
        damage: f32,
        ignore_ff: bool,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let delta = sub(to, from);
        let distance = length(delta);
        // A degenerate `OverlapCapsule` still checks the sphere at the ball's position.
        let moving = distance > f32::EPSILON;
        let direction = if moving {
            scale(delta, 1.0 / distance)
        } else {
            [0.0; 3]
        };
        // Reuse one scratch buffer across events; taken out so `deal_damage` can mutate `self`.
        let mut hits = std::mem::take(&mut self.grenades.scp018_flyby_scratch);
        hits.clear();
        // Skip the conservative prefilter when there are too few players to reduce exact tests.
        let filter = moving && self.order.len() >= FLYBY_FILTER_MIN_PLAYERS;
        for &conn in &self.order {
            if self
                .scp018_damaged
                .get(&event.net_id)
                .is_some_and(|damaged| damaged.contains(&conn))
            {
                continue;
            }
            let Some(role) = self.roles.get(&conn).filter(|role| role.is_alive()) else {
                continue;
            };
            let stats = self.spawnpoints.stats(role.role as i32);
            let (radius, height) = stats.map_or((0.36, 1.8), |s| (s.radius, s.height));
            let scale = self.scale(conn);
            let radius = radius * scale[0].max(scale[2]);
            let height = height * scale[1];
            let hit_radius = radius + cfg.flyby_hitreg_radius;
            // Expanding the capsule by the projectile radius must keep its spine length.
            let hit_half_height = height / 2.0 + cfg.flyby_hitreg_radius;
            // Conservative broadphase reject: skip the 33-sample `ray_capsule` when the
            // swept segment provably cannot touch this player's capsule. Same order, same
            // state reads, same exact test on every surviving candidate.
            if filter
                && !flyby_may_hit(
                    from,
                    direction,
                    distance,
                    role.position,
                    hit_half_height,
                    hit_radius,
                )
            {
                continue;
            }
            if ray_capsule(
                from,
                direction,
                distance,
                role.position,
                hit_half_height,
                hit_radius,
            )
            .is_some()
            {
                hits.push(conn);
            }
        }
        if hits.is_empty() {
            self.grenades.scp018_flyby_scratch = hits;
            return;
        }
        let attacker = players
            .get(event.owner)
            .filter(|player| player.net_id == event.attacker.net_id)
            .map(|_| event.owner);
        for conn in hits.iter().copied() {
            self.scp018_damaged
                .entry(event.net_id)
                .or_default()
                .insert(conn);
            let victim_scp = self.roles.get(&conn).is_some_and(|role| is_scp(role.role));
            let handler = DamageHandler {
                attacker: Some(event.attacker.clone()),
                damage: if victim_scp {
                    damage * cfg.scp_damage_multiplier
                } else {
                    damage
                },
                kind: Kind::Scp018 {
                    impact_velocity: velocity,
                    ignore_ff,
                },
            };
            self.deal_damage(conn, handler, attacker, players, world, server, now);
        }
        hits.clear();
        self.grenades.scp018_flyby_scratch = hits;
    }

    /// The final `ServerFuseEnd` of an SCP throwable.
    pub(crate) fn detonate_scp_throwable(
        &mut self,
        projectile: Projectile,
        config: &Config,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        match &config.blast {
            Blast::Scp018(_) => {
                // `ExplosionUtils.ServerExplode(position, PreviousOwner, ExplosionType.SCP018)`:
                // the HE effect message, then the HE settings with the SCP018 explosion type.
                if let Some(he) = self.grenades.configs.get(&item::GRENADE_HE).cloned()
                    && let Blast::He(settings) = &he.blast
                {
                    let mut w = NetworkWriter::new();
                    w.write_u8(item::GRENADE_HE as u8);
                    self.waypoints.relative(projectile.position).write(&mut w);
                    self.broadcast_grenade(
                        &pack(message_id(crate::grenades::EXPLOSION), w.as_bytes()),
                        server,
                        now,
                    );
                    let attacker = players
                        .get(projectile.owner)
                        .filter(|player| player.net_id == projectile.attacker.net_id)
                        .map(|_| projectile.owner);
                    self.explode_blast(
                        settings,
                        projectile.position,
                        explosion_type::SCP018,
                        attacker,
                        &projectile.attacker,
                        players,
                        world,
                        server,
                        now,
                    );
                }
            }
            Blast::Scp2176(cfg) => {
                // `EffectGrenade.ServerFuseEnd`: `ServerSpawnEffect` with the item id, then
                // `Scp2176Projectile.ServerShatter`.
                let message =
                    projectile.explosion_message(self.waypoints.relative(projectile.position));
                self.broadcast_grenade(&message, server, now);
                self.shatter_scp2176(cfg, projectile.position, world, server, now);
            }
            _ => {}
        }
        self.scp018_damaged.remove(&projectile.net_id);
        projectile.destroy(world, server, now);
    }

    /// `Scp2176Projectile.ServerShatter`: the room's lights, the `HczTesla` gate and the
    /// `Lockdown2176` door pass.
    pub(crate) fn shatter_scp2176(
        &mut self,
        cfg: &scp2176::Config,
        position: Vec3,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(room) = self.rooms.room_at(position, self.physics.as_ref()) else {
            return;
        };
        let tesla = if self.rooms.room_name(room) == Some(ROOM_HCZ_TESLA) {
            self.teslas
                .gate_positions()
                .find(|(_, gate)| self.rooms.room_at(*gate, self.physics.as_ref()) == Some(room))
                .map(|(id, _)| id)
        } else {
            None
        };
        let duration = cfg.lockdown_duration;
        if let Some(gate) = tesla {
            // `ServerOverloadTesla`: the enabled lights flicker for `LockdownDuration - 1`.
            self.facility.flicker_room_lights(
                &self.schema,
                world,
                room,
                duration - 1.0,
                LOCKDOWN_DISABLE_TIME,
            );
            self.overload_tesla_2176(gate, duration, world, server, now);
        } else {
            self.facility.flicker_room_lights(
                &self.schema,
                world,
                room,
                duration,
                LOCKDOWN_DISABLE_TIME,
            );
        }
        self.pending_door_ops.push(DoorOp::LockdownRoom2176 {
            room,
            lockdown_duration: duration,
        });
        // `Scp079LostSignalHandler`: a Ghostlight shattering in a 079's camera room loses its
        // signal (god mode is immune). The RPC goes out on the next SCP-079 update.
        let owners: Vec<ConnectionId> = self
            .scp079
            .iter()
            .filter(|(_, s)| self.scp079_cameras.room_of(s.camera) == Some(room))
            .map(|(&conn, _)| conn)
            .collect();
        for conn in owners {
            if !self.has_admin_flag(conn, crate::session::admin::admin_flag::GOD_MODE) {
                self.scp079_pending_signal_loss.push((conn, now));
            }
        }
    }
}

/// Conservative broadphase for `Scp018Projectile.Update`'s `OverlapCapsule` sweep.
///
/// Returns `true` whenever `ray_capsule(origin, dir, max, center, half_height, radius)`
/// could return `Some`, i.e. a **superset** of hits. `ray_capsule` samples 33 spheres of
/// `radius` along the capsule spine; every sampled sphere lies inside the upright capsule, and
/// the capsule lies inside the axis-aligned box `center +/- (half_segment + radius)`. A swept
/// ray that touches any sampled sphere must touch that box, so a `false` here can never drop a
/// pair the exact test would accept. The exact test still decides every `true`.
fn flyby_may_hit(
    origin: Vec3,
    dir: Vec3,
    max: f32,
    center: Vec3,
    half_height: f32,
    radius: f32,
) -> bool {
    if max <= 0.0 {
        return false;
    }
    // Mirror `ray_capsule`'s spine construction exactly.
    let half_segment = (half_height - radius).max(0.0);
    let bounds = Aabb {
        min: [
            center[0] - radius,
            center[1] - half_segment - radius,
            center[2] - radius,
        ],
        max: [
            center[0] + radius,
            center[1] + half_segment + radius,
            center[2] + radius,
        ],
    };
    let inv_dir = dir.map(|d| 1.0 / d);
    bounds
        .ray_padded([FLYBY_FILTER_PAD; 3], origin, inv_dir, max)
        .is_some()
}

#[cfg(test)]
mod flyby_filter_tests {
    use super::flyby_may_hit;
    use crate::geometry::{Vec3, ray_capsule, scale, sub};

    fn check(origin: Vec3, dir: Vec3, max: f32, center: Vec3, half_height: f32, radius: f32) {
        // `ray_capsule` requires a normalized dir; `scp018_flyby` always passes one.
        let len = crate::geometry::length(dir);
        if len <= f32::EPSILON || !len.is_finite() || max <= 0.0 {
            return;
        }
        let dir = scale(dir, 1.0 / len);
        if ray_capsule(origin, dir, max, center, half_height, radius).is_some() {
            assert!(
                flyby_may_hit(origin, dir, max, center, half_height, radius),
                "false negative: origin={origin:?} dir={dir:?} max={max} center={center:?} hh={half_height} r={radius}"
            );
        }
    }

    #[test]
    fn filter_is_a_superset_of_ray_capsule() {
        // Adversarial exact cases: touching, tangent, inside, behind, boundary, zero spine.
        let cases: &[(Vec3, Vec3, f32, Vec3, f32, f32)] = &[
            ([0.0; 3], [1.0, 0.0, 0.0], 10.0, [5.0, 0.0, 0.0], 0.9, 0.3),
            ([0.0; 3], [1.0, 0.0, 0.0], 10.0, [5.0, 0.3, 0.0], 0.9, 0.3),
            (
                [0.0; 3],
                [1.0, 0.0, 0.0],
                10.0,
                [5.0, 0.3001, 0.0],
                0.9,
                0.3,
            ),
            ([0.0; 3], [1.0, 0.0, 0.0], 4.9, [5.0, 0.0, 0.0], 0.9, 0.3),
            ([0.0; 3], [1.0, 0.0, 0.0], 5.0, [5.0, 0.0, 0.0], 0.9, 0.3),
            (
                [5.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                1.0,
                [5.0, 0.0, 0.0],
                0.9,
                0.3,
            ),
            ([0.0; 3], [0.0, 1.0, 0.0], 10.0, [0.0, 5.0, 0.0], 0.9, 0.3),
            ([0.0; 3], [0.0, 1.0, 0.0], 10.0, [0.0, 0.5, 0.0], 0.9, 0.3),
            ([0.0; 3], [1.0, 1.0, 1.0], 100.0, [3.0, 3.0, 3.0], 1.8, 0.4),
            (
                [1.0, 1.0, 1.0],
                [-1.0, 0.0, 0.0],
                5.0,
                [-2.0, 1.0, 1.0],
                1.8,
                0.36,
            ),
            ([0.0; 3], [0.0, 0.0, 1.0], 1.0, [0.0, 0.0, 0.5], 0.0, 0.5),
            ([0.0; 3], [0.0, 0.0, 1.0], 1.0, [0.0, 0.0, 0.5], 0.1, 0.5),
            // spine shorter than radius -> half_segment 0
            ([0.0; 3], [1.0, 0.0, 0.0], 10.0, [5.0, 0.0, 0.0], 0.1, 0.5),
            // capsule top/bottom sampled sphere edges
            ([0.0; 3], [0.0, 1.0, 0.0], 10.0, [0.0, 0.0, 0.0], 1.8, 0.36),
            (
                [0.0, -5.0, 0.0],
                [0.0, 1.0, 0.0],
                10.0,
                [0.0, 0.0, 0.0],
                1.8,
                0.36,
            ),
        ];
        for &(o, d, m, c, hh, r) in cases {
            check(o, d, m, c, hh, r);
        }
    }

    #[test]
    fn filter_is_a_superset_under_randomized_fuzz() {
        // Deterministic LCG; no external RNG needed.
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) as u32) as f32 / u32::MAX as f32
        };
        for _ in 0..200_000 {
            let origin = [
                next() * 20.0 - 10.0,
                next() * 20.0 - 10.0,
                next() * 20.0 - 10.0,
            ];
            let target = [
                next() * 20.0 - 10.0,
                next() * 20.0 - 10.0,
                next() * 20.0 - 10.0,
            ];
            // Mostly aim at the target to create hits, sometimes random direction.
            let dir = if next() < 0.7 {
                sub(target, origin)
            } else {
                [next() * 2.0 - 1.0, next() * 2.0 - 1.0, next() * 2.0 - 1.0]
            };
            let max = next() * 40.0 + 0.001;
            let center = target;
            let half_height = next() * 2.0;
            let radius = next() * 1.0 + 0.001;
            check(origin, dir, max, center, half_height, radius);
        }
    }

    #[test]
    fn filter_rejects_far_players() {
        // No false negatives, but far-away players are filtered out (the point of the prefilter).
        assert!(!flyby_may_hit(
            [0.0; 3],
            [1.0, 0.0, 0.0],
            1.0,
            [100.0, 0.0, 0.0],
            1.8,
            0.4
        ));
        assert!(!flyby_may_hit(
            [0.0; 3],
            [1.0, 0.0, 0.0],
            10.0,
            [5.0, 100.0, 0.0],
            1.8,
            0.4
        ));
    }
}
