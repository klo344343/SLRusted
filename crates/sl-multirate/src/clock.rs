//! Independent per-system clocks with fixed timesteps, bounded catch-up and metrics.
//!
//! A clock does not execute work. It only reports the ordered deadlines at which a system is
//! allowed to run. Deadlines are derived from an absolute `(anchor, tick, rate)` triple with
//! integer arithmetic, so a long run never accumulates rounding error.

use std::fmt;
use std::num::NonZeroU32;
use std::time::Duration;

use crate::time::Timestamp;

pub const NANOS_PER_SECOND: u128 = 1_000_000_000;

/// Identifies one registered subsystem clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SystemId(u16);

impl SystemId {
    /// Reserved for timer fires; timers do not need a registered system.
    pub const TIMERS: Self = Self(u16::MAX);

    pub const fn new(id: u16) -> Self {
        Self(id)
    }

    pub const fn get(self) -> u16 {
        self.0
    }
}

/// Which time scale drives a clock. Wall time never slows down in idle mode; network time is
/// the unscaled `NetworkTime.localTime` transport clock used by the send tick; simulation time
/// follows `IdleMode`'s 0.01 scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ClockDomain {
    Wall,
    Network,
    Simulation,
}

impl ClockDomain {
    pub const fn rank(self) -> u8 {
        match self {
            Self::Wall => 0,
            Self::Network => 1,
            Self::Simulation => 2,
        }
    }
}

/// Target frequency of a clock. Bounded to keep deadline arithmetic predictable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rate(NonZeroU32);

impl Rate {
    pub const MAX_HZ: u32 = 1_000;

    pub fn new(hz: u32) -> Option<Self> {
        if hz == 0 || hz > Self::MAX_HZ {
            return None;
        }
        NonZeroU32::new(hz).map(Self)
    }

    pub const fn hz(self) -> u32 {
        self.0.get()
    }

    pub fn period_ns(self) -> u128 {
        NANOS_PER_SECOND / u128::from(self.hz())
    }

    /// Legacy gate uses `Duration::from_secs_f64(1.0 / tickrate)`, which rounds differently
    /// from the exact rational grid. Preserving it keeps compatibility mode byte-for-byte
    /// equivalent to the current `IdleMode::gameplay_due`.
    pub fn legacy_period(self) -> Duration {
        Duration::from_secs_f64(1.0 / f64::from(self.hz()))
    }
}

/// Maximum number of fixed steps issued in one poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatchUp {
    max_steps: u16,
}

impl CatchUp {
    pub const fn new(max_steps: u16) -> Self {
        Self {
            max_steps: if max_steps == 0 { 1 } else { max_steps },
        }
    }

    pub const fn max_steps(self) -> usize {
        self.max_steps as usize
    }
}

/// How a system is woken on its selected clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schedule {
    /// Exact fixed grid with bounded catch-up. Missing steps are deferred, never skipped.
    Fixed {
        domain: ClockDomain,
        rate: Rate,
        catch_up: CatchUp,
    },
    /// Previous sequential gate: one step at most, `next = now + interval`, no catch-up.
    Legacy { domain: ClockDomain, rate: Rate },
    /// Phase-preserving gate: one step at most, the next deadline keeps the original phase.
    /// This is the contract of `IdleMode::gameplay_due` outside idle mode and of Mirror's
    /// `NetworkServer.broadcast` send tick.
    PhaseLocked { domain: ClockDomain, rate: Rate },
    /// Runs only when an event is pushed; polling never generates work for it.
    EventDriven { domain: ClockDomain },
    /// One step per poll, reproducing a legacy `tickrate == -1` gate with no timing grid.
    Always { domain: ClockDomain },
}

