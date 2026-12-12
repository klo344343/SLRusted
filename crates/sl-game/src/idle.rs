//! Dedicated server idle scheduling, based on native `IdleMode`.

use std::time::{Duration, Instant};

use sl_multirate::{
    ClockDomain, Due, Rate, Scale, Schedule, SimulationTime, SystemId, Timeline, Timestamp,
};

const ACTIVE_GAMEPLAY: SystemId = SystemId::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transition {
    Entered,
    Exited,
}

/// Unity's `Time.time` clock: idle mode slows simulation but leaves wall/network time untouched.
#[derive(Debug)]
pub struct SimulationClock {
    origin: Instant,
    time: SimulationTime,
}

impl SimulationClock {
    pub fn new(now: Instant) -> Self {
        Self {
            origin: now,
            time: SimulationTime::new(Timestamp::ZERO, Scale::ONE),
        }
    }

    /// Advance by scaled Unity time and return the scaled delta for this interval.
    pub fn advance(&mut self, now: Instant, idle: bool) -> f64 {
        let scale = if idle { Scale::IDLE } else { Scale::ONE };
        self.time.set_scale(scale);
        let previous = self.time.now();
        self.time
            .advance(Timestamp::from_duration(
                now.saturating_duration_since(self.origin),
            ))
            .saturating_duration_since(previous)
            .as_secs_f64()
    }

    pub fn now(&self) -> f64 {
        self.time
            .now()
            .saturating_duration_since(Timestamp::ZERO)
            .as_secs_f64()
    }
}

#[derive(Debug)]
pub struct IdleMode {
    enabled: bool,
    idle_time: Duration,
    preauth_time: Duration,
    tickrate: i16,
    active: bool,
    idle_since: Instant,
    preauth_since: Option<Instant>,
    origin: Instant,
    next_idle_tick: Instant,
    normal_rate: Option<Rate>,
    normal_interval: Duration,
    normal_cadence: Timeline,
    due: Vec<Due>,
    simulation_clock: SimulationClock,
}

#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub enabled: bool,
    pub idle_time_ms: u32,
    pub preauth_time_ms: u32,
    pub tickrate: i16,
}

impl IdleMode {
    pub fn new(config: Settings, now: Instant) -> Self {
        let tickrate = match config.tickrate {
            -1 => -1,
            1.. => config.tickrate,
            _ => 1,
        };
        let normal_rate = Rate::new(60).expect("default server rate is supported");
        let mut normal_cadence = Timeline::new(Timestamp::ZERO);
        normal_cadence
            .register(
                ACTIVE_GAMEPLAY,
                Schedule::PhaseLocked {
                    domain: ClockDomain::Wall,
                    rate: normal_rate,
                },
            )
            .expect("the gameplay clock has a unique system ID");
        Self {
            enabled: config.enabled,
            idle_time: Duration::from_millis(u64::from(config.idle_time_ms)),
            preauth_time: Duration::from_millis(u64::from(config.preauth_time_ms)),
            tickrate,
            active: false,
            idle_since: now,
            // `CharacterClassManager.Start` unpauses IdleMode and starts PreauthStopwatch.
            preauth_since: Some(now),
            origin: now,
            next_idle_tick: now,
            normal_rate: Some(normal_rate),
            normal_interval: normal_rate.legacy_period(),
            normal_cadence,
            due: Vec::with_capacity(1),
            simulation_clock: SimulationClock::new(now),
        }
    }

    pub fn active(&self) -> bool {
        self.active
    }

    /// Unity `Time.time` equivalent, advanced under the current idle state.
    pub fn simulation_time(&mut self, now: Instant) -> f64 {
        self.simulation_clock.advance(now, self.active);
        self.simulation_clock.now()
    }

    /// `Application.targetFrameRate = ServerStatic.ServerTickrate` outside idle mode.
    pub fn set_normal_tickrate(&mut self, tickrate: u32) {
        self.normal_rate = Rate::new(tickrate.max(1));
        if let Some(rate) = self.normal_rate {
            self.normal_cadence
                .set_rate(ACTIVE_GAMEPLAY, rate)
                .expect("the active gameplay clock has a rate");
        } else {
            self.normal_interval =
                Duration::from_secs_f64(1.0 / f64::from(tickrate)).max(Duration::from_nanos(1));
        }
    }

    /// `ConfigFile.ReloadGameConfigs`: the idle settings are re-read live. An active idle
    /// mode with the feature now disabled exits at once.
    pub fn set_settings(&mut self, config: Settings) {
        self.enabled = config.enabled;
        self.idle_time = Duration::from_millis(u64::from(config.idle_time_ms));
        self.preauth_time = Duration::from_millis(u64::from(config.preauth_time_ms));
        self.tickrate = match config.tickrate {
            -1 => -1,
            1.. => config.tickrate,
            _ => 1,
        };
    }

