//! Server authority for SCP-939's client-side mimicry recordings and surface ripples.
//! No audio is stored by the server: the stock client owns the playback buffer.

use std::collections::{HashMap, HashSet, VecDeque};

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};
use sl_net::ConnectionId;

use crate::fpc::write_player_id;
use crate::subroutines::AbilityCooldown;
use crate::waypoints::RelativePosition;

const MARK_UPTIME: f64 = 5.0;
const SETTINGS_SELECTED: u8 = 1;
const ALLOW_MIC_CAPTURE: u8 = 2;
const ALLOW_RECORDING: u8 = 4;
const CONSENT: u8 = SETTINGS_SELECTED | ALLOW_MIC_CAPTURE | ALLOW_RECORDING;
const NATURAL_RIPPLE_COOLDOWN: f64 = 20.0;
const SURFACE_RIPPLE_COOLDOWN: f64 = 10.0;
// PickupRippleTrigger uses RateLimiter(0f, 8, 0.2f).
const PICKUP_RIPPLE_LIMIT: usize = 8;
const PICKUP_RIPPLE_WINDOW: f64 = 0.2_f32 as f64;

/// `MimicPointController.RpcStateMsg` values in the 14.2.9 schema.
pub(crate) mod point_rpc {
    pub const PLACED_BY_USER: u8 = 25;
    pub const REMOVED_BY_USER: u8 = 26;
    pub const DESTROYED_BY_DISTANCE: u8 = 27;
}

pub(crate) fn consent(flags: Option<u8>) -> bool {
    flags.is_some_and(|flags| flags & CONSENT == CONSENT)
}

pub(crate) fn require_consumed(reader: &NetworkReader<'_>) -> Result<(), ReadError> {
    if reader.remaining() != 0 {
        return Err(ReadError::InvalidData("trailing mimicry command bytes"));
    }
    Ok(())
}

