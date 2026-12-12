//! Bounded per-plugin call cost attribution.
//!
//! The managed host measures each plugin handler and reports `(plugin id, operation, elapsed ns)`
//! through an opaque sink token. The token never dereferences a managed pointer, and the registry
//! owns only aggregates, never game objects. This gives the adaptive scheduler an input without
//! moving CLR code onto a worker thread.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const MAX_NAME: usize = 128;
const MAX_KEYS: usize = 512;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct CostStat {
    calls: u64,
    total_ns: u64,
    max_ns: u64,
    rejections: u64,
}

#[derive(Default)]
struct CostInner {
    entries: BTreeMap<(String, String), CostStat>,
    dropped_records: u64,
}

/// Aggregated measurements for one plugin/operation pair.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CostSnapshot {
    pub plugin_id: String,
    pub operation: String,
    pub calls: u64,
    pub total_ns: u64,
    pub max_ns: u64,
    pub rejections: u64,
    pub dropped_records: u64,
}

/// A bounded aggregate registry shared with the managed host through an opaque token.
#[derive(Default)]
pub struct CostRegistry {
    inner: Mutex<CostInner>,
}

impl CostRegistry {
    pub fn record(&self, plugin_id: &str, operation: &str, elapsed_ns: u64) -> bool {
        if plugin_id.is_empty()
            || plugin_id.len() > MAX_NAME
            || operation.is_empty()
            || operation.len() > MAX_NAME
        {
            return false;
        }
        let mut inner = lock(&self.inner);
        let key = (plugin_id.to_owned(), operation.to_owned());
        if !inner.entries.contains_key(&key) && inner.entries.len() >= MAX_KEYS {
            inner.dropped_records += 1;
            return false;
        }
        let stat = inner.entries.entry(key).or_default();
        stat.calls = stat.calls.saturating_add(1);
        stat.total_ns = stat.total_ns.saturating_add(elapsed_ns);
        stat.max_ns = stat.max_ns.max(elapsed_ns);
        true
    }

    pub fn record_rejection(&self, plugin_id: &str, operation: &str) {
        if plugin_id.is_empty()
            || plugin_id.len() > MAX_NAME
            || operation.is_empty()
            || operation.len() > MAX_NAME
        {
            return;
        }
        let mut inner = lock(&self.inner);
        let key = (plugin_id.to_owned(), operation.to_owned());
        if !inner.entries.contains_key(&key) && inner.entries.len() >= MAX_KEYS {
            inner.dropped_records += 1;
            return;
        }
        let stat = inner.entries.entry(key).or_default();
        stat.rejections = stat.rejections.saturating_add(1);
    }

    /// Drop every aggregate belonging to one plugin. The integrator calls this after a successful
    /// unload so retired plugin IDs cannot keep reporting old measurements.
    pub fn discard_plugin(&self, plugin_id: &str) -> usize {
        let mut inner = lock(&self.inner);
        let before = inner.entries.len();
        inner.entries.retain(|(id, _), _| id != plugin_id);
        before - inner.entries.len()
    }

    pub fn snapshot(&self) -> Vec<CostSnapshot> {
        let inner = lock(&self.inner);
        inner
            .entries
            .iter()
            .map(|((plugin_id, operation), stat)| CostSnapshot {
                plugin_id: plugin_id.clone(),
                operation: operation.clone(),
                calls: stat.calls,
                total_ns: stat.total_ns,
                max_ns: stat.max_ns,
                rejections: stat.rejections,
                dropped_records: inner.dropped_records,
            })
            .collect()
    }

    /// Return and clear all measurements, including the dropped-record counter. A drain is a
    /// boundary: a later snapshot reports only losses that happened after this one.
    pub fn take_snapshot(&self) -> Vec<CostSnapshot> {
        let mut inner = lock(&self.inner);
        let dropped = std::mem::take(&mut inner.dropped_records);
        let entries = std::mem::take(&mut inner.entries);
        entries
            .into_iter()
            .map(|((plugin_id, operation), stat)| CostSnapshot {
                plugin_id,
                operation,
                calls: stat.calls,
                total_ns: stat.total_ns,
                max_ns: stat.max_ns,
                rejections: stat.rejections,
                dropped_records: dropped,
            })
            .collect()
    }
}

static SINKS: Mutex<Option<BTreeMap<usize, Arc<CostRegistry>>>> = Mutex::new(None);
static NEXT_SINK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
const MAX_SINKS: usize = 8;

/// Register a sink without handing a Rust pointer to managed code.
pub fn issue_sink(registry: Arc<CostRegistry>) -> Result<usize, String> {
    let mut sinks = lock(&SINKS);
    let table = sinks.get_or_insert_with(BTreeMap::new);
    if table.len() >= MAX_SINKS {
        return Err("SLForge cost sink table exhausted".into());
    }
    let token = NEXT_SINK
        .try_update(
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
            |id| id.checked_add(1),
        )
        .map_err(|_| "SLForge cost sink identifiers exhausted".to_string())?;
    table.insert(token, registry);
    Ok(token)
}

