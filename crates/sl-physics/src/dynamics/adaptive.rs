//! Experimental, opt-in cadence and backend policy for Rapier steps.
//!
//! Nothing in this module changes `fixed_step`, Rapier's `integration_parameters.dt`, the
//! accumulator overflow rule, or the game's clock. Stable dispatch passes `game_dt` straight to
//! `Dynamics::advance`; the rate gate only batches or splits that same `game_dt` into several
//! calls. That can change when animated chamber poses are sampled, so every non-stable rate is
//! experimental and must stay off until differential tests cover it.

use std::time::Duration;

/// Dispatch cadence. This is not Rapier's integration step.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PhysicsRate {
    /// Pass each caller frame directly to `Dynamics::advance`. This is the production default.
    #[default]
    Stable,
    /// Batch caller frames into 30 Hz dispatches.
    Hz30,
    /// Batch caller frames into 60 Hz dispatches.
    Hz60,
    /// Split caller frames into up to 128 Hz dispatches.
    Hz128,
}

impl PhysicsRate {
    /// Nominal period of a rate. `Stable` follows the caller rather than a fixed period.
    pub fn interval(self, fixed_step: Duration) -> Duration {
        match self {
            Self::Stable => fixed_step,
            Self::Hz30 => HZ_30,
            Self::Hz60 => HZ_60,
            Self::Hz128 => HZ_128,
        }
    }

    /// Whether the rate batches or splits caller frames instead of passing them unchanged.
    pub fn is_experimental(self) -> bool {
        self != Self::Stable
    }
}

/// 1 / 30 s, rounded down to whole nanoseconds.
pub const HZ_30: Duration = Duration::from_nanos(33_333_333);
/// 1 / 60 s, rounded down to whole nanoseconds.
pub const HZ_60: Duration = Duration::from_nanos(16_666_666);
/// 1 / 128 s. This one divides a second exactly.
pub const HZ_128: Duration = Duration::from_nanos(7_812_500);

/// Maximum number of dispatches emitted for one caller frame, including the remainder flush.
pub const MAX_DISPATCHES_PER_UPDATE: usize = 16;

/// Rapier execution backend selected by the policy.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PhysicsBackend {
    /// Run Rapier on the owner thread or on the attached one-worker pool.
    #[default]
    Sequential,
    /// Run Rapier on the caller-owned shared pool.
    Parallel,
}

/// Why the policy produced its last decision.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PhysicsDecisionReason {
    /// Automatic adaptation is disabled; the configured rate and backend are held.
    #[default]
    Disabled,
    /// The decision window has not elapsed yet.
    Collecting,
    /// A previous change is still inside its cooldown.
    Cooldown,
    /// CCD, a moving chamber or a moving kinematic body force the safe path.
    Constrained,
    /// CCD or a moving surface forces stable dispatch; the backend may stay unchanged.
    ConstrainedRate,
    /// A moving surface or CCD forces the sequential backend.
    ConstrainedBackend,
    /// The Scheduler supplied no CPU budget for this update.
    CpuBudgetExhausted,
    /// The measured step cost exceeds the CPU budget supplied by the Scheduler.
    BudgetExceeded,
    /// Parallel has been measurably slower than sequential on this scene, so it is held back.
    ParallelSlower,
    /// Measured load is above the heavy thresholds.
    HeavyLoad,
    /// Measured load is below the light thresholds.
    LightLoad,
    /// Measured load is between the two threshold pairs.
    Balanced,
    /// Parallel was requested but no caller-owned pool was attached.
    PoolUnavailable,
}

/// One decision produced by [`PhysicsPolicy`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PhysicsDecision {
    pub rate: PhysicsRate,
    pub backend: PhysicsBackend,
    pub changed: bool,
    pub reason: PhysicsDecisionReason,
}

impl PhysicsDecision {
    fn new(
        rate: PhysicsRate,
        backend: PhysicsBackend,
        changed: bool,
        reason: PhysicsDecisionReason,
    ) -> Self {
        Self {
            rate,
            backend,
            changed,
            reason,
        }
    }
}

/// Load snapshot used by the policy. Counts come from Rapier bodies, not from a game-language
/// callback, so collecting them never enters managed code or leaves the owner thread.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhysicsLoad {
    /// Awake dynamic item and projectile bodies.
    pub awake: usize,
    /// Sleeping dynamic bodies. These still live in Rapier's sets but do not enter the solver.
    pub sleeping: usize,
    /// All kinematic item bodies, including bodies that never move.
    pub kinematic: usize,
    /// Kinematic bodies whose pose changed since the previous sample.
    pub moving_kinematic: usize,
    /// Dynamic bodies with CCD enabled (throws, grenades, fast projectiles).
    pub ccd: usize,
    /// Enabled Rapier colliders with no dynamic parent.
    pub static_colliders: usize,
    /// Chambers whose target pose has not been reached yet.
    pub moving_chambers: usize,
    /// Wall time of the last fixed step, measured only when timing is explicitly enabled.
    pub step_cost: Duration,
    /// Backend that produced `step_cost`. The policy keeps one cost history per backend, so it
    /// must know which history a sample belongs to.
    pub backend: PhysicsBackend,
    /// Per-step wall allowance derived from the owner's remaining frame budget.
    /// `ZERO` means no budget; `MAX` means the Scheduler did not publish one.
    pub cpu_budget: Duration,
}

impl Default for PhysicsLoad {
    fn default() -> Self {
        Self {
            awake: 0,
            sleeping: 0,
            kinematic: 0,
            moving_kinematic: 0,
            ccd: 0,
            static_colliders: 0,
            moving_chambers: 0,
            step_cost: Duration::ZERO,
            backend: PhysicsBackend::Sequential,
            cpu_budget: Duration::MAX,
        }
    }
}

impl PhysicsLoad {
    /// Whether contact sampling must stay on the stable dispatch cadence.
    ///
    /// A moving kinematic body or chamber is sampled inside `advance_impl` once per fixed step;
    /// batching changes those sample times. CCD bodies are included conservatively until a
    /// differential oracle proves that a different dispatch cadence preserves their contacts.
    pub fn requires_stable_rate(&self) -> bool {
        self.ccd != 0 || self.moving_kinematic != 0 || self.moving_chambers != 0
    }

    /// Whether the parallel solver is unsafe for this snapshot.
    ///
    /// Moving surfaces use owner-thread transport/wake bookkeeping whose ordering can depend on
    /// solver partitioning. CCD is kept sequential for the same conservative reason. A static
    /// kinematic body is equivalent to a fixed collider and does not impose this restriction.
    pub fn requires_sequential_backend(&self) -> bool {
        self.ccd != 0 || self.moving_kinematic != 0 || self.moving_chambers != 0
    }

