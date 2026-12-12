//! `Session` integration for SCP-3114: the per-connection state, subroutine dispatch,
//! the frame update, ragdoll views and conversion, the initial ragdolls, the damage
//! processor, the movement and inventory rules of the disguise, and the strangle's
//! victim-side effect.

use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer};

use super::{Log, Session};
use crate::damage::{DamageHandler, Outcome, SpawnRagdoll};
use crate::effects::Effect as Status;
use crate::geometry::{Vec3, add, euler, multiply, rotate};
use crate::players::Players;
use crate::roles::role;
use crate::scp173::Recipients;
use crate::scp3114::{Action, Me, RagdollView, Scp3114, Scp3114Params, attack_result};

/// `MapGeneration.RoomName.Lcz173`.
const ROOM_LCZ_173: i32 = 7;
/// `Scp3114InitialRagdollSpawner` local poses (room frame).
const INITIAL_SCIENTIST_POS: Vec3 = [2.05, 12.5, 1.74];
const INITIAL_SCIENTIST_ROT: Vec3 = [25.5, -35.5, -9.4];
const INITIAL_CLASSD_POS: Vec3 = [2.9, 12.5, 1.74];
const INITIAL_CLASSD_ROT: Vec3 = [22.2, -1.3, 11.8];

impl Session {
    /// Enables SCP-3114's abilities.
    pub fn set_scp3114(&mut self, params: Scp3114Params) {
        self.scp3114_params = Some(params);
    }

    pub(crate) fn scp3114_state(&self, conn: ConnectionId) -> Option<&Scp3114> {
        self.scp3114.get(&conn)
    }

    /// `Scp3114History.RoundOverallHistory`: `scp3114history` prints it.
    pub(crate) fn scp3114_history(&self) -> &crate::scp3114_history::Scp3114History {
        &self.scp3114_history
    }

    /// Whether the player is an SCP-3114 with an active disguise.
    pub fn scp3114_disguised(&self, conn: ConnectionId) -> bool {
        self.scp3114.get(&conn).is_some_and(Scp3114::disguised)
    }

    /// The stolen role of a disguised SCP-3114 (`CurIdentity.StolenRole`).
    pub fn scp3114_stolen_role(&self, conn: ConnectionId) -> Option<i8> {
        let state = self.scp3114.get(&conn).filter(|s| s.disguised())?;
        let net_id = state.identity_ragdoll()?;
        self.ragdolls.info(net_id).map(|info| info.role)
    }

    /// `Scp3114Inventory.BlockedInteractions`: the skeleton cannot grab or open the
    /// inventory; the disguise cannot use the held item's primary action.
    pub(crate) fn scp3114_blocks_grab(&self, conn: ConnectionId) -> bool {
        self.roles
            .get(&conn)
            .is_some_and(|r| r.role == crate::roles::role::SCP_3114)
            && !self.scp3114_disguised(conn)
    }

    pub(crate) fn scp3114_blocks_primary(&self, conn: ConnectionId) -> bool {
        self.scp3114_disguised(conn)
    }

    /// `Scp3114Role.AllowDisarming`: only while disguised, against another faction.
    pub(crate) fn scp3114_allow_disarming(
        &self,
        target: ConnectionId,
        detainer: ConnectionId,
    ) -> bool {
        let Some(stolen) = self.scp3114_stolen_role(target) else {
            return false;
        };
        let Some(stolen_team) = self.spawnpoints.team(stolen as i32) else {
            return false;
        };
        crate::roles::is_enemy(stolen_team, self.team_of(detainer))
    }

    /// The movement speeds of a disguised SCP-3114 are the stolen human role's
    /// (`Scp3114MovementModule.OnStatusChanged`).
    pub(crate) fn scp3114_speeds(&self, conn: ConnectionId) -> Option<crate::motor::Speeds> {
        let stolen = self.scp3114_stolen_role(conn)?;
        self.spawnpoints.stats(stolen as i32).map(|s| s.speeds)
    }

    /// `Scp3114MovementModule`: stamina drains for the skeleton at 1.8x.
    pub(crate) fn scp3114_stamina_multiplier(&self, conn: ConnectionId) -> f32 {
        self.scp3114
            .get(&conn)
            .filter(|s| s.skeleton_idle())
            .map_or(1.0, |_| 1.8)
    }

