//! CSV/JSON export of exact profiling results.

use crate::{
    alloc::{self, AllocSnapshot},
    clock,
    collector::{self, SpanRecord},
    stats::{MetricSummary, ScopeSummary},
};
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

/// Writes one final report when the guard leaves scope.
///
/// Creating a guard with an output directory starts a bounded collection
/// session; without a directory (the production default) no spans are recorded
/// at all. Dropping the guard ends its session and then collects retained spans,
/// so every exit path from the server loop still produces a report.
pub struct ReportGuard {
    #[cfg(feature = "profiling")]
    dir: Option<PathBuf>,
    #[cfg(feature = "profiling")]
    prefix: String,
    #[cfg(feature = "profiling")]
    collection: Option<collector::CollectionGuard>,
    #[cfg(not(feature = "profiling"))]
    _private: (),
}

impl ReportGuard {
    /// `None` disables both file output and collection.
    pub fn new(dir: Option<PathBuf>, prefix: &str) -> Self {
        #[cfg(feature = "profiling")]
        {
            let collection = dir
                .as_ref()
                .map(|_| collector::start_collection(collector::configured_sample_limit()))
                .filter(collector::CollectionGuard::is_active);
            Self {
                dir,
                prefix: prefix.to_owned(),
                collection,
            }
        }
        #[cfg(not(feature = "profiling"))]
        {
            let _ = (dir, prefix);
            Self { _private: () }
        }
    }

    /// Whether this guard opened a collection session. This is a property of the
    /// guard, not a live query: use [`crate::collection_enabled`] for the latter.
    pub const fn collecting(&self) -> bool {
        #[cfg(feature = "profiling")]
        {
            self.collection.is_some()
        }
        #[cfg(not(feature = "profiling"))]
        {
            false
        }
    }
}

impl Drop for ReportGuard {
    fn drop(&mut self) {
        #[cfg(feature = "profiling")]
        if let Some(dir) = &self.dir
            && let Some(collection) = self.collection.take()
        {
            let (batch, collection_active) = collection.finish_and_collect();
            let data = ProfileData {
                records: batch.records,
                dropped_samples: batch.dropped_samples,
                sample_limit: batch.sample_limit,
                collection_active,
                allocator: alloc::allocation_snapshot(),
            };
            match data.write_files(dir, &self.prefix, true) {
                Ok((json, csv)) => eprintln!(
                    "profiling report: {} (JSON), {} (CSV)",
                    json.display(),
                    csv.display()
                ),
                Err(error) => eprintln!("profiling report failed: {error}"),
            }
        }
        #[cfg(not(feature = "profiling"))]
        let _ = self;
    }
}

/// Everything retained by a profiling session.
#[derive(Clone, Debug, Default)]
pub struct ProfileData {
    pub records: Vec<SpanRecord>,
    pub allocator: AllocSnapshot,
    /// Samples lost or still open when this snapshot was collected.
    pub dropped_samples: u64,
    pub sample_limit: usize,
    pub collection_active: bool,
}

impl ProfileData {
    /// Drains retained thread-local spans and takes an allocation snapshot.
    pub fn collect() -> Self {
        let batch = collector::collect_records();
        Self {
            records: batch.records,
            dropped_samples: batch.dropped_samples,
            sample_limit: batch.sample_limit,
            collection_active: collector::collection_enabled(),
            allocator: alloc::allocation_snapshot(),
        }
    }

    /// True only when no sample was lost or still open at collection time.
    pub const fn complete(&self) -> bool {
        self.dropped_samples == 0
    }

    pub fn summary(&self) -> Vec<ScopeSummary> {
        crate::stats::summarize(&self.records)
    }

    /// CSV with one row per scope and metric. Percentiles are exact nearest-rank
    /// values computed from retained samples, never histogram bucket upper
    /// bounds. `dropped_samples` and `complete` make incomplete sampling
    /// explicit on every row.
    pub fn to_csv(&self) -> String {
        let mut out = String::from(
            "scope,category,metric,samples,min_ns,p50_ns,p95_ns,p99_ns,max_ns,mean_ns,sum_ns,deadline_misses,deadlines_checked,out_of_order_spans,dropped_samples,complete,method\n",
        );
        for scope in self.summary() {
            let metrics: [(&str, Option<&MetricSummary>); 4] = [
                ("wall_ns", Some(&scope.wall_ns)),
                ("inclusive_cpu_ns", scope.inclusive_cpu_ns.as_ref()),
                ("exclusive_cpu_ns", scope.exclusive_cpu_ns.as_ref()),
                ("wait_ns", scope.wait_ns.as_ref()),
            ];
            for (name, metric) in metrics {
                if let Some(metric) = metric {
                    let _ = writeln!(
                        out,
                        "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},exact_nearest_rank",
                        csv(&scope.name),
                        csv(&scope.category),
                        name,
                        metric.samples,
                        metric.min_ns,
                        metric.p50_ns,
                        metric.p95_ns,
                        metric.p99_ns,
                        metric.max_ns,
                        metric.mean_ns,
                        metric.sum_ns,
                        scope.deadline_misses,
                        scope.deadlines_checked,
                        scope.out_of_order_spans,
                        self.dropped_samples,
                        self.complete(),
                    );
                }
            }
        }
        out
    }

