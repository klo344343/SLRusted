//! `Session` integration for SCP-953: slash/pounce detection against hitbox models, the
//! grapple drag and fate replication, disguise application (loadout, stolen identity),
//! essence stat sync and the motor speed/jump hooks.

use mirror_proto::{NetworkReader, NetworkWriter, ReadError, pack};
use sl_net::world::{HOST_CONNECTION, World};
use sl_net::{ConnectionId, MirrorServer};

use super::{Log, Session};
use crate::damage::{DamageHandler, Kind, Outcome};
use crate::effects::Effect;
use crate::geometry::{Vec3, add, normalized, rotate, scale, sqr_distance, sub};
use crate::motor::Speeds;
use crate::players::Players;
use crate::roles::role;
use crate::scp173::Recipients;
use crate::scp939::{Context, Destructible, Me};
use crate::scp953::{self, Action, Identity, Target953};
use crate::subroutines::SubroutineMessage;
use crate::waypoints::RelativePosition;

/// `ItemFlags.Lethal` bit (`IsHumanArmed`).
const ITEM_FLAG_LETHAL: u32 = 1;
/// `ItemFlags.SpecialWeapon | Throwable | Scp` (`Scp953Utils.ValidateItemTypeForPickup`).
const PICKUP_BLACKLIST: u32 = 16 | 64 | 32;
/// `ItemRarity.Unique` (grabbable rarities are below it).
const MAX_GRABBABLE_RARITY: i32 = 2;

/// `Scp953GrapplePhysicsSynchronizer.SimulatorSpawnMessage`.
const SIMULATOR_SPAWN_MESSAGE: &str =
    "PlayerRoles.PlayableScps.Scp953.Scp953GrapplePhysicsSynchronizer+SimulatorSpawnMessage";
/// `Scp953GrapplePhysicsSynchronizer.FateChangedMessage`.
const FATE_CHANGED_MESSAGE: &str =
    "PlayerRoles.PlayableScps.Scp953.Scp953GrapplePhysicsSynchronizer+FateChangedMessage";
/// `Scp953GrapplePhysicsSynchronizer.NewConnectionSpawnMessage`.
const NEW_CONNECTION_SPAWN_MESSAGE: &str =
    "PlayerRoles.PlayableScps.Scp953.Scp953GrapplePhysicsSynchronizer+NewConnectionSpawnMessage";

#[derive(Debug)]
pub(super) struct DepartedGrapple {
    grapple: scp953::GrappleState,
    victim_net_id: Option<u32>,
    attacker: crate::damage::Attacker,
}

impl Session {
    /// World transform of a live or frozen grapple root.
    pub fn scp953_simulator_root(&self, serial: u16) -> Option<(Vec3, [f32; 4])> {
        self.scp953_simulators.get(&serial)?.root()
    }

    pub(super) fn simulate_scp953(&mut self, now: f64, elapsed: f64) {
        if self.scp953_simulators.is_empty() {
            return;
        }
        let mut simulators = std::mem::take(&mut self.scp953_simulators);
        if let Some(prefab) = &self.scp953_pb2_prefab {
            for (&serial, sim) in &mut simulators {
                let attachment = sim.owner.and_then(|owner| {
                    let scp = self.scp953.get(&owner)?;
                    if scp.grapple.as_ref()?.serial != serial
                        || !scp.fully_revealed(self.scp953_params.as_ref()?, now)
                        || self.roles.get(&owner)?.role != role::SCP_953
                    {
                        return None;
                    }
                    let state = self.role_with_live_yaw(owner);
                    prefab.attachment(
                        scp953::pb2_pose::Pose {
                            position: state.position,
                            rotation: crate::geometry::yaw_rotation(state.yaw),
                        },
                        self.scale(owner),
                        self.model_root_offset(owner, role::SCP_953),
                    )
                });
                sim.simulate_pb2(prefab, attachment, elapsed);
            }
        } else if let Some(prefab) = &self.scp953_prefab
            && let Some(map) = self.physics.as_ref().and_then(|p| p.dynamics())
        {
            for (&serial, sim) in &mut simulators {
                let actor = sim.owner.and_then(|owner| {
                    let grapple = self.scp953.get(&owner)?.grapple.as_ref()?;
                    if grapple.serial != serial {
                        return None;
                    }
                    let state = self.role_with_live_yaw(owner);
                    Some((state.position, crate::geometry::yaw_rotation(state.yaw)))
                });
                sim.simulate(prefab, map, actor, elapsed);
            }
        }
        self.scp953_simulators = simulators;
    }