pub(crate) fn recording_rpc(player_id: i32, revoke: bool) -> Vec<u8> {
    let mut writer = NetworkWriter::new();
    writer.write_bool(revoke);
    write_player_id(&mut writer, player_id);
    writer.into_bytes()
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Mimicry {
    attacked: HashMap<ConnectionId, f64>,
    granted: HashSet<ConnectionId>,
    confirmed: HashSet<ConnectionId>,
    pending_revocations: HashSet<ConnectionId>,
    // (last time, whether natural)
    ripples: HashMap<ConnectionId, (f64, bool)>,
    pickup_ripples: VecDeque<f64>,
    pub(crate) point: Option<RelativePosition>,
    pub(crate) environmental: AbilityCooldown,
}

impl Mimicry {
    pub(crate) fn mark(&mut self, victim: ConnectionId, now: f64) {
        self.attacked.insert(victim, now);
    }

    pub(crate) fn grant(&mut self, victim: ConnectionId, now: f64) -> bool {
        if self.pending_revocations.contains(&victim) {
            return false;
        }
        // MimicryRecorder.ClearExpiredTargets compares TimeSpan.Seconds, the
        // whole-second component of Stopwatch.Elapsed, with MarkUptime.
        if !self.attacked.remove(&victim).is_some_and(|time| {
            let elapsed = now - time;
            elapsed.is_finite() && elapsed >= 0.0 && elapsed.floor().rem_euclid(60.0) <= MARK_UPTIME
        }) {
            return false;
        }
        self.granted.insert(victim);
        self.confirmed.remove(&victim);
        true
    }

    pub(crate) fn confirm(&mut self, victim: ConnectionId) -> bool {
        self.granted.contains(&victim) && self.confirmed.insert(victim)
    }

    pub(crate) fn revoke(&mut self, victim: ConnectionId) -> bool {
        self.attacked.remove(&victim);
        self.confirmed.remove(&victim);
        self.granted.remove(&victim)
    }

    pub(crate) fn queue_revocation(&mut self, victim: ConnectionId) {
        if self.revoke(victim) {
            self.pending_revocations.insert(victim);
        }
    }

    pub(crate) fn take_revocations(&mut self) -> Vec<ConnectionId> {
        self.pending_revocations.drain().collect()
    }

    pub(crate) fn granted(&self) -> impl Iterator<Item = ConnectionId> + '_ {
        self.granted.iter().copied()
    }

    pub(crate) fn forget(&mut self, victim: ConnectionId) {
        self.revoke(victim);
        self.ripples.remove(&victim);
        self.pending_revocations.remove(&victim);
    }

    pub(crate) fn natural_ripple(&mut self, victim: ConnectionId, now: f64) {
        self.ripples.insert(victim, (now, true));
    }

    pub(crate) fn pickup_ripple(&mut self, now: f64) -> bool {
        while self
            .pickup_ripples
            .front()
            .is_some_and(|&last| now - last >= PICKUP_RIPPLE_WINDOW)
        {
            self.pickup_ripples.pop_front();
        }
        if self.pickup_ripples.len() >= PICKUP_RIPPLE_LIMIT {
            return false;
        }
        self.pickup_ripples.push_back(now);
        true
    }

    pub(crate) fn surface_ripple(&mut self, victim: ConnectionId, now: f64) -> bool {
        let last = self.ripples.entry(victim).or_insert((now, false));
        let delay = if last.1 {
            NATURAL_RIPPLE_COOLDOWN
        } else {
            SURFACE_RIPPLE_COOLDOWN
        };
        if now - last.0 < delay {
            return false;
        }
        *last = (now, false);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mimicry_command_rejects_trailing_bytes() {
        assert!(require_consumed(&NetworkReader::new(&[])).is_ok());
        assert!(require_consumed(&NetworkReader::new(&[1])).is_err());
    }

    #[test]
    fn consent_requires_all_three_flags() {
        for flags in 0..7 {
            assert!(!consent(Some(flags)));
        }
        assert!(!consent(None));
        assert!(consent(Some(7)));
    }

    #[test]
    fn grants_require_recent_attack_and_confirm_only_once() {
        let mut state = Mimicry::default();
        assert!(!state.grant(3, 10.0));
        state.mark(3, 10.0);
        assert!(!state.grant(3, 16.0));
        state.mark(3, 20.0);
        assert!(state.grant(3, 25.99));
        assert!(state.confirm(3));
        assert!(!state.confirm(3));
        assert!(state.revoke(3));
        assert!(!state.confirm(3));
    }

    #[test]
    fn attack_expiry_uses_the_elapsed_seconds_component() {
        let mut state = Mimicry::default();
        state.mark(3, 0.0);
        assert!(state.grant(3, 60.5));
    }

    #[test]
    fn queued_revocation_invalidates_consent_before_the_next_tick() {
        let mut state = Mimicry::default();
        state.mark(4, 1.0);
        assert!(state.grant(4, 2.0));
        state.queue_revocation(4);
        assert!(!state.confirm(4));
        state.mark(4, 3.0);
        assert!(!state.grant(4, 3.0));
        assert_eq!(state.take_revocations(), vec![4]);
        assert!(state.grant(4, 3.0));
    }

    #[test]
    fn surface_ripple_waits_longer_after_natural_sound() {
        let mut state = Mimicry::default();
        assert!(!state.surface_ripple(4, 0.0));
        assert!(!state.surface_ripple(4, 9.99));
        assert!(state.surface_ripple(4, 10.0));
        state.natural_ripple(4, 11.0);
        assert!(!state.surface_ripple(4, 30.99));
        assert!(state.surface_ripple(4, 31.0));
        state.forget(4);
        assert!(!state.surface_ripple(4, 100.0));
    }

    #[test]
    fn pickup_ripples_are_limited_per_owner_and_recover_after_the_window() {
        let mut first = Mimicry::default();
        let mut second = Mimicry::default();
        for _ in 0..PICKUP_RIPPLE_LIMIT {
            assert!(first.pickup_ripple(0.0));
        }
        assert!(!first.pickup_ripple(PICKUP_RIPPLE_WINDOW - 0.0001));
        assert!(second.pickup_ripple(1.0));
        assert!(first.pickup_ripple(PICKUP_RIPPLE_WINDOW));
        assert!(Mimicry::default().pickup_ripple(1.0));
    }
}