    /// JSON report. With `include_raw`, every retained raw span is kept so that
    /// percentiles can be recomputed independently.
    pub fn to_json(&self, include_raw: bool) -> String {
        let mut out = String::with_capacity(1024 + self.records.len() * 128);
        out.push('{');
        json_string(&mut out, "schema");
        out.push_str(":\"sl-profiling/2\",");
        json_string(&mut out, "mode");
        out.push_str(":{");
        json_string(&mut out, "feature");
        out.push(':');
        json_string(&mut out, if crate::is_enabled() { "on" } else { "off" });
        out.push(',');
        json_string(&mut out, "collection_active_at_collect");
        out.push_str(":{");
        json_bool(&mut out, "value", self.collection_active);
        out.push_str("},");
        let _ = write!(out, "\"sample_limit\":{},", self.sample_limit);
        json_string(&mut out, "percentile");
        out.push_str(":\"exact_nearest_rank\",");
        json_string(&mut out, "percentile_scope");
        out.push_str(":\"retained_samples_only\",");
        json_string(&mut out, "exclusive_cpu");
        out.push_str(":\"inclusive_cpu_minus_children\",");
        json_string(&mut out, "wait");
        out.push_str(":\"wall_minus_thread_cpu_per_thread_not_process_wait\"},");
        json_string(&mut out, "completeness");
        out.push_str(":{");
        let _ = write!(
            out,
            "\"dropped_samples\":{},\"complete\":{},",
            self.dropped_samples,
            self.complete()
        );
        let _ = write!(
            out,
            "\"out_of_order_spans\":{},",
            self.records
                .iter()
                .filter(|record| record.out_of_order)
                .count()
        );
        json_string(&mut out, "note");
        out.push_str(":\"percentiles are exact only for retained samples\"},");
        json_string(&mut out, "clocks");
        out.push_str(":{");
        json_string(&mut out, "wall");
        out.push_str(":\"std::time::Instant\",");
        json_string(&mut out, "cpu");
        out.push(':');
        json_string(&mut out, clock::cpu_clock_source());
        out.push(',');
        json_string(&mut out, "cpu_resolution_ns");
        match clock::cpu_clock_resolution_ns() {
            Some(resolution) => {
                let _ = write!(out, ":{}}}", resolution);
            }
            None => out.push_str(":null}"),
        }
        out.push(',');
        json_string(&mut out, "allocator");
        out.push_str(":{");
        json_bool(
            &mut out,
            "feature_available",
            self.allocator.feature_available,
        );
        out.push(',');
        json_bool(&mut out, "installed", self.allocator.installed);
        out.push(',');
        json_bool(&mut out, "active", self.allocator.active());
        out.push(',');
        json_string(&mut out, "census");
        out.push(':');
        json_string(&mut out, self.allocator.census);
        out.push(',');
        json_string(&mut out, "copy_scope");
        out.push(':');
        json_string(&mut out, self.allocator.copy_scope);
        out.push(',');
        let _ = write!(
            out,
            "\"allocations\":{},\"deallocations\":{},\"reallocations\":{},\"bytes_allocated\":{},\"bytes_freed\":{},\"live_bytes\":{},\"copy_operations\":{},\"copy_bytes\":{}}}",
            self.allocator.allocations,
            self.allocator.deallocations,
            self.allocator.reallocations,
            self.allocator.bytes_allocated,
            self.allocator.bytes_freed,
            self.allocator.live_bytes,
            self.allocator.copy_operations,
            self.allocator.copy_bytes,
        );
        out.push(',');
        json_string(&mut out, "scopes");
        out.push_str(":[");
        for (index, scope) in self.summary().iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push('{');
            json_string(&mut out, "name");
            out.push(':');
            json_string(&mut out, &scope.name);
            out.push(',');
            json_string(&mut out, "category");
            out.push(':');
            json_string(&mut out, &scope.category);
            let _ = write!(
                out,
                ",\"count\":{},\"deadline_misses\":{},\"deadlines_checked\":{},\"out_of_order_spans\":{},",
                scope.count,
                scope.deadline_misses,
                scope.deadlines_checked,
                scope.out_of_order_spans
            );
            json_string(&mut out, "wall_ns");
            out.push(':');
            metric_json(&mut out, &scope.wall_ns);
            for (name, metric) in [
                ("inclusive_cpu_ns", &scope.inclusive_cpu_ns),
                ("exclusive_cpu_ns", &scope.exclusive_cpu_ns),
                ("wait_ns", &scope.wait_ns),
            ] {
                out.push(',');
                json_string(&mut out, name);
                out.push(':');
                match metric {
                    Some(metric) => metric_json(&mut out, metric),
                    None => out.push_str("null"),
                }
            }
            out.push('}');
        }
        out.push_str("],");
        json_string(&mut out, "raw_spans");
        out.push(':');
        if include_raw {
            out.push('[');
            for (index, record) in self.records.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push('{');
                for (key, value) in [
                    ("name", record.name.as_str()),
                    ("category", record.category.as_str()),
                    ("thread", record.thread.as_str()),
                ] {
                    json_string(&mut out, key);
                    out.push(':');
                    json_string(&mut out, value);
                    out.push(',');
                }
                let _ = write!(out, "\"wall_ns\":{},\"inclusive_cpu_ns\":", record.wall_ns);
                optional_number(&mut out, record.inclusive_cpu_ns);
                out.push_str(",\"exclusive_cpu_ns\":");
                optional_number(&mut out, record.exclusive_cpu_ns);
                out.push_str(",\"wait_ns\":");
                optional_number(&mut out, record.wait_ns);
                out.push_str(",\"deadline_ns\":");
                optional_number(&mut out, record.deadline_ns);
                let _ = write!(
                    out,
                    ",\"deadline_missed\":{},\"out_of_order\":{}}}",
                    record.deadline_missed, record.out_of_order
                );
            }
            out.push(']');
        } else {
            out.push_str("null");
        }
        out.push('}');
        out
    }

    /// Writes `prefix.json` and `prefix.csv` into `dir`.
    pub fn write_files(
        &self,
        dir: &Path,
        prefix: &str,
        include_raw: bool,
    ) -> io::Result<(PathBuf, PathBuf)> {
        std::fs::create_dir_all(dir)?;
        let json_path = dir.join(format!("{prefix}.json"));
        let csv_path = dir.join(format!("{prefix}.csv"));
        std::fs::write(&json_path, self.to_json(include_raw))?;
        std::fs::write(&csv_path, self.to_csv())?;
        Ok((json_path, csv_path))
    }
}

