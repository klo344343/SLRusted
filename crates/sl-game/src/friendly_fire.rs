//! `FriendlyFireHandler`, `FriendlyFireDetector` and `FriendlyFireConfig`: the teamkill
//! detector that watches every damage event and kills, kicks or bans the offender.
//!
//! Four detectors count separately and all of them run on every event, in the game's order
//! (`Respawn`, `Window`, `Life`, `Round`). The first one whose threshold is reached acts and
//! marks itself triggered; the rest keep counting. `Window` and `Respawn` also reset their
//! counters when their configured window has passed, while `Round` and `Life` never reset in
//! 14.2.9 (nothing calls `Reset` outside the window check).
//!
//! The actions themselves (kill, kick, ban, admin chat, broadcast, server log) need the Remote
//! Admin side (bans, auth, roles), so they are queued as [`Trigger`]s for the main loop to run
//! through [`crate::admin::detector`].

use std::collections::HashMap;

use sl_net::ConnectionId;

use crate::damage::Attacker;

/// `FriendlyFireAction`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Noop,
    Kill,
    Kick,
    Ban,
}

impl Action {
    /// `FriendlyFireConfig.ParseAction`.
    pub fn parse(action: &str) -> Self {
        match action.to_lowercase().as_str() {
            "kill" => Self::Kill,
            "kick" => Self::Kick,
            "ban" => Self::Ban,
            _ => Self::Noop,
        }
    }
}

/// The detectors that count damage and kills; `ExplosionAfterDisconnecting` only acts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detector {
    Round = 0,
    Life = 1,
    Window = 2,
    Spawn = 3,
}

impl Detector {
    /// `Round.FriendlyFireDetector`, `Life...`, `Window...`, `Respawn...` in the handler.
    pub const ALL: [Self; 4] = [Self::Round, Self::Life, Self::Window, Self::Spawn];

    /// The name the original passes to `TakeAction`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Round => "Round",
            Self::Life => "Life",
            Self::Window => "Window",
            Self::Spawn => "Respawn",
        }
    }

    /// The index into a player's counters.
    pub fn index(self) -> usize {
        self as usize
    }
}

/// The name of the explosion after a disconnection detector (`TakeAction`'s `detector`).
pub const EXPLOSION_AFTER_DISCONNECTING: &str = "Explosion After Disconnection";

/// One detector's settings (`RoundFriendlyFireDetector` and friends over `FriendlyFireConfig`).
#[derive(Clone, Debug, PartialEq)]
pub struct Detection {
    pub enabled: bool,
    pub action: Action,
    pub kills: u32,
    /// `RoundDamageThreshold` and the like, already a float in the detectors.
    pub damage: f32,
    pub ban_time: i64,
    pub ban_reason: String,
    pub kill_reason: String,
    /// `FriendlyFireConfig.*AdminMessage`; `None` when the admin-chat toggle is off.
    pub admin_message: Option<String>,
    /// `FriendlyFireConfig.*BroadcastMessage`; `None` when the toggle is off.
    pub broadcast: Option<String>,
    /// `FriendlyFireConfig.*Webhook`; the report itself is not ported.
    pub webhook: bool,
}

/// `FriendlyFireConfig` after parsing.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// Round, Life, Window and Respawn, in [`Detector::ALL`] order.
    pub detectors: [Detection; 4],
    /// `ExplosionAfterDisconnecting*`.
    pub explosion: Detection,
    /// `FriendlyFireConfig.Window`, seconds.
    pub window: f64,
    /// `FriendlyFireConfig.RespawnWindow`, seconds.
    pub spawn_window: f64,
    /// `FriendlyFireConfig.BroadcastTime`.
    pub broadcast_time: u16,
    /// `FriendlyFireConfig.AdminChatTime`.
    pub admin_chat_time: u16,
    /// `FriendlyFireConfig.IgnoreClassDTeamkills`.
    pub ignore_class_d: bool,
    /// `FriendlyFireConfig.PauseDetector`.
    pub paused: bool,
}