    /// Legacy combined check used by callers that do not need the two reasons separately.
    pub fn constrained(&self) -> bool {
        self.requires_stable_rate() || self.requires_sequential_backend()
    }
}

/// Tunable policy thresholds. These are experimental controller parameters, **not** game data.
/// The defaults are chosen around the costs recorded in `docs/physics-benchmark.md`; they have
/// not been tuned against a live server and are not a claimed performance result.
#[derive(Clone, Copy, Debug)]
pub struct PhysicsPolicyConfig {
    /// Automatic adaptation. Disabled by default.
    pub enabled: bool,
    /// Cadence used when automatic rate selection is off.
    pub rate: PhysicsRate,
    /// Backend used when automatic backend selection is off.
    pub backend: PhysicsBackend,
    /// Select the cadence from load. Requires `enabled`.
    pub auto_rate: bool,
    /// Select the backend from load. Requires `enabled`.
    pub auto_backend: bool,
    /// Minimum time between two automatic decisions.
    pub decision_window: Duration,
    /// Minimum time after a change before another change may be made.
    pub cooldown: Duration,
    /// Enter the heavy state at or above this step cost.
    pub heavy_cost: Duration,
    /// Enter the heavy state at or above this many awake bodies.
    pub heavy_awake: usize,
    /// Leave the heavy state at or below this step cost.
    pub heavy_exit_cost: Duration,
    /// Leave the heavy state at or below this many awake bodies.
    pub heavy_exit_awake: usize,
    /// Enter the light state at or below this step cost.
    pub light_cost: Duration,
    /// Enter the light state at or below this many awake bodies.
    pub light_awake: usize,
    /// Leave the light state at or above this step cost.
    pub light_exit_cost: Duration,
    /// Leave the light state at or above this many awake bodies.
    pub light_exit_awake: usize,
    /// Minimum relative slowdown that disqualifies the parallel backend. Controller parameter,
    /// **not** game data; it is intentionally conservative so normal measurement jitter does not
    /// disable the experimental backend.
    pub parallel_slowdown_percent: u32,
    /// How long a measured parallel regression holds the sequential backend before one probe is
    /// allowed. A fresh, slower parallel sample re-arms the hold.
    pub parallel_backoff: Duration,
}

impl Default for PhysicsPolicyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            rate: PhysicsRate::Stable,
            backend: PhysicsBackend::Sequential,
            auto_rate: false,
            auto_backend: false,
            decision_window: Duration::from_millis(250),
            cooldown: Duration::from_millis(500),
            // The recorded 100-moving-body case spent 285 us in collision detection and 41 us
            // in the solver. Sleeping pickups cost tens of nanoseconds. These thresholds only
            // separate those two observed regimes; they are NOT_MEASURED on a live server.
            //
            // Round 4 measured the sequential/parallel break-even on the facility scene
            // (`docs/round4-simulation-report.md`): at 32 awake bodies the two backends are
            // within noise, at 64 parallel is ~1.4x faster and at 500+ it is ~2x. The entry
            // threshold sits above the tie and the exit threshold keeps 1.5x of hysteresis, so
            // a scene hovering at the boundary does not flap between pools.
            heavy_cost: Duration::from_micros(200),
            heavy_awake: 48,
            heavy_exit_cost: Duration::from_micros(120),
            heavy_exit_awake: 28,
            light_cost: Duration::from_micros(50),
            light_awake: 8,
            light_exit_cost: Duration::from_micros(100),
            light_exit_awake: 16,
            parallel_slowdown_percent: 15,
            parallel_backoff: Duration::from_secs(5),
        }
    }
}

/// Exponential moving average weight for the measured step cost.
const COST_EMA_ALPHA: f64 = 0.25;
/// Samples required on both backends before their costs can be compared.
const MIN_COMPARISON_SAMPLES: usize = 4;

/// Cost histories used by the regression guard and by diagnostics.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PhysicsCostStats {
    pub sequential: Duration,
    pub parallel: Duration,
    pub sequential_samples: usize,
    pub parallel_samples: usize,
}

/// Load-aware controller with a decision window, cooldown and asymmetric thresholds.
#[derive(Clone, Debug)]
pub struct PhysicsPolicy {
    config: PhysicsPolicyConfig,
    rate: PhysicsRate,
    backend: PhysicsBackend,
    costs: [Duration; 2],
    samples: [usize; 2],
    window: Duration,
    cooldown: Duration,
    parallel_backoff: Duration,
    regime: Regime,
    reason: PhysicsDecisionReason,
}

impl PhysicsPolicy {
    pub fn new(config: PhysicsPolicyConfig) -> Self {
        Self {
            rate: config.rate,
            backend: config.backend,
            config,
            costs: [Duration::ZERO; 2],
            samples: [0; 2],
            window: Duration::ZERO,
            cooldown: Duration::ZERO,
            parallel_backoff: Duration::ZERO,
            regime: Regime::Balanced,
            reason: PhysicsDecisionReason::Disabled,
        }
    }

    fn slot(backend: PhysicsBackend) -> usize {
        match backend {
            PhysicsBackend::Sequential => 0,
            PhysicsBackend::Parallel => 1,
        }
    }

    fn cost(&self, backend: PhysicsBackend) -> Duration {
        self.costs[Self::slot(backend)]
    }

    /// Clears all measured history and returns to the configured cadence and backend. Used when
    /// the scene is rebuilt, so an old scene's timings cannot bias a new one.
    pub fn reset(&mut self) {
        self.rate = self.config.rate;
        self.backend = self.config.backend;
        self.costs = [Duration::ZERO; 2];
        self.samples = [0; 2];
        self.window = Duration::ZERO;
        self.cooldown = Duration::ZERO;
        self.parallel_backoff = Duration::ZERO;
        self.regime = Regime::Balanced;
        self.reason = PhysicsDecisionReason::Disabled;
    }

    pub fn config(&self) -> &PhysicsPolicyConfig {
        &self.config
    }

    /// Replaces the configuration. The current rate and backend are kept until the next
    /// decision, unless the new configuration disables automatic selection.
    pub fn set_config(&mut self, config: PhysicsPolicyConfig) {
        self.config = config;
        self.window = Duration::ZERO;
        self.parallel_backoff = Duration::ZERO;
        if !config.enabled {
            self.rate = config.rate;
            self.backend = config.backend;
            self.costs = [Duration::ZERO; 2];
            self.samples = [0; 2];
            self.reason = PhysicsDecisionReason::Disabled;
        }
    }

    pub fn rate(&self) -> PhysicsRate {
        self.rate
    }

