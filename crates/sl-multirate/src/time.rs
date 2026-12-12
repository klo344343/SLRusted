//! Monotonic wall, network and simulation time sources.
//!
//! The game server has four different notions of time: wall/transport time, the unscaled
//! transport send clock, Unity-like simulation time (`IdleMode` scales it by 0.01) and wall-clock
//! UTC for logs. This module deals with the monotonic scales; UTC stays outside the scheduler.

use std::ops::Add;
use std::time::{Duration, Instant};

/// Nanoseconds since an arbitrary origin on a monotonic timeline.
///
/// `Timestamp` is deliberately opaque: mixing arbitrary `Instant` values from different
/// transports would silently break ordering. Convert through [`TimeSource`] or [`VirtualTime`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(u128);

impl Timestamp {
    pub const ZERO: Self = Self(0);

    pub const fn from_nanos(nanos: u128) -> Self {
        Self(nanos)
    }

    pub fn from_duration(duration: Duration) -> Self {
        Self(duration.as_nanos())
    }

    pub const fn as_nanos(self) -> u128 {
        self.0
    }

    /// Saturating span for metrics and diagnostics; never panics on absurd jumps.
    pub fn saturating_duration_since(self, earlier: Self) -> Duration {
        Duration::from_nanos(self.0.saturating_sub(earlier.0).min(u64::MAX as u128) as u64)
    }

    pub const fn saturating_add(self, other: Self) -> Self {
        Self(self.0.saturating_add(other.0))
    }

    pub const fn saturating_sub(self, other: Self) -> Self {
        Self(self.0.saturating_sub(other.0))
    }
}

impl Add<Duration> for Timestamp {
    type Output = Self;

    fn add(self, rhs: Duration) -> Self {
        Self(self.0.saturating_add(rhs.as_nanos()))
    }
}

/// A source of monotonic timestamps. Implementations must never move backwards.
pub trait TimeSource {
    fn now(&self) -> Timestamp;
}

/// Wall time from a stable `Instant` origin (transport, deadlines, commands).
#[derive(Clone, Copy, Debug)]
pub struct WallTime {
    origin: Instant,
}

impl WallTime {
    pub fn new() -> Self {
        Self::starting_at(Instant::now())
    }

    pub const fn starting_at(origin: Instant) -> Self {
        Self { origin }
    }
}

impl Default for WallTime {
    fn default() -> Self {
        Self::new()
    }
}

impl TimeSource for WallTime {
    fn now(&self) -> Timestamp {
        Timestamp::from_duration(self.origin.elapsed())
    }
}

/// Deterministic clock for tests. Backward moves are ignored, as on a real monotonic clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualTime {
    now: Timestamp,
}

impl VirtualTime {
    pub const fn new(now: Timestamp) -> Self {
        Self { now }
    }

    pub const fn now(&self) -> Timestamp {
        self.now
    }

    /// Move forward. Returns `false` (and does nothing) for a backward jump.
    pub fn set(&mut self, now: Timestamp) -> bool {
        if now < self.now {
            return false;
        }
        self.now = now;
        true
    }

    pub fn advance(&mut self, delta: Duration) {
        self.now = self.now.saturating_add(Timestamp::from_duration(delta));
    }
}

impl TimeSource for VirtualTime {
    fn now(&self) -> Timestamp {
        self.now
    }
}

/// Wraps a source and clamps any regression, so a bad clock cannot move the scheduler back.
#[derive(Clone, Debug)]
pub struct Monotonic<T: TimeSource> {
    source: T,
    last: Timestamp,
}

impl<T: TimeSource> Monotonic<T> {
    pub fn new(source: T) -> Self {
        Self {
            source,
            last: Timestamp::ZERO,
        }
    }

    pub fn now(&mut self) -> Timestamp {
        let now = self.source.now();
        if now > self.last {
            self.last = now;
        }
        self.last
    }

    pub fn into_inner(self) -> T {
        self.source
    }
}

