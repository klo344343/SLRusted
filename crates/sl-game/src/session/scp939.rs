//! `Session` integration for SCP-939: the claw (hitbox models, windows, doors), the focus and
//! lunge, the amnestic cloud hazard and the damaged effect.

use mirror_proto::{ReadError, RemoteCall, function_hash};
use sl_net::server::RELIABLE;
use sl_net::world::{HOST_CONNECTION, World};
use sl_net::{ConnectionId, MirrorServer};

use super::{Log, Session};
use crate::damage::{DamageHandler, Outcome, scp939_damage};
use crate::effects::Effect;
use crate::geometry::{Vec3, add, dot, normalized, rotate, scale, sqr_distance};
use crate::objects::instantiate;
use crate::physics_events::MovementEvent;
use crate::players::Players;
use crate::roles::role;
use crate::scp173::{Recipients, TARGET_BACKTRACKING};
use crate::scp939::{self, Action, Collisions, Context, Destructible, Me, Target};
use crate::scp939_mimicry::{MimicPoint, point_rpc};
use crate::subroutines::SubroutineMessage;
use crate::waypoints::RelativePosition;

const CLOUD_INSTANCE: &str = "PlayerRoles.PlayableScps.Scp939.Scp939AmnesticCloudInstance";
const RPC_PLAY_CLOUD_CREATE_SOUND: &str =
    "System.Void PlayerRoles.PlayableScps.Scp939.Scp939AmnesticCloudInstance::RpcPlayCreateSound()";

/// Server estimate of `Scp1507Model.LateUpdate` relocation.
#[derive(Clone, Debug)]
pub(super) struct FlamingoRelocation {
    position: Vec3,
    yaw: f32,
    progress: f32,
}

impl FlamingoRelocation {
    fn step(
        &mut self,
        position: Vec3,
        yaw: f32,
        grounded: bool,
        dt: f32,
        data: &crate::spawnpoints::FlamingoRelocationData,
    ) -> bool {
        let angle = ((yaw - self.yaw + 180.0).rem_euclid(360.0) - 180.0).abs();
        if grounded
            && self.progress <= 0.0
            && angle <= data.min_angle
            && sqr_distance(self.position, position) <= data.min_position * data.min_position
        {
            return false;
        }
        self.progress = (self.progress + dt * data.speed).clamp(0.0, 1.0);
        if self.progress < 1.0 || !grounded {
            return false;
        }
        self.position = position;
        self.yaw = yaw;
        self.progress = 0.0;
        true
    }
}

/// `AnimatedCharacterModel.UpdateFootsteps` and `OnGrounded`, driven by accepted motor motion.
fn footstep_played(
    event: &MovementEvent,
    profile: &crate::spawnpoints::FootstepData,
    speeds: crate::motor::Speeds,
    phase: &mut f64,
) -> bool {
    if event.noclip || !event.grounded {
        return false;
    }
    if !event.was_grounded && event.network_time - event.role_started_at >= 0.3 {
        // AnimatedCharacterModel.SpawnGroundedSuppression = 0.3.
        return true;
    }
    let dx = event.to[0] - event.from[0];
    let dz = event.to[2] - event.from[2];
    let speed = dx.hypot(dz) / event.simulation_dt;
    if speed <= 0.0 || !speed.is_finite() {
        return false;
    }
    let normalized_speed = if speeds.walk == 0.0 {
        1.0
    } else {
        speed / speeds.walk
    };
    let Some(seconds) = profile.cycle_seconds(normalized_speed) else {
        return false;
    };
    let end = *phase + f64::from(event.simulation_dt) / seconds;
    let crossed = profile
        .phases
        .iter()
        .any(|marker| *marker + (*phase - *marker).floor() + 1.0 <= end);
    *phase = end.fract();
    // FootstepPlayable compares the un-crouched sneak speed to MaxMovementSpeed, and then
    // checks the horizontal motor velocity against SilentVelocityMultiplier = 0.7.
    crossed && event.max_horizontal_speed > speeds.sneak && speed >= speeds.sneak * 0.7
}

impl Session {
    pub(super) fn publish_scp939_footstep_ripples(
        &mut self,
        players: &Players,
        server: &mut MirrorServer,
    ) {
        for item in 0..self.runtime.physics_events.movement.len() {
            let event = self.runtime.physics_events.movement[item];
            let source = event.connection;
            if crate::roles::is_flamingo(event.role) {
                let Some(profile) = self.spawnpoints.flamingo_relocation(event.role) else {
                    continue;
                };
                let yaw = self.view_yaw(source, 0.0);
                let Some(motor) = self.motors.get_mut(&source) else {
                    continue;
                };
                let relocation = motor.flamingo_relocation.get_or_insert(FlamingoRelocation {
                    position: event.from,
                    yaw,
                    progress: 0.0,
                });
                if relocation.step(event.to, yaw, event.grounded, event.simulation_dt, profile) {
                    // Scp1507Model.FootstepRange = 30.
                    self.on_player_footstep_sound(
                        source,
                        30.0,
                        players,
                        server,
                        event.network_time,
                    );
                }
                continue;
            }
            if self.scp939.is_empty() {
                continue;
            }
            let (Some(profile), Some(stats), Some(motor)) = (
                self.spawnpoints.footsteps(event.role),
                self.spawnpoints.stats(i32::from(event.role)),
                self.motors.get_mut(&source),
            ) else {
                continue;
            };
            if footstep_played(&event, profile, stats.speeds, &mut motor.footstep_phase) {
                // AnimatedCharacterModel.SprintingLoudnessMultiplier = 2.
                let range = if event.movement_state == crate::motor::state::SPRINTING {
                    profile.range * 2.0
                } else {
                    profile.range
                };
                self.on_player_footstep_sound(source, range, players, server, event.network_time);
            }
        }
    }