fn optional_number(out: &mut String, value: Option<u64>) {
    match value {
        Some(value) => {
            let _ = write!(out, "{value}");
        }
        None => out.push_str("null"),
    }
}

/// Writes one `MetricSummary` as JSON. Public so harness binaries can reuse it.
pub fn metric_json(out: &mut String, metric: &MetricSummary) {
    let _ = write!(
        out,
        "{{\"samples\":{},\"min_ns\":{},\"p50_ns\":{},\"p95_ns\":{},\"p99_ns\":{},\"max_ns\":{},\"mean_ns\":{},\"sum_ns\":{},\"method\":\"exact_nearest_rank\"}}",
        metric.samples,
        metric.min_ns,
        metric.p50_ns,
        metric.p95_ns,
        metric.p99_ns,
        metric.max_ns,
        metric.mean_ns,
        metric.sum_ns,
    );
}

fn json_bool(out: &mut String, key: &str, value: bool) {
    json_string(out, key);
    out.push(':');
    out.push_str(if value { "true" } else { "false" });
}

/// Escapes a string for JSON. Public so harness binaries can reuse the writer.
pub fn json_string(out: &mut String, value: &str) {
    out.push('"');
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            character if character < '\u{20}' => {
                let _ = write!(out, "\\u{:04x}", character as u32);
            }
            character => out.push(character),
        }
    }
    out.push('"');
}

