//! The LCZ decontamination in the round: the controller's events applied to doors, elevators,
//! subtitles and the `Decontaminating` effect.

use mirror_proto::{message_id, pack};
use sl_net::server::RELIABLE;
use sl_net::world::{HOST_CONNECTION, World};
use sl_net::{ConnectionId, MirrorServer};
use sl_proto::ObjectTemplate;

use super::{Log, Session};
use crate::decontamination::{AutoBroadcast, Decontamination, Event, KILL_CHECK_INTERVAL, Status};
use crate::doors::{Doors, OpenerEvent, lock};
use crate::effects::Effect;
use crate::elevators::group;
use crate::players::Players;
use crate::zones::{Rooms, zone};

/// `DecontaminationController.GroupsToLock`.
const GROUPS_TO_LOCK: [i32; 4] = [
    group::LCZ_A01,
    group::LCZ_A02,
    group::LCZ_B01,
    group::LCZ_B02,
];
/// `DisableElevators` sends every locked chamber to this level.
const EVACUATION_LEVEL: usize = 1;

impl Session {
    /// Enables the LCZ decontamination with the scene's controller.
    pub fn set_decontamination(&mut self, net_id: u32, template: &ObjectTemplate) -> bool {
        self.decontamination = Decontamination::new(net_id, template);
        self.decontamination.is_some()
    }

    /// The facility's rooms, for zone checks.
    pub fn set_rooms(&mut self, rooms: Rooms) {
        self.rooms = rooms;
    }

    pub fn decontamination(&self) -> Option<&Decontamination> {
        self.decontamination.as_ref()
    }

    /// Supplies the game's `auto_decon_broadcast_*` setting and the `Broadcast` RPC target.
    pub fn set_decontamination_broadcast(&mut self, config: AutoBroadcast) -> bool {
        let Some(d) = &mut self.decontamination else {
            return false;
        };
        d.set_auto_broadcast(config);
        true
    }

    pub fn set_decontamination_time_offset(
        &mut self,
        value: f32,
        world: &mut World,
        now: f64,
    ) -> bool {
        let Some(d) = &mut self.decontamination else {
            return false;
        };
        d.set_time_offset(&self.schema, world, value, now);
        true
    }

    /// `DecontaminationOverride = status` (the `decontamination` command). Returns false
    /// without a controller.
    pub fn set_decontamination_status(
        &mut self,
        status: Status,
        world: &mut World,
        doors: &mut Doors,
    ) -> bool {
        let Some(d) = &mut self.decontamination else {
            return false;
        };
        let events = d.set_status(&self.schema, world, status);
        self.apply_decontamination(events, world, doors);
        true
    }

    /// `ServersideSetup` at the start of the round.
    pub(super) fn start_decontamination(&mut self, world: &mut World, now: f64) {
        if let Some(d) = &mut self.decontamination {
            d.start(&self.schema, world, now);
        }
    }

    /// `DecontaminationController.Update` (from `update_map`): the phases due now.
    pub(super) fn update_decontamination_map(
        &mut self,
        world: &mut World,
        doors: &mut Doors,
        now: f64,
        simulation_dt: Option<f32>,
    ) {
        let round_started = self.round.started();
        let Some(d) = &mut self.decontamination else {
            return;
        };
        // `DecontaminationController.Update` calls `ServersideSetup()` before `UpdateTime()`,
        // including on frames where the override was cleared after the round began.
        d.ensure_started(&self.schema, world, now, round_started);
        let events = match simulation_dt {
            Some(dt) => d.update_with_delta(&self.schema, world, now, dt),
            None => d.update(&self.schema, world, now),
        };
        self.apply_decontamination(events, world, doors);
    }

    /// The door and elevator side of the events; the rest waits for `update`, which has the
    /// players.
    fn apply_decontamination(&mut self, events: Vec<Event>, world: &mut World, doors: &mut Doors) {
        let rooms = &self.rooms;
        let physics = self.physics.as_ref();
        for event in &events {
            match event {
                Event::Announce { .. } | Event::PhaseAdvanced { .. } => {}
                Event::Broadcast { .. } => {}
                Event::Evacuate => doors
                    .trigger_event(world, OpenerEvent::DeconEvac, |p| rooms.zone_at(p, physics)),
                Event::Finish => {
                    doors.decontamination_finished(world);
                    doors.trigger_event(world, OpenerEvent::DeconFinish, |p| {
                        rooms.zone_at(p, physics)
                    });
                    // DisableElevators.
                    for g in GROUPS_TO_LOCK {
                        self.elevators
                            .lock_group(world, doors, g, lock::DECONT_LOCKDOWN, true);
                        if self.elevators.destination(g) != Some(EVACUATION_LEVEL) {
                            self.elevators.set_destination(
                                &self.schema,
                                world,
                                g,
                                EVACUATION_LEVEL,
                                true,
                            );
                        }
                    }
                }
                Event::Reset => {
                    // EnableElevators, then ServerDisableDecontamination.
                    for g in GROUPS_TO_LOCK {
                        self.elevators
                            .lock_group(world, doors, g, lock::DECONT_LOCKDOWN, false);
                    }
                    doors.trigger_event(world, OpenerEvent::DeconReset, |p| {
                        rooms.zone_at(p, physics)
                    });
                }
            }
        }
        self.decontamination_events.extend(events);
    }