impl Schedule {
    pub const fn domain(&self) -> ClockDomain {
        match self {
            Self::Fixed { domain, .. }
            | Self::Legacy { domain, .. }
            | Self::PhaseLocked { domain, .. }
            | Self::EventDriven { domain }
            | Self::Always { domain } => *domain,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimerId(u64);

impl TimerId {
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Why a system was woken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DueReason {
    FixedStep {
        /// Integer ceiling of the ideal deadline on the clock's grid.
        deadline: Timestamp,
        /// Monotonic 1-based step number of this clock.
        step: u64,
    },
    Event {
        /// Insertion sequence of the event in the event queue.
        event_seq: u128,
        /// Opaque payload supplied by the caller; the scheduler never interprets it.
        payload: u64,
    },
    Timer {
        timer: TimerId,
        due: Timestamp,
        late_ns: u128,
    },
}

/// One ordered unit of due work. The caller applies it on the owner thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Due {
    pub system: SystemId,
    pub domain: ClockDomain,
    /// Deadline (fixed/timer) or arrival (event) on `domain`'s time scale.
    pub order_time: Timestamp,
    /// Stable tie-break assigned by the scheduler; earlier registration/insertion wins.
    pub order_seq: u128,
    /// Simulation time sampled when the work was issued.
    pub sim_time: Timestamp,
    pub reason: DueReason,
}

impl Due {
    /// Wall, network and simulation times are separate scales and are never compared directly.
    pub(crate) fn sort_key(&self) -> (u8, u128, u128, u16) {
        (
            self.domain.rank(),
            self.order_time.as_nanos(),
            self.order_seq,
            self.system.get(),
        )
    }
}

/// Independent metrics per clock. `actual_hz` is the average since construction or the last
/// [`SystemClock::reset_metrics`] call, measured on the clock's own time scale.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ClockMetrics {
    pub target_hz: f64,
    pub actual_hz: f64,
    /// Deadlines that elapsed without being issued in the poll where they became due.
    pub missed_deadlines: u64,
    /// Issued steps whose deadline was already in the past.
    pub late_deliveries: u64,
    /// Fixed steps still waiting for a future poll. A counter, not a queue.
    pub backlog: u64,
    /// Cumulative newly-deferred deadlines; equal to the lifetime sum of backlog increments.
    pub deferred_steps: u64,
    /// Cumulative resyncs of this clock.
    pub resyncs: u64,
    /// Steps intentionally discarded by an explicit resync (round restart).
    pub dropped_steps: u64,
    pub delivered_steps: u64,
    /// Extra steps issued beyond the first one in a single poll.
    pub catch_up_steps: u64,
    pub total_scheduling_delay_ns: u128,
    pub max_scheduling_delay_ns: u128,
    /// Execution time reported by the integrator with `record_execution`.
    pub execution_time_ns: u128,
    /// Wall-minus-simulation lag for simulation clocks, zero for wall clocks.
    pub simulation_lag_ns: u128,
    pub frequency_changes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockError {
    EventDrivenHasNoRate,
    AlwaysHasNoRate,
}

impl fmt::Display for ClockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EventDrivenHasNoRate => write!(f, "event-driven clocks have no tick rate"),
            Self::AlwaysHasNoRate => write!(f, "always-on clocks have no tick rate"),
        }
    }
}

impl std::error::Error for ClockError {}

/// One subsystem's clock. No threads, no shared state, no unsafe code.
#[derive(Clone, Debug)]
pub struct SystemClock {
    id: SystemId,
    schedule: Schedule,
    active_rate: Option<Rate>,
    pending_rate: Option<Rate>,
    /// Fixed: immutable origin of the current grid. Legacy: next gate timestamp.
    anchor: Timestamp,
    last_deadline: Option<Timestamp>,
    /// Index on the current fixed grid. Reset when the rate is installed or on resync.
    tick: u64,
    total_ticks: u64,
    missed_deadlines: u64,
    late_deliveries: u64,
    deferred_steps: u64,
    dropped_steps: u64,
    catch_up_steps: u64,
    total_scheduling_delay_ns: u128,
    max_scheduling_delay_ns: u128,
    execution_time_ns: u128,
    /// Ideal step count observed at the previous poll, used to count new deferrals once.
    last_due_total: u128,
    frequency_changes: u64,
    window_start: Timestamp,
    window_ticks: u64,
    resyncs: u64,
    /// Domain time of the most recent poll, used by the no-argument `next_deadline`.
    last_now: Option<Timestamp>,
}

