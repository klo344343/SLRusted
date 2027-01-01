//! Firearm hitscan execution (`HitscanHitregModuleBase.Fire`, `BuckshotHitreg`,
//! `DisruptorHitregModule`), `ImpactEffectsModule` decals/tracers/blood, and destructible
//! door/window/pickup obstacle routing.
//!
//! Wave 2 owner: Slice 8 (`author-destructibles`).

use mirror_proto::{NetworkWriter, pack};
use sl_net::server::RELIABLE;
use sl_net::world::{HOST_CONNECTION, World};
use sl_net::{ConnectionId, MirrorServer};

use super::{GameplayPreparation, Log, Session};
use crate::damage::{DamageHandler, Hitbox, Kind, Outcome, write_hitmarker};
use crate::firearms::{Shot, ShotKind, write_autosync};
use crate::geometry::{
    Vec3, add, normalize_quaternion, normalized, ray_capsule, rotate, scale, spread, sub,
};
use crate::grenades::He;
use crate::hitboxes::locomotion::{LocomotionPoses, Mode};
use crate::players::Players;
use crate::roles::{is_enemy, is_scp, role};
use crate::scp173::TARGET_BACKTRACKING;
use std::collections::HashMap;

// FpcBacktracker's attacker overload uses a shorter window and a visible forecast.
const ATTACKER_BACKTRACK_SECONDS: f64 = 0.1;
const ATTACKER_FORECAST_SECONDS: f32 = 0.15;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct HitboxMotion {
    mode: Mode,
    since: f64,
    yaw: f32,
}

impl HitboxMotion {
    fn keeps_standing_orientation(&self, yaw: f32) -> bool {
        // The isolated standing capture has no turn-in-place subcontroller updates.
        let turn = ((yaw - self.yaw + 180.0).rem_euclid(360.0) - 180.0).abs();
        turn <= 5.0
    }

    fn restarts(&self, mode: Mode, yaw: f32) -> bool {
        self.mode != mode || (mode == Mode::Standing && !self.keeps_standing_orientation(yaw))
    }
}

#[derive(Clone, Copy)]
struct MotionInput {
    movement: u8,
    grounded: bool,
    velocity: Vec3,
    yaw: f32,
    walk: f32,
    sprint: f32,
    role: i8,
    simulation_now: f64,
    previous: Option<HitboxMotion>,
}

impl MotionInput {
    fn classify(self, poses: &LocomotionPoses) -> Option<(Mode, f32)> {
        let forward = rotate(crate::geometry::yaw_rotation(self.yaw), [0.0, 0.0, 1.0]);
        let mode = Mode::classify(
            self.movement,
            self.velocity,
            forward,
            self.walk,
            self.sprint,
        )?;
        if mode != Mode::Standing {
            return self.grounded.then_some((mode, self.yaw));
        }
        let motion = self
            .previous
            .filter(|motion| motion.keeps_standing_orientation(self.yaw));
        let classified = match (self.grounded, motion) {
            (false, Some(motion)) if motion.mode == Mode::StandingAirborne => motion.mode,
            (false, Some(motion))
                if poses.can_start_airborne(
                    self.role,
                    motion.mode,
                    self.simulation_now - motion.since,
                ) =>
            {
                Mode::StandingAirborne
            }
            (false, _) => return None,
            (true, Some(motion)) if motion.mode == Mode::StandingAirborne => poses
                .landing_mode(self.role, self.simulation_now - motion.since)
                .unwrap_or(Mode::Standing),
            (true, Some(motion)) if matches!(motion.mode, Mode::StandingLanding(_)) => motion.mode,
            (true, _) => Mode::Standing,
        };
        Some((classified, self.yaw))
    }
}

/// Prepared locomotion classification. It borrows only the read-only capture table and stores
/// its result locally. Session applies all results after the scoped computation has finished.
pub struct HitboxMotionJob<'a> {
    ordinal: usize,
    conn: ConnectionId,
    poses: &'a LocomotionPoses,
    input: Option<MotionInput>,
    outcome: Option<Option<(Mode, f32)>>,
}

impl HitboxMotionJob<'_> {
    pub fn classify(&mut self) {
        if self.outcome.is_none() {
            self.outcome = Some(self.input.and_then(|input| input.classify(self.poses)));
        }
    }
}

#[cfg(test)]
#[test]
fn prepared_hitbox_classification_matches_direct_application() {
    let poses = LocomotionPoses::default();
    let input = MotionInput {
        movement: crate::motor::state::WALKING,
        grounded: true,
        velocity: [0.0; 3],
        yaw: 42.0,
        walk: 1.0,
        sprint: 2.0,
        role: role::CLASS_D,
        simulation_now: 6.0,
        previous: None,
    };
    let mut jobs = [
        HitboxMotionJob {
            ordinal: 0,
            conn: 1,
            poses: &poses,
            input: Some(input),
            outcome: None,
        },
        HitboxMotionJob {
            ordinal: 1,
            conn: 2,
            poses: &poses,
            input: None,
            outcome: None,
        },
    ];
    jobs[1].classify();
    let expected = input.classify(&poses);
    assert_eq!(expected, Some((Mode::Standing, 42.0)));
    let mut motions = HashMap::new();
    for mut job in jobs {
        job.classify();
        commit_motion(
            &mut motions,
            job.conn,
            job.outcome.flatten(),
            input.simulation_now,
        );
    }
    assert_eq!(motions.len(), 1);
    assert_eq!(
        motions[&1],
        HitboxMotion {
            mode: Mode::Standing,
            since: 6.0,
            yaw: 42.0
        }
    );
}

fn commit_motion(
    motions: &mut HashMap<ConnectionId, HitboxMotion>,
    conn: ConnectionId,
    result: Option<(Mode, f32)>,
    now: f64,
) {
    let Some((mode, yaw)) = result else {
        motions.remove(&conn);
        return;
    };
    if motions
        .get(&conn)
        .is_none_or(|motion| motion.restarts(mode, yaw))
    {
        motions.insert(
            conn,
            HitboxMotion {
                mode,
                since: now,
                yaw,
            },
        );
    }
}

impl Session {
    pub fn set_locomotion_poses(&mut self, mut poses: LocomotionPoses) -> usize {
        poses.match_models(&self.spawnpoints);
        self.locomotion_poses = poses;
        self.hitbox_motion.clear();
        self.locomotion_poses.role_count()
    }

