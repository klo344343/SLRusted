//! Shared registration and room-object interactions.

use super::Session;
use crate::doors::{Doors, lock};
use crate::players::Players;
use sl_net::server::RELIABLE;
use sl_net::{ConnectionId, MirrorServer, world::World};
use sl_proto::ObjectTemplate;

impl Session {
    #[allow(clippy::too_many_arguments)]
    pub fn register_facility_object(
        &mut self,
        id: u32,
        template: &ObjectTemplate,
        position: [f32; 3],
        rotation: [f32; 4],
        room: Option<usize>,
        world: &mut World,
    ) {
        self.facility
            .add(id, template, position, rotation, room, &self.schema, world);
        self.windows
            .add_from_template(id, template, position, rotation);
        self.add_intercom(id, template, position);
        self.add_workstation(id, template, position, rotation);
        self.register_candy_bowl(id, template, position, rotation);
        if template.behaviour_index("TeslaGate").is_some()
            && let Err(error) = self.add_tesla(id, template, position, rotation)
        {
            eprintln!("Tesla Gate unavailable at net id {id}: {error}");
        }
    }

    /// Registers the damageable doors (`Doors::damageable_components`) so explosions can find
    /// their net id and object position. Doors do not move, so this runs once per round.
    pub fn set_door_targets(&mut self, components: Vec<(u32, usize, [f32; 3])>) {
        self.door_targets.clear();
        for (net_id, _, position) in components {
            self.door_targets.entry(net_id).or_insert(position);
        }
    }

    pub fn coffee_handles(&self, id: u32) -> bool {
        self.facility.coffee_handles(id)
    }

    pub fn interact_coffee(
        &mut self,
        conn: ConnectionId,
        target: u32,
        collider: u8,
        world: &mut World,
    ) -> bool {
        if !self.can_interact(conn) {
            return true;
        }
        let Some(role) = self.roles.get(&conn) else {
            return true;
        };
        if let Some(curve) =
            self.facility
                .drink(&self.schema, world, conn, target, collider, role.position)
        {
            // Coffee: TotalRegenerationTime=15, TotalHpToRegenerate=50.
            self.medicines
                .add_regeneration(conn, curve, 15.0, 50.0, self.simulation_now);
        }
        true
    }

    /// `ReferenceHub.TryGetCurrentRoom`: the room index of the player's position.
    pub fn current_room(&self, conn: ConnectionId) -> Option<usize> {
        let role = self.roles.get(&conn)?;
        self.rooms.room_at(role.position, self.physics.as_ref())
    }

    /// Every generated room with `RoomIdentifier.Name == name`.
    pub fn rooms_named(&self, name: i32) -> Vec<usize> {
        self.rooms.rooms_named(name)
    }

    /// The player's camera (`ReferenceHub.PlayerCameraReference` replacement): position and
    /// the yaw/pitch the FPC reports.
    pub fn camera_of(&self, conn: ConnectionId) -> Option<crate::geometry::Camera> {
        let state = self.roles.get(&conn)?;
        Some(self.camera(conn, state))
    }

    /// `RoomIdentifier.Name` of the room at `index`.
    pub fn room_name(&self, index: usize) -> Option<i32> {
        self.rooms.room_name(index)
    }

    pub fn room_position(&self, room: usize) -> Option<[f32; 3]> {
        self.rooms.room_position(room)
    }

    pub fn room_count(&self) -> usize {
        self.rooms.room_count()
    }

    pub fn room_has_light(&self, room: usize) -> bool {
        self.facility.has_light(room)
    }

    /// `NetworkUtils.SendToAuthenticated`: a message to everyone whose client is ready.
    pub fn send_to_authenticated(&self, server: &mut MirrorServer, payload: &[u8], now: f64) {
        for &conn in &self.order {
            if server.is_ready(conn) {
                server.send_packed(conn, payload, RELIABLE, now);
            }
        }
    }

    /// `RoomIdentifier.Zone` of a room index.
    pub fn room_zone(&self, room: usize) -> i32 {
        self.rooms.room_zone(room)
    }

    /// `LockdownCommand.Lockdown`: the admin lock on every door in `zone` (all when `None`),
    /// or its removal.
    pub fn set_lockdown(
        &mut self,
        world: &mut World,
        doors: &mut Doors,
        zone: Option<i32>,
        locked: bool,
    ) {
        for door in doors.ra_doors(world) {
            if zone.is_some_and(|z| door.room.is_none_or(|r| self.rooms.room_zone(r) != z)) {
                continue;
            }
            doors.change_component_lock(
                world,
                (door.net_id, door.component),
                lock::ADMIN_COMMAND,
                locked,
            );
        }
    }

    /// `LockdownCommand`'s `Timing.CallDelayed(duration, ...)`: a non-zero duration schedules
    /// the unlock.
    pub fn schedule_lockdown_unlock(&mut self, zone: Option<i32>, duration: f32, now: f64) {
        self.lockdown_unlock = (duration != 0.0).then(|| (zone, now + f64::from(duration)));
    }

    /// The scheduled lockdown unlock, once its time has come.
    pub fn update_lockdown(&mut self, world: &mut World, doors: &mut Doors, now: f64) {
        let Some((zone, at)) = self.lockdown_unlock else {
            return;
        };
        if now < at {
            return;
        }
        self.lockdown_unlock = None;
        self.set_lockdown(world, doors, zone, false);
    }

    pub fn blackout(&mut self, room: Option<usize>, seconds: f32, world: &mut World) -> usize {
        self.facility.blackout(&self.schema, world, room, seconds)
    }

    /// `OverchargeCommand`: flickers every room light in `zone` (all rooms when `None`).
    pub fn overcharge(&mut self, world: &mut World, zone: Option<i32>, seconds: f32) -> usize {
        self.facility
            .blackout_zone(&self.schema, world, &self.rooms, zone, seconds)
    }

