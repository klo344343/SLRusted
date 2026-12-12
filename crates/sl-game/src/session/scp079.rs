//! Session bridge for SCP-079: role spawn/reset, the subroutine command dispatch, the
//! per-frame update, the facility actions (doors, elevators, Tesla, lights), the rewards and
//! the recontainer. All facility effects go through the existing systems.

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};
use sl_net::server::RELIABLE;
use sl_net::world::{HOST_CONNECTION, World};
use sl_net::{ConnectionId, MirrorServer};

use super::{Log, Session};
use crate::damage::{DamageHandler, Kind, translation};
use crate::doors::{Doors, Interaction, lock};
use crate::geometry::{Vec3, sqr_distance};
use crate::players::Players;
use crate::roles::{role, team};
use crate::scp079::{
    self, Action, DoorState, Params, Recipients, ScannerHuman, Scp079, UpdateContext,
};
use crate::subroutines::SubroutineMessage;
use crate::voice::Channel;
use crate::zones::{coords, zone};

impl Session {
    /// The camera's room: map cameras carry theirs; toys resolve through `Rooms`.
    pub(crate) fn scp079_camera_room(&self, camera: u16) -> Option<usize> {
        self.scp079_cameras.room_of(camera).or_else(|| {
            self.scp079_cameras
                .position_of(camera)
                .and_then(|p| self.rooms.room_at(p, self.physics.as_ref()))
        })
    }

    /// The player's current camera (tests and admin tools).
    pub fn scp079_camera(&self, conn: ConnectionId) -> Option<u16> {
        self.scp079.get(&conn).map(|s| s.camera)
    }

    /// The player's current aux power.
    pub fn scp079_aux(&self, conn: ConnectionId) -> Option<f32> {
        self.scp079.get(&conn).map(|s| s.aux())
    }

    /// The zone of a camera's room.
    pub fn room_zone_of_camera(&self, camera: u16) -> i32 {
        self.scp079_camera_room(camera)
            .map(|r| self.rooms.room_zone(r))
            .unwrap_or(zone::NONE)
    }

    /// The room registry (tests resolve door rooms with it).
    pub fn rooms_ref(&self) -> &crate::zones::Rooms {
        &self.rooms
    }

    /// `RoomLightController` of a room near a height (`Scp079BlackoutRoomAbility`).
    pub fn room_light_controller(&self, room: usize, camera_y: f32) -> Option<u32> {
        self.facility.room_light_controller(room, camera_y)
    }

    /// `RoomLightController.LightsEnabled`.
    pub fn room_lights_enabled(&self, controller: u32, world: &World) -> bool {
        self.facility.lights_enabled(world, controller)
    }

    /// Every Tesla gate's net id and position.
    pub fn tesla_gate_positions(&self) -> Vec<(u32, [f32; 3])> {
        self.teslas.gate_positions().collect()
    }

    /// `BreakableWindow.Damage` with the attacker recorded (tests and the warhead).
    pub fn damage_window(
        &mut self,
        net_id: u32,
        damage: f32,
        attacker_is_scp: bool,
        attacker: Option<ConnectionId>,
        world: &mut World,
    ) -> bool {
        self.windows.apply_damage_by(
            net_id,
            damage,
            attacker_is_scp,
            attacker,
            &self.schema,
            world,
            self.physics.as_mut(),
        )
    }

    /// `Scp079TierManager.AbsoluteThresholds`: the experience at which each level starts.
    pub fn scp079_absolute_thresholds(&self) -> Option<Vec<i32>> {
        self.scp079_params.as_ref().map(|p| p.absolute_thresholds())
    }

    /// `Scp079TierManager.ServerGrantExperience` / `TotalExp` setter (the RA commands).
    /// Returns whether the target plays SCP-079.
    #[allow(clippy::too_many_arguments)]
    pub fn scp079_set_experience(
        &mut self,
        conn: ConnectionId,
        value: i32,
        set: bool,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let Some(p) = self.scp079_params.clone() else {
            return false;
        };
        let Some(mut s) = self.scp079.remove(&conn) else {
            return false;
        };
        if set {
            s.set_total_exp(&p, value);
        } else {
            s.grant_exp(&p, value, scp079::hud::EXP_GAIN_ADMIN_COMMAND, role::NONE);
        }
        self.scp079.insert(conn, s);
        // The tier RPC goes out on the next update (the dirty flag is set).
        let _ = (players, world, server, now);
        true
    }

    /// `Scp079Role.SpawnObject` / `ResetObject` on a role change.
    pub(crate) fn scp079_on_role_changed(
        &mut self,
        conn: ConnectionId,
        new_role: i8,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        // Deferred signal loss belongs to the role that occupied the camera at impact.
        self.scp079_pending_signal_loss
            .retain(|(owner, _)| *owner != conn);
        let Some(p) = self.scp079_params.clone() else {
            return;
        };
        // ResetObject of the old role: release its locks.
        if let Some(mut s) = self.scp079.remove(&conn) {
            for a in s.reset(&p, now) {
                self.run_scp079_action(conn, a, players, world, server, now);
            }
            self.set_tesla_079_camera(conn, None);
        }
        // TeammateProtectionRewards: track FPC SCPs.
        if crate::roles::is_scp(new_role) {
            self.scp079_teammates.entry(conn).or_default();
        } else {
            self.scp079_teammates.remove(&conn);
        }
        if new_role != role::SCP_079 {
            // Scp079Recontainer.OnServerRoleChanged: the last non-079 SCP died.
            if new_role == role::SPECTATOR {
                self.scp079_check_last_scp(players, world, server, now);
            }
            return;
        }
        // HidStoppedReward: a 079 joined the round.
        self.scp079_hid_available = true;
        let Some(default) = self.scp079_cameras.default_camera(&self.rooms) else {
            return;
        };
        let s = Scp079::spawn(&p, default);
        self.scp079.insert(conn, s);
        self.set_tesla_079_camera(conn, self.scp079_cameras.position_of(default));
        // The initial state goes to everyone (the role sync itself carries no payload).
        if let Some(s) = self.scp079.get(&conn) {
            for a in s.initial_rpcs(&p) {
                self.run_scp079_action(conn, a, players, world, server, now);
            }
        }
    }