pub fn release_sink(token: usize) {
    let mut sinks = lock(&SINKS);
    if let Some(table) = sinks.as_mut() {
        table.remove(&token);
        if table.is_empty() {
            *sinks = None;
        }
    }
}

/// Native sink installed in the managed host. All bytes are borrowed for this call only.
///
/// # Safety
/// `plugin_ptr` and `operation_ptr` must point to UTF-8 buffers of at least the matching
/// length, valid for the duration of this synchronous call, or be null when the length is 0.
pub unsafe extern "C" fn record_cost(
    token: usize,
    plugin_ptr: *const u8,
    plugin_len: i32,
    operation_ptr: *const u8,
    operation_len: i32,
    elapsed_ns: u64,
) {
    let _ = std::panic::catch_unwind(|| unsafe {
        let Some(registry) = lock(&SINKS)
            .as_ref()
            .and_then(|table| table.get(&token))
            .cloned()
        else {
            return;
        };
        let Some((plugin, operation)) =
            read_name(plugin_ptr, plugin_len).zip(read_name(operation_ptr, operation_len))
        else {
            registry.record_rejection("invalid", "cost_sink");
            return;
        };
        registry.record(&plugin, &operation, elapsed_ns);
    });
}

unsafe fn read_name(ptr: *const u8, len: i32) -> Option<String> {
    if !(1..=MAX_NAME as i32).contains(&len) || ptr.is_null() {
        return None;
    }
    // SAFETY: the managed caller supplies a UTF-8 buffer valid for this synchronous call.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregates_are_bounded_and_dropped_records_are_visible() {
        let registry = CostRegistry::default();
        assert!(registry.record("fixture", "before_damage", 10));
        assert!(registry.record("fixture", "before_damage", 30));
        let snapshot = registry.snapshot();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].calls, 2);
        assert_eq!(snapshot[0].total_ns, 40);
        assert_eq!(snapshot[0].max_ns, 30);
        assert!(!registry.record("", "op", 1));
        assert!(!registry.record("plugin", &"x".repeat(MAX_NAME + 1), 1));
        let taken = registry.take_snapshot();
        assert_eq!(taken.len(), 1);
        assert!(registry.snapshot().is_empty());
        registry.record_rejection("fixture", "before_damage");
        assert_eq!(registry.snapshot()[0].rejections, 1);
        assert_eq!(registry.discard_plugin("fixture"), 1);
        assert!(registry.snapshot().is_empty());
    }

    #[test]
    fn take_snapshot_clears_dropped_record_accounting() {
        let registry = CostRegistry::default();
        for index in 0..MAX_KEYS {
            assert!(registry.record(&format!("plugin-{index}"), "op", 1));
        }
        assert!(!registry.record(&format!("plugin-{}", MAX_KEYS), "op", 1));
        let first = registry.take_snapshot();
        assert!(first.iter().all(|row| row.dropped_records == 1));
        assert!(registry.snapshot().is_empty());
        assert!(registry.record("fresh", "op", 1));
        let second = registry.take_snapshot();
        assert_eq!(second.len(), 1);
        assert_eq!(
            second[0].dropped_records, 0,
            "loss was reported by the first drain"
        );
        assert!(registry.snapshot().is_empty());
    }

    #[test]
    fn sink_token_rejects_invalid_bytes_and_stale_tokens() {
        let registry = Arc::new(CostRegistry::default());
        let token = issue_sink(Arc::clone(&registry)).unwrap();
        let plugin = b"fixture";
        let operation = b"player_added";
        unsafe {
            record_cost(
                token,
                plugin.as_ptr(),
                plugin.len() as i32,
                operation.as_ptr(),
                operation.len() as i32,
                7,
            );
        }
        assert!(
            registry
                .snapshot()
                .iter()
                .any(|sample| sample.plugin_id == "fixture"
                    && sample.operation == "player_added"
                    && sample.calls == 1)
        );
        unsafe {
            record_cost(
                token,
                std::ptr::null(),
                1,
                operation.as_ptr(),
                operation.len() as i32,
                1,
            );
        }
        let snapshot = registry.snapshot();
        assert!(snapshot.iter().any(|sample| sample.plugin_id == "fixture"
            && sample.operation == "player_added"
            && sample.calls == 1
            && sample.rejections == 0));
        assert!(snapshot.iter().any(|sample| sample.plugin_id == "invalid"
            && sample.operation == "cost_sink"
            && sample.calls == 0
            && sample.rejections == 1));
        release_sink(token);
        unsafe {
            record_cost(
                token,
                plugin.as_ptr(),
                plugin.len() as i32,
                operation.as_ptr(),
                operation.len() as i32,
                3,
            );
        }
        assert!(
            registry
                .snapshot()
                .iter()
                .any(|sample| sample.plugin_id == "fixture"
                    && sample.operation == "player_added"
                    && sample.calls == 1)
        );
    }
}
