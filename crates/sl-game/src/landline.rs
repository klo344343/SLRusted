//! Landline phones (`LandlinePhone`, `LandlineCallManager`): the server-side
//! call state machine for one normal gameplay call.
//!
//! The phone-to-phone transitions mirror the native server logic:
//! `LandlinePhone.ServerInteract` (interact routing by current state),
//! `ServerDialOut` (every other phone rings), `ServerJoinCall` (answer or
//! join an active call), `ServerDisconnect` (hang up, with the
//! `OnStateChanged` cascade that disconnects the last remaining in-call
//! phone), and the per-frame `Update` timers (ring timeout to `LineBusy` /
//! `Idle`, disconnect cooldown back to `Idle`, auto-hangup without usage).
//!
//! Voice validation and routing are deliberately not wired here:
//! `ValidatePlayer` depends on the caller's voice module and position, and
//! the `SelfReportMessage` / `LandlineSyncMessage` exchange belongs to the
//! voice layer. Callers that already validated a user report it through
//! [`LandlineNetwork::report_user`]; removing a user happens through
//! [`LandlineNetwork::remove_player`] (the native `OnPlayerRemoved` cleanup
//! for both server and sync user lists). A phone whose last user leaves is
//! **not** reset immediately: it stays `InCall` until its auto-hangup timer
//! expires (nobody calls `confirm_usage` any more), then follows the normal
//! `Disconnected` cascade and cooldown.
//!
//! Timer values are injected as [`PhoneConfig`]: the extracted prefab data
//! (`identities.json`) does not carry the serialized fields yet (`settings`
//! is empty for `LandlinePhone`), so no native defaults are claimed here.

use sl_net::ConnectionId;

/// `LandlinePhone.PhoneState`: wire values from the native schema enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhoneState {
    Idle = 0,
    DialingOut = 1,
    Ringing = 2,
    InCall = 3,
    LineBusy = 4,
    Disconnected = 5,
}

impl PhoneState {
    pub fn to_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::Idle,
            1 => Self::DialingOut,
            2 => Self::Ringing,
            3 => Self::InCall,
            4 => Self::LineBusy,
            5 => Self::Disconnected,
            _ => return None,
        })
    }
}

/// Per-phone timers (`_maxRingingTimeBeforeBusy`, `_onDisconnectCooldown`,
/// `_autoHangupWithoutUsageTime` on the native prefab). Injected because
/// the extracted data does not carry them yet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PhoneConfig {
    /// Seconds a `DialingOut` phone waits for an answer before `LineBusy`
    /// (and a `Ringing` phone before falling back to `Idle`).
    pub max_ringing: f64,
    /// Seconds a `LineBusy` / `Disconnected` phone cools down before `Idle`.
    pub disconnect_cooldown: f64,
    /// Seconds an `InCall` phone survives without `confirm_usage`.
    pub auto_hangup_without_usage: f64,
}

/// One phone (`LandlinePhone`): name plus the synced call state and timers.
#[derive(Clone, Debug)]
pub struct LandlinePhone {
    name: String,
    state: PhoneState,
    ring_elapsed: f64,
    cooldown_elapsed: f64,
    auto_hangup_remaining: f64,
}

impl LandlinePhone {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            state: PhoneState::Idle,
            ring_elapsed: 0.0,
            cooldown_elapsed: 0.0,
            auto_hangup_remaining: 0.0,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn state(&self) -> PhoneState {
        self.state
    }
}

/// A validated caller currently on a phone (`LandlineCallManager` server
/// user list). Volume is kept as the sync code the native manager broadcasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhoneUser {
    pub conn: ConnectionId,
    pub phone: usize,
    pub volume_code: i8,
}

/// All phones of one round plus their callers (`LandlinePhone.AllInstances`,
/// `InCallInstances` as the computed in-call set, and the manager's server
/// user list).
#[derive(Clone, Debug)]
pub struct LandlineNetwork {
    config: PhoneConfig,
    phones: Vec<LandlinePhone>,
    users: Vec<PhoneUser>,
}