    pub fn set_room_color(&mut self, room: Option<usize>, color: [f32; 4], world: &mut World) {
        self.facility.set_color(&self.schema, world, room, color);
    }

    pub fn destroy_scp244_for_warhead(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> usize {
        self.searches
            .destroy_scp244_pickups(world, server, now, &self.waypoints, |id, serial| {
                Self::retire_pickup_state(
                    &mut self.inventories,
                    &mut self.lockers,
                    &mut self.pocket_dimension,
                    id,
                    serial,
                );
            })
    }

    /// Flushes any `DoorOp`s queued during firearm/throwable/Micro-HID/Jailbird/SCP-079 updates
    /// against `doors` and updates collision group states for any doors that opened or broke.
    /// The optional server/players let SCP-079's door interaction send its denial RPCs and pay
    /// its cost once the state changed.
    pub fn flush_door_ops_with(
        &mut self,
        world: &mut World,
        doors: &mut Doors,
        server: Option<&mut MirrorServer>,
        players: Option<&Players>,
        now: f64,
    ) {
        if self.pending_door_ops.is_empty() {
            return;
        }
        let warhead_in_progress = self.warhead.as_ref().is_some_and(|w| w.in_progress());
        let mut server = server;
        for op in std::mem::take(&mut self.pending_door_ops) {
            match op {
                crate::doors::DoorOp::DamageByNetId {
                    net_id,
                    damage,
                    damage_type,
                } => {
                    doors.damage_by_net_id(world, net_id, damage, damage_type);
                }
                crate::doors::DoorOp::ForceOpenBreakable { net_id } => {
                    doors.force_open_breakable(world, net_id);
                }
                crate::doors::DoorOp::LockdownRoom2176 {
                    room,
                    lockdown_duration,
                } => {
                    let rooms = &self.rooms;
                    let physics = self.physics.as_ref();
                    doors.lockdown_room_2176(
                        world,
                        room,
                        lockdown_duration,
                        warhead_in_progress,
                        |pos| rooms.room_at(pos, physics),
                    );
                }
                crate::doors::DoorOp::SetScp106Passable { door, passable } => {
                    doors.set_scp106_passable(door, passable);
                }
                crate::doors::DoorOp::ChangeLock {
                    door,
                    reason,
                    state,
                } => {
                    doors.change_lock(world, door, reason, state);
                }
                crate::doors::DoorOp::ChangeLockSingle {
                    door,
                    reason,
                    state,
                } => {
                    doors.change_lock_single_first(world, door, reason, state);
                }
                crate::doors::DoorOp::SetOpen { door, open } => {
                    doors.set_open(world, door, open);
                }
                crate::doors::DoorOp::PryGate { door } => {
                    let Some(server) = server.as_deref_mut() else {
                        continue;
                    };
                    doors.try_pry_gate(world, server, door, now);
                }
                crate::doors::DoorOp::Scp079Interact { owner, door } => {
                    let Some(server) = server.as_deref_mut() else {
                        continue;
                    };
                    let interaction = doors.scp079_interact(world, server, door, now);
                    if let Some(players) = players {
                        self.scp079_door_interacted(
                            owner,
                            door,
                            interaction,
                            players,
                            world,
                            server,
                            now,
                        );
                    }
                }
            }
        }
    }

    /// The variant without the SCP-079 interaction feedback (tests and callers without a
    /// server handle).
    pub fn flush_door_ops(&mut self, world: &mut World, doors: &mut Doors) {
        self.flush_door_ops_with(world, doors, None, None, self.last_update.unwrap_or(0.0));
    }

    /// The map-update flush: everything except SCP-079's interactions (those need the server
    /// handle and the cost feedback, and flush after the gameplay update).
    pub(crate) fn flush_map_door_ops(&mut self, world: &mut World, doors: &mut Doors) {
        if self.pending_door_ops.is_empty() {
            return;
        }
        let warhead_in_progress = self.warhead.as_ref().is_some_and(|w| w.in_progress());
        let ops = std::mem::take(&mut self.pending_door_ops);
        for op in ops {
            match op {
                crate::doors::DoorOp::Scp079Interact { .. }
                | crate::doors::DoorOp::PryGate { .. } => {
                    self.pending_door_ops.push(op);
                }
                crate::doors::DoorOp::DamageByNetId {
                    net_id,
                    damage,
                    damage_type,
                } => {
                    doors.damage_by_net_id(world, net_id, damage, damage_type);
                }
                crate::doors::DoorOp::ForceOpenBreakable { net_id } => {
                    doors.force_open_breakable(world, net_id);
                }
                crate::doors::DoorOp::LockdownRoom2176 {
                    room,
                    lockdown_duration,
                } => {
                    let rooms = &self.rooms;
                    let physics = self.physics.as_ref();
                    doors.lockdown_room_2176(
                        world,
                        room,
                        lockdown_duration,
                        warhead_in_progress,
                        |pos| rooms.room_at(pos, physics),
                    );
                }
                crate::doors::DoorOp::SetScp106Passable { door, passable } => {
                    doors.set_scp106_passable(door, passable);
                }
                crate::doors::DoorOp::ChangeLock {
                    door,
                    reason,
                    state,
                } => {
                    doors.change_lock(world, door, reason, state);
                }
                crate::doors::DoorOp::ChangeLockSingle {
                    door,
                    reason,
                    state,
                } => {
                    doors.change_lock_single_first(world, door, reason, state);
                }
                crate::doors::DoorOp::SetOpen { door, open } => {
                    doors.set_open(world, door, open);
                }
            }
        }
    }
}