impl SystemClock {
    pub(crate) fn new(id: SystemId, schedule: Schedule, now: Timestamp) -> Self {
        let active_rate = match schedule {
            Schedule::Fixed { rate, .. }
            | Schedule::Legacy { rate, .. }
            | Schedule::PhaseLocked { rate, .. } => Some(rate),
            Schedule::EventDriven { .. } | Schedule::Always { .. } => None,
        };
        Self {
            id,
            schedule,
            active_rate,
            pending_rate: None,
            anchor: now,
            last_deadline: None,
            tick: 0,
            total_ticks: 0,
            missed_deadlines: 0,
            late_deliveries: 0,
            deferred_steps: 0,
            dropped_steps: 0,
            catch_up_steps: 0,
            total_scheduling_delay_ns: 0,
            max_scheduling_delay_ns: 0,
            execution_time_ns: 0,
            last_due_total: 0,
            frequency_changes: 0,
            window_start: now,
            window_ticks: 0,
            resyncs: 0,
            last_now: None,
        }
    }

    pub const fn id(&self) -> SystemId {
        self.id
    }

    pub const fn schedule(&self) -> Schedule {
        self.schedule
    }

    /// Change rate safely: the new rate is installed only at a step boundary, and never while
    /// earlier fixed steps are still backlogged.
    pub fn set_rate(&mut self, rate: Rate) -> Result<(), ClockError> {
        self.check_rate_change()?;
        if self.active_rate == Some(rate) {
            self.pending_rate = None;
        } else {
            self.pending_rate = Some(rate);
        }
        Ok(())
    }

    /// Legacy and phase-locked gates are re-armed from the moment of the change, matching
    /// `IdleMode::set_active`'s `next_gameplay_tick = Time.time`. Fixed clocks keep the safe
    /// boundary-deferred path.
    pub fn set_rate_at(&mut self, rate: Rate, now: Timestamp) -> Result<(), ClockError> {
        self.check_rate_change()?;
        if matches!(
            self.schedule,
            Schedule::Legacy { .. } | Schedule::PhaseLocked { .. }
        ) {
            self.active_rate = Some(rate);
            self.pending_rate = None;
            self.anchor = now;
            self.last_deadline = None;
            self.tick = 0;
            self.frequency_changes = self.frequency_changes.saturating_add(1);
            return Ok(());
        }
        self.set_rate(rate)
    }

    fn check_rate_change(&self) -> Result<(), ClockError> {
        match self.schedule {
            Schedule::EventDriven { .. } => Err(ClockError::EventDrivenHasNoRate),
            Schedule::Always { .. } => Err(ClockError::AlwaysHasNoRate),
            Schedule::Fixed { .. } | Schedule::Legacy { .. } | Schedule::PhaseLocked { .. } => {
                Ok(())
            }
        }
    }

    pub fn pending_rate(&self) -> Option<Rate> {
        self.pending_rate
    }

    /// Next deadline on this clock's time scale, using the most recently polled domain time.
    pub fn next_deadline(&self) -> Option<Timestamp> {
        self.next_deadline_at(self.last_now?)
    }

    /// Next deadline on this clock's time scale at an explicit domain timestamp.
    ///
    /// A deferred rate change is not applied here: the returned deadline always belongs to the
    /// rate that will actually issue the next step.
    pub fn next_deadline_at(&self, now: Timestamp) -> Option<Timestamp> {
        match self.schedule {
            Schedule::Fixed { .. } => {
                let active = self.active_rate?;
                if self.pending_rate.is_some() && self.backlog(now) == 0 {
                    let rate = self.pending_rate?;
                    let origin = now.max(self.last_deadline.unwrap_or(self.anchor));
                    return Some(
                        origin.saturating_add(Timestamp::from_nanos(Self::ceil_period_ns(rate))),
                    );
                }
                Some(self.deadline(self.tick.saturating_add(1), active))
            }
            Schedule::Legacy { .. } => Some(self.anchor),
            Schedule::PhaseLocked { .. } => Some(self.deadline(self.tick, self.active_rate?)),
            Schedule::Always { .. } => Some(now),
            Schedule::EventDriven { .. } => None,
        }
    }

    pub fn last_deadline(&self) -> Option<Timestamp> {
        self.last_deadline
    }