    /// `IdleMode.FixedUpdate`: at most one hub, including the dedicated server's host.
    pub fn update(&mut self, now: Instant, hub_count: usize) -> Option<Transition> {
        if !self.enabled
            || self.idle_since.elapsed_at(now) < self.idle_time
            || self
                .preauth_since
                .is_some_and(|start| start.elapsed_at(now) < self.preauth_time)
        {
            return None;
        }
        // The native FixedUpdate resets both stopwatches before checking hub count.
        self.idle_since = now;
        self.preauth_since = None;
        if hub_count <= 1 {
            self.set_active(true, now)
        } else {
            None
        }
    }

    /// `ReferenceHub.OnPlayerAdded` wakes idle mode immediately.
    pub fn player_added(&mut self, now: Instant) -> Option<Transition> {
        self.set_active(false, now)
    }

    /// `ReferenceHub.OnPlayerRemoved` enters immediately when at most one hub remains.
    pub fn player_removed(&mut self, hub_count: usize, now: Instant) -> Option<Transition> {
        if hub_count <= 1 {
            self.set_active(true, now)
        } else {
            None
        }
    }

    /// A preauthentication attempt wakes an idle server and starts its independent cooldown.
    pub fn preauth_attempt(&mut self, now: Instant) -> Option<Transition> {
        if self.active {
            self.preauth_since = Some(now);
            self.set_active(false, now)
        } else {
            None
        }
    }

    /// `CustomLiteNetLib4MirrorTransport.ResetIdleMode`: no peers means idle immediately.
    pub fn peers_empty(&mut self, now: Instant) -> Option<Transition> {
        self.set_active(true, now)
    }

    /// Scene load resets inactivity; only the Facility scene starts the native stopwatch.
    pub fn facility_loaded(&mut self, now: Instant) {
        self.idle_since = now;
    }

    /// Idle mode rate limits gameplay work while the network/authentication loop remains live.
    pub fn gameplay_due(&mut self, now: Instant) -> bool {
        if self.active {
            if self.tickrate == -1 {
                return true;
            }
            if now < self.next_idle_tick {
                return false;
            }
            self.next_idle_tick = now + Duration::from_secs_f64(1.0 / f64::from(self.tickrate));
            return true;
        }
        if self.normal_rate.is_none() {
            // Retain the legacy gate for configurations outside the scheduler's rate range.
            if now < self.next_idle_tick {
                return false;
            }
            let lateness = now.duration_since(self.next_idle_tick);
            let period = self.normal_interval.as_nanos();
            let remaining = period - lateness.as_nanos() % period;
            self.next_idle_tick = now + Duration::from_nanos(remaining as u64);
            return true;
        }
        let wall = Timestamp::from_duration(now.saturating_duration_since(self.origin));
        self.due.clear();
        self.normal_cadence
            .advance_at(
                wall,
                Timestamp::ZERO,
                self.simulation_clock.time.now(),
                &mut self.due,
            )
            .delivered
            != 0
    }

    /// `IdleMode.SetIdleMode`: entering needs idle mode to be enabled.
    pub fn set_active(&mut self, active: bool, now: Instant) -> Option<Transition> {
        if active && !self.enabled {
            return None;
        }
        if self.active == active {
            return None;
        }
        self.simulation_clock.advance(now, self.active);
        self.active = active;
        if active {
            self.next_idle_tick = now;
            Some(Transition::Entered)
        } else {
            self.next_idle_tick = now;
            if let Some(rate) = self.normal_rate {
                let wall = Timestamp::from_duration(now.saturating_duration_since(self.origin));
                self.normal_cadence
                    .set_rate_at(ACTIVE_GAMEPLAY, rate, wall)
                    .expect("the active gameplay clock has a rate");
            }
            Some(Transition::Exited)
        }
    }
}

trait ElapsedAt {
    fn elapsed_at(self, now: Instant) -> Duration;
}

