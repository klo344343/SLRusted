//! `Session` integration for SCP-049: the subroutine commands, the per-frame ability updates,
//! the cardiac-arrest attacker, the corpse registry the resurrection reads and the revival that
//! turns a spectator into SCP-049-2 or a zombie flamingo.

use mirror_proto::ReadError;
use sl_net::world::{HOST_CONNECTION, World};
use sl_net::{ConnectionId, MirrorServer};

use super::{Log, Session};
use crate::damage::{DamageHandler, Outcome};
use crate::effects::Effect;
use crate::geometry::{Vec3, add};
use crate::players::Players;
use crate::roles::role;
use crate::scp049::{self, Action, Collisions, Context, Corpse, CorpseFlags, Me, Target};
use crate::scp173::DEFAULT_X_SCREEN_EDGE;
use crate::subroutines::SubroutineMessage;

impl Session {
    fn scp049_context(&self, now: f64) -> Context<'_> {
        Context {
            waypoints: &self.waypoints,
            collisions: self.physics.as_ref().map(Collisions::new),
            fog_blocks_sight: None,
            now,
        }
    }

    fn scp049_me(&self, conn: ConnectionId, players: &Players) -> Me {
        let state = self.roles.get(&conn).copied().unwrap_or_default();
        Me {
            player_id: players.get(conn).map_or(0, |h| h.player_id),
            position: state.position,
            camera: self.camera(conn, &state),
            x_screen_edge: self
                .x_screen_edges
                .get(&conn)
                .copied()
                .unwrap_or(DEFAULT_X_SCREEN_EDGE),
        }
    }

    /// Every other player as SCP-049's abilities see them. `doctor` is the SCP-049 whose
    /// visibility controller validates the targets (`Scp049Role.VisibilityController`).
    fn scp049_targets(&self, doctor: ConnectionId, players: &Players, now: f64) -> Vec<Target> {
        let doctor_state = self.roles.get(&doctor).copied().unwrap_or_default();
        let doctor_on_surface = self
            .rooms
            .zone_at(doctor_state.position, self.physics.as_ref())
            == crate::zones::zone::SURFACE;
        let doctor_scp1344 = self
            .effects
            .active(doctor, Effect::Scp1344, self.simulation_now);
        let mut out = Vec::new();
        for &conn in &self.order {
            if conn == HOST_CONNECTION || conn == doctor {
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
            let radius = stats.map_or(0.36, |s| s.radius);
            let fpc = self.fpc.contains_key(&conn);
            // `FpcVisibilityController.GetActiveFlags(doctor)` of the target's controller.
            let visible = !fpc
                || !crate::roles::is_fpc(state.role)
                || crate::voice::proximity_visible(&crate::voice::VisibilityContext {
                    speaker_invisible: self.effects.active(
                        conn,
                        Effect::Invisible,
                        self.simulation_now,
                    ),
                    speaker_sinkhole_hidden: self
                        .scp106
                        .get(&conn)
                        .is_some_and(|s| s.is_hidden(self.simulation_now))
                        && !self.scp106_visible_to(conn, doctor, players, self.simulation_now),
                    listener_scp1344: doctor_scp1344,
                    speaker_fpc: true,
                    listener_fpc: crate::roles::is_fpc(doctor_state.role),
                    speaker: state.position,
                    listener: doctor_state.position,
                    listener_on_surface: doctor_on_surface,
                });
            out.push(Target {
                conn,
                player_id: handle.player_id,
                team,
                fpc,
                position: state.position,
                camera_position: add(
                    state.position,
                    [0.0, self.camera_height(conn, state.role), 0.0],
                ),
                radius,
                x_screen_edge: self
                    .x_screen_edges
                    .get(&conn)
                    .copied()
                    .unwrap_or(DEFAULT_X_SCREEN_EDGE),
                recent: self.recent_bounds(conn, state.position, scp049::ATTACK_BACKTRACKING, now),
                cardiac_arrest: self.effects.active(
                    conn,
                    Effect::CardiacArrest,
                    self.simulation_now,
                ),
                visible,
            });
        }
        out
    }

    /// The corpses the resurrection and the indicators read (`RagdollManager.AllRagdolls`).
    pub(crate) fn scp049_corpses(&self, world: &World) -> Vec<Corpse> {
        let mut out: Vec<Corpse> = self
            .ragdoll_records
            .values()
            .filter(|r| world.get(r.net_id).is_some())
            .map(|r| Corpse {
                net_id: r.net_id,
                owner: r.owner.filter(|c| self.roles.contains_key(c)),
                owner_player_id: r.owner_player_id,
                role: r.role,
                position: r.position,
                creation_time: r.creation_time,
                attacker_handler: r.attacker_handler,
            })
            .collect();
        out.sort_by_key(|c| c.net_id);
        out
    }

    fn scp049_corpse_flags(&self, net_id: u32) -> CorpseFlags {
        self.ragdoll_records
            .get(&net_id)
            .map_or_default(|r| CorpseFlags {
                dead_zombie: r.dead_zombie,
                consumed: r.consumed,
                scp3114_conflict: self
                    .ragdolls
                    .info(net_id)
                    .is_some_and(|info| info.handler.is_skin_steal())
                    || self.scp3114.values().any(|s| {
                        s.pending_disguise_ref().is_some_and(|(id, _)| id == net_id)
                            || (!s.skeleton_idle() && s.identity_ragdoll() == Some(net_id))
                    }),
            })
    }

    /// `SpectatorRole.ReadyToRespawn`: a spectator that is not the dedicated server's own.
    fn scp049_spawnable(&self, conn: ConnectionId) -> bool {
        conn != HOST_CONNECTION
            && self
                .roles
                .get(&conn)
                .is_some_and(|r| r.role == role::SPECTATOR)
    }

    fn scp049_resurrections(&self, conn: ConnectionId) -> u32 {
        self.resurrections.get(&conn).copied().unwrap_or(0)
    }

    /// `ZombieConfirmationBox.ServerReceiveMessage`: a previously resurrected player
    /// registers two more resurrections, putting them at/over the limit so SCP-049
    /// cannot revive them again.
    pub fn on_scp_revive_block(&mut self, conn: ConnectionId) {
        if self.scp049_resurrections(conn) != 0 {
            *self.resurrections.entry(conn).or_default() += 2;
        }
    }

    /// `SubroutineMessage.ServerApplyTrigger` for SCP-049's subroutines.
    pub(crate) fn on_scp049_subroutine(
        &mut self,
        conn: ConnectionId,
        msg: &SubroutineMessage,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<Vec<Log>, ReadError> {
        let (Some(p), Some(mut s)) = (self.scp049_params.clone(), self.scp049.remove(&conn)) else {
            return Ok(Vec::new());
        };
        let me = self.scp049_me(conn, players);
        let targets = self.scp049_targets(conn, players, now);
        let corpses = self.scp049_corpses(world);
        let fog_blocks_sight =
            |observer, target| self.searches.fog_blocks_sight(observer, target, world);
        let context = Context {
            fog_blocks_sight: Some(&fog_blocks_sight),
            ..self.scp049_context(now)
        };
        let result = s.on_command(
            &p,
            &context,
            msg.index,
            &msg.payload,
            &me,
            &targets,
            &corpses,
            &|id| self.scp049_corpse_flags(id),
            &|c| self.scp049_resurrections(c),
            &|c| self.scp049_spawnable(c),
        );
        self.scp049.insert(conn, s);
        let mut logs = Vec::new();
        for a in result? {
            logs.extend(self.run_scp049_action(conn, a, players, world, server, now));
        }
        Ok(logs)
    }

    /// Every SCP-049's frame update (the sense validation, Doctor's Call, the resurrection
    /// progress and the corpse indicators).
    pub(crate) fn update_scp049(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        for (owner, a) in std::mem::take(&mut self.pending_scp049_actions) {
            logs.extend(self.run_scp049_action(owner, a, players, world, server, now));
        }
        let Some(p) = self.scp049_params.clone() else {
            return logs;
        };
        let owners: Vec<ConnectionId> = self.scp049.keys().copied().collect();
        let spectators: Vec<ConnectionId> = self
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
            .collect();
        for conn in owners {
            let me = self.scp049_me(conn, players);
            let targets = self.scp049_targets(conn, players, now);
            let corpses = self.scp049_corpses(world);
            let Some(mut s) = self.scp049.remove(&conn) else {
                continue;
            };
            let actions = s.update(
                &p,
                &self.scp049_context(now),
                &me,
                &targets,
                &corpses,
                &|id| self.scp049_corpse_flags(id),
                &|c| self.scp049_resurrections(c),
                &|c| self.scp049_spawnable(c),
            );
            let indicators = s.update_indicators(
                &p,
                &self.scp049_context(now),
                &corpses,
                &|id| self.scp049_corpse_flags(id),
                &|c| self.scp049_resurrections(c),
                &|c| self.scp049_spawnable(c),
                conn,
                &spectators,
            );
            self.scp049.insert(conn, s);
            for a in actions.into_iter().chain(indicators) {
                logs.extend(self.run_scp049_action(conn, a, players, world, server, now));
            }
        }
        logs
    }

    /// `AbilityCooldownReset` for SCP-049: clear sense/call cooldowns and send each
    /// subroutine's confirmation (`UpdateCooldown`).
    pub fn scp049_cooldown_reset_confirmations(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let Some(p) = self.scp049_params.clone() else {
            return false;
        };
        let Some(mut s) = self.scp049.remove(&conn) else {
            return false;
        };
        let sense_target_id = s
            .sense_target_conn()
            .and_then(|c| players.get(c))
            .map_or(0, |t| t.player_id);
        let actions = s.sense_call_cooldown_reset_actions(&p, now, sense_target_id);
        self.scp049.insert(conn, s);
        for a in actions {
            self.run_scp049_action(conn, a, players, world, server, now);
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn run_scp049_action(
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
            Action::CardiacArrest { target, duration } => {
                // CardiacArrest.AllowEnabling: spawn protection refuses it (the attacker's
                // spawn protection is checked by DealDamage; the effect itself checks the
                // victim's, which this server does not simulate yet).
                if let Some(attacker) = self.attacker(owner, players) {
                    self.cardiac_attacker.insert(target, attacker);
                }
                self.effects.set_state(
                    target,
                    Effect::CardiacArrest,
                    1,
                    duration,
                    self.simulation_now,
                    players,
                    world,
                );
                Vec::new()
            }
            Action::Damage {
                target,
                damage,
                attack_type,
            } => {
                let Some(attacker) = self.attacker(owner, players) else {
                    return Vec::new();
                };
                let handler = DamageHandler::scp049(attacker, damage, attack_type);
                let (outcome, _) =
                    self.deal_damage(target, handler, Some(owner), players, world, server, now);
                if outcome == Outcome::Death {
                    vec![format!(
                        "connection {target} was killed by SCP-049 (connection {owner})"
                    )]
                } else {
                    Vec::new()
                }
            }
            Action::Hitmarker => {
                // `Hitmarker.SendHitmarkerDirectly(owner, 1, playAudio: false)`.
                let mut w = mirror_proto::NetworkWriter::new();
                w.write_u8(100).write_bool(false).write_i32(1);
                server.send_packed(
                    owner,
                    &mirror_proto::pack(self.network.hitmarker_id, w.as_bytes()),
                    sl_net::server::RELIABLE,
                    now,
                );
                Vec::new()
            }
            Action::Revive {
                net_id,
                owner: target,
                position,
                reward,
                override_position,
            } => self.scp049_revive(
                net_id,
                owner,
                target,
                position,
                reward,
                override_position,
                players,
                world,
                server,
                now,
            ),
        }
    }

    /// `Scp049ResurrectAbility.ServerComplete`: the reward, `ServerSetRole(..., Revived)` at
    /// SCP-049's position and the ground check override.
    #[allow(clippy::too_many_arguments)]
    fn scp049_revive(
        &mut self,
        net_id: u32,
        doctor: ConnectionId,
        target: ConnectionId,
        position: Vec3,
        reward: bool,
        override_position: bool,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        if !self.scp049_spawnable(target) {
            return Vec::new();
        }
        let (Some(corpse), Some(body)) = (self.ragdoll_records.get(&net_id), world.get(net_id))
        else {
            return Vec::new();
        };
        if corpse.owner != Some(target) {
            return Vec::new();
        }
        // ServerComplete looks at the ragdoll class, not its owner's former team. Use the
        // actual spawned body's asset and its extracted network behaviour to make the distinction.
        let flamingo_body = self
            .ragdolls
            .prefab(corpse.role)
            .is_some_and(|(template, _)| {
                template.asset_id == body.asset_id
                    && template
                        .behaviour_index("PlayerRoles.PlayableScps.Scp1507.Scp1507Ragdoll")
                        .is_some()
            });
        let revived_role = if flamingo_body {
            role::ZOMBIE_FLAMINGO
        } else {
            role::SCP_049_2
        };
        if !self.change_role_inner(
            target,
            revived_role,
            players,
            world,
            server,
            now,
            &mut rand::thread_rng(),
            false,
            crate::roles::spawn_flags::ASSIGN_INVENTORY
                | crate::roles::spawn_flags::SHOW_INTRO_SCREEN,
            "scp049",
            "resurrection",
            |session, accepted, _, _| {
                // Both revived roles keep the doctor's position rather than using a spawnpoint.
                if accepted == revived_role {
                    let state = session.roles.entry(target).or_default();
                    state.position = position;
                    if flamingo_body {
                        // This drives Scp1507 spawn initialization, max health and public data.
                        state.spawn_reason = crate::roles::change_reason::REVIVED;
                    }
                }
            },
        ) || self.role(target).is_none_or(|s| s.role != revived_role)
        {
            return Vec::new();
        }
        // Native RoundSummary records Revived in classlistStart. This path
        // reached a committed SCP-049 conversion rather than a veto or replacement.
        if let Some(summary) = &mut self.summary {
            summary.end.starting.add_revived_zombie();
        }
        self.ragdolls_alive.retain(|(id, _)| *id != net_id);
        self.ragdoll_records.remove(&net_id);
        if flamingo_body {
            // The destroyed Scp1507Ragdoll also stops participating in its own vocal revival.
            self.ragdolls.forget(net_id);
            self.flamingo_revival.remove(&net_id);
        }
        world.destroy(server, net_id, now);
        if reward {
            let max = self
                .health
                .get(&doctor)
                .and_then(|h| self.scp_shield_max(role::SCP_049, h));
            if let (Some(h), Some(max)) = (self.health.get_mut(&doctor), max) {
                h.hume_shield = (h.hume_shield + scp049::resurrect_reward()).min(max);
                self.send_health(doctor, players, server, now);
            }
        }
        if override_position {
            // No ground within MaxRespawnGroundDistance: TryOverridePosition after the spawn.
            self.teleport(target, position, server, now);
        }
        let events = server.plugin_events();
        if events.has_handlers::<sl_plugin_api::Scp049ResurrectionCompleted>() {
            let identity = |conn| {
                let player = players.get(conn)?;
                let incarnation = self.plugin_player_incarnation(conn);
                (incarnation != 0).then_some(sl_plugin_api::ResurrectionPlayer {
                    connection_id: conn,
                    net_id: player.net_id,
                    player_id: player.player_id,
                    incarnation,
                })
            };
            if let (Some(doctor), Some(revived)) = (identity(doctor), identity(target)) {
                events
                    .dispatch(&mut sl_plugin_api::Scp049ResurrectionCompleted { doctor, revived });
            }
        }
        let label = if flamingo_body {
            "ZombieFlamingo"
        } else {
            "SCP-049-2"
        };
        vec![format!(
            "connection {target} was resurrected as {label} by connection {doctor}"
        )]
    }

    /// `Scp049DamageHandler.ApplyDamage` on a death: every SCP-049's sense processes the kill.
    pub(crate) fn on_scp049_kill(
        &mut self,
        victim: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(p) = self.scp049_params.clone() else {
            return;
        };
        let owners: Vec<ConnectionId> = self.scp049.keys().copied().collect();
        for conn in owners {
            let targets = self.scp049_targets(conn, players, now);
            let Some(mut s) = self.scp049.remove(&conn) else {
                continue;
            };
            let mut out = Vec::new();
            s.on_killed_player(&p, &self.scp049_context(now), victim, &targets, &mut out);
            self.scp049.insert(conn, s);
            for a in out {
                self.run_scp049_action(conn, a, players, world, server, now);
            }
        }
    }

    /// `Scp049ResurrectAbility.Init` and `Scp049SenseAbility.OnRoleChanged` on every role change.
    pub(crate) fn on_scp049_role_changed(&mut self, conn: ConnectionId, prev: i8, new: i8) {
        // OnServerRoleSet: a human or Overwatch role clears the resurrection counter.
        if crate::roles::is_human(new) || new == role::OVERWATCH {
            self.resurrections.remove(&conn);
        }
        for s in self.scp049.values_mut() {
            s.on_role_changed(conn, prev, new);
        }
        // `RagdollIndicatorsBase.OnRoleChanged`: a full resync to a new spectator, sent on the
        // next ability update (the players map is not available here).
        if new == role::SPECTATOR {
            let Some(p) = self.scp049_params.clone() else {
                return;
            };
            let owners: Vec<(ConnectionId, Action)> = self
                .scp049
                .iter()
                .map(|(&owner, s)| (owner, s.indicators_resync(&p, conn)))
                .collect();
            self.pending_scp049_actions.extend(owners);
        }
    }
}