    pub fn backend(&self) -> PhysicsBackend {
        self.backend
    }

    /// Measured cost of the currently selected backend.
    pub fn cost_ema(&self) -> Duration {
        self.cost(self.backend)
    }

    /// Per-backend cost histories and sample counts, for diagnostics and regression checks.
    pub fn cost_stats(&self) -> PhysicsCostStats {
        PhysicsCostStats {
            sequential: self.cost(PhysicsBackend::Sequential),
            parallel: self.cost(PhysicsBackend::Parallel),
            sequential_samples: self.samples[Self::slot(PhysicsBackend::Sequential)],
            parallel_samples: self.samples[Self::slot(PhysicsBackend::Parallel)],
        }
    }

    pub fn reason(&self) -> PhysicsDecisionReason {
        self.reason
    }

    /// Feeds one elapsed simulation interval and returns the decision for the next dispatch.
    pub fn update(&mut self, load: PhysicsLoad, elapsed: Duration) -> PhysicsDecision {
        self.update_cost(load.backend, load.step_cost);
        self.cooldown = self.cooldown.saturating_sub(elapsed);
        self.parallel_backoff = self.parallel_backoff.saturating_sub(elapsed);

        // Safety overrides are immediate and are never delayed by a cooldown. The two constraints
        // are independent: a static kinematic body does not require stable dispatch, and a caller
        // that only violates the backend rule keeps its current cadence.
        let stable_rate = load.requires_stable_rate();
        let sequential_backend = load.requires_sequential_backend();
        if stable_rate || sequential_backend {
            let rate = if stable_rate {
                PhysicsRate::Stable
            } else {
                self.rate
            };
            let backend = if sequential_backend {
                PhysicsBackend::Sequential
            } else {
                self.backend
            };
            let changed = rate != self.rate || backend != self.backend;
            self.rate = rate;
            self.backend = backend;
            self.reason = match (stable_rate, sequential_backend) {
                (true, true) => PhysicsDecisionReason::Constrained,
                (true, false) => PhysicsDecisionReason::ConstrainedRate,
                (false, true) => PhysicsDecisionReason::ConstrainedBackend,
                (false, false) => PhysicsDecisionReason::Constrained,
            };
            self.window = Duration::ZERO;
            if changed {
                self.cooldown = self.config.cooldown;
            }
            return self.decision(changed);
        }

        // The Scheduler owns the global CPU budget. Physics only enforces safety inside that
        // budget; it must not start a second scheduler or try to make up lost time by speeding up.
        // The comparison uses the cost of the backend that actually ran, not a shared EMA that
        // mixes cheap sequential steps with expensive parallel ones.
        let observed = self.cost(load.backend);
        let parallel_over_budget = load.backend == PhysicsBackend::Parallel
            && !load.cpu_budget.is_zero()
            && load.step_cost.max(observed) > load.cpu_budget;
        if load.cpu_budget.is_zero()
            || parallel_over_budget
            || (load.cpu_budget != Duration::MAX
                && !observed.is_zero()
                && observed > load.cpu_budget)
        {
            let reason = if load.cpu_budget.is_zero() {
                PhysicsDecisionReason::CpuBudgetExhausted
            } else {
                PhysicsDecisionReason::BudgetExceeded
            };
            let backend = PhysicsBackend::Sequential;
            let changed = backend != self.backend
                || (reason == PhysicsDecisionReason::CpuBudgetExhausted
                    && self.rate != PhysicsRate::Stable);
            if reason == PhysicsDecisionReason::CpuBudgetExhausted {
                self.rate = PhysicsRate::Stable;
            }
            self.backend = backend;
            self.reason = reason;
            self.window = Duration::ZERO;
            if parallel_over_budget {
                self.parallel_backoff = self.config.parallel_backoff;
            }
            if changed {
                self.cooldown = self.config.cooldown;
            }
            return self.decision(changed);
        }

        // A regression is only armed by a fresh parallel sample. While the hold is active the
        // sequential backend is kept without resetting the timer, so one probe is allowed when it
        // expires; another slow parallel sample arms it again.
        if self.parallel_backoff > Duration::ZERO {
            return self.force_sequential(PhysicsDecisionReason::ParallelSlower);
        }
        if load.backend == PhysicsBackend::Parallel && self.parallel_is_slower(load) {
            self.parallel_backoff = self.config.parallel_backoff;
            return self.force_sequential(PhysicsDecisionReason::ParallelSlower);
        }

        self.window = self.window.saturating_add(elapsed);
        // A scene that starts heavy must not spend its first decision window on the sequential
        // backend: with 48+ awake bodies the measured parallel step is already cheaper, and the
        // window would delay the switch by 250 ms of frames. The regression guard cannot help
        // here because neither backend has a sample yet, so this only skips the *waiting*, not
        // the safety checks.
        let first_heavy = self.samples[0] == 0
            && self.samples[1] == 0
            && (load.awake >= self.config.heavy_awake || load.step_cost >= self.config.heavy_cost);
        if self.window < self.config.decision_window && !first_heavy {
            self.reason = PhysicsDecisionReason::Collecting;
            return self.decision(false);
        }
        self.window = Duration::ZERO;

        if self.cooldown > Duration::ZERO {
            self.reason = PhysicsDecisionReason::Cooldown;
            return self.decision(false);
        }

        let (rate, backend, reason) = self.select(load);
        let changed = rate != self.rate || backend != self.backend;
        self.rate = rate;
        self.backend = backend;
        self.reason = reason;
        if changed {
            self.cooldown = self.config.cooldown;
        }
        self.decision(changed)
    }

    fn force_sequential(&mut self, reason: PhysicsDecisionReason) -> PhysicsDecision {
        let changed = self.backend != PhysicsBackend::Sequential;
        self.backend = PhysicsBackend::Sequential;
        self.reason = reason;
        self.window = Duration::ZERO;
        if changed {
            self.cooldown = self.config.cooldown;
        }
        self.decision(changed)
    }

    /// Compares the two cost histories only when both have enough samples and the snapshot is
    /// still heavy. Without the heavy check, an old slow parallel scene could suppress parallel on
    /// a later, much lighter scene whose parallel cost was never measured.
    fn parallel_is_slower(&self, load: PhysicsLoad) -> bool {
        if !self.config.enabled || !self.config.auto_backend {
            return false;
        }
        if self.samples[0] < MIN_COMPARISON_SAMPLES || self.samples[1] < MIN_COMPARISON_SAMPLES {
            return false;
        }
        if load.awake < self.config.heavy_awake && self.cost(load.backend) < self.config.heavy_cost
        {
            return false;
        }
        let sequential = self.cost(PhysicsBackend::Sequential).as_secs_f64();
        let parallel = self.cost(PhysicsBackend::Parallel).as_secs_f64();
        let allowed = 1.0 + f64::from(self.config.parallel_slowdown_percent) / 100.0;
        sequential > 0.0 && parallel > sequential * allowed
    }

