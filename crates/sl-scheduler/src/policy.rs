//! Policy controller: mode, health, budget fraction and worker quota.
//!
//! The controller changes at most one actuator per decision window and never starts a task
//! itself. Its output is advisory; the owner applies it only at a safe execution boundary.

use std::time::Duration;

use crate::capacity::{CpuCapacity, EffectiveCapacity, ExternalCpuBudget};
use crate::cost::{DEFAULT_COST_TTL, DEFAULT_OUTLIER_MULTIPLIER};
use crate::types::{
    BudgetChangeReason, ConfigError, Diagnostic, Fraction, SubsystemId, Timestamp, micros,
};

// Policy constants are tunables of the control loop, not gameplay values. None of them change
// physics, protocol timing or which mandatory systems run.
/// Weight of the newest completion in the cost EMA (25%).
pub const DEFAULT_COST_ALPHA: Fraction = Fraction::from_permille(250);
/// Weight of the newest pressure observation in the pressure EMA (25%).
pub const DEFAULT_PRESSURE_ALPHA: Fraction = Fraction::from_permille(250);
pub const DEFAULT_DECISION_INTERVAL: Duration = Duration::from_millis(50);
pub const DEFAULT_COOLDOWN: Duration = Duration::from_millis(200);
pub const DEFAULT_HEADROOM: Fraction = Fraction::from_permille(150);
pub const DEFAULT_ENTER_PRESSURE: Fraction = Fraction::from_permille(700);
pub const DEFAULT_EMERGENCY_PRESSURE: Fraction = Fraction::from_permille(900);
pub const DEFAULT_EXIT_PRESSURE: Fraction = Fraction::from_permille(350);
pub const DEFAULT_MAX_CHANGE: Fraction = Fraction::from_permille(125);
pub const DEFAULT_MAX_SHARE: Fraction = Fraction::from_permille(400);
pub const DEFAULT_MAX_QUEUE_DEPTH: usize = 4096;
pub const DEFAULT_MAX_UNKNOWN_PROBES: usize = 4;
pub const DEFAULT_IDLE_WINDOWS: u8 = 4;
pub const DEFAULT_RECOVERY_WINDOWS: u8 = 3;
/// A pressure spike must be visible in two consecutive windows before it degrades the policy.
pub const DEFAULT_PRESSURE_CONFIRM_WINDOWS: u8 = 2;

/// Share of the window budget reserved for each priority class. Sums to `1.0`.
pub const PRIORITY_RESERVE: [Fraction; 4] = [
    Fraction::from_permille(400),
    Fraction::from_permille(300),
    Fraction::from_permille(200),
    Fraction::from_permille(100),
];

/// Overload state. Degradation needs two confirming windows; recovery needs stable windows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Health {
    #[default]
    Normal,
    Degraded,
    Emergency,
}

impl Health {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Degraded => "Degraded",
            Self::Emergency => "Emergency",
        }
    }
}

impl std::fmt::Display for Health {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Policy regime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PolicyMode {
    /// Control loop active within detected capacity.
    #[default]
    Auto,
    /// Control loop active, but every actuator is clamped to operator bounds.
    BoundedHybrid,
    /// Operator-owned budget; measurements and diagnosis stay active, automatic changes stop.
    Fixed,
}

impl PolicyMode {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::BoundedHybrid => "BoundedHybrid",
            Self::Fixed => "Fixed",
        }
    }
}

impl std::fmt::Display for PolicyMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Allowed control range for `Auto`/`BoundedHybrid`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlBounds {
    pub min_workers: usize,
    pub max_workers: usize,
    pub min_fraction: Fraction,
    pub max_fraction: Fraction,
}

impl Default for ControlBounds {
    fn default() -> Self {
        Self {
            min_workers: 1,
            max_workers: usize::MAX,
            min_fraction: Fraction::from_permille(250),
            max_fraction: Fraction::ONE,
        }
    }
}

/// Operator-owned budget used by [`PolicyMode::Fixed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixedPolicy {
    pub worker_quota: usize,
    pub fraction: Fraction,
}

