//! Bounded per-thread record buffers.
//!
//! Recording is not implied by the `profiling` feature. A consumer must start a
//! collection session (the server does that only when `SLRUSTED_PROFILE_OUT` is
//! set). The session has a hard cap on retained spans; attempts to add a span
//! past the cap increment an explicit dropped-sample counter instead of growing
//! memory. Collection sessions, not individual drains, are capped, so draining
//! early never reopens capacity.

#[cfg(feature = "profiling")]
use std::collections::HashMap;
#[cfg(feature = "profiling")]
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
#[cfg(feature = "profiling")]
use std::sync::{Arc, LazyLock, Mutex};

/// Default cap on spans retained by one collection session.
pub const DEFAULT_SAMPLE_LIMIT: usize = 100_000;
/// Operator-configurable upper bound. Keeps an accidental environment typo from
/// turning a profiling run into an unbounded allocation.
pub const MAX_SAMPLE_LIMIT: usize = 1_000_000;

/// One completed span. CPU fields are `None` if the platform has no CPU clock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpanRecord {
    pub name: String,
    pub category: String,
    pub thread: String,
    pub wall_ns: u64,
    pub inclusive_cpu_ns: Option<u64>,
    pub exclusive_cpu_ns: Option<u64>,
    /// Wall minus CPU of this thread. Includes preemption, sleeps and blocking
    /// syscalls; it is not a process-wide wait measurement.
    pub wait_ns: Option<u64>,
    pub deadline_ns: Option<u64>,
    pub deadline_missed: bool,
    /// The guard was destroyed before its still-open children. Finalization was
    /// deferred until those children closed, and this flag marks the resulting
    /// record as synthetically nested rather than lexically nested.
    pub out_of_order: bool,
}

/// Records drained from one collection session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordBatch {
    pub records: Vec<SpanRecord>,
    /// Completed spans that were not retained, plus spans still open at this snapshot.
    /// The completed-loss count is cumulative since session start.
    pub dropped_samples: u64,
    pub sample_limit: usize,
}

impl RecordBatch {
    /// True only when no sample was lost or still open at the snapshot.
    pub const fn complete(&self) -> bool {
        self.dropped_samples == 0
    }
}

#[cfg(feature = "profiling")]
pub(crate) struct ThreadCollector {
    pub(crate) thread: String,
    pub(crate) records: Mutex<Vec<SpanRecord>>,
}

#[cfg(feature = "profiling")]
static REGISTRY: LazyLock<Mutex<HashMap<usize, Arc<ThreadCollector>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
// Protected by REGISTRY. Unlike the per-session reservation counter, this counts
// records not yet drained across all sessions.
#[cfg(feature = "profiling")]
static OUTSTANDING_SAMPLES: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "profiling")]
static COLLECTION_ENABLED: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "profiling")]
static COLLECTION_DEPTH: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "profiling")]
static COLLECTION_LIFECYCLE: Mutex<()> = Mutex::new(());
#[cfg(feature = "profiling")]
static OPEN_SPANS: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "profiling")]
static UNREPORTED_SESSION: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "profiling")]
static REPORTED_DROPS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "profiling")]
static SAMPLE_LIMIT: AtomicUsize = AtomicUsize::new(DEFAULT_SAMPLE_LIMIT);
#[cfg(feature = "profiling")]
static RESERVED_SAMPLES: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "profiling")]
static DROPPED_SAMPLES: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "profiling")]
static NEXT_SPAN_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(all(test, feature = "profiling"))]
pub(crate) static TEST_COLLECTION_LOCK: Mutex<()> = Mutex::new(());

#[cfg(feature = "profiling")]
thread_local! {
    static LOCAL: Arc<ThreadCollector> = {
        Arc::new(ThreadCollector {
            thread: format!("{:?}", std::thread::current().id()),
            records: Mutex::new(Vec::new()),
        })
    };
}

/// RAII token for an active collection session.
///
/// Nested sessions keep the first session's limit and only disable recording
/// when the outermost token is dropped.
pub struct CollectionGuard {
    #[cfg(feature = "profiling")]
    active: bool,
    #[cfg(not(feature = "profiling"))]
    _private: (),
}

impl CollectionGuard {
    /// Whether recording was started or joined. A previous undrained session prevents a new one.
    pub const fn is_active(&self) -> bool {
        #[cfg(feature = "profiling")]
        {
            self.active
        }
        #[cfg(not(feature = "profiling"))]
        {
            false
        }
    }