    /// `Scp3114Role.GetPermissions`: the held keycard while disguised, else ScpOverride.
    pub(crate) fn scp3114_door_permissions(&self, conn: ConnectionId) -> u16 {
        if self.scp3114_disguised(conn) {
            self.inventories
                .as_ref()
                .map_or(0, |i| i.held_permissions(conn))
        } else {
            crate::doors::permission::SCP_OVERRIDE
        }
    }

    /// `Scp3114Role.TryPreventHitmarker`: a disguised SCP-3114 hides the attacker's hitmarker
    /// when the attacker could not damage the stolen role.
    pub(crate) fn scp3114_prevents_hitmarker(
        &self,
        victim: ConnectionId,
        attacker_role: i8,
    ) -> bool {
        let Some(stolen) = self.scp3114_stolen_role(victim) else {
            return false;
        };
        let (Some(a), Some(b)) = (
            self.spawnpoints.team(attacker_role as i32),
            self.spawnpoints.team(stolen as i32),
        ) else {
            return false;
        };
        // HitboxIdentity.IsDamageable: with friendly fire on, everyone but the dead and
        // two SCPs; else IsEnemy.
        if self.config.friendly_fire {
            a == crate::roles::team::DEAD as i32
                || b == crate::roles::team::DEAD as i32
                || (a == crate::roles::team::SCPS as i32 && b == crate::roles::team::SCPS as i32)
        } else {
            !crate::roles::is_enemy(a, b)
        }
    }

    /// `Scp3114DamageProcessor.ProcessDamageHandler` before the victim's damage is applied.
    pub(crate) fn scp3114_process_damage(&self, victim: ConnectionId, handler: &mut DamageHandler) {
        let (Some(p), Some(state)) = (self.scp3114_params.as_ref(), self.scp3114.get(&victim))
        else {
            return;
        };
        let hume_active = self
            .health
            .get(&victim)
            .is_some_and(|h| h.hume_shield > 0.0);
        state.process_damage(p, handler, hume_active);
    }

    fn scp3114_me(&self, conn: ConnectionId, players: &Players) -> Option<Me> {
        let state = self.roles.get(&conn).copied()?;
        let handle = players.get(conn)?;
        Some(Me {
            conn,
            player_id: handle.player_id,
            net_id: handle.net_id,
            nickname: self.nicknames.get(&conn).cloned().unwrap_or_default(),
            position: state.position,
            camera: self.camera(conn, &state),
            recent: self.recent_bounds(conn, state.position, scp173_owner_backtrack(), 0.0),
        })
    }

    /// Every spawned ragdoll as the disguise sees it.
    fn scp3114_ragdoll_views(&self, world: &World) -> Vec<RagdollView> {
        self.ragdolls
            .infos()
            .filter(|(id, _)| world.get(*id).is_some())
            .map(|(net_id, info)| RagdollView {
                net_id,
                component: 0,
                role: info.role,
                skin_stolen: info.handler.is_skin_steal(),
                position: info.position,
                unit_name_id: info.unit_name_id,
            })
            .collect()
    }

    /// A `SubroutineMessage` from an SCP-3114.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_scp3114_subroutine(
        &mut self,
        conn: ConnectionId,
        index: u8,
        payload: &[u8],
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<Vec<Log>, mirror_proto::ReadError> {
        let Some(p) = self.scp3114_params.clone() else {
            return Ok(Vec::new());
        };
        let Some(mut state) = self.scp3114.remove(&conn) else {
            return Ok(Vec::new());
        };
        let Some(me) = self.scp3114_me(conn, players) else {
            self.scp3114.insert(conn, state);
            return Ok(Vec::new());
        };
        let viewers = self.viewers(conn, players, now);
        let ragdolls = self.scp3114_ragdoll_views(world);
        let mut rng = rand::thread_rng();
        let actions = state.on_command(
            &p,
            &self.context(now),
            index,
            payload,
            &me,
            &viewers,
            &ragdolls,
            &mut rng,
        );
        self.scp3114.insert(conn, state);
        let mut logs = Vec::new();
        for action in actions? {
            logs.extend(self.run_scp3114_action(conn, action, players, world, server, now));
        }
        Ok(logs)
    }

