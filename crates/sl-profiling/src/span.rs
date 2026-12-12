//! RAII scopes measuring wall time, inclusive/exclusive thread CPU time and wait.
//!
//! Spans are kept in a per-thread stack. A guard destroyed out of lexical order
//! is deferred until its still-open children close; its record is then marked
//! `out_of_order` instead of corrupting the parent/child accounting of another
//! span.

#[cfg(feature = "profiling")]
use crate::{clock, collector};
#[cfg(feature = "profiling")]
use std::sync::Arc;

/// A named measurement point. Names and categories are static strings to keep
/// span creation allocation-free; record strings are allocated only on completion
/// and only in profiling builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scope {
    name: &'static str,
    category: &'static str,
    deadline_ns: Option<u64>,
}

impl Scope {
    pub const fn new(name: &'static str, category: &'static str) -> Self {
        Self {
            name,
            category,
            deadline_ns: None,
        }
    }

    /// Adds a wall-clock deadline. Exceeding it sets `deadline_missed` on the record.
    pub const fn with_deadline(self, deadline_ns: u64) -> Self {
        Self {
            deadline_ns: Some(deadline_ns),
            ..self
        }
    }

    pub const fn name(&self) -> &'static str {
        self.name
    }

    pub const fn category(&self) -> &'static str {
        self.category
    }

    pub const fn deadline_ns(&self) -> Option<u64> {
        self.deadline_ns
    }
}

/// Canonical measurement points. Other crates can define their own scopes;
/// grouping is by name and category.
pub mod scopes {
    use super::Scope;

    pub const FRAME: Scope = Scope::new("frame", "main-loop");
    pub const NET_POLL: Scope = Scope::new("net_poll", "network");
    pub const NET_RECEIVE: Scope = Scope::new("network_receive", "network");
    pub const PACKET_PARSE: Scope = Scope::new("packet_parse", "network");
    pub const EVENT_DISPATCH: Scope = Scope::new("event_dispatch", "network");
    pub const NET_SEND: Scope = Scope::new("net_send", "network");
    pub const EVENTS: Scope = Scope::new("events", "network");
    pub const GAME_TICK: Scope = Scope::new("game_tick", "gameplay");
    pub const GAMEPLAY: Scope = Scope::new("gameplay", "gameplay");
    pub const MOVEMENT: Scope = Scope::new("movement", "gameplay");
    pub const WEAPONS: Scope = Scope::new("weapons", "gameplay");
    pub const INVENTORY: Scope = Scope::new("inventory", "gameplay");
    pub const EFFECTS: Scope = Scope::new("effects", "gameplay");
    pub const DOORS: Scope = Scope::new("doors", "gameplay");
    pub const ELEVATORS: Scope = Scope::new("elevators", "gameplay");
    pub const GENERATORS: Scope = Scope::new("generators", "gameplay");
    pub const PHYSICS_QUERY: Scope = Scope::new("physics_query", "physics");
    pub const RAPIER_STEP: Scope = Scope::new("rapier_step", "physics");
    pub const REPLICATION: Scope = Scope::new("replication_prepare", "replication");
    pub const SERIALIZATION: Scope = Scope::new("serialization", "replication");
    pub const PLUGIN_DISPATCH: Scope = Scope::new("plugin_dispatch", "slforge");
    pub const ROUND_BUILD: Scope = Scope::new("round_build", "main-loop");
    pub const AUTH_FIXED: Scope = Scope::new("auth_fixed", "network");
    pub const PREAUTH: Scope = Scope::new("preauth", "network");
    pub const PHYSICS: Scope = Scope::new("physics", "physics");
    pub const PICKUP_DYNAMICS: Scope = Scope::new("pickup_dynamics", "gameplay");
    pub const GAMEPLAY_JOIN: Scope = Scope::new("gameplay_join", "gameplay");
    pub const FIREARM_CONTEXT: Scope = Scope::new("firearm_context", "gameplay");
    pub const WORKER_BATCH: Scope = Scope::new("worker_batch", "scheduler");
    pub const WORKER_SCOPE: Scope = Scope::new("worker_scope", "scheduler");
    pub const WORKER_SUBMIT: Scope = Scope::new("worker_submit", "scheduler");
    pub const WORKER_EXECUTE: Scope = Scope::new("worker_execute", "scheduler");
    pub const PROJECTILES: Scope = Scope::new("projectiles", "gameplay");
    pub const SCP1853_VISION: Scope = Scope::new("scp1853_vision", "gameplay");
    pub const SCP1853_TARGETS: Scope = Scope::new("scp1853_targets", "gameplay");
    pub const FPC_DISTRIBUTION: Scope = Scope::new("fpc_distribution", "gameplay");
    pub const REPLICA: Scope = Scope::new("entity_states", "replication");
    pub const SLFORGE_EVENT: Scope = Scope::new("plugin_dispatch", "slforge");
}