impl Default for FixedPolicy {
    fn default() -> Self {
        Self {
            worker_quota: 1,
            fraction: Fraction::from_permille(750),
        }
    }
}

/// Complete operator configuration of the policy engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PolicyConfig {
    pub mode: PolicyMode,
    pub decision_interval: Duration,
    pub cooldown: Duration,
    pub headroom: Fraction,
    pub enter_pressure: Fraction,
    pub emergency_pressure: Fraction,
    pub exit_pressure: Fraction,
    pub max_change_per_step: Fraction,
    pub priority_reserve: [Fraction; 4],
    pub max_share_per_subsystem: Fraction,
    pub auto_bounds: ControlBounds,
    pub hybrid_bounds: ControlBounds,
    pub fixed: FixedPolicy,
    pub max_queue_depth: usize,
    pub max_unknown_probes: usize,
    pub idle_windows: u8,
    pub recovery_windows: u8,
    pub pressure_alpha: Fraction,
    pub pressure_confirm_windows: u8,
    pub cost_alpha: Fraction,
    pub outlier_multiplier: u64,
    pub cost_ttl: Duration,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        let hybrid_bounds = ControlBounds {
            max_workers: 4,
            max_fraction: Fraction::from_permille(750),
            ..ControlBounds::default()
        };
        Self {
            mode: PolicyMode::Auto,
            decision_interval: DEFAULT_DECISION_INTERVAL,
            cooldown: DEFAULT_COOLDOWN,
            headroom: DEFAULT_HEADROOM,
            enter_pressure: DEFAULT_ENTER_PRESSURE,
            emergency_pressure: DEFAULT_EMERGENCY_PRESSURE,
            exit_pressure: DEFAULT_EXIT_PRESSURE,
            max_change_per_step: DEFAULT_MAX_CHANGE,
            priority_reserve: PRIORITY_RESERVE,
            max_share_per_subsystem: DEFAULT_MAX_SHARE,
            auto_bounds: ControlBounds::default(),
            hybrid_bounds,
            fixed: FixedPolicy::default(),
            max_queue_depth: DEFAULT_MAX_QUEUE_DEPTH,
            max_unknown_probes: DEFAULT_MAX_UNKNOWN_PROBES,
            idle_windows: DEFAULT_IDLE_WINDOWS,
            recovery_windows: DEFAULT_RECOVERY_WINDOWS,
            pressure_alpha: DEFAULT_PRESSURE_ALPHA,
            pressure_confirm_windows: DEFAULT_PRESSURE_CONFIRM_WINDOWS,
            cost_alpha: DEFAULT_COST_ALPHA,
            outlier_multiplier: DEFAULT_OUTLIER_MULTIPLIER,
            cost_ttl: DEFAULT_COST_TTL,
        }
    }
}

impl PolicyConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.decision_interval.is_zero() || self.cost_ttl.is_zero() {
            return Err(ConfigError::ZeroWindow);
        }
        if self.headroom >= Fraction::ONE || self.headroom == Fraction::ZERO {
            return Err(ConfigError::EmptyFraction);
        }
        if self.max_change_per_step == Fraction::ZERO
            || self.pressure_alpha == Fraction::ZERO
            || self.cost_alpha == Fraction::ZERO
            || self.max_share_per_subsystem == Fraction::ZERO
        {
            return Err(ConfigError::EmptyFraction);
        }
        if self.exit_pressure >= self.enter_pressure
            || self.enter_pressure >= self.emergency_pressure
        {
            return Err(ConfigError::InvalidThreshold);
        }
        if self.max_queue_depth == 0 || self.max_unknown_probes == 0 {
            return Err(ConfigError::ZeroQueueLimit);
        }
        if self.idle_windows == 0
            || self.recovery_windows == 0
            || self.pressure_confirm_windows == 0
        {
            return Err(ConfigError::ZeroWindows);
        }
        if self.outlier_multiplier < 2 {
            return Err(ConfigError::InvalidBounds);
        }
        if self.fixed.fraction == Fraction::ZERO || self.fixed.worker_quota == 0 {
            return Err(ConfigError::ZeroBudget);
        }
        for bounds in [&self.auto_bounds, &self.hybrid_bounds] {
            if bounds.min_workers == 0
                || bounds.max_workers == 0
                || bounds.min_workers > bounds.max_workers
                || bounds.min_fraction == Fraction::ZERO
                || bounds.min_fraction > bounds.max_fraction
                || bounds.max_fraction > Fraction::ONE
            {
                return Err(ConfigError::InvalidBounds);
            }
        }
        let reserve_total = self
            .priority_reserve
            .iter()
            .fold(Fraction::ZERO, |sum, &v| sum.saturating_add(v));
        if self.priority_reserve.contains(&Fraction::ZERO) || reserve_total != Fraction::ONE {
            return Err(ConfigError::InvalidThreshold);
        }
        Ok(())
    }
}