    /// Fixed steps waiting for a future poll. A counter, not a growing queue.
    pub fn backlog(&self, now: Timestamp) -> u64 {
        match self.schedule {
            Schedule::Fixed { .. } => {
                let rate = self.active_rate.expect("fixed clock always has a rate");
                Self::due_steps(now, self.anchor, rate)
                    .saturating_sub(u128::from(self.tick))
                    .min(u64::MAX as u128) as u64
            }
            Schedule::Legacy { .. }
            | Schedule::PhaseLocked { .. }
            | Schedule::EventDriven { .. }
            | Schedule::Always { .. } => 0,
        }
    }

    pub fn metrics(&self, now: Timestamp) -> ClockMetrics {
        let elapsed = now.as_nanos().saturating_sub(self.window_start.as_nanos());
        let actual_hz = if elapsed == 0 {
            0.0
        } else {
            self.window_ticks as f64 * NANOS_PER_SECOND as f64 / elapsed as f64
        };
        ClockMetrics {
            target_hz: self.active_rate.map_or(0.0, |rate| f64::from(rate.hz())),
            actual_hz,
            missed_deadlines: self.missed_deadlines,
            late_deliveries: self.late_deliveries,
            backlog: self.backlog(now),
            deferred_steps: self.deferred_steps,
            resyncs: self.resyncs,
            dropped_steps: self.dropped_steps,
            delivered_steps: self.total_ticks,
            catch_up_steps: self.catch_up_steps,
            total_scheduling_delay_ns: self.total_scheduling_delay_ns,
            max_scheduling_delay_ns: self.max_scheduling_delay_ns,
            execution_time_ns: self.execution_time_ns,
            simulation_lag_ns: 0,
            frequency_changes: self.frequency_changes,
        }
    }

    /// Explicitly re-anchors the grid at a safe boundary (round restart). Pending fixed steps
    /// are intentionally discarded and counted in `dropped_steps` and `missed_deadlines`; never
    /// call this from an ordinary frame.
    pub fn resync(&mut self, now: Timestamp) {
        // The discarded deadlines were already counted as `missed_deadlines` when they first
        // went overdue; counting them here again would double-report the same loss.
        let discarded = self.backlog(now);
        self.dropped_steps = self.dropped_steps.saturating_add(discarded);
        self.anchor = now;
        self.last_deadline = None;
        self.tick = 0;
        self.last_due_total = 0;
        self.pending_rate = None;
        self.resyncs = self.resyncs.saturating_add(1);
        self.window_start = now;
        self.window_ticks = 0;
        self.last_now = Some(now);
    }

    /// Records actual execution time reported by the owner thread. The clock only stores it;
    /// the integrator decides whether to shrink `CatchUp` budgets in response.
    pub fn record_execution(&mut self, elapsed: Duration) {
        self.execution_time_ns = self.execution_time_ns.saturating_add(elapsed.as_nanos());
    }

    pub fn reset_metrics(&mut self, now: Timestamp) {
        self.window_start = now;
        self.window_ticks = 0;
    }

    pub(crate) fn poll(
        &mut self,
        wall: Timestamp,
        network: Timestamp,
        sim: Timestamp,
        sequence: &mut u128,
        out: &mut Vec<Due>,
    ) {
        let domain = self.schedule.domain();
        let now = Self::domain_now(domain, wall, network, sim);
        self.last_now = Some(now);
        match self.schedule {
            Schedule::Fixed { catch_up, .. } => self.poll_fixed(now, sim, catch_up, sequence, out),
            Schedule::Legacy { .. } => self.poll_legacy(now, sim, sequence, out),
            Schedule::PhaseLocked { .. } => self.poll_phase_locked(now, sim, sequence, out),
            Schedule::Always { .. } => self.emit(
                out,
                sequence,
                sim,
                now,
                DueReason::FixedStep {
                    deadline: now,
                    step: self.total_ticks.saturating_add(1),
                },
            ),
            Schedule::EventDriven { .. } => {}
        }
        if !matches!(self.schedule, Schedule::Always { .. }) {
            return;
        }
        self.last_deadline = Some(now);
        self.tick = self.tick.saturating_add(1);
        self.total_ticks = self.total_ticks.saturating_add(1);
        self.window_ticks = self.window_ticks.saturating_add(1);
    }

    fn domain_now(
        domain: ClockDomain,
        wall: Timestamp,
        network: Timestamp,
        sim: Timestamp,
    ) -> Timestamp {
        match domain {
            ClockDomain::Wall => wall,
            ClockDomain::Network => network,
            ClockDomain::Simulation => sim,
        }
    }