    fn prepare_hitbox_motion(&self, conn: ConnectionId, now: f64) -> Option<MotionInput> {
        let player = self.roles.get(&conn)?;
        let fpc = self.fpc.get(&conn)?;
        if !player.is_alive()
            || !self.locomotion_poses.contains(player.role)
            || self.is_disarmed(conn)
            || self.has_severed_hands(conn)
            || self.has_admin_flag(conn, super::admin::admin_flag::NOCLIP)
            || self
                .inventories
                .as_ref()
                .and_then(|inventory| inventory.current(conn))
                .is_some()
        {
            return None;
        }
        let speeds = self.spawnpoints.stats(i32::from(player.role))?.speeds;
        Some(MotionInput {
            movement: fpc.movement_state,
            grounded: fpc.grounded,
            velocity: self.sampled_velocity(conn, now),
            yaw: self.view_yaw(conn, player.yaw),
            walk: speeds.walk,
            sprint: speeds.sprint,
            role: player.role,
            simulation_now: self.simulation_now,
            previous: self.hitbox_motion.get(&conn).copied(),
        })
    }

    fn hitbox_motion_input(&self, conn: ConnectionId, now: f64) -> Option<(Mode, f32)> {
        self.prepare_hitbox_motion(conn, now)?
            .classify(&self.locomotion_poses)
    }

    pub(super) fn update_hitbox_motion(
        &mut self,
        now: f64,
        preparation: Option<&mut dyn GameplayPreparation>,
    ) {
        if self.locomotion_poses.role_count() == 0 {
            return;
        }
        if let Some(preparation) = preparation.filter(|executor| {
            self.order.len() <= 128 && executor.parallel_hitboxes(self.order.len())
        }) {
            let poses = &self.locomotion_poses;
            let mut jobs: Vec<_> = self
                .order
                .iter()
                .copied()
                .enumerate()
                .filter_map(|(ordinal, conn)| {
                    let input = self.prepare_hitbox_motion(conn, now)?;
                    Some(HitboxMotionJob {
                        ordinal,
                        conn,
                        poses,
                        input: Some(input),
                        outcome: None,
                    })
                })
                .collect();
            if jobs.len() >= 16 {
                preparation.classify_hitboxes(&mut jobs);
            }
            if !jobs.is_sorted_by_key(|job| job.ordinal) {
                jobs.sort_unstable_by_key(|job| job.ordinal);
            }
            let mut jobs = jobs.into_iter().peekable();
            for (ordinal, &conn) in self.order.iter().enumerate() {
                let result = if jobs
                    .peek()
                    .is_some_and(|job| job.ordinal == ordinal && job.conn == conn)
                {
                    jobs.next().and_then(|mut job| {
                        job.classify();
                        job.outcome.flatten()
                    })
                } else {
                    None
                };
                commit_motion(&mut self.hitbox_motion, conn, result, self.simulation_now);
            }
            return;
        }
        for index in 0..self.order.len() {
            let conn = self.order[index];
            let result = self.hitbox_motion_input(conn, now);
            commit_motion(&mut self.hitbox_motion, conn, result, self.simulation_now);
        }
    }

    /// `Scp096CharacterModel.ScalableHitbox`: an enraged SCP-096 victim's capsule
    /// hitboxes scale by `HITBOX_RAGE_MULTIPLIER`; everyone else (and a docile,
    /// distressed or calming 096) queries at 1.0. Centers never move.
    pub(super) fn hitbox_capsule_scale(&self, conn: ConnectionId, role: i8) -> f32 {
        if role == crate::roles::role::SCP_096
            && self.scp096.get(&conn).is_some_and(|s| s.is_enraged())
        {
            crate::scp096::HITBOX_RAGE_MULTIPLIER
        } else {
            1.0
        }
    }

    /// The summed `IModelPositionOffsetProvider` offset in model-local space for
    /// this victim's hitbox queries: SCP-953's AntiWallclip forward shift (state
    /// eased in the motor commit) and SCP-106's submerge curve Y. Everything
    /// else (including SCP-953's FoxHunt visual transition, Phase 2) is zero.
    pub(super) fn model_root_offset(&self, conn: ConnectionId, role: i8) -> Vec3 {
        if role == crate::roles::role::SCP_953 {
            // Disguise models carry no AntiWallclip subcontroller (only the
            // reveal form does), so the shift applies only while revealed.
            let disguised = self.scp953.get(&conn).is_some_and(|s| {
                self.scp953_params
                    .as_ref()
                    .is_some_and(|p| s.target_disguised(p))
            });
            if disguised {
                return [0.0; 3];
            }
            return [
                0.0,
                0.0,
                self.antiwallclip_offsets.get(&conn).copied().unwrap_or(0.0),
            ];
        }
        if role == crate::roles::role::SCP_106 {
            let y = self
                .scp106_params
                .as_ref()
                .and_then(|p| {
                    self.scp106
                        .get(&conn)
                        .map(|s| s.model_offset_y(p, self.simulation_now))
                })
                .unwrap_or(0.0);
            return [0.0, y, 0.0];
        }
        [0.0; 3]
    }

    pub(crate) fn current_pose(
        &self,
        conn: ConnectionId,
        role: i8,
        now: f64,
    ) -> Option<&[[f32; 12]]> {
        let motion = self.hitbox_motion.get(&conn)?;
        let (mode, yaw) = self.hitbox_motion_input(conn, now)?;
        if motion.restarts(mode, yaw) {
            return None;
        }
        self.locomotion_poses
            .sample(role, mode, self.simulation_now - motion.since)
    }

