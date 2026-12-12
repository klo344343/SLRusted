//! Exact summary statistics over raw span samples.
//!
//! Unlike `sl-metrics` histograms this module keeps every retained sample, so
//! p50/p95/p99/max are exact nearest-rank values instead of histogram bucket
//! upper bounds. The caller must carry `dropped_samples` alongside these
//! summaries: nonzero drops make the percentiles incomplete, even though they
//! remain exact for the samples actually retained.

use crate::collector::SpanRecord;

/// Exact statistics for one measured value (wall, CPU or wait time).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetricSummary {
    pub samples: usize,
    pub min_ns: u64,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
    pub max_ns: u64,
    /// Rounded down; the exact sum is available as `sum_ns`.
    pub mean_ns: u64,
    pub sum_ns: u128,
}

/// Nearest-rank percentile of an already sorted slice.
///
/// Returns `None` for an empty slice. Uses `ceil(p / 100 * n)` as the rank, i.e.
/// `p50` of `[1, 2, 3, 4]` is `2` and `p95` is `4`. No interpolation or buckets
/// are involved, which makes the result reproducible across runs.
pub fn percentile_exact(sorted: &[u64], percentile: u8) -> Option<u64> {
    assert!((1..=100).contains(&percentile), "percentile out of range");
    if sorted.is_empty() {
        return None;
    }
    let rank = sorted.len() as u64 * percentile as u64;
    let index = rank.div_ceil(100) - 1;
    sorted.get(index as usize).copied()
}

impl MetricSummary {
    /// Builds a summary from unsorted samples; the input slice is sorted in place.
    pub fn from_samples(samples: &mut [u64]) -> Option<Self> {
        if samples.is_empty() {
            return None;
        }
        samples.sort_unstable();
        let sum: u128 = samples.iter().map(|sample| u128::from(*sample)).sum();
        Some(Self {
            samples: samples.len(),
            min_ns: samples[0],
            p50_ns: percentile_exact(samples, 50)?,
            p95_ns: percentile_exact(samples, 95)?,
            p99_ns: percentile_exact(samples, 99)?,
            max_ns: *samples.last()?,
            mean_ns: (sum / samples.len() as u128) as u64,
            sum_ns: sum,
        })
    }
}

/// Aggregated measurements for one scope (name + category).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeSummary {
    pub name: String,
    pub category: String,
    pub count: usize,
    pub wall_ns: MetricSummary,
    pub inclusive_cpu_ns: Option<MetricSummary>,
    pub exclusive_cpu_ns: Option<MetricSummary>,
    pub wait_ns: Option<MetricSummary>,
    pub deadline_misses: usize,
    pub deadlines_checked: usize,
    pub out_of_order_spans: usize,
}

/// Groups retained records by scope and computes exact summaries.
pub fn summarize(records: &[SpanRecord]) -> Vec<ScopeSummary> {
    let mut grouped: std::collections::BTreeMap<(String, String), Vec<&SpanRecord>> =
        std::collections::BTreeMap::new();
    for record in records {
        grouped
            .entry((record.name.clone(), record.category.clone()))
            .or_default()
            .push(record);
    }

    grouped
        .into_iter()
        .filter_map(|((name, category), group)| {
            let mut wall: Vec<u64> = group.iter().map(|record| record.wall_ns).collect();
            let wall_ns = MetricSummary::from_samples(&mut wall)?;
            let mut inclusive: Vec<u64> = group
                .iter()
                .filter_map(|record| record.inclusive_cpu_ns)
                .collect();
            let mut exclusive: Vec<u64> = group
                .iter()
                .filter_map(|record| record.exclusive_cpu_ns)
                .collect();
            let mut wait: Vec<u64> = group.iter().filter_map(|record| record.wait_ns).collect();
            Some(ScopeSummary {
                count: group.len(),
                name,
                category,
                wall_ns,
                inclusive_cpu_ns: MetricSummary::from_samples(&mut inclusive),
                exclusive_cpu_ns: MetricSummary::from_samples(&mut exclusive),
                wait_ns: MetricSummary::from_samples(&mut wait),
                deadline_misses: group.iter().filter(|record| record.deadline_missed).count(),
                deadlines_checked: group
                    .iter()
                    .filter(|record| record.deadline_ns.is_some())
                    .count(),
                out_of_order_spans: group.iter().filter(|record| record.out_of_order).count(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_percentiles_are_exact() {
        let values = [5, 1, 4, 2, 3];
        let mut sorted = values;
        sorted.sort_unstable();
        assert_eq!(percentile_exact(&sorted, 50), Some(3));
        assert_eq!(percentile_exact(&sorted, 95), Some(5));
        assert_eq!(percentile_exact(&sorted, 99), Some(5));
        assert_eq!(percentile_exact(&[], 50), None);
    }

    #[test]
    fn nearest_rank_does_not_interpolate_or_round_down() {
        let values: Vec<u64> = (1..=100).collect();
        assert_eq!(percentile_exact(&values, 50), Some(50));
        assert_eq!(percentile_exact(&values, 95), Some(95));
        assert_eq!(percentile_exact(&values, 99), Some(99));
        assert_eq!(percentile_exact(&[1, 2, 3, 4], 50), Some(2));
    }

    #[test]
    fn summary_reports_all_requested_quantiles_and_sum() {
        let summary = MetricSummary::from_samples(&mut [9, 1, 5, 3]).unwrap();
        assert_eq!(summary.min_ns, 1);
        assert_eq!(summary.p50_ns, 3);
        assert_eq!(summary.p95_ns, 9);
        assert_eq!(summary.p99_ns, 9);
        assert_eq!(summary.max_ns, 9);
        assert_eq!(summary.sum_ns, 18);
    }
}
