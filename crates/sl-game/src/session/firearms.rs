//! `Session` firearm synchronization, `AlwaysUpdate` / `EquipUpdate` driving, outbox routing,
//! `AudioModule` clip dispatch and `A7BurnEffectModule` cone burn.

use mirror_proto::{NetworkWriter, pack};
use sl_net::server::RELIABLE;
use sl_net::world::{HOST_CONNECTION, World};
use sl_net::{ConnectionId, MirrorServer};

use super::{Log, Session};
use crate::effects::Effect as StatusEffect;
use crate::firearms::{Effect, OwnerContext, To, write_autosync};
use crate::geometry::{dot, normalized, sqr_distance, sub};
use crate::players::Players;
use crate::roles::is_enemy;

impl Session {
    pub(crate) fn firearm_owner_context(&self, conn: ConnectionId, now: f64) -> OwnerContext {
        self.firearm_owner_context_inner(conn, now, true)
    }

    /// Like [`Self::firearm_owner_context`] but skips the `AnyWorkstationsNearby` spatial query.
    /// `near_workstation` is left `false`. Only sound where the context is not consumed by
    /// `ReflexSightAttachment.ServerProcessCmd` (`reflex_command`), the sole reader of that field:
    /// the per-tick scratch update feeding `Inventories::update_with_contexts`. Authoritative read
    /// timing is unchanged; we simply drop a query whose result is never read.
    pub(crate) fn firearm_owner_context_light(&self, conn: ConnectionId, now: f64) -> OwnerContext {
        self.firearm_owner_context_inner(conn, now, false)
    }

    fn firearm_owner_context_inner(
        &self,
        conn: ConnectionId,
        now: f64,
        check_workstation: bool,
    ) -> OwnerContext {
        let (role, grounded) = match (self.roles.get(&conn), self.fpc.get(&conn)) {
            (Some(r), Some(f)) => (r.role, f.grounded),
            (Some(r), None) => (r.role, true),
            _ => (-1, true),
        };
        let movement_state = self.fpc.get(&conn).map_or(0, |f| f.movement_state);
        let speeds = self
            .spawnpoints
            .stats(i32::from(role))
            .map(|stats| stats.speeds);
        OwnerContext {
            conn: Some(conn),
            net_id: self.scp079_net_ids.get(&conn).copied().unwrap_or(0),
            player_id: self.scp079_player_ids.get(&conn).copied().unwrap_or(0),
            role,
            movement_state,
            grounded,
            velocity: self.sampled_velocity(conn, now),
            sneak_speed: speeds.map_or(0.0, |speeds| speeds.sneak),
            sprint_speed: speeds.map_or(0.0, |speeds| speeds.sprint),
            scp1853_intensity: self.effects.intensity(conn, StatusEffect::Scp1853),
            scp559_active: self.effects.active(
                conn,
                StatusEffect::Scp559Effect,
                self.simulation_now,
            ),
            cold_weapon: self
                .cold
                .get(&conn)
                .map_or_else(Default::default, |cold| cold.weapon_modifiers),
            // The `AnyWorkstationsNearby` scan runs only when a caller can read the field; the
            // `check_workstation=false` (light) variant skips the spatial query entirely.
            near_workstation: check_workstation
                && self
                    .roles
                    .get(&conn)
                    .is_some_and(|r| self.workstations.any_online_near(r.position)),
            item_usage_blocked: self.effects.active(conn, StatusEffect::Strangled, now),
        }
    }

    /// Rebuilds the per-tick firearm owner context cache from the current connection order. The
    /// scratch `HashMap` is cleared and refilled so disconnected players never leave stale entries,
    /// while its allocation is reused across ticks.
    pub(crate) fn rebuild_firearm_context_scratch(&mut self, now: f64) {
        let mut firearm_contexts = std::mem::take(&mut self.runtime.firearm_context_scratch);
        firearm_contexts.clear();
        for &conn in &self.order {
            if conn != HOST_CONNECTION {
                firearm_contexts.insert(conn, self.firearm_owner_context_light(conn, now));
            }
        }
        self.runtime.firearm_context_scratch = firearm_contexts;
    }