    fn poll_fixed(
        &mut self,
        now: Timestamp,
        sim: Timestamp,
        catch_up: CatchUp,
        sequence: &mut u128,
        out: &mut Vec<Due>,
    ) {
        self.apply_pending_rate(now);
        let rate = self.active_rate.expect("fixed clock always has a rate");
        let due_total = Self::due_steps(now, self.anchor, rate);
        let mut issued = 0_u64;

        while (issued as usize) < catch_up.max_steps() && self.deadline_reached(now, rate) {
            let grid_step = self.tick.saturating_add(1);
            let deadline = self.deadline(grid_step, rate);
            let late_ns = now.as_nanos().saturating_sub(deadline.as_nanos());
            let step = self.total_ticks.saturating_add(1);
            self.emit(
                out,
                sequence,
                sim,
                deadline,
                DueReason::FixedStep { deadline, step },
            );
            self.last_deadline = Some(deadline);
            self.tick = grid_step;
            self.total_ticks = step;
            self.window_ticks = self.window_ticks.saturating_add(1);
            self.total_scheduling_delay_ns = self.total_scheduling_delay_ns.saturating_add(late_ns);
            self.max_scheduling_delay_ns = self.max_scheduling_delay_ns.max(late_ns);
            if late_ns > 0 {
                self.late_deliveries = self.late_deliveries.saturating_add(1);
            }
            issued += 1;
        }

        let newly_deferred = due_total
            .saturating_sub(self.last_due_total)
            .saturating_sub(u128::from(issued));
        self.last_due_total = due_total;
        if newly_deferred > 0 {
            let newly_deferred = newly_deferred.min(u64::MAX as u128) as u64;
            self.missed_deadlines = self.missed_deadlines.saturating_add(newly_deferred);
            self.deferred_steps = self.deferred_steps.saturating_add(newly_deferred);
        }
        self.catch_up_steps = self.catch_up_steps.saturating_add(issued.saturating_sub(1));
        if issued > 0 {
            self.apply_pending_rate(now);
        }
    }

    fn poll_legacy(
        &mut self,
        now: Timestamp,
        sim: Timestamp,
        sequence: &mut u128,
        out: &mut Vec<Due>,
    ) {
        if now < self.anchor {
            return;
        }
        let rate = self
            .pending_rate
            .or(self.active_rate)
            .expect("legacy clock has a rate");
        if self.pending_rate.is_some() {
            self.frequency_changes = self.frequency_changes.saturating_add(1);
        }
        let deadline = self.anchor;
        let step = self.total_ticks.saturating_add(1);
        self.emit(
            out,
            sequence,
            sim,
            deadline,
            DueReason::FixedStep { deadline, step },
        );
        self.last_deadline = Some(deadline);
        self.tick = self.tick.saturating_add(1);
        self.total_ticks = self.total_ticks.saturating_add(1);
        self.window_ticks = self.window_ticks.saturating_add(1);
        if now > deadline {
            self.late_deliveries = self.late_deliveries.saturating_add(1);
        }
        // The old gate anchors on the observation time, so skipped intervals are not replayed.
        self.anchor = now + rate.legacy_period();
        self.active_rate = Some(rate);
        self.pending_rate = None;
    }

    /// One coalesced update per poll. The next deadline still comes from the exact rate grid.
    /// The owner integrates elapsed gameplay time and owns independent mandatory fixed steps.
    fn poll_phase_locked(
        &mut self,
        now: Timestamp,
        sim: Timestamp,
        sequence: &mut u128,
        out: &mut Vec<Due>,
    ) {
        let active_rate = self.active_rate.expect("phase-locked clock has a rate");
        let deadline = self.deadline(self.tick, active_rate);
        if now < deadline {
            return;
        }
        let rate = if let Some(rate) = self.pending_rate.take() {
            self.active_rate = Some(rate);
            self.anchor = deadline;
            self.tick = 0;
            self.frequency_changes = self.frequency_changes.saturating_add(1);
            rate
        } else {
            active_rate
        };
        let last_due = Self::due_steps(now, self.anchor, rate).min(u128::from(u64::MAX)) as u64;
        self.missed_deadlines = self
            .missed_deadlines
            .saturating_add(last_due.saturating_sub(self.tick));
        self.tick = last_due.saturating_add(1);
        let step = self.total_ticks.saturating_add(1);
        self.emit(
            out,
            sequence,
            sim,
            deadline,
            DueReason::FixedStep { deadline, step },
        );
        self.last_deadline = Some(deadline);
        self.total_ticks = step;
        self.window_ticks = self.window_ticks.saturating_add(1);
        if now > deadline {
            self.late_deliveries = self.late_deliveries.saturating_add(1);
        }
    }