    #[cfg(feature = "profiling")]
    pub(crate) fn finish_and_collect(mut self) -> (RecordBatch, bool) {
        let _lock = COLLECTION_LIFECYCLE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.active {
            stop_collection();
            self.active = false;
        }
        let active = collection_enabled();
        (collect_records_locked(), active)
    }
}

#[cfg(feature = "profiling")]
fn stop_collection() {
    if COLLECTION_DEPTH.fetch_sub(1, Ordering::AcqRel) == 1 {
        COLLECTION_ENABLED.store(false, Ordering::Release);
        let pending = OPEN_SPANS.load(Ordering::Relaxed) != 0
            || OUTSTANDING_SAMPLES.load(Ordering::Relaxed) != 0
            || DROPPED_SAMPLES.load(Ordering::Relaxed) > REPORTED_DROPS.load(Ordering::Relaxed);
        UNREPORTED_SESSION.store(pending, Ordering::Relaxed);
    }
}

impl Drop for CollectionGuard {
    fn drop(&mut self) {
        #[cfg(feature = "profiling")]
        if self.active {
            let _lock = COLLECTION_LIFECYCLE
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            stop_collection();
        }
        #[cfg(not(feature = "profiling"))]
        let _ = self;
    }
}

/// Starts span recording with a hard cap on retained samples.
///
/// An undrained earlier session or one with open spans prevents a new session; the
/// returned token then has [`CollectionGuard::is_active`] equal to false. Drain the
/// previous session after its open spans close before retrying. With the `profiling`
/// feature disabled this is a no-op token.
#[inline]
pub fn start_collection(max_samples: usize) -> CollectionGuard {
    #[cfg(feature = "profiling")]
    {
        let _lock = COLLECTION_LIFECYCLE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let limit = max_samples.min(MAX_SAMPLE_LIMIT);
        if COLLECTION_DEPTH.load(Ordering::Relaxed) == 0
            && (UNREPORTED_SESSION.load(Ordering::Relaxed)
                || OPEN_SPANS.load(Ordering::Relaxed) != 0
                || OUTSTANDING_SAMPLES.load(Ordering::Relaxed) != 0)
        {
            eprintln!(
                "profiling session refused: finish open spans and drain the previous session"
            );
            return CollectionGuard { active: false };
        }
        let depth = COLLECTION_DEPTH.fetch_add(1, Ordering::AcqRel) + 1;
        if depth == 1 {
            SAMPLE_LIMIT.store(limit, Ordering::Relaxed);
            RESERVED_SAMPLES.store(0, Ordering::Relaxed);
            DROPPED_SAMPLES.store(0, Ordering::Relaxed);
            REPORTED_DROPS.store(0, Ordering::Relaxed);
            COLLECTION_ENABLED.store(true, Ordering::Release);
        }
        CollectionGuard { active: true }
    }
    #[cfg(not(feature = "profiling"))]
    {
        let _ = max_samples;
        CollectionGuard { _private: () }
    }
}

/// Whether spans are currently being recorded. This is distinct from
/// [`crate::is_enabled`], which only reports compiled-in support.
#[inline]
pub fn collection_enabled() -> bool {
    #[cfg(feature = "profiling")]
    {
        COLLECTION_ENABLED.load(Ordering::Acquire)
    }
    #[cfg(not(feature = "profiling"))]
    {
        false
    }
}

/// Hard cap for the current session.
#[inline]
pub fn sample_limit() -> usize {
    #[cfg(feature = "profiling")]
    {
        SAMPLE_LIMIT.load(Ordering::Relaxed)
    }
    #[cfg(not(feature = "profiling"))]
    {
        0
    }
}

/// Samples lost in the current session, including spans that could not be
/// finalized after out-of-order destruction.
#[inline]
pub fn dropped_samples() -> u64 {
    #[cfg(feature = "profiling")]
    {
        DROPPED_SAMPLES.load(Ordering::Relaxed)
    }
    #[cfg(not(feature = "profiling"))]
    {
        0
    }
}

