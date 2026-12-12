//! `Session` integration for SCP-096: the face detection, the rage cycle, the slap and charge
//! damage (hitbox models, windows, doors), Try Not To Cry and the rage speeds.

use mirror_proto::ReadError;
use sl_net::world::{HOST_CONNECTION, World};
use sl_net::{ConnectionId, MirrorServer};

use super::{Log, Session};
use crate::damage::{DamageHandler, Outcome};
use crate::effects::Effect;
use crate::geometry::{Vec3, add, normalized, rotate, scale, sqr_distance};
use crate::players::Players;
use crate::scp096::{
    self, Action, Collisions, Context, Destructible, Gate, Me, PRY_DOOR_KILL_HEIGHT,
    PRY_DOOR_KILL_RADIUS, Target,
};
use crate::scp173::{DEFAULT_X_SCREEN_EDGE, TARGET_BACKTRACKING};
use crate::subroutines::SubroutineMessage;
use crate::waypoints::RelativePosition;

impl Session {
    fn scp096_context(&self, now: f64) -> Context<'_> {
        Context {
            waypoints: &self.waypoints,
            collisions: self.physics.as_ref().map(Collisions::new),
            now,
        }
    }

    fn scp096_me(&self, conn: ConnectionId, players: &Players, now: f64) -> Me {
        let state = self.roles.get(&conn).copied().unwrap_or_default();
        let camera = self.camera(conn, &state);
        Me {
            player_id: players.get(conn).map_or(0, |h| h.player_id),
            position: state.position,
            camera,
            x_screen_edge: self
                .x_screen_edges
                .get(&conn)
                .copied()
                .unwrap_or(DEFAULT_X_SCREEN_EDGE),
            body_forward: camera.body_forward(),
            grounded: self.fpc.get(&conn).is_none_or(|f| f.grounded),
            recent: self.recent_bounds(conn, state.position, 0.1, now),
        }
    }

    /// Every other player as SCP-096's abilities see them. `sphere` is the attack's detection
    /// sphere or the charge's box centre (for the hitbox overlap), else `None`.
    fn scp096_targets(
        &self,
        owner: ConnectionId,
        players: &Players,
        now: f64,
        sphere: Option<(Vec3, f32)>,
    ) -> Vec<Target> {
        let mut out = Vec::new();
        for &conn in &self.order {
            if conn == HOST_CONNECTION || conn == owner {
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
                fpc,
                position: state.position,
                camera: self.camera(conn, state),
                x_screen_edge: self
                    .x_screen_edges
                    .get(&conn)
                    .copied()
                    .unwrap_or(DEFAULT_X_SCREEN_EDGE),
                radius,
                height,
                yaw,
                hitbox_hit,
                recent: self.recent_bounds(conn, state.position, TARGET_BACKTRACKING, now),
            });
        }
        out
    }

    /// The windows and damageable doors near a point.
    fn scp096_destructibles(&self, center: Vec3, radius: f32) -> Vec<Destructible> {
        let mut out = Vec::new();
        for w in self.windows.windows.values() {
            if !w.broken && sqr_distance(center, w.position) <= radius * radius {
                out.push(Destructible {
                    net_id: w.net_id,
                    center: w.position,
                    is_window: true,
                });
            }
        }
        for (&net_id, &position) in &self.door_targets {
            if sqr_distance(center, position) <= radius * radius {
                out.push(Destructible {
                    net_id,
                    center: position,
                    is_window: false,
                });
            }
        }
        out
    }

    /// The `PryableDoor` named by a pry-gate command, resolved through this frame's door snapshot.
    fn scp096_gate(&self, payload: &[u8]) -> Option<Gate> {
        let key = crate::doors::Doors::pry_gate_ref(payload)?;
        self.pry_gates.get(&key).map(|g| Gate {
            net_id: g.net_id,
            component: g.component,
            position: g.position,
            target_state: g.target_state,
            exact_state: g.exact_state,
        })
    }

    /// `SubroutineMessage.ServerApplyTrigger` for SCP-096's subroutines.
    pub(crate) fn on_scp096_subroutine(
        &mut self,
        conn: ConnectionId,
        msg: &SubroutineMessage,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<Vec<Log>, ReadError> {
        let (Some(p), Some(mut s)) = (self.scp096_params.clone(), self.scp096.remove(&conn)) else {
            return Ok(Vec::new());
        };
        let me = self.scp096_me(conn, players, now);
        // The attack's sphere / the charge's box from the claimed position.
        let sphere = if msg.index == p.attack {
            attack_sphere(&msg.payload, &self.waypoints, &me, &p)
        } else {
            None
        };
        let targets = self.scp096_targets(conn, players, now, sphere);
        let destructibles = sphere.map_or_else(Vec::new, |(c, r)| self.scp096_destructibles(c, r));
        let gate = if msg.index == p.prygate {
            self.scp096_gate(&msg.payload)
        } else {
            None
        };
        let result = s.on_command(
            &p,
            &self.scp096_context(now),
            msg.index,
            &msg.payload,
            gate,
            &me,
            &targets,
            &destructibles,
        );
        self.scp096.insert(conn, s);
        let mut logs = Vec::new();
        for a in result? {
            logs.extend(self.run_scp096_action(conn, a, players, world, server, now));
        }
        Ok(logs)
    }

    /// Every SCP-096's frame update.
    pub(crate) fn update_scp096(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        dt: f32,
    ) -> Vec<Log> {
        let Some(p) = self.scp096_params.clone() else {
            return Vec::new();
        };
        let mut logs = Vec::new();
        let owners: Vec<ConnectionId> = self.scp096.keys().copied().collect();
        for conn in owners {
            let me = self.scp096_me(conn, players, now);
            // The charge's box: the hub's position + offset, the box's reach as the radius.
            let charging = self.scp096.get(&conn).is_some_and(|s| s.is_charging());
            let pry_sphere = self
                .scp096
                .get(&conn)
                .and_then(|s| s.pry_gate())
                .map(|gate| {
                    (
                        add(gate.position, [0.0, PRY_DOOR_KILL_HEIGHT, 0.0]),
                        PRY_DOOR_KILL_RADIUS,
                    )
                });
            let sphere = if charging {
                let yaw_rot = crate::geometry::yaw_rotation(me.camera.yaw);
                let center = add(me.position, rotate(yaw_rot, p.charge_offset));
                let reach = crate::geometry::length(p.charge_extents);
                Some((center, reach))
            } else {
                pry_sphere
            };
            let targets = self.scp096_targets(conn, players, now, sphere);
            let destructibles =
                sphere.map_or_else(Vec::new, |(c, r)| self.scp096_destructibles(c, r));
            let Some(mut s) = self.scp096.remove(&conn) else {
                continue;
            };
            let actions = s.update(
                &p,
                &self.scp096_context(now),
                &me,
                &targets,
                &destructibles,
                dt,
            );
            self.scp096.insert(conn, s);
            for a in actions {
                logs.extend(self.run_scp096_action(conn, a, players, world, server, now));
            }
        }
        logs
    }

    /// `StareCommand.ShyStare`: `Scp096RageCycleAbility.ServerTryEnableInput`.
    pub fn scp096_try_enable_input(
        &mut self,
        conn: ConnectionId,
        duration: f64,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let Some(p) = self.scp096_params.clone() else {
            return false;
        };
        let Some(state) = self.scp096.get_mut(&conn) else {
            return false;
        };
        let actions = state.server_try_enable_input(&p, duration, now);
        for a in actions {
            self.run_scp096_action(conn, a, players, world, server, now);
        }
        true
    }

    /// `AbilityCooldownReset` for SCP-096: clear the charge cooldown and send its
    /// confirmation (`UpdateCooldown`).
    pub fn scp096_charge_cooldown_reset(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let Some(p) = self.scp096_params.clone() else {
            return false;
        };
        let Some(state) = self.scp096.get_mut(&conn) else {
            return false;
        };
        let actions = state.charge_cooldown_reset_actions(&p, now);
        for a in actions {
            self.run_scp096_action(conn, a, players, world, server, now);
        }
        true
    }

    /// `StateCommand` (`096state`): `RageState` and `AbilityState` by name.
    pub fn scp096_state(&self, conn: ConnectionId) -> Option<(&'static str, &'static str)> {
        self.scp096
            .get(&conn)
            .map(|s| (s.rage_name(), s.ability_name()))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_scp096_action(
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
            Action::Damage {
                target,
                damage,
                attack_type,
                concussion,
            } => {
                let Some(attacker) = self.attacker(owner, players) else {
                    return Vec::new();
                };
                let handler = DamageHandler::scp096(attacker, damage, attack_type);
                let (outcome, _) =
                    self.deal_damage(target, handler, Some(owner), players, world, server, now);
                if concussion > 0.0 {
                    self.effects.enable(
                        target,
                        Effect::Concussed,
                        concussion,
                        self.simulation_now,
                        players,
                        world,
                    );
                }
                if outcome == Outcome::Death {
                    if let Some(s) = self.scp096.get_mut(&owner) {
                        s.mark_lethal();
                    }
                    vec![format!(
                        "connection {target} was killed by SCP-096 (connection {owner})"
                    )]
                } else {
                    Vec::new()
                }
            }
            Action::DamageDestructible {
                net_id,
                damage,
                is_window,
            } => {
                if is_window {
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
            Action::PryGate { gate } => {
                let key = (gate.net_id, usize::from(gate.component));
                // The door's own acceptance is checked against this frame's snapshot, and the
                // snapshot is consumed so two 096s cannot pry one door on the same frame.
                let Some(cached) = self.pry_gates.get_mut(&key) else {
                    return Vec::new();
                };
                if !cached.can_pry {
                    return Vec::new();
                }
                cached.can_pry = false;
                self.pending_door_ops
                    .push(crate::doors::DoorOp::PryGate { door: key });
                let Some(p) = self.scp096_params.clone() else {
                    return Vec::new();
                };
                let mut follow_up = Vec::new();
                if let Some(s) = self.scp096.get_mut(&owner) {
                    s.confirm_pry_gate(&p, gate, now, &mut follow_up);
                }
                let mut logs = vec![format!("connection {owner} pried gate {}", gate.net_id)];
                for a in follow_up {
                    logs.extend(self.run_scp096_action(owner, a, players, world, server, now));
                }
                logs
            }
            Action::Hitmarker => {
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
            Action::BlockShield(blocked) => {
                if blocked {
                    self.scp096_shield_blocked.insert(owner);
                } else {
                    self.scp096_shield_blocked.remove(&owner);
                }
                Vec::new()
            }
        }
    }

    /// `Scp096TargetsTracker.AddTargetOnDamage`: an attacker becomes a target.
    pub(crate) fn on_scp096_damaged(
        &mut self,
        victim: ConnectionId,
        attacker: Option<ConnectionId>,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(attacker) = attacker.filter(|&a| a != victim) else {
            return;
        };
        let Some(p) = self.scp096_params.clone() else {
            return;
        };
        let Some(mut s) = self.scp096.remove(&victim) else {
            return;
        };
        let mut out = Vec::new();
        s.on_damaged_by(&p, &self.scp096_context(now), attacker, &mut out);
        // The target list goes out with the attacker in it (the next update would too).
        let viewers = self.scp096_targets(victim, players, now, None);
        out.push(s.targets_rpc_for(&p, &viewers));
        self.scp096.insert(victim, s);
        for a in out {
            self.run_scp096_action(victim, a, players, world, server, now);
        }
    }
}

/// The attack's detection sphere from the command's claimed position and camera rotation.
fn attack_sphere(
    payload: &[u8],
    waypoints: &crate::waypoints::Waypoints,
    me: &Me,
    p: &scp096::Scp096Params,
) -> Option<(Vec3, f32)> {
    let mut r = mirror_proto::NetworkReader::new(payload);
    let position = RelativePosition::read(&mut r).ok()?;
    let q = [
        r.read_f32().ok()?,
        r.read_f32().ok()?,
        r.read_f32().ok()?,
        r.read_f32().ok()?,
    ];
    let rotation = crate::geometry::normalize_quaternion(q);
    let forward = normalized(rotate(rotation, [0.0, 0.0, 1.0]));
    let claimed = waypoints.world(&position);
    let owner_position = me.recent.closest_point(claimed);
    let camera = add(
        owner_position,
        [0.0, me.camera.position[1] - me.position[1], 0.0],
    );
    Some((
        add(camera, scale(forward, p.sphere_offset)),
        p.sphere_radius,
    ))
}
