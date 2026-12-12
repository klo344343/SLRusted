//! Per-player state the Remote Admin reads and changes: `AdminFlagsStat` (noclip, god mode,
//! bypass mode) and the voice chat mute flags (`VoiceChatMutes`).

use mirror_proto::{NetworkWriter, message_id, pack};
use sl_net::world::HOST_CONNECTION;
use sl_net::{ConnectionId, MirrorServer, server::RELIABLE};

use super::Session;
use crate::damage::{DamageHandler, Outcome, translation};
use crate::fpc::write_player_id;
use crate::players::Players;
use crate::stats::{StatValues, SyncMode, write_stat};
use sl_net::world::World;

/// `PlayerStatsSystem.AdminFlags`.
pub mod admin_flag {
    pub const NOCLIP: u8 = 1;
    pub const GOD_MODE: u8 = 2;
    pub const BYPASS_MODE: u8 = 4;
}

/// `VoiceChat.VcMuteFlags`.
pub mod mute_flag {
    pub const LOCAL_REGULAR: u8 = 1;
    pub const LOCAL_INTERCOM: u8 = 2;
    pub const GLOBAL_REGULAR: u8 = 4;
    pub const GLOBAL_INTERCOM: u8 = 8;
    /// The members in declaration order, for `EnumUtils<VcMuteFlags>.Values`.
    pub const ALL: [(u8, &str); 4] = [
        (LOCAL_REGULAR, "LocalRegular"),
        (LOCAL_INTERCOM, "LocalIntercom"),
        (GLOBAL_REGULAR, "GlobalRegular"),
        (GLOBAL_INTERCOM, "GlobalIntercom"),
    ];
}

/// One wave's line of `RaTeamStatus`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WaveStatus {
    /// `ILimitedWave.RespawnTokens`.
    pub tokens: i32,
    /// `FactionInfluenceManager.Get` (mini waves: `IMiniWave.GetInfluenceDifference`).
    pub influence: f32,
    /// The next token threshold, -1 without one (mini waves: 10).
    pub threshold: f32,
    /// `WaveTimer.TimeLeft`.
    pub time_left: f32,
    /// `WaveTimer.IsForcefullyPaused`.
    pub paused: bool,
}

/// `FpcNoclipToggleMessage`: the client asks to turn noclip on or off.
pub const NOCLIP_TOGGLE_MESSAGE: &str =
    "PlayerRoles.FirstPersonControl.NetworkMessages.FpcNoclipToggleMessage";

/// `VoiceChatMuteIndicator.SyncMuteMessage`.
pub const SYNC_MUTE_MESSAGE: &str = "VoiceChat.VoiceChatMuteIndicator+SyncMuteMessage";

/// `AdminFlagsStat`'s index among the synced stat modules (`PlayerStats.DefinedModules`).
const ADMIN_FLAGS_SYNC_ID: u8 = 3;

impl Session {
    /// `NicknameSync.MyNick`.
    pub fn nickname(&self, conn: ConnectionId) -> Option<&str> {
        self.nicknames.get(&conn).map(String::as_str)
    }

    /// `AdminFlagsStat.Flags`.
    pub fn admin_flags(&self, conn: ConnectionId) -> u8 {
        self.admin_flags.get(&conn).copied().unwrap_or(0)
    }

    pub fn has_admin_flag(&self, conn: ConnectionId, flag: u8) -> bool {
        self.admin_flags(conn) & flag == flag
    }

    /// `AdminFlagsStat.SetFlag`: the stat is public, so everyone gets the new value.
    pub fn set_admin_flag(
        &mut self,
        conn: ConnectionId,
        flag: u8,
        status: bool,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let old = self.admin_flags(conn);
        let new = if status { old | flag } else { old & !flag };
        if new == old {
            return;
        }
        if flag == admin_flag::NOCLIP
            && super::movement::motor_trace_player(conn)
            && std::env::var("SLRUSTED_MOTOR_TRACE").as_deref() == Ok("1")
        {
            let state = self
                .motors
                .get(&conn)
                .map(|motor| motor.trace_noclip_state());
            eprintln!(
                "motor trace conn={conn} now={now:.3} noclip_toggle active={status} before=(vertical_velocity,grounded,wants_jump,immunity_since,received)={state:?}"
            );
        }
        self.admin_flags.insert(conn, new);
        let Some(target) = players.get(conn) else {
            return;
        };
        let stat = StatValues {
            sync_id: ADMIN_FLAGS_SYNC_ID,
            mode: SyncMode::Public,
            current: vec![new],
            max: vec![0],
        };
        let mut w = NetworkWriter::new();
        write_stat(&mut w, target.net_id, &stat, false);
        let packed = pack(self.network.stat_id, w.as_bytes());
        for &receiver in self.order.iter().filter(|c| **c != HOST_CONNECTION) {
            server.send_packed(receiver, &packed, RELIABLE, now);
        }
    }

