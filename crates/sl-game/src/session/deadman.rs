//! Session hooks for the Deadman's Switch.

use mirror_proto::{NetworkWriter, message_id, pack};
use sl_net::world::{HOST_CONNECTION, World};
use sl_net::{ConnectionId, MirrorServer, server::RELIABLE};

use super::{Log, Session};
use crate::roles::{is_scp, role};

/// `DeadmanSwitch+DeadMansSequenceActiveMessage`, schema id 48587.
const SEQUENCE_ACTIVE_MESSAGE: &str = "DeadmanSwitch+DeadMansSequenceActiveMessage";

impl Session {
    pub fn deadman_sequence_active(&self) -> bool {
        self.deadman.sequence_active()
    }

    pub fn set_deadman_force_countdown(&mut self, force: bool) {
        self.deadman.set_force_countdown(force);
    }

    /// `DeadmanSwitch.ForceCountdownToggle`.
    pub fn deadman_force_countdown(&self) -> bool {
        self.deadman.force_countdown()
    }

    /// `DeadmanSwitch.ForceCountdownToggle = !ForceCountdownToggle`: turning it off resets the
    /// countdown and tells the clients the sequence is no longer active.
    pub fn toggle_deadman_force_countdown(&mut self, server: &mut MirrorServer, now: f64) -> bool {
        let force = !self.deadman.force_countdown();
        self.deadman.set_force_countdown(force);
        if !force {
            for &conn in &self.order {
                self.sync_deadman_to(conn, server, now);
            }
        }
        force
    }

    /// `DeadmanSwitch.CountdownTimeLeft`.
    pub fn deadman_countdown(&self) -> f64 {
        self.deadman.countdown()
    }

    /// `DeadmanSwitch.CountdownTimeLeft = value`.
    pub fn set_deadman_countdown(&mut self, seconds: f64) {
        self.deadman.set_countdown(seconds);
    }

    pub fn configure_deadman(&mut self, enabled: bool, activation_time: f64) {
        self.config.dms_enabled = enabled;
        self.config.dms_activation_time = activation_time;
        self.deadman.set_max_countdown(activation_time);
    }

    pub fn on_deadman_wave_spawned(&mut self, mini: bool) {
        self.deadman.on_wave_spawned(mini);
    }

    /// Updates the config-backed DMS timer. Returns whether the protocol activated.
    pub fn update_deadman(
        &mut self,
        players: &crate::players::Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        simulation_dt: f64,
    ) -> Vec<Log> {
        // `DeadmanSwitch.OnUpdate` exits unless AlphaWarheadController.SingletonSet.
        let Some(warhead) = self.warhead.as_ref() else {
            return Vec::new();
        };
        if !warhead.deadman_available() {
            return Vec::new();
        }
        let ntf = self.waves.respawn_tokens(crate::respawn::Wave::Ntf);
        let chaos = self.waves.respawn_tokens(crate::respawn::Wave::Chaos);
        let start = self.deadman.update(
            simulation_dt,
            crate::deadman::Conditions {
                enabled: self.config.dms_enabled,
                ntf_wave_exists: ntf.is_some(),
                chaos_wave_exists: chaos.is_some(),
                ntf_respawn_tokens: ntf.unwrap_or_default(),
                chaos_respawn_tokens: chaos.unwrap_or_default(),
                warhead_detonated: self
                    .warhead
                    .as_ref()
                    .is_some_and(crate::warhead::Warhead::detonated),
            },
        );
        if !start || !self.initiate_deadman(players, world, server, now) {
            return Vec::new();
        }
        vec!["Deadman's Switch activated".into()]
    }