impl LandlineNetwork {
    pub fn new(config: PhoneConfig) -> Self {
        Self {
            config,
            phones: Vec::new(),
            users: Vec::new(),
        }
    }

    /// Registers a phone (`Start`: instance joins `AllInstances`). Name
    /// uniquification between same-prefix phones is left to the caller for
    /// now; names arrive from the extracted prefab data.
    pub fn add_phone(&mut self, name: impl Into<String>) -> usize {
        self.phones.push(LandlinePhone::new(name));
        self.phones.len() - 1
    }

    pub fn phone(&self, phone: usize) -> Option<&LandlinePhone> {
        self.phones.get(phone)
    }

    pub fn state(&self, phone: usize) -> Option<PhoneState> {
        self.phones.get(phone).map(|p| p.state)
    }

    /// `InCallInstances.Count`: phones currently `InCall`.
    pub fn in_call_count(&self) -> usize {
        self.phones
            .iter()
            .filter(|p| p.state == PhoneState::InCall)
            .count()
    }

    /// `ServerGetPhoneUsers`: validated callers currently on this phone.
    pub fn users_on(&self, phone: usize) -> usize {
        self.users.iter().filter(|u| u.phone == phone).count()
    }

    pub fn user_phone(&self, conn: ConnectionId) -> Option<usize> {
        self.users.iter().find(|u| u.conn == conn).map(|u| u.phone)
    }

    /// `ServerInteract`: the interacting player plays no role in the
    /// transition itself — the phone's current state decides.
    pub fn interact(&mut self, phone: usize) {
        let Some(current) = self.phone(phone).map(|p| p.state) else {
            return;
        };
        match current {
            PhoneState::Idle => {
                if self.in_call_count() > 0 {
                    self.join_call(phone);
                } else {
                    self.dial_out(phone);
                }
            }
            PhoneState::Ringing => self.join_call(phone),
            PhoneState::InCall => {
                if self.users_on(phone) <= 1 {
                    self.disconnect(phone);
                }
            }
            PhoneState::DialingOut | PhoneState::LineBusy | PhoneState::Disconnected => {}
        }
    }

    /// `ServerConfirmUsage`: re-arms the auto-hangup timer. Sent on join,
    /// then every frame by the manager while a validated user is present.
    pub fn confirm_usage(&mut self, phone: usize) {
        if let Some(p) = self.phones.get_mut(phone) {
            p.auto_hangup_remaining = self.config.auto_hangup_without_usage;
        }
    }

    /// `Update`: one server frame of the native timers. `dt` is seconds.
    /// Transitions are decided on the states at frame start, so a phone
    /// disconnected by cascade earlier in the same frame does not also
    /// accrue cooldown for that frame (native per-object `Update` order is
    /// engine-defined; the snapshot keeps this model deterministic).
    pub fn tick(&mut self, dt: f64) {
        let snapshot: Vec<PhoneState> = self.phones.iter().map(|p| p.state).collect();
        for (phone, state) in snapshot.iter().enumerate() {
            match state {
                PhoneState::DialingOut => {
                    if self.in_call_count() > 0 {
                        self.join_call(phone);
                    } else {
                        self.phones[phone].ring_elapsed += dt;
                        if self.phones[phone].ring_elapsed > self.config.max_ringing {
                            self.phones[phone].cooldown_elapsed = 0.0;
                            self.set_state(phone, PhoneState::LineBusy);
                        }
                    }
                }
                PhoneState::Ringing => {
                    self.phones[phone].ring_elapsed += dt;
                    if self.phones[phone].ring_elapsed > self.config.max_ringing {
                        self.set_state(phone, PhoneState::Idle);
                    }
                }
                PhoneState::LineBusy | PhoneState::Disconnected => {
                    self.phones[phone].cooldown_elapsed += dt;
                    if self.phones[phone].cooldown_elapsed >= self.config.disconnect_cooldown {
                        self.set_state(phone, PhoneState::Idle);
                    }
                }
                PhoneState::InCall => {
                    self.phones[phone].auto_hangup_remaining -= dt;
                    if self.phones[phone].auto_hangup_remaining <= 0.0 {
                        self.disconnect(phone);
                    }
                }
                PhoneState::Idle => {}
            }
        }
    }