    /// `DoorPermissionsPolicyExtensions.GetCombinedPermissions`: everything in bypass mode,
    /// otherwise the role's permissions plus the held item's. SCP roles grant ScpOverride
    /// (`FpcStandardScp.GetPermissions`); a disguised SCP-3114 only grants what it holds.
    pub fn door_permissions(&self, conn: ConnectionId) -> u16 {
        self.door_permissions_for(conn, None)
    }

    /// `DoorPermissionsPolicyExtensions.GetCombinedPermissions`, with the interacting
    /// `DoorVariant.TargetState` for requester-specific card permissions (`Some(true)` means
    /// the player is closing an open door).
    pub fn door_permissions_for(&self, conn: ConnectionId, target_open: Option<bool>) -> u16 {
        if self.has_admin_flag(conn, admin_flag::BYPASS_MODE) {
            return crate::doors::permission::ALL;
        }
        // `TemporaryBypass.GetPermissions`: intensity 1 grants `ScpOverride`, intensity 2
        // grants `All`. `WhiteCandy.Disabled` sets intensity 2 for three seconds.
        match self
            .effects
            .intensity(conn, crate::effects::Effect::TemporaryBypass)
        {
            1 => return crate::doors::permission::SCP_OVERRIDE,
            intensity if intensity > 1 => return crate::doors::permission::ALL,
            _ => {}
        }
        let held = self
            .inventories
            .as_ref()
            .map_or(0, |i| i.held_permissions_for(conn, target_open));
        let role_permissions = match self.roles.get(&conn).map(|r| r.role) {
            Some(r) if r == crate::roles::role::SCP_3114 => self.scp3114_door_permissions(conn),
            Some(r) if crate::roles::is_scp(r) => crate::doors::permission::SCP_OVERRIDE,
            _ => 0,
        };
        held | role_permissions
    }

    /// Route a door's `PermissionUsed` callback to the held keycard, if it is the provider.
    pub fn on_keycard_permission_used(
        &mut self,
        conn: ConnectionId,
        feedback: &crate::doors::PermissionFeedback,
    ) {
        let role = self.roles.get(&conn).map(|r| r.role);
        if role.is_some_and(|r| crate::roles::is_scp(r) && r != crate::roles::role::SCP_3114) {
            return;
        }
        if let Some(inventories) = &mut self.inventories {
            inventories.on_keycard_permission_used(conn, feedback);
        }
    }

    /// `RoundStart.RoundLength`: seconds since the round started, `None` in the lobby.
    pub fn round_length(&self, now: f64) -> Option<f64> {
        self.started_at.map(|t| (now - t).max(0.0))
    }

    /// `RoundSummary.RoundLock`.
    pub fn round_locked(&self) -> bool {
        self.summary.as_ref().is_some_and(|s| s.end.locked())
    }

    /// `FpcNoclip.IsPermitted`: noclip was unlocked for the player (`noclip` command).
    pub fn noclip_permitted(&self, conn: ConnectionId) -> bool {
        self.noclip_permitted.contains(&conn)
    }

    /// `FpcNoclip.PermitPlayer` / `UnpermitPlayer`.
    pub fn set_noclip_permitted(&mut self, conn: ConnectionId, permitted: bool) {
        if permitted {
            self.noclip_permitted.insert(conn);
        } else {
            self.noclip_permitted.remove(&conn);
        }
    }

    /// `QueryProcessor.GameplayData`: the holder sees the real roles behind the obfuscated
    /// `Overwatch` (`OverwatchRole.GetRoleForUser`).
    pub fn set_gameplay_data(&mut self, conn: ConnectionId, value: bool) {
        if value {
            self.gameplay_data.insert(conn);
        } else {
            self.gameplay_data.remove(&conn);
        }
    }

    /// Whether the role sync tells this player the real `Overwatch` role.
    pub fn gameplay_data(&self, conn: ConnectionId) -> bool {
        self.gameplay_data.contains(&conn)
    }

    /// `SpectatableVisibilityManager.SetHidden`: the state is kept for later joins, the message
    /// goes to every ready client.
    pub fn set_spectatable_hidden(
        &mut self,
        target: ConnectionId,
        hidden: bool,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        self.spectating.set_hidden(target, hidden);
        let Some(handle) = players.get(target) else {
            return;
        };
        let mut w = NetworkWriter::new();
        write_player_id(&mut w, handle.player_id);
        w.write_bool(hidden);
        let packed = pack(self.network.spectatable_visibility_id, w.as_bytes());
        for &conn in &self.order {
            if conn != HOST_CONNECTION && server.is_ready(conn) {
                server.send_packed(conn, &packed, RELIABLE, now);
            }
        }
    }

