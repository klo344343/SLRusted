//! Owner-side Surface reinforcement and escape elevator sequences.
use super::*;
use crate::elevators::miniwave_spawn::{
    self, Candidate, GridCursor, LifecycleAction, Occupant, Ownership,
};
use crate::elevators::{MiniwaveFrame, Sequence};

pub(super) struct ActiveSequence {
    ownership: Ownership,
    grid: GridCursor,
}

impl Session {
    /// Resolve and commit one accepted role's ordinary conditional elevator spawn.
    /// No sequence state changes when metadata is missing or all candidates need
    /// the not-yet-witnessed post-force-reset stock lifecycle. In those cases the
    /// caller retains the old standard spawnpoint route.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn conditional_elevator_spawn(
        &mut self,
        conn: ConnectionId,
        role: i8,
        code: u8,
        players: &Players,
        world: &mut World,
        _doors: &mut Doors,
        server: &mut MirrorServer,
        now: f64,
        rng: &mut impl Rng,
    ) -> Option<Vec3> {
        use crate::roles::change_reason::*;
        if !matches!(code, ESCAPED | RESPAWN_MINIWAVE) {
            return None;
        }
        let row = self
            .spawnpoints
            .conditional_spawnpoints(i32::from(role), code)?;
        if row.elevator_groups.is_empty()
            || !row.bulkhead_names.is_empty()
            || row.helicopter_count != 0
        {
            return None;
        }
        let faction = i32::from(crate::roles::faction(
            self.spawnpoints.team(i32::from(role))?,
        ));
        let frames: Vec<_> = row
            .elevator_groups
            .iter()
            .map(|&g| self.elevators.miniwave_frame(g))
            .collect::<Option<_>>()?;
        let candidates: Vec<_> = frames
            .iter()
            .map(|frame| {
                // DoorVariant.RegisterRooms probes the four WorldDirections in
                // this order. A null FirstOrDefault room is legal in vanilla.
                let room = [[0.0, 0.0, 1.0], [0.0, 0.0, -1.0], [-1.0, 0.0, 0.0], [1.0, 0.0, 0.0]]
                    .into_iter()
                    .find_map(|offset| self.rooms.room_at(crate::geometry::add(frame.priority_position, offset), self.physics.as_ref()));
                Candidate {
                    group: frame.group,
                    ownership: self
                        .miniwave_sequences
                        .get(&frame.group)
                        .map_or_else(Ownership::default, |s| s.ownership),
                    ready: frame.phase == Sequence::Ready && frame.destination == frame.reset_level,
                    room,
                    position: frame.priority_position,
                }
            })
            .collect();
        let other_players: Vec<_> = self
            .roles
            .iter()
            .filter(|(other, _)| **other != conn)
            .map(|(&other, state)| Occupant {
                faction: i32::from(crate::roles::faction(self.team_of(other))),
                room: self.rooms.room_at(state.position, self.physics.as_ref()),
                position: state.position,
            })
            .collect();
        let selection = miniwave_spawn::choose(&candidates, faction, &other_players, rng)?;
        if selection.force_reset {
            // HOLD: Native force-reset sets DoorOpening, which can make IsReset
            // false in the same call. Keep the existing standard fallback until
            // that stock runtime ordering is witnessed; do not mutate a busy lift.
            if !self.miniwave_force_reset_hold_reported {
                self.miniwave_force_reset_hold_reported = true;
                eprintln!(
                    "conditional spawn: all compatible chambers busy; force-reset lifecycle HOLD, retaining standard spawn"
                );
            }
            return None;
        }
        let frame = *frames.iter().find(|f| f.group == selection.group)?;
        let fresh = self
            .miniwave_sequences
            .get(&frame.group)
            .is_none_or(|s| s.ownership.faction.is_none());
        if !self.miniwave_sequences.contains_key(&frame.group) {
            let points =
                miniwave_spawn::grid(frame.extents, frame.padding, frame.height_offset, rng)?;
            let grid = GridCursor::new(points)?;
            self.miniwave_sequences.insert(
                frame.group,
                ActiveSequence {
                    ownership: Ownership::default(),
                    grid,
                },
            );
        }
        let position = self
            .miniwave_sequences
            .get_mut(&frame.group)?
            .grid
            .next_world(frame.origin, frame.rotation);
        if fresh {
            // ServerStartSpawnSequence clears the previous chamber occupants
            // before starting motion. The incoming player is not yet committed
            // to this new pose and is not one of those occupants.
            self.clear_miniwave_occupants(frame, Some(conn), players, world, server, now);
            self.set_elevator_destination(frame.group, frame.spawn_level, false, world);
            self.miniwave_sequences
                .get_mut(&frame.group)?
                .ownership
                .start(faction, now);
        }
        Some(position)
    }

    fn miniwave_occupants(
        &self,
        frame: MiniwaveFrame,
        exclude: Option<ConnectionId>,
    ) -> Vec<ConnectionId> {
        self.roles
            .iter()
            .filter_map(|(&conn, state)| {
                (Some(conn) != exclude && state.is_alive() && frame.contains(state.position))
                    .then_some(conn)
            })
            .collect()
    }

    fn clear_miniwave_occupants(
        &mut self,
        frame: MiniwaveFrame,
        exclude: Option<ConnectionId>,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        for conn in self.miniwave_occupants(frame, exclude) {
            self.deal_damage(
                conn,
                DamageHandler::universal(crate::damage::KILL, translation::UNKNOWN),
                None,
                players,
                world,
                server,
                now,
            );
        }
    }

    pub(super) fn invalidate_miniwave_sequences(&mut self, wave: Wave) {
        if !wave.is_mini() {
            return;
        }
        let faction = match wave.primary() {
            Wave::Ntf => 1,
            Wave::Chaos => 2,
            _ => return,
        };
        for s in self.miniwave_sequences.values_mut() {
            s.ownership.invalidate_for(faction);
        }
    }

    pub(super) fn update_miniwave_sequences(
        &mut self,
        players: &Players,
        world: &mut World,
        _doors: &mut Doors,
        server: &mut MirrorServer,
        now: f64,
    ) {
        // Snapshot keys before effects/role changes; those operations own the
        // live Session and may themselves modify players.
        let mut groups: Vec<_> = self.miniwave_sequences.keys().copied().collect();
        groups.sort_unstable();
        for group in groups {
            let Some(frame) = self.elevators.miniwave_frame(group) else {
                continue;
            };
            let occupants = self.miniwave_occupants(frame, None);
            let Some(action) = self.miniwave_sequences[&group]
                .ownership
                .action(frame.phase, !occupants.is_empty())
            else {
                continue;
            };
            match action {
                LifecycleAction::ProtectContained => {
                    // SpawnSequenceHandlerBase's fixed, five-second duration
                    // remains subject to stock protection configuration.
                    for conn in occupants {
                        if self.config.spawn_protect.protects(self.team_of(conn)) {
                            self.effects.enable(
                                conn,
                                crate::effects::Effect::SpawnProtected,
                                5.0,
                                now,
                                players,
                                world,
                            );
                        }
                    }
                }
                LifecycleAction::ReturnToStaging => {
                    self.set_elevator_destination(group, frame.reset_level, true, world);
                }
                LifecycleAction::ClearContained => {
                    self.clear_miniwave_occupants(frame, None, players, world, server, now);
                }
            }
            if let Some(state) = self.miniwave_sequences.get_mut(&group) {
                state.ownership.acknowledge(action);
            }
        }
    }
}