    pub(super) fn publish_scp939_pickup_ripples(
        &mut self,
        players: &Players,
        server: &mut MirrorServer,
    ) {
        if self.scp939.is_empty() {
            return;
        }
        for index in 0..self.runtime.physics_events.pickup_contacts.len() {
            let event = self.runtime.physics_events.pickup_contacts[index];
            let contact = event.contact;
            let speed_squared = dot(contact.relative_velocity, contact.relative_velocity);
            let (Some(range), Some(weight)) = (
                self.inventories.as_ref().and_then(|inventory| {
                    inventory.pickup_sound_range(event.item_type, speed_squared)
                }),
                self.searches.tracked_pickup_weight(contact.net_id),
            ) else {
                continue;
            };
            self.on_pickup_collision_sound(
                contact.position,
                speed_squared,
                weight,
                range,
                players,
                server,
                event.network_time,
            );
        }
    }

    fn scp939_context(&self, now: f64) -> Context<'_> {
        Context {
            waypoints: &self.waypoints,
            collisions: self.physics.as_ref().map(Collisions::new),
            now,
            simulation_now: self.simulation_now,
        }
    }

    fn scp939_me(&self, conn: ConnectionId, players: &Players, now: f64) -> Me {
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

    /// Every other player as SCP-939's abilities see them. `sphere` is the claw's detection
    /// sphere (for the hitbox overlap), else `None`.
    fn scp939_targets(
        &self,
        owner: ConnectionId,
        players: &Players,
        now: f64,
        claw: Option<&ClawDetection>,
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
            let yaw = self.view_yaw(conn, state.yaw);
            let recent = self.recent_bounds(conn, state.position, TARGET_BACKTRACKING, now);
            let hitbox_hit = match (claw, self.spawnpoints.model(state.role as i32)) {
                (Some(claw), Some(model)) => {
                    let pose = claw
                        .claims
                        .iter()
                        .find(|(id, _)| *id == handle.player_id)
                        .map_or(state.position, |(_, claimed)| {
                            recent.closest_point(*claimed)
                        });
                    let capsule_scale = self.hitbox_capsule_scale(conn, state.role);
                    let root_offset = self.model_root_offset(conn, state.role);
                    let centers = match self.current_pose(conn, state.role, now) {
                        Some(matrices) => model.sphere_hit_centers_in_pose(
                            pose,
                            yaw,
                            self.scale(conn),
                            matrices,
                            claw.center,
                            claw.radius,
                            capsule_scale,
                            root_offset,
                        ),
                        None => model.sphere_hit_centers(
                            pose,
                            yaw,
                            self.scale(conn),
                            claw.center,
                            claw.radius,
                            capsule_scale,
                            root_offset,
                        ),
                    };
                    centers.into_iter().any(|point| {
                        self.physics.as_ref().is_none_or(|world| {
                            let mask = Collisions::new(world).attack;
                            !world.linecast(claw.camera, point, mask)
                        })
                    })
                }
                _ => false,
            };
            out.push(Target {
                conn,
                player_id: handle.player_id,
                team,
                fpc: self.fpc.contains_key(&conn),
                flamingo: crate::roles::is_flamingo(state.role),
                position: state.position,
                yaw,
                radius,
                height,
                hitbox_hit,
                recent,
                invigorated: self
                    .effects
                    .active(conn, Effect::Invigorated, self.simulation_now),
            });
        }
        out
    }

    /// The windows and damageable doors near the claw's sphere.
    fn scp939_destructibles(&self, center: Vec3, radius: f32) -> Vec<Destructible> {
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

    /// `SubroutineMessage.ServerApplyTrigger` for SCP-939's subroutines.
    pub(crate) fn on_scp939_subroutine(
        &mut self,
        conn: ConnectionId,
        msg: &SubroutineMessage,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<Vec<Log>, ReadError> {
        let Some(p) = self.scp939_params.clone() else {
            return Ok(Vec::new());
        };
        if self.on_mimicry_command(conn, &p, msg, players, server, now)? {
            return Ok(Vec::new());
        }
        let Some(mut s) = self.scp939.remove(&conn) else {
            return Ok(Vec::new());
        };
        let mut me = self.scp939_me(conn, players, now);
        if msg.index == p.lunge {
            me.recent = self.tracer_bounds(conn, me.position, 0.1);
        }
        let sphere = if msg.index == p.claw {
            claw_sphere(&msg.payload, &self.waypoints, &me, &p)
        } else {
            None
        };
        let mut targets = self.scp939_targets(conn, players, now, sphere.as_ref());
        if msg.index == p.lunge {
            for target in &mut targets {
                target.recent =
                    self.tracer_bounds(target.conn, target.position, TARGET_BACKTRACKING);
            }
        }
        let destructibles = sphere
            .as_ref()
            .map_or_else(Vec::new, |c| self.scp939_destructibles(c.center, c.radius));
        let result = s.on_command(
            &p,
            &self.scp939_context(now),
            msg.index,
            &msg.payload,
            &me,
            &targets,
            &destructibles,
        );
        self.scp939.insert(conn, s);
        let mut lunge_acknowledgement = 0.0;
        let mut logs = Vec::new();
        for a in result? {
            let acknowledgement = (msg.index == p.lunge).then_some(&mut lunge_acknowledgement);
            logs.extend(self.run_scp939_action(
                conn,
                a,
                players,
                world,
                server,
                now,
                acknowledgement,
            ));
        }
        Ok(logs)
    }

    /// Every SCP-939's frame update.
    pub(crate) fn update_scp939(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        dt: f32,
    ) -> Vec<Log> {
        let Some(p) = self.scp939_params.clone() else {
            return Vec::new();
        };
        self.update_mimicry(players, server, now);
        let mut logs = Vec::new();
        let owners: Vec<ConnectionId> = self.scp939.keys().copied().collect();
        for conn in owners {
            let me = self.scp939_me(conn, players, now);
            let targets = self.scp939_targets(conn, players, now, None);
            let Some(mut s) = self.scp939.remove(&conn) else {
                continue;
            };
            let mut out = Vec::new();
            s.update(&p, &self.scp939_context(now), &me, &targets, dt, &mut out);
            // Scp939FocusAbility.ServerWriteRpc writes the owner's current waypoint; the
            // module's placeholder 0 would desync the client's frozen rotation.
            let waypoint = self.waypoints.relative(me.position).waypoint;
            for a in &mut out {
                if let Action::Rpc { index, payload, .. } = a
                    && *index == p.focus
                {
                    *payload = s.focus_rpc_payload(waypoint);
                }
            }
            // `Scp939FocusAbility.Update`: `_muteEffect.IsEnabled = TargetState` on the server.
            let muting = s.focus_target();
            self.scp939.insert(conn, s);
            if muting {
                if !self
                    .effects
                    .active(conn, Effect::SoundtrackMute, self.simulation_now)
                {
                    self.effects.enable_until_disabled(
                        conn,
                        Effect::SoundtrackMute,
                        self.simulation_now,
                        players,
                        world,
                    );
                }
            } else {
                self.effects
                    .disable(conn, Effect::SoundtrackMute, players, world);
            }
            self.sync_scp939_cloud(conn, world);
            for a in out {
                logs.extend(self.run_scp939_action(conn, a, players, world, server, now, None));
            }
        }
        logs
    }

    #[allow(clippy::too_many_arguments)]
    fn run_scp939_action(
        &mut self,
        owner: ConnectionId,
        action: Action,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        lunge_acknowledgement: Option<&mut f32>,
    ) -> Vec<Log> {
        match action {
            Action::Rpc { index, payload, to } => {
                self.send_subroutine(owner, index, payload, &to, players, server, now);
                Vec::new()
            }
            Action::Damage {
                target,
                damage,
                damage_type,
                hit_position,
            } => {
                let Some(attacker) = self.attacker(owner, players) else {
                    return Vec::new();
                };
                let yaw = self.role_with_live_yaw(owner).yaw;
                let handler =
                    DamageHandler::scp939(attacker, damage, damage_type, hit_position, yaw);
                let (outcome, _, accepted) = self.deal_damage_with_acceptance(
                    target,
                    handler,
                    Some(owner),
                    players,
                    world,
                    server,
                    now,
                );
                if let Some(acknowledgement) = lunge_acknowledgement {
                    record_lunge_acknowledgement(acknowledgement, damage_type, accepted);
                }
                if outcome == Outcome::Death {
                    if let Some(s) = self.scp939.get_mut(&owner) {
                        s.mark_killed();
                    }
                    vec![format!(
                        "connection {target} was killed by SCP-939 (connection {owner})"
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
                let size = if let Some(acknowledgement) = lunge_acknowledgement {
                    let actual = std::mem::take(acknowledgement);
                    if actual <= 0.0 {
                        return Vec::new();
                    }
                    actual
                } else {
                    size
                };
                let mut w = mirror_proto::NetworkWriter::new();
                crate::damage::write_hitmarker(&mut w, size);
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
            Action::Amnesia { target, duration } => {
                self.effects.enable(
                    target,
                    Effect::AmnesiaVision,
                    duration,
                    self.simulation_now,
                    players,
                    world,
                );
                Vec::new()
            }
            Action::ClearAmnesia { target } => {
                self.effects
                    .disable(target, Effect::AmnesiaVision, players, world);
                Vec::new()
            }
            Action::SpawnCloud {
                position,
                hold_byte,
            } => {
                self.spawn_scp939_cloud(owner, position, hold_byte, players, world, server, now);
                Vec::new()
            }
            Action::PlayCloudCreateSound => {
                self.play_scp939_cloud_create_sound(owner, world, server, now);
                Vec::new()
            }
            Action::DestroyCloud => {
                self.destroy_scp939_cloud(owner, world, server, now);
                Vec::new()
            }
            Action::RetireCloud(cloud) => {
                if let Some(net_id) = self.scp939_cloud_ids.remove(&owner) {
                    self.detached_scp939_clouds.push((net_id, *cloud));
                }
                Vec::new()
            }
        }
    }

    /// `Scp939AmnesticCloudInstance.ServerSetup`: instantiate the hazard prefab. `hold_byte` is
    /// the normalized hold the instance would have written by now (0 on creation).
    #[allow(clippy::too_many_arguments)]
    fn spawn_scp939_cloud(
        &mut self,
        owner: ConnectionId,
        position: Vec3,
        hold_byte: u8,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(template) = self.scp939_cloud_template.clone() else {
            return;
        };
        let mut object = instantiate(&template);
        object.position = position;
        // The SyncVars: _syncHoldTime (byte), _syncState (byte), _syncOwner (uint), _syncPos.
        let owner_net = players.get(owner).map_or(0, |h| h.net_id);
        if let Some(component) = object.components.first_mut() {
            let state = component.state_mut();
            state.sync_vars.set(0, vec![hold_byte]);
            state.sync_vars.set(1, vec![scp939::cloud_state::SPAWNING]);
            state.sync_vars.set(2, owner_net.to_le_bytes().to_vec());
            let relative = self.waypoints.relative(position);
            let mut w = mirror_proto::NetworkWriter::new();
            relative.write(&mut w);
            state.sync_vars.set(3, w.into_bytes());
        }
        let net_id = world.spawn(server, object, None, now);
        self.scp939_cloud_ids.insert(owner, net_id);
    }

    /// PB1 places the cue on the hazard, not the player subroutine. The
    /// stock client separately handles audibility, the model and its release animation.
    fn play_scp939_cloud_create_sound(
        &self,
        owner: ConnectionId,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(&net_id) = self.scp939_cloud_ids.get(&owner) else {
            return;
        };
        let Some(component_index) = self
            .scp939_cloud_template
            .as_ref()
            .and_then(|template| template.behaviour_index(CLOUD_INSTANCE))
            .and_then(|index| u8::try_from(index).ok())
        else {
            return;
        };
        world.send_rpc(
            server,
            RemoteCall {
                net_id,
                component_index,
                function_hash: function_hash(RPC_PLAY_CLOUD_CREATE_SOUND),
                payload: Vec::new(),
            },
            true,
            RELIABLE,
            now,
        );
    }

    fn destroy_scp939_cloud(
        &mut self,
        owner: ConnectionId,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if let Some(net_id) = self.scp939_cloud_ids.remove(&owner) {
            world.destroy(server, net_id, now);
        }
    }

    /// A pooled role invalidates a spawning cloud. A placed TemporaryHazard keeps its own
    /// lifetime, and both states leave their network identity alive through the fade.
    pub(super) fn detach_scp939_cloud(&mut self, owner: ConnectionId) {
        let Some(state) = self.scp939.remove(&owner) else {
            return;
        };
        let (Some(net_id), Some(mut cloud)) = (self.scp939_cloud_ids.remove(&owner), state.cloud)
        else {
            return;
        };
        if cloud.state == scp939::cloud_state::SPAWNING {
            let duration = self
                .scp939_params
                .as_ref()
                .map_or(0.0, |p| p.cloud_destroy_time);
            cloud.begin_fade(self.simulation_now, duration);
        }
        self.detached_scp939_clouds.push((net_id, cloud));
    }

    pub(super) fn update_detached_scp939_clouds(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if self.detached_scp939_clouds.is_empty() {
            return;
        }
        let Some(params) = self.scp939_params.as_ref() else {
            return;
        };
        let targets = if self
            .detached_scp939_clouds
            .iter()
            .any(|(_, cloud)| cloud.state == scp939::cloud_state::CREATED)
        {
            self.scp939_targets(HOST_CONNECTION, players, now, None)
        } else {
            Vec::new()
        };
        let mut effects = Vec::new();
        self.detached_scp939_clouds.retain_mut(|(id, cloud)| {
            if world.get(*id).is_none() {
                return false;
            }
            if cloud.advance(params, now, self.simulation_now, &targets, &mut effects) {
                world.destroy(server, *id, now);
                return false;
            }
            if let Some(object) = world.get_mut(*id)
                && let Some(component) = object.components.first_mut()
            {
                let sync = &mut component.state_mut().sync_vars;
                if sync.get(1) != [cloud.state] {
                    sync.set(1, vec![cloud.state]);
                }
            }
            true
        });
        for effect in effects {
            self.run_scp939_action(HOST_CONNECTION, effect, players, world, server, now, None);
        }
    }

    /// `Scp939DamagedEffect.OnDamaged`: the damaged RPC.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_scp939_damaged(
        &mut self,
        victim: ConnectionId,
        attacker: Option<ConnectionId>,
        total_damage: f32,
        health_dealt: f32,
        hume_dealt: f32,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(p) = self.scp939_params.clone() else {
            return;
        };
        let me = self.scp939_me(victim, players, now);
        let Some(mut s) = self.scp939.remove(&victim) else {
            return;
        };
        let shield = self.spawnpoints.shield(role::SCP_939);
        let curve = shield.and_then(|s| s.curve.as_ref());
        let mut out = Vec::new();
        s.on_damaged(
            &p,
            now,
            attacker,
            total_damage,
            health_dealt,
            hume_dealt,
            &me,
            curve,
            &mut out,
        );
        self.scp939.insert(victim, s);
        for a in out {
            self.run_scp939_action(victim, a, players, world, server, now, None);
        }
    }

    /// The cloud's SyncVars are refreshed as it grows / is created (the session drives them).
    pub(crate) fn sync_scp939_cloud(&mut self, owner: ConnectionId, world: &mut World) {
        let Some(&net_id) = self.scp939_cloud_ids.get(&owner) else {
            return;
        };
        let Some(s) = self.scp939.get(&owner) else {
            return;
        };
        let Some(cloud) = &s.cloud else {
            return;
        };
        let Some(object) = world.get_mut(net_id) else {
            return;
        };
        if let Some(component) = object.components.first_mut() {
            let state = component.state_mut();
            // `_syncHoldTime` is the normalized hold byte the instance writes
            // (`RoundToInt(NormalizedHoldTime * 255)`); the client scales it back by /255.
            state.sync_vars.set(0, vec![cloud.hold_byte]);
            state.sync_vars.set(1, vec![cloud.state]);
            let relative = self.waypoints.relative(cloud.position);
            let mut w = mirror_proto::NetworkWriter::new();
            relative.write(&mut w);
            state.sync_vars.set(3, w.into_bytes());
        }
    }
}

/// One stock melee detection pass: camera, sphere, and bounded victim pose inputs.
struct ClawDetection {
    camera: Vec3,
    center: Vec3,
    radius: f32,
    claims: Vec<(i32, Vec3)>,
}

/// The claw's detection sphere from the command's claimed position and camera rotation.
fn claw_sphere(
    payload: &[u8],
    waypoints: &crate::waypoints::Waypoints,
    me: &Me,
    p: &scp939::Scp939Params,
) -> Option<ClawDetection> {
    let mut r = mirror_proto::NetworkReader::new(payload);
    let position = RelativePosition::read(&mut r).ok()?;
    if position.waypoint == 0 {
        return None;
    }
    let rotation = crate::geometry::read_low_precision_quaternion(&mut r).ok()?;
    let forward = normalized(rotate(rotation, [0.0, 0.0, 1.0]));
    let claimed = waypoints.world(&position);
    let owner_position = me.recent.closest_point(claimed);
    let camera = add(
        owner_position,
        [0.0, me.camera.position[1] - me.position[1], 0.0],
    );
    let mut claims = Vec::new();
    while r.remaining() > 0 {
        let id = crate::fpc::read_player_id(&mut r).ok()?;
        let rel = RelativePosition::read(&mut r).ok()?;
        if !rel.out_of_range && waypoints.has(rel.waypoint) {
            claims.push((id, waypoints.world(&rel)));
        }
    }
    Some(ClawDetection {
        camera,
        center: add(camera, scale(forward, p.detection_offset)),
        radius: p.detection_radius,
        claims,
    })
}

impl Session {
    fn mimicry_allowed(&self, victim: ConnectionId) -> bool {
        crate::scp939_mimicry::consent(self.vc_privacy_flags(victim)) && !self.is_muted(victim)
    }

    pub(super) fn mimicry_on_damage(
        &mut self,
        victim: ConnectionId,
        attacker: Option<ConnectionId>,
        handler: &DamageHandler,
        now: f64,
    ) {
        if !matches!(handler.kind, crate::damage::Kind::Scp939 { .. })
            || !self
                .roles
                .get(&victim)
                .is_some_and(|r| crate::roles::is_human(r.role))
            || !self.mimicry_allowed(victim)
        {
            return;
        }
        if let Some(state) = attacker.and_then(|owner| self.scp939.get_mut(&owner)) {
            state.mimicry.mark(victim, now);
        }
    }

    pub(super) fn mimicry_on_death(
        &mut self,
        victim: ConnectionId,
        handler: &DamageHandler,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(index) = self.scp939_params.as_ref().and_then(|p| p.recorder) else {
            return;
        };
        let Some(handle) = players.get(victim) else {
            return;
        };
        if !self
            .roles
            .get(&victim)
            .is_some_and(|r| crate::roles::is_human(r.role))
            || !self.mimicry_allowed(victim)
        {
            return;
        }
        let teammate_kill = handler
            .attacker_role()
            .and_then(|r| self.spawnpoints.team(r as i32))
            == Some(i32::from(crate::roles::team::SCPS));
        let environmental_kill = match &handler.kind {
            crate::damage::Kind::Universal { translation, .. } => {
                *translation == crate::damage::translation::POCKET_DECAY
                    || (*translation == crate::damage::translation::TESLA
                        && self.current_room(victim).is_some_and(|room| {
                            self.scp079.values().any(|scp| scp.room_marked(room, now))
                        }))
            }
            _ => false,
        };
        if !teammate_kill && !environmental_kill {
            return;
        }
        let recipients: Vec<_> = self
            .scp939
            .iter_mut()
            .filter_map(|(&owner, state)| state.mimicry.grant(victim, now).then_some(owner))
            .collect();
        for owner in recipients {
            self.send_subroutine(
                owner,
                index,
                crate::scp939_mimicry::recording_rpc(handle.player_id, false),
                &Recipients::Only(vec![owner]),
                players,
                server,
                now,
            );
        }
    }

    /// Process native mimicry commands before the attack state machine. Return false for
    /// an unrelated subroutine. All target identities are resolved on the server.
    fn on_mimicry_command(
        &mut self,
        owner: ConnectionId,
        p: &crate::scp939::Scp939Params,
        msg: &SubroutineMessage,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<bool, ReadError> {
        let mut reader = mirror_proto::NetworkReader::new(&msg.payload);
        let index = Some(msg.index);
        if index == p.recorder || index == p.surface_ripple {
            let id = crate::fpc::read_player_id(&mut reader)?;
            crate::scp939_mimicry::require_consumed(&reader)?;
            let Some(victim) = self
                .order
                .iter()
                .copied()
                .find(|&c| players.get(c).is_some_and(|h| h.player_id == id))
            else {
                return Ok(true);
            };
            if index == p.recorder {
                if self.mimicry_allowed(victim)
                    && self
                        .scp939
                        .get_mut(&owner)
                        .is_some_and(|s| s.mimicry.confirm(victim))
                {
                    self.send_subroutine(
                        owner,
                        msg.index,
                        crate::scp939_mimicry::recording_rpc(id, false),
                        &Recipients::Only(vec![victim]),
                        players,
                        server,
                        now,
                    );
                }
            } else if victim != owner
                && self.fpc.contains_key(&victim)
                && crate::scp173::is_enemy_of_scps(self.team_of(victim))
                && let Some(s) = self.scp939.get_mut(&owner)
            {
                s.mimicry.natural_ripple(victim, now);
            }
        } else if index == p.transmitter {
            crate::scp939_mimicry::require_consumed(&reader)?;
            self.send_subroutine(
                owner,
                msg.index,
                Vec::new(),
                &Recipients::All,
                players,
                server,
                now,
            );
        } else if index == p.mimic_point {
            crate::scp939_mimicry::require_consumed(&reader)?;
            if p.mimic_point_max_distance.is_none() {
                return Ok(true);
            }
            let position = self.waypoints.relative(self.position_of(owner));
            let Some(s) = self.scp939.get_mut(&owner) else {
                return Ok(true);
            };
            s.mimicry.point = if s.mimicry.point.position().is_some() {
                MimicPoint::RemovedByUser
            } else if position.waypoint != 0 && !position.out_of_range {
                MimicPoint::Placed(position)
            } else {
                return Ok(true);
            };
            let Some(payload) = s.mimicry.point.snapshot() else {
                return Ok(true);
            };
            self.send_subroutine(
                owner,
                msg.index,
                payload,
                &Recipients::All,
                players,
                server,
                now,
            );
        } else if index == p.environmental {
            let option = reader.read_u8()?;
            crate::scp939_mimicry::require_consumed(&reader)?;
            let Some(cooldown) = p.environmental_cooldown else {
                return Ok(true);
            };
            if usize::from(option) >= p.environmental_sequences {
                return Err(ReadError::InvalidData(
                    "invalid environmental mimicry sequence",
                ));
            }
            if !cooldown.is_finite() || cooldown < 0.0 {
                return Ok(true);
            }
            let Some(s) = self.scp939.get_mut(&owner) else {
                return Ok(true);
            };
            if s.mimicry.environmental.is_ready(now) {
                s.mimicry.environmental.trigger(cooldown, now);
                let mut writer = mirror_proto::NetworkWriter::new();
                writer.write_u8(option);
                s.mimicry.environmental.write(&mut writer);
                writer.write_i32(rand::random::<i32>());
                self.send_subroutine(
                    owner,
                    msg.index,
                    writer.into_bytes(),
                    &Recipients::All,
                    players,
                    server,
                    now,
                );
            }
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    /// Remove recordings immediately on the next owner tick after a mute or consent change.
    /// Surface ripples are sent only to SCP-939 and its current observers.
    fn update_mimicry(&mut self, players: &Players, server: &mut MirrorServer, now: f64) {
        let Some(p) = self.scp939_params.clone() else {
            return;
        };
        if self.scp939.is_empty() {
            return;
        }
        let owners: Vec<_> = self.scp939.keys().copied().collect();
        let surface_players: Vec<_> = if p.surface_ripple.is_some() {
            self.order
                .iter()
                .copied()
                .filter(|&conn| {
                    self.fpc.contains_key(&conn)
                        && crate::scp173::is_enemy_of_scps(self.team_of(conn))
                        && !self
                            .effects
                            .active(conn, Effect::Invisible, self.simulation_now)
                        && self
                            .rooms
                            .zone_at(self.position_of(conn), self.physics.as_ref())
                            == crate::zones::zone::SURFACE
                })
                .collect()
        } else {
            Vec::new()
        };
        for owner in owners {
            if let Some(index) = p.recorder {
                let revoked: Vec<_> = self.scp939[&owner]
                    .mimicry
                    .granted()
                    .filter(|&c| !self.mimicry_allowed(c))
                    .collect();
                let Some(state) = self.scp939.get_mut(&owner) else {
                    continue;
                };
                for victim in revoked {
                    state.mimicry.queue_revocation(victim);
                }
                for victim in state.mimicry.take_revocations() {
                    if let Some(handle) = players.get(victim) {
                        self.send_subroutine(
                            owner,
                            index,
                            crate::scp939_mimicry::recording_rpc(handle.player_id, true),
                            &Recipients::Only(vec![owner]),
                            players,
                            server,
                            now,
                        );
                    }
                }
            }
            if let (Some(index), Some(max_distance), Some(point)) = (
                p.mimic_point,
                p.mimic_point_max_distance,
                self.scp939[&owner].mimicry.point.position(),
            ) && sqr_distance(self.position_of(owner), self.waypoints.world(&point))
                >= max_distance * max_distance
            {
                if let Some(s) = self.scp939.get_mut(&owner) {
                    s.mimicry.point = MimicPoint::Absent;
                }
                // MimicPointController.RpcStateMsg.DestroyedByDistance
                self.send_subroutine(
                    owner,
                    index,
                    vec![point_rpc::DESTROYED_BY_DISTANCE],
                    &Recipients::All,
                    players,
                    server,
                    now,
                );
            }
            if let Some(index) = p.surface_ripple {
                let Some(handle) = players.get(owner) else {
                    continue;
                };
                let mut observers = self.spectating.observers_of(handle.net_id);
                observers.push(owner);
                let to = Recipients::Only(observers);
                for &victim in &surface_players {
                    if victim == owner {
                        continue;
                    }
                    let Some(handle) = players.get(victim) else {
                        continue;
                    };
                    if !self
                        .scp939
                        .get_mut(&owner)
                        .is_some_and(|s| s.mimicry.surface_ripple(victim, now))
                    {
                        continue;
                    }
                    let mut writer = mirror_proto::NetworkWriter::new();
                    crate::fpc::write_player_id(&mut writer, handle.player_id);
                    self.waypoints
                        .relative(self.position_of(victim))
                        .write(&mut writer);
                    self.send_subroutine(
                        owner,
                        index,
                        writer.into_bytes(),
                        &to,
                        players,
                        server,
                        now,
                    );
                }
            }
        }
    }

    /// Delivers an actual player footstep sound to interested listeners.
    /// `range` is the sound's maximum audible distance, in metres.
    pub fn on_player_footstep_sound(
        &mut self,
        source: ConnectionId,
        range: f32,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if range.is_finite() && range > 0.0 && self.fpc.contains_key(&source) {
            let position = self.position_of(source);
            let source_team = self.team_of(source);
            for (&owner, state) in &mut self.scp939 {
                // Both 939 prefabs belong to Team.SCPs.
                if crate::roles::is_enemy(i32::from(crate::roles::team::SCPS), source_team)
                    && self
                        .roles
                        .get(&owner)
                        .is_some_and(|r| sqr_distance(r.position, position) <= range * range)
                {
                    state.hearing_footsteps.insert(source, now);
                }
            }
        }
        let Some(index) = self.scp939_params.as_ref().and_then(|p| p.footstep_ripple) else {
            return;
        };
        let Some(source_hub) = players.get(source) else {
            return;
        };
        if !range.is_finite()
            || range < 0.0
            || !self.fpc.contains_key(&source)
            || !crate::scp173::is_enemy_of_scps(self.team_of(source))
            || self
                .effects
                .active(source, Effect::Invisible, self.simulation_now)
        {
            return;
        }
        let position = self.position_of(source);
        for &owner in self.scp939.keys() {
            if sqr_distance(self.position_of(owner), position) > range * range {
                continue;
            }
            let Some(hub) = players.get(owner) else {
                continue;
            };
            let mut writer = mirror_proto::NetworkWriter::new();
            crate::fpc::write_player_id(&mut writer, source_hub.player_id);
            self.waypoints.relative(position).write(&mut writer);
            writer.write_u8(range.min(255.0) as u8);
            let mut observers = self.spectating.observers_of(hub.net_id);
            observers.push(owner);
            self.send_subroutine(
                owner,
                index,
                writer.into_bytes(),
                &Recipients::Only(observers),
                players,
                server,
                now,
            );
        }
    }

    /// Delivers a pickup collision with a contact point and the source's sound range.
    /// The caller resolves the sound range for the squared relative velocity from item data.
    #[allow(clippy::too_many_arguments)]
    pub fn on_pickup_collision_sound(
        &mut self,
        position: Vec3,
        relative_velocity_squared: f32,
        weight_kg: f32,
        sound_range: f32,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(index) = self.scp939_params.as_ref().and_then(|p| p.pickup_ripple) else {
            return;
        };
        // PickupRippleTrigger.MinVelSqr, SoundRangeMin and SoundRangeKg.
        if !position.iter().all(|v| v.is_finite())
            || !relative_velocity_squared.is_finite()
            || relative_velocity_squared < 8.5
            || !weight_kg.is_finite()
            || weight_kg < 0.0
            || !sound_range.is_finite()
            || sound_range < 0.0
            || !now.is_finite()
        {
            return;
        }
        let range = 4.0_f32.max(weight_kg * 0.75).max(sound_range);
        let owners: Vec<_> = self.scp939.keys().copied().collect();
        for owner in owners {
            if sqr_distance(self.position_of(owner), position) >= range * range {
                continue;
            }
            let Some(hub) = players.get(owner) else {
                continue;
            };
            if !self
                .scp939
                .get_mut(&owner)
                .is_some_and(|s| s.mimicry.pickup_ripple(now))
            {
                continue;
            }
            let mut writer = mirror_proto::NetworkWriter::new();
            self.waypoints.relative(position).write(&mut writer);
            let mut observers = self.spectating.observers_of(hub.net_id);
            observers.push(owner);
            self.send_subroutine(
                owner,
                index,
                writer.into_bytes(),
                &Recipients::Only(observers),
                players,
                server,
                now,
            );
        }
    }

    /// FirearmRippleTrigger: send the position and shooter to nearby SCP-939 observers.
    pub(super) fn scp939_firearm_ripple(
        &self,
        shooter: ConnectionId,
        range: f32,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(index) = self.scp939_params.as_ref().and_then(|p| p.firearm_ripple) else {
            return;
        };
        let (Some(state), Some(shooter_hub)) = (self.roles.get(&shooter), players.get(shooter))
        else {
            return;
        };
        if !crate::roles::is_human(state.role) || !range.is_finite() || range <= 0.0 {
            return;
        }
        for (&owner, scp) in &self.scp939 {
            if sqr_distance(self.position_of(owner), state.position) > range * range {
                continue;
            }
            let Some(hub) = players.get(owner) else {
                continue;
            };
            let mut writer = mirror_proto::NetworkWriter::new();
            self.waypoints.relative(state.position).write(&mut writer);
            crate::fpc::write_player_id(&mut writer, shooter_hub.player_id);
            if scp.focus_state >= 1.0
                || self
                    .effects
                    .active(owner, Effect::FocusedVision, self.simulation_now)
            {
                writer.write_u8(state.role as u8);
            }
            let mut observers = self.spectating.observers_of(hub.net_id);
            observers.push(owner);
            self.send_subroutine(
                owner,
                index,
                writer.into_bytes(),
                &Recipients::Only(observers),
                players,
                server,
                now,
            );
        }
    }

    pub(super) fn send_mimic_points(
        &self,
        receiver: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(index) = self.scp939_params.as_ref().and_then(|p| p.mimic_point) else {
            return;
        };
        for (&owner, state) in &self.scp939 {
            // OnHubAdded addresses only the new hub and ignores pooled roles.
            if let MimicPoint::RemovedByUser = state.mimicry.point
                && !server.is_ready(receiver)
            {
                continue;
            }
            if let Some(payload) = state.mimicry.point.snapshot() {
                self.send_subroutine(
                    owner,
                    index,
                    payload,
                    &Recipients::Only(vec![receiver]),
                    players,
                    server,
                    now,
                );
            }
        }
    }
}

fn record_lunge_acknowledgement(current: &mut f32, damage_type: u8, accepted: bool) {
    if !accepted {
        return;
    }
    let size = match damage_type {
        scp939_damage::LUNGE_TARGET => 1.0,
        scp939_damage::LUNGE_SECONDARY => 0.6,
        _ => return,
    };
    *current = (*current).max(size);
}

#[cfg(test)]
mod lunge_acknowledgement_tests {
    use super::*;

    #[test]
    fn accepted_primary_emits_one_acknowledgement() {
        let mut amount = 0.0;
        record_lunge_acknowledgement(&mut amount, scp939_damage::LUNGE_TARGET, true);
        assert_eq!(std::mem::take(&mut amount), 1.0);
        assert_eq!(std::mem::take(&mut amount), 0.0);
    }

    #[test]
    fn rejected_damage_does_not_acknowledge() {
        let mut amount = 0.0;
        record_lunge_acknowledgement(&mut amount, scp939_damage::LUNGE_TARGET, false);
        record_lunge_acknowledgement(&mut amount, scp939_damage::LUNGE_SECONDARY, false);
        assert_eq!(std::mem::take(&mut amount), 0.0);
    }

    #[test]
    fn mixed_results_use_only_accepted_damage_and_reset() {
        let mut amount = 0.0;
        record_lunge_acknowledgement(&mut amount, scp939_damage::LUNGE_TARGET, false);
        record_lunge_acknowledgement(&mut amount, scp939_damage::LUNGE_SECONDARY, true);
        record_lunge_acknowledgement(&mut amount, scp939_damage::LUNGE_SECONDARY, true);
        assert_eq!(std::mem::take(&mut amount), 0.6);

        record_lunge_acknowledgement(&mut amount, scp939_damage::LUNGE_SECONDARY, true);
        record_lunge_acknowledgement(&mut amount, scp939_damage::LUNGE_TARGET, true);
        assert_eq!(std::mem::take(&mut amount), 1.0);
        assert_eq!(std::mem::take(&mut amount), 0.0);
    }
}

#[cfg(test)]
mod flamingo_step_tests {
    use super::*;

    #[test]
    fn relocation_finishes_after_stopping_or_landing_and_restarts_on_rotation() {
        let data = crate::spawnpoints::FlamingoRelocationData {
            min_position: 0.5,
            min_angle: 15.0,
            speed: 5.0,
        };
        let mut model = FlamingoRelocation {
            position: [0.0; 3],
            yaw: 0.0,
            progress: 0.0,
        };
        assert!(!model.step([0.5, 0.0, 0.0], 15.0, true, 0.1, &data));
        assert!(!model.step([0.6, 0.0, 0.0], 0.0, true, 0.1, &data));
        assert!(model.step([0.6, 0.0, 0.0], 0.0, true, 0.1, &data));
        assert!(!model.step([0.6, 0.0, 0.0], 16.0, true, 0.1, &data));
        assert!(!model.step([0.6, 0.0, 0.0], 16.0, false, 0.2, &data));
        assert!(model.step([0.6, 0.0, 0.0], 16.0, true, 0.01, &data));
        assert!(!model.step([0.6, 0.0, 0.0], 16.0, true, 0.2, &data));
    }
}
