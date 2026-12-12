//! Measured task cost. There is no hard-coded cost table: estimates come only from completions.
//!
//! CPU time and wall time are kept separate. Queue wait is recorded for diagnosis but is never
//! charged as the task's own compute cost. A completion that the owner could not time at CPU
//! level is charged its wall time as a conservative upper bound.

use std::collections::HashMap;
use std::time::Duration;

use crate::policy::DEFAULT_COST_ALPHA;
use crate::types::{Completion, Diagnostic, Fraction, TaskKind, Timestamp, micros};

/// Outliers above this multiple of the current estimate are clamped before entering the EMA.
pub const DEFAULT_OUTLIER_MULTIPLIER: u64 = 8;
/// Estimates disappear after this long without a fresh completion.
pub const DEFAULT_COST_TTL: Duration = Duration::from_secs(30);

/// Exponential moving average of CPU, wall and queue-wait time for one task kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CostEstimate {
    pub samples: u64,
    pub cpu_ema_ns: u64,
    pub wall_ema_ns: u64,
    pub wait_ema_ns: u64,
    pub last_cpu_ns: u64,
    pub last_wall_ns: u64,
    /// Owner clock value of the newest sample, in microseconds.
    pub last_observed_micros: u64,
}

impl CostEstimate {
    #[must_use]
    pub const fn is_known(self) -> bool {
        self.samples > 0
    }
}

/// Per-kind cost model fed exclusively by measured completions.
#[derive(Clone, Debug)]
pub struct CostModel {
    alpha: Fraction,
    outlier_multiplier: u64,
    ttl: Duration,
    entries: HashMap<TaskKind, CostEstimate>,
}

impl CostModel {
    #[must_use]
    pub fn new(alpha: Fraction) -> Self {
        Self {
            alpha: if alpha == Fraction::ZERO {
                DEFAULT_COST_ALPHA
            } else {
                alpha
            },
            outlier_multiplier: DEFAULT_OUTLIER_MULTIPLIER,
            ttl: DEFAULT_COST_TTL,
            entries: HashMap::new(),
        }
    }

    pub fn configure(&mut self, alpha: Fraction, outlier_multiplier: u64, ttl: Duration) {
        self.alpha = if alpha == Fraction::ZERO {
            DEFAULT_COST_ALPHA
        } else {
            alpha
        };
        self.outlier_multiplier = outlier_multiplier.max(2);
        self.ttl = ttl.max(Duration::from_micros(1));
    }

    #[must_use]
    pub fn alpha(self) -> Fraction {
        self.alpha
    }

    #[must_use]
    pub fn ttl(self) -> Duration {
        self.ttl
    }

    /// Records one measured completion and reports a clamped outlier, if any.
    ///
    /// A zero measurement is treated as one nanosecond so a fast task cannot freeze the EMA at
    /// zero, while still being effectively free for admission accounting.
    pub fn observe(&mut self, completion: &Completion, now: Timestamp) -> Option<Diagnostic> {
        let wall_ns = to_ns(completion.duration);
        let cpu_ns = match completion.cpu_duration {
            Some(duration) => to_ns(duration),
            // Conservative upper bound: no CPU timer available for this completion.
            None => wall_ns,
        };
        let wait_ns = to_ns(completion.wait);
        let entry = self.entries.entry(completion.kind).or_default();
        let first_sample = entry.samples == 0;
        let accepted_cpu = if first_sample {
            cpu_ns
        } else {
            clamp_outlier(entry.cpu_ema_ns, cpu_ns, self.outlier_multiplier)
        };
        let diagnostic = if accepted_cpu != cpu_ns {
            Some(Diagnostic::CostOutlierClamped {
                id: completion.id,
                kind: completion.kind,
                measured_ns: cpu_ns,
                accepted_ns: accepted_cpu,
            })
        } else {
            None
        };
        entry.samples = entry.samples.saturating_add(1);
        entry.cpu_ema_ns = ema(entry.cpu_ema_ns, accepted_cpu, self.alpha, first_sample);
        entry.wall_ema_ns = ema(entry.wall_ema_ns, wall_ns, self.alpha, first_sample);
        entry.wait_ema_ns = ema(entry.wait_ema_ns, wait_ns, self.alpha, first_sample);
        entry.last_cpu_ns = cpu_ns;
        entry.last_wall_ns = wall_ns;
        entry.last_observed_micros = now.get();
        diagnostic
    }

    /// Drops stale estimates. The owner supplies the clock; the model never reads it itself.
    #[must_use]
    pub fn expire(&mut self, now: Timestamp) -> Vec<Diagnostic> {
        let ttl = micros(self.ttl);
        let mut diagnostics = Vec::new();
        self.entries.retain(|&kind, estimate| {
            let age = now.get().saturating_sub(estimate.last_observed_micros);
            if age <= ttl {
                return true;
            }
            diagnostics.push(Diagnostic::CostExpired {
                kind,
                last_observed_ns: estimate.last_observed_micros.saturating_mul(1_000),
            });
            false
        });
        diagnostics.sort_by_key(|diagnostic| match diagnostic {
            Diagnostic::CostExpired { kind, .. } => kind.get(),
            _ => u16::MAX,
        });
        diagnostics
    }