/// Inputs used by one controller step.
#[derive(Clone, Copy, Debug)]
pub struct ControlContext<'a> {
    pub now: Timestamp,
    /// Raw pressure measured in this window, before smoothing and confirmation.
    pub pressure: Fraction,
    pub source: Option<SubsystemId>,
    pub queue_len: usize,
    /// Completions drained in this window. Idle downshift needs a quiet queue *and* no activity.
    pub has_activity: bool,
    pub lock_wait: Duration,
    pub capacity: EffectiveCapacity,
    pub external: Option<ExternalCpuBudget>,
    pub config: &'a PolicyConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Actuator {
    Fraction,
    Workers,
}

/// Mutable controller state. It is owned by the policy engine; the engine is not `Sync`.
#[derive(Clone, Debug)]
pub struct Controller {
    mode: PolicyMode,
    health: Health,
    fraction: Fraction,
    worker_quota: usize,
    last_fraction_change: Timestamp,
    last_worker_change: Timestamp,
    last_health_change: Timestamp,
    last_actuator: Option<Actuator>,
    recovery_streak: u8,
    idle_streak: u8,
    pressure_streak: u8,
    pressure_ema: Fraction,
    last_pressure: Fraction,
}

impl Controller {
    #[must_use]
    pub fn new(
        mode: PolicyMode,
        capacity: CpuCapacity,
        now: Timestamp,
        config: &PolicyConfig,
    ) -> Self {
        let effective = capacity.effective(None, config.decision_interval);
        let (fraction, worker_quota) = initial_controls(mode, config, effective, None);
        Self {
            mode,
            health: Health::Normal,
            fraction,
            worker_quota,
            last_fraction_change: now,
            last_worker_change: now,
            last_health_change: now,
            last_actuator: None,
            recovery_streak: 0,
            idle_streak: 0,
            pressure_streak: 0,
            pressure_ema: Fraction::ZERO,
            last_pressure: Fraction::ZERO,
        }
    }

    #[must_use]
    pub const fn mode(&self) -> PolicyMode {
        self.mode
    }

    #[must_use]
    pub const fn health(&self) -> Health {
        self.health
    }

    #[must_use]
    pub const fn fraction(&self) -> Fraction {
        self.fraction
    }

    #[must_use]
    pub const fn worker_quota(&self) -> usize {
        self.worker_quota
    }

    #[must_use]
    pub const fn smoothed_pressure(&self) -> Fraction {
        self.pressure_ema
    }

    #[must_use]
    pub const fn last_pressure(&self) -> Fraction {
        self.last_pressure
    }

    /// Switches regime on a decision boundary. External limits are applied at the same point.
    pub fn set_mode(
        &mut self,
        mode: PolicyMode,
        capacity: CpuCapacity,
        effective: EffectiveCapacity,
        external: Option<ExternalCpuBudget>,
        now: Timestamp,
        config: &PolicyConfig,
    ) {
        self.mode = mode;
        let (fraction, quota) = initial_controls(mode, config, effective, external);
        self.fraction = fraction;
        self.worker_quota = quota.min(effective.max_workers).max(1);
        self.last_fraction_change = now;
        self.last_worker_change = now;
        self.last_health_change = now;
        self.last_actuator = None;
        self.recovery_streak = 0;
        self.idle_streak = 0;
        self.pressure_streak = 0;
        let _ = capacity; // Kept in the signature for callers that regenerate capacity.
    }

