//! `Session` firearm synchronization, `AlwaysUpdate` / `EquipUpdate` driving, outbox routing,
//! `AudioModule` clip dispatch and `A7BurnEffectModule` sphere burn.

use mirror_proto::{NetworkWriter, pack};
use sl_net::server::RELIABLE;
use sl_net::world::{HOST_CONNECTION, World};
use sl_net::{ConnectionId, MirrorServer};

use super::{Log, Session};
use crate::effects::Effect as StatusEffect;
use crate::firearms::{Effect, OwnerContext, To, write_autosync};
use crate::geometry::{add, scale, sqr_distance};
use crate::players::Players;
use crate::roles::is_enemy;
use crate::waypoints::RelativePosition;

fn magazine_clutter_payload(sync_id: u8, player_id: i32, position: RelativePosition) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u8(sync_id);
    crate::fpc::write_player_id(&mut w, player_id);
    position.write(&mut w);
    w.into_bytes()
}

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
            // `BlockedInteraction.ItemPrimaryAction`: `Scp3114Inventory` (disguised),
            // `Scp106StalkAbility` and the `BlockedInteraction.All` effects (grapple, rappel).
            item_primary_action_blocked: self.scp3114_blocks_primary(conn)
                || self.scp106.get(&conn).is_some_and(|s| s.stalk_active)
                || self.scp953_grappled(conn)
                || self.rappelling(conn)
                || self.effects.scp956_target_affected(conn, self.simulation_now),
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
            .chain(inv.chaos_snake_snapshot())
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
        for serial in inv.take_depleted_world_radios() {
            if !inv
                .radio_state(serial)
                .is_some_and(|r| !r.enabled && r.battery == 0.0)
            {
                continue;
            }
            let Some(net_id) = self.searches.net_id_for_serial(serial) else {
                continue;
            };
            let radio = crate::inventory::item::RADIO;
            if self.searches.pickup_item(net_id) != Some(radio) {
                continue;
            }
            if let Some((template, _)) = self.searches.template(radio)
                && let Some(object) = world.get_mut(net_id)
            {
                // PB1 RadioPickup.LateUpdate publishes the disabled world light/audio state.
                let _ = crate::objects::set_sync_var(
                    &self.schema,
                    template,
                    object,
                    "InventorySystem.Items.Radio.RadioPickup",
                    "SavedEnabled",
                    serde_json::json!(false),
                );
            }
        }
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
                Effect::DropMagazineClutter { sync_id } => {
                    let Some(owner) = players.get(o.owner) else {
                        continue;
                    };
                    let Some(role) = self.roles.get(&o.owner).filter(|r| r.is_alive()) else {
                        continue;
                    };
                    let payload = magazine_clutter_payload(
                        sync_id,
                        owner.player_id,
                        self.waypoints.relative(role.position),
                    );
                    self.send_autosync_to(
                        o.owner,
                        o.serial,
                        o.item_type,
                        To::All,
                        &payload,
                        players,
                        server,
                        now,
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
                    if self
                        .roles
                        .get(&o.owner)
                        .is_some_and(|state| state.is_alive())
                        && players.get(o.owner).is_some()
                        && server
                            .plugin_events()
                            .has_handlers::<sl_plugin_api::ShotFired>()
                    {
                        let handle = players.get(o.owner);
                        server
                            .plugin_events()
                            .dispatch(&mut sl_plugin_api::ShotFired {
                                connection_id: o.owner,
                                net_id: handle.map_or(0, |h| h.net_id),
                                player_id: handle.map_or(0, |h| h.player_id),
                                player_incarnation: self.plugin_player_incarnation(o.owner),
                                serial: u32::from(o.serial),
                                item_type: o.item_type,
                                ammo_type: shot.ammo_type,
                                bullets: shot.bullets,
                            });
                    }
                    logs.extend(self.fire(o.owner, &shot, players, world, server, now));
                }
                Effect::AdsChanged(aimed) => {
                    let events = server.plugin_events();
                    if !events.has_handlers::<sl_plugin_api::FirearmAdsChanged>()
                        || !self.roles.get(&o.owner).is_some_and(|r| r.is_alive())
                        || !self.inventories.as_ref().is_some_and(|inventory| {
                            inventory.current(o.owner) == Some((o.serial, o.item_type))
                                && inventory
                                    .firearms
                                    .get(o.serial)
                                    .is_some_and(|firearm| firearm.inaccuracy.ads_target() == aimed)
                        })
                    {
                        continue;
                    }
                    if let Some(player) = players.get(o.owner) {
                        let incarnation = self.plugin_player_incarnation(o.owner);
                        if incarnation != 0 {
                            events.dispatch(&mut sl_plugin_api::FirearmAdsChanged {
                                connection_id: o.owner,
                                net_id: player.net_id,
                                player_id: player.player_id,
                                player_incarnation: incarnation,
                                serial: o.serial,
                                item_type: o.item_type,
                                aimed,
                            });
                        }
                    }
                }
                Effect::DryFired => {
                    if self
                        .roles
                        .get(&o.owner)
                        .is_some_and(|state| state.is_alive())
                        && players.get(o.owner).is_some()
                        && server
                            .plugin_events()
                            .has_handlers::<sl_plugin_api::DryFired>()
                    {
                        let handle = players.get(o.owner);
                        server
                            .plugin_events()
                            .dispatch(&mut sl_plugin_api::DryFired {
                                connection_id: o.owner,
                                net_id: handle.map_or(0, |h| h.net_id),
                                player_id: handle.map_or(0, |h| h.player_id),
                                player_incarnation: self.plugin_player_incarnation(o.owner),
                                serial: u32::from(o.serial),
                                item_type: o.item_type,
                            });
                    }
                }
                Effect::ReloadPhase { phase, unloading } => {
                    // Departed owners get no plugin event (identity would be zeroed).
                    if players.get(o.owner).is_none() {
                        continue;
                    }
                    let handle = players.get(o.owner);
                    let identity = (
                        o.owner,
                        handle.map_or(0, |h| h.net_id),
                        handle.map_or(0, |h| h.player_id),
                        self.plugin_player_incarnation(o.owner),
                        u32::from(o.serial),
                        o.item_type,
                        unloading,
                    );
                    match phase {
                        0 if server
                            .plugin_events()
                            .has_handlers::<sl_plugin_api::ReloadStarted>() =>
                        {
                            server
                                .plugin_events()
                                .dispatch(&mut sl_plugin_api::ReloadStarted {
                                    connection_id: identity.0,
                                    net_id: identity.1,
                                    player_id: identity.2,
                                    player_incarnation: identity.3,
                                    serial: identity.4,
                                    item_type: identity.5,
                                    unloading: identity.6,
                                });
                        }
                        1 if server
                            .plugin_events()
                            .has_handlers::<sl_plugin_api::ReloadCompleted>() =>
                        {
                            server
                                .plugin_events()
                                .dispatch(&mut sl_plugin_api::ReloadCompleted {
                                    connection_id: identity.0,
                                    net_id: identity.1,
                                    player_id: identity.2,
                                    player_incarnation: identity.3,
                                    serial: identity.4,
                                    item_type: identity.5,
                                    unloading: identity.6,
                                });
                        }
                        2 if server
                            .plugin_events()
                            .has_handlers::<sl_plugin_api::ReloadCancelled>() =>
                        {
                            server
                                .plugin_events()
                                .dispatch(&mut sl_plugin_api::ReloadCancelled {
                                    connection_id: identity.0,
                                    net_id: identity.1,
                                    player_id: identity.2,
                                    player_incarnation: identity.3,
                                    serial: identity.4,
                                    item_type: identity.5,
                                    unloading: identity.6,
                                });
                        }
                        _ => {}
                    }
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
                    forward_offset,
                    radius,
                    per_shot_duration,
                    max_duration,
                } => {
                    self.apply_a7_burn(
                        o.owner,
                        forward_offset,
                        radius,
                        per_shot_duration,
                        max_duration,
                        players,
                        world,
                        now,
                    );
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
        logs.extend(self.update_ground_disruptors(players, world, server, now));
        logs
    }

    /// Stock dropped Disruptor worldmodel continues the already-started charge.
    /// No new shot request, owner transform, or owner inventory is involved.
    fn update_ground_disruptors(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        use crate::firearms::{ArchetypeState, ArchetypeTemplate, disruptor};
        use crate::geometry::{rotate, normalize_quaternion, normalized};
        let item = crate::inventory::item::PARTICLE_DISRUPTOR;
        let Some(inv) = self.inventories.as_ref() else { return Vec::new(); };
        let ids: Vec<_> = self.searches.pickup_ids()
            .filter(|&id| self.searches.pickup_item(id) == Some(item)
                && self.searches.pickup_serial(id).is_some_and(|s| inv.firearms.disruptor_pickup_locked(s)))
            .collect();
        let mut logs = Vec::new();
        for id in ids {
            let Some(serial) = self.searches.pickup_serial(id) else { continue; };
            let Some(inv) = self.inventories.as_mut() else { break; };
            let Some(ArchetypeTemplate::Disruptor(tmpl)) =
                inv.firearms.templates.get(item).map(|t| t.archetype.clone())
            else { continue; };
            let Some(data) = tmpl.ground.as_ref() else { continue; };
            let Some(ArchetypeState::Disruptor(state)) =
                inv.firearms.get_mut(serial).map(|f| &mut f.state)
            else { continue; };
            let Some(frame) = state.advance_ground(&tmpl, now) else { continue; };
            let owner = self.searches.previous_owner(id).cloned();
            if let Some((owner, attacker)) = owner {
                for firing in frame.shots {
                    let Some(object) = world.get(id) else { break; };
                    let solver = self.physics.as_ref().and_then(|p| p.dynamics()).and_then(|d| d.motion(id));
                    let pose = solver.map(|m| self.waypoints.project_physics(m).0)
                        .unwrap_or_else(|| sl_physics::dynamics::Motion::at(object.position, object.rotation));
                    let rotation = normalize_quaternion(pose.rotation);
                    let origin = add(pose.position, rotate(rotation, data.muzzle));
                    let forward = normalized(rotate(rotation, data.direction));
                    let shot = disruptor::State::pickup_shot(&tmpl, serial, firing);
                    let rpc = disruptor::State::pickup_rpc(&tmpl, serial, firing);
                    logs.extend(self.fire_ground_disruptor(owner, &shot, origin, forward, rotation, &attacker, players, world, server, now));
                    self.send_autosync_to(owner, 0, item, To::All, &rpc, players, server, now);
                    if let Some(solver) = solver {
                        let rotation = normalize_quaternion(solver.rotation);
                        let point = add(solver.position, rotate(rotation, data.muzzle));
                        let force = if firing == disruptor::firing_state::FIRING_SINGLE { data.single_force } else { data.rapid_force };
                        let impulse = scale(normalized(rotate(rotation, data.direction)), -force);
                        let torque = rotate(rotation, [force * data.torque, 0.0, 0.0]);
                        if let Some(dynamics) = self.physics.as_mut().and_then(|p| p.dynamics_mut()) {
                            dynamics.apply_point_and_angular_impulse(id, impulse, point, torque);
                        }
                    }
                }
            }
            if frame.broken {
                if let Effect::Rpc { payload, .. } = disruptor::State::broken_rpc(serial) {
                    self.send_autosync_to(HOST_CONNECTION, 0, item, To::All, &payload, players, server, now);
                }
            }
            if frame.unlock {
                self.searches.set_locked(world, id, false);
            }
            if frame.retired {
                self.plugin_destroy_pickup(id, world, server, now);
            }
        }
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

    /// `A7BurnEffectModule.OnFired`: sphere at the owner's position plus camera forward
    /// times the forward offset; every damageable FPC player inside gains
    /// `min(perShotDuration, maxDuration - TimeLeft)` seconds of `Burned` (additive).
    #[allow(clippy::too_many_arguments)]
    fn apply_a7_burn(
        &mut self,
        owner: ConnectionId,
        forward_offset: f32,
        radius: f32,
        per_shot_duration: f32,
        max_duration: f32,
        players: &Players,
        world: &mut World,
        now: f64,
    ) {
        let Some(state) = self.roles.get(&owner).copied().filter(|r| r.is_alive()) else {
            return;
        };
        let cam = self.camera(owner, &state);
        let center = add(state.position, scale(cam.forward(), forward_offset));
        let owner_team = self.team_of(owner);
        let targets: Vec<ConnectionId> = self
            .order
            .iter()
            .copied()
            .filter(|&c| {
                c != HOST_CONNECTION
                    && self.fpc.contains_key(&c)
                    && self.roles.get(&c).is_some_and(|r| {
                        r.is_alive()
                            && sqr_distance(r.position, center) <= radius * radius
                            && (self.config.friendly_fire || is_enemy(owner_team, self.team_of(c)))
                    })
            })
            .collect();
        for victim in targets {
            let time_left = self
                .effects
                .time_left(victim, StatusEffect::Burned, now)
                .unwrap_or(0.0);
            let added = per_shot_duration.min(max_duration - time_left);
            if added <= 0.0 {
                continue;
            }
            let intensity = self.effects.intensity(victim, StatusEffect::Burned).max(1);
            self.effects.extend_state(
                victim,
                StatusEffect::Burned,
                intensity,
                added,
                now,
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

    /// `A7BurnEffectModule.OnFired`: sphere burn ahead of the shooter with the
    /// per-shot addition capped so total `Burned` time never exceeds the maximum.
    #[test]
    fn a7_burn_applies_in_the_forward_sphere_up_to_the_duration_cap() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let paths = [
            "schema/schema.json",
            "world/identities.json",
            "world/roles.json",
        ]
        .map(|name| root.join(name));
        if paths.iter().any(|path| !path.exists()) {
            eprintln!("skipped: extracted data missing");
            return;
        }
        let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
        let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
        let roles: Vec<crate::spawnpoints::HumanRoleData> =
            serde_json::from_slice(&std::fs::read(&paths[2]).unwrap()).unwrap();
        let spawnpoints = RoleSpawnpoints::new(
            &roles,
            &sl_mapgen::Facility::default(),
            &mut rand::thread_rng(),
        );
        let factory = crate::player::PlayerFactory::new(
            schema.clone(),
            &templates,
            crate::player::PlayerConfig::default(),
            0,
        )
        .unwrap();
        let mut players = crate::players::Players::new(factory, "a7-burn".into());
        let mut world = World::new();
        let mut server = MirrorServer::new(Default::default());
        let mut session = Session::new(
            Default::default(),
            schema,
            spawnpoints,
            Waypoints::from_net_ids(vec![(1, [0.0; 3])]),
            None,
            20,
        );
        for (conn, r) in [
            (1, role::SCIENTIST),
            (2, role::CLASS_D),
            (3, role::CLASS_D),
            (4, role::CLASS_D),
        ] {
            server.on_connected(conn, 0.0);
            players
                .on_add_player(&mut world, &mut server, conn, 0.0)
                .unwrap();
            session.on_player_added(conn);
            session.set_role(
                conn,
                r,
                &players,
                &mut world,
                &mut server,
                0.0,
                &mut rand::thread_rng(),
            );
        }
        // Owner at the origin facing +Z (yaw 0, level pitch); victims in front of,
        // behind, and far from the burn sphere centred 1.25 m ahead with radius 1.1.
        session.roles.get_mut(&1).unwrap().position = [0.0, 0.0, 0.0];
        let owner_fpc = session.fpc.get_mut(&1).unwrap();
        owner_fpc.rot_h = 0;
        owner_fpc.rot_v = 32768;
        session.roles.get_mut(&2).unwrap().position = [0.0, 0.0, 1.25];
        session.roles.get_mut(&3).unwrap().position = [0.0, 0.0, -1.25];
        session.roles.get_mut(&4).unwrap().position = [0.0, 0.0, 5.0];

        let mut burn = |session: &mut Session, now: f64| {
            session.apply_a7_burn(1, 1.25, 1.1, 10.0, 20.0, &players, &mut world, now);
        };
        let left = |session: &Session, conn: ConnectionId, now: f64| {
            session
                .effects
                .time_left(conn, StatusEffect::Burned, now)
                .unwrap_or(0.0)
        };
        burn(&mut session, 100.0);
        assert!(
            (left(&session, 2, 100.0) - 10.0).abs() < 0.01,
            "front victim burns"
        );
        assert_eq!(left(&session, 3, 100.0), 0.0, "behind the sphere: no burn");
        assert_eq!(left(&session, 4, 100.0), 0.0, "outside the sphere: no burn");
        burn(&mut session, 101.0);
        // `ServerChangeDuration(addDuration: true)` sets `TimeLeft = Duration =
        // Duration + added`: 10 + min(10, 20 - 9) = 20 s left, not 19 s.
        assert!(
            (left(&session, 2, 101.0) - 20.0).abs() < 0.01,
            "second shot refills TimeLeft to the accumulated Duration"
        );
        burn(&mut session, 102.0);
        assert!(
            (left(&session, 2, 102.0) - 21.0).abs() < 0.01,
            "only the headroom to the cap is added (20 - 19 = 1 s more)"
        );
    }
}

#[cfg(test)]
mod magazine_clutter_wire_tests {
    use super::*;
    use mirror_proto::NetworkReader;

    #[test]
    fn pb1_magazine_clutter_payload_uses_reference_hub_id_and_relative_pose() {
        let position = RelativePosition {
            waypoint: 37,
            x: 128,
            y: -64,
            z: -1536,
            out_of_range: false,
        };
        let payload = magazine_clutter_payload(5, 12345, position);
        let mut reader = NetworkReader::new(&payload);
        assert_eq!(reader.read_u8().unwrap(), 5);
        assert_eq!(crate::fpc::read_player_id(&mut reader).unwrap(), 12345);
        assert_eq!(RelativePosition::read(&mut reader).unwrap(), position);
        assert_eq!(reader.remaining(), 0);
    }
}