    /// `SpectatableVisibilityManager.OnPlayerAdded`: the hidden players a new client missed.
    pub fn send_hidden_spectatables(
        &self,
        conn: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        for target in self.spectating.hidden_players() {
            let Some(handle) = players.get(target) else {
                continue;
            };
            let mut w = NetworkWriter::new();
            write_player_id(&mut w, handle.player_id);
            w.write_bool(true);
            server.send_packed(
                conn,
                &pack(self.network.spectatable_visibility_id, w.as_bytes()),
                RELIABLE,
                now,
            );
        }
    }

    /// `RaTeamStatus` per wave in `WaveManager.Waves` order.
    pub fn wave_status(&self) -> Vec<WaveStatus> {
        self.waves.ra_status()
    }

    /// `VoiceChatMutes.GetFlags`.
    pub fn mute_flags(&self, conn: ConnectionId) -> u8 {
        self.mute_flags.get(&conn).copied().unwrap_or(0)
    }

    /// `VoiceChatMutes.SetFlags`: the player is told its flags
    /// (`VoiceChatMuteIndicator.SyncMuteMessage`).
    pub fn set_mute_flags(
        &mut self,
        conn: ConnectionId,
        flags: u8,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if flags == 0 {
            self.mute_flags.remove(&conn);
        } else {
            self.mute_flags.insert(conn, flags);
        }
        if self.is_muted(conn) {
            for state in self.scp939.values_mut() {
                state.mimicry.queue_revocation(conn);
            }
        }
        server.send_packed(
            conn,
            &pack(message_id(SYNC_MUTE_MESSAGE), &[flags]),
            RELIABLE,
            now,
        );
    }

    /// `VoiceChatMutes.IsMuted(hub)`: muted for regular voice chat, locally or globally.
    pub fn is_muted(&self, conn: ConnectionId) -> bool {
        self.mute_flags(conn) & (mute_flag::LOCAL_REGULAR | mute_flag::GLOBAL_REGULAR) != 0
    }

    /// `HealthStat.CurValue = value`, clamped to the stat's range, then synced. False without
    /// a health stat (spectators).
    pub fn set_health(
        &mut self,
        conn: ConnectionId,
        value: f32,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let Some(h) = self.health.get_mut(&conn) else {
            return false;
        };
        h.health = value.clamp(0.0, h.max_health);
        self.send_health(conn, players, server, now);
        true
    }

    /// `HealthStat.MaxValue`.
    pub fn max_health(&self, conn: ConnectionId) -> Option<f32> {
        self.health.get(&conn).map(|h| h.max_health)
    }

    /// `HealthStat.MaxValue = value`: the current value is clamped and both are synced.
    pub fn set_max_health(
        &mut self,
        conn: ConnectionId,
        value: f32,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let Some(h) = self.health.get_mut(&conn) else {
            return false;
        };
        if value == h.max_health {
            return true;
        }
        h.max_health = value;
        h.health = h.health.min(value);
        self.send_health(conn, players, server, now);
        self.send_max_stat(conn, players, server, now);
        true
    }

    /// `Inventory.UserInventory.Items` for `playerinventory`.
    pub fn inventory_items(&self, conn: ConnectionId) -> Vec<(u16, i32)> {
        self.inventories
            .as_ref()
            .map_or_else(Vec::new, |inv| inv.items(conn))
    }

    /// `Inventory.CurItem.SerialNumber`.
    pub fn inventory_current(&self, conn: ConnectionId) -> u16 {
        self.inventories
            .as_ref()
            .and_then(|inv| inv.current(conn))
            .map_or(0, |(serial, _)| serial)
    }

    /// `Inventory.ServerSelectItem` for `forceequip`.
    #[allow(clippy::too_many_arguments)]
    pub fn select_inventory_item(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let mut payload = NetworkWriter::new();
        payload.write_u16(serial);
        self.on_select_item(conn, payload.as_bytes(), players, world, server, now);
    }

    /// `RemoveItemCommand.RemoveItem`.
    #[allow(clippy::too_many_arguments)]
    pub fn remove_inventory_item(
        &mut self,
        conn: ConnectionId,
        item_type: i32,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        // `ServerRemoveItem` runs the held item's `OnHolstered`; stop a transmitting headset first.
        if let Some((serial, held)) = self.inventories.as_ref().and_then(|inv| inv.current(conn))
            && held == item_type
        {
            self.holster_scp1576(conn, serial, players, world, server, now);
        }
        let Some(inv) = self.inventories.as_mut() else {
            return false;
        };
        let removed = inv.remove_item(conn, item_type, players, world);
        if removed {
            inv.send(conn, players, world, server, now);
        }
        removed
    }