    /// The player side: subtitles and `KillPlayers`.
    pub(super) fn update_decontamination(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        simulation_now: f64,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        // CurrentRoomPlayerCache.
        let alive: Vec<(ConnectionId, [f32; 3])> = self
            .order
            .iter()
            .filter_map(|c| {
                let r = self.roles.get(c)?;
                r.is_alive().then_some((*c, r.position))
            })
            .collect();
        let mut current = Vec::with_capacity(alive.len());
        for &(conn, position) in &alive {
            let body_zone = self.rooms.track(conn, position, self.physics.as_ref());
            // `IsAudibleForClient`: SCP-079 listens from its camera room. Gas still uses
            // `GetLastKnownZone` of the tracked body.
            let listening_zone = self
                .scp079_camera(conn)
                .map_or(body_zone, |camera| self.room_zone_of_camera(camera));
            current.push((conn, listening_zone));
        }
        for event in std::mem::take(&mut self.decontamination_events) {
            match event {
                Event::Announce { message, global } => {
                    // IsAudibleForClient: everyone for a global phase, else players in the zone
                    // and spectators currently observing one of them.
                    for &conn in &self.order {
                        let inside = current
                            .iter()
                            .any(|&(c, z)| c == conn && z == zone::LIGHT_CONTAINMENT);
                        let observes_inside =
                            self.spectating
                                .target_of(conn)
                                .is_some_and(|target_net_id| {
                                    current.iter().any(|&(target_conn, z)| {
                                        z == zone::LIGHT_CONTAINMENT
                                            && players.get(target_conn).is_some_and(|target| {
                                                target.net_id == target_net_id
                                            })
                                    })
                                });
                        if conn != HOST_CONNECTION && (global || inside || observes_inside) {
                            server.send_packed(conn, &message, RELIABLE, now);
                        }
                    }
                }
                Event::Broadcast {
                    net_id,
                    component_index,
                    text,
                    duration,
                } => {
                    crate::newbroadcast::decontamination(
                        world,
                        server,
                        net_id,
                        component_index,
                        &text,
                        duration,
                        now,
                    );
                }
                Event::PhaseAdvanced { index, elapsed } => {
                    // 15.0 `UpdateCountdown`: announcement (type = phase index as
                    // i32) then the elapsed clock, to authenticated clients.
                    let announcement = pack(
                        message_id(
                            "LightContainmentZoneDecontamination.DecontaminationAnnouncementMessage",
                        ),
                        &(index as i32).to_le_bytes(),
                    );
                    let elapsed_msg = pack(
                        message_id(
                            "LightContainmentZoneDecontamination.DecontaminationElapsedMessage",
                        ),
                        &elapsed.to_le_bytes(),
                    );
                    for &conn in &self.order {
                        if conn != HOST_CONNECTION && server.is_ready(conn) {
                            server.send_packed(conn, &announcement, RELIABLE, now);
                            server.send_packed(conn, &elapsed_msg, RELIABLE, now);
                        }
                    }
                }
                Event::Evacuate => logs.push("LCZ decontamination: checkpoints open".into()),
                Event::Finish => {
                    // `KillPlayers` advances with Unity Time.deltaTime, like the effect ticks.
                    self.decontamination_check = simulation_now + KILL_CHECK_INTERVAL;
                    logs.push("LCZ decontamination started".into());
                }
                Event::Reset => {
                    for &(conn, _) in &alive {
                        if self.rooms.last_known_zone(conn) == zone::LIGHT_CONTAINMENT {
                            self.effects
                                .disable(conn, Effect::Decontaminating, players, world);
                        }
                    }
                }
            }
        }
        if self
            .decontamination
            .as_ref()
            .is_some_and(Decontamination::killing)
            && simulation_now >= self.decontamination_check
        {
            self.decontamination_check = simulation_now + KILL_CHECK_INTERVAL;
            for &(conn, _) in &alive {
                let inside = self.rooms.last_known_zone(conn) == zone::LIGHT_CONTAINMENT;
                let active = self
                    .effects
                    .active(conn, Effect::Decontaminating, simulation_now);
                if !active && inside {
                    self.effects.enable_until_disabled(
                        conn,
                        Effect::Decontaminating,
                        simulation_now,
                        players,
                        world,
                    );
                } else if active && !inside {
                    self.effects
                        .disable(conn, Effect::Decontaminating, players, world);
                }
            }
        }
        logs
    }
}