impl Default for Config {
    /// The compiled defaults of `FriendlyFireConfig` with every detector enabled.
    fn default() -> Self {
        let detector = |action: Action, kills, damage, ban_time| Detection {
            enabled: true,
            action,
            kills,
            damage,
            ban_time,
            ban_reason: "You have been automatically banned for teamkilling.".into(),
            kill_reason: "You have been automatically killed for teamkilling.".into(),
            admin_message: None,
            broadcast: None,
            webhook: true,
        };
        Self {
            detectors: [
                detector(Action::Ban, 6, 500.0, 86400),
                detector(Action::Ban, 4, 300.0, 86400),
                detector(Action::Ban, 3, 250.0, 57600),
                detector(Action::Ban, 2, 180.0, 172800),
            ],
            explosion: detector(Action::Ban, 0, 0.0, 172800),
            window: 180.0,
            spawn_window: 120.0,
            broadcast_time: 5,
            admin_chat_time: 6,
            ignore_class_d: false,
            paused: false,
        }
    }
}

/// One detector's counters for one player (`FriendlyFireDetector`).
#[derive(Clone, Copy, Debug, Default)]
struct Counter {
    kills: u32,
    damage: f32,
    triggered: bool,
    /// `WindowFriendlyFireDetector._lastReset` / `RespawnFriendlyFireDetector._lastReset`.
    last_reset: f64,
}

/// What the main loop must do about one triggered detector.
#[derive(Clone, Debug, PartialEq)]
pub struct Trigger {
    /// `None`: the attacker has disconnected (the explosion after a disconnection detector).
    pub conn: Option<ConnectionId>,
    /// The detector name written to the log.
    pub detector: &'static str,
    /// `Footprint.Nickname` at the time of the event.
    pub nickname: String,
    /// `Footprint.Role` at the time of the event (`RoleTypeId` value).
    pub role: i8,
    /// `Footprint.LogUserID` (`auth.user_id`) when it was known.
    pub user_id: Option<String>,
    /// `Footprint.IpAddress` when it was known.
    pub ip: Option<String>,
    pub action: Action,
    pub ban_time: i64,
    pub ban_reason: String,
    pub kill_reason: String,
    pub admin_message: Option<String>,
    pub broadcast: Option<String>,
    pub webhook: bool,
}

impl Trigger {
    #[allow(clippy::too_many_arguments)]
    fn from_detection(
        conn: Option<ConnectionId>,
        detector: &'static str,
        attacker: &Attacker,
        detection: &Detection,
        identity: Option<(Option<String>, String)>,
    ) -> Self {
        let (user_id, ip) = match identity {
            Some((user_id, ip)) => (user_id, Some(ip)),
            None => (None, None),
        };
        Self {
            conn,
            detector,
            nickname: attacker.nickname.clone(),
            role: attacker.role,
            user_id,
            ip,
            action: detection.action,
            ban_time: detection.ban_time,
            ban_reason: detection.ban_reason.clone(),
            kill_reason: detection.kill_reason.clone(),
            admin_message: detection.admin_message.clone(),
            broadcast: detection.broadcast.clone(),
            webhook: detection.webhook,
        }
    }
}

/// The `FriendlyFireDetectorCommand` stats block of one player.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub round_kills: u32,
    pub round_damage: f32,
    pub life_kills: u32,
    pub life_damage: f32,
    pub window_kills: u32,
    pub window_damage: f32,
    pub spawn_kills: u32,
    pub spawn_damage: f32,
}

/// `FriendlyFireHandler` for every player plus the shared configuration.
#[derive(Clone, Debug)]
pub struct FriendlyFire {
    config: Config,
    counters: HashMap<ConnectionId, [Counter; 4]>,
}

impl Default for FriendlyFire {
    fn default() -> Self {
        Self::new(Config::default())
    }
}

