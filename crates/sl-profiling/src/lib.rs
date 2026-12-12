//! Exact, opt-in profiling for SLRusted.
//!
//! The `profiling` feature only compiles in the capability: RAII spans, bounded
//! per-thread collectors and the optional counting allocator. It does not start
//! recording. A consumer must explicitly open a collection session with
//! [`start_collection`] or [`ReportGuard`]. Normal server builds pay no hot-path
//! cost: `begin()` is a constant no-op, per-thread collectors are not registered
//! and no global lock is taken.
//!
//! When collection is active, spans are thread-local RAII guards. Wall time comes
//! from a monotonic clock and CPU time from per-thread OS clocks. `wait_ns` is
//! wall minus that thread's CPU time: it includes preemption, sleeps and blocking
//! syscalls and is an upper bound for the span, never a process-wide wait
//! measurement. Exclusive CPU subtracts the inclusive CPU of nested spans on the
//! same thread. Percentiles are exact nearest-rank values over **retained**
//! samples, not histogram bucket bounds; dropped samples are reported next to
//! every summary.

pub mod alloc;
pub mod clock;
pub mod collector;
pub mod report;
pub mod span;
pub mod stats;

#[cfg(feature = "profiling")]
pub use alloc::CountingAllocator;
pub use alloc::{
    AllocSnapshot, allocation_snapshot, allocator_feature_available, count_copy,
    counting_allocator_installed, mark_counting_allocator_installed,
};
pub use collector::{
    CollectionGuard, DEFAULT_SAMPLE_LIMIT, MAX_SAMPLE_LIMIT, RecordBatch, SpanRecord,
    collect_records, collection_enabled, configured_sample_limit, dropped_samples, sample_limit,
    start_collection,
};
pub use report::{ProfileData, ReportGuard};
pub use span::{Scope, SpanGuard, begin, scopes};
pub use stats::{MetricSummary, ScopeSummary, percentile_exact, summarize};

/// Whether profiling support is compiled into this build.
///
/// This is deliberately distinct from [`collection_enabled`]: a binary built
/// with the feature does not record anything until a session is started.
pub const fn is_enabled() -> bool {
    cfg!(feature = "profiling")
}