impl ElapsedAt for Instant {
    fn elapsed_at(self, now: Instant) -> Duration {
        now.saturating_duration_since(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Settings {
        Settings {
            enabled: true,
            idle_time_ms: 5000,
            preauth_time_ms: 30000,
            tickrate: 1,
        }
    }

    #[test]
    fn simulation_clock_scales_idle_intervals_and_keeps_cumulative_time() {
        let start = Instant::now();
        let mut clock = SimulationClock::new(start);
        assert_eq!(clock.advance(start + Duration::from_secs(2), false), 2.0);
        assert_eq!(clock.advance(start + Duration::from_secs(12), true), 0.1);
        assert_eq!(clock.advance(start + Duration::from_secs(13), false), 1.0);
        assert!((clock.now() - 3.1).abs() < 1e-9);
    }

    #[test]
    fn normal_frames_follow_server_tickrate_and_waking_does_not_wait_for_idle_tick() {
        let start = Instant::now();
        let mut idle = IdleMode::new(config(), start);
        idle.set_normal_tickrate(20);
        assert!(idle.gameplay_due(start));
        assert!(!idle.gameplay_due(start + Duration::from_millis(49)));
        assert!(idle.gameplay_due(start + Duration::from_millis(50)));
        idle.update(start + Duration::from_secs(30), 1);
        assert!(idle.gameplay_due(start + Duration::from_secs(30)));
        idle.player_added(start + Duration::from_millis(30001));
        assert!(idle.gameplay_due(start + Duration::from_millis(30001)));
        assert!(!idle.gameplay_due(start + Duration::from_millis(30002)));
    }

    #[test]
    fn enters_after_native_idle_timeout_and_rates_gameplay_at_configured_tickrate() {
        let start = Instant::now();
        let mut idle = IdleMode::new(config(), start);
        assert_eq!(idle.update(start + Duration::from_millis(4999), 0), None);
        assert_eq!(
            idle.update(start + Duration::from_secs(30), 0),
            Some(Transition::Entered)
        );
        assert!(idle.gameplay_due(start + Duration::from_secs(30)));
        assert!(!idle.gameplay_due(start + Duration::from_millis(30999)));
        assert!(idle.gameplay_due(start + Duration::from_secs(31)));
    }

    #[test]
    fn preauth_wakes_idle_and_holds_reentry_for_its_own_timeout() {
        let start = Instant::now();
        let mut idle = IdleMode::new(config(), start);
        assert_eq!(
            idle.update(start + Duration::from_secs(30), 0),
            Some(Transition::Entered)
        );
        let attempt = start + Duration::from_secs(31);
        assert_eq!(idle.preauth_attempt(attempt), Some(Transition::Exited));
        assert_eq!(idle.update(attempt + Duration::from_secs(5), 0), None);
        assert_eq!(idle.update(attempt + Duration::from_secs(29), 0), None);
        assert_eq!(
            idle.update(attempt + Duration::from_secs(30), 0),
            Some(Transition::Entered)
        );
    }

    #[test]
    fn idle_transitions_split_simulation_time_at_their_boundaries() {
        let start = Instant::now();
        let mut idle = IdleMode::new(config(), start);
        assert_eq!(idle.simulation_time(start + Duration::from_secs(2)), 2.0);
        assert_eq!(
            idle.update(start + Duration::from_secs(30), 1),
            Some(Transition::Entered)
        );
        let after_idle = idle.simulation_time(start + Duration::from_secs(40));
        assert!((after_idle - 30.1).abs() < 1e-9);
        assert_eq!(
            idle.player_added(start + Duration::from_secs(41)),
            Some(Transition::Exited)
        );
        let awake = idle.simulation_time(start + Duration::from_secs(42));
        assert!((awake - 31.11).abs() < 1e-9);
    }

    #[test]
    fn player_events_wake_and_last_disconnect_enters_immediately() {
        let start = Instant::now();
        let mut idle = IdleMode::new(config(), start);
        idle.update(start + Duration::from_secs(30), 0);
        assert_eq!(
            idle.player_added(start + Duration::from_secs(31)),
            Some(Transition::Exited)
        );
        assert_eq!(
            idle.player_removed(2, start + Duration::from_secs(33)),
            None
        );
        assert_eq!(
            idle.player_removed(1, start + Duration::from_secs(33)),
            Some(Transition::Entered)
        );
        assert_eq!(idle.peers_empty(start + Duration::from_secs(34)), None);
    }

    #[test]
    fn disabled_idle_never_enters() {
        let start = Instant::now();
        let mut settings = config();
        settings.enabled = false;
        let mut idle = IdleMode::new(settings, start);
        assert_eq!(idle.update(start + Duration::from_secs(60), 0), None);
        assert_eq!(idle.peers_empty(start), None);
    }

    #[test]
    fn active_tick_phase_survives_polling_jitter_at_supported_rates() {
        let start = Instant::now();
        for rate in [30, 60, 100, 128, 200, 255] {
            let mut idle = IdleMode::new(config(), start);
            idle.set_normal_tickrate(rate);
            let ticks = (0..10_000)
                .filter(|ms| idle.gameplay_due(start + Duration::from_millis(*ms)))
                .count();
            assert_eq!(ticks, rate as usize * 10);
        }
    }

    #[test]
    fn overdue_tick_preserves_elapsed_time_and_does_not_burst() {
        let start = Instant::now();
        let mut idle = IdleMode::new(config(), start);
        idle.set_normal_tickrate(100);
        assert!(idle.gameplay_due(start));
        let late = start + Duration::from_millis(74);
        assert!(idle.gameplay_due(late));
        assert_eq!(idle.simulation_time(late), 0.074);
        assert!(!idle.gameplay_due(late));
        assert!(idle.gameplay_due(start + Duration::from_millis(80)));
    }

    #[test]
    fn rates_outside_the_timeline_range_keep_the_previous_gate() {
        let start = Instant::now();
        let mut idle = IdleMode::new(config(), start);
        idle.set_normal_tickrate(2 * Rate::MAX_HZ);
        assert!(idle.gameplay_due(start));
        assert!(!idle.gameplay_due(start + Duration::from_micros(499)));
        assert!(idle.gameplay_due(start + Duration::from_micros(500)));
    }
}
