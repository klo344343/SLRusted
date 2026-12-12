use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Completed gameplay ticks in the trailing real-time second.
#[derive(Default)]
pub(crate) struct TickRate {
    ticks: VecDeque<Instant>,
}

impl TickRate {
    pub(crate) fn record(&mut self, now: Instant) {
        self.ticks.push_back(now);
        self.expire(now);
    }

    pub(crate) fn rate(&mut self, now: Instant) -> f64 {
        self.expire(now);
        self.ticks.len() as f64
    }

    fn expire(&mut self, now: Instant) {
        while self
            .ticks
            .front()
            .is_some_and(|tick| now.saturating_duration_since(*tick) >= Duration::from_secs(1))
        {
            self.ticks.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_ticks_are_counted_in_a_sliding_real_second() {
        let start = Instant::now();
        let mut rate = TickRate::default();
        for tick in 0..60 {
            rate.record(start + Duration::from_millis(tick * 1000 / 60));
        }
        assert_eq!(rate.rate(start + Duration::from_millis(999)), 60.0);
        assert_eq!(rate.rate(start + Duration::from_millis(1500)), 29.0);
    }

    #[test]
    fn idle_ticks_use_real_time_without_simulation_scaling() {
        let start = Instant::now();
        let mut rate = TickRate::default();
        rate.record(start);
        assert_eq!(rate.rate(start + Duration::from_millis(999)), 1.0);
        assert_eq!(rate.rate(start + Duration::from_secs(1)), 0.0);
        rate.record(start + Duration::from_secs(1));
        assert_eq!(rate.rate(start + Duration::from_millis(1500)), 1.0);
    }

    #[test]
    fn overload_and_stalls_reduce_the_observed_rate() {
        let start = Instant::now();
        let mut rate = TickRate::default();
        for tick in 0..10 {
            rate.record(start + Duration::from_millis(tick * 100));
        }
        assert_eq!(rate.rate(start + Duration::from_millis(999)), 10.0);
        assert_eq!(rate.rate(start + Duration::from_millis(2500)), 0.0);
        rate.record(start + Duration::from_millis(2500));
        assert_eq!(rate.rate(start + Duration::from_millis(2500)), 1.0);
    }
}
