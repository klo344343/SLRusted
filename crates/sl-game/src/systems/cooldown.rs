//! Side-effect-free cooldown state shared by gameplay systems.
//!
//! The clock is supplied by the caller. `Cooldown` never reads wall time and never touches a
//! player, world or network object, so `ready`/`trigger` can be computed away from the owner and
//! applied later in owner order. The readiness test deliberately keeps the original expression
//! `now - last_use >= duration`: rewriting it as `now >= last_use + duration` changes the result
//! at the floating-point boundary and would send an extra position override.

/// A single deadline on the caller's simulation clock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cooldown {
    duration: f64,
    last_use: f64,
}

impl Cooldown {
    /// A fresh cooldown is ready. Callers with an initially running timer use `from_last_use`.
    pub fn new(duration: f64) -> Self {
        debug_assert!(duration.is_finite() && duration >= 0.0);
        Self {
            duration,
            last_use: f64::NEG_INFINITY,
        }
    }

    /// Rebuild a cooldown from a persisted last-use timestamp without changing its bits.
    pub fn from_last_use(duration: f64, last_use: f64) -> Self {
        debug_assert!(duration.is_finite() && duration >= 0.0);
        Self { duration, last_use }
    }

    /// The duration set at construction.
    pub fn duration(&self) -> f64 {
        self.duration
    }

    /// The last moment the cooldown was triggered (negative infinity when never used).
    pub fn last_use(&self) -> f64 {
        self.last_use
    }

    /// An approximate deadline for diagnostics only; never use it for readiness.
    pub fn ready_at(&self) -> f64 {
        self.last_use + self.duration
    }

    /// The original `now - last_use >= duration` test, including its exact float boundary.
    pub fn is_ready(&self, now: f64) -> bool {
        now - self.last_use >= self.duration
    }

    /// Seconds left, clamped at zero. This is diagnostic output, not a readiness decision.
    pub fn remaining(&self, now: f64) -> f64 {
        if self.is_ready(now) {
            return 0.0;
        }
        (self.duration - (now - self.last_use)).max(0.0)
    }

    /// Consume the cooldown at `now`, exactly as the original `_lastOverrideTime = now` assignment.
    pub fn trigger(&mut self, now: f64) {
        self.last_use = now;
    }

    /// Restore the never-used state (role/player/round reset).
    pub fn reset(&mut self) {
        self.last_use = f64::NEG_INFINITY;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verbatim base expression from `8543b9b:session/movement.rs`.
    fn legacy_ready(last_use: f64, now: f64, duration: f64) -> bool {
        now - last_use >= duration
    }

    #[test]
    fn fresh_cooldown_is_ready_on_the_first_finite_tick() {
        let cooldown = Cooldown::new(0.4);
        assert!(cooldown.is_ready(0.0));
        assert!(cooldown.is_ready(-100.0));
        assert_eq!(cooldown.last_use(), f64::NEG_INFINITY);
    }

    #[test]
    fn boundary_matches_the_original_subtraction_not_an_added_deadline() {
        for &(last_use, now) in &[(1.0, 1.4), (2.0, 2.4), (2f64.powi(53), 2f64.powi(53))] {
            assert!(!legacy_ready(last_use, now, 0.4), "test vector changed");
            let cooldown = Cooldown::from_last_use(0.4, last_use);
            assert!(
                !cooldown.is_ready(now),
                "extra override at {last_use} -> {now}"
            );
        }

        let mut cooldown = Cooldown::new(0.4);
        cooldown.trigger(10.0);
        assert!(!cooldown.is_ready(10.39));
        assert!(cooldown.is_ready(10.4));
    }

    #[test]
    fn readiness_matches_base_expression_across_values_and_non_finite_clocks() {
        for &duration in &[0.0, 0.4, f64::EPSILON, 1e9] {
            for &last_use in &[
                f64::NEG_INFINITY,
                -0.0,
                0.0,
                1.0,
                2.0,
                10.0,
                2f64.powi(52),
                2f64.powi(53),
            ] {
                let approximate = last_use + duration;
                let epsilon = f64::EPSILON * (1.0 + approximate.abs());
                for &now in &[
                    last_use,
                    approximate - epsilon,
                    approximate,
                    approximate + epsilon,
                    f64::NEG_INFINITY,
                    f64::INFINITY,
                    f64::NAN,
                ] {
                    assert_eq!(
                        Cooldown::from_last_use(duration, last_use).is_ready(now),
                        legacy_ready(last_use, now, duration),
                        "duration={duration} last={last_use} now={now}"
                    );
                }
            }
        }
    }

    /// Small deterministic generator: no extra dependency, same sequence on every machine.
    fn next(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *state >> 33
    }

    #[test]
    fn generated_sequences_match_the_base_assignment() {
        let mut state = 0x4d5f_37a1_c0de_1234u64;
        let durations = [0.0, 0.4, 1.0, 1e-9, 1e9];
        let starts = [0.0, 1.0, 2.0, 10.0, 2f64.powi(52)];

        for _ in 0..256 {
            let duration = durations[(next(&mut state) as usize) % durations.len()];
            let mut base_last = starts[(next(&mut state) as usize) % starts.len()];
            let mut cooldown = Cooldown::from_last_use(duration, base_last);

            for _ in 0..16 {
                let ulps = (next(&mut state) % 17) as i32 - 8;
                let step = ulps as f64 * f64::EPSILON * (1.0 + base_last.abs());
                let now = base_last + duration + step;
                assert_eq!(
                    cooldown.is_ready(now),
                    legacy_ready(base_last, now, duration),
                    "duration={duration} last={base_last} now={now}"
                );
                if cooldown.is_ready(now) {
                    cooldown.trigger(now);
                    base_last = now;
                }
            }
            assert_eq!(cooldown.last_use().to_bits(), base_last.to_bits());
        }
    }

    #[test]
    fn stored_last_use_survives_large_magnitudes() {
        let last_use = 2f64.powi(52);
        let cooldown = Cooldown::from_last_use(0.4, last_use);
        assert_eq!(cooldown.last_use().to_bits(), last_use.to_bits());
        // An added deadline rounds into `last_use`; readiness must still be false there.
        assert!(!cooldown.is_ready(cooldown.ready_at()));
    }

    #[test]
    fn retrigger_and_reset_follow_the_original_assignment() {
        let mut cooldown = Cooldown::new(0.4);
        cooldown.trigger(1.0);
        cooldown.trigger(1.2);
        assert_eq!(cooldown.last_use(), 1.2);
        assert!(!cooldown.is_ready(1.5));
        assert!(cooldown.is_ready(1.6));
        cooldown.trigger(f64::INFINITY);
        assert!(!cooldown.is_ready(1_000_000.0));
        cooldown.reset();
        assert!(cooldown.is_ready(-100.0));
    }

    #[test]
    fn zero_duration_never_blocks() {
        let mut cooldown = Cooldown::new(0.0);
        assert!(cooldown.is_ready(0.0));
        cooldown.trigger(5.0);
        assert!(cooldown.is_ready(5.0));
        assert!(!cooldown.is_ready(f64::NAN));
    }
}