    /// `ReferenceHub.OnPlayerRemoved` of the subroutines: release the locks through the
    /// queued door operations (the main loop flushes them against the Doors registry).
    pub(crate) fn scp079_on_disconnected(&mut self, conn: ConnectionId) {
        let Some(p) = self.scp079_params.clone() else {
            return;
        };
        if let Some(mut s) = self.scp079.remove(&conn) {
            let now = self.last_update.unwrap_or(0.0);
            for a in s.reset(&p, now) {
                match a {
                    Action::DoorLock {
                        door,
                        reason,
                        state,
                    } => {
                        self.queue_scp079_lock(door, reason, state);
                    }
                    Action::DoorSetOpen { door, open } => {
                        self.pending_door_ops
                            .push(crate::doors::DoorOp::SetOpen { door, open });
                    }
                    _ => {}
                }
            }
        }
        self.scp079_teammates.remove(&conn);
        self.set_tesla_079_camera(conn, None);
    }

    /// `OnPlayerAdded` of the subroutines: a newly ready client gets every 079's state.
    pub(crate) fn scp079_send_initial(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(p) = self.scp079_params.clone() else {
            return;
        };
        let owners: Vec<ConnectionId> = self.scp079.keys().copied().collect();
        for owner in owners {
            let Some(s) = self.scp079.get(&owner) else {
                continue;
            };
            for a in s.initial_rpcs(&p) {
                if let Action::Rpc { index, payload, .. } = a {
                    self.send_scp079_rpc(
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

    /// `SubroutineMessage.ServerApplyTrigger` for SCP-079's subroutines.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn scp079_command(
        &mut self,
        p: &Params,
        s: &mut Scp079,
        conn: ConnectionId,
        msg: &SubroutineMessage,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<Vec<Action>, ReadError> {
        let index = msg.index;
        let payload = &msg.payload;
        let mut r = NetworkReader::new(payload);
        if index == p.camera {
            let state = r.read_u8()?;
            let target = r.read_u16()?;
            let spectators = self.scp079_spectators(players);
            let cameras = self.scp079_cameras.clone();
            let rooms = &self.rooms;
            let physics = self.physics.as_ref();
            let place = |camera: u16| {
                let room = cameras.room_of(camera).or_else(|| {
                    cameras
                        .position_of(camera)
                        .and_then(|pos| rooms.room_at(pos, physics))
                });
                let position = cameras.position_of(camera).unwrap_or([0.0; 3]);
                let z = room
                    .map(|r| rooms.room_zone(r))
                    .unwrap_or_else(|| rooms.zone_at(position, physics));
                let main = room
                    .and_then(|r| rooms.room_position(r))
                    .map(coords)
                    .unwrap_or_else(|| coords(position));
                (room, z, main)
            };
            return Ok(s.cmd_camera(p, &cameras, place, target, state, now, spectators));
        }
        if index == p.rotation {
            let mut cameras = std::mem::take(&mut self.scp079_cameras);
            let result = s.cmd_rotation(p, &mut cameras, payload, now);
            self.scp079_cameras = cameras;
            return result;
        }
        if index == p.door_state {
            let door = r.read_u32()?;
            let Some(view) = self.scp079_door_view(door) else {
                return Ok(Vec::new());
            };
            let camera_room = self.scp079_camera_room(s.camera);
            let required = self.scp079_door_permissions(door).unwrap_or(0);
            let interactable = self.scp079_door_interactable.contains(&door);
            return Ok(s.cmd_door_state(
                door,
                view.view_in(camera_room),
                required,
                interactable,
                p,
                now,
            ));
        }
        if index == p.door_lock {
            let door = r.read_u32()?;
            let Some(view) = self.scp079_door_view(door) else {
                return Ok(Vec::new());
            };
            let camera_room = self.scp079_camera_room(s.camera);
            let locked_down = view.locks & lock::LOCKDOWN_079 != 0;
            let actions = s.cmd_door_lock(p, door, view.view_in(camera_room), locked_down, now);
            if s.locked_door == Some(door) {
                s.mark_rooms(&view.rooms, now);
            }
            return Ok(actions);
        }
        if index == p.lock_release {
            return Ok(s.cmd_lock_release(p, now));
        }
        if index == p.lockdown {
            let Some(room) = self.scp079_camera_room(s.camera) else {
                return Ok(Vec::new());
            };
            let doors = self.scp079_room_doors(room);
            let actions = s.cmd_lockdown(p, room, &doors, Some(room), now);
            return Ok(actions);
        }
        if index == p.blackout_room {
            let camera_room = self.scp079_camera_room(s.camera);
            let camera_y = self
                .scp079_cameras
                .position_of(s.camera)
                .map_or(0.0, |p| p[1]);
            let controller = camera_room
                .and_then(|room| self.facility.room_light_controller(room, camera_y))
                .map(|id| (id, self.facility.lights_enabled(world, id)));
            let camera_zone = camera_room
                .map(|r| self.rooms.room_zone(r))
                .unwrap_or(zone::NONE);
            let actions = s.cmd_blackout_room(p, controller, camera_zone, now);
            if let Some(room) = camera_room {
                s.mark_rooms(&[room], now);
            }
            return Ok(actions);
        }
        if index == p.blackout_zone {
            let requested = i32::from(r.read_u8()?);
            return Ok(s.cmd_blackout_zone(p, requested, now));
        }
        if index == p.elevator {
            let group = i32::from(r.read_u8()?);
            // The chamber must be ready, at least one floor door unlocked, and a floor door
            // of the group in the camera's room.
            if !self.elevators.chamber_ready(group) {
                return Ok(Vec::new());
            }
            let doors = self.elevators.group_doors(group);
            let camera_room = self.scp079_camera_room(s.camera);
            let mut rooms = Vec::new();
            let mut any_unlocked = false;
            let mut in_camera_room = false;
            for (door, position) in &doors {
                let locks = self.scp079_door_locks(*door);
                any_unlocked |= locks == 0;
                let room = self.rooms.room_at(*position, self.physics.as_ref());
                if let Some(room) = room {
                    rooms.push(room);
                    in_camera_room |= Some(room) == camera_room;
                }
            }
            if !any_unlocked || !in_camera_room {
                return Ok(Vec::new());
            }
            return Ok(s.cmd_elevator(p, group, &rooms, conn, now));
        }
        if index == p.tesla {
            let Some(position) = self.scp079_cameras.position_of(s.camera) else {
                return Ok(Vec::new());
            };
            let gate = self
                .teslas
                .gate_positions()
                .find(|(_, gate)| scp079::Cameras::same_cell(position, *gate))
                .map(|(id, _)| id);
            let Some(gate) = gate else {
                return Ok(Vec::new());
            };
            if s.aux() < p.tesla_cost as f32 || !self.teslas_scp079_ready(gate, s, p) {
                return Ok(Vec::new());
            }
            let room = self.scp079_camera_room(s.camera);
            let previous = s.clone();
            let mut actions = s.cmd_tesla(p, room, conn, now);
            if !actions.iter().any(|a| matches!(a, Action::TeslaBurst)) {
                return Ok(actions);
            }
            // The burst goes through the gate state machine; only pay when it accepted.
            if self.scp079_burst_tesla(conn, gate, world, server, now) {
                actions.retain(|a| !matches!(a, Action::TeslaBurst));
                return Ok(actions);
            }
            // Refused: refund (the native handler checks IsReady before paying).
            *s = previous;
            return Ok(Vec::new());
        }
        if index == p.ping {
            return s.cmd_ping(p, payload, &self.waypoints, now);
        }
        if index == p.map {
            return s.cmd_map(p, payload);
        }
        if index == p.scanner_menu {
            let open = r.read_bool()?;
            return Ok(s.cmd_scanner_menu(p, open));
        }
        if index == p.scanner_zones {
            return s.cmd_scanner_zones(p, payload);
        }
        if index == p.scanner_team_filter {
            return s.cmd_scanner_teams(p, payload);
        }
        // The camera selectors and the speaker ability send no commands of their own.
        Ok(Vec::new())
    }

    fn teslas_scp079_ready(&self, gate: u32, s: &Scp079, p: &Params) -> bool {
        s.aux() >= p.tesla_cost as f32 && !self.teslas.is_in_progress(gate)
    }

    /// The door's SCP-079 view (locks, state, rooms), from the per-frame snapshot.
    fn scp079_door_view(&self, door: u32) -> Option<scp079::DoorViewRooms> {
        self.scp079_door_snapshot.get(&door).cloned()
    }

    fn scp079_door_permissions(&self, door: u32) -> Option<u16> {
        self.scp079_door_info.get(&door).map(|(perm, _)| *perm)
    }

    fn scp079_door_locks(&self, door: u32) -> u16 {
        self.scp079_door_snapshot.get(&door).map_or(0, |v| v.locks)
    }

    fn scp079_room_doors(&self, room: usize) -> Vec<DoorState> {
        self.scp079_door_snapshot
            .iter()
            .filter(|(_, view)| view.rooms.contains(&room))
            .map(|(&door, view)| DoorState {
                net_id: door,
                view: view.clone(),
                exact_state: self.scp079_door_info.get(&door).map_or(0.0, |(_, e)| *e),
            })
            .collect()
    }

    /// Every spectator connection (for the switch echo and the map sync).
    fn scp079_spectators(&self, players: &Players) -> Vec<ConnectionId> {
        self.order
            .iter()
            .copied()
            .filter(|&c| {
                c != HOST_CONNECTION
                    && players.get(c).is_some()
                    && self
                        .roles
                        .get(&c)
                        .is_some_and(|r| r.role == role::SPECTATOR)
            })
            .collect()
    }

    /// `Scp079RewardManager` hooks on a death (`TerminationRewards`).
    pub(crate) fn scp079_on_death(
        &mut self,
        victim: ConnectionId,
        kill: &DamageHandler,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(p) = self.scp079_params.clone() else {
            return;
        };
        let Some(victim_state) = self.roles.get(&victim).copied() else {
            return;
        };
        let victim_team = self.team_of(victim);
        let victim_room = self
            .rooms
            .room_at(victim_state.position, self.physics.as_ref());
        let tesla = matches!(
            kill.kind,
            Kind::Universal {
                translation: t,
                ..
            } if t == translation::TESLA
        );
        let attacker_team = kill
            .attacker
            .as_ref()
            .and_then(|a| self.spawnpoints.team(a.role as i32));
        let self_kill = kill
            .attacker
            .as_ref()
            .is_some_and(|a| players.get(victim).is_some_and(|h| h.net_id == a.net_id));
        let owners: Vec<ConnectionId> = self.scp079.keys().copied().collect();
        for owner in owners {
            let camera_room = self
                .scp079
                .get(&owner)
                .and_then(|s| self.scp079_camera_room(s.camera));
            if let Some(mut s) = self.scp079.remove(&owner) {
                s.termination_reward(
                    &p,
                    victim_state.role,
                    victim_team,
                    victim_room,
                    camera_room,
                    tesla,
                    attacker_team,
                    self_kill,
                    now,
                );
                self.scp079.insert(owner, s);
            }
        }
        // The last non-079 SCP died: the recontainer engages everything.
        if victim_team == team::SCPS as i32 && victim_state.role != role::SCP_079 {
            self.scp079_check_last_scp(players, world, server, now);
        }
    }

    /// `TeammateProtectionRewards.OnDamaged` and `HidStoppedReward`'s damage cooldown.
    pub(crate) fn scp079_on_damaged(
        &mut self,
        victim: ConnectionId,
        attacker: Option<ConnectionId>,
        handler: &DamageHandler,
        amount: f32,
        now: f64,
    ) {
        if matches!(handler.kind, Kind::MicroHid { .. }) {
            self.scp079_hid_damage_cooldown = now + scp079::HID_DAMAGE_COOLDOWN;
        }
        let Some(attacker) = attacker else {
            return;
        };
        if attacker == victim
            || matches!(handler.kind, Kind::Scp018 { .. } | Kind::Explosion { .. })
        {
            return;
        }
        let Some(attacker_handle) = self.players_net_id(attacker) else {
            return;
        };
        if let Some(teammate) = self.scp079_teammates.get_mut(&victim) {
            teammate.on_damaged(attacker_handle, amount, now);
        }
    }

    /// `HidStoppedReward.TryGrant`: a Micro-HID wound down (or its holder died) at ≥75% charge
    /// while an SCP (`includeZombies: false`) stood within √600 m of the holder and an SCP-079
    /// had marked the holder's room within the last 12 s. The grant clears the per-079-life
    /// availability flag and pays 50 experience with the `ExpGainHidStopped` HUD translation.
    /// `_microDamageCooldown` is checked only by `OnPhaseChanged` (the wind-down path);
    /// `OnAnyPlayerDied` calls `TryGrant` unconditionally.
    pub(crate) fn scp079_hid_stopped(
        &mut self,
        holder: ConnectionId,
        readiness: f32,
        now: f64,
        check_cooldown: bool,
    ) {
        if !self.scp079_hid_available || (check_cooldown && now < self.scp079_hid_damage_cooldown) {
            return;
        }
        let Some(state) = self
            .roles
            .get(&holder)
            .copied()
            .filter(|state| crate::roles::is_fpc(state.role))
        else {
            return;
        };
        let Some(room) = self.current_room(holder) else {
            return;
        };
        let teammates: Vec<crate::geometry::Vec3> = self
            .order
            .iter()
            .filter_map(|conn| self.roles.get(conn))
            .filter(|teammate| {
                crate::roles::is_scp(teammate.role)
                    && teammate.role != role::SCP_049_2
                    && crate::roles::is_fpc(teammate.role)
            })
            .map(|teammate| teammate.position)
            .collect();
        let Some(params) = self.scp079_params.clone() else {
            return;
        };
        let owners: Vec<ConnectionId> = self.scp079.keys().copied().collect();
        for owner in owners {
            let Some(mut s) = self.scp079.remove(&owner) else {
                continue;
            };
            crate::scp079::hid_stopped_reward(
                &mut s,
                &params,
                state.position,
                Some(room),
                readiness,
                &teammates,
                &mut self.scp079_hid_available,
                if check_cooldown {
                    self.scp079_hid_damage_cooldown
                } else {
                    f64::NEG_INFINITY
                },
                now,
            );
            self.scp079.insert(owner, s);
        }
    }

    fn players_net_id(&self, conn: ConnectionId) -> Option<u32> {
        // The session does not own the Players handles; the net id is cached at role set.
        self.scp079_net_ids.get(&conn).copied()
    }

    /// `Scp079Recontainer.OnServerRoleChanged`: no other SCP lives while a 079 does.
    fn scp079_check_last_scp(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let scp079_alive = self
            .roles
            .values()
            .any(|r| r.is_alive() && r.role == role::SCP_079);
        if !scp079_alive {
            return;
        }
        let other_scp = self.roles.values().any(|r| {
            r.is_alive()
                && r.role != role::SCP_079
                && self.spawnpoints.team(r.role as i32) == Some(team::SCPS as i32)
        });
        if other_scp {
            return;
        }
        if let Some(mut recontainer) = self.scp079_recontainer.take() {
            for a in recontainer.last_scp_died(true) {
                self.run_recontainer_action(a, players, world, server, now);
            }
            self.scp079_recontainer = Some(recontainer);
        }
    }

    /// The per-frame update of every SCP-079 and the recontainer.
    pub(crate) fn update_scp079(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        doors: Option<&Doors>,
        now: f64,
        dt: f32,
    ) -> Vec<Log> {
        let Some(p) = self.scp079_params.clone() else {
            return Vec::new();
        };
        // Refresh the door snapshot the commands and the update read.
        if let Some(doors) = doors {
            self.scp079_door_snapshot.clear();
            self.scp079_door_info.clear();
            self.scp079_door_forward.clear();
            self.scp079_door_interactable.clear();
            let rooms = &self.rooms;
            let physics = self.physics.as_ref();
            for (door, view, exact) in doors.scp079_doors(world, |p| rooms.room_at(p, physics)) {
                self.scp079_door_snapshot.insert(door, view);
                let permissions = doors
                    .scp079_door_info(world, door)
                    .map_or(0, |(perm, _)| perm);
                self.scp079_door_info.insert(door, (permissions, exact));
                if let Some(forward) = doors.door_forward(door) {
                    self.scp079_door_forward.insert(door, forward);
                }
                if doors.scp079_interactable(door) {
                    self.scp079_door_interactable.insert(door);
                }
            }
        }
        let mut logs = Vec::new();
        // Pending Ghostlight signal losses.
        for (conn, at) in std::mem::take(&mut self.scp079_pending_signal_loss) {
            if let Some(mut s) = self.scp079.remove(&conn) {
                let action = s.lose_signal(&p, at);
                self.scp079.insert(conn, s);
                logs.extend(self.run_scp079_action(conn, action, players, world, server, now));
            }
        }
        let owners: Vec<ConnectionId> = self.scp079.keys().copied().collect();
        for owner in owners {
            let Some(mut s) = self.scp079.remove(&owner) else {
                continue;
            };
            let camera_room = self.scp079_camera_room(s.camera);
            let locked_door = s
                .locked_door
                .and_then(|door| self.scp079_door_snapshot.get(&door).cloned());
            let lockdown_doors = camera_room
                .filter(|_| s.lockdown_room.is_some())
                .map(|room| self.scp079_room_doors(room))
                .unwrap_or_default();
            let speaking = self.voice.current_channel(owner, now) == Some(Channel::Proximity)
                && !self.is_muted(owner);
            let humans: Vec<ScannerHuman> = self
                .order
                .iter()
                .copied()
                .filter(|&c| c != HOST_CONNECTION && players.get(c).is_some())
                .filter_map(|c| {
                    let state = self.roles.get(&c)?;
                    if !crate::roles::is_human(state.role) || !state.is_alive() {
                        return None;
                    }
                    Some(ScannerHuman {
                        conn: c,
                        team: self.team_of(c),
                        position: state.position,
                        zone: self.rooms.zone_at(state.position, self.physics.as_ref()),
                    })
                })
                .collect();
            let waypoints = &self.waypoints;
            let player_ids = &self.scp079_player_ids;
            let ctx = UpdateContext {
                now,
                dt,
                camera_room,
                locked_door,
                lockdown_doors: &lockdown_doors,
                speaking,
                humans: &humans,
                room_center: &|p| {
                    let c = coords(p);
                    [
                        c[0] as f32 * crate::zones::GRID_SCALE[0],
                        p[1],
                        c[2] as f32 * crate::zones::GRID_SCALE[2],
                    ]
                },
                player_of: &|c| player_ids.get(&c).copied().unwrap_or(0),
                relative: &|p| waypoints.relative(p),
            };
            let actions = s.update(&p, &ctx);
            self.scp079.insert(owner, s);
            for a in actions {
                logs.extend(self.run_scp079_action(owner, a, players, world, server, now));
            }
        }
        logs.extend(self.update_scp079_recontainer(players, world, server, now));
        logs
    }

    /// `Scp079Recontainer.Update`.
    fn update_scp079_recontainer(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let Some(mut recontainer) = self.scp079_recontainer.take() else {
            return Vec::new();
        };
        let (engaged, total) = self.generators.engaged_count();
        let glass_broken = recontainer
            .glass
            .is_some_and(|id| self.windows.is_broken(id));
        let scp079_alive = self
            .roles
            .values()
            .any(|r| r.is_alive() && r.role == role::SCP_079);
        let warhead_detonated = self.warhead().is_some_and(|w| w.detonated());
        let actions = recontainer.update(
            engaged,
            total,
            glass_broken,
            scp079_alive,
            warhead_detonated,
            now,
        );
        self.scp079_recontainer = Some(recontainer);
        let mut logs = Vec::new();
        for a in actions {
            logs.extend(self.run_recontainer_action(a, players, world, server, now));
        }
        logs
    }

    /// `Cassie079RecontainAnnouncement.OnFinishedPlaying`: begin the overcharge when the countdown
    /// has actually finished playing on the clients.
    pub(crate) fn on_recontainment_countdown_finished(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let Some(mut recontainer) = self.scp079_recontainer.take() else {
            return Vec::new();
        };
        let attacker = recontainer
            .glass
            .and_then(|id| self.windows.windows.get(&id).and_then(|w| w.last_attacker));
        let actions = recontainer.on_countdown_finished(attacker, now);
        self.scp079_recontainer = Some(recontainer);
        let mut logs = Vec::new();
        for a in actions {
            logs.extend(self.run_recontainer_action(a, players, world, server, now));
        }
        logs
    }

    /// One recontainer action against the facility.
    fn run_recontainer_action(
        &mut self,
        action: scp079::recontainer::Action,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        use scp079::recontainer::{Action as R, Subtitle};
        match action {
            R::Announce { content, subtitle } => {
                use crate::announcements::{Part, Payload, Subtitles};

                let is_countdown = matches!(subtitle, Subtitle::OverchargeIn { .. });
                let countdown_delay = matches!(subtitle, Subtitle::OverchargeIn { delay: true });
                let part = |kind: u8, data: Vec<String>| Part { kind, data };
                let parts: Vec<Part> = match subtitle {
                    Subtitle::Progress { engaged, total } => vec![part(
                        crate::subtitles::ty::GENERATORS_ACTIVATED,
                        vec![engaged.to_string(), total.to_string()],
                    )],
                    Subtitle::AllEngaged => {
                        let (engaged, total) = self.generators.engaged_count();
                        vec![
                            part(
                                crate::subtitles::ty::GENERATORS_ACTIVATED,
                                vec![engaged.to_string(), total.to_string()],
                            ),
                            part(crate::subtitles::ty::ALL_GENERATORS_ENGAGED, Vec::new()),
                        ]
                    }
                    Subtitle::OverchargeIn { .. } => {
                        vec![part(crate::subtitles::ty::OVERCHARGE_IN, Vec::new())]
                    }
                    Subtitle::OperationalMode => {
                        vec![part(crate::subtitles::ty::OPERATIONAL_MODE, Vec::new())]
                    }
                    Subtitle::None => vec![],
                };
                // `Scp079Recontainer.PlayAnnouncement`: the countdown uses the dedicated
                // `Cassie079RecontainAnnouncement` so the overcharge starts on playback finish;
                // the other lines are normal `CassieAnnouncement`s. The queue uppercases the
                // lowercase config text and the client builds each English subtitle from
                // `Subtitles.txt` and the sent `Part` data.
                let payload = Payload {
                    content,
                    background: true,
                    subtitles: Subtitles::Translation(parts),
                };
                let announcement = if is_countdown {
                    crate::cassie::Announcement::recontainment(payload, countdown_delay)
                } else {
                    crate::cassie::Announcement::new(payload, 0.0, 1.0)
                };
                self.cassie_enqueue(announcement);
                Vec::new()
            }
            R::Gates { open, locked } => {
                let gates = self
                    .scp079_recontainer
                    .as_ref()
                    .map(|r| r.gates.clone())
                    .unwrap_or_default();
                for door in gates {
                    self.pending_door_ops
                        .push(crate::doors::DoorOp::SetOpen { door, open });
                    self.pending_door_ops
                        .push(crate::doors::DoorOp::ChangeLock {
                            door,
                            reason: lock::SPECIAL_DOOR_FEATURE,
                            state: locked,
                        });
                }
                Vec::new()
            }
            R::GatesPassableFor106 => {
                let gates = self
                    .scp079_recontainer
                    .as_ref()
                    .map(|r| r.gates.clone())
                    .unwrap_or_default();
                for door in gates {
                    self.pending_door_ops
                        .push(crate::doors::DoorOp::SetScp106Passable {
                            door,
                            passable: true,
                        });
                }
                Vec::new()
            }
            R::Kill079 { attacker } => {
                let owners: Vec<ConnectionId> = self.scp079.keys().copied().collect();
                let mut killed = false;
                let attacker = attacker.and_then(|a| self.attacker(a, players));
                for owner in owners {
                    // `TryKill079`: RecontainmentDamageHandler with a footprint, otherwise
                    // UniversalDamageHandler(-1, Recontained).
                    let handler = DamageHandler::recontainment(attacker.clone());
                    killed |= self.kill(owner, &handler, players, world, server, now);
                }
                if let Some(r) = &mut self.scp079_recontainer {
                    r.set_kill_result(killed);
                }
                if killed {
                    vec!["SCP-079 recontained".to_owned()]
                } else {
                    Vec::new()
                }
            }
            R::LockHcz { .. } => {
                let warhead_in_progress = self.warhead().is_some_and(|w| w.in_progress());
                let mut locked = Vec::new();
                for (door, view, _) in self.scp079_door_snapshot.iter().map(|(&d, v)| {
                    let exact = self.scp079_door_info.get(&d).map_or(0.0, |(_, e)| *e);
                    (d, v.clone(), exact)
                }) {
                    let perm = self.scp079_door_info.get(&door).map_or(0, |(p, _)| *p);
                    let in_hcz = view
                        .rooms
                        .iter()
                        .any(|&r| self.rooms.room_zone(r) == zone::HEAVY_CONTAINMENT);
                    let is_gate = self
                        .scp079_recontainer
                        .as_ref()
                        .is_some_and(|r| r.gates.contains(&door));
                    if perm == 0 && in_hcz && !is_gate && !view.checkpoint {
                        self.pending_door_ops.push(crate::doors::DoorOp::SetOpen {
                            door,
                            open: view.open && warhead_in_progress,
                        });
                        self.pending_door_ops
                            .push(crate::doors::DoorOp::ChangeLock {
                                door,
                                reason: lock::NO_POWER,
                                state: true,
                            });
                        locked.push(door);
                    }
                }
                if let Some(r) = &mut self.scp079_recontainer {
                    r.set_locked_doors(locked);
                }
                Vec::new()
            }
            R::FlickerHcz => {
                let duration = self
                    .scp079_recontainer
                    .as_ref()
                    .map_or(10.0, |r| r.lockdown_duration);
                self.overcharge(world, Some(zone::HEAVY_CONTAINMENT), duration);
                Vec::new()
            }
            R::UnlockHcz => {
                let locked = self
                    .scp079_recontainer
                    .as_ref()
                    .map(|r| r.locked_doors().to_vec())
                    .unwrap_or_default();
                // The elevator destination doors whose chamber is ready reopen.
                let mut reopen = std::collections::HashSet::new();
                for group in crate::elevators::group::ALL {
                    if self.elevators.chamber_ready(group)
                        && let Some(level) = self.elevators.destination(group)
                        && let Some((door, _)) = self.elevators.group_doors(group).get(level)
                    {
                        reopen.insert(*door);
                    }
                }
                for door in locked {
                    self.pending_door_ops
                        .push(crate::doors::DoorOp::ChangeLock {
                            door,
                            reason: lock::NO_POWER,
                            state: false,
                        });
                    if reopen.contains(&door) {
                        self.pending_door_ops
                            .push(crate::doors::DoorOp::SetOpen { door, open: true });
                    }
                }
                Vec::new()
            }
            R::EngageAll => {
                self.engage_all_generators(world);
                Vec::new()
            }
        }
    }

    /// `Scp079DoorLockChanger` targets one `DoorVariant`; the room lockdown and the recontainer
    /// deliberately affect every component of an object instead.
    fn queue_scp079_lock(&mut self, door: u32, reason: u16, state: bool) {
        let op = if reason == crate::doors::lock::REGULAR_079 {
            crate::doors::DoorOp::ChangeLockSingle {
                door,
                reason,
                state,
            }
        } else {
            crate::doors::DoorOp::ChangeLock {
                door,
                reason,
                state,
            }
        };
        self.pending_door_ops.push(op);
    }

    /// One SCP-079 action against the facility.
    pub(crate) fn run_scp079_action(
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
                self.send_scp079_rpc(owner, index, payload, &to, players, server, now);
                Vec::new()
            }
            Action::DoorInteract { door } => {
                // The interaction itself runs against the Doors registry in the main loop;
                // the session queues it and pays when the state changed.
                self.pending_door_ops
                    .push(crate::doors::DoorOp::Scp079Interact { owner, door });
                Vec::new()
            }
            Action::DoorLock {
                door,
                reason,
                state,
            } => {
                self.queue_scp079_lock(door, reason, state);
                Vec::new()
            }
            Action::DoorSetOpen { door, open } => {
                self.pending_door_ops
                    .push(crate::doors::DoorOp::SetOpen { door, open });
                Vec::new()
            }
            Action::ElevatorSend { group } => {
                if let Some(next) = self.elevators.next_level(group) {
                    self.elevators
                        .set_destination(&self.schema, world, group, next, false);
                }
                Vec::new()
            }
            Action::TeslaBurst => {
                // The gate was validated in the command; the burst hook runs there.
                Vec::new()
            }
            Action::BlackoutRoom { seconds } => {
                if let Some(s) = self.scp079.get(&owner)
                    && let Some(room) = self.scp079_camera_room(s.camera)
                {
                    self.blackout(Some(room), seconds, world);
                }
                Vec::new()
            }
            Action::BlackoutZone { zone, seconds } => {
                self.overcharge(world, Some(zone), seconds);
                Vec::new()
            }
            Action::MarkRooms { rooms } => {
                if let Some(s) = self.scp079.get_mut(&owner) {
                    s.mark_rooms(&rooms, now);
                }
                Vec::new()
            }
            Action::ScanEffect { target, duration } => {
                self.effects.enable(
                    target,
                    crate::effects::Effect::Scanned,
                    duration,
                    self.simulation_now,
                    players,
                    world,
                );
                Vec::new()
            }
            Action::CameraChanged => {
                if let Some(s) = self.scp079.get(&owner) {
                    self.set_tesla_079_camera(owner, self.scp079_cameras.position_of(s.camera));
                }
                Vec::new()
            }
        }
    }

    /// `SubroutineBase.ServerSendRpc` with SCP-079's recipient rules.
    #[allow(clippy::too_many_arguments)]
    fn send_scp079_rpc(
        &self,
        owner: ConnectionId,
        index: u8,
        payload: Vec<u8>,
        to: &Recipients,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let (Some(handle), Some(state)) = (players.get(owner), self.roles.get(&owner)) else {
            return;
        };
        let msg = SubroutineMessage {
            index,
            target: handle.player_id,
            role: state.role,
            payload,
        };
        let mut w = NetworkWriter::new();
        msg.write(&mut w);
        let packed = mirror_proto::pack(self.network.subroutine_id, w.as_bytes());
        for &receiver in &self.order {
            if receiver == HOST_CONNECTION || players.get(receiver).is_none() {
                continue;
            }
            let send = match to {
                Recipients::All => true,
                Recipients::Only(list) => list.contains(&receiver),
                Recipients::OwnerAndSpectators => {
                    receiver == owner || self.spectating.is_spectating(receiver, handle.net_id)
                }
                Recipients::Spectators => self
                    .roles
                    .get(&receiver)
                    .is_some_and(|r| r.role == role::SPECTATOR),
                Recipients::EveryoneButOwner => receiver != owner,
                Recipients::Ping {
                    position,
                    processor,
                } => {
                    let Some(r) = self.roles.get(&receiver) else {
                        continue;
                    };
                    if r.role == role::SPECTATOR {
                        true
                    } else if self.spawnpoints.team(r.role as i32) == Some(team::SCPS as i32) {
                        if crate::roles::is_fpc(r.role) {
                            let range = scp079::PING_RANGES
                                .get(*processor as usize)
                                .copied()
                                .unwrap_or(60.0);
                            sqr_distance(r.position, *position) < range * range
                        } else {
                            true
                        }
                    } else {
                        false
                    }
                }
            };
            if send {
                server.send_packed(receiver, &packed, RELIABLE, now);
            }
        }
    }

    /// After a queued `Scp079Interact` ran: pay the cost and confirm when the state changed.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn scp079_door_interacted(
        &mut self,
        owner: ConnectionId,
        door: u32,
        interaction: Interaction,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if !matches!(interaction, Interaction::Opened(_) | Interaction::Closed(_)) {
            return;
        }
        let Some(p) = self.scp079_params.clone() else {
            return;
        };
        let Some(mut s) = self.scp079.remove(&owner) else {
            return;
        };
        let view = self.scp079_door_snapshot.get(&door).cloned();
        let required = self.scp079_door_info.get(&door).map_or(0, |(p, _)| *p);
        let now_open = matches!(interaction, Interaction::Opened(_));
        let rooms = view.as_ref().map(|v| v.rooms.clone()).unwrap_or_default();
        let actions = s.door_toggled(&p, door, &rooms, required, now_open, now);
        // HumanBlockingRewards / TeammateProtectionRewards hook every door interaction.
        let blocked = self.scp079_blocking_reward(&p, &mut s, door, &rooms, now);
        let protection = self.scp079_protection_reward(&p, &mut s, door, now);
        self.scp079.insert(owner, s);
        for a in actions {
            self.run_scp079_action(owner, a, players, world, server, now);
        }
        let _ = (blocked, protection);
    }

    /// `HumanBlockingRewards.ProcessBlockage`.
    fn scp079_blocking_reward(
        &mut self,
        p: &Params,
        s: &mut Scp079,
        door: u32,
        rooms: &[usize],
        now: f64,
    ) -> bool {
        let Some(view) = self.scp079_door_snapshot.get(&door) else {
            return false;
        };
        if view.open {
            return false;
        }
        let Some(position) = self.door_targets.get(&door).copied() else {
            return false;
        };
        let players: Vec<(i32, Vec3, Vec3)> = self
            .order
            .iter()
            .copied()
            .filter(|&c| c != HOST_CONNECTION)
            .filter_map(|c| {
                let state = self.roles.get(&c)?;
                if !state.is_alive() || !crate::roles::is_fpc(state.role) {
                    return None;
                }
                let room = self.rooms.room_at(state.position, self.physics.as_ref())?;
                if !rooms.contains(&room) {
                    return None;
                }
                Some((self.team_of(c), state.position, self.velocity(c)))
            })
            .collect();
        let mut last = self.scp079_last_block;
        let granted = s.blocking_reward(p, position, &players, &mut last, now);
        self.scp079_last_block = last;
        granted
    }

    /// `TeammateProtectionRewards.CheckBlock`: only doors locked by 079 count.
    fn scp079_protection_reward(&mut self, p: &Params, s: &mut Scp079, door: u32, now: f64) -> i32 {
        let Some(view) = self.scp079_door_snapshot.get(&door) else {
            return 0;
        };
        if view.open || view.locks & (lock::REGULAR_079 | lock::LOCKDOWN_079) == 0 {
            return 0;
        }
        let Some(position) = self.door_targets.get(&door).copied() else {
            return 0;
        };
        // The door's local z: the forward axis of its object.
        let forward = self
            .scp079_door_forward
            .get(&door)
            .copied()
            .unwrap_or([0.0, 0.0, 1.0]);
        let door_z = |p: Vec3| crate::geometry::dot(crate::geometry::sub(p, position), forward);
        let mut teammates: Vec<(Vec3, scp079::TrackedTeammate)> = self
            .scp079_teammates
            .iter()
            .filter_map(|(&c, t)| {
                let state = self.roles.get(&c)?;
                Some((state.position, t.clone()))
            })
            .collect();
        let attacker_positions: std::collections::HashMap<u32, Vec3> = self
            .order
            .iter()
            .copied()
            .filter_map(|c| {
                let net_id = self.scp079_net_ids.get(&c).copied()?;
                let state = self.roles.get(&c)?;
                Some((net_id, state.position))
            })
            .collect();
        let mut cooldown = self.scp079_protection_cooldown;
        let reward = scp079::protection_reward(
            &mut teammates,
            &attacker_positions,
            door_z,
            &mut cooldown,
            now,
        );
        self.scp079_protection_cooldown = cooldown;
        // Write the cleared trackers back (only the teammates that were still tracked).
        let conns: Vec<ConnectionId> = self
            .scp079_teammates
            .keys()
            .copied()
            .filter(|c| self.roles.contains_key(c))
            .collect();
        for (c, (_, tracker)) in conns.into_iter().zip(teammates) {
            if let Some(t) = self.scp079_teammates.get_mut(&c) {
                *t = tracker;
            }
        }
        if reward > 0 {
            s.grant_exp(
                p,
                reward,
                scp079::hud::EXP_GAIN_TEAMMATE_PROTECTION,
                role::NONE,
            );
        }
        reward
    }
}