    /// A new player gets every firearm's, Micro-HID's, Jailbird's and SCP-1509's state.
    pub(crate) fn send_firearm_sync(
        &self,
        conn: ConnectionId,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(inv) = &self.inventories else {
            return;
        };
        for message in inv.item_snapshots() {
            server.send_packed(conn, &message, RELIABLE, now);
        }
        let codes = inv.firearms.codes();
        let mut w = NetworkWriter::new();
        w.write_i32(codes.len() as i32);
        for (serial, code) in codes {
            w.write_u16(serial).write_u32(code);
        }
        server.send_packed(
            conn,
            &pack(self.network.attachment_pack_id, w.as_bytes()),
            RELIABLE,
            now,
        );
        for (serial, item_type, payload) in inv
            .firearms
            .new_player_sync()
            .into_iter()
            .chain(inv.keycard_inspect_snapshot())
            .chain(inv.microhids.new_player_sync())
            .chain(inv.jailbirds.new_player_sync())
            .chain(inv.scp1509s.new_player_sync())
        {
            let mut w = NetworkWriter::new();
            write_autosync(&mut w, serial, item_type, &payload);
            server.send_packed(
                conn,
                &pack(self.network.autosync_id, w.as_bytes()),
                RELIABLE,
                now,
            );
        }
    }