    /// Every SCP-3114's frame update.
    pub(super) fn update_scp3114(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        dt: f32,
    ) -> Vec<Log> {
        let Some(p) = self.scp3114_params.clone() else {
            return Vec::new();
        };
        let mut logs = Vec::new();
        let owners: Vec<ConnectionId> = self.scp3114.keys().copied().collect();
        for conn in owners {
            let Some(mut state) = self.scp3114.remove(&conn) else {
                continue;
            };
            let Some(me) = self.scp3114_me(conn, players) else {
                continue;
            };
            let viewers = self.viewers(conn, players, now);
            // EstimatedTimeToKill for the choke audio, from the victim's health.
            if let Some(target) = state.target
                && let Some(health) = self.health.get(&target.victim)
            {
                let elapsed = (now - state.strangle_since()).max(0.0) as f32;
                let rate = 5.0 + 5.0 * elapsed;
                let pool = health.health + health.ahp.value();
                let ttk = (-rate + (rate * rate + 10.0 * pool).sqrt()) / 5.0;
                state.set_audio_kill_time(now + f64::from(ttk.max(0.0)));
            }
            let mut rng = rand::thread_rng();
            let before = state.status;
            let actions = state.update(&p, &self.context(now), &me, &viewers, dt, &mut rng);
            // `Scp3114History.OnStatusChanged`: record the ragdoll that became the identity,
            // or "No disguise" when it ends.
            if state.status != before {
                let entry = match (state.status, state.ragdoll) {
                    (crate::scp3114::DisguiseStatus::Active, Some((net_id, _))) => self
                        .ragdolls
                        .info(net_id)
                        .map(|info| (Some(info.nickname.clone()), Some(info.role))),
                    _ => Some((None, None)),
                };
                if let Some((nickname, role)) = entry {
                    self.scp3114_history
                        .record_status(conn, nickname, role, now);
                }
            }
            self.scp3114.insert(conn, state);
            for action in actions {
                logs.extend(self.run_scp3114_action(conn, action, players, world, server, now));
            }
        }
        logs
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_scp3114_action(
        &mut self,
        owner: ConnectionId,
        action: Action,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let Some(p) = self.scp3114_params.clone() else {
            return Vec::new();
        };
        match action {
            Action::Rpc { index, payload, to } => {
                self.send_subroutine(owner, index, payload, &to, players, server, now);
                Vec::new()
            }
            Action::Damage { victim, handler } => {
                let attacker = handler.attacker.as_ref().and_then(|a| {
                    self.order
                        .iter()
                        .copied()
                        .find(|&c| players.get(c).is_some_and(|h| h.net_id == a.net_id))
                });
                let (outcome, _) =
                    self.deal_damage(victim, handler, attacker, players, world, server, now);
                if outcome == Outcome::Death {
                    // Scp3114Strangle.ServerOnKill: the kill RPC and voice line.
                    if let (Some(mut state), Some(me)) =
                        (self.scp3114.remove(&owner), self.scp3114_me(owner, players))
                    {
                        let mut out = Vec::new();
                        let mut rng = rand::thread_rng();
                        state.on_strangle_kill(
                            &p,
                            &me,
                            &self.context(now),
                            now,
                            &mut rng,
                            &mut out,
                        );
                        self.scp3114.insert(owner, state);
                        for action in out {
                            self.run_scp3114_action(owner, action, players, world, server, now);
                        }
                    }
                    vec![format!(
                        "connection {victim} was strangled by SCP-3114 (connection {owner})"
                    )]
                } else {
                    Vec::new()
                }
            }
            Action::SlapAttack {
                primary,
                object_groups,
            } => self.scp3114_slap(owner, primary, object_groups, players, world, server, now),
            Action::Move(position) => {
                // The lunge: move the server's copy without an override message (the client
                // takes the attacker position from the strangle RPC).
                if let Some(f) = self.fpc.get_mut(&owner) {
                    f.position = self.waypoints.relative(position);
                }
                if let Some(m) = self.motors.get_mut(&owner) {
                    m.on_server_moved();
                }
                if let Some(r) = self.roles.get_mut(&owner) {
                    r.position = position;
                }
                self.record_position(owner, position, now);
                Vec::new()
            }
            Action::DropEverything => {
                let position = self.position_of(owner);
                self.drop_items_at(owner, position, players, world, server, now);
                Vec::new()
            }
            Action::Strangled { victim, enabled } => {
                if enabled {
                    self.effects.enable_until_disabled(
                        victim,
                        Status::Strangled,
                        self.simulation_now,
                        players,
                        world,
                    );
                } else {
                    self.effects
                        .disable(victim, Status::Strangled, players, world);
                }
                Vec::new()
            }
            Action::Holster(victim) => {
                if let Some(inv) = &mut self.inventories {
                    inv.select_serial(victim, 0, players, world);
                }
                Vec::new()
            }
            Action::HumeShieldReward(amount) => {
                let max = self
                    .health
                    .get(&owner)
                    .and_then(|health| self.scp_shield_max(role::SCP_3114, health));
                if let Some(health) = self.health.get_mut(&owner) {
                    let max = max.unwrap_or(health.hume_shield);
                    health.hume_shield = (health.hume_shield + amount).min(max);
                    self.send_health(owner, players, server, now);
                }
                Vec::new()
            }
            Action::ConvertRagdoll(net_id) => {
                self.ragdolls
                    .convert_to_bones(world, &self.waypoints, net_id);
                Vec::new()
            }
        }
    }

    /// `Scp3114Slap.ServerPerformAttack` damage pass: the primary target and the
    /// destructible groups, then the result RPC.
    #[allow(clippy::too_many_arguments)]
    fn scp3114_slap(
        &mut self,
        owner: ConnectionId,
        primary: Option<ConnectionId>,
        object_groups: Vec<u32>,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let Some(p) = self.scp3114_params.clone() else {
            return Vec::new();
        };
        let Some(me) = self.scp3114_me(owner, players) else {
            return Vec::new();
        };
        let mut flags = attack_result::NONE;
        let mut logs = Vec::new();
        // Destructibles: windows and breakable doors in the detection sphere.
        for group in object_groups {
            if self.windows.handles(group) {
                self.windows.apply_damage(
                    group,
                    20.0,
                    true,
                    &self.schema,
                    world,
                    self.physics.as_mut(),
                );
                flags |= attack_result::ATTACKED_OBJECT;
            } else if self.door_targets.contains_key(&group) {
                self.pending_door_ops
                    .push(crate::doors::DoorOp::DamageByNetId {
                        net_id: group,
                        damage: 20.0,
                        damage_type: crate::doors::damage_type::SCP096,
                    });
                flags |= attack_result::ATTACKED_OBJECT;
            }
        }
        if let Some(victim) = primary {
            let handler = Scp3114::slap_handler(&me);
            let (outcome, _) =
                self.deal_damage(victim, handler, Some(owner), players, world, server, now);
            match outcome {
                Outcome::Death => {
                    flags |= attack_result::KILLED_PLAYER;
                    logs.push(format!(
                        "connection {victim} was slapped to death by SCP-3114 (connection {owner})"
                    ));
                }
                Outcome::Damaged { .. } => flags |= attack_result::ATTACKED_PLAYER,
                Outcome::Nothing => {}
            }
        }
        if let Some(mut state) = self.scp3114.remove(&owner) {
            let mut rng = rand::thread_rng();
            let out = state.finish_slap(&p, flags, now, &mut rng);
            self.scp3114.insert(owner, state);
            for action in out {
                logs.extend(self.run_scp3114_action(owner, action, players, world, server, now));
            }
        }
        logs
    }

    /// `Scp3114InitialRagdollSpawner.ServerSpawnRagdolls`: once per round, on the first
    /// SCP-3114, a Scientist and a ClassD ragdoll in SCP-173's containment chamber.
    pub(super) fn spawn_scp3114_initial_ragdolls(
        &mut self,
        nickname_source: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if self.scp3114_initial_ragdolls_done {
            return;
        }
        let Some(room) = self.rooms.rooms_named(ROOM_LCZ_173).first().copied() else {
            return;
        };
        let Some(room_position) = self.rooms.room_position(room) else {
            return;
        };
        self.scp3114_initial_ragdolls_done = true;
        let nickname = self
            .nicknames
            .get(&nickname_source)
            .cloned()
            .unwrap_or_default();
        // The room's rotation is a yaw; the spawnpoints are authored in the room frame.
        let rotation = self
            .rooms
            .room_rotation(room)
            .unwrap_or([0.0, 0.0, 0.0, 1.0]);
        for (role_id, local, angles) in [
            (
                role::SCIENTIST,
                INITIAL_SCIENTIST_POS,
                INITIAL_SCIENTIST_ROT,
            ),
            (role::CLASS_D, INITIAL_CLASSD_POS, INITIAL_CLASSD_ROT),
        ] {
            let position = add(room_position, rotate(rotation, local));
            let ragdoll_rotation = multiply(rotation, euler(angles[0], angles[1], angles[2]));
            // The handler wraps itself with isStarting: true (Slap + starting).
            let placeholder = DamageHandler::universal(0.0, crate::damage::translation::UNKNOWN);
            let handler = DamageHandler::scp3114_ragdoll(&placeholder, true);
            let _ = players;
            self.ragdolls.spawn_at(
                world,
                server,
                &self.waypoints,
                SpawnRagdoll {
                    role: role_id,
                    nickname: &nickname,
                    handler: &handler,
                    velocity: [0.0; 3],
                    position,
                    rotation: ragdoll_rotation,
                    scale: [0.0; 3],
                    owner_player_id: 0,
                    unit_name_id: 0,
                    disguise_role: None,
                },
                now,
            );
        }
    }

    /// `Scp3114Ragdoll.ServerOnRagdollCreated`: the disguise role of SCP-3114's own ragdoll.
    pub(super) fn scp3114_death_disguise_role(&self, victim: ConnectionId) -> Option<i8> {
        self.scp3114_stolen_role(victim)
    }

    /// Every spawned ragdoll's server-side info (tests and the disguise).
    pub fn ragdoll_infos(&self) -> impl Iterator<Item = (u32, &crate::damage::RagdollInfo)> {
        self.ragdolls.infos()
    }

    pub fn ragdoll_info(&self, net_id: u32) -> Option<&crate::damage::RagdollInfo> {
        self.ragdolls.info(net_id)
    }

    /// Encode a world position as a `RelativePosition` (tests place players at ragdolls).
    pub fn waypoints_relative(&self, position: Vec3) -> crate::waypoints::RelativePosition {
        self.waypoints.relative(position)
    }

    /// The strangle victim's movement lock and forced holster are handled by the effect and
    /// the module; this reports whether the victim is currently held (for interaction blocks).
    pub(crate) fn scp3114_strangle_victim(&self, conn: ConnectionId) -> bool {
        self.effects
            .active(conn, Status::Strangled, self.simulation_now)
    }

    /// `Scp3114Strangle.OnThisPlayerDamaged` for every SCP-3114 that was damaged.
    pub(super) fn scp3114_on_damaged(
        &mut self,
        victim: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(p) = self.scp3114_params.clone() else {
            return;
        };
        let Some(mut state) = self.scp3114.remove(&victim) else {
            return;
        };
        let mut out = Vec::new();
        state.on_owner_damaged(&p, &self.context(now), now, &mut out);
        self.scp3114.insert(victim, state);
        for action in out {
            self.run_scp3114_action(victim, action, players, world, server, now);
        }
    }

    /// `Scp3114Identity.OnRagdollRemoved`: a destroyed ragdoll reveals its wearer.
    pub(super) fn scp3114_on_ragdoll_removed(
        &mut self,
        net_id: u32,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(p) = self.scp3114_params.clone() else {
            return;
        };
        let owners: Vec<ConnectionId> = self.scp3114.keys().copied().collect();
        for owner in owners {
            let Some(mut state) = self.scp3114.remove(&owner) else {
                continue;
            };
            let mut out = Vec::new();
            let mut rng = rand::thread_rng();
            state.on_ragdoll_removed(&p, net_id, now, &mut rng, &mut out);
            self.scp3114.insert(owner, state);
            for action in out {
                self.run_scp3114_action(owner, action, players, world, server, now);
            }
        }
    }

    /// `Scp3114Identity.OnPlayerAdded`: the identity RPC to a newly ready client.
    pub(super) fn send_scp3114_identities(
        &self,
        conn: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(p) = &self.scp3114_params else {
            return;
        };
        for (&owner, state) in &self.scp3114 {
            let action = state.identity_rpc(p);
            if let Action::Rpc { index, payload, .. } = action {
                self.send_subroutine(
                    owner,
                    index,
                    payload,
                    &Recipients::Only(vec![conn]),
                    players,
                    server,
                    now,
                );
            }
        }
    }
}

/// `FpcBacktracker` owner window (0.1 s) used by the slap; the module reads its own bounds.
fn scp173_owner_backtrack() -> f64 {
    crate::scp173::OWNER_BACKTRACKING
}