    fn apply_pending_rate(&mut self, now: Timestamp) {
        let Some(rate) = self.pending_rate else {
            return;
        };
        if self.backlog(now) != 0 {
            return;
        }
        // Start the new grid at the current domain time. All old-rate steps up to `now`
        // have already been issued, so reusing the old deadline as an origin would emit a
        // past-dated new-rate tick and look like a duplicate update.
        self.anchor = now;
        self.last_deadline = Some(now);
        self.tick = 0;
        self.last_due_total = 0;
        self.active_rate = Some(rate);
        self.pending_rate = None;
        self.frequency_changes = self.frequency_changes.saturating_add(1);
    }

    /// Number of ideal grid points that have elapsed on the current rate. Splitting seconds
    /// from the remainder avoids the saturating multiplication that a `u128::MAX` timestamp
    /// would otherwise turn into a false "always due" result.
    fn due_steps(now: Timestamp, anchor: Timestamp, rate: Rate) -> u128 {
        let elapsed = now.as_nanos().saturating_sub(anchor.as_nanos());
        let hz = u128::from(rate.hz());
        let seconds = elapsed / NANOS_PER_SECOND;
        let remainder = elapsed % NANOS_PER_SECOND;
        seconds
            .saturating_mul(hz)
            .saturating_add(remainder.saturating_mul(hz) / NANOS_PER_SECOND)
    }

    /// Exact integer grid test: tick `k` is due when `elapsed >= ceil(k * 1e9 / hz)`.
    fn deadline_reached(&self, now: Timestamp, rate: Rate) -> bool {
        if now < self.anchor {
            return false;
        }
        let elapsed = now.as_nanos() - self.anchor.as_nanos();
        elapsed >= Self::deadline_offset(self.tick.saturating_add(1), rate)
    }

    fn ceil_period_ns(rate: Rate) -> u128 {
        let nanos = NANOS_PER_SECOND;
        let hz = u128::from(rate.hz());
        nanos / hz + u128::from(!nanos.is_multiple_of(hz))
    }

    /// Ceiling of the ideal deadline, so the reported time is never earlier than the exact
    /// grid point at which the step became due.
    fn deadline_offset(step: u64, rate: Rate) -> u128 {
        let numerator = u128::from(step).saturating_mul(NANOS_PER_SECOND);
        let hz = u128::from(rate.hz());
        numerator.saturating_add(hz - 1) / hz
    }

    fn deadline(&self, step: u64, rate: Rate) -> Timestamp {
        Timestamp::from_nanos(
            self.anchor
                .as_nanos()
                .saturating_add(Self::deadline_offset(step, rate)),
        )
    }

    fn emit(
        &self,
        out: &mut Vec<Due>,
        sequence: &mut u128,
        sim: Timestamp,
        order_time: Timestamp,
        reason: DueReason,
    ) {
        out.push(Due {
            system: self.id,
            domain: self.schedule.domain(),
            order_time,
            order_seq: *sequence,
            sim_time: sim,
            reason,
        });
        *sequence = sequence.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(hz: u32, max_steps: u16) -> SystemClock {
        SystemClock::new(
            SystemId::new(1),
            Schedule::Fixed {
                domain: ClockDomain::Wall,
                rate: Rate::new(hz).unwrap(),
                catch_up: CatchUp::new(max_steps),
            },
            Timestamp::ZERO,
        )
    }

    #[test]
    fn rate_validation_rejects_zero_and_absurd_values() {
        assert!(Rate::new(0).is_none());
        assert!(Rate::new(Rate::MAX_HZ + 1).is_none());
        assert_eq!(Rate::new(255).unwrap().hz(), 255);
    }

    #[test]
    fn first_fixed_deadline_uses_exact_grid() {
        let mut clock = fixed(60, 4);
        let mut out = Vec::new();
        let mut sequence = 0;
        clock.poll(
            Timestamp::from_nanos(16_666_666),
            Timestamp::ZERO,
            Timestamp::ZERO,
            &mut sequence,
            &mut out,
        );
        assert!(out.is_empty());
        clock.poll(
            Timestamp::from_nanos(16_666_667),
            Timestamp::ZERO,
            Timestamp::ZERO,
            &mut sequence,
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].reason,
            DueReason::FixedStep {
                deadline: Timestamp::from_nanos(16_666_667),
                step: 1,
            }
        );
    }