/// Reads `SLRUSTED_PROFILE_MAX_SAMPLES`, clamped to [`MAX_SAMPLE_LIMIT`].
pub fn configured_sample_limit() -> usize {
    let requested = std::env::var("SLRUSTED_PROFILE_MAX_SAMPLES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(DEFAULT_SAMPLE_LIMIT);
    requested.min(MAX_SAMPLE_LIMIT)
}

#[cfg(feature = "profiling")]
pub(crate) fn next_span_id() -> u64 {
    NEXT_SPAN_ID.fetch_add(1, Ordering::Relaxed)
}

#[cfg(feature = "profiling")]
pub(crate) fn note_dropped_sample() {
    if collection_enabled() {
        DROPPED_SAMPLES.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(feature = "profiling")]
pub(crate) fn local_collector() -> Arc<ThreadCollector> {
    LOCAL.with(Arc::clone)
}

/// Reserve one frame while transitions are serialized with session shutdown.
#[cfg(feature = "profiling")]
pub(crate) fn open_span() -> bool {
    let _lock = COLLECTION_LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !collection_enabled() {
        return false;
    }
    OPEN_SPANS.fetch_add(1, Ordering::Relaxed);
    true
}

#[cfg(feature = "profiling")]
pub(crate) fn cancel_open_span() {
    let _lock = COLLECTION_LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    OPEN_SPANS.fetch_sub(1, Ordering::Relaxed);
    DROPPED_SAMPLES.fetch_add(1, Ordering::Relaxed);
}

#[cfg(feature = "profiling")]
pub(crate) fn finish_span(collector: &Arc<ThreadCollector>, record: SpanRecord) {
    let _lock = COLLECTION_LIFECYCLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if collection_enabled() {
        push_record(collector, record);
    } else {
        // The report may already have counted this open frame as missing.
        DROPPED_SAMPLES.fetch_add(1, Ordering::Relaxed);
        UNREPORTED_SESSION.store(true, Ordering::Relaxed);
    }
    OPEN_SPANS.fetch_sub(1, Ordering::Relaxed);
}

#[cfg(feature = "profiling")]
pub(crate) fn push_record(collector: &Arc<ThreadCollector>, record: SpanRecord) {
    if !collection_enabled() {
        note_dropped_sample();
        return;
    }
    let limit = sample_limit();
    if RESERVED_SAMPLES
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |reserved| {
            (reserved < limit).then_some(reserved + 1)
        })
        .is_err()
    {
        note_dropped_sample();
        return;
    }
    let mut registry = REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if OUTSTANDING_SAMPLES.load(Ordering::Relaxed) >= MAX_SAMPLE_LIMIT {
        note_dropped_sample();
        return;
    }
    let key = Arc::as_ptr(collector) as usize;
    registry.entry(key).or_insert_with(|| Arc::clone(collector));
    let mut records = collector
        .records
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    records.push(record);
    OUTSTANDING_SAMPLES.fetch_add(1, Ordering::Relaxed);
}

/// Drains all completed spans from all threads that recorded anything.
///
/// The sample cap applies to the whole session, so draining does not restore
/// capacity. The returned batch explicitly carries the number of dropped
/// samples; callers must not describe its percentiles as complete when it is
/// nonzero.
pub fn collect_records() -> RecordBatch {
    #[cfg(not(feature = "profiling"))]
    {
        RecordBatch::default()
    }
    #[cfg(feature = "profiling")]
    {
        let _lifecycle = COLLECTION_LIFECYCLE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        collect_records_locked()
    }
}

#[cfg(feature = "profiling")]
fn collect_records_locked() -> RecordBatch {
    let dropped = DROPPED_SAMPLES.load(Ordering::Relaxed);
    let mut result = RecordBatch {
        records: Vec::new(),
        // An open span is absent from this snapshot, even if it completes later.
        dropped_samples: dropped.saturating_add(OPEN_SPANS.load(Ordering::Relaxed) as u64),
        sample_limit: sample_limit(),
    };
    let mut registry = REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for collector in registry.values() {
        let mut records = collector
            .records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        result.records.append(&mut records);
    }
    // Only collectors with undrained records are registered. Live threads keep their
    // TLS collector and register it again when they produce another retained record.
    registry.clear();
    OUTSTANDING_SAMPLES.store(0, Ordering::Relaxed);
    REPORTED_DROPS.store(dropped, Ordering::Relaxed);
    if !collection_enabled() && OPEN_SPANS.load(Ordering::Relaxed) == 0 {
        UNREPORTED_SESSION.store(false, Ordering::Relaxed);
    }
    result
}

#[cfg(all(test, feature = "profiling"))]
mod tests {
    use super::*;

    #[test]
    fn undrained_records_cannot_be_attributed_to_a_new_session() {
        let _test_guard = TEST_COLLECTION_LOCK.lock().unwrap();
        let _ = collect_records();
        let first = start_collection(10);
        assert!(first.is_active());
        drop(crate::begin(crate::Scope::new("first-session", "test")));
        drop(first);
        let refused = start_collection(10);
        assert!(!refused.is_active());
        let first_batch = collect_records();
        assert_eq!(first_batch.records.len(), 1);
        assert_eq!(first_batch.records[0].name, "first-session");
        let second = start_collection(10);
        assert!(second.is_active());
        drop(crate::begin(crate::Scope::new("second-session", "test")));
        drop(second);
        let second_batch = collect_records();
        assert_eq!(second_batch.records.len(), 1);
        assert_eq!(second_batch.records[0].name, "second-session");
    }

    #[test]
    fn open_span_at_shutdown_is_incomplete_and_blocks_the_next_session() {
        let _test_guard = TEST_COLLECTION_LOCK.lock().unwrap();
        let _ = collect_records();
        let first = start_collection(10);
        let span = crate::begin(crate::Scope::new("open", "test"));
        drop(first);
        let snapshot = collect_records();
        assert!(snapshot.records.is_empty());
        assert_eq!(snapshot.dropped_samples, 1);
        assert!(!start_collection(10).is_active());
        drop(span);
        let final_batch = collect_records();
        assert!(final_batch.records.is_empty());
        assert_eq!(final_batch.dropped_samples, 1);
        let next = start_collection(10);
        assert!(next.is_active());
        drop(next);
    }

    #[test]
    fn worker_span_crossing_shutdown_cannot_enter_a_new_session() {
        let _test_guard = TEST_COLLECTION_LOCK.lock().unwrap();
        let _ = collect_records();
        let session = start_collection(10);
        let (opened_tx, opened_rx) = std::sync::mpsc::channel();
        let (close_tx, close_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let span = crate::begin(crate::Scope::new("worker", "test"));
            opened_tx.send(()).unwrap();
            close_rx.recv().unwrap();
            drop(span);
        });
        opened_rx.recv().unwrap();
        drop(session);
        assert_eq!(collect_records().dropped_samples, 1);
        assert!(!start_collection(10).is_active());
        close_tx.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(collect_records().dropped_samples, 1);
        let next = start_collection(10);
        assert!(next.is_active());
        drop(crate::begin(crate::Scope::new("next", "test")));
        let batch = collect_records();
        assert_eq!(batch.records.len(), 1);
        assert_eq!(batch.records[0].name, "next");
        assert_eq!(batch.dropped_samples, 0);
        drop(next);
    }

    #[test]
    fn exited_threads_after_sample_limit_do_not_accumulate_registry_entries() {
        let _test_guard = TEST_COLLECTION_LOCK.lock().unwrap();
        let _ = collect_records();
        let _session = start_collection(4);
        for _ in 0..128 {
            std::thread::spawn(|| {
                let _span = crate::begin(crate::Scope::new("thread-churn", "test"));
            })
            .join()
            .unwrap();
        }
        assert!(REGISTRY.lock().unwrap().len() <= 4);
        let batch = collect_records();
        assert_eq!(batch.records.len(), 4);
        assert_eq!(batch.dropped_samples, 124);
    }

    #[test]
    fn completed_thread_records_remain_available_after_join() {
        let _test_guard = TEST_COLLECTION_LOCK.lock().unwrap();
        let _session = start_collection(16);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (finish_tx, finish_rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let collector = local_collector();
            ready_tx.send(Arc::downgrade(&collector)).unwrap();
            finish_rx.recv().unwrap();
            push_record(
                &collector,
                SpanRecord {
                    name: "completed-thread".into(),
                    category: "test".into(),
                    thread: collector.thread.clone(),
                    wall_ns: 1,
                    inclusive_cpu_ns: None,
                    exclusive_cpu_ns: None,
                    wait_ns: None,
                    deadline_ns: None,
                    deadline_missed: false,
                    out_of_order: false,
                },
            );
        });
        let collector = ready_rx.recv().unwrap();
        finish_tx.send(()).unwrap();
        thread.join().unwrap();
        let collector = collector.upgrade().expect("records survive thread exit");
        assert!(
            collector
                .records
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.name == "completed-thread")
        );
        drop(collector);
        // This test owns the record it created; leave no sample for the next one.
        let _ = collect_records();
    }

    #[test]
    fn session_cap_drops_samples_instead_of_growing_the_buffer() {
        let _test_guard = TEST_COLLECTION_LOCK.lock().unwrap();
        {
            let _session = start_collection(2);
            assert_eq!(sample_limit(), 2);
            for index in 0..3 {
                push_record(
                    &local_collector(),
                    SpanRecord {
                        name: format!("span-{index}"),
                        category: "test".into(),
                        thread: "test".into(),
                        wall_ns: 1,
                        inclusive_cpu_ns: None,
                        exclusive_cpu_ns: None,
                        wait_ns: None,
                        deadline_ns: None,
                        deadline_missed: false,
                        out_of_order: false,
                    },
                );
            }
            let batch = collect_records();
            assert_eq!(batch.records.len(), 2);
            assert_eq!(batch.dropped_samples, 1);
            assert!(!batch.complete());
            // Draining did not restore capacity.
            push_record(
                &local_collector(),
                SpanRecord {
                    name: "after-drain".into(),
                    category: "test".into(),
                    thread: "test".into(),
                    wall_ns: 1,
                    inclusive_cpu_ns: None,
                    exclusive_cpu_ns: None,
                    wait_ns: None,
                    deadline_ns: None,
                    deadline_missed: false,
                    out_of_order: false,
                },
            );
            assert!(collect_records().records.is_empty());
        }
        assert!(!collection_enabled());
    }

    #[test]
    fn configured_limit_is_clamped_to_the_hard_cap() {
        let _test_guard = TEST_COLLECTION_LOCK.lock().unwrap();
        let _session = start_collection(MAX_SAMPLE_LIMIT.saturating_add(10));
        assert_eq!(sample_limit(), MAX_SAMPLE_LIMIT);
    }

    #[test]
    fn nested_sessions_keep_the_first_limit_and_live_until_the_last_guard() {
        let _test_guard = TEST_COLLECTION_LOCK.lock().unwrap();
        let outer = start_collection(3);
        let inner = start_collection(99);
        assert_eq!(sample_limit(), 3);
        drop(outer);
        assert!(collection_enabled());
        drop(inner);
        assert!(!collection_enabled());
    }

    #[test]
    fn concurrent_collection_guards_stay_enabled_until_every_owner_stops() {
        let _test_guard = TEST_COLLECTION_LOCK.lock().unwrap();
        for _ in 0..100 {
            let outer = start_collection(8);
            let (started_tx, started_rx) = std::sync::mpsc::channel();
            let (finish_tx, finish_rx) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                let guard = start_collection(4);
                started_tx.send(()).unwrap();
                finish_rx.recv().unwrap();
                assert!(collection_enabled());
                drop(guard);
            });
            started_rx.recv().unwrap();
            drop(outer);
            assert!(collection_enabled());
            finish_tx.send(()).unwrap();
            worker.join().unwrap();
            assert!(!collection_enabled());
        }
    }

    #[test]
    fn finished_threads_are_pruned_after_drain() {
        let _test_guard = TEST_COLLECTION_LOCK.lock().unwrap();
        let _session = start_collection(16);
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let collector = local_collector();
            tx.send(Arc::downgrade(&collector)).unwrap();
        });
        let weak = rx.recv().unwrap();
        thread.join().unwrap();
        assert_eq!(weak.strong_count(), 0);
        let batch = collect_records();
        assert!(batch.records.is_empty());
        assert_eq!(weak.strong_count(), 0);
    }

    #[test]
    fn zero_limit_discards_every_sample() {
        let _test_guard = TEST_COLLECTION_LOCK.lock().unwrap();
        let _session = start_collection(0);
        push_record(
            &local_collector(),
            SpanRecord {
                name: "discarded".into(),
                category: "test".into(),
                thread: "test".into(),
                wall_ns: 1,
                inclusive_cpu_ns: None,
                exclusive_cpu_ns: None,
                wait_ns: None,
                deadline_ns: None,
                deadline_missed: false,
                out_of_order: false,
            },
        );
        let batch = collect_records();
        assert!(batch.records.is_empty());
        assert_eq!(batch.dropped_samples, 1);
    }
}
