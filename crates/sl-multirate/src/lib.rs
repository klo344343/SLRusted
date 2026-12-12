//! Experimental multi-rate runtime core for SLRusted.
//!
//! This crate decides **when** independent subsystems may run. It does not own game state,
//! does not start threads and is not connected to the production server loop. The authoritative
//! thread owns `Session`/`World`; it feeds a monotonic wall timestamp to [`Timeline`] and
//! applies the returned [`Due`] entries in order.
//!
//! Three monotonic scales stay separate: wall time for commands and deadlines, network time for
//! the unscaled Mirror send tick, and simulation time (`IdleMode`'s scaled Unity time) for
//! movement, effects and physics. All deadlines are computed on an exact integer grid, so they do
//! not drift over long runs.
//!
//! Default behaviour is compatibility: use [`Schedule::Legacy`] with the configured tickrate
//! to reproduce the previous sequential gate. Fixed clocks, event-driven systems, timers,
//! bounded catch-up and metrics are available but opt-in.

#![forbid(unsafe_code)]

mod clock;
mod deadlines;
mod time;
mod timeline;

pub use clock::{
    CatchUp, ClockDomain, ClockError, ClockMetrics, Due, DueReason, NANOS_PER_SECOND, Rate,
    Schedule, SystemId, TimerId,
};
pub use deadlines::{DeadlineQueue, Event, EventQueue, QueueError};
pub use time::{Monotonic, Scale, SimulationTime, TimeSource, Timestamp, VirtualTime, WallTime};
pub use timeline::{
    Advance, DEFAULT_EVENT_CAPACITY, DEFAULT_MAX_EVENTS_PER_POLL, DEFAULT_MAX_TIMERS_PER_POLL,
    DEFAULT_TIMER_CAPACITY, Timeline, TimelineError,
};
