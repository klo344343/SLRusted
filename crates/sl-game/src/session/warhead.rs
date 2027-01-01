//! Warhead map controls, casualties and the round's counters.

use sl_net::{MirrorServer, server::RELIABLE, world::World};
use sl_proto::ObjectTemplate;

use super::{Log, Session};
use crate::damage::{DamageHandler, KILL, Kind, Outcome};
use crate::doors::{Doors, Interactor};
use crate::players::Players;
use crate::warhead::{Config, Event, PanelAction, Warhead};
use crate::zones::zone;

impl Session {
    pub fn set_warhead(
        &mut self,
        id: u32,
        template: &ObjectTemplate,
        config: Config,
        world: &mut World,
    ) -> bool {
        self.warhead = Warhead::new(id, template, config);
        if let Some(warhead) = &self.warhead {
            warhead.sync(&self.schema, world);
        }
        self.warhead.is_some()
    }

    pub fn add_warhead_object(
        &mut self,
        id: u32,
        template: &ObjectTemplate,
        position: [f32; 3],
        rotation: [f32; 4],
        now: f64,
    ) {
        self.warhead_panels
            .add(id, template, position, rotation, now);
    }

    pub fn warhead_handles(&self, id: u32) -> bool {
        self.warhead_panels.handles(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn interact_warhead(
        &mut self,
        conn: sl_net::ConnectionId,
        id: u32,
        collider: u8,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(state) = self.roles.get(&conn) else {
            return;
        };
        let player = Interactor {
            position: state.position,
            alive: self.can_interact(conn),
            permissions: self.door_permissions(conn),
            bypass: self.has_admin_flag(conn, crate::session::admin::admin_flag::BYPASS_MODE),
        };
        let (action, feedback) = self.warhead_panels.interact_with_feedback(
            id,
            collider,
            player,
            &self.schema,
            world,
            server,
            now,
        );
        if let Some(feedback) = &feedback {
            self.on_keycard_permission_used(conn, feedback);
        }
        if let PanelAction::Unlocked { panel } = action
            && conn >= 0
        {
            self.pending_world_events.push(
                crate::session::admin::PendingWorldEvent::WarheadPanelUnlocked {
                    conn,
                    panel_net_id: panel,
                },
            );
        }
        if let PanelAction::LeverToggled { panel, enabled } = action
            && conn >= 0
        {
            self.pending_world_events.push(
                crate::session::admin::PendingWorldEvent::WarheadLeverToggled {
                    conn,
                    panel_net_id: panel,
                    enabled,
                },
            );
        }
        if let Some(warhead) = &mut self.warhead {
            match action {
                PanelAction::Start => {
                    if warhead.start(&self.schema, world, now, false) {
                        self.pending_world_events.push(
                            crate::session::admin::PendingWorldEvent::WarheadStarted {
                                automatic: false,
                            },
                        );
                    }
                }
                PanelAction::Cancel => {
                    if warhead.cancel(&self.schema, world, now) {
                        self.pending_world_events.push(
                            crate::session::admin::PendingWorldEvent::WarheadCancelled {
                                actor: (conn >= 0).then_some(conn),
                            },
                        );
                    }
                }
                PanelAction::LeverToggled { .. }
                | PanelAction::Unlocked { .. }
                | PanelAction::None => {}
            }
        }
    }

    pub fn start_warhead(&mut self, world: &mut World, now: f64) -> bool {
        let started = self
            .warhead
            .as_mut()
            .is_some_and(|w| w.start(&self.schema, world, now, false));
        if started {
            self.pending_world_events.push(
                crate::session::admin::PendingWorldEvent::WarheadStarted { automatic: false },
            );
        }
        started
    }

    pub fn cancel_warhead(&mut self, world: &mut World, now: f64) -> bool {
        let cancelled = self
            .warhead
            .as_mut()
            .is_some_and(|w| w.cancel(&self.schema, world, now));
        if cancelled {
            self.pending_world_events
                .push(crate::session::admin::PendingWorldEvent::WarheadCancelled { actor: None });
        }
        cancelled
    }

    pub fn warhead(&self) -> Option<&Warhead> {
        self.warhead.as_ref()
    }

    /// `AlphaWarheadController.ForceTime` (`warhead instant`, `warhead settime`).
    pub fn force_warhead_time(&mut self, world: &mut World, now: f64, remaining: f64) -> bool {
        let Some(w) = self.warhead.as_mut() else {
            return false;
        };
        let was_in_progress = w.in_progress();
        w.force_time(&self.schema, world, now, remaining);
        if !was_in_progress && w.in_progress() {
            self.pending_world_events.push(
                crate::session::admin::PendingWorldEvent::WarheadStarted { automatic: false },
            );
        }
        true
    }

    /// `InstantPrepare` then `StartDetonation` (`SERVER_EVENT DETONATION_START`).
    pub fn start_warhead_prepared(&mut self, world: &mut World, now: f64) -> bool {
        let Some(w) = self.warhead.as_mut() else {
            return false;
        };
        w.instant_prepare(&self.schema, world);
        let started = w.start(&self.schema, world, now, false);
        if started {
            self.pending_world_events.push(
                crate::session::admin::PendingWorldEvent::WarheadStarted { automatic: false },
            );
        }
        started
    }

    /// `AlphaWarheadController.IsLocked`.
    pub fn set_warhead_locked(&mut self, locked: bool) -> bool {
        let Some(w) = self.warhead.as_mut() else {
            return false;
        };
        w.locked = locked;
        true
    }

    /// `AlphaWarheadOutsitePanel.nukeside.enabled`.
    pub fn warhead_enabled(&self) -> bool {
        self.warhead_panels.nukesite_enabled()
    }

    /// Whether any internal (warhead-room) panel is registered.
    pub fn warhead_has_internal_panel(&self) -> bool {
        self.warhead_panels.has_internal_panel()
    }

    /// `AlphaWarheadController.IsLocked` (false without a controller).
    pub fn warhead_locked(&self) -> bool {
        self.warhead.as_ref().is_some_and(|w| w.locked)
    }

    pub fn set_warhead_enabled(&mut self, world: &mut World, enabled: bool) {
        self.warhead_panels
            .set_nukesite_enabled(&self.schema, world, enabled);
    }

    /// `ConfigFile.OnConfigReloaded` on the warhead: the config values are re-read, and while
    /// a countdown runs the gate locks follow `lock_gates_on_countdown` at once.
    pub fn reload_warhead_config(
        &mut self,
        config: Config,
        world: &mut World,
        doors: &mut Doors,
    ) -> bool {
        let Some(warhead) = &mut self.warhead else {
            return false;
        };
        let in_progress = warhead.in_progress();
        let lock_gates = config.lock_gates;
        warhead.reload_config(config);
        if in_progress {
            doors.warhead_gates_reloaded(world, lock_gates);
        }
        true
    }

    pub(super) fn update_warhead_map(&mut self, world: &mut World, doors: &mut Doors, now: f64) {
        let Some(warhead) = &mut self.warhead else {
            return;
        };
        let config = warhead.config.clone();
        let was_in_progress = warhead.in_progress();
        let events = warhead.update(&self.schema, world, now, self.started_at.map(|t| now - t));
        if !was_in_progress && warhead.in_progress() {
            // Automatic (timer) start inside the core update; manual starts
            // recorded their own pending entry before this tick.
            self.pending_world_events
                .push(crate::session::admin::PendingWorldEvent::WarheadStarted { automatic: true });
        }
        for event in &events {
            match event {
                Event::OpenDoors => {
                    let zone_of = |p| self.rooms.zone_at(p, self.physics.as_ref());
                    doors.warhead_event(
                        world,
                        true,
                        config.isolate_checkpoints,
                        config.lock_gates,
                        zone_of,
                    )
                }
                Event::ReleaseDoors => {
                    let zone_of = |p| self.rooms.zone_at(p, self.physics.as_ref());
                    doors.warhead_event(
                        world,
                        false,
                        config.isolate_checkpoints,
                        config.lock_gates,
                        zone_of,
                    )
                }
                Event::CloseBlastDoors => {
                    // `BlastDoor.ServerSetTargetState(false)`: the SyncVar drives the client
                    // animators, `Doors` moves the server-side colliders with them.
                    self.warhead_panels.close_blast_doors(&self.schema, world);
                    doors.close_blast_doors();
                }
                Event::Detonate => {
                    doors.lock_elevators_for_warhead(world);
                    self.set_decontamination_status(
                        crate::decontamination::Status::Disabled,
                        world,
                        doors,
                    );
                    self.waves.on_warhead_detonated();
                }
                Event::Subtitle(_) => {}
            }
        }
        self.warhead_events.extend(events);
    }

    pub(super) fn update_warhead(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let mut logs = Vec::new();
        for event in std::mem::take(&mut self.warhead_events) {
            match event {
                Event::Subtitle(message) => {
                    for &conn in &self.order {
                        if players.get(conn).is_some() && server.is_ready(conn) {
                            server.send_packed(conn, &message, RELIABLE, now);
                        }
                    }
                }
                Event::Detonate => {
                    self.pending_world_events
                        .push(crate::session::admin::PendingWorldEvent::WarheadDetonated);
                    self.destroy_scp244_for_warhead(world, server, now);
                    let victims: Vec<_> = self
                        .roles
                        .iter()
                        .filter(|(conn, r)| {
                            r.is_alive()
                                // `AlphaWarheadController.Detonate`: FPC roles die only
                                // when detonatable; `IWarheadImmuneRole` (SCP-079 at max
                                // tier with another SCP safe) is exempt.
                                && !self.scp079_warhead_immune(**conn)
                                && (!crate::roles::is_fpc(r.role)
                                    || self.rooms.zone_at(r.position, self.physics.as_ref())
                                        != zone::SURFACE
                                    || self.waypoints.inside_elevator(r.position))
                        })
                        .map(|(conn, _)| *conn)
                        .collect();
                    for conn in victims {
                        let handler = DamageHandler {
                            attacker: None,
                            damage: KILL,
                            kind: Kind::Warhead,
                        };
                        if self
                            .deal_damage(conn, handler, None, players, world, server, now)
                            .0
                            == Outcome::Death
                            && let Some(warhead) = &mut self.warhead
                        {
                            warhead.add_kill();
                        }
                    }
                    if let Some(warhead) = &self.warhead {
                        warhead.detonate_rpc(world, server, now);
                    }
                    // Stock raises the detonation event after processing victims. Sample
                    // committed roles before processing the separate lost-signal handler.
                    let scp079_present = self
                        .roles
                        .values()
                        .any(|r| r.role == crate::roles::role::SCP_079);
                    self.generators.on_warhead_detonated(scp079_present, world);
                    // `Scp079LostSignalHandler` listens to the same detonation.
                    logs.extend(self.scp079_on_warhead_detonated(players, world, server, now));
                    logs.push("Alpha Warhead detonated".into());
                }
                _ => {}
            }
        }
        logs
    }
}