    /// The registry half of `ServerReceiveRequestMessage`: the caller has
    /// already validated the user against the phone. Reporting from a
    /// different phone moves the user; reporting the same phone again is a
    /// no-op (never duplicated).
    pub fn report_user(&mut self, conn: ConnectionId, phone: usize, volume: f32) {
        let code = volume_to_code(volume);
        if let Some(existing) = self.users.iter_mut().find(|u| u.conn == conn) {
            if existing.phone == phone {
                return;
            }
            existing.phone = phone;
            existing.volume_code = code;
            return;
        }
        self.users.push(PhoneUser {
            conn,
            phone,
            volume_code: code,
        });
    }

    /// `OnPlayerRemoved` (manager side): drops the player's user entry.
    /// Phone states are intentionally untouched — an `InCall` phone whose
    /// last user left hangs up through the auto-hangup timer in `tick`.
    /// Returns whether an entry was removed.
    pub fn remove_player(&mut self, conn: ConnectionId) -> bool {
        let before = self.users.len();
        self.users.retain(|u| u.conn != conn);
        self.users.len() != before
    }

    /// `ServerDialOut`: this phone dials, every other phone rings
    /// (unconditionally, as natively).
    fn dial_out(&mut self, phone: usize) {
        self.set_state(phone, PhoneState::DialingOut);
        for other in 0..self.phones.len() {
            if other != phone {
                self.set_state(other, PhoneState::Ringing);
            }
        }
    }

    /// `ServerJoinCall`: answer a ringing phone, or join an active call.
    fn join_call(&mut self, phone: usize) {
        self.set_state(phone, PhoneState::InCall);
        self.confirm_usage(phone);
    }

    /// `ServerDisconnect`: hang up and start the disconnect cooldown.
    fn disconnect(&mut self, phone: usize) {
        if let Some(p) = self.phones.get_mut(phone) {
            p.cooldown_elapsed = 0.0;
        }
        self.set_state(phone, PhoneState::Disconnected);
    }

    /// `OnStateChanged` side effects relevant to the state machine (audio
    /// cues and the `OnAnyStateChanged` event stay with the client layer):
    /// entering `DialingOut`/`Ringing` restarts the ring timer, entering
    /// `InCall` arms the auto-hangup timer, entering `Disconnected`
    /// disconnects the last remaining in-call phone.
    fn set_state(&mut self, phone: usize, new: PhoneState) {
        let Some(p) = self.phones.get(phone) else {
            return;
        };
        if p.state == new {
            return;
        }
        self.phones[phone].state = new;
        match new {
            PhoneState::DialingOut | PhoneState::Ringing => {
                self.phones[phone].ring_elapsed = 0.0;
            }
            PhoneState::InCall => {
                self.phones[phone].auto_hangup_remaining = self.config.auto_hangup_without_usage;
            }
            PhoneState::Disconnected => {
                if self.in_call_count() == 1
                    && let Some(other) = self
                        .phones
                        .iter()
                        .position(|p| p.state == PhoneState::InCall)
                {
                    self.disconnect(other);
                }
            }
            PhoneState::Idle | PhoneState::LineBusy => {}
        }
    }
}