    #[must_use]
    pub fn estimate(&self, kind: TaskKind) -> Option<CostEstimate> {
        self.entries.get(&kind).copied()
    }

    #[must_use]
    pub fn known_ns(&self, kind: TaskKind) -> Option<u64> {
        self.estimate(kind)
            .filter(|estimate| estimate.is_known())
            .map(|e| e.cpu_ema_ns)
    }

    #[must_use]
    pub fn known_wall_ns(&self, kind: TaskKind) -> Option<u64> {
        self.estimate(kind)
            .filter(|estimate| estimate.is_known())
            .map(|e| e.wall_ema_ns)
    }

    #[must_use]
    pub fn wait_ns(&self, kind: TaskKind) -> Option<u64> {
        self.estimate(kind)
            .filter(|estimate| estimate.is_known())
            .map(|e| e.wait_ema_ns)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (TaskKind, CostEstimate)> + '_ {
        self.entries
            .iter()
            .map(|(&kind, &estimate)| (kind, estimate))
    }
}

fn to_ns(duration: Duration) -> u64 {
    micros(duration).saturating_mul(1_000).max(1)
}

fn clamp_outlier(previous: u64, sample: u64, multiplier: u64) -> u64 {
    let ceiling = previous.saturating_mul(multiplier).max(1);
    sample.min(ceiling)
}

fn ema(previous: u64, sample: u64, alpha: Fraction, first_sample: bool) -> u64 {
    if first_sample {
        return sample;
    }
    let a = alpha.get() as u128;
    let next = (sample as u128 * a + previous as u128 * (1_000_000 - a)) / 1_000_000;
    next.min(u64::MAX as u128).max(1) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{SubsystemId, TaskId};

    fn completion(
        kind: TaskKind,
        wall: Duration,
        cpu: Option<Duration>,
        wait: Duration,
    ) -> Completion {
        Completion {
            id: TaskId::new(1),
            subsystem: SubsystemId::new(1),
            kind,
            duration: wall,
            cpu_duration: cpu,
            wait,
        }
    }

    fn now(micros: u64) -> Timestamp {
        Timestamp::from_micros(micros)
    }

    #[test]
    fn learns_cpu_and_wall_cost_separately() {
        let mut model = CostModel::new(Fraction::from_percent(25));
        assert_eq!(model.known_ns(TaskKind::new(7)), None);
        assert!(
            model
                .observe(
                    &completion(
                        TaskKind::new(7),
                        Duration::from_millis(10),
                        Some(Duration::from_millis(4)),
                        Duration::from_millis(2),
                    ),
                    now(0),
                )
                .is_none()
        );
        assert_eq!(model.known_ns(TaskKind::new(7)), Some(4_000_000));
        assert_eq!(model.known_wall_ns(TaskKind::new(7)), Some(10_000_000));
        model.observe(
            &completion(
                TaskKind::new(7),
                Duration::from_millis(20),
                Some(Duration::from_millis(8)),
                Duration::from_millis(4),
            ),
            now(1_000),
        );
        assert_eq!(model.known_ns(TaskKind::new(7)), Some(5_000_000));
        assert_eq!(model.wait_ns(TaskKind::new(7)), Some(2_500_000));
    }

    #[test]
    fn missing_cpu_timer_uses_wall_as_upper_bound() {
        let mut model = CostModel::new(Fraction::ONE);
        model.observe(
            &completion(
                TaskKind::new(1),
                Duration::from_micros(5),
                None,
                Duration::ZERO,
            ),
            now(0),
        );
        assert_eq!(model.known_ns(TaskKind::new(1)), Some(5_000));
    }

    #[test]
    fn zero_and_huge_samples_are_bounded() {
        let mut model = CostModel::new(Fraction::ONE);
        assert!(
            model
                .observe(
                    &completion(
                        TaskKind::new(1),
                        Duration::ZERO,
                        Some(Duration::ZERO),
                        Duration::ZERO
                    ),
                    now(0),
                )
                .is_none()
        );
        assert_eq!(model.known_ns(TaskKind::new(1)), Some(1));
        let diagnostic = model.observe(
            &completion(
                TaskKind::new(1),
                Duration::from_secs(u64::MAX / 2),
                Some(Duration::from_secs(u64::MAX / 2)),
                Duration::ZERO,
            ),
            now(1_000),
        );
        assert!(matches!(
            diagnostic,
            Some(Diagnostic::CostOutlierClamped { .. })
        ));
        assert_eq!(model.known_ns(TaskKind::new(1)), Some(8));
    }

    #[test]
    fn stale_estimates_expire_on_the_owner_clock() {
        let mut model = CostModel::new(Fraction::ONE);
        model.observe(
            &completion(
                TaskKind::new(3),
                Duration::from_millis(1),
                None,
                Duration::ZERO,
            ),
            now(0),
        );
        assert!(model.expire(now(1_000)).is_empty());
        let expired = model.expire(now(31_000_001));
        assert!(expired.iter().any(
            |d| matches!(d, Diagnostic::CostExpired { kind, .. } if *kind == TaskKind::new(3))
        ));
        assert_eq!(model.known_ns(TaskKind::new(3)), None);
    }
}