    fn update_cost(&mut self, backend: PhysicsBackend, cost: Duration) {
        if cost.is_zero() {
            return;
        }
        let slot = Self::slot(backend);
        let cost = cost.as_secs_f64();
        let blended = if self.samples[slot] == 0 {
            cost
        } else {
            COST_EMA_ALPHA * cost + (1.0 - COST_EMA_ALPHA) * self.costs[slot].as_secs_f64()
        };
        self.costs[slot] = Duration::from_secs_f64(blended);
        self.samples[slot] += 1;
    }

    fn select(
        &mut self,
        load: PhysicsLoad,
    ) -> (PhysicsRate, PhysicsBackend, PhysicsDecisionReason) {
        if !self.config.enabled {
            return (
                self.config.rate,
                self.config.backend,
                PhysicsDecisionReason::Disabled,
            );
        }
        let regime = self.regime(load);
        self.regime = regime;
        let rate = if self.config.auto_rate {
            match regime {
                Regime::Heavy => PhysicsRate::Hz30,
                Regime::Light => PhysicsRate::Hz128,
                Regime::Balanced => PhysicsRate::Hz60,
            }
        } else {
            self.config.rate
        };
        let backend = if self.config.auto_backend {
            match regime {
                Regime::Heavy => PhysicsBackend::Parallel,
                Regime::Light | Regime::Balanced => PhysicsBackend::Sequential,
            }
        } else {
            self.config.backend
        };
        let reason = match regime {
            Regime::Heavy => PhysicsDecisionReason::HeavyLoad,
            Regime::Light => PhysicsDecisionReason::LightLoad,
            Regime::Balanced => PhysicsDecisionReason::Balanced,
        };
        (rate, backend, reason)
    }

    fn regime(&self, load: PhysicsLoad) -> Regime {
        let cost = self.cost(load.backend);
        let heavy = cost >= self.config.heavy_cost || load.awake >= self.config.heavy_awake;
        let light = cost <= self.config.light_cost && load.awake <= self.config.light_awake;
        match self.regime {
            Regime::Heavy => {
                if cost <= self.config.heavy_exit_cost && load.awake <= self.config.heavy_exit_awake
                {
                    if light {
                        Regime::Light
                    } else {
                        Regime::Balanced
                    }
                } else {
                    Regime::Heavy
                }
            }
            Regime::Light => {
                if cost >= self.config.light_exit_cost || load.awake >= self.config.light_exit_awake
                {
                    if heavy {
                        Regime::Heavy
                    } else {
                        Regime::Balanced
                    }
                } else {
                    Regime::Light
                }
            }
            Regime::Balanced => {
                if heavy {
                    Regime::Heavy
                } else if light {
                    Regime::Light
                } else {
                    Regime::Balanced
                }
            }
        }
    }