/// Positive rational speed of simulation time relative to wall time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scale {
    numerator: u32,
    denominator: u32,
}

impl Scale {
    pub const ONE: Self = Self {
        numerator: 1,
        denominator: 1,
    };

    /// `IdleMode` scales Unity time by exactly 0.01 while idle.
    pub const IDLE: Self = Self {
        numerator: 1,
        denominator: 100,
    };

    pub const fn new(numerator: u32, denominator: u32) -> Option<Self> {
        if numerator == 0 || denominator == 0 {
            return None;
        }
        Some(Self {
            numerator,
            denominator,
        })
    }

    /// Integer-only conversion: `(nanos * numerator) / denominator` without intermediate
    /// overflow for realistic wall spans.
    pub fn scaled_nanos(self, nanos: u128) -> u128 {
        let whole = nanos / u128::from(self.denominator);
        let remainder = nanos % u128::from(self.denominator);
        whole
            .saturating_mul(u128::from(self.numerator))
            .saturating_add(
                remainder.saturating_mul(u128::from(self.numerator)) / u128::from(self.denominator),
            )
    }
}

/// Simulation time (`UnityEngine.Time.time` equivalent), advanced by scaled wall deltas.
///
/// A new scale is applied on the next `advance`, i.e. at an update boundary, never in the
/// middle of a delta. This mirrors `IdleMode::set_active` advancing the old scale first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimulationTime {
    last_wall: Timestamp,
    elapsed: Timestamp,
    scale: Scale,
    segment_start: Timestamp,
    segment_elapsed: Timestamp,
    /// New scale and the wall timestamp at which it takes effect.
    pending_scale: Option<(Scale, Timestamp)>,
}

impl SimulationTime {
    pub fn new(wall: Timestamp, scale: Scale) -> Self {
        Self {
            last_wall: wall,
            elapsed: Timestamp::ZERO,
            scale,
            segment_start: wall,
            segment_elapsed: Timestamp::ZERO,
            pending_scale: None,
        }
    }

    pub fn now(&self) -> Timestamp {
        self.elapsed
    }

    /// Adopts a simulation timestamp owned by the caller. The server's `IdleMode` remains the
    /// owner of Unity-like time; the scheduler only observes it. Regressions are ignored.
    pub fn observe(&mut self, wall_now: Timestamp, simulated: Timestamp) -> Timestamp {
        if wall_now > self.last_wall {
            self.last_wall = wall_now;
        }
        if simulated > self.elapsed {
            self.elapsed = simulated;
        }
        self.segment_start = self.last_wall;
        self.segment_elapsed = self.elapsed;
        self.elapsed
    }

    pub fn scale(&self) -> Scale {
        self.scale
    }

    /// Applies the scale at the current wall boundary. Call this immediately after `advance`;
    /// use `set_scale_at` when the change happens in the middle of a wall interval.
    pub fn set_scale(&mut self, scale: Scale) {
        self.pending_scale = (scale != self.scale).then_some((scale, self.last_wall));
    }

    /// Queues a scale change at an explicit wall timestamp. The delta is split, so the old scale
    /// is honoured up to `wall_when` and the new scale only affects the remainder.
    pub fn set_scale_at(&mut self, scale: Scale, wall_when: Timestamp) {
        self.pending_scale = Some((scale, wall_when));
    }

    pub fn advance(&mut self, wall_now: Timestamp) -> Timestamp {
        if wall_now <= self.last_wall {
            return self.elapsed;
        }
        if let Some((scale, change_at)) = self.pending_scale
            && change_at <= wall_now
        {
            let boundary = change_at.max(self.last_wall);
            self.segment_elapsed = self.at(boundary);
            self.segment_start = boundary;
            self.scale = scale;
            self.pending_scale = None;
        }
        self.elapsed = self.at(wall_now);
        self.last_wall = wall_now;
        self.elapsed
    }