impl FriendlyFire {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            counters: HashMap::new(),
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// `ConfigFile.ReloadGameConfigs` keeps the counters and `PauseDetector` untouched.
    pub fn set_config(&mut self, mut config: Config) {
        config.paused = self.config.paused;
        self.config = config;
    }

    pub fn paused(&self) -> bool {
        self.config.paused
    }

    /// `FriendlyFireConfig.PauseDetector`.
    pub fn set_paused(&mut self, paused: bool) {
        self.config.paused = paused;
    }

    /// `ReferenceHub.OnPlayerRemoved`.
    pub fn forget(&mut self, conn: ConnectionId) {
        self.counters.remove(&conn);
    }

    /// `FriendlyFireDetectorCommand`'s `Kills - Damage dealt` block.
    pub fn stats(&self, conn: ConnectionId) -> Stats {
        let Some([round, life, window, spawn]) = self.counters.get(&conn) else {
            return Stats::default();
        };
        Stats {
            round_kills: round.kills,
            round_damage: round.damage,
            life_kills: life.kills,
            life_damage: life.damage,
            window_kills: window.kills,
            window_damage: window.damage,
            spawn_kills: spawn.kills,
            spawn_damage: spawn.damage,
        }
    }
}

/// What one event adds to the counters.
#[derive(Clone, Copy)]
enum Delta {
    Damage(f32),
    Kill,
}

impl FriendlyFire {
    /// `FriendlyFireHandler` construction: the window timers start with the player.
    pub fn on_player_added(&mut self, conn: ConnectionId, now: f64) {
        let mut counters = [Counter::default(); 4];
        for c in &mut counters {
            c.last_reset = now;
        }
        self.counters.insert(conn, counters);
    }

    /// `FriendlyFireHandler.OnAnyDamaged`: a friendly hit for `damage`.
    pub fn register_damage(
        &mut self,
        conn: ConnectionId,
        attacker: &Attacker,
        damage: f32,
        identity: Option<(Option<String>, String)>,
        now: f64,
    ) -> Option<Trigger> {
        self.register(conn, attacker, Delta::Damage(damage), identity, now)
    }

    /// `FriendlyFireHandler.OnAnyDied`: a friendly kill.
    pub fn register_kill(
        &mut self,
        conn: ConnectionId,
        attacker: &Attacker,
        identity: Option<(Option<String>, String)>,
        now: f64,
    ) -> Option<Trigger> {
        self.register(conn, attacker, Delta::Kill, identity, now)
    }

    /// `ExplosionAfterDisconnecting`: acts on every friendly kill whose attacker has left.
    pub fn explosion_after_disconnecting(
        &self,
        attacker: &Attacker,
        identity: Option<(Option<String>, String)>,
    ) -> Option<Trigger> {
        self.config.explosion.enabled.then(|| {
            Trigger::from_detection(
                None,
                EXPLOSION_AFTER_DISCONNECTING,
                attacker,
                &self.config.explosion,
                identity,
            )
        })
    }