#[cfg(feature = "profiling")]
const MAX_NESTED_SPANS: usize = 1024;
#[cfg(feature = "profiling")]
const MAX_SCOPE_NAME_BYTES: usize = 256;

#[cfg(feature = "profiling")]
struct Frame {
    id: u64,
    scope: Scope,
    wall_start: std::time::Instant,
    cpu_start: Option<u64>,
    child_cpu_ns: u64,
    open_children: usize,
    closed_early: bool,
}

#[cfg(feature = "profiling")]
thread_local! {
    static STACK: std::cell::RefCell<Vec<Frame>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Active span. Does nothing and occupies no memory in non-profiling builds.
#[cfg(feature = "profiling")]
pub struct SpanGuard {
    collector: Option<Arc<collector::ThreadCollector>>,
    span_id: u64,
    // A guard must be dropped on the thread that created its stack frame.
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(not(feature = "profiling"))]
pub struct SpanGuard {
    _private: (),
}

/// Starts a span. In normal production builds this compiles to a constant no-op.
#[cfg(feature = "profiling")]
#[inline]
pub fn begin(scope: Scope) -> SpanGuard {
    if !collector::collection_enabled() {
        return SpanGuard {
            collector: None,
            span_id: 0,
            _thread_bound: std::marker::PhantomData,
        };
    }
    if !collector::open_span() {
        return SpanGuard {
            collector: None,
            span_id: 0,
            _thread_bound: std::marker::PhantomData,
        };
    }
    if scope.name.len() > MAX_SCOPE_NAME_BYTES || scope.category.len() > MAX_SCOPE_NAME_BYTES {
        collector::cancel_open_span();
        return SpanGuard {
            collector: None,
            span_id: 0,
            _thread_bound: std::marker::PhantomData,
        };
    }
    let frame = Frame {
        id: collector::next_span_id(),
        scope,
        wall_start: clock::wall_now(),
        cpu_start: clock::thread_cpu_ns(),
        child_cpu_ns: 0,
        open_children: 0,
        closed_early: false,
    };
    let span_id = frame.id;
    let pushed = STACK.with(|stack| {
        let Ok(mut stack) = stack.try_borrow_mut() else {
            return false;
        };
        if stack.len() >= MAX_NESTED_SPANS {
            return false;
        }
        if let Some(parent) = stack.last_mut() {
            parent.open_children = parent.open_children.saturating_add(1);
        }
        stack.push(frame);
        true
    });
    if !pushed {
        collector::cancel_open_span();
        return SpanGuard {
            collector: None,
            span_id: 0,
            _thread_bound: std::marker::PhantomData,
        };
    }
    SpanGuard {
        collector: Some(collector::local_collector()),
        span_id,
        _thread_bound: std::marker::PhantomData,
    }
}

#[cfg(not(feature = "profiling"))]
#[inline(always)]
pub fn begin(_scope: Scope) -> SpanGuard {
    SpanGuard { _private: () }
}

#[cfg(feature = "profiling")]
fn finish_from(
    stack: &mut Vec<Frame>,
    collector: &Arc<collector::ThreadCollector>,
    id: u64,
) -> bool {
    let Some(index) = stack.iter().position(|frame| frame.id == id) else {
        return false;
    };
    if stack[index].open_children > 0 {
        // Late destruction: keep the frame in place so its children still see a
        // parent. The record is emitted when the last child closes.
        stack[index].closed_early = true;
        return true;
    }

    let mut index = index;
    loop {
        let frame = stack.remove(index);
        let wall_ns = clock::wall_ns_since(frame.wall_start);
        let cpu_end = clock::thread_cpu_ns();
        let inclusive_cpu_ns = frame
            .cpu_start
            .zip(cpu_end)
            .map(|(start, end)| end.saturating_sub(start));
        let exclusive_cpu_ns = inclusive_cpu_ns.map(|cpu| cpu.saturating_sub(frame.child_cpu_ns));
        let wait_ns = inclusive_cpu_ns.map(|cpu| wall_ns.saturating_sub(cpu));
        collector::finish_span(
            collector,
            collector::SpanRecord {
                name: frame.scope.name.to_owned(),
                category: frame.scope.category.to_owned(),
                thread: collector.thread.clone(),
                wall_ns,
                inclusive_cpu_ns,
                exclusive_cpu_ns,
                wait_ns,
                deadline_ns: frame.scope.deadline_ns,
                deadline_missed: frame
                    .scope
                    .deadline_ns
                    .is_some_and(|deadline| wall_ns > deadline),
                out_of_order: frame.closed_early,
            },
        );

        if index == 0 {
            return true;
        }
        let parent_index = index - 1;
        let Some(parent) = stack.get_mut(parent_index) else {
            return false;
        };
        if let Some(cpu) = inclusive_cpu_ns {
            parent.child_cpu_ns = parent.child_cpu_ns.saturating_add(cpu);
        }
        parent.open_children = parent.open_children.saturating_sub(1);
        if parent.open_children == 0 && parent.closed_early {
            index = parent_index;
            continue;
        }
        return true;
    }
}

#[cfg(feature = "profiling")]
impl Drop for SpanGuard {
    fn drop(&mut self) {
        let Some((collector, span_id)) = self.collector.as_ref().map(|c| (c, self.span_id)) else {
            return;
        };
        let finished = STACK
            .try_with(|stack| {
                let Ok(mut stack) = stack.try_borrow_mut() else {
                    return false;
                };
                finish_from(&mut stack, collector, span_id)
            })
            .unwrap_or(false);
        if !finished {
            // TLS is tearing down or the stack was reentered while dropping.
            // Do not panic or guess a parent; account for the lost sample.
            collector::note_dropped_sample();
        }
    }
}

#[cfg(all(test, feature = "profiling"))]
mod tests {
    use super::*;
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    #[test]
    fn excessive_nesting_is_counted_and_stack_recovers() {
        let _test_guard = collector::TEST_COLLECTION_LOCK.lock().unwrap();
        let _ = collector::collect_records();
        let _session = collector::start_collection(2048);
        let guards: Vec<_> = (0..1100).map(|_| begin(scopes::FRAME)).collect();
        assert!(collector::dropped_samples() > 0);
        drop(guards);
        let _ = collector::collect_records();
        assert!(STACK.with(|stack| stack.borrow().is_empty()));
    }

    #[test]
    fn oversized_scope_names_are_rejected_and_counted() {
        let _test_guard = collector::TEST_COLLECTION_LOCK.lock().unwrap();
        let _ = collector::collect_records();
        let _session = collector::start_collection(2);
        static LONG_NAME: &str = concat!(
            "0123456789012345678901234567890123456789012345678901234567890123",
            "0123456789012345678901234567890123456789012345678901234567890123",
            "0123456789012345678901234567890123456789012345678901234567890123",
            "0123456789012345678901234567890123456789012345678901234567890123",
            "0"
        );
        drop(begin(Scope::new(LONG_NAME, "test")));
        let result = collector::collect_records();
        assert!(result.records.is_empty());
        assert_eq!(result.dropped_samples, 1);
    }

    #[test]
    fn collection_is_not_implied_by_the_feature() {
        let _test_guard = collector::TEST_COLLECTION_LOCK.lock().unwrap();
        assert!(!collector::collection_enabled());
        {
            let _span = begin(Scope::new("not-requested", "test"));
        }
        assert!(collector::collect_records().records.is_empty());
    }

    #[test]
    fn nested_spans_record_inclusive_and_exclusive_cpu() {
        let _test_guard = collector::TEST_COLLECTION_LOCK.lock().unwrap();
        let _session = collector::start_collection(64);
        let outer = Scope::new("outer", "test");
        let inner = Scope::new("inner", "test");
        {
            let _outer = begin(outer);
            {
                let _inner = begin(inner);
                let mut work = 0_u64;
                let spin_until = Instant::now() + Duration::from_millis(30);
                while Instant::now() < spin_until {
                    work = work.wrapping_add(std::hint::black_box(1));
                }
                std::hint::black_box(work);
            }
        }
        let batch = collector::collect_records();
        let records = batch.records;
        let outer_record = records.iter().rev().find(|r| r.name == "outer").unwrap();
        let inner_record = records.iter().rev().find(|r| r.name == "inner").unwrap();
        assert!(inner_record.inclusive_cpu_ns.unwrap_or(0) > 0);
        assert!(
            outer_record.exclusive_cpu_ns.unwrap_or(0) + inner_record.inclusive_cpu_ns.unwrap_or(0)
                <= outer_record.inclusive_cpu_ns.unwrap_or(0)
        );
        assert!(!outer_record.out_of_order);
        assert!(!inner_record.out_of_order);
    }

    #[test]
    fn sleeping_span_reports_wait_separately_from_cpu() {
        let _test_guard = collector::TEST_COLLECTION_LOCK.lock().unwrap();
        let _session = collector::start_collection(16);
        {
            let _span = begin(Scope::new("sleeping", "test"));
            sleep(Duration::from_millis(2));
        }
        let batch = collector::collect_records();
        let record = batch
            .records
            .iter()
            .rev()
            .find(|r| r.name == "sleeping")
            .unwrap();
        assert!(record.wall_ns >= 1_000_000);
        assert!(record.wait_ns.unwrap_or(0) > 0);
        assert!(record.inclusive_cpu_ns.unwrap_or(0) * 10 < record.wall_ns);
    }

    #[test]
    fn deadline_miss_is_recorded_only_when_exceeded() {
        let _test_guard = collector::TEST_COLLECTION_LOCK.lock().unwrap();
        let _session = collector::start_collection(16);
        {
            let _fast = begin(Scope::new("no_deadline_miss", "test").with_deadline(u64::MAX));
            let _slow = begin(Scope::new("deadline_miss", "test").with_deadline(1));
            sleep(Duration::from_millis(1));
        }
        let batch = collector::collect_records();
        let miss = batch
            .records
            .iter()
            .rev()
            .find(|r| r.name == "deadline_miss")
            .unwrap();
        let ok = batch
            .records
            .iter()
            .rev()
            .find(|r| r.name == "no_deadline_miss")
            .unwrap();
        assert!(miss.deadline_missed);
        assert!(!ok.deadline_missed);
        assert_eq!(ok.deadline_ns, Some(u64::MAX));
    }

    #[test]
    fn out_of_order_guard_does_not_corrupt_the_stack() {
        let _test_guard = collector::TEST_COLLECTION_LOCK.lock().unwrap();
        let _session = collector::start_collection(16);
        let mut outer = Some(begin(Scope::new("outer", "test")));
        let inner = begin(Scope::new("inner", "test"));
        // Inner is still open: the outer guard must defer its record.
        drop(outer.take());
        assert!(collector::collect_records().records.is_empty());
        drop(inner);
        let batch = collector::collect_records();
        assert_eq!(batch.records.len(), 2);
        let outer_record = batch.records.iter().find(|r| r.name == "outer").unwrap();
        let inner_record = batch.records.iter().find(|r| r.name == "inner").unwrap();
        assert!(outer_record.out_of_order);
        assert!(!inner_record.out_of_order);
        assert_eq!(batch.dropped_samples, 0);
    }

    #[test]
    fn unwind_drops_nested_spans_and_keeps_the_stack_usable() {
        let _test_guard = collector::TEST_COLLECTION_LOCK.lock().unwrap();
        let _session = collector::start_collection(16);
        let attempt = std::panic::catch_unwind(|| {
            let _outer = begin(Scope::new("unwind_outer", "test"));
            let _inner = begin(Scope::new("unwind_inner", "test"));
            panic!("profiling unwind regression");
        });
        assert!(attempt.is_err());
        {
            let _after = begin(Scope::new("after_unwind", "test"));
        }
        let batch = collector::collect_records();
        assert_eq!(batch.records.len(), 3);
        assert!(batch.records.iter().any(|r| r.name == "unwind_outer"));
        assert!(batch.records.iter().any(|r| r.name == "unwind_inner"));
        assert!(batch.records.iter().any(|r| r.name == "after_unwind"));
    }
}

#[cfg(not(feature = "profiling"))]
#[test]
fn disabled_build_has_no_collected_records() {
    assert!(crate::collector::collect_records().records.is_empty());
    let _guard = begin(Scope::new("disabled", "test"));
    assert!(crate::collector::collect_records().records.is_empty());
    assert!(!crate::collection_enabled());
}