    fn scp953_context(&self, now: f64) -> Context<'_> {
        Context {
            waypoints: &self.waypoints,
            collisions: self.physics.as_ref().map(crate::scp939::Collisions::new),
            now,
            simulation_now: self.simulation_now,
        }
    }

    fn scp953_me(&self, conn: ConnectionId, players: &Players, now: f64) -> Me {
        let state = self.roles.get(&conn).copied().unwrap_or_default();
        let health = self.health.get(&conn);
        Me {
            conn,
            player_id: players.get(conn).map_or(0, |h| h.player_id),
            position: state.position,
            camera: self.camera(conn, &state),
            grounded: self.fpc.get(&conn).is_none_or(|f| f.grounded),
            yaw: self.view_yaw(conn, state.yaw),
            recent: self.recent_bounds(conn, state.position, 0.1, now),
            health: health.map_or(0.0, |h| h.health),
            hume_shield: health.map_or(0.0, |h| h.hume_shield),
            max_health: health.map_or(0.0, |h| h.max_health),
        }
    }

    /// The hitbox role whose model a player currently presents (a disguised SCP-953
    /// presents its disguise's model).
    fn scp953_presented_role(&self, conn: ConnectionId, now: f64) -> i8 {
        let state = self.roles.get(&conn).copied().unwrap_or_default();
        if state.role == role::SCP_953
            && let (Some(p), Some(s)) = (&self.scp953_params, self.scp953.get(&conn))
            && s.fully_disguised(p, now)
            && let Some(d) = p.disguise(s.disguise)
            && d.target_role >= 0
        {
            return d.target_role as i8;
        }
        state.role
    }

    /// Every other player as SCP-953's abilities see them. `sphere` is the slash
    /// detection sphere (for the hitbox overlap), else `None`.
    fn scp953_targets(
        &self,
        owner: ConnectionId,
        players: &Players,
        now: f64,
        sphere: Option<(Vec3, f32)>,
    ) -> Vec<Target953> {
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
            let presented = self.scp953_presented_role(conn, now);
            let stats = self.spawnpoints.stats(presented as i32);
            let (radius, height) = stats.map_or((0.36, 1.8), |s| (s.radius, s.height));
            let yaw = self.view_yaw(conn, state.yaw);
            let hitbox_hit = match (sphere, self.spawnpoints.model(presented as i32)) {
                (Some((center, radius)), Some(model)) => !model
                    .overlap_sphere(
                        state.position,
                        yaw,
                        self.scale(conn),
                        center,
                        radius,
                        self.hitbox_capsule_scale(conn, state.role),
                        self.model_root_offset(conn, state.role),
                    )
                    .is_empty(),
                (Some((center, radius)), None) => {
                    sqr_distance(center, state.position) <= (radius + height * 0.5).powi(2)
                }
                _ => false,
            };
            let armed = self.inventories.as_ref().is_some_and(|inv| {
                inv.items(conn)
                    .iter()
                    .any(|&(_, t)| inv.tier_flags(t) & ITEM_FLAG_LETHAL != 0)
            });
            out.push(Target953 {
                conn,
                player_id: handle.player_id,
                team,
                fpc: self.fpc.contains_key(&conn),
                alive: state.is_alive(),
                position: state.position,
                yaw,
                radius,
                height,
                hitbox_hit,
                recent: self.recent_bounds(conn, state.position, 0.1, now),
                hexed: self
                    .effects
                    .active(conn, Effect::Hexed, self.simulation_now),
                armed,
            });
        }
        out
    }

    fn scp953_destructibles(&self, center: Vec3, radius: f32) -> Vec<Destructible> {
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

    /// The slash detection sphere from the command's claimed position/rotation.
    fn scp953_slash_sphere(
        &self,
        payload: &[u8],
        me: &Me,
        detection: (f32, f32),
    ) -> Option<(Vec3, f32)> {
        let mut r = NetworkReader::new(payload);
        let position = RelativePosition::read(&mut r).ok()?;
        if position.waypoint == 0 {
            return None;
        }
        let rotation = crate::geometry::read_low_precision_quaternion(&mut r).ok()?;
        let forward = normalized(rotate(rotation, [0.0, 0.0, 1.0]));
        let claimed = self.waypoints.world(&position);
        let owner_position = me.recent.closest_point(claimed);
        let camera = add(
            owner_position,
            [0.0, me.camera.position[1] - me.position[1], 0.0],
        );
        Some((add(camera, scale(forward, detection.1)), detection.0))
    }

    /// `SubroutineMessage.ServerApplyTrigger` for SCP-953's subroutines.
    pub(crate) fn on_scp953_subroutine(
        &mut self,
        conn: ConnectionId,
        msg: &SubroutineMessage,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<Vec<Log>, ReadError> {
        let Some(p) = self.scp953_params.clone() else {
            return Ok(Vec::new());
        };
        let Some(mut s) = self.scp953.remove(&conn) else {
            return Ok(Vec::new());
        };
        let me = self.scp953_me(conn, players, now);
        let sphere = if msg.index == p.slash {
            let (radius, offset, _) = s.slash_detection(&p, now);
            self.scp953_slash_sphere(&msg.payload, &me, (radius, offset))
        } else {
            None
        };
        let mut targets = self.scp953_targets(conn, players, now, sphere);
        let pb2_remote_grapple =
            msg.index == p.grapple && self.scp953_pb2_prefab.is_some() && !players.is_dummy(conn);
        if pb2_remote_grapple {
            for target in &mut targets {
                target.recent = self.recent_bounds(
                    target.conn,
                    target.position,
                    scp953::PB2_GRAPPLE_TARGET_HISTORY,
                    now,
                );
            }
        }
        let destructibles = sphere.map_or_else(Vec::new, |(c, r)| self.scp953_destructibles(c, r));
        // Allocate the next grapple simulator serial while charging (native:
        // `Scp953GrappleHandler.Update` in the Charging state).
        let mut pre_actions = Vec::new();
        if s.pounce_state == scp953::pounce_state::CHARGING && s.next_serial.is_none() {
            self.scp953_serial_clock = self.scp953_serial_clock.wrapping_add(1).max(1);
            let serial = self.scp953_serial_clock;
            s.next_serial = Some(serial);
            let mut w = NetworkWriter::new();
            w.write_u8(scp953::grapple_request::NEXT_SIMULATOR_SERIAL)
                .write_u16(serial);
            pre_actions.push(Action::Rpc {
                index: p.grapple,
                payload: w.into_bytes(),
                to: Recipients::Only(vec![conn]),
            });
        }
        let mut out = Vec::new();
        let context = self.scp953_context(now);
        let result = if pb2_remote_grapple {
            s.on_pb2_grapple_command(&p, &context, &msg.payload, &me, &targets, &mut out)
        } else {
            s.on_command(
                &p,
                &context,
                msg.index,
                &msg.payload,
                &me,
                &targets,
                &destructibles,
                &mut out,
            )
        };
        if pb2_remote_grapple
            && super::scp_trace()
            && matches!(
                msg.payload.first(),
                Some(&scp953::grapple_request::HIT_REGULAR | &scp953::grapple_request::HIT_GRAPPLE)
            )
        {
            let reply = out.iter().find_map(|action| match action {
                Action::Rpc { index, payload, .. } if *index == p.grapple => payload.first(),
                _ => None,
            });
            eprintln!(
                "SCP-953 PB2 contact conn={conn} request={:?} pounce={} grapple={} reply={reply:?}",
                msg.payload.first(),
                s.pounce_state,
                s.grapple_victim().is_some(),
            );
        }
        self.scp953.insert(conn, s);
        let mut logs = Vec::new();
        for a in pre_actions {
            logs.extend(self.run_scp953_action(conn, a, players, world, server, now));
        }
        for a in out {
            logs.extend(self.run_scp953_action(conn, a, players, world, server, now));
        }
        result.map(|()| logs)
    }

    /// Every SCP-953's frame update.
    pub(crate) fn update_scp953(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        dt: f32,
    ) -> Vec<Log> {
        let Some(p) = self.scp953_params.clone() else {
            return Vec::new();
        };
        self.scp953_finish_pending_gone(players, world, server, now);
        let round_elapsed = self.started_at.map_or(0.0, |t| now - t);
        let mut logs = Vec::new();
        let owners: Vec<ConnectionId> = self.scp953.keys().copied().collect();
        for conn in owners {
            let me = self.scp953_me(conn, players, now);
            let pouncing = self.scp953.get(&conn).is_some_and(|s| s.is_pouncing());
            // PB2 Scp953Motor.IsControllable: a remote owner's client predicts
            // the player hit; only a server dummy selects it on this tick.
            // Keep the legacy overlap policy for the older rigidbody profile.
            let detect_player_hit =
                pouncing && (self.scp953_pb2_prefab.is_none() || players.is_dummy(conn));
            let sphere = if detect_player_hit {
                let prev = self.scp953[&conn].pounce_prev_pos;
                Some((
                    scale(add(prev, me.position), 0.5),
                    scp953::POUNCE_OVERLAP_RADIUS,
                ))
            } else {
                None
            };
            let targets = self.scp953_targets(conn, players, now, sphere);
            let Some(mut s) = self.scp953.remove(&conn) else {
                continue;
            };
            // Serial allocation while charging (native `Update`).
            let mut pre = Vec::new();
            if s.pounce_state == scp953::pounce_state::CHARGING && s.next_serial.is_none() {
                self.scp953_serial_clock = self.scp953_serial_clock.wrapping_add(1).max(1);
                let serial = self.scp953_serial_clock;
                s.next_serial = Some(serial);
                let mut w = NetworkWriter::new();
                w.write_u8(scp953::grapple_request::NEXT_SIMULATOR_SERIAL)
                    .write_u16(serial);
                pre.push(Action::Rpc {
                    index: p.grapple,
                    payload: w.into_bytes(),
                    to: Recipients::Only(vec![conn]),
                });
            }
            // The server still handles breakable glass during any pounce.
            if pouncing {
                let midpoint = scale(add(s.pounce_prev_pos, me.position), 0.5);
                let destructibles =
                    self.scp953_destructibles(midpoint, scp953::POUNCE_OVERLAP_RADIUS + 0.5);
                for d in &destructibles {
                    if d.is_window {
                        pre.push(Action::DamageDestructible {
                            net_id: d.net_id,
                            damage: f32::INFINITY,
                            is_window: true,
                        });
                    }
                }
            }
            let mut newly_grappled = false;
            if detect_player_hit {
                let mut hit: Option<Target953> = None;
                let mut best = f32::MAX;
                for t in &targets {
                    if !t.fpc || !t.alive || t.team == 0 || !t.hitbox_hit {
                        continue;
                    }
                    let v = sub(t.position, me.position);
                    if v[0] * v[0] + v[2] * v[2] < 0.4 {
                        continue;
                    }
                    let d2 = sqr_distance(t.position, me.position);
                    if d2 < best {
                        best = d2;
                        hit = Some(t.clone());
                    }
                }
                if let Some(victim) = hit {
                    let serial = s.next_serial.unwrap_or_else(|| {
                        self.scp953_serial_clock = self.scp953_serial_clock.wrapping_add(1).max(1);
                        self.scp953_serial_clock
                    });
                    let ctx = self.scp953_context(now);
                    newly_grappled =
                        s.process_pounce_hit(&p, &ctx, &me, &victim, true, serial, &mut pre);
                }
            }
            s.pounce_prev_pos = me.position;
            let mut out = Vec::new();
            s.update_with_essence_override(
                &p,
                &self.scp953_context(now),
                &me,
                &targets,
                round_elapsed,
                dt,
                self.scp953_admin_infinite_essence,
                &mut out,
            );
            // Essence stat sync on integer change (`EssenceStat.CheckDirty`).
            let floor = s.essence.floor() as i32;
            let essence_floor_changed = floor != s.sent_essence;
            s.sent_essence = floor;
            self.scp953.insert(conn, s);
            if essence_floor_changed && let Some(net_id) = players.get(conn).map(|h| h.net_id) {
                let cur = self.scp953[&conn].essence;
                let stat = crate::stats::essence_stat(cur, scp953::ESSENCE_MAX);
                self.send_current_stat(conn, net_id, &stat, server, now);
            }
            // Existing grapples track as before. A newly accepted motor-overlap
            // grapple must initialize at the victim's position before drag
            // overwrites it: GrappleInit drops their inventory and spawns the
            // simulator there, just as on the command path.
            if !newly_grappled {
                self.scp953_drag_victims(conn, players, world, server, now);
            }
            for a in pre {
                logs.extend(self.run_scp953_action(conn, a, players, world, server, now));
            }
            if newly_grappled {
                self.scp953_drag_victims(conn, players, world, server, now);
            }
            for a in out {
                logs.extend(self.run_scp953_action(conn, a, players, world, server, now));
            }
        }
        logs
    }

    /// `Scp953GrapplePhysicsSimulator.UpdateModelTracking` (server): the dragged
    /// victim's position is the attacker's.
    fn scp953_drag_victims(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        _world: &mut World,
        _server: &mut MirrorServer,
        _now: f64,
    ) {
        let Some(victim) = self.scp953.get(&conn).and_then(|s| s.grapple_victim()) else {
            return;
        };
        let Some(attacker_pos) = self.roles.get(&conn).map(|s| s.position) else {
            return;
        };
        if let Some(vstate) = self.roles.get_mut(&victim) {
            if !vstate.is_alive() {
                return;
            }
            // Grappled steers the POV on the client; it does not change MouseLook.
            vstate.position = attacker_pos;
        }
        let relative = self.waypoints.relative(attacker_pos);
        let previous_frame = self
            .motors
            .get(&victim)
            .and_then(|motor| motor.received())
            .map(|received| received.waypoint)
            .or_else(|| self.fpc.get(&victim).map(|state| state.position.waypoint));
        if let Some(fpc) = self.fpc.get_mut(&victim) {
            // `rot_h` is waypoint-relative (`FpcMouseLook.GetSyncValues`): crossing into a
            // rotated frame must re-encode the same world yaw, as `teleport` does,
            // or `view_yaw` resolves the stale value in the new frame.
            if let Some(previous_frame) = previous_frame.filter(|&id| id != relative.waypoint) {
                let yaw = self
                    .waypoints
                    .world_yaw(previous_frame, fpc.rot_h as f32 / 65535.0 * 360.0);
                fpc.rot_h = crate::roles::sync_horizontal(
                    self.waypoints.relative_yaw(relative.waypoint, yaw),
                );
            }
            fpc.position = relative;
        }
        if let Some(motor) = self.motors.get_mut(&victim) {
            motor.set_received(Some(relative));
            motor.zero_vertical_velocity();
        }
        let _ = players;
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_scp953_action(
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
            Action::ViewRpc { index, payload } => {
                if let Some(handle) = players.get(owner) {
                    let viewers = self
                        .order
                        .iter()
                        .copied()
                        .filter(|&c| c == owner || self.spectating.is_spectating(c, handle.net_id))
                        .collect();
                    self.send_subroutine(
                        owner,
                        index,
                        payload,
                        &Recipients::Only(viewers),
                        players,
                        server,
                        now,
                    );
                }
                Vec::new()
            }
            Action::DisguiseRpc { index, payload } => {
                // The native OnDisguiseChanged swaps the controller and calls
                // OnModelApplied before the disguise RPC is enqueued.
                if let Some(handle) = players.get(owner) {
                    self.apply_scp953_teammate_outline(owner, handle.net_id, world, server, now);
                }
                self.send_subroutine(
                    owner,
                    index,
                    payload,
                    &Recipients::All,
                    players,
                    server,
                    now,
                );
                Vec::new()
            }
            Action::Damage {
                target,
                damage,
                damage_type,
                hit_position,
                zombie,
            } => {
                let Some(attacker) = self.attacker(owner, players) else {
                    return Vec::new();
                };
                let handler = if zombie {
                    DamageHandler::scp049(attacker, damage, crate::damage::scp049_attack::SCP049_2)
                } else {
                    DamageHandler::scp953(attacker, damage, damage_type, hit_position)
                };
                let (outcome, _) =
                    self.deal_damage(target, handler, Some(owner), players, world, server, now);
                if damage_type == crate::damage::scp953_damage::SLASH
                    && matches!(outcome, Outcome::Damaged { .. } | Outcome::Death)
                    && let Some(s) = self.scp953.get_mut(&owner)
                {
                    s.note_slash_damage(target, now);
                }
                if outcome == Outcome::Death {
                    if damage_type == crate::damage::scp953_damage::POUNCE
                        && let Some(s) = self.scp953.get_mut(&owner)
                    {
                        s.on_pounce_kill(now);
                    }
                    vec![format!(
                        "connection {target} was killed by SCP-953 (connection {owner})"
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
                            damage_type: crate::doors::damage_type::WEAPON,
                        });
                }
                Vec::new()
            }
            Action::Hitmarker(size) => {
                let mut w = NetworkWriter::new();
                crate::damage::write_hitmarker(&mut w, size);
                let packed = pack(self.network.hitmarker_id, w.as_bytes());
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
            Action::EnableEffect {
                target,
                effect,
                duration,
            } => {
                self.effects.enable(
                    target,
                    effect,
                    duration,
                    self.simulation_now,
                    players,
                    world,
                );
                Vec::new()
            }
            Action::HumeGain(amount) => {
                if let Some(role) = self.roles.get(&owner).map(|s| s.role) {
                    let max = self
                        .health
                        .get(&owner)
                        .and_then(|h| self.scp_shield_max(role, h));
                    if let (Some(h), Some(max)) = (self.health.get_mut(&owner), max) {
                        h.hume_shield = (h.hume_shield + amount).min(max);
                        self.send_health(owner, players, server, now);
                    }
                }
                Vec::new()
            }
            Action::FateChanged {
                serial,
                fate,
                victim,
            } => {
                if let Some(g) = self
                    .scp953
                    .get_mut(&owner)
                    .and_then(|s| s.take_terminal_grapple(serial, victim, fate))
                {
                    self.scp953_send_fate(serial, fate, g.ragdoll_serial, server, now);
                    // Terminal damage may be vetoed, leaving the victim alive. Release the
                    // indefinite interaction marker only when the consumed grapple no longer
                    // has another active or queued owner for this current victim.
                    if let Some(player) = players.get(victim)
                        && !self
                            .scp953
                            .values()
                            .any(|state| state.grapple_victim() == Some(victim))
                        && !self.scp953_pending_gone.iter().any(|pending| {
                            pending.grapple.victim == victim
                                && pending.victim_net_id == Some(player.net_id)
                        })
                    {
                        self.effects
                            .disable(victim, Effect::Grappled, players, world);
                    }
                }
                Vec::new()
            }
            Action::DropSelfInventory => {
                if let Some(position) = self.roles.get(&owner).map(|s| s.position) {
                    self.drop_items_at(
                        owner,
                        position,
                        players,
                        world,
                        server,
                        now,
                        crate::inventory::item_event::DROP_OTHER,
                    );
                }
                Vec::new()
            }
            Action::GrantLoadout(role) => {
                if let Some(inventories) = &mut self.inventories {
                    inventories.grant_loadout(owner, role as i8, players, world, server, now);
                }
                Vec::new()
            }
            Action::GrappleInit { victim } => {
                self.scp953_grapple_init(owner, victim, players, world, server, now);
                self.scp953_voice_grapple(owner, players, server, now);
                Vec::new()
            }
            Action::ApplyDisguise {
                index,
                request_type,
                identity,
                grapple_pickups,
                first,
            } => {
                let identity = identity.or_else(|| {
                    self.scp953_resolve_identity(owner, index, request_type, players, now)
                });
                let p = self.scp953_params.clone();
                if let (Some(p), Some(mut s)) = (p, self.scp953.remove(&owner)) {
                    let mut out = Vec::new();
                    s.apply_disguise_resolved(
                        &p,
                        index,
                        request_type,
                        identity,
                        first,
                        now,
                        &mut out,
                    );
                    let applied = out.iter().any(|a| matches!(a, Action::DisguiseRpc { .. }));
                    self.scp953.insert(owner, s);
                    let mut logs = Vec::new();
                    for a in out {
                        logs.extend(self.run_scp953_action(owner, a, players, world, server, now));
                    }
                    // The matching completed victim-disguise handoff survives
                    // terminal fate. Only a real disguise application may collect it.
                    if !applied {
                        return logs;
                    }
                    for net_id in grapple_pickups {
                        if world.get(net_id).is_none() {
                            continue;
                        }
                        let Some(item) = self.searches.pickup_item(net_id) else {
                            continue;
                        };
                        let Some(serial) = self.searches.pickup_serial(net_id) else {
                            continue;
                        };
                        let valid = self.inventories.as_ref().is_some_and(|inv| {
                            inv.rarity(item) < MAX_GRABBABLE_RARITY
                                && inv.tier_flags(item) & PICKUP_BLACKLIST == 0
                        });
                        if valid
                            && let Some(inv) = &mut self.inventories
                            && inv.collect(owner, serial, item, players, world, server, now)
                        {
                            self.searches.recover_scp1576_horn(net_id, inv, world);
                            self.searches.remove_tracked(net_id);
                            world.destroy(server, net_id, now);
                        }
                    }
                    logs
                } else {
                    Vec::new()
                }
            }
        }
    }

    pub(crate) fn admin_grapple(
        &mut self,
        victim: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<(), &'static str> {
        let target = self
            .roles
            .get(&victim)
            .filter(|role| role.is_alive() && crate::roles::is_human(role.role))
            .filter(|_| self.fpc.contains_key(&victim) && players.get(victim).is_some())
            .filter(|_| !self.scp953_grappled(victim))
            .ok_or("Provided target is not grapple-able.")?;
        let params = self
            .scp953_params
            .clone()
            .ok_or("SCP-953 is unavailable in this round.")?;
        let owner = self
            .order
            .iter()
            .copied()
            .filter(|&conn| players.is_dummy(conn))
            .filter_map(|conn| {
                let state = self.scp953.get(&conn)?;
                let role = self.roles.get(&conn)?;
                (role.is_alive()
                    && state.hunting_fully(&params)
                    && state.pounce_state == scp953::pounce_state::CHARGING
                    && state.grapple.is_none())
                .then(|| (conn, sqr_distance(role.position, target.position)))
            })
            .min_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(conn, _)| conn)
            .ok_or("No nearby dummy SCP-953s charging in fox hunt found.")?;
        let state = self.scp953.get_mut(&owner).expect("selected live dummy");
        let serial = state.next_serial.unwrap_or_else(|| {
            self.scp953_serial_clock = self.scp953_serial_clock.wrapping_add(1).max(1);
            self.scp953_serial_clock
        });
        let mut actions = Vec::new();
        state.start_grapple(&params, owner, victim, serial, &mut actions);
        for action in actions {
            self.run_scp953_action(owner, action, players, world, server, now);
        }
        Ok(())
    }

    /// `Scp953GrappleHandler.ServerInitializeGrapple`: drop everything, grapple the
    /// victim, spawn the simulator sync.
    fn scp953_grapple_init(
        &mut self,
        owner: ConnectionId,
        victim: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let (vpos, victim_role, victim_team, victim_nick, victim_unit) = {
            let state = self.roles.get(&victim).copied().unwrap_or_default();
            let team = self.spawnpoints.team(state.role as i32).unwrap_or(6);
            let nick = self.nicknames.get(&victim).cloned().unwrap_or_default();
            (state.position, state.role, team, nick, state.unit_name_id)
        };
        let dropped = self.drop_items_at(
            victim,
            vpos,
            players,
            world,
            server,
            now,
            crate::inventory::item_event::DROP_DEATH,
        );
        self.effects.enable_until_disabled(
            victim,
            Effect::Grappled,
            self.simulation_now,
            players,
            world,
        );
        let serial = match self.scp953.get_mut(&owner) {
            Some(s) => match s.grapple.as_mut() {
                Some(g) => {
                    g.dropped = dropped;
                    g.victim_role = i32::from(victim_role);
                    g.victim_team = victim_team;
                    g.victim_nickname = victim_nick;
                    g.victim_unit = victim_unit;
                    g.serial
                }
                None => 0,
            },
            None => 0,
        };
        let attacker_net = players.get(owner).map_or(0, |h| h.net_id);
        let victim_net = players.get(victim).map_or(0, |h| h.net_id);
        // The legacy rig starts at the victim; PB2 instantiates the authored Animator root.
        self.scp953_simulators.remove(&serial);
        if let Some(prefab) = &self.scp953_pb2_prefab {
            self.scp953_simulators
                .insert(serial, scp953::physics::Simulator::spawn_pb2(prefab, owner));
        } else if let Some(prefab) = &self.scp953_prefab
            && let Some(map) = self.physics.as_ref()
            && let Some(sim) = scp953::physics::Simulator::spawn(
                prefab,
                map,
                owner,
                vpos,
                crate::geometry::yaw_rotation(self.role_with_live_yaw(owner).yaw),
                self.simulation_now,
            )
        {
            self.scp953_simulators.insert(serial, sim);
        }
        // `SimulatorSpawnMessage` to every ready client (the attacker's own client
        // skips it in `ClientProcessMessage`).
        let mut w = NetworkWriter::new();
        w.write_u32(attacker_net)
            .write_u32(victim_net)
            .write_u16(serial);
        let packed = pack(
            mirror_proto::message_id(SIMULATOR_SPAWN_MESSAGE),
            w.as_bytes(),
        );
        for &receiver in &self.order {
            if receiver != HOST_CONNECTION && server.is_ready(receiver) {
                server.send_packed(receiver, &packed, sl_net::server::RELIABLE, now);
            }
        }
    }

    /// `Grappled` interaction block (`BlockedInteraction.All`): the victim cannot
    /// act while dragged.
    pub(super) fn scp953_grappled(&self, conn: ConnectionId) -> bool {
        self.effects
            .active(conn, Effect::Grappled, self.simulation_now)
    }

    /// `Scp953InventoryAbility`: open-inventory/grab blocked while the current
    /// disguise has no inventory (reveal form and SCP disguises).
    pub(super) fn scp953_inventory_blocked(&self, conn: ConnectionId) -> bool {
        if !self
            .roles
            .get(&conn)
            .is_some_and(|r| r.role == role::SCP_953)
        {
            return false;
        }
        let (Some(p), Some(s)) = (&self.scp953_params, self.scp953.get(&conn)) else {
            return true;
        };
        !p.disguise(s.disguise)
            .is_some_and(|d| scp953::disguise_inventory_enabled(p, d))
    }

    /// Resolves the stolen identity for a disguise application
    /// (`Scp953DisguiseController.ServerSaveCustomDisguiseData`): the matching
    /// alive player's footprint, else the owner's own.
    fn scp953_resolve_identity(
        &self,
        owner: ConnectionId,
        index: usize,
        _request_type: u8,
        players: &Players,
        _now: f64,
    ) -> Option<Identity> {
        let p = self.scp953_params.as_ref()?;
        let disguise = p.disguise(index)?;
        let footprint = |conn: ConnectionId| -> Option<Identity> {
            let state = self.roles.get(&conn)?;
            Some(Identity {
                role: i32::from(state.role),
                nickname: self.nicknames.get(&conn).cloned().unwrap_or_default(),
                unit: state.unit_name_id,
            })
        };
        if disguise.target_role >= 0 {
            for &conn in &self.order {
                if conn == owner || conn == HOST_CONNECTION {
                    continue;
                }
                if let Some(state) = self.roles.get(&conn)
                    && state.is_alive()
                    && i32::from(state.role) == disguise.target_role
                {
                    return footprint(conn);
                }
            }
        }
        let _ = players;
        footprint(owner)
    }

    /// `Scp953EssenceController.OnDamaged` + kill-assist/expiration tracking hooks.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_scp953_damaged(
        &mut self,
        victim: ConnectionId,
        attacker: Option<ConnectionId>,
        total_damage: f32,
        standard: bool,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(p) = self.scp953_params.clone() else {
            return;
        };
        // The victim is an SCP-953: essence conversion / drain cooldown.
        if let Some(s) = self.scp953.get_mut(&victim) {
            s.on_damaged(&p, total_damage, standard, now);
            if let Some(attacker_conn) = attacker
                && let Some(arole) = self.roles.get(&attacker_conn).map(|s| s.role)
            {
                s.note_damaged_by(i32::from(arole));
            }
        }
        let _ = (players, world, server);
    }

    /// Kill-assist + expiration dealt-role tracking on any death.
    pub(crate) fn on_scp953_victim_died(
        &mut self,
        victim: ConnectionId,
        attacker: Option<ConnectionId>,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(p) = self.scp953_params.clone() else {
            return;
        };
        let victim_hexed = self
            .effects
            .active(victim, Effect::Hexed, self.simulation_now);
        let victim_role = self.roles.get(&victim).map_or(0, |s| i32::from(s.role));
        let owners: Vec<ConnectionId> = self.scp953.keys().copied().collect();
        for owner in owners {
            let grant = {
                let Some(s) = self.scp953.get_mut(&owner) else {
                    continue;
                };
                if attacker == Some(owner) {
                    s.note_dealt_damage(victim_role);
                }
                if owner == victim {
                    continue;
                }
                let grant = s.kill_assist(&p, victim, victim_hexed, now);
                if let Some((essence_gain, _)) = grant {
                    s.add_essence(essence_gain, now);
                }
                grant
            };
            if let Some((_, hume_gain)) = grant {
                self.run_scp953_action(
                    owner,
                    Action::HumeGain(hume_gain),
                    players,
                    world,
                    server,
                    now,
                );
            }
        }
    }

    /// `Scp953Role.ProcessDamageHandler`: while not fully revealed, standard
    /// damage is scaled and the hitbox is forced to Body.
    pub(crate) fn scp953_process_damage(
        &self,
        victim: ConnectionId,
        handler: &mut DamageHandler,
        now: f64,
    ) {
        if handler.damage <= 0.0 || matches!(handler.kind, Kind::Universal { .. }) {
            return;
        }
        let (Some(p), Some(s)) = (&self.scp953_params, self.scp953.get(&victim)) else {
            return;
        };
        if s.fully_revealed(p, now) {
            return;
        }
        let round_elapsed = self.started_at.map_or(0.0, |t| now - t);
        let scale = if s.regen_allowed(p, now, round_elapsed) {
            p.disguised_damage_scale
        } else {
            p.round_start_disguised_damage_scale
        };
        handler.damage *= scale;
        match &mut handler.kind {
            Kind::Firearm { hitbox, .. } | Kind::CustomReasonFirearm { hitbox, .. } => {
                *hitbox = crate::damage::Hitbox::Body;
            }
            _ => {}
        }
    }

    /// RagdollManager.ServerOnRagdollCreated links the newly spawned body, not the
    /// most recent corpse with this (recyclable) player id.
    pub(super) fn scp953_grapple_ragdoll_created(
        &mut self,
        victim: ConnectionId,
        victim_net_id: u32,
        net_id: u32,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(info) = self.ragdolls.info(net_id) else {
            return;
        };
        if !self
            .ragdolls
            .prefab(info.role)
            .is_some_and(|(_, prefab)| prefab.script == "PlayerRoles.Ragdolls.AutoHumanRagdoll")
        {
            return;
        }
        // The simulator survives the attacker's departure through this callback.
        // Match the incarnation that actually died; a recycled connection or an old
        // corpse with the same player id must never receive this fate.
        let pending = self
            .scp953_pending_gone
            .iter_mut()
            .filter(|p| p.victim_net_id == Some(victim_net_id))
            .map(|p| &mut p.grapple);
        let Some(g) = self
            .scp953
            .values_mut()
            .filter_map(|s| s.grapple.as_mut())
            .chain(pending)
            .find(|g| g.victim == victim && g.fate_sent == scp953::fate::DRAGGED_ALIVE)
        else {
            return;
        };
        let (serial, ragdoll_serial) = (g.serial, info.serial);
        g.fate_sent = scp953::fate::DRAGGED_DEAD;
        g.ragdoll_serial = ragdoll_serial;
        self.scp953_send_fate(
            serial,
            scp953::fate::DRAGGED_DEAD,
            ragdoll_serial,
            server,
            now,
        );
    }

    /// Captures a grapple whose attacker died/left for the next update to finish
    /// (disconnect and role-change paths have no server/world in scope).
    pub(crate) fn scp953_queue_gone(&mut self, owner: ConnectionId, players: &Players) {
        if self
            .scp953
            .get(&owner)
            .and_then(|s| s.grapple.as_ref())
            .is_none()
        {
            return;
        }
        let Some(attacker) = self.attacker(owner, players) else {
            return;
        };
        let Some(grapple) = self.scp953.get_mut(&owner).and_then(|s| s.grapple.take()) else {
            return;
        };
        let victim_net_id = players.get(grapple.victim).map(|p| p.net_id);
        self.scp953_pending_gone.push_back(DepartedGrapple {
            grapple,
            victim_net_id,
            attacker,
        });
    }

    /// Disconnect variant: builds the footprint from the session's id maps
    /// (`on_disconnected` has no `Players` in scope).
    pub(crate) fn scp953_queue_gone_disconnect(
        &mut self,
        owner: ConnectionId,
        net_id: Option<u32>,
    ) {
        let Some(grapple) = self.scp953.get_mut(&owner).and_then(|s| s.grapple.take()) else {
            return;
        };
        let victim_net_id = self.scp079_net_ids.get(&grapple.victim).copied();
        let state = self.roles.get(&owner).copied().unwrap_or_default();
        let footprint = crate::damage::Attacker {
            net_id: net_id
                .or_else(|| self.scp079_net_ids.get(&owner).copied())
                .unwrap_or(0),
            player_id: self.scp079_player_ids.get(&owner).copied().unwrap_or(0),
            nickname: self.nicknames.get(&owner).cloned().unwrap_or_default(),
            role: state.role,
            unit_name_id: state.unit_name_id,
        };
        self.scp953_pending_gone.push_back(DepartedGrapple {
            grapple,
            victim_net_id,
            attacker: footprint,
        });
    }

    /// Match terminal FateChanged cleanup: do not release the shared interaction
    /// marker while another current owner still holds this victim. The front
    /// remains queued until synchronous departure damage completes.
    pub(super) fn scp953_release_pending_gone_marker(
        &mut self,
        players: &Players,
        world: &mut World,
    ) {
        let Some(p) = self.scp953_pending_gone.front() else {
            return;
        };
        let victim = p.grapple.victim;
        if p.victim_net_id.is_some()
            && p.victim_net_id == players.get(victim).map(|h| h.net_id)
            && !self
                .scp953
                .values()
                .any(|state| state.grapple_victim() == Some(victim))
            && !self.scp953_pending_gone.iter().skip(1).any(|pending| {
                pending.grapple.victim == victim && pending.victim_net_id == p.victim_net_id
            })
        {
            self.effects
                .disable(victim, Effect::Grappled, players, world);
        }
    }

    /// Drains queued attacker-gone grapples (`ServerHandleScp953Death`): the victim
    /// dies to the pounce handler and the fate becomes Abandoned.
    pub(super) fn scp953_finish_pending_gone(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        // Keep the front simulator accessible through synchronous damage: its actual
        // ragdoll creation event sets the serial and sends DraggedDead first. Only the
        // entries present at this tick's start are drained; fresh departures wait.
        for _ in 0..self.scp953_pending_gone.len() {
            self.scp953_release_pending_gone_marker(players, world);
            let Some(p) = self.scp953_pending_gone.front() else {
                break;
            };
            let victim = p.grapple.victim;
            let same_victim = p.victim_net_id.is_some()
                && p.victim_net_id == players.get(victim).map(|h| h.net_id);
            if same_victim && p.grapple.fate_sent == scp953::fate::DRAGGED_ALIVE {
                let handler = DamageHandler::scp953(
                    p.attacker.clone(),
                    -1.0,
                    crate::damage::scp953_damage::POUNCE,
                    RelativePosition::NONE,
                );
                self.deal_damage(victim, handler, None, players, world, server, now);
            }
            let p = self
                .scp953_pending_gone
                .pop_front()
                .expect("front simulator still pending");
            self.scp953_send_fate(
                p.grapple.serial,
                scp953::fate::ABANDONED,
                p.grapple.ragdoll_serial,
                server,
                now,
            );
        }
    }

    fn scp953_send_fate(
        &mut self,
        serial: u16,
        fate: u8,
        ragdoll_serial: u16,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if matches!(fate, scp953::fate::DISGUISED | scp953::fate::ABANDONED)
            && let Some(sim) = self.scp953_simulators.get_mut(&serial)
        {
            sim.finish_drag(fate);
        }
        let mut w = NetworkWriter::new();
        w.write_u16(serial).write_u8(fate);
        if matches!(
            fate,
            scp953::fate::DISGUISED | scp953::fate::ABANDONED | scp953::fate::DRAGGED_DEAD
        ) {
            w.write_u16(ragdoll_serial);
        }
        let packed = pack(mirror_proto::message_id(FATE_CHANGED_MESSAGE), w.as_bytes());
        for &receiver in &self.order {
            if receiver != HOST_CONNECTION && server.is_ready(receiver) {
                server.send_packed(receiver, &packed, sl_net::server::RELIABLE, now);
            }
        }
    }

    /// `Scp953MovementModule.Update` changes the sneak, walk and sprint speeds.
    /// The prefab's crouch and ordinary jump speeds remain attached to SCP-953.
    pub(super) fn scp953_speeds(&self, conn: ConnectionId) -> Option<Speeds> {
        let (p, s) = (self.scp953_params.as_ref()?, self.scp953.get(&conn)?);
        let disguise = p.disguise(s.disguise)?;
        let mut speeds = self.spawnpoints.stats(i32::from(role::SCP_953))?.speeds;
        if let Some(pkg) = &disguise.movement_package {
            speeds.sneak = pkg.sneak_speed;
            speeds.walk = pkg.walk_speed;
            speeds.sprint = pkg.sprint_speed;
        } else if let Some(st) = self.spawnpoints.stats(disguise.target_role) {
            speeds.sneak = st.speeds.sneak;
            speeds.walk = st.speeds.walk;
            speeds.sprint = st.speeds.sprint;
        }
        Some(speeds)
    }

    /// `Scp953MovementOverride.StaminaUsageOverride / DefaultUseRate` for the
    /// current disguise (1 when the package declares none).
    pub(super) fn scp953_stamina_multiplier(&self, conn: ConnectionId) -> f32 {
        let (Some(p), Some(s)) = (&self.scp953_params, self.scp953.get(&conn)) else {
            return 1.0;
        };
        let Some(disguise) = p.disguise(s.disguise) else {
            return 1.0;
        };
        let Some(pkg) = &disguise.movement_package else {
            return 1.0;
        };
        if pkg.stamina_usage_override > 0.0 {
            pkg.stamina_usage_override / self.config.stamina.use_rate.max(f32::MIN_POSITIVE)
        } else {
            1.0
        }
    }

    /// Rebuild the snapshot after RoleSyncInfoPack, using only live owners.
    /// The one-shot grapple collection is independent of role subroutines.
    pub(super) fn send_scp953_roles(
        &self,
        conn: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
        include_hunt: bool,
    ) {
        let Some(p) = &self.scp953_params else { return };
        if !server.is_ready(conn) || players.get(conn).is_none() {
            return;
        }
        let to = Recipients::Only(vec![conn]);
        for &owner in &self.order {
            let Some(s) = self.scp953.get(&owner) else {
                continue;
            };
            if !self
                .roles
                .get(&owner)
                .is_some_and(|r| r.role == role::SCP_953)
            {
                continue;
            }
            for (index, payload) in [
                (p.disguise_controller, s.disguise_rpc_payload()),
                (p.essence_controller, s.essence_rpc_payload()),
                (p.registry, s.registry_rpc_payload(p)),
            ] {
                self.send_subroutine(owner, index, payload, &to, players, server, now);
            }
            if include_hunt {
                self.send_subroutine(
                    owner,
                    p.fox_hunt,
                    s.fox_hunt_rpc_payload(),
                    &to,
                    players,
                    server,
                    now,
                );
            }
        }
    }

    /// Sends the SCP-953 sync RPCs to a newly ready client (disguise, fox hunt,
    /// essence last-standing, unlockables, grapple simulators).
    pub(super) fn send_scp953_late_join(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if self.scp953_params.is_none() {
            return;
        }
        // Native sends a single counted collection on PlayerAdded, not one packet per
        // SCP. A repeated Ready for the same hub is not another PlayerAdded. The
        // receiver is marked served only after the collection has been queued.
        let hub_net_id = players.get(conn).map(|hub| hub.net_id);
        let send_collection = conn != HOST_CONNECTION
            && !players.is_dummy(conn)
            && server.is_ready(conn)
            && hub_net_id.is_some_and(|net_id| {
                self.scp953_snapshot_receivers.get(&conn) != Some(&net_id)
                    && self.scp953_pending_snapshots.get(&conn) != Some(&net_id)
            });
        if !send_collection {
            // Native registers the role state RPCs and the grapple synchronizer on
            // `ReferenceHub.OnPlayerAdded` once per hub. A repeated Ready for an
            // already-served hub must not replay those RPCs.
            return;
        }
        if self.pending_pack.contains(&conn) {
            self.deferred_scp953_roles.insert(conn, true);
            self.scp953_pending_snapshots
                .insert(conn, hub_net_id.expect("checked above"));
            return;
        }
        self.send_scp953_roles(conn, players, server, now, true);
        self.scp953_pending_snapshots
            .insert(conn, hub_net_id.expect("checked above"));
        self.flush_scp953_snapshot(conn, players, server, now);
    }

    /// Queues a late-join snapshot exactly once, after all role RPCs for its recipient.
    /// `pending_pack` calls this only after its role writes, preserving their wire order.
    pub(super) fn flush_scp953_snapshot(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(expected_net_id) = self.scp953_pending_snapshots.remove(&conn) else {
            return;
        };
        let Some(hub) = players.get(conn) else {
            return;
        };
        if hub.net_id != expected_net_id
            || conn == HOST_CONNECTION
            || players.is_dummy(conn)
            || !server.is_ready(conn)
        {
            return;
        }
        let mut collection = NetworkWriter::new();
        let mut count = 0u16;
        let mut complete = true;
        let mut owners: Vec<ConnectionId> = self.scp953.keys().copied().collect();
        owners.sort_by_key(|owner| self.scp953[owner].grapple.as_ref().map(|g| g.serial));
        for owner in owners {
            let Some(s) = self.scp953.get(&owner) else {
                continue;
            };
            if let Some(g) = &s.grapple {
                if matches!(
                    g.fate_sent,
                    scp953::fate::DISGUISED | scp953::fate::ABANDONED
                ) {
                    continue;
                }
                let Some(next) = count.checked_add(1) else {
                    complete = false;
                    continue;
                };
                count = next;
                collection.write_u16(g.serial).write_u8(g.fate_sent);
                match g.fate_sent {
                    scp953::fate::DRAGGED_DEAD => {
                        collection
                            .write_u32(players.get(owner).map_or(0, |h| h.net_id))
                            .write_u16(g.serial);
                    }
                    scp953::fate::DRAGGED_ALIVE => {
                        collection
                            .write_u32(players.get(owner).map_or(0, |h| h.net_id))
                            .write_u32(players.get(g.victim).map_or(0, |h| h.net_id));
                    }
                    _ => {}
                }
            }
        }
        // A missing solver frame must never suppress unrelated active grapples.
        {
            for (&serial, sim) in &self.scp953_simulators {
                if sim.write_terminal(serial, &self.waypoints, &mut collection) {
                    let Some(next) = count.checked_add(1) else {
                        return;
                    };
                    count = next;
                }
            }
        }
        if !complete {
            return;
        }
        if count != 0 {
            let mut out = NetworkWriter::new();
            out.write_u16(count).write_bytes(collection.as_bytes());
            let packed = pack(
                mirror_proto::message_id(NEW_CONNECTION_SPAWN_MESSAGE),
                out.as_bytes(),
            );
            if !server.send_packed(conn, &packed, sl_net::server::RELIABLE, now) {
                return;
            }
        }
        self.scp953_snapshot_receivers.insert(conn, expected_net_id);
    }
}