    /// Advances health and (unless mode is `Fixed`) at most one actuator per call.
    pub fn step(&mut self, ctx: &ControlContext<'_>) -> Vec<Diagnostic> {
        let mut diagnostics = Vec::new();
        let config = ctx.config;
        self.last_pressure = ctx.pressure;
        // Smooth from zero so one extreme tick cannot move the controller by itself.
        self.pressure_ema = fraction_ema(self.pressure_ema, ctx.pressure, config.pressure_alpha);
        let smoothed = self.pressure_ema;
        let confirm = config.pressure_confirm_windows;

        let previous_health = self.health;
        if ctx.pressure >= config.enter_pressure {
            self.pressure_streak = self.pressure_streak.saturating_add(1).min(confirm);
        } else {
            self.pressure_streak = 0;
        }
        let wanted_health = if ctx.pressure >= config.emergency_pressure
            && (smoothed >= config.emergency_pressure || self.pressure_streak >= confirm)
        {
            Health::Emergency
        } else if ctx.pressure >= config.enter_pressure
            && (smoothed >= config.enter_pressure || self.pressure_streak >= confirm)
        {
            Health::Degraded
        } else {
            Health::Normal
        };
        if ctx.pressure >= config.enter_pressure && wanted_health == Health::Normal {
            diagnostics.push(Diagnostic::PressureSpikeHeld {
                pressure: ctx.pressure,
            });
        }

        // A new spike clears recovery progress even if health has not changed yet.
        if ctx.pressure >= config.enter_pressure || smoothed >= config.enter_pressure {
            self.recovery_streak = 0;
        } else if smoothed <= config.exit_pressure && ctx.pressure <= config.exit_pressure {
            self.recovery_streak = self.recovery_streak.saturating_add(1);
        } else {
            self.recovery_streak = 0;
        }
        if self.recovery_streak >= config.recovery_windows
            && cooldown_ready(ctx.now, self.last_health_change, config.cooldown)
            && self.health > Health::Normal
        {
            self.health = match self.health {
                Health::Emergency => Health::Degraded,
                _ => Health::Normal,
            };
            self.recovery_streak = 0;
            self.last_health_change = ctx.now;
        }
        if wanted_health > self.health {
            self.health = wanted_health;
            self.recovery_streak = 0;
            self.last_health_change = ctx.now;
        }
        let worsened = self.health > previous_health;
        if self.health != previous_health {
            diagnostics.push(Diagnostic::HealthChanged {
                from: previous_health,
                to: self.health,
                pressure: ctx.pressure,
                subsystem: ctx.source,
            });
        }

        let quiet = ctx.queue_len == 0
            && !ctx.has_activity
            && smoothed <= config.exit_pressure
            && ctx.pressure <= config.exit_pressure;
        if quiet {
            self.idle_streak = self.idle_streak.saturating_add(1);
        } else {
            self.idle_streak = 0;
        }

        if self.mode == PolicyMode::Fixed {
            self.apply_fixed(ctx, &mut diagnostics);
            return diagnostics;
        }

        let bounds = self.bounds(ctx);
        let raw_target = self.target_fraction(ctx, &bounds);
        let target = clamp_fraction(raw_target, bounds.min_fraction, bounds.max_fraction);
        let clamped = target != raw_target;
        let max_step = config.max_change_per_step;
        let limited = if target > self.fraction {
            self.fraction.saturating_add(max_step).min(target)
        } else {
            self.fraction.saturating_sub(max_step).max(target)
        };
        let rate_limited = limited != target;
        let desired_workers = self.desired_workers(ctx, &bounds);
        let worker_step = if desired_workers > self.worker_quota {
            self.worker_quota.saturating_add(1).min(desired_workers)
        } else {
            self.worker_quota.saturating_sub(1).max(desired_workers)
        };

        let fraction_wanted = limited != self.fraction;
        let worker_wanted = worker_step != self.worker_quota;
        let fraction_ready =
            cooldown_ready(ctx.now, self.last_fraction_change, config.cooldown) || worsened;
        let worker_ready =
            cooldown_ready(ctx.now, self.last_worker_change, config.cooldown) || worsened;
        // On a genuine worsening the fraction actuator goes first; otherwise the actuators
        // alternate so a worker change is never indefinitely suppressed by a moving fraction.
        let prefer_worker = !worsened
            && self.last_actuator == Some(Actuator::Fraction)
            && worker_wanted
            && worker_ready;

        let mut changed_fraction = false;
        if fraction_wanted && fraction_ready && !prefer_worker {
            let from = self.fraction;
            self.fraction = limited;
            self.last_fraction_change = ctx.now;
            self.last_actuator = Some(Actuator::Fraction);
            let reason = if clamped {
                BudgetChangeReason::BoundedHybrid
            } else if rate_limited {
                BudgetChangeReason::RateLimit
            } else {
                self.budget_change_reason(ctx, worsened)
            };
            diagnostics.push(Diagnostic::BudgetChanged {
                from,
                to: limited,
                reason,
            });
            changed_fraction = true;
        }

        if !changed_fraction && worker_wanted && worker_ready {
            let from = self.worker_quota;
            self.worker_quota = worker_step;
            self.last_worker_change = ctx.now;
            self.last_actuator = Some(Actuator::Workers);
            let reason = if ctx.lock_wait >= config.decision_interval / 4 && worker_step > from {
                BudgetChangeReason::LockContention
            } else {
                self.budget_change_reason(ctx, worsened)
            };
            diagnostics.push(Diagnostic::WorkersChanged {
                from,
                to: worker_step,
                reason,
            });
        } else if !changed_fraction && fraction_wanted && !fraction_ready {
            diagnostics.push(Diagnostic::Cooldown {
                wanted_change: self.budget_change_reason(ctx, worsened),
            });
        }
        diagnostics
    }