/// `LandlineCallManager.VolumeToCode`: `clamp01(volume) * 127`, truncated
/// toward zero (the negative removal code is the manager's own sentinel,
/// never produced here).
pub fn volume_to_code(volume: f32) -> i8 {
    (volume.clamp(0.0, 1.0) * 127.0) as i8
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixture timers only — not native prefab values (see module docs).
    fn config() -> PhoneConfig {
        PhoneConfig {
            max_ringing: 1.0,
            disconnect_cooldown: 2.0,
            auto_hangup_without_usage: 5.0,
        }
    }

    fn two_phones() -> (LandlineNetwork, usize, usize) {
        let mut net = LandlineNetwork::new(config());
        let a = net.add_phone("A");
        let b = net.add_phone("B");
        (net, a, b)
    }

    /// A answered normal call: A auto-joined after B picked up.
    fn pair_in_call() -> (LandlineNetwork, usize, usize) {
        let (mut net, a, b) = two_phones();
        net.interact(a);
        net.interact(b);
        net.tick(0.1);
        (net, a, b)
    }

    #[test]
    fn state_wire_values_match_the_schema_enum() {
        for (state, value) in [
            (PhoneState::Idle, 0),
            (PhoneState::DialingOut, 1),
            (PhoneState::Ringing, 2),
            (PhoneState::InCall, 3),
            (PhoneState::LineBusy, 4),
            (PhoneState::Disconnected, 5),
        ] {
            assert_eq!(state.to_u8(), value);
            assert_eq!(PhoneState::from_u8(value), Some(state));
        }
        assert_eq!(PhoneState::from_u8(6), None);
        assert_eq!(PhoneState::from_u8(u8::MAX), None);
    }

    #[test]
    fn ringing_phone_answers_and_the_caller_auto_joins() {
        let (mut net, a, b) = two_phones();
        net.interact(a);
        assert_eq!(net.state(a), Some(PhoneState::DialingOut));
        assert_eq!(net.state(b), Some(PhoneState::Ringing));

        net.interact(b);
        assert_eq!(net.state(b), Some(PhoneState::InCall));

        // The dialing phone joins on the next frame, not by interact.
        net.tick(0.1);
        assert_eq!(net.state(a), Some(PhoneState::InCall));
        assert_eq!(net.in_call_count(), 2);
    }

    #[test]
    fn unanswered_dial_times_out_to_line_busy_then_idle() {
        let (mut net, a, b) = two_phones();
        net.interact(a);
        net.tick(1.1);
        assert_eq!(net.state(a), Some(PhoneState::LineBusy));
        assert_eq!(net.state(b), Some(PhoneState::Idle));

        // Interact is a no-op while busy; the cooldown returns it to Idle.
        net.interact(a);
        assert_eq!(net.state(a), Some(PhoneState::LineBusy));
        net.tick(2.0);
        assert_eq!(net.state(a), Some(PhoneState::Idle));
    }

    #[test]
    fn idle_phone_joins_an_active_call_instead_of_dialing() {
        let (mut net, a, b) = pair_in_call();
        let c = net.add_phone("C");
        net.interact(c);
        assert_eq!(net.state(c), Some(PhoneState::InCall));
        assert_eq!(net.in_call_count(), 3);
        // Dialing an already-connected phone changed nothing for the pair.
        assert_eq!(net.state(a), Some(PhoneState::InCall));
        assert_eq!(net.state(b), Some(PhoneState::InCall));
    }

    #[test]
    fn hangup_needs_the_last_user_and_disconnects_the_pair() {
        let (mut net, a, b) = pair_in_call();
        net.report_user(10, a, 0.5);
        net.report_user(11, a, 0.5);
        net.report_user(12, b, 0.5);

        // Two users on A: interact does not hang up.
        net.interact(a);
        assert_eq!(net.state(a), Some(PhoneState::InCall));

        assert!(net.remove_player(11));
        net.interact(a);
        assert_eq!(net.state(a), Some(PhoneState::Disconnected));
        // Cascade: the only remaining in-call phone disconnects too.
        assert_eq!(net.state(b), Some(PhoneState::Disconnected));
        assert_eq!(net.in_call_count(), 0);

        // Interact is a no-op while disconnected; cooldown returns to Idle.
        net.interact(a);
        assert_eq!(net.state(a), Some(PhoneState::Disconnected));
        net.tick(2.0);
        assert_eq!(net.state(a), Some(PhoneState::Idle));
        assert_eq!(net.state(b), Some(PhoneState::Idle));
    }

    #[test]
    fn leaving_player_is_cleared_by_the_auto_hangup_timer_not_instantly() {
        let (mut net, a, b) = pair_in_call();
        net.report_user(10, a, 0.5);
        net.report_user(11, b, 0.5);

        assert!(net.remove_player(11));
        assert!(!net.remove_player(11));
        assert_eq!(net.users_on(b), 0);
        // Removal alone does not touch phone state.
        assert_eq!(net.state(b), Some(PhoneState::InCall));

        // Half the auto-hangup window later both phones are still up...
        net.tick(2.5);
        assert_eq!(net.state(a), Some(PhoneState::InCall));
        assert_eq!(net.state(b), Some(PhoneState::InCall));

        // ...then the unconfirmed phones hang up and cool down to Idle.
        net.tick(2.5);
        assert_eq!(net.state(a), Some(PhoneState::Disconnected));
        assert_eq!(net.state(b), Some(PhoneState::Disconnected));
        net.tick(2.0);
        assert_eq!(net.state(a), Some(PhoneState::Idle));
        assert_eq!(net.state(b), Some(PhoneState::Idle));
    }

    #[test]
    fn report_user_switches_phone_without_duplicating() {
        let (mut net, a, b) = two_phones();
        net.report_user(10, a, 0.5);
        net.report_user(10, a, 0.25);
        assert_eq!(net.users_on(a), 1);

        net.report_user(10, b, 0.5);
        assert_eq!(net.users_on(a), 0);
        assert_eq!(net.users_on(b), 1);
        assert_eq!(net.user_phone(10), Some(b));
    }

    #[test]
    fn interact_is_a_noop_while_dialing_out() {
        let (mut net, a, b) = two_phones();
        net.interact(a);
        net.interact(a);
        assert_eq!(net.state(a), Some(PhoneState::DialingOut));
        assert_eq!(net.state(b), Some(PhoneState::Ringing));
    }

    #[test]
    fn volume_codes_clamp_and_truncate_like_the_native_manager() {
        assert_eq!(volume_to_code(0.0), 0);
        assert_eq!(volume_to_code(1.0), 127);
        assert_eq!(volume_to_code(0.5), 63);
        assert_eq!(volume_to_code(1.5), 127);
        assert_eq!(volume_to_code(-0.5), 0);
    }

    #[test]
    fn hangup_in_a_three_way_call_cascades_only_at_the_last_pair() {
        let mut net = LandlineNetwork::new(config());
        let a = net.add_phone("A");
        let b = net.add_phone("B");
        let c = net.add_phone("C");

        // A dials: B and C ring. B answers; A auto-joins on the next tick,
        // C is still ringing.
        net.interact(a);
        net.interact(b);
        net.tick(0.1);
        assert_eq!(net.state(a), Some(PhoneState::InCall));
        assert_eq!(net.state(b), Some(PhoneState::InCall));
        assert_eq!(net.state(c), Some(PhoneState::Ringing));

        // C joins the active call as the third party.
        net.interact(c);
        assert_eq!(net.in_call_count(), 3);
        net.report_user(10, a, 0.5);
        net.report_user(11, b, 0.5);
        net.report_user(12, c, 0.5);

        // First hangup: two phones remain in the call, so the disconnect
        // cascade (exactly one in-call phone left) must not fire yet.
        net.interact(a);
        assert_eq!(net.state(a), Some(PhoneState::Disconnected));
        assert_eq!(net.state(b), Some(PhoneState::InCall));
        assert_eq!(net.state(c), Some(PhoneState::InCall));

        // Second hangup leaves one phone: the cascade disconnects it too.
        net.interact(b);
        assert_eq!(net.state(b), Some(PhoneState::Disconnected));
        assert_eq!(net.state(c), Some(PhoneState::Disconnected));
        assert_eq!(net.in_call_count(), 0);

        net.tick(2.0);
        assert_eq!(net.state(a), Some(PhoneState::Idle));
        assert_eq!(net.state(b), Some(PhoneState::Idle));
        assert_eq!(net.state(c), Some(PhoneState::Idle));
    }
}