    #[test]
    fn deadline_offset_matches_an_absolute_reference_for_week_scale_steps() {
        // The deadline is a pure function of `(step, rate)`, so a week-sized step number is as
        // exact as step 1. This catches any hidden accumulation in the grid arithmetic.
        for hz in [10_u32, 60, 144, 255] {
            let rate = Rate::new(hz).unwrap();
            for step in [1_u64, 86_400 * 10, 604_800 * 255, u64::MAX / 2] {
                let expected =
                    (u128::from(step) * NANOS_PER_SECOND + u128::from(hz) - 1) / u128::from(hz);
                assert_eq!(SystemClock::deadline_offset(step, rate), expected);
            }
        }
    }

    #[test]
    fn catch_up_is_bounded_and_backlog_is_a_counter() {
        let mut clock = fixed(100, 2);
        let mut out = Vec::new();
        let mut sequence = 0;
        clock.poll(
            Timestamp::from_duration(Duration::from_secs(1)),
            Timestamp::ZERO,
            Timestamp::ZERO,
            &mut sequence,
            &mut out,
        );
        assert_eq!(out.len(), 2);
        assert_eq!(
            clock.backlog(Timestamp::from_duration(Duration::from_secs(1))),
            98
        );
        out.clear();
        clock.poll(
            Timestamp::from_duration(Duration::from_secs(1)),
            Timestamp::ZERO,
            Timestamp::ZERO,
            &mut sequence,
            &mut out,
        );
        assert_eq!(out.len(), 2);
        assert_eq!(
            out[0].reason,
            DueReason::FixedStep {
                deadline: Timestamp::from_duration(Duration::from_millis(30)),
                step: 3,
            }
        );
    }

    #[test]
    fn phase_locked_gate_keeps_the_original_grid_after_a_late_poll() {
        let rate = Rate::new(60).unwrap();
        let mut clock = SystemClock::new(
            SystemId::new(2),
            Schedule::PhaseLocked {
                domain: ClockDomain::Network,
                rate,
            },
            Timestamp::ZERO,
        );
        let mut out = Vec::new();
        let mut sequence = 0;
        // Coalescing the deadlines at 0, 16.667, 33.334 and 50 ms preserves the next grid point.
        clock.poll(
            Timestamp::from_duration(Duration::from_millis(50)),
            Timestamp::from_duration(Duration::from_millis(50)),
            Timestamp::ZERO,
            &mut sequence,
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(
            clock.next_deadline(),
            Some(Timestamp::from_nanos(66_666_667))
        );
        assert_eq!(
            clock
                .metrics(Timestamp::from_nanos(50_000_000))
                .missed_deadlines,
            3
        );
    }

    #[test]
    fn event_driven_clock_never_produces_ticks() {
        let mut clock = SystemClock::new(
            SystemId::new(2),
            Schedule::EventDriven {
                domain: ClockDomain::Wall,
            },
            Timestamp::ZERO,
        );
        assert_eq!(
            clock.set_rate(Rate::new(255).unwrap()),
            Err(ClockError::EventDrivenHasNoRate)
        );
        let mut out = Vec::new();
        let mut sequence = 0;
        clock.poll(
            Timestamp::from_duration(Duration::from_secs(60)),
            Timestamp::ZERO,
            Timestamp::ZERO,
            &mut sequence,
            &mut out,
        );
        assert!(out.is_empty());
        assert_eq!(
            clock
                .metrics(Timestamp::from_duration(Duration::from_secs(60)))
                .target_hz,
            0.0
        );
    }
}