    /// The `!Respawn && !Window && !Life && Round` chain of `FriendlyFireHandler`.
    fn register(
        &mut self,
        conn: ConnectionId,
        attacker: &Attacker,
        delta: Delta,
        identity: Option<(Option<String>, String)>,
        now: f64,
    ) -> Option<Trigger> {
        let counters = self.counters.entry(conn).or_insert_with(|| {
            let mut counters = [Counter::default(); 4];
            for c in &mut counters {
                c.last_reset = now;
            }
            counters
        });
        for detector in [
            Detector::Spawn,
            Detector::Window,
            Detector::Life,
            Detector::Round,
        ] {
            let index = detector.index();
            let detection = self.config.detectors[index].clone();
            let window = match detector {
                Detector::Window => Some(self.config.window),
                Detector::Spawn => Some(self.config.spawn_window),
                _ => None,
            };
            let counter = &mut counters[index];
            if !detection.enabled || counter.triggered {
                continue;
            }
            match detector {
                // `WindowFriendlyFireDetector`: an elapsed window resets the counters first.
                Detector::Window => {
                    if now > counter.last_reset + window.unwrap_or_default() {
                        *counter = Counter {
                            last_reset: now,
                            ..Counter::default()
                        };
                    }
                }
                // `RespawnFriendlyFireDetector`: after its window it simply stops counting.
                Detector::Spawn if now > counter.last_reset + window.unwrap_or_default() => {
                    continue;
                }
                _ => {}
            }
            let reached = match delta {
                Delta::Damage(damage) => {
                    counter.damage += damage;
                    detection.damage != 0.0 && counter.damage >= detection.damage
                }
                Delta::Kill => {
                    counter.kills += 1;
                    detection.kills != 0 && counter.kills >= detection.kills
                }
            };
            if reached {
                counter.triggered = true;
                return Some(Trigger::from_detection(
                    Some(conn),
                    detector.name(),
                    attacker,
                    &detection,
                    identity,
                ));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detection(action: Action, kills: u32, damage: f32) -> Detection {
        Detection {
            enabled: true,
            action,
            kills,
            damage,
            ban_time: 60,
            ban_reason: "ban".into(),
            kill_reason: "kill".into(),
            admin_message: None,
            broadcast: None,
            webhook: false,
        }
    }

    fn disabled() -> Detection {
        Detection {
            enabled: false,
            ..detection(Action::Noop, 0, 0.0)
        }
    }

    fn config(
        spawn: Detection,
        window: Detection,
        life: Detection,
        round: Detection,
        window_secs: f64,
        spawn_secs: f64,
    ) -> Config {
        Config {
            detectors: [round, life, window, spawn],
            window: window_secs,
            spawn_window: spawn_secs,
            ..Config::default()
        }
    }

    fn attacker() -> Attacker {
        Attacker {
            net_id: 99,
            player_id: 4,
            nickname: "TKer".into(),
            role: 4,
            unit_name_id: 0,
        }
    }

    #[test]
    fn window_detector_resets_after_its_window() {
        let mut ff = FriendlyFire::new(config(
            disabled(),
            detection(Action::Kill, 0, 150.0),
            disabled(),
            disabled(),
            10.0,
            120.0,
        ));
        ff.on_player_added(1, 0.0);
        // 100 damage at t=5, then the window (t=5..15) is still open at t=11? No: the window
        // runs from the last reset (0), so t=11 resets it and the hit is not counted.
        assert!(
            ff.register_damage(1, &attacker(), 100.0, None, 5.0)
                .is_none()
        );
        assert!(
            ff.register_damage(1, &attacker(), 100.0, None, 11.0)
                .is_none()
        );
        let stats = ff.stats(1);
        assert_eq!(
            stats.window_damage, 100.0,
            "the window reset dropped the first hit"
        );
        // The next hit lands inside the new window and reaches the threshold.
        let trigger = ff
            .register_damage(1, &attacker(), 60.0, None, 12.0)
            .unwrap();
        assert_eq!(trigger.detector, Detector::Window.name());
        assert_eq!(trigger.action, Action::Kill);
        assert_eq!(trigger.nickname, "TKer");
    }

    #[test]
    fn respawn_detector_stops_counting_after_its_window() {
        let mut ff = FriendlyFire::new(config(
            detection(Action::Ban, 0, 100.0),
            disabled(),
            disabled(),
            disabled(),
            180.0,
            5.0,
        ));
        ff.on_player_added(1, 0.0);
        // t=6 is past the 5 second spawn window: the hit is ignored, not counted.
        assert!(
            ff.register_damage(1, &attacker(), 100.0, None, 6.0)
                .is_none()
        );
        assert_eq!(ff.stats(1).spawn_damage, 0.0);
        assert!(
            ff.register_damage(1, &attacker(), 100.0, None, 7.0)
                .is_none()
        );
    }

    #[test]
    fn round_and_life_never_reset() {
        let mut ff = FriendlyFire::new(config(
            disabled(),
            detection(Action::Kill, 0, 1000.0),
            detection(Action::Kill, 0, 150.0),
            disabled(),
            1.0,
            120.0,
        ));
        ff.on_player_added(1, 0.0);
        assert!(
            ff.register_damage(1, &attacker(), 100.0, None, 100.0)
                .is_none()
        );
        // The window detector reset long ago, but the life detector kept the earlier hit.
        let trigger = ff
            .register_damage(1, &attacker(), 60.0, None, 10_000.0)
            .unwrap();
        assert_eq!(trigger.detector, Detector::Life.name());
    }

    #[test]
    fn spawn_comes_first_then_the_latch_holds() {
        let mut ff = FriendlyFire::new(config(
            detection(Action::Kick, 0, 100.0),
            detection(Action::Ban, 0, 100.0),
            detection(Action::Kill, 0, 100.0),
            detection(Action::Noop, 0, 100.0),
            180.0,
            120.0,
        ));
        ff.on_player_added(1, 0.0);
        // Respawn wins although all four detectors reach their threshold.
        let first = ff
            .register_damage(1, &attacker(), 100.0, None, 1.0)
            .unwrap();
        assert_eq!(first.detector, Detector::Spawn.name());
        assert_eq!(first.action, Action::Kick);
        // Spawn is latched; the next hit triggers the Window detector.
        let second = ff
            .register_damage(1, &attacker(), 100.0, None, 2.0)
            .unwrap();
        assert_eq!(second.detector, Detector::Window.name());
        assert_eq!(second.action, Action::Ban);
    }

    #[test]
    fn kills_and_damage_count_separately() {
        let mut ff = FriendlyFire::new(config(
            disabled(),
            disabled(),
            disabled(),
            detection(Action::Ban, 2, 0.0),
            180.0,
            120.0,
        ));
        ff.on_player_added(1, 0.0);
        assert!(ff.register_kill(1, &attacker(), None, 1.0).is_none());
        assert_eq!(ff.stats(1).round_kills, 1);
        let trigger = ff.register_kill(1, &attacker(), None, 2.0).unwrap();
        assert_eq!(trigger.detector, Detector::Round.name());
        assert_eq!(trigger.ban_time, 60);
        assert_eq!(trigger.ban_reason, "ban");
    }

    #[test]
    fn explosion_after_disconnecting_has_no_connection() {
        let cfg = Config {
            explosion: detection(Action::Ban, 0, 0.0),
            ..Config::default()
        };
        let ff = FriendlyFire::new(cfg);
        let trigger = ff
            .explosion_after_disconnecting(
                &attacker(),
                Some((Some("7656".into()), "1.2.3.4".into())),
            )
            .unwrap();
        assert_eq!(trigger.conn, None);
        assert_eq!(trigger.detector, EXPLOSION_AFTER_DISCONNECTING);
        assert_eq!(trigger.user_id.as_deref(), Some("7656"));
        assert_eq!(trigger.ip.as_deref(), Some("1.2.3.4"));
        assert_eq!(trigger.role, 4);
    }

    #[test]
    fn a_disabled_detector_never_triggers() {
        let mut ff = FriendlyFire::new(config(
            detection(Action::Noop, 0, 0.0),
            disabled(),
            disabled(),
            disabled(),
            180.0,
            120.0,
        ));
        ff.on_player_added(1, 0.0);
        // A zero threshold means "never" in every detector.
        assert!(ff.register_damage(1, &attacker(), 1e9, None, 1.0).is_none());
    }

    #[test]
    fn a_config_reload_keeps_the_pause_state() {
        let mut ff = FriendlyFire::default();
        ff.set_paused(true);
        ff.set_config(Config::default());
        assert!(ff.paused());
    }
}