    fn apply_fixed(&mut self, ctx: &ControlContext<'_>, diagnostics: &mut Vec<Diagnostic>) {
        let bounds = self.bounds(ctx);
        let fraction = clamp_fraction(
            ctx.config.fixed.fraction,
            bounds.min_fraction,
            bounds.max_fraction,
        );
        let workers = ctx
            .config
            .fixed
            .worker_quota
            .clamp(bounds.min_workers, bounds.max_workers)
            .max(1);
        if fraction != self.fraction {
            diagnostics.push(Diagnostic::BudgetChanged {
                from: self.fraction,
                to: fraction,
                reason: BudgetChangeReason::Fixed,
            });
            self.fraction = fraction;
            self.last_fraction_change = ctx.now;
        }
        if workers != self.worker_quota {
            diagnostics.push(Diagnostic::WorkersChanged {
                from: self.worker_quota,
                to: workers,
                reason: BudgetChangeReason::Fixed,
            });
            self.worker_quota = workers;
            self.last_worker_change = ctx.now;
        }
    }

    fn bounds(&self, ctx: &ControlContext<'_>) -> ControlBounds {
        let base = match self.mode {
            PolicyMode::Auto => ctx.config.auto_bounds,
            PolicyMode::BoundedHybrid => ctx.config.hybrid_bounds,
            PolicyMode::Fixed => ctx.config.auto_bounds,
        };
        let mut max_workers = base.max_workers.min(ctx.capacity.max_workers);
        if let Some(external) = ctx.external
            && let Some(limit) = external.max_workers
        {
            max_workers = max_workers.min(limit);
        }
        let min_workers = base.min_workers.min(max_workers).max(1);
        ControlBounds {
            min_workers,
            max_workers,
            min_fraction: base.min_fraction,
            max_fraction: base.max_fraction,
        }
    }