    fn at(&self, wall: Timestamp) -> Timestamp {
        let delta = wall
            .as_nanos()
            .saturating_sub(self.segment_start.as_nanos());
        self.segment_elapsed
            .saturating_add(Timestamp::from_nanos(self.scale.scaled_nanos(delta)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_time_rejects_backwards_moves() {
        let mut clock = VirtualTime::new(Timestamp::from_nanos(100));
        assert!(!clock.set(Timestamp::from_nanos(99)));
        assert_eq!(clock.now(), Timestamp::from_nanos(100));
        clock.advance(Duration::from_millis(5));
        assert_eq!(clock.now(), Timestamp::from_nanos(5_000_100));
    }

    #[test]
    fn monotonic_wrapper_clamps_a_regressing_source() {
        use std::cell::Cell;

        struct Shared<'a>(&'a Cell<Timestamp>);
        impl TimeSource for Shared<'_> {
            fn now(&self) -> Timestamp {
                self.0.get()
            }
        }

        let source = Cell::new(Timestamp::from_nanos(2_000));
        let mut clock = Monotonic::new(Shared(&source));
        assert_eq!(clock.now(), Timestamp::from_nanos(2_000));
        source.set(Timestamp::from_nanos(1));
        assert_eq!(clock.now(), Timestamp::from_nanos(2_000));
        source.set(Timestamp::from_nanos(3_000));
        assert_eq!(clock.now(), Timestamp::from_nanos(3_000));
    }

    #[test]
    fn simulation_scale_changes_at_update_boundaries() {
        let mut sim = SimulationTime::new(Timestamp::ZERO, Scale::ONE);
        assert_eq!(
            sim.advance(Timestamp::from_duration(Duration::from_secs(10))),
            Timestamp::from_duration(Duration::from_secs(10))
        );
        sim.set_scale(Scale::IDLE);
        assert_eq!(
            sim.advance(Timestamp::from_duration(Duration::from_secs(20))),
            Timestamp::from_duration(Duration::from_millis(10_100))
        );
        sim.set_scale(Scale::ONE);
        assert_eq!(
            sim.advance(Timestamp::from_duration(Duration::from_secs(21))),
            Timestamp::from_duration(Duration::from_millis(11_100))
        );
        assert_eq!(
            sim.advance(Timestamp::from_duration(Duration::from_secs(20))),
            Timestamp::from_duration(Duration::from_millis(11_100))
        );
    }

    #[test]
    fn scale_changes_inside_a_delta_do_not_rewrite_the_past() {
        let mut sim = SimulationTime::new(Timestamp::ZERO, Scale::ONE);
        assert_eq!(
            sim.advance(Timestamp::from_duration(Duration::from_millis(5))),
            Timestamp::from_duration(Duration::from_millis(5))
        );
        sim.set_scale_at(
            Scale::IDLE,
            Timestamp::from_duration(Duration::from_millis(8)),
        );
        assert_eq!(
            sim.advance(Timestamp::from_duration(Duration::from_millis(10))),
            Timestamp::from_duration(Duration::from_micros(8_020))
        );
    }

    #[test]
    fn invalid_scales_are_rejected() {
        assert!(Scale::new(0, 1).is_none());
        assert!(Scale::new(1, 0).is_none());
        assert_eq!(Scale::new(3, 7).unwrap().scaled_nanos(7), 3);
    }

    #[test]
    fn future_scale_changes_keep_their_boundary_and_polling_keeps_fractional_time() {
        let mut simulation = SimulationTime::new(Timestamp::ZERO, Scale::ONE);
        simulation.set_scale_at(Scale::IDLE, Timestamp::from_nanos(10));
        assert_eq!(simulation.advance(Timestamp::from_nanos(5)).as_nanos(), 5);
        for wall in 6..110 {
            simulation.advance(Timestamp::from_nanos(wall));
        }
        assert_eq!(simulation.now().as_nanos(), 10);
        assert_eq!(
            simulation.advance(Timestamp::from_nanos(110)).as_nanos(),
            11
        );
    }
}