    fn decision(&self, changed: bool) -> PhysicsDecision {
        PhysicsDecision::new(self.rate, self.backend, changed, self.reason)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Regime {
    Heavy,
    Light,
    Balanced,
}

/// Batches or splits caller frames without changing their total duration.
#[derive(Clone, Debug)]
pub struct PhysicsRateGate {
    rate: PhysicsRate,
    pending: Duration,
    dropped: Duration,
    dispatches: u64,
    skipped: u64,
    /// A rate change is applied at the next dispatch, before any new simulation time. This keeps
    /// the old remainder from being re-interpreted with the new cadence or stranded at Stable.
    transition_flush: bool,
}

impl PhysicsRateGate {
    pub fn new(rate: PhysicsRate) -> Self {
        Self {
            rate,
            pending: Duration::ZERO,
            dropped: Duration::ZERO,
            dispatches: 0,
            skipped: 0,
            transition_flush: false,
        }
    }

    pub fn rate(&self) -> PhysicsRate {
        self.rate
    }

    pub fn pending(&self) -> Duration {
        self.pending
    }

    pub fn dropped_time(&self) -> Duration {
        self.dropped
    }

    pub fn dispatch_count(&self) -> u64 {
        self.dispatches
    }

    pub fn skipped_frame_count(&self) -> u64 {
        self.skipped
    }

    pub fn set_rate(&mut self, rate: PhysicsRate) {
        if self.rate != rate {
            self.transition_flush = !self.pending.is_zero();
            self.rate = rate;
        }
    }

    /// Emits the fractional remainder. Call this before publishing the final state of a round.
    /// Rate changes flush automatically on their next dispatch; this is for final publication.
    pub fn flush(&mut self, mut dispatch: impl FnMut(Duration)) {
        if !self.pending.is_zero() {
            dispatch(self.pending);
            self.pending = Duration::ZERO;
            self.dispatches += 1;
        }
        self.transition_flush = false;
    }

    /// Schedules `game_dt` through the current rate. `max_pending` mirrors `Dynamics`'s
    /// `MAX_STEPS_PER_UPDATE` clamp: excess wall time is reported, never queued without bound.
    pub fn dispatch(
        &mut self,
        game_dt: Duration,
        max_pending: Duration,
        mut dispatch: impl FnMut(Duration),
    ) {
        if self.transition_flush {
            if !self.pending.is_zero() {
                dispatch(self.pending);
                self.pending = Duration::ZERO;
                self.dispatches += 1;
            }
            self.transition_flush = false;
        }
        if self.rate == PhysicsRate::Stable {
            self.dispatches += 1;
            dispatch(game_dt);
            return;
        }
        let interval = self.rate.interval(max_pending);
        let cap = max_pending.max(interval);
        let accepted = game_dt.min(cap);
        self.dropped = self
            .dropped
            .saturating_add(game_dt.saturating_sub(accepted));
        self.pending = self.pending.saturating_add(accepted);

        let mut emitted = 0;
        while self.pending >= interval {
            if emitted == MAX_DISPATCHES_PER_UPDATE {
                // Flush the remainder rather than leave an unbounded queue behind. A delayed
                // frame can already be clamped by `max_pending`, so this slice stays bounded.
                dispatch(self.pending);
                self.pending = Duration::ZERO;
                self.dispatches += 1;
                break;
            }
            self.pending -= interval;
            dispatch(interval);
            self.dispatches += 1;
            emitted += 1;
        }
        if emitted == 0 && self.pending == Duration::ZERO {
            self.skipped += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(rate: PhysicsRate, count: usize, dt: Duration, cap: Duration) -> Vec<Duration> {
        let mut gate = PhysicsRateGate::new(rate);
        let mut out = Vec::new();
        for _ in 0..count {
            gate.dispatch(dt, cap, |slice| out.push(slice));
        }
        out
    }

    #[test]
    fn stable_rate_passes_each_game_frame_unchanged() {
        let dt = Duration::from_nanos(16_666_666);
        let slices = frames(PhysicsRate::Stable, 60, dt, Duration::from_secs(1));
        assert_eq!(slices.len(), 60);
        assert!(slices.iter().all(|&slice| slice == dt));
        assert_eq!(slices.iter().copied().sum::<Duration>(), dt * 60);
    }

    #[test]
    fn hz30_groups_frames_without_losing_time() {
        let dt = Duration::from_nanos(16_666_666);
        let mut gate = PhysicsRateGate::new(PhysicsRate::Hz30);
        let mut slices = Vec::new();
        for _ in 0..60 {
            gate.dispatch(dt, Duration::from_millis(80), |slice| slices.push(slice));
        }
        // 60 * 16_666_666 ns is 40 ns short of a second, so the last 30 Hz slice is fractional.
        assert_eq!(slices.len(), 29);
        assert!(slices.iter().all(|&slice| slice == HZ_30));
        assert!(gate.pending() > Duration::ZERO);
        gate.flush(|slice| slices.push(slice));
        assert_eq!(slices.len(), 30);
        assert!(slices[..29].iter().all(|&slice| slice == HZ_30));
        assert_eq!(slices.into_iter().sum::<Duration>(), dt * 60);
    }

    #[test]
    fn hz128_splits_frames_and_keeps_dispatch_count_bounded() {
        let dt = Duration::from_nanos(16_666_666);
        let cap = Duration::from_millis(80);
        let mut gate = PhysicsRateGate::new(PhysicsRate::Hz128);
        let mut slices = Vec::new();
        let mut per_frame = Vec::new();
        for _ in 0..60 {
            let before = slices.len();
            gate.dispatch(dt, cap, |slice| slices.push(slice));
            per_frame.push(slices.len() - before);
        }
        assert!(per_frame.iter().all(|&n| n <= MAX_DISPATCHES_PER_UPDATE));
        // One second at 128 Hz needs 128 slices; 60 game frames are 40 ns short of a second.
        assert_eq!(slices.len(), 127, "{}", slices.len());
        assert!(slices.iter().all(|&slice| slice == HZ_128));
        gate.flush(|slice| slices.push(slice));
        assert_eq!(slices.into_iter().sum::<Duration>(), dt * 60);
    }

    #[test]
    fn flush_preserves_the_fractional_remainder() {
        let mut gate = PhysicsRateGate::new(PhysicsRate::Hz30);
        let dt = Duration::from_millis(10);
        let mut total = Duration::ZERO;
        for _ in 0..200 {
            gate.dispatch(dt, Duration::from_millis(80), |slice| total += slice);
        }
        gate.flush(|slice| total += slice);
        assert_eq!(total, dt * 200);
        assert_eq!(gate.pending(), Duration::ZERO);
    }

    #[test]
    fn delayed_frame_is_clamped_and_the_excess_is_reported() {
        let mut gate = PhysicsRateGate::new(PhysicsRate::Hz30);
        let mut total = Duration::ZERO;
        gate.dispatch(Duration::from_secs(1), Duration::from_millis(80), |slice| {
            total += slice
        });
        assert_eq!(total + gate.pending(), Duration::from_millis(80));
        assert_eq!(
            gate.dropped_time(),
            Duration::from_secs(1) - Duration::from_millis(80)
        );
        assert!(gate.dispatch_count() as usize <= MAX_DISPATCHES_PER_UPDATE);
    }

    #[test]
    fn default_policy_is_disabled_and_keeps_the_stable_path() {
        let mut policy = PhysicsPolicy::new(PhysicsPolicyConfig::default());
        let decision = policy.update(
            PhysicsLoad {
                awake: 500,
                step_cost: Duration::from_millis(3),
                ..Default::default()
            },
            Duration::from_secs(2),
        );
        assert_eq!(
            decision,
            PhysicsDecision {
                rate: PhysicsRate::Stable,
                backend: PhysicsBackend::Sequential,
                changed: false,
                reason: PhysicsDecisionReason::Disabled,
            }
        );
    }

    #[test]
    fn cooldown_and_hysteresis_prevent_rapid_flapping() {
        let config = PhysicsPolicyConfig {
            enabled: true,
            auto_rate: true,
            auto_backend: true,
            decision_window: Duration::from_millis(100),
            cooldown: Duration::from_millis(400),
            ..Default::default()
        };
        let mut policy = PhysicsPolicy::new(config);
        let heavy = PhysicsLoad {
            awake: 100,
            step_cost: Duration::from_micros(300),
            ..Default::default()
        };
        let medium = PhysicsLoad {
            awake: 24,
            step_cost: Duration::from_micros(100),
            ..Default::default()
        };
        let first = policy.update(heavy, Duration::from_millis(100));
        assert!(first.changed);
        assert_eq!(first.rate, PhysicsRate::Hz30);
        assert_eq!(first.backend, PhysicsBackend::Parallel);

        let inside_cooldown = policy.update(medium, Duration::from_millis(100));
        assert!(!inside_cooldown.changed);
        assert_eq!(inside_cooldown.reason, PhysicsDecisionReason::Cooldown);
        assert_eq!(inside_cooldown.rate, PhysicsRate::Hz30);

        // The EMA has to fall below the heavy exit threshold before the middle rate is chosen.
        let mut balanced = inside_cooldown;
        for _ in 0..8 {
            balanced = policy.update(medium, Duration::from_millis(100));
        }
        assert!(balanced.changed);
        assert_eq!(balanced.rate, PhysicsRate::Hz60);
        assert_eq!(balanced.backend, PhysicsBackend::Sequential);
        assert_eq!(balanced.reason, PhysicsDecisionReason::Balanced);
    }

    #[test]
    fn fixed_rate_backend_uses_hysteresis_and_counts_every_step_toward_cooldown() {
        let mut policy = PhysicsPolicy::new(PhysicsPolicyConfig {
            enabled: true,
            auto_backend: true,
            decision_window: Duration::from_millis(100),
            cooldown: Duration::from_millis(200),
            ..Default::default()
        });
        let heavy = PhysicsLoad {
            awake: 64,
            ..PhysicsLoad::default()
        };
        assert_eq!(
            policy.update(heavy, Duration::from_millis(100)).backend,
            PhysicsBackend::Parallel
        );
        let held = PhysicsLoad {
            awake: 48,
            ..PhysicsLoad::default()
        };
        for _ in 0..4 {
            assert_eq!(
                policy.update(held, Duration::from_millis(50)).backend,
                PhysicsBackend::Parallel
            );
        }
        let light = PhysicsLoad::default();
        assert_eq!(
            policy.update(light, Duration::from_millis(50)).backend,
            PhysicsBackend::Parallel
        );
        let final_decision = policy.update(light, Duration::from_millis(50));
        assert_eq!(final_decision.backend, PhysicsBackend::Sequential);
        assert_eq!(final_decision.rate, PhysicsRate::Stable);
    }

    #[test]
    fn a_heavy_first_snapshot_skips_the_decision_window() {
        // The scene spawns 200 bodies on its first frame. Waiting for the 250 ms window would
        // run ~12 heavy steps on the sequential backend for no reason.
        let config = PhysicsPolicyConfig {
            enabled: true,
            auto_backend: true,
            decision_window: Duration::from_millis(250),
            ..Default::default()
        };
        let mut policy = PhysicsPolicy::new(config);
        let heavy = PhysicsLoad {
            awake: 200,
            ..Default::default()
        };
        let decision = policy.update(heavy, Duration::from_millis(1));
        assert_eq!(decision.backend, PhysicsBackend::Parallel);
        assert!(decision.changed);

        // One cheap snapshot does not re-arm the skip: the samples now exist, so the normal
        // decision window and cooldown apply again.
        let mut policy = PhysicsPolicy::new(config);
        let light = PhysicsLoad {
            awake: 2,
            step_cost: Duration::from_micros(10),
            ..Default::default()
        };
        assert_eq!(
            policy.update(light, Duration::from_millis(1)).reason,
            PhysicsDecisionReason::Collecting
        );
        // A cheap first sample also records a sequential cost, so the immediate path is off even
        // for a heavy snapshot until the window elapses.
        let held = policy.update(heavy, Duration::from_millis(10));
        assert_eq!(held.backend, PhysicsBackend::Sequential);
        assert_eq!(held.reason, PhysicsDecisionReason::Collecting);
    }

    #[test]
    fn light_load_is_entered_only_after_the_window_and_left_with_hysteresis() {
        let config = PhysicsPolicyConfig {
            enabled: true,
            auto_rate: true,
            decision_window: Duration::from_millis(100),
            ..Default::default()
        };
        let mut policy = PhysicsPolicy::new(config);
        let light = PhysicsLoad {
            awake: 2,
            step_cost: Duration::from_micros(10),
            ..Default::default()
        };
        assert_eq!(
            policy.update(light, Duration::from_millis(10)),
            PhysicsDecision {
                rate: PhysicsRate::Stable,
                backend: PhysicsBackend::Sequential,
                changed: false,
                reason: PhysicsDecisionReason::Collecting,
            }
        );
        let boost = policy.update(light, Duration::from_millis(100));
        assert_eq!(boost.rate, PhysicsRate::Hz128);
        assert!(boost.changed);

        // Between light_cost and light_exit_cost: hysteresis keeps the boosted cadence.
        let between = PhysicsLoad {
            awake: 4,
            step_cost: Duration::from_micros(75),
            ..Default::default()
        };
        let held = policy.update(between, Duration::from_millis(600));
        assert_eq!(held.rate, PhysicsRate::Hz128);
        assert!(!held.changed);

        let above_exit = PhysicsLoad {
            awake: 4,
            step_cost: Duration::from_micros(150),
            ..Default::default()
        };
        let mut left = held;
        for _ in 0..4 {
            left = policy.update(above_exit, Duration::from_millis(100));
        }
        assert_eq!(left.rate, PhysicsRate::Hz60);
        assert!(left.changed);
    }

    #[test]
    fn constrained_load_forces_the_stable_path_immediately() {
        let config = PhysicsPolicyConfig {
            enabled: true,
            auto_rate: true,
            auto_backend: true,
            decision_window: Duration::from_secs(10),
            cooldown: Duration::from_secs(10),
            ..Default::default()
        };
        let mut policy = PhysicsPolicy::new(config);
        let heavy = PhysicsLoad {
            awake: 100,
            step_cost: Duration::from_micros(300),
            ..Default::default()
        };
        assert_eq!(
            policy.update(heavy, Duration::from_secs(10)).rate,
            PhysicsRate::Hz30
        );

        for constrained in [
            PhysicsLoad { ccd: 1, ..heavy },
            PhysicsLoad {
                moving_kinematic: 1,
                ..heavy
            },
            PhysicsLoad {
                moving_chambers: 1,
                ..heavy
            },
        ] {
            let decision = policy.update(constrained, Duration::ZERO);
            assert_eq!(decision.rate, PhysicsRate::Stable);
            assert_eq!(decision.backend, PhysicsBackend::Sequential);
            assert_eq!(decision.reason, PhysicsDecisionReason::Constrained);
        }
    }

    #[test]
    fn policy_recovers_after_a_peak_without_overshooting() {
        let config = PhysicsPolicyConfig {
            enabled: true,
            auto_rate: true,
            auto_backend: true,
            decision_window: Duration::from_millis(100),
            cooldown: Duration::from_millis(100),
            ..Default::default()
        };
        let mut policy = PhysicsPolicy::new(config);
        let peak = PhysicsLoad {
            awake: 200,
            step_cost: Duration::from_micros(900),
            ..Default::default()
        };
        let decayed = PhysicsLoad {
            awake: 20,
            step_cost: Duration::from_micros(110),
            ..Default::default()
        };
        assert_eq!(
            policy.update(peak, Duration::from_millis(100)).rate,
            PhysicsRate::Hz30
        );
        // The EMA keeps the heavy state for several windows after the load has dropped.
        let held = policy.update(decayed, Duration::from_millis(200));
        assert_eq!(held.rate, PhysicsRate::Hz30);
        let mut recovered = held;
        let mut saw_change = false;
        for _ in 0..20 {
            recovered = policy.update(decayed, Duration::from_millis(200));
            saw_change |= recovered.changed;
        }
        assert!(saw_change);
        assert_eq!(recovered.rate, PhysicsRate::Hz60);
        assert_eq!(recovered.backend, PhysicsBackend::Sequential);
    }

    const CAP: Duration = Duration::from_millis(80);

    #[test]
    fn virtual_clock_accounting_over_one_day_and_week() {
        let horizons = [
            ("1h", Duration::from_secs(3_600)),
            ("24h", Duration::from_secs(86_400)),
            ("168h", Duration::from_secs(604_800)),
        ];
        let frame = Duration::from_secs(1);
        for rate in [
            PhysicsRate::Stable,
            PhysicsRate::Hz30,
            PhysicsRate::Hz60,
            PhysicsRate::Hz128,
        ] {
            for &(name, horizon) in &horizons {
                let mut gate = PhysicsRateGate::new(rate);
                let mut dispatched = Duration::ZERO;
                let frames = horizon.as_secs();
                for _ in 0..frames {
                    gate.dispatch(frame, CAP, |slice| dispatched += slice);
                    assert!(
                        gate.pending() <= CAP,
                        "{rate:?} {name}: pending {:?}",
                        gate.pending()
                    );
                }
                gate.flush(|slice| dispatched += slice);
                assert_eq!(
                    dispatched + gate.dropped_time(),
                    horizon,
                    "{rate:?} {name}: time was lost"
                );
                assert_eq!(gate.pending(), Duration::ZERO);
                let expected_dropped = if rate == PhysicsRate::Stable {
                    Duration::ZERO
                } else {
                    (frame - CAP) * frames as u32
                };
                assert_eq!(gate.dropped_time(), expected_dropped);
            }
        }
    }

    #[test]
    fn a_rate_change_flushes_the_old_remainder_before_the_new_cadence() {
        let mut gate = PhysicsRateGate::new(PhysicsRate::Hz30);
        gate.dispatch(Duration::from_millis(10), CAP, |_| {});
        gate.dispatch(Duration::from_millis(10), CAP, |_| {});
        assert_eq!(gate.pending(), Duration::from_millis(20));

        let mut slices = Vec::new();
        gate.set_rate(PhysicsRate::Hz60);
        gate.dispatch(Duration::from_millis(10), CAP, |slice| slices.push(slice));
        assert_eq!(slices, [Duration::from_millis(20)]);
        assert_eq!(gate.pending(), Duration::from_millis(10));

        gate.dispatch(Duration::from_millis(10), CAP, |slice| slices.push(slice));
        assert_eq!(slices[1], HZ_60);
        assert_eq!(gate.pending(), Duration::from_nanos(3_333_334));
    }

    #[test]
    fn returning_to_stable_flushes_stale_pending_time() {
        let mut gate = PhysicsRateGate::new(PhysicsRate::Hz30);
        gate.dispatch(Duration::from_millis(20), CAP, |_| {});
        let mut slices = Vec::new();
        gate.set_rate(PhysicsRate::Stable);
        gate.dispatch(Duration::from_millis(5), CAP, |slice| slices.push(slice));
        assert_eq!(
            slices,
            [Duration::from_millis(20), Duration::from_millis(5)]
        );
        assert_eq!(gate.pending(), Duration::ZERO);
        assert_eq!(gate.rate(), PhysicsRate::Stable);
    }

    #[test]
    fn a_static_kinematic_body_does_not_lock_the_policy() {
        let load = PhysicsLoad {
            kinematic: 1,
            awake: 2,
            step_cost: Duration::from_micros(10),
            ..Default::default()
        };
        assert!(!load.constrained());
        assert!(!load.requires_stable_rate());
        assert!(!load.requires_sequential_backend());

        let mut policy = PhysicsPolicy::new(PhysicsPolicyConfig {
            enabled: true,
            auto_rate: true,
            decision_window: Duration::ZERO,
            ..Default::default()
        });
        assert_eq!(policy.update(load, Duration::ZERO).rate, PhysicsRate::Hz128);
    }

    #[test]
    fn zero_cpu_budget_forces_the_safe_path_and_recovery_needs_a_real_budget() {
        let config = PhysicsPolicyConfig {
            enabled: true,
            auto_rate: true,
            auto_backend: true,
            decision_window: Duration::ZERO,
            cooldown: Duration::ZERO,
            ..Default::default()
        };
        let mut policy = PhysicsPolicy::new(config);
        let heavy = || PhysicsLoad {
            awake: 100,
            step_cost: Duration::from_micros(300),
            ..Default::default()
        };
        assert_eq!(
            policy.update(heavy(), Duration::ZERO).rate,
            PhysicsRate::Hz30
        );

        let starved = PhysicsLoad {
            cpu_budget: Duration::ZERO,
            ..heavy()
        };
        let decision = policy.update(starved, Duration::ZERO);
        assert_eq!(decision.rate, PhysicsRate::Stable);
        assert_eq!(decision.backend, PhysicsBackend::Sequential);
        assert_eq!(decision.reason, PhysicsDecisionReason::CpuBudgetExhausted);

        let restored = policy.update(heavy(), Duration::ZERO);
        assert_eq!(restored.rate, PhysicsRate::Hz30);
        assert_eq!(restored.backend, PhysicsBackend::Parallel);
    }

    #[test]
    fn a_budget_below_the_measured_step_cost_blocks_parallel() {
        let mut policy = PhysicsPolicy::new(PhysicsPolicyConfig {
            enabled: true,
            auto_rate: true,
            auto_backend: true,
            decision_window: Duration::ZERO,
            cooldown: Duration::ZERO,
            ..Default::default()
        });
        let heavy = PhysicsLoad {
            awake: 100,
            step_cost: Duration::from_micros(300),
            ..Default::default()
        };
        assert_eq!(
            policy.update(heavy, Duration::ZERO).backend,
            PhysicsBackend::Parallel
        );
        let limited = PhysicsLoad {
            cpu_budget: Duration::from_micros(150),
            ..heavy
        };
        let decision = policy.update(limited, Duration::ZERO);
        assert_eq!(decision.backend, PhysicsBackend::Sequential);
        assert_eq!(decision.reason, PhysicsDecisionReason::BudgetExceeded);
    }

    #[test]
    fn budget_uses_the_cost_of_the_backend_that_ran() {
        let mut policy = PhysicsPolicy::new(PhysicsPolicyConfig {
            enabled: true,
            auto_backend: true,
            decision_window: Duration::ZERO,
            cooldown: Duration::ZERO,
            ..Default::default()
        });
        let heavy = PhysicsLoad {
            awake: 100,
            step_cost: Duration::from_micros(300),
            ..Default::default()
        };
        assert_eq!(
            policy.update(heavy, Duration::ZERO).backend,
            PhysicsBackend::Parallel
        );

        // The sequential EMA stays cheap; only the parallel sample is over budget.
        let expensive_parallel = PhysicsLoad {
            backend: PhysicsBackend::Parallel,
            step_cost: Duration::from_millis(17),
            cpu_budget: Duration::from_millis(10),
            ..heavy
        };
        let decision = policy.update(expensive_parallel, Duration::ZERO);
        assert_eq!(decision.backend, PhysicsBackend::Sequential);
        assert_eq!(decision.reason, PhysicsDecisionReason::BudgetExceeded);
    }

    #[test]
    fn a_parallel_tail_overrun_arms_backoff_before_the_ema_exceeds_budget() {
        let mut policy = PhysicsPolicy::new(PhysicsPolicyConfig {
            enabled: true,
            auto_backend: true,
            backend: PhysicsBackend::Parallel,
            ..Default::default()
        });
        let load = PhysicsLoad {
            awake: 80,
            backend: PhysicsBackend::Parallel,
            step_cost: Duration::from_micros(90),
            cpu_budget: Duration::from_millis(1),
            ..Default::default()
        };
        let step = Duration::from_millis(20);
        policy.update(load, step);
        let overrun = policy.update(
            PhysicsLoad {
                step_cost: Duration::from_millis(2),
                ..load
            },
            step,
        );
        assert!(policy.cost_stats().parallel < load.cpu_budget);
        assert_eq!(overrun.backend, PhysicsBackend::Sequential);
        assert_eq!(overrun.reason, PhysicsDecisionReason::BudgetExceeded);
        let held = policy.update(
            PhysicsLoad {
                backend: PhysicsBackend::Sequential,
                ..load
            },
            step,
        );
        assert_eq!(held.backend, PhysicsBackend::Sequential);
        assert_eq!(held.reason, PhysicsDecisionReason::ParallelSlower);
    }

    #[test]
    fn measured_parallel_regression_holds_the_sequential_backend() {
        let step = Duration::from_millis(20);
        let mut policy = PhysicsPolicy::new(PhysicsPolicyConfig {
            enabled: true,
            auto_backend: true,
            decision_window: step * MIN_COMPARISON_SAMPLES as u32,
            cooldown: Duration::ZERO,
            parallel_slowdown_percent: 15,
            parallel_backoff: Duration::from_millis(100),
            ..Default::default()
        });
        let sequential = PhysicsLoad {
            awake: 100,
            backend: PhysicsBackend::Sequential,
            step_cost: Duration::from_millis(5),
            ..Default::default()
        };
        for _ in 1..MIN_COMPARISON_SAMPLES {
            assert_eq!(
                policy.update(sequential, step).backend,
                PhysicsBackend::Sequential
            );
        }
        assert_eq!(
            policy.update(sequential, step).backend,
            PhysicsBackend::Parallel
        );

        let slow_parallel = PhysicsLoad {
            backend: PhysicsBackend::Parallel,
            step_cost: Duration::from_millis(17),
            ..sequential
        };
        let mut decision = PhysicsDecision::default();
        for _ in 0..MIN_COMPARISON_SAMPLES {
            decision = policy.update(slow_parallel, Duration::ZERO);
        }
        assert_eq!(decision.backend, PhysicsBackend::Sequential);
        assert_eq!(decision.reason, PhysicsDecisionReason::ParallelSlower);

        let stats = policy.cost_stats();
        assert!(stats.parallel > stats.sequential);
        assert_eq!(stats.parallel_samples, MIN_COMPARISON_SAMPLES);

        // A stale slow history must not re-arm the hold while sequential is running.
        let held = policy.update(sequential, Duration::ZERO);
        assert_eq!(held.backend, PhysicsBackend::Sequential);
        assert_eq!(held.reason, PhysicsDecisionReason::ParallelSlower);
    }

    #[test]
    fn regression_backoff_allows_one_probe_and_rearms_on_a_fresh_slow_sample() {
        let step = Duration::from_millis(20);
        let mut policy = PhysicsPolicy::new(PhysicsPolicyConfig {
            enabled: true,
            auto_backend: true,
            decision_window: step * MIN_COMPARISON_SAMPLES as u32,
            cooldown: Duration::ZERO,
            parallel_backoff: Duration::from_millis(100),
            ..Default::default()
        });
        let sequential = PhysicsLoad {
            awake: 100,
            backend: PhysicsBackend::Sequential,
            step_cost: Duration::from_millis(5),
            ..Default::default()
        };
        let slow_parallel = PhysicsLoad {
            backend: PhysicsBackend::Parallel,
            step_cost: Duration::from_millis(17),
            ..sequential
        };
        for _ in 1..MIN_COMPARISON_SAMPLES {
            assert_eq!(
                policy.update(sequential, step).backend,
                PhysicsBackend::Sequential
            );
        }
        assert_eq!(
            policy.update(sequential, step).backend,
            PhysicsBackend::Parallel
        );
        for _ in 0..MIN_COMPARISON_SAMPLES {
            policy.update(slow_parallel, Duration::ZERO);
        }

        let held = policy.update(sequential, Duration::ZERO);
        assert_eq!(held.backend, PhysicsBackend::Sequential);
        let probe = policy.update(sequential, Duration::from_millis(100));
        assert_eq!(probe.backend, PhysicsBackend::Parallel);
        let rearmed = policy.update(slow_parallel, Duration::ZERO);
        assert_eq!(rearmed.backend, PhysicsBackend::Sequential);
        assert_eq!(rearmed.reason, PhysicsDecisionReason::ParallelSlower);
    }

    #[test]
    fn identical_policy_histories_produce_identical_decisions() {
        let config = PhysicsPolicyConfig {
            enabled: true,
            auto_rate: true,
            auto_backend: true,
            decision_window: Duration::from_millis(10),
            ..Default::default()
        };
        let mut left = PhysicsPolicy::new(config);
        let mut right = PhysicsPolicy::new(config);
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..200 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let load = PhysicsLoad {
                awake: (state % 130) as usize,
                step_cost: Duration::from_micros(20 + state % 400),
                ..Default::default()
            };
            assert_eq!(
                left.update(load, Duration::from_millis(10)),
                right.update(load, Duration::from_millis(10))
            );
        }
    }

    #[test]
    fn randomized_rate_gate_sequences_never_lose_time() {
        let rates = [
            PhysicsRate::Stable,
            PhysicsRate::Hz30,
            PhysicsRate::Hz60,
            PhysicsRate::Hz128,
        ];
        let mut gate = PhysicsRateGate::new(PhysicsRate::Stable);
        let mut requested = Duration::ZERO;
        let mut dispatched = Duration::ZERO;
        let mut state = 0x243f_6a88_85a3_08d3u64;
        for frame in 0..1_500 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let dt = Duration::from_nanos(1_000_000 + state % 120_000_000);
            requested += dt;
            if frame % 37 == 0 {
                gate.set_rate(rates[(frame / 37) % rates.len()]);
            }
            gate.dispatch(dt, CAP, |slice| dispatched += slice);
            assert!(gate.pending() <= CAP);
        }
        gate.flush(|slice| dispatched += slice);
        assert_eq!(dispatched + gate.pending() + gate.dropped_time(), requested);
        assert_eq!(gate.pending(), Duration::ZERO);
    }
}