    fn target_fraction(&self, ctx: &ControlContext<'_>, bounds: &ControlBounds) -> Fraction {
        let config = ctx.config;
        // Headroom is charged once here. `EffectiveCapacity` deliberately excludes it.
        let mut target = Fraction::ONE.saturating_sub(config.headroom);
        match self.health {
            Health::Emergency => target = bounds.min_fraction,
            Health::Degraded => {
                let penalty = config.max_change_per_step.mul_fraction(ctx.pressure);
                target = target.saturating_sub(penalty).max(bounds.min_fraction);
            }
            Health::Normal => {}
        }
        // Idle must never prevent recovery from an overloaded state.
        if self.health == Health::Normal && self.idle_streak >= config.idle_windows {
            target = target.min(bounds.min_fraction);
        }
        target
    }

    fn desired_workers(&self, ctx: &ControlContext<'_>, bounds: &ControlBounds) -> usize {
        let core_micros = ctx.capacity.core_micros as u64 * self.fraction.get() as u64 / 1_000_000;
        let mut desired = core_micros.div_ceil(1_000_000).max(1) as usize;
        if self.health == Health::Normal && self.idle_streak >= ctx.config.idle_windows {
            desired = bounds.min_workers;
        }
        // Peripheral lock contention is not a reason to grow the Rust worker pool.
        if ctx.lock_wait >= ctx.config.decision_interval / 4 {
            desired = desired.min(self.worker_quota);
        }
        desired.clamp(bounds.min_workers, bounds.max_workers)
    }

    fn budget_change_reason(&self, ctx: &ControlContext<'_>, worsened: bool) -> BudgetChangeReason {
        if worsened {
            BudgetChangeReason::Pressure
        } else if self.health != Health::Normal {
            BudgetChangeReason::Recovery
        } else if self.idle_streak >= ctx.config.idle_windows {
            BudgetChangeReason::Idle
        } else {
            BudgetChangeReason::Recovery
        }
    }
}

fn cooldown_ready(now: Timestamp, last: Timestamp, cooldown: Duration) -> bool {
    now.get().saturating_sub(last.get()) >= micros(cooldown)
}

fn clamp_fraction(value: Fraction, min: Fraction, max: Fraction) -> Fraction {
    value.max(min).min(max)
}

fn fraction_ema(previous: Fraction, sample: Fraction, alpha: Fraction) -> Fraction {
    let a = alpha.get() as u64;
    let numerator = previous.get() as u64 * (1_000_000 - a) + sample.get() as u64 * a;
    Fraction::from_micros((numerator / 1_000_000).min(u32::MAX as u64) as u32)
}