fn csv(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::allocation_snapshot;

    fn record(name: &str, wall_ns: u64) -> SpanRecord {
        SpanRecord {
            name: name.to_owned(),
            category: "test".to_owned(),
            thread: "main".to_owned(),
            wall_ns,
            inclusive_cpu_ns: Some(wall_ns / 2),
            exclusive_cpu_ns: Some(wall_ns / 4),
            wait_ns: Some(wall_ns / 2),
            deadline_ns: None,
            deadline_missed: false,
            out_of_order: false,
        }
    }

    fn data(records: Vec<SpanRecord>) -> ProfileData {
        ProfileData {
            records,
            allocator: allocation_snapshot(),
            dropped_samples: 0,
            sample_limit: 100,
            collection_active: true,
        }
    }

    #[test]
    fn csv_rows_mark_exact_percentiles_and_completeness() {
        let data = data(vec![record("a", 10), record("a", 20)]);
        let csv = data.to_csv();
        assert!(csv.starts_with("scope,category,metric,samples,min_ns,p50_ns,p95_ns,p99_ns"));
        assert!(
            csv.contains("a,test,wall_ns,2,10,10,20,20,20,15,30,0,0,0,0,true,exact_nearest_rank")
        );
    }

    #[test]
    fn csv_and_json_expose_dropped_samples() {
        let mut data = data(vec![record("a", 10)]);
        data.dropped_samples = 7;
        assert!(!data.complete());
        assert!(data.to_csv().contains(",7,false,exact_nearest_rank"));
        let json = data.to_json(false);
        assert!(json.contains("\"dropped_samples\":7"));
        assert!(json.contains("\"complete\":false"));
        assert!(json.contains("\"percentile_scope\":\"retained_samples_only\""));
    }

    #[test]
    fn json_is_parseable_and_declares_collection_state() {
        let data = data(vec![record("a", 10)]);
        let value: serde_json::Value = serde_json::from_str(&data.to_json(true)).unwrap();
        assert_eq!(value["schema"], "sl-profiling/2");
        assert_eq!(value["mode"]["collection_active_at_collect"]["value"], true);
        assert_eq!(value["completeness"]["dropped_samples"], 0);
        assert_eq!(value["completeness"]["complete"], true);
    }

    #[test]
    fn json_escapes_names_and_can_omit_raw_spans() {
        let data = data(vec![record("quote\"name", 42)]);
        let compact = data.to_json(false);
        assert!(compact.contains("quote\\\"name"));
        assert!(compact.contains("\"raw_spans\":null"));
        let full = data.to_json(true);
        assert!(full.contains("\"raw_spans\":[{"));
        assert!(full.contains("\"out_of_order\":false"));
    }

    #[test]
    fn writes_both_files() {
        let root = std::env::temp_dir().join(format!("sl-profiling-report-{}", std::process::id()));
        let data = data(vec![record("write_test", 7)]);
        let (json, csv) = data.write_files(&root, "sample", true).unwrap();
        assert!(
            std::fs::read_to_string(json)
                .unwrap()
                .contains("write_test")
        );
        assert!(std::fs::read_to_string(csv).unwrap().contains("write_test"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(feature = "profiling")]
    #[test]
    fn report_guard_writes_on_drop_and_records_are_not_collected_without_output() {
        let _test_guard = crate::collector::TEST_COLLECTION_LOCK.lock().unwrap();
        let root = std::env::temp_dir().join(format!("sl-profiling-guard-{}", std::process::id()));
        {
            let _disabled = ReportGuard::new(None, "no_output");
            assert!(!crate::collector::collection_enabled());
        }
        {
            let _guard = ReportGuard::new(Some(root.clone()), "guard_test");
            assert!(crate::collector::collection_enabled());
        }
        assert!(!crate::collector::collection_enabled());
        assert!(root.join("guard_test.json").is_file());
        assert!(root.join("guard_test.csv").is_file());
        assert!(!root.join("no_output.json").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(not(feature = "profiling"))]
    #[test]
    fn disabled_report_guard_creates_nothing() {
        let root = std::env::temp_dir().join(format!("sl-profiling-guard-{}", std::process::id()));
        {
            let _guard = ReportGuard::new(Some(root.clone()), "guard_test");
        }
        assert!(!root.join("guard_test.json").exists());
        assert!(!root.join("guard_test.csv").exists());
        assert!(!crate::collection_enabled());
    }

    #[cfg(feature = "profiling")]
    #[test]
    fn report_marks_still_open_spans_as_incomplete() {
        let _test_guard = crate::collector::TEST_COLLECTION_LOCK.lock().unwrap();
        let _ = crate::collector::collect_records();
        let root = std::env::temp_dir().join(format!("sl-profiling-open-{}", std::process::id()));
        let guard = ReportGuard::new(Some(root.clone()), "open");
        let span = crate::begin(crate::Scope::new("open", "test"));
        drop(guard);
        let report = std::fs::read_to_string(root.join("open.json")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&report).unwrap();
        assert_eq!(value["completeness"]["dropped_samples"], 1);
        assert_eq!(value["completeness"]["complete"], false);
        assert!(!crate::start_collection(10).is_active());
        drop(span);
        assert_eq!(crate::collect_records().dropped_samples, 1);
        assert!(crate::start_collection(10).is_active());
        let _ = std::fs::remove_dir_all(root);
    }
}
