//! `Session` integration for SCP-049-2: the claw attack's detection sphere (hitbox models,
//! windows and doors), the corpse consume and the bloodlust speed.

use mirror_proto::ReadError;
use sl_net::world::{HOST_CONNECTION, World};
use sl_net::{ConnectionId, MirrorServer};

use super::{Log, Session};
use crate::damage::{DamageHandler, Outcome, scp049_attack};
use crate::effects::Effect;
use crate::geometry::{Vec3, add, normalized, rotate, scale};
use crate::players::Players;
use crate::scp173::{DEFAULT_X_SCREEN_EDGE, TARGET_BACKTRACKING};
use crate::scp0492::{self, Action, Collisions, Context, Destructible, Me, Target};
use crate::subroutines::SubroutineMessage;
use crate::waypoints::RelativePosition;

impl Session {
    fn scp0492_context(&self, now: f64) -> Context<'_> {
        Context {
            waypoints: &self.waypoints,
            collisions: self.physics.as_ref().map(Collisions::new),
            now,
        }
    }

    fn scp0492_me(&self, conn: ConnectionId, players: &Players, now: f64) -> Me {
        let state = self.roles.get(&conn).copied().unwrap_or_default();
        let health_fraction = self.health.get(&conn).map_or(1.0, |h| {
            if h.max_health > 0.0 {
                h.health / h.max_health
            } else {
                1.0
            }
        });
        Me {
            player_id: players.get(conn).map_or(0, |h| h.player_id),
            position: state.position,
            camera: self.camera(conn, &state),
            x_screen_edge: self
                .x_screen_edges
                .get(&conn)
                .copied()
                .unwrap_or(DEFAULT_X_SCREEN_EDGE),
            health_fraction,
            recent: self.recent_bounds(conn, state.position, 0.1, now),
        }
    }

    /// Every other player as the zombie's abilities see them. `origin` is the attack's detection
    /// sphere centre when a command is being processed (for the hitbox overlap), else `None`.
    fn scp0492_targets(
        &self,
        zombie: ConnectionId,
        players: &Players,
        now: f64,
        sphere: Option<(Vec3, f32)>,
    ) -> Vec<Target> {
        let mut out = Vec::new();
        for &conn in &self.order {
            if conn == HOST_CONNECTION || conn == zombie {
                continue;
            }
            let (Some(state), Some(handle)) = (self.roles.get(&conn), players.get(conn)) else {
                continue;
            };
            let team = if state.is_alive() {
                self.spawnpoints.team(state.role as i32).unwrap_or(6)
            } else {
                5
            };
            let stats = self.spawnpoints.stats(state.role as i32);
            let (radius, height) = stats.map_or((0.36, 1.8), |s| (s.radius, s.height));
            let fpc = self.fpc.contains_key(&conn);
            let yaw = self.view_yaw(conn, state.yaw);
            let hitbox_hit = match (sphere, self.spawnpoints.model(state.role as i32)) {
                (Some((center, radius)), Some(model)) => !model
                    .overlap_sphere(state.position, yaw, center, radius)
                    .is_empty(),
                _ => false,
            };
            out.push(Target {
                conn,
                player_id: handle.player_id,
                team,
                role: state.role,
                fpc,
                position: state.position,
                yaw,
                radius,
                height,
                invisible: self
                    .effects
                    .active(conn, Effect::Invisible, self.simulation_now),
                claim: None,
                recent: self.recent_bounds(conn, state.position, TARGET_BACKTRACKING, now),
                hitbox_hit,
            });
        }
        out
    }

    /// The windows and damageable doors near the attack's sphere (`DetectDestructibles`).
    fn scp0492_destructibles(&self, center: Vec3, radius: f32) -> Vec<Destructible> {
        let mut out = Vec::new();
        for w in self.windows.windows.values() {
            if !w.broken && crate::geometry::sqr_distance(center, w.position) <= radius * radius {
                out.push(Destructible {
                    net_id: w.net_id,
                    center: w.position,
                    is_window: true,
                });
            }
        }
        for (&net_id, &position) in &self.door_targets {
            if crate::geometry::sqr_distance(center, position) <= radius * radius {
                out.push(Destructible {
                    net_id,
                    center: position,
                    is_window: false,
                });
            }
        }
        out
    }

    fn scp0492_consumed(&self, net_id: u32) -> bool {
        self.ragdoll_records
            .get(&net_id)
            .is_some_and(|r| r.consumed)
    }

    /// `ZombieConsumeAbility.AllAbilities`: another zombie already consuming this corpse.
    fn scp0492_being_consumed(&self, net_id: u32, except: ConnectionId) -> bool {
        self.scp0492.iter().any(|(&c, s)| {
            c != except && s.consume_in_progress() && s.consume_ragdoll() == Some(net_id)
        })
    }

    /// `SubroutineMessage.ServerApplyTrigger` for SCP-049-2's subroutines.
    pub(crate) fn on_scp0492_subroutine(
        &mut self,
        conn: ConnectionId,
        msg: &SubroutineMessage,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<Vec<Log>, ReadError> {
        let (Some(p), Some(mut s)) = (self.scp0492_params.clone(), self.scp0492.remove(&conn))
        else {
            return Ok(Vec::new());
        };
        let me = self.scp0492_me(conn, players, now);
        // The attack's detection sphere: parse the claimed position and rotation to place it.
        let sphere = if msg.index == p.attack {
            attack_sphere(&msg.payload, &self.waypoints, &me, &p)
        } else {
            None
        };
        let targets = self.scp0492_targets(conn, players, now, sphere);
        let destructibles = sphere.map_or_else(Vec::new, |(c, r)| self.scp0492_destructibles(c, r));
        let corpses = self.scp049_corpses(world);
        let result = s.on_command(
            &p,
            &self.scp0492_context(now),
            msg.index,
            &msg.payload,
            &me,
            &targets,
            &corpses,
            &destructibles,
            &|id| self.scp0492_consumed(id),
            &|id| self.scp0492_being_consumed(id, conn),
        );
        self.scp0492.insert(conn, s);
        let mut logs = Vec::new();
        for a in result? {
            logs.extend(self.run_scp0492_action(conn, a, players, world, server, now));
        }
        Ok(logs)
    }

    /// Every SCP-049-2's frame update (the bloodlust and the consume progress).
    pub(crate) fn update_scp0492(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        dt: f32,
    ) -> Vec<Log> {
        let Some(p) = self.scp0492_params.clone() else {
            return Vec::new();
        };
        let mut logs = Vec::new();
        let owners: Vec<ConnectionId> = self.scp0492.keys().copied().collect();
        for conn in owners {
            let me = self.scp0492_me(conn, players, now);
            let targets = self.scp0492_targets(conn, players, now, None);
            let corpses = self.scp049_corpses(world);
            let Some(mut s) = self.scp0492.remove(&conn) else {
                continue;
            };
            let actions = s.update(
                &p,
                &self.scp0492_context(now),
                &me,
                &targets,
                &corpses,
                &|id| self.scp0492_consumed(id),
                dt,
            );
            self.scp0492.insert(conn, s);
            for a in actions {
                logs.extend(self.run_scp0492_action(conn, a, players, world, server, now));
            }
        }
        logs
    }

    #[allow(clippy::too_many_arguments)]
    fn run_scp0492_action(
        &mut self,
        owner: ConnectionId,
        action: Action,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        match action {
            Action::Rpc { index, payload, to } => {
                self.send_subroutine(owner, index, payload, &to, players, server, now);
                Vec::new()
            }
            Action::Damage { target, damage } => {
                let Some(attacker) = self.attacker(owner, players) else {
                    return Vec::new();
                };
                let handler = DamageHandler::scp049(attacker, damage, scp049_attack::SCP049_2);
                let (outcome, _) =
                    self.deal_damage(target, handler, Some(owner), players, world, server, now);
                if outcome == Outcome::Death {
                    if let Some(s) = self.scp0492.get_mut(&owner) {
                        s.mark_killed();
                    }
                    vec![format!(
                        "connection {target} was killed by SCP-049-2 (connection {owner})"
                    )]
                } else {
                    Vec::new()
                }
            }
            Action::DamageDestructible { net_id, damage } => {
                if self.windows.handles(net_id) {
                    self.windows.apply_damage(
                        net_id,
                        damage,
                        true,
                        &self.schema,
                        world,
                        self.physics.as_mut(),
                    );
                } else {
                    self.pending_door_ops
                        .push(crate::doors::DoorOp::DamageByNetId {
                            net_id,
                            damage,
                            damage_type: crate::doors::damage_type::SCP096,
                        });
                }
                Vec::new()
            }
            Action::Hitmarker => {
                // `Hitmarker.PlayHitmarker` is client-side; the server's
                // `SendHitmarkerDirectly` reaches the owner and its spectators.
                let mut w = mirror_proto::NetworkWriter::new();
                crate::damage::write_hitmarker(&mut w, 1.0);
                let packed = mirror_proto::pack(self.network.hitmarker_id, w.as_bytes());
                server.send_packed(owner, &packed, sl_net::server::RELIABLE, now);
                if let Some(target) = players.get(owner) {
                    for &spec in &self.order {
                        if spec != owner
                            && spec != HOST_CONNECTION
                            && self.spectating.is_spectating(spec, target.net_id)
                        {
                            server.send_packed(spec, &packed, sl_net::server::RELIABLE, now);
                        }
                    }
                }
                Vec::new()
            }
            Action::Heal(amount) => {
                // `HealthStat.ServerHeal`: current + |amount|, clamped to the max.
                if let Some(h) = self.health.get_mut(&owner) {
                    h.health = (h.health + amount.abs()).min(h.max_health);
                    self.send_health(owner, players, server, now);
                }
                Vec::new()
            }
            Action::MarkConsumed(net_id) => {
                if let Some(r) = self.ragdoll_records.get_mut(&net_id) {
                    r.consumed = true;
                }
                Vec::new()
            }
        }
    }
}

/// The attack's detection sphere from the command's claimed position and camera rotation.
fn attack_sphere(
    payload: &[u8],
    waypoints: &crate::waypoints::Waypoints,
    me: &Me,
    p: &scp0492::Scp0492Params,
) -> Option<(Vec3, f32)> {
    let mut r = mirror_proto::NetworkReader::new(payload);
    let position = RelativePosition::read(&mut r).ok()?;
    if position.waypoint == 0 {
        return None;
    }
    // ScpAttackAbilityBase writes a LowPrecisionQuaternion (4 x i8 / 127), not 4 x f32.
    let rotation = crate::geometry::read_low_precision_quaternion(&mut r).ok()?;
    let forward = normalized(rotate(rotation, [0.0, 0.0, 1.0]));
    let claimed = waypoints.world(&position);
    let owner_position = me.recent.closest_point(claimed);
    let camera = add(
        owner_position,
        [0.0, me.camera.position[1] - me.position[1], 0.0],
    );
    Some((
        add(camera, scale(forward, p.detection_offset)),
        p.detection_radius,
    ))
}