fn initial_controls(
    mode: PolicyMode,
    config: &PolicyConfig,
    capacity: EffectiveCapacity,
    external: Option<ExternalCpuBudget>,
) -> (Fraction, usize) {
    let mut worker_limit = capacity.max_workers;
    if let Some(limit) = external.and_then(|budget| budget.max_workers) {
        worker_limit = worker_limit.min(limit);
    }
    worker_limit = worker_limit.max(1);
    match mode {
        PolicyMode::Auto => (Fraction::ONE.saturating_sub(config.headroom), worker_limit),
        PolicyMode::BoundedHybrid => (
            clamp_fraction(
                Fraction::ONE.saturating_sub(config.headroom),
                config.hybrid_bounds.min_fraction,
                config.hybrid_bounds.max_fraction,
            ),
            config.hybrid_bounds.min_workers.min(worker_limit).max(1),
        ),
        PolicyMode::Fixed => (
            config.fixed.fraction,
            config.fixed.worker_quota.min(worker_limit).max(1),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx<'a>(
        config: &'a PolicyConfig,
        now: Timestamp,
        pressure: Fraction,
        capacity: EffectiveCapacity,
    ) -> ControlContext<'a> {
        ControlContext {
            now,
            pressure,
            source: Some(SubsystemId::new(3)),
            queue_len: 1,
            has_activity: true,
            lock_wait: Duration::ZERO,
            capacity,
            external: None,
            config,
        }
    }

    fn capacity() -> EffectiveCapacity {
        CpuCapacity::new(4, 4_000_000).effective(None, Duration::from_millis(50))
    }

    #[test]
    fn desired_workers_rounds_core_equivalents_instead_of_microcores() {
        let config = PolicyConfig::default();
        let mut controller = Controller::new(
            PolicyMode::Auto,
            CpuCapacity::new(4, 4_000_000),
            Timestamp::from_micros(0),
            &config,
        );
        let context = ctx(
            &config,
            Timestamp::from_micros(1_000_000),
            Fraction::ZERO,
            capacity(),
        );
        let bounds = controller.bounds(&context);
        for (fraction, expected) in [(0, 1), (250, 1), (500, 2), (501, 3), (1000, 4)] {
            controller.fraction = Fraction::from_permille(fraction);
            assert_eq!(controller.desired_workers(&context, &bounds), expected);
        }
    }

    #[test]
    fn two_windows_confirm_pressure_and_recovery_is_slow() {
        let config = PolicyConfig::default();
        let mut controller = Controller::new(
            PolicyMode::Auto,
            CpuCapacity::new(4, 4_000_000),
            Timestamp::from_micros(0),
            &config,
        );
        let start = 1_000_000;
        // The first high-pressure tick must not change health.
        controller.step(&ctx(
            &config,
            Timestamp::from_micros(start),
            config.emergency_pressure,
            capacity(),
        ));
        assert_eq!(controller.health(), Health::Normal);
        controller.step(&ctx(
            &config,
            Timestamp::from_micros(start + 50_000),
            config.emergency_pressure,
            capacity(),
        ));
        assert_eq!(controller.health(), Health::Emergency);
        for i in 2..=2 + config.recovery_windows as u64 {
            controller.step(&ctx(
                &config,
                Timestamp::from_micros(start + i * 50_000),
                Fraction::ZERO,
                capacity(),
            ));
        }
        assert_eq!(controller.health(), Health::Degraded);
    }

    #[test]
    fn single_spike_is_held_without_changing_the_actuator() {
        let config = PolicyConfig::default();
        let mut controller = Controller::new(
            PolicyMode::Auto,
            CpuCapacity::new(4, 4_000_000),
            Timestamp::from_micros(0),
            &config,
        );
        let before = (controller.fraction(), controller.worker_quota());
        let diagnostics = controller.step(&ctx(
            &config,
            Timestamp::from_micros(1_000_000),
            config.emergency_pressure,
            capacity(),
        ));
        assert!(
            diagnostics
                .iter()
                .any(|d| matches!(d, Diagnostic::PressureSpikeHeld { .. }))
        );
        assert_eq!((controller.fraction(), controller.worker_quota()), before);
    }

    #[test]
    fn hysteresis_prevents_flapping_at_the_threshold() {
        let config = PolicyConfig::default();
        let mut controller = Controller::new(
            PolicyMode::Auto,
            CpuCapacity::new(4, 4_000_000),
            Timestamp::from_micros(0),
            &config,
        );
        let between = Fraction::from_permille(500);
        let start = 1_000_000;
        for _ in 0..config.pressure_confirm_windows {
            controller.step(&ctx(
                &config,
                Timestamp::from_micros(start),
                config.enter_pressure,
                capacity(),
            ));
        }
        assert_eq!(controller.health(), Health::Degraded);
        for i in 1..=12 {
            controller.step(&ctx(
                &config,
                Timestamp::from_micros(start + i as u64 * 100_000),
                between,
                capacity(),
            ));
        }
        assert_eq!(controller.health(), Health::Degraded);
    }

    #[test]
    fn rate_limit_and_cooldown_hold_the_actuator() {
        let config = PolicyConfig::default();
        let mut controller = Controller::new(
            PolicyMode::Auto,
            CpuCapacity::new(4, 4_000_000),
            Timestamp::from_micros(0),
            &config,
        );
        let before = controller.fraction();
        let start = micros(config.cooldown) + 1;
        for _ in 0..config.pressure_confirm_windows {
            controller.step(&ctx(
                &config,
                Timestamp::from_micros(start),
                config.emergency_pressure,
                capacity(),
            ));
        }
        let after = controller.fraction();
        assert!(after < before);
        assert!(before.get() - after.get() <= config.max_change_per_step.get());
    }

    #[test]
    fn fixed_mode_ignores_pressure_but_reports_health() {
        let config = PolicyConfig {
            mode: PolicyMode::Fixed,
            fixed: FixedPolicy {
                worker_quota: 2,
                fraction: Fraction::from_permille(600),
            },
            ..PolicyConfig::default()
        };
        let mut controller = Controller::new(
            PolicyMode::Fixed,
            CpuCapacity::new(4, 4_000_000),
            Timestamp::from_micros(0),
            &config,
        );
        for _ in 0..config.pressure_confirm_windows {
            controller.step(&ctx(
                &config,
                Timestamp::from_micros(1_000_000),
                config.emergency_pressure,
                capacity(),
            ));
        }
        assert_eq!(controller.fraction(), Fraction::from_permille(600));
        assert_eq!(controller.worker_quota(), 2);
        assert_eq!(controller.health(), Health::Emergency);
    }

    #[test]
    fn bounded_hybrid_clamps_to_operator_bounds() {
        let config = PolicyConfig {
            mode: PolicyMode::BoundedHybrid,
            hybrid_bounds: ControlBounds {
                max_workers: 2,
                max_fraction: Fraction::from_permille(500),
                ..ControlBounds::default()
            },
            ..PolicyConfig::default()
        };
        let mut controller = Controller::new(
            PolicyMode::BoundedHybrid,
            CpuCapacity::new(8, 8_000_000),
            Timestamp::from_micros(0),
            &config,
        );
        assert!(controller.fraction() <= Fraction::from_permille(500));
        assert!(controller.worker_quota() <= 2);
        controller.step(&ctx(
            &config,
            Timestamp::from_micros(1_000_000),
            Fraction::ZERO,
            CpuCapacity::new(8, 8_000_000).effective(None, Duration::from_millis(50)),
        ));
        assert!(controller.fraction() <= Fraction::from_permille(500));
    }

    #[test]
    fn idle_downshifts_after_several_windows_but_not_during_recovery() {
        let config = PolicyConfig::default();
        let mut controller = Controller::new(
            PolicyMode::Auto,
            CpuCapacity::new(4, 4_000_000),
            Timestamp::from_micros(0),
            &config,
        );
        for _ in 0..config.pressure_confirm_windows {
            controller.step(&ctx(
                &config,
                Timestamp::from_micros(1_000_000),
                config.emergency_pressure,
                capacity(),
            ));
        }
        assert_eq!(controller.health(), Health::Emergency);
        let mut quiet = ctx(
            &config,
            Timestamp::from_micros(2_000_000),
            Fraction::ZERO,
            capacity(),
        );
        quiet.queue_len = 0;
        quiet.has_activity = false;
        for i in 0..config.recovery_windows as u64 {
            quiet.now = Timestamp::from_micros(2_000_000 + i * 50_000);
            controller.step(&quiet);
        }
        assert_eq!(controller.health(), Health::Degraded);
        assert!(controller.worker_quota() > config.auto_bounds.min_workers);
    }

    #[test]
    fn config_validates_bounds_and_windows() {
        let config = PolicyConfig {
            idle_windows: 0,
            ..PolicyConfig::default()
        };
        assert_eq!(config.validate(), Err(ConfigError::ZeroWindows));
        let config = PolicyConfig {
            auto_bounds: ControlBounds {
                min_workers: 4,
                max_workers: 2,
                ..ControlBounds::default()
            },
            ..PolicyConfig::default()
        };
        assert_eq!(config.validate(), Err(ConfigError::InvalidBounds));
    }
}