    /// Sends what firearms & autosync items asked for and fires their shots.
    pub(crate) fn process_firearms(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::WEAPONS);
        let Some(inv) = &mut self.inventories else {
            return Vec::new();
        };
        let outbox = inv.take_outbox();
        let mut item_messages = inv.take_item_messages();
        item_messages.extend(inv.take_radio_updates(players));
        item_messages.extend(inv.take_armor_updates(players));
        for message in item_messages {
            for &receiver in self.order.iter().filter(|c| **c != HOST_CONNECTION) {
                server.send_packed(receiver, &message, RELIABLE, now);
            }
        }
        let mut logs = Vec::new();
        let mut ammo_changed: Vec<ConnectionId> = Vec::new();
        let mut to_destroy: Vec<(ConnectionId, u16)> = Vec::new();
        for o in outbox {
            match o.effect {
                Effect::Rpc { to, payload } => {
                    self.send_autosync_to(
                        o.owner,
                        o.serial,
                        o.item_type,
                        to,
                        &payload,
                        players,
                        server,
                        now,
                    );
                }
                Effect::SerialRpc {
                    serial,
                    item_type,
                    to,
                    payload,
                } => {
                    self.send_autosync_to(
                        o.owner, serial, item_type, to, &payload, players, server, now,
                    );
                }
                Effect::AttachmentCode(code) => {
                    let mut w = NetworkWriter::new();
                    w.write_u16(o.serial).write_u32(code);
                    let packed = pack(self.network.attachment_code_id, w.as_bytes());
                    for &receiver in self.order.iter().filter(|c| **c != HOST_CONNECTION) {
                        server.send_packed(receiver, &packed, RELIABLE, now);
                    }
                }
                Effect::AmmoChanged => {
                    if o.owner != HOST_CONNECTION && !ammo_changed.contains(&o.owner) {
                        ammo_changed.push(o.owner);
                    }
                }
                Effect::Log(text) => {
                    logs.push(format!(
                        "connection {} ({} {}): {text}",
                        o.owner, o.item_type, o.serial
                    ));
                }
                Effect::Shot(shot) => {
                    logs.extend(self.fire(o.owner, &shot, players, world, server, now));
                }
                Effect::Audio(req) => {
                    // `AudioModule.ServerSend`: index, channel, range*20, pitch byte; only
                    // players within range + 20 metres hear it (`ServerSendToNearbyPlayers`).
                    let sender = self.roles.get(&o.owner).map(|r| r.position);
                    let reach = req.range + crate::firearms::audio::SEND_DISTANCE_BUFFER;
                    let mut w = NetworkWriter::new();
                    w.write_u8(req.sync_id)
                        .write_u8(req.clip_index)
                        .write_u8(req.channel)
                        .write_u16((req.range * 20.0).round_ties_even().clamp(0.0, 65535.0) as u16)
                        .write_u8(
                            (crate::motor::inverse_lerp(0.3, 3.0, req.pitch) * 255.0)
                                .round_ties_even()
                                .clamp(0.0, 255.0) as u8,
                        );
                    let mut payload = NetworkWriter::new();
                    write_autosync(&mut payload, o.serial, o.item_type, w.as_bytes());
                    let packed = pack(self.network.autosync_id, payload.as_bytes());
                    for &receiver in self.order.iter().filter(|&&c| {
                        c != HOST_CONNECTION
                            && c != o.owner
                            && sender.is_none_or(|from| {
                                self.roles
                                    .get(&c)
                                    .is_none_or(|r| sqr_distance(r.position, from) <= reach * reach)
                            })
                    }) {
                        server.send_packed(receiver, &packed, RELIABLE, now);
                    }
                    self.scp939_firearm_ripple(o.owner, req.range, players, server, now);
                }
                Effect::BurnNearby {
                    radius,
                    angle_deg,
                    duration,
                } => {
                    self.apply_cone_burn(o.owner, radius, angle_deg, duration, players, world, now);
                }
                Effect::DestroyItem => {
                    if o.owner != HOST_CONNECTION {
                        to_destroy.push((o.owner, o.serial));
                    }
                }
            }
        }
        if let Some(inv) = &mut self.inventories {
            for (conn, serial) in to_destroy {
                inv.consume(conn, serial, players, world, server, now);
            }
        }
        if let Some(inv) = &self.inventories {
            for conn in ammo_changed {
                inv.refresh(conn, players, world, server, now);
            }
        }
        self.sync_reserve_ammo(players, server, now);
        logs
    }

    /// `ReserveAmmoSync.UpdateDelta`: spectators see the reserve ammo of the firearm owners,
    /// re-sent only when the (ammo type, amount) changed.
    pub(crate) fn sync_reserve_ammo(
        &mut self,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(inv) = &self.inventories else {
            return;
        };
        let entries = inv.reserve_ammo_entries();
        let spectators: Vec<ConnectionId> = self
            .order
            .iter()
            .copied()
            .filter(|&c| {
                c != HOST_CONNECTION
                    && self
                        .roles
                        .get(&c)
                        .is_some_and(|r| r.role == crate::roles::role::SPECTATOR)
            })
            .collect();
        for (conn, ammo_type, amount) in entries {
            if self.reserve_last_sent.get(&conn) == Some(&(ammo_type, amount)) {
                continue;
            }
            self.reserve_last_sent.insert(conn, (ammo_type, amount));
            let Some(handle) = players.get(conn) else {
                continue;
            };
            let mut w = NetworkWriter::new();
            w.write_i8(ammo_type as i8).write_u8(amount.min(255) as u8);
            crate::fpc::write_player_id(&mut w, handle.player_id);
            let packed = pack(self.network.reserve_ammo_id, w.as_bytes());
            for &receiver in &spectators {
                server.send_packed(receiver, &packed, RELIABLE, now);
            }
        }
    }

    /// `ReserveAmmoSync.SendAllToNewSpectator`: on becoming a spectator, every owned firearm's
    /// reserve is sent to the new spectator.
    pub(crate) fn send_reserve_ammo_to(
        &mut self,
        spectator: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(inv) = &self.inventories else {
            return;
        };
        let entries: Vec<_> = inv
            .reserve_ammo_entries()
            .into_iter()
            .filter(|(conn, _, _)| *conn != spectator)
            .collect();
        for (conn, ammo_type, amount) in entries {
            let Some(handle) = players.get(conn) else {
                continue;
            };
            let mut w = NetworkWriter::new();
            w.write_i8(ammo_type as i8).write_u8(amount.min(255) as u8);
            crate::fpc::write_player_id(&mut w, handle.player_id);
            server.send_packed(
                spectator,
                &pack(self.network.reserve_ammo_id, w.as_bytes()),
                RELIABLE,
                now,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn send_autosync_to(
        &self,
        owner: ConnectionId,
        serial: u16,
        item_type: i32,
        to: To,
        payload: &[u8],
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let mut w = NetworkWriter::new();
        write_autosync(&mut w, serial, item_type, payload);
        let packed = pack(self.network.autosync_id, w.as_bytes());
        let owner_net_id = players.get(owner).map(|p| p.net_id);
        let spectating = |receiver: ConnectionId| {
            owner_net_id.is_some_and(|net_id| self.spectating.is_spectating(receiver, net_id))
        };
        for &receiver in &self.order {
            let send = receiver != HOST_CONNECTION
                && match to {
                    To::All => true,
                    To::Owner => receiver == owner,
                    To::AllButOwner => receiver != owner,
                    To::Specific(target) => receiver == target,
                    To::Spectators => spectating(receiver),
                    To::OwnerAndSpectators => receiver == owner || spectating(receiver),
                };
            if send {
                server.send_packed(receiver, &packed, RELIABLE, now);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_cone_burn(
        &mut self,
        owner: ConnectionId,
        radius: f32,
        angle_deg: f32,
        duration: f32,
        players: &Players,
        world: &mut World,
        _now: f64,
    ) {
        let Some(state) = self.roles.get(&owner).copied().filter(|r| r.is_alive()) else {
            return;
        };
        let cam = self.camera(owner, &state);
        let forward = cam.forward();
        let min_dot = (angle_deg * 0.5).to_radians().cos();
        let owner_team = self.team_of(owner);
        let targets: Vec<ConnectionId> = self
            .order
            .iter()
            .copied()
            .filter(|&c| {
                c != HOST_CONNECTION
                    && c != owner
                    && self.roles.get(&c).is_some_and(|r| {
                        r.is_alive()
                            && sqr_distance(r.position, cam.position) <= radius * radius
                            && (self.config.friendly_fire || is_enemy(owner_team, self.team_of(c)))
                            && dot(forward, normalized(sub(r.position, cam.position))) >= min_dot
                    })
            })
            .collect();
        for victim in targets {
            self.effects.enable(
                victim,
                StatusEffect::Burned,
                duration,
                self.simulation_now,
                players,
                world,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::roles::role;
    use crate::spawnpoints::RoleSpawnpoints;
    use crate::waypoints::Waypoints;

    use super::*;

    fn test_session() -> Session {
        let schema = Arc::new(
            serde_json::from_value(serde_json::json!({
                "messages": [], "behaviours": [], "writers": {}, "generated_writers": {}
            }))
            .unwrap(),
        );
        let roles = RoleSpawnpoints::new(&[], &Default::default(), &mut rand::thread_rng());
        Session::new(
            Default::default(),
            schema,
            roles,
            Waypoints::from_net_ids(Vec::new()),
            None,
            20,
        )
    }

    /// `firearm_owner_context_light` is `firearm_owner_context` minus the `AnyWorkstationsNearby`
    /// spatial query; with no online workstation both read identical authoritative state at the
    /// same instant, and `near_workstation` (read only by `reflex_command`) is `false`.
    #[test]
    fn light_context_matches_full_without_workstations() {
        let mut session = test_session();
        let conn = 1;
        session.order.push(conn);
        session.roles.insert(
            conn,
            crate::session::PlayerRole {
                role: role::CLASS_D,
                position: [1.0, 2.0, 3.0],
                ..Default::default()
            },
        );
        let now = 1.5;
        let full = session.firearm_owner_context(conn, now);
        let light = session.firearm_owner_context_light(conn, now);
        assert!(!full.near_workstation); // no workstations registered
        assert!(!light.near_workstation);
        assert_eq!(format!("{full:?}"), format!("{light:?}"));
    }
}