    /// `DeadmanSwitch.InitiateProtocol`: starts the warhead's deadman sequence, heals the SCPs
    /// by the activation amount and syncs the sequence state.
    pub fn initiate_deadman(
        &mut self,
        players: &crate::players::Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let already_started = self
            .warhead
            .as_ref()
            .is_some_and(crate::warhead::Warhead::deadman_started);
        let allowed = self
            .warhead
            .as_mut()
            .is_some_and(|w| w.start_deadman(&self.schema, world, now));
        if allowed && !already_started {
            self.pending_world_events
                .push(crate::session::admin::PendingWorldEvent::WarheadStarted { automatic: true });
        }
        if !self.deadman.activate(allowed) {
            return false;
        }
        let primary_spawns = self.waves.primary_spawns();
        let mut gains = Vec::new();
        for (&conn, state) in &self.roles {
            if already_started {
                continue;
            }
            if (players.get(conn).is_none() && conn != HOST_CONNECTION)
                || !is_healthbar_scp(state.role)
            {
                continue;
            }
            if let Some(health) = self.health.get_mut(&conn) {
                let before = health.health;
                health.health = activation_heal(health.health, health.max_health, primary_spawns);
                gains.push((conn, before, health.health));
                self.pending_stats.push(conn);
            }
        }
        for (conn, before, after) in gains {
            self.dispatch_player_healed(conn, before, after, players, server);
        }
        for &conn in &self.order {
            self.sync_deadman_to(conn, server, now);
        }
        true
    }

    /// Sends current sequence state to a newly ready player.
    pub fn sync_deadman_to(&self, conn: ConnectionId, server: &mut MirrorServer, now: f64) {
        if !server.is_ready(conn) {
            return;
        }
        server.send_packed(
            conn,
            &deadman_packet(self.deadman.sequence_active()),
            RELIABLE,
            now,
        );
    }
}

fn deadman_packet(active: bool) -> Vec<u8> {
    let mut writer = NetworkWriter::new();
    writer.write_bool(active);
    pack(message_id(SEQUENCE_ACTIVE_MESSAGE), writer.as_bytes())
}

fn is_healthbar_scp(role_id: i8) -> bool {
    is_scp(role_id) && !matches!(role_id, role::SCP_049_2 | role::SCP_079)
}

fn activation_heal(current: f32, max: f32, primary_spawns: u32) -> f32 {
    // DeadmanSwitch.OnActivationHeal uses completed limited non-mini waves, not tickets.
    let threshold = max * (0.075 * primary_spawns as f32);
    if current >= threshold {
        (current + 250.0).min(max)
    } else {
        threshold + 250.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn healing_matches_healthbar_scp_exclusions() {
        assert!(is_healthbar_scp(role::SCP_173));
        assert!(!is_healthbar_scp(role::SCP_049_2));
        assert!(!is_healthbar_scp(role::SCP_079));
        assert!(!is_healthbar_scp(role::SCIENTIST));
    }

    #[test]
    fn activation_heal_preserves_the_native_below_threshold_overheal() {
        assert_eq!(activation_heal(100.0, 1000.0, 4), 550.0);
        assert_eq!(activation_heal(900.0, 1000.0, 4), 1000.0);
        assert_eq!(activation_heal(40.0, 100.0, 8), 310.0);
    }

    #[test]
    fn deadman_heal_uses_completed_primary_wave_count_not_tokens_or_minis() {
        use crate::respawn::{Wave, Waves};

        let mut waves = Waves::default();
        assert_eq!(
            activation_heal(100.0, 1000.0, waves.primary_spawns()),
            350.0
        );
        waves.complete_spawn(Wave::Ntf, 2);
        waves.complete_spawn(Wave::NtfMini, 3);
        waves.complete_spawn(Wave::Chaos, 0);
        assert_eq!(waves.primary_spawns(), 2);
        assert_eq!(
            activation_heal(100.0, 1000.0, waves.primary_spawns()),
            400.0
        );
        assert_eq!(
            activation_heal(200.0, 1000.0, waves.primary_spawns()),
            450.0
        );
    }

    #[test]
    fn late_join_sequence_message_matches_schema_id_and_bool_writer() {
        let packet = deadman_packet(true);
        assert_eq!(
            u16::from_le_bytes([packet[0], packet[1]]),
            message_id(SEQUENCE_ACTIVE_MESSAGE)
        );
        assert_eq!(packet[2..], [1]);
    }
}