    /// `ExplosionGrenade.Explode`'s destructible half: `_doorDamageOverDistance` on the doors
    /// the blast overlaps and `BreakableWindow` damage on the windows in range. Pickups,
    /// projectiles (`IExplosionTrigger`) and rigidbodies are not implemented yet.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn explode_destructibles(
        &mut self,
        he: &He,
        attacker_is_scp: bool,
        attacker: Option<ConnectionId>,
        center: Vec3,
        world: &mut World,
        _server: &mut MirrorServer,
        _now: f64,
    ) {
        // `ExplosionGrenade.Explode` reads doors from the `InteractableCollider`s its
        // `OverlapSphere` finds and windows from the destructibles; their colliders are grouped
        // by object net id, so a group is the door or window it belongs to.
        let (blocker, door_groups) = match self.physics.as_ref() {
            Some(physics) => {
                let blocker = physics.layers().mask(&["Default", "Glass", "CCTV", "Door"]);
                let mut groups: Vec<u32> = physics
                    .overlap_sphere(center, he.radius, he.detection_mask)
                    .into_iter()
                    .map(|o| o.group)
                    .filter(|group| *group != 0 && !self.windows.handles(*group))
                    .collect();
                groups.sort_unstable();
                groups.dedup();
                (blocker, groups)
            }
            None => return,
        };
        // `ExplodeDestructible`: window damage uses `_playerDamageOverDistance` and needs line
        // of sight to the window's centre.
        let windows: Vec<(u32, Vec3)> = self
            .windows
            .windows
            .values()
            .map(|w| (w.net_id, w.position))
            .filter(|(_, position)| crate::geometry::length(sub(*position, center)) <= he.radius)
            .collect();
        for (net_id, position) in windows {
            let damage = he.damage_at(crate::geometry::length(sub(position, center)));
            if damage <= 0.0 {
                continue;
            }
            if self
                .physics
                .as_ref()
                .is_some_and(|p| p.linecast(position, center, blocker))
            {
                continue;
            }
            self.windows.apply_damage_by(
                net_id,
                damage,
                attacker_is_scp,
                attacker,
                &self.schema,
                world,
                self.physics.as_mut(),
            );
        }
        // `ExplodeDoor`: the distance is to the door object and no line of sight is checked.
        for net_id in door_groups {
            let Some(&position) = self.door_targets.get(&net_id) else {
                continue;
            };
            let damage = he.door_damage_at(crate::geometry::length(sub(position, center)));
            if damage > 0.0 {
                self.pending_door_ops
                    .push(crate::doors::DoorOp::DamageByNetId {
                        net_id,
                        damage,
                        damage_type: crate::doors::damage_type::GRENADE,
                    });
            }
        }
    }

    /// `FpcBacktracker` bounds for an attacker claim: the movement tracer's
    /// quantized sample window, plus the forecast point (`Motor.Velocity` of the
    /// last completed frame) when the claimed position has no vision-layer line
    /// of sight from the current camera (`FpcBacktracker.cs:42-46`).
    pub(super) fn backtrack_bounds(
        &self,
        owner: ConnectionId,
        position: Vec3,
        camera_height: f32,
        claimed: Vec3,
        _now: f64,
        window: f64,
    ) -> crate::geometry::Bounds {
        let mut bounds = self.tracer_bounds(owner, position, window);
        if bounds.contains(claimed) {
            return bounds;
        }
        let camera = add(position, [0.0, camera_height, 0.0]);
        let blocked = self.physics.as_ref().is_some_and(|physics| {
            let vision = physics.layers().mask(&["Door", "Default"]);
            physics.linecast(camera, claimed, vision)
        });
        if !blocked {
            let velocity = self
                .motors
                .get(&owner)
                .map_or([0.0; 3], |m| m.frame_velocity());
            let forecast = scale(velocity, ATTACKER_FORECAST_SECONDS);
            bounds.encapsulate(add(position, forecast));
        }
        bounds
    }

    /// `MovementTracer.GenerateBounds(window, ignoreTp: true)` for a player: the
    /// quantized ring samples (no forecast). Falls back to the current position
    /// before the first record.
    pub(super) fn tracer_bounds(
        &self,
        conn: ConnectionId,
        position: Vec3,
        window: f64,
    ) -> crate::geometry::Bounds {
        match self.backtrack_tracers.get(&conn) {
            Some(tracer) => tracer.bounds(window),
            None => crate::geometry::Bounds::point(position),
        }
    }

    fn backtrack_shooter(
        &self,
        owner: ConnectionId,
        position: Vec3,
        camera_height: f32,
        claimed: Vec3,
        now: f64,
    ) -> Vec3 {
        let bounds = self.backtrack_bounds(
            owner,
            position,
            camera_height,
            claimed,
            now,
            ATTACKER_BACKTRACK_SECONDS,
        );
        if bounds.contains(claimed) {
            return claimed;
        }
        bounds.closest_point(claimed)
    }

    /// `HitscanHitregModuleBase.Fire` for each bullet/pellet/beam of `shot`.
    pub(crate) fn fire(
        &mut self,
        owner: ConnectionId,
        shot: &Shot,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        self.fire_with_source(owner, shot, None, players, world, server, now)
    }

    /// The stock pickup extension runs template hitreg at its actual barrel pose.
    /// No client claim or equipped owner camera participates in this path.
    pub(super) fn fire_ground_disruptor(
        &mut self,
        owner: ConnectionId,
        shot: &Shot,
        origin: Vec3,
        direction: Vec3,
        rotation: [f32; 4],
        attacker: &crate::damage::Attacker,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        self.fire_with_source(owner, shot, Some((origin, direction, rotation, attacker)), players, world, server, now)
    }

    #[allow(clippy::too_many_arguments)]
    fn fire_with_source(
        &mut self,
        owner: ConnectionId,
        shot: &Shot,
        ground: Option<(Vec3, Vec3, [f32; 4], &crate::damage::Attacker)>,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let dropped = ground.is_some();
        let (attacker, position, state_position, camera_height, rotation, forward, lag) =
            if let Some((origin, forward, rotation, footprint)) = ground {
                (footprint.clone(), origin, origin, 0.0, rotation, normalized(forward), 0.0)
            } else {
                let Some(state) = self.roles.get(&owner).copied().filter(|r| r.is_alive()) else {
                    return Vec::new();
                };
                let Some(attacker) = self.attacker(owner, players) else {
                    return Vec::new();
                };
                let lag = server.rtt(owner).filter(|rtt| rtt.is_finite() && *rtt > 0.0).unwrap_or_default() / 2.0;
                let (claimed, rotation) = self.waypoints.shot_frame(&shot.backtrack.owner_position, shot.backtrack.owner_rotation, lag);
                let height = self.camera_height(owner, state.role);
                let position = self.backtrack_shooter(owner, state.position, height, claimed, now);
                let rotation = normalize_quaternion(rotation);
                (attacker, position, state.position, height, rotation, normalized(rotate(rotation,[0.0,0.0,1.0])), lag)
            };
        let right = normalized(rotate(rotation, [1.0, 0.0, 0.0]));
        let up = normalized(rotate(rotation, [0.0, 1.0, 0.0]));
        let attacker_conn = players.get(owner).filter(|p| p.net_id == attacker.net_id).map(|_| owner);
        let attacker_team = if dropped { self.spawnpoints.team(attacker.role as i32).unwrap_or(crate::roles::team_of(attacker.role) as i32) } else { self.team_of(owner) };

        let (local_offset, use_hitbox_multipliers, custom_death_translation) = match &shot.kind {
            ShotKind::Single {
                use_hitbox_multipliers,
                custom_death_translation,
                local_offset,
            } => (
                *local_offset,
                *use_hitbox_multipliers,
                *custom_death_translation,
            ),
            ShotKind::Buckshot(_) => ([0.0, 0.0], false, None),
            ShotKind::MultiBarrel {
                use_hitbox_multipliers,
                ..
            } => ([0.0, 0.0], *use_hitbox_multipliers, None),
            ShotKind::Disruptor { .. } => ([0.0, 0.0], false, None),
        };
        let camera = add(
            add(position, [0.0, camera_height, 0.0]),
            add(scale(right, local_offset[0]), scale(up, local_offset[1])),
        );

        let primary = (shot.backtrack.target != 0)
            .then(|| {
                self.order.iter().copied().find(|c| {
                    players
                        .get(*c)
                        .is_some_and(|h| h.player_id == shot.backtrack.target)
                })
            })
            .flatten();
        let mut targets: Vec<(ConnectionId, Vec3, f32, f32, i8, f32)> = Vec::new();
        for &conn in &self.order {
            if conn == HOST_CONNECTION || (!dropped && conn == owner) || !self.fpc.contains_key(&conn) {
                continue;
            }
            let Some(r) = self.roles.get(&conn).filter(|r| r.is_alive()) else {
                continue;
            };
            let mut center = r.position;
            if Some(conn) == primary {
                let (claim, _) = self.waypoints.shot_frame(
                    &shot.backtrack.target_position,
                    [0.0, 0.0, 0.0, 1.0],
                    lag,
                );
                center = self
                    .recent_bounds(conn, r.position, TARGET_BACKTRACKING, now)
                    .closest_point(claim);
            }
            let stats = self.spawnpoints.stats(r.role as i32);
            let (radius, height) = stats.map_or((0.36, 1.8), |s| (s.radius, s.height));
            // FpcScaleController: the hub's localScale scales the CharacterController too.
            let scale = self.scale(conn);
            let radius = radius * scale[0].max(scale[2]);
            let height = height * scale[1];
            let yaw = self.view_yaw(conn, r.yaw);
            targets.push((conn, center, radius, height, r.role, yaw));
        }

        let max = shot.falloff_distance + shot.full_damage_distance;
        let walls = self
            .physics
            .as_ref()
            .map(|p| p.layers().mask(&["Default", "Glass", "CCTV", "Door"]));
        let direction = [
            (forward[0] * 127.0).round_ties_even() as i8,
            (forward[2] * 127.0).round_ties_even() as i8,
        ];
        let glass = self
            .physics
            .as_ref()
            .and_then(|p| p.layers().index("Glass"));
        let attacker_is_scp = is_scp(attacker.role);
        let mut rng = rand::thread_rng();
        let mut dealt: Vec<(ConnectionId, f32)> = Vec::new();
        let mut hitmarker = 0.0f32;
        let mut logs = Vec::new();
        let mut impacts = Vec::new();

        let rays: Vec<(Vec3, Vec3)> = match &shot.kind {
            ShotKind::Buckshot(spec) => crate::firearms::buckshot::pellet_directions(
                spec,
                forward,
                right,
                up,
                shot.inaccuracy,
                &mut rng,
            )
            .into_iter()
            .map(|dir| (camera, dir))
            .collect(),
            // `MultiBarrelHitscan.Fire` randomizes one shared ray per trigger pull
            // (`_lastRay`, cleared by `EquipUpdate`); `barrel_rays` applies each
            // barrel's origin/direction offsets on top of it.
            ShotKind::MultiBarrel { barrels, .. } => {
                let shared = spread(forward, shot.inaccuracy, &mut rng);
                crate::firearms::barrel_rays(camera, right, up, shared, shot.bullets, barrels)
            }
            _ => (0..shot.bullets.max(1))
                .map(|_| (camera, if dropped {forward} else {spread(forward, shot.inaccuracy, &mut rng)}))
                .collect(),
        };
        // `BuckshotHitreg.DamageAtDistance` divides by the active pattern's `MaxHits`
        // and its `ServerApplyDestructibleDamage` caps pellets per destructible at
        // `MaxHits`; both are per-shot, per-target state.
        let buckshot_max_hits = match &shot.kind {
            ShotKind::Buckshot(spec) => Some(spec.pattern.max_hits.max(1)),
            _ => None,
        };
        let pellets_fired = rays.len();
        let mut buckshot_misses = 0usize;
        let mut hit_counters_players = HashMap::new();
        let mut hit_counters_windows = HashMap::new();
        let mut hit_counters_targets = HashMap::new();
        let damage_at = |distance: f32| -> f32 {
            let beyond = distance - shot.full_damage_distance;
            let raw = if beyond <= 0.0 {
                shot.damage
            } else {
                shot.damage * (1.0 - beyond / shot.falloff_distance.max(1e-4)).clamp(0.0, 1.0)
            };
            match buckshot_max_hits {
                Some(max_hits) => crate::firearms::buckshot::pellet_damage(raw, max_hits),
                None => raw,
            }
        };

        // `DisruptorHitregModule.PrescanSingle`: the single shot is a penetrating sphere
        // cast that damages every target along the beam (each divided by
        // `_singleShotDivisionPerTarget^(targets - 1)`), passes through intact doors and
        // explodes at the last hit. The rapid shot is an ordinary single-ray prescan.
        if let ShotKind::Disruptor {
            firing_state: crate::damage::disruptor_firing_state::FIRING_SINGLE,
            radius,
            explosion,
            division_per_target,
            ..
        } = &shot.kind
        {
            let dir = rays[0].1;
            let logs = self.disruptor_beam(
                owner,
                shot,
                camera,
                dir,
                *radius,
                *division_per_target,
                explosion.clone(),
                &targets,
                primary,
                &attacker,
                attacker_conn,
                attacker_team,
                dropped,
                players,
                world,
                server,
                now,
            );
            return logs;
        }

        for (origin, dir) in rays {
            let wall_hit = match (&self.physics, walls) {
                (Some(p), Some(mask)) => p.raycast(origin, dir, max, mask),
                _ => None,
            };
            let wall = wall_hit.as_ref().map_or(max, |h| h.distance);
            let mut best: Option<(f32, ConnectionId, Hitbox, u8)> = None;
            for &(conn, center, radius, height, role, yaw) in &targets {
                let hit = match self.spawnpoints.model(role as i32) {
                    Some(model) => {
                        ray_capsule(origin, dir, wall, center, height / 2.0, radius + 1.0)
                            .and_then(|_| {
                                let scale = self.scale(conn);
                                let capsule_scale = self.hitbox_capsule_scale(conn, role);
                                let root_offset = self.model_root_offset(conn, role);
                                match self.current_pose(conn, role, now) {
                                    Some(pose) => model.raycast_in_pose_scaled(
                                        center,
                                        yaw,
                                        pose,
                                        scale,
                                        origin,
                                        dir,
                                        wall,
                                        capsule_scale,
                                        root_offset,
                                    ),
                                    None => model.raycast_scaled(
                                        center,
                                        yaw,
                                        scale,
                                        origin,
                                        dir,
                                        wall,
                                        capsule_scale,
                                        root_offset,
                                    ),
                                }
                            })
                            .map(|h| (h.distance, Hitbox::from_type(h.kind), h.index))
                    }
                    None => ray_capsule(origin, dir, wall, center, height / 2.0, radius + 0.1).map(
                        |d| {
                            let point = add(origin, scale(dir, d));
                            let relative = (point[1] - (center[1] - height / 2.0)) / height;
                            let hitbox = if relative >= 0.85 {
                                Hitbox::Headshot
                            } else if relative < 0.45 {
                                Hitbox::Limb
                            } else {
                                Hitbox::Body
                            };
                            let index = self
                                .spawnpoints
                                .stats(role as i32)
                                .map_or(0, |s| s.hitbox_index[hitbox as usize]);
                            (d, hitbox, index)
                        },
                    ),
                };
                if let Some((d, hitbox, index)) = hit
                    && best.is_none_or(|b| d < b.0)
                {
                    best = Some((d, conn, hitbox, index));
                }
            }
            let target_hit = self.admin_toys.raycast_target(origin, dir, wall, world);
            let best = match target_hit {
                Some((_, distance, _)) => best.filter(|b| b.0 <= distance),
                None => best,
            };
            let Some((distance, victim, hitbox, hitbox_index)) = best else {
                // `ShootingTarget` is an `IDestructible`: no decal, only a tracer.
                if let Some((net_id, distance, point)) = target_hit {
                    let damage = damage_at(distance);
                    let capped = buckshot_max_hits.is_some_and(|max_hits| {
                        !crate::firearms::buckshot::count_hit(
                            &mut hit_counters_targets,
                            net_id,
                            max_hits,
                        )
                    });
                    if capped {
                        buckshot_misses += 1;
                    } else {
                        let handler = crate::admin_toys::firearm_handler(
                            attacker.clone(),
                            damage,
                            shot.item_type,
                            shot.ammo_type,
                            direction,
                            shot.penetration,
                            use_hitbox_multipliers,
                            custom_death_translation,
                        );
                        if self.admin_toys.damage_target(
                            net_id,
                            damage,
                            point,
                            state_position,
                            owner,
                            &handler,
                            players,
                            world,
                            server,
                            now,
                        ) {
                            hitmarker += damage;
                        } else {
                            buckshot_misses += 1;
                        }
                    }
                    impacts.push(Impact::Target { point, origin });
                    continue;
                }
                if let Some(h) = wall_hit {
                    impacts.push(Impact::Surface {
                        point: h.point,
                        glass: Some(h.layer) == glass,
                        origin,
                    });
                    if Some(h.layer) == glass && self.windows.handles(h.group) {
                        // `ServerApplyDestructibleDamage` on a `BreakableWindow`.
                        let damage = damage_at(h.distance);
                        let capped = buckshot_max_hits.is_some_and(|max_hits| {
                            !crate::firearms::buckshot::count_hit(
                                &mut hit_counters_windows,
                                h.group,
                                max_hits,
                            )
                        });
                        if capped {
                            buckshot_misses += 1;
                        } else if self.windows.apply_damage_by(
                            h.group,
                            damage,
                            attacker_is_scp,
                            attacker_conn,
                            &self.schema,
                            world,
                            self.physics.as_mut(),
                        ) {
                            hitmarker += damage;
                        } else {
                            buckshot_misses += 1;
                        }
                    } else if matches!(shot.kind, ShotKind::Disruptor { .. }) && h.group != 0 {
                        // `DisruptorHitregModule.ServerApplyObstacleDamage`: a door hit takes
                        // the base damage with `DoorDamageType.ParticleDisruptor` (no falloff).
                        self.pending_door_ops
                            .push(crate::doors::DoorOp::DamageByNetId {
                                net_id: h.group,
                                damage: shot.damage,
                                damage_type: crate::doors::damage_type::PARTICLE_DISRUPTOR,
                            });
                    } else {
                        // An obstacle pellet: a buckshot miss (`BuckshotHitreg.
                        // ServerSendAllIndicators` counts result obstacles).
                        buckshot_misses += 1;
                    }
                }
                continue;
            };
            if primary.is_some()
                && Some(victim) != primary
                && !is_enemy(attacker_team, self.team_of(victim))
            {
                continue;
            }
            if buckshot_max_hits.is_some_and(|max_hits| {
                !crate::firearms::buckshot::count_hit(&mut hit_counters_players, victim, max_hits)
            }) {
                buckshot_misses += 1;
                continue;
            }
            let point = add(origin, scale(dir, distance));
            let damage = damage_at(distance);
            // `DisruptorHitregModule.ServerApplyDestructibleDamage` builds a
            // `DisruptorDamageHandler` for both firing states; the single shot is
            // routed to the beam above, so a Disruptor reaching this loop is rapid.
            let kind = match &shot.kind {
                ShotKind::Disruptor { .. } => Kind::Disruptor {
                    firing_state: crate::damage::disruptor_firing_state::FIRING_RAPID,
                    fly_direction: dir,
                },
                _ => match custom_death_translation {
                    Some(translation) => Kind::CustomReasonFirearm {
                        translation,
                        weapon: shot.item_type,
                        ammo: shot.ammo_type,
                        hitbox,
                        direction,
                        penetration: shot.penetration,
                        use_hitbox_multipliers,
                    },
                    None => Kind::Firearm {
                        weapon: shot.item_type,
                        ammo: shot.ammo_type,
                        hitbox,
                        direction,
                        penetration: shot.penetration,
                        use_hitbox_multipliers,
                    },
                },
            };
            let handler = DamageHandler {
                attacker: Some(attacker.clone()),
                damage,
                kind,
            };
            let enemy = is_enemy(attacker_team, self.team_of(victim));
            let (outcome, applied) =
                self.deal_damage(victim, handler, attacker_conn, players, world, server, now);
            if outcome == Outcome::Nothing {
                buckshot_misses += 1;
                continue;
            }
            match dealt.iter_mut().find(|(c, _)| *c == victim) {
                Some(d) => d.1 += damage,
                None => dealt.push((victim, damage)),
            }
            impacts.push(Impact::Player {
                point,
                victim,
                hitbox_index,
                bleeds: damage > 0.0,
                origin,
            });
            if (enemy || self.config.friendly_fire)
                && !self.scp3114_prevents_hitmarker(
                    victim,
                    self.roles.get(&owner).map_or(role::NONE, |r| r.role),
                )
            {
                hitmarker += damage;
            }
            logs.push(format!(
                "connection {owner} shot connection {victim} ({hitbox:?}, {applied:.1} damage{})",
                if outcome == Outcome::Death {
                    ", killed"
                } else {
                    ""
                }
            ));
        }
        self.send_impacts(owner, shot, &impacts, players, server, now);
        let from = self.waypoints.relative(position);
        for (victim, damage) in dealt {
            let mut w = NetworkWriter::new();
            w.write_u8(damage.round_ties_even().clamp(1.0, 255.0) as u8);
            from.write(&mut w);
            server.send_packed(
                victim,
                &pack(self.network.damage_indicator_id, w.as_bytes()),
                RELIABLE,
                now,
            );
        }
        // `BuckshotHitreg.HitmarkerSizeAtDamage` sizes by misses, not by damage share.
        let hitmarker_size = match buckshot_max_hits {
            Some(max_hits) => {
                crate::firearms::buckshot::hitmarker_size(pellets_fired, buckshot_misses, max_hits)
            }
            None => {
                let size = if shot.damage > 0.0 {
                    hitmarker / shot.damage
                } else {
                    0.0
                };
                // `MultiBarrelHitscan.HitmarkerSizeAtDamage` clamps to [0, 1].
                if matches!(shot.kind, ShotKind::MultiBarrel { .. }) {
                    size.clamp(0.0, 1.0)
                } else {
                    size
                }
            }
        };
        if !dropped && hitmarker > 0.0 && hitmarker_size > 0.0 {
            let mut w = NetworkWriter::new();
            write_hitmarker(&mut w, hitmarker_size);
            server.send_packed(
                owner,
                &pack(self.network.hitmarker_id, w.as_bytes()),
                RELIABLE,
                now,
            );
        }
        logs
    }

    /// `DisruptorHitregModule.PrescanSingle` + `ServerApplyDamage`: a `SphereCastAll` beam
    /// through every target (each divided by `_singleShotDivisionPerTarget^(targets - 1)`),
    /// intact doors are obstacles that take `BaseDamage` and let the beam pass, any other
    /// wall stops it. The last hit point explodes with the single-shot settings.
    #[allow(clippy::too_many_arguments)]
    fn disruptor_beam(
        &mut self,
        owner: ConnectionId,
        shot: &Shot,
        camera: Vec3,
        dir: Vec3,
        radius: f32,
        division: f32,
        explosion: Option<crate::firearms::DisruptorExplosion>,
        targets: &[(ConnectionId, Vec3, f32, f32, i8, f32)],
        primary: Option<ConnectionId>,
        attacker: &crate::damage::Attacker,
        attacker_conn: Option<ConnectionId>,
        attacker_team: i32,
        dropped: bool,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        let max = shot.falloff_distance + shot.full_damage_distance;
        let walls = self
            .physics
            .as_ref()
            .map(|p| p.layers().mask(&["Default", "Glass", "CCTV", "Door"]));
        // Collect every wall hit along the beam, sorted by distance.
        let wall_hits: Vec<sl_physics::Hit> = match (&self.physics, walls) {
            (Some(p), Some(mask)) => p.sphere_cast_all(camera, radius, dir, max, mask),
            _ => Vec::new(),
        };
        // Player hits along the beam (capsule approximation, as the single-ray path).
        let mut player_hits: Vec<(f32, ConnectionId, Vec3)> = Vec::new();
        for &(conn, center, pradius, height, _role, _yaw) in targets {
            if let Some(d) = ray_capsule(camera, dir, max, center, height / 2.0, pradius + radius) {
                player_hits.push((d, conn, add(camera, scale(dir, d))));
            }
        }
        player_hits.sort_by(|a, b| a.0.total_cmp(&b.0));
        // Merge walls and players by distance; walls that are intact doors let the beam
        // pass (and take door damage), anything else stops it.
        // `PrescanSingle` first collects every validated destructible (`_serverPenetrations`
        // ends at count - 1) and `ServerApplyDestructibleDamage` then divides *every*
        // target by `division^(count - 1)` — so player damage is deferred until the
        // prescan is complete. Glass windows are destructibles and count too.
        let mut pending: Vec<(f32, ConnectionId, Vec3)> = Vec::new();
        let mut pending_glass: Vec<(u32, f32)> = Vec::new();
        let mut glass_targets = 0i32;
        let mut last_point: Option<Vec3> = None;
        let mut dealt: Vec<(ConnectionId, f32)> = Vec::new();
        let mut hitmarker = 0.0f32;
        let mut impacts = Vec::new();
        let glass = self
            .physics
            .as_ref()
            .and_then(|p| p.layers().index("Glass"));
        let attacker_is_scp = is_scp(attacker.role);
        let damage_at = |distance: f32| -> f32 {
            let beyond = distance - shot.full_damage_distance;
            if beyond <= 0.0 {
                shot.damage
            } else {
                shot.damage * (1.0 - beyond / shot.falloff_distance.max(1e-4)).clamp(0.0, 1.0)
            }
        };
        let mut wall_iter = wall_hits.iter().peekable();
        let mut stopped = false;
        for (distance, victim, point) in &player_hits {
            // Process walls closer than this player first.
            while let Some(h) = wall_iter.peek() {
                if h.distance > *distance {
                    break;
                }
                let h = wall_iter.next().unwrap();
                last_point = Some(h.point);
                let is_door = h.group != 0
                    && self.door_targets.contains_key(&h.group)
                    && !self.windows.handles(h.group);
                if Some(h.layer) == glass && self.windows.handles(h.group) {
                    glass_targets += 1;
                    // Deferred like player damage: windows are destructibles and
                    // take the same final-count divisor in `ServerApplyDamage`.
                    pending_glass.push((h.group, h.distance));
                    impacts.push(Impact::Surface {
                        point: h.point,
                        glass: true,
                        origin: camera,
                    });
                    continue;
                }
                if is_door {
                    // `ServerApplyObstacleDamage`: the door takes BaseDamage and the beam
                    // continues (`TryGetDoor`).
                    self.pending_door_ops
                        .push(crate::doors::DoorOp::DamageByNetId {
                            net_id: h.group,
                            damage: shot.damage,
                            damage_type: crate::doors::damage_type::PARTICLE_DISRUPTOR,
                        });
                    impacts.push(Impact::Surface {
                        point: h.point,
                        glass: false,
                        origin: camera,
                    });
                    continue;
                }
                impacts.push(Impact::Surface {
                    point: h.point,
                    glass: false,
                    origin: camera,
                });
                stopped = true;
                break;
            }
            if stopped {
                break;
            }
            if primary.is_some()
                && Some(*victim) != primary
                && !is_enemy(attacker_team, self.team_of(*victim))
            {
                continue;
            }
            pending.push((*distance, *victim, *point));
            last_point = Some(*point);
        }
        // Remaining walls after the last player.
        if !stopped {
            for h in wall_iter {
                last_point = Some(h.point);
                let is_door = h.group != 0
                    && self.door_targets.contains_key(&h.group)
                    && !self.windows.handles(h.group);
                if Some(h.layer) == glass && self.windows.handles(h.group) {
                    glass_targets += 1;
                    // Deferred like player damage: windows are destructibles and
                    // take the same final-count divisor in `ServerApplyDamage`.
                    pending_glass.push((h.group, h.distance));
                    impacts.push(Impact::Surface {
                        point: h.point,
                        glass: true,
                        origin: camera,
                    });
                    continue;
                }
                if is_door {
                    self.pending_door_ops
                        .push(crate::doors::DoorOp::DamageByNetId {
                            net_id: h.group,
                            damage: shot.damage,
                            damage_type: crate::doors::damage_type::PARTICLE_DISRUPTOR,
                        });
                    impacts.push(Impact::Surface {
                        point: h.point,
                        glass: false,
                        origin: camera,
                    });
                    continue;
                }
                impacts.push(Impact::Surface {
                    point: h.point,
                    glass: false,
                    origin: camera,
                });
                break;
            }
        }
        // `ServerApplyDamage` after the prescan (and its end-of-beam explosion): every
        // validated target takes `division^(count - 1)` of its distance damage.
        let exponent = (pending.len() as i32 + glass_targets - 1).max(0);
        for (group, distance) in &pending_glass {
            let damage = damage_at(*distance) / division.max(1e-4).powi(exponent);
            if self.windows.apply_damage(
                *group,
                damage,
                attacker_is_scp,
                &self.schema,
                world,
                self.physics.as_mut(),
            ) {
                hitmarker += damage;
            }
        }
        for (distance, victim, _point) in &pending {
            let damage = damage_at(*distance) / division.max(1e-4).powi(exponent);
            let handler = DamageHandler {
                attacker: Some(attacker.clone()),
                damage,
                kind: Kind::Disruptor {
                    firing_state: crate::damage::disruptor_firing_state::FIRING_SINGLE,
                    fly_direction: dir,
                },
            };
            let enemy = is_enemy(attacker_team, self.team_of(*victim));
            let (outcome, applied) =
                self.deal_damage(*victim, handler, attacker_conn, players, world, server, now);
            if outcome == Outcome::Nothing {
                continue;
            }
            match dealt.iter_mut().find(|(c, _)| *c == *victim) {
                Some(d) => d.1 += damage,
                None => dealt.push((*victim, damage)),
            }
            if enemy || self.config.friendly_fire {
                hitmarker += damage;
            }
            logs.push(format!(
                "connection {owner} disrupted connection {victim} ({applied:.1} damage{})",
                if outcome == Outcome::Death {
                    ", killed"
                } else {
                    ""
                }
            ));
        }
        // `ExplosionGrenade.Explode` at the last hit point minus 0.15 along the ray.
        if let (Some(point), Some(settings)) = (last_point, explosion)
            && settings.max_radius > 0.0
        {
            let center = add(point, scale(dir, -0.15));
            if let Some(he) = self.disruptor_explosion_settings(&settings) {
                self.explode_blast(
                    &he,
                    center,
                    crate::damage::explosion_type::DISRUPTOR,
                    attacker_conn,
                    attacker,
                    players,
                    world,
                    server,
                    now,
                );
            }
        }
        self.send_impacts(owner, shot, &impacts, players, server, now);
        let from = self.waypoints.relative(camera);
        for (victim, damage) in dealt {
            let mut w = NetworkWriter::new();
            w.write_u8(damage.round_ties_even().clamp(1.0, 255.0) as u8);
            from.write(&mut w);
            server.send_packed(
                victim,
                &pack(self.network.damage_indicator_id, w.as_bytes()),
                RELIABLE,
                now,
            );
        }
        if !dropped && hitmarker > 0.0 && shot.damage > 0.0 {
            let mut w = NetworkWriter::new();
            write_hitmarker(&mut w, hitmarker / shot.damage);
            server.send_packed(
                owner,
                &pack(self.network.hitmarker_id, w.as_bytes()),
                RELIABLE,
                now,
            );
        }
        logs
    }

    /// The Disruptor's single-shot explosion settings as an HE blast
    /// (`ParticleDisruptorExplosionSettings`: MaxRadius 0 and DetectionMask 0 in 14.2.9,
    /// so the stock single shot does not splash; extracted overrides are honoured).
    fn disruptor_explosion_settings(
        &self,
        settings: &crate::firearms::DisruptorExplosion,
    ) -> Option<crate::grenades::He> {
        Some(crate::grenades::He {
            radius: settings.max_radius,
            scp_multiplier: settings.scp_damage_multiplier,
            shield_multiplier: settings.shield_multiplier,
            force: settings.force,
            lift: settings.lift,
            damage: settings.damage_curve.clone(),
            door_damage: settings.door_curve.clone(),
            detection_mask: settings.detection_mask,
            duration: settings.duration_curve.clone(),
            effects: [
                (crate::effects::Effect::Burned, settings.burned_duration),
                (crate::effects::Effect::Deafened, settings.deafened_duration),
                (
                    crate::effects::Effect::Concussed,
                    settings.concussed_duration,
                ),
            ],
            min_duration: settings.min_duration,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn send_impacts(
        &self,
        owner: ConnectionId,
        shot: &Shot,
        impacts: &[Impact],
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(inv) = &self.inventories else {
            return;
        };
        let Some((sync_id, override_id, settings)) = inv
            .firearms
            .templates
            .get(shot.item_type)
            .zip(inv.firearms.get(shot.serial))
            .and_then(|(t, f)| t.impact_effects(f.code))
        else {
            return;
        };
        let mut payloads = Vec::new();
        let decal = |decal: u8, point: Vec3, from: Vec3| {
            let mut w = NetworkWriter::new();
            w.write_u8(sync_id)
                .write_u8(impact_rpc::IMPACT_DECAL)
                .write_u8(decal);
            self.waypoints.relative(point).write(&mut w);
            self.waypoints
                .relative(add(point, normalized(sub(from, point))))
                .write(&mut w);
            w.into_bytes()
        };
        for impact in impacts {
            let (point, origin) = match *impact {
                Impact::Surface { point, origin, .. }
                | Impact::Player { point, origin, .. }
                | Impact::Target { point, origin } => (point, origin),
            };
            if settings.tracer {
                let mut w = NetworkWriter::new();
                w.write_u8(sync_id);
                match override_id {
                    Some(i) => w.write_u8(impact_rpc::TRACER_OVERRIDE).write_u8(i),
                    None => w.write_u8(impact_rpc::TRACER_DEFAULT),
                };
                self.waypoints.relative(point).write(&mut w);
                self.waypoints
                    .relative(add(origin, [0.0, 0.6, 0.0]))
                    .write(&mut w);
                w.write_u8(self.team_of(owner) as u8);
                payloads.push(w.into_bytes());
            }
            match *impact {
                Impact::Surface { glass: true, .. } => {
                    payloads.push(decal(settings.glass_crack, point, origin));
                    let behind = sub(scale(point, 2.0), origin);
                    payloads.push(decal(settings.glass_crack, point, behind));
                }
                Impact::Surface { glass: false, .. } => {
                    payloads.push(decal(settings.bullethole, point, origin));
                }
                Impact::Target { .. } => {}
                Impact::Player {
                    victim,
                    hitbox_index,
                    bleeds,
                    ..
                } => {
                    let (Some(handle), Some(r)) = (players.get(victim), self.roles.get(&victim))
                    else {
                        continue;
                    };
                    if !bleeds || settings.disable_bleeding {
                        continue;
                    }
                    let mut w = NetworkWriter::new();
                    w.write_u8(sync_id).write_u8(impact_rpc::PLAYER_HIT);
                    crate::fpc::write_player_id(&mut w, handle.player_id);
                    self.waypoints.relative(point).write(&mut w);
                    self.waypoints
                        .relative(add(point, normalized(sub(origin, point))))
                        .write(&mut w);
                    w.write_u8(hitbox_index).write_i8(r.role);
                    payloads.push(w.into_bytes());
                }
            }
        }
        for payload in payloads {
            let mut w = NetworkWriter::new();
            write_autosync(&mut w, shot.serial, shot.item_type, &payload);
            let packed = pack(self.network.autosync_id, w.as_bytes());
            for &receiver in self.order.iter().filter(|c| **c != HOST_CONNECTION) {
                server.send_packed(receiver, &packed, RELIABLE, now);
            }
        }
    }
}

/// What a bullet hit, for `ImpactEffectsModule.ServerProcessHit`. `origin` is the
/// producing ray's origin (the barrel origin for `MultiBarrelHitscan`, the camera
/// otherwise): tracers and decal/blood orientation start from it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Impact {
    /// A wall, door or window (`glass`: the Glass layer).
    Surface {
        point: Vec3,
        glass: bool,
        origin: Vec3,
    },
    /// A player's hitbox (its index in `CharacterModel.Hitboxes`); `bleeds` when damage was
    /// dealt.
    Player {
        point: Vec3,
        victim: ConnectionId,
        hitbox_index: u8,
        bleeds: bool,
        origin: Vec3,
    },
    /// A `ShootingTarget` (`IDestructible`, not a `HitboxIdentity`): a tracer, no decal.
    Target { point: Vec3, origin: Vec3 },
}

/// `ImpactEffectsModule.RpcType`.
pub(crate) mod impact_rpc {
    pub const IMPACT_DECAL: u8 = 0;
    pub const TRACER_DEFAULT: u8 = 1;
    pub const TRACER_OVERRIDE: u8 = 2;
    pub const PLAYER_HIT: u8 = 3;
}

#[cfg(test)]
// The fixture exercises this private hitscan entry point with extracted data.
#[path = "../../tests/hitboxes/session.rs"]
mod tests;