    /// `StatusEffectBase.ServerSetState` for the `effect` command.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_effect(
        &mut self,
        conn: ConnectionId,
        effect: crate::effects::Effect,
        intensity: u8,
        duration: f32,
        now: f64,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
    ) {
        if effect == crate::effects::Effect::PocketCorroding {
            self.set_pocket_effect(conn, intensity, duration, players, world, server, now);
            return;
        }
        if effect == crate::effects::Effect::Hypothermia {
            self.force_cold(conn, intensity, duration);
            return;
        }
        self.effects
            .set_state(conn, effect, intensity, duration, now, players, world);
    }

    /// `ClearEffectsCommand`: every effect's intensity set to 0.
    pub fn clear_effects(&mut self, conn: ConnectionId, players: &Players, world: &mut World) {
        self.clear_forced_cold(conn);
        self.pocket_dimension.forget(conn);
        self.effects.reset(conn, players, world, None);
    }

    /// `StatBase.AddAmount(amount, percentageCap)` on the health stat.
    pub fn add_health(
        &mut self,
        conn: ConnectionId,
        amount: f32,
        percentage_cap: f32,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let Some(h) = self.health.get(&conn) else {
            return false;
        };
        let max = h.max_health * percentage_cap.clamp(0.0, 1.0);
        let value = (h.health + amount).clamp(0.0, max.max(0.0));
        self.set_health(conn, value, players, server, now)
    }

    /// `KillCommand`: `DealDamage(new UniversalDamageHandler(-1, DeathTranslations.Unknown))`.
    /// True when the player died.
    pub fn admin_kill(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let handler = DamageHandler::universal(crate::damage::KILL, translation::UNKNOWN);
        let (outcome, _) = self.deal_damage(conn, handler, None, players, world, server, now);
        outcome == Outcome::Death
    }

    /// `StripCommand`: every item and all reserve ammo removed (nothing is dropped).
    pub fn strip(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        if self.inventories.is_none() {
            return false;
        }
        self.reset_medicine(conn, players, world, server, now);
        self.reset_scp1576(conn, players, world, server, now);
        self.reset_throw(conn, players, world, server, now);
        if let Some(inv) = &mut self.inventories {
            inv.clear(conn, players, world, server, now);
        }
        true
    }

    /// `DisarmCommand`: `SetDisarmedStatus(null)`, `ServerDropEverything`, then the entry
    /// with disarmer 0 (the admin sentinel `ValidateEntry` skips). The list goes out at once.
    pub fn admin_disarm(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        // `HumanRole.AllowDisarming` refuses a target whose blockers contain `BeDisarmed`; keep
        // the admin command from disarming a marshmallow holder too.
        if self.marshmallow_blocks(conn, crate::marshmallow::interaction::BE_DISARMED) {
            return;
        }
        self.disarming.release(conn);
        self.drop_items_at(conn, self.position_of(conn), players, world, server, now);
        if let Some(inv) = &mut self.inventories {
            for (item, amount) in inv.ammo_entries(conn) {
                self.searches.drop_ammo_all(
                    conn,
                    item,
                    amount,
                    self.roles[&conn].position,
                    inv,
                    players,
                    world,
                    server,
                    now,
                    &self.waypoints,
                );
            }
        }
        self.disarming.entries.insert(conn, HOST_CONNECTION);
        let packed = self.disarming.snapshot(players);
        for &c in &self.order {
            if server.is_ready(c) {
                server.send_packed(c, &packed, RELIABLE, now);
            }
        }
    }

    /// `ReleaseCommand`: `SetDisarmedStatus(null)` and the list, nothing else.
    pub fn admin_release(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        self.disarming.release(conn);
        let packed = self.disarming.snapshot(players);
        for &c in &self.order {
            if server.is_ready(c) {
                server.send_packed(c, &packed, RELIABLE, now);
            }
        }
    }

    /// `FpcNoclipToggleMessage.ProcessMessage`: a permitted player with a first-person role
    /// flips its noclip flag; other roles are told noclip is not supported. Returns the
    /// game console line for the player, if any.
    pub fn on_noclip_toggle(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) -> Option<&'static str> {
        if !self.noclip_permitted(conn) {
            return None;
        }
        if !self.fpc.contains_key(&conn) {
            return Some("Noclip is not supported for this class.");
        }
        let on = !self.has_admin_flag(conn, admin_flag::NOCLIP);
        self.set_admin_flag(conn, admin_flag::NOCLIP, on, players, server, now);
        None
    }
}
