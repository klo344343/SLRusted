//! CPU-capacity detection and the external budget interface.
//!
//! Detection is advisory: it reads affinity-dependent counts, Linux cgroup files and Linux CPU
//! topology, then converts everything to conservative integer core-equivalents. Hardware threads
//! are **not** treated as full physical cores unless topology proves otherwise. The host
//! coordinator can override the result through [`ExternalCpuBudget`], which is the supported way
//! to account for several server instances sharing one VPS.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::time::Duration;

use crate::types::{ConfigError, Fraction, micros};

const ONE_MILLION: u32 = 1_000_000;

pub const LIMIT_AFFINITY_APPROXIMATE: &str =
    "affinity is only known as a processor count on this platform";
pub const LIMIT_SMT_TOPOLOGY_UNKNOWN: &str =
    "SMT topology unavailable; assuming two hardware threads per physical core";
pub const LIMIT_HYBRID_WEIGHTS_UNKNOWN: &str =
    "hybrid core performance weights unavailable; all cores counted equally";
pub const LIMIT_CGROUP_UNREADABLE: &str =
    "Linux cgroup CPU limits could not be read; relying on the affinity count";
pub const LIMIT_TOPOLOGY_UNREADABLE: &str =
    "physical-core topology could not be read; falling back to a conservative thread count";

/// CPU capacity available to this process, expressed in core-equivalents (`1_000_000` = one core).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuCapacity {
    /// Logical processors available to the process (affinity-aware where the OS exposes it).
    pub logical_cpus: usize,
    /// Conservative number of full core-equivalents. Never zero.
    pub core_micros: u32,
}

impl CpuCapacity {
    #[must_use]
    pub fn new(logical_cpus: usize, core_micros: u32) -> Self {
        Self {
            logical_cpus: logical_cpus.max(1),
            core_micros: core_micros.max(1),
        }
    }

    /// Capacity left for a shared worker pool after reserving slots for the authoritative
    /// owner and another executor such as Rapier. Recompute when the reservation changes.
    /// Returns `None` when either the logical or core-equivalent budget is exhausted.
    #[must_use]
    pub fn after_reserving(self, owner_slots: usize, other_slots: usize) -> Option<Self> {
        let slots = owner_slots.saturating_add(other_slots);
        let reserved_micros = u32::try_from(slots)
            .unwrap_or(u32::MAX)
            .saturating_mul(ONE_MILLION);
        let logical_cpus = self.logical_cpus.saturating_sub(slots);
        let core_micros = self.core_micros.saturating_sub(reserved_micros);
        if logical_cpus == 0 || core_micros == 0 {
            None
        } else {
            Some(Self::new(logical_cpus, core_micros))
        }
    }

    /// Detects capacity without exposing the platform limitations.
    #[must_use]
    pub fn detect() -> Self {
        Self::detect_with_limitations().capacity
    }

    /// Detects capacity and returns textual limitations that the owner should export to the
    /// Runtime Monitor. Detection never sets affinity, creates threads or changes OS scheduling.
    #[must_use]
    pub fn detect_with_limitations() -> DetectedCapacity {
        let mut limitations = Vec::new();
        let logical = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .max(1);
        let cpuset = cpuset_list();
        let allowed_logical = cpuset.as_ref().map_or(logical, BTreeSet::len).max(1);
        let logical = logical.min(allowed_logical).max(1);

        let topology = linux_physical_cores(cpuset.as_ref());
        let quota = cgroup_quota_micros();
        if quota.is_none() && cfg!(target_os = "linux") {
            limitations.push(LIMIT_CGROUP_UNREADABLE);
        }

        let core_micros = if let Some(physical) = topology {
            if cfg!(target_os = "linux") {
                limitations.push(LIMIT_HYBRID_WEIGHTS_UNKNOWN);
            }
            core_micros_from_cores(physical)
        } else {
            // A hardware thread is not a full core. With unknown topology, assume two threads
            // per core and round down; one logical processor still gets one slot.
            if logical > 1 {
                limitations.push(LIMIT_SMT_TOPOLOGY_UNKNOWN);
            }
            limitations.push(LIMIT_TOPOLOGY_UNREADABLE);
            if cfg!(target_os = "windows") {
                limitations.push(LIMIT_AFFINITY_APPROXIMATE);
            }
            core_micros_from_cores((logical / 2).max(1))
        };
        let core_micros = quota.map_or(core_micros, |q| core_micros.min(q));
        let capacity = Self::new(logical, core_micros.max(1));
        DetectedCapacity {
            capacity,
            limitations,
        }
    }

    /// Applies the external budget and derives a per-window core budget.
    ///
    /// Headroom is **not** applied here. It lives in [`crate::policy::Controller::fraction`] so it
    /// is charged exactly once. Applying it here as well would silently halve the budget on hosts
    /// with 15% reserved headroom.
    #[must_use]
    pub fn effective(
        self,
        external: Option<ExternalCpuBudget>,
        window: Duration,
    ) -> EffectiveCapacity {
        let suspended = external.is_some_and(|budget| budget.suspend);
        let mut core_micros = self.core_micros;
        let mut worker_limit = self.logical_cpus;
        if let Some(budget) = external.filter(|_| !suspended) {
            core_micros = mul_micros(core_micros, budget.fraction);
            if let Some(limit) = budget.max_workers {
                worker_limit = worker_limit.min(limit);
            }
        }
        if suspended {
            core_micros = 0;
        }

        // A tiny quota may produce less than one core. Keep one worker slot so mandatory work
        // still has an execution boundary; its overrun is reported explicitly by the engine.
        let workers_by_capacity = core_micros.div_ceil(ONE_MILLION).max(1) as usize;
        let max_workers = worker_limit.max(1).min(workers_by_capacity);
        let window_ns = ((micros(window) as u128 * 1_000).min(u64::MAX as u128)) as u64;
        let budget_ns = ((window_ns as u128 * core_micros as u128) / ONE_MILLION as u128)
            .min(u64::MAX as u128) as u64;

        EffectiveCapacity {
            core_micros,
            max_workers,
            budget_ns,
            suspended,
        }
    }
}

impl fmt::Display for CpuCapacity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}.{:06} core-equivalents of {} logical processors",
            self.core_micros / ONE_MILLION,
            self.core_micros % ONE_MILLION,
            self.logical_cpus
        )
    }
}

#[cfg(test)]
mod reservation_tests {
    use super::CpuCapacity;

    #[test]
    fn reservations_share_capacity_without_rounding_up_or_overflow() {
        let total = CpuCapacity::new(8, 5_500_000);
        assert_eq!(
            total.after_reserving(1, 2),
            Some(CpuCapacity::new(5, 2_500_000))
        );
        assert_eq!(
            total.after_reserving(1, 3),
            Some(CpuCapacity::new(4, 1_500_000))
        );
        assert_eq!(total.after_reserving(1, 5), None);
        assert_eq!(total.after_reserving(1, usize::MAX), None);
        assert_eq!(CpuCapacity::new(2, 8_000_000).after_reserving(1, 1), None);
    }
}

/// Detection result with the reasons why the estimate may be conservative.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedCapacity {
    pub capacity: CpuCapacity,
    pub limitations: Vec<&'static str>,
}

/// CPU budget published by a future host coordinator.
///
/// `fraction` is the share of this process's detected capacity. `max_workers` is an optional
/// hard cap on concurrently active Rust workers; `revision` lets the scheduler reject stale
/// updates and explain a change. `suspend` lets a coordinator pause one instance without sending
/// an invalid zero fraction. `lease` is an optional heartbeat deadline on the owner clock; an
/// expired lease is diagnosed but never silently removed, because losing a coordinator must not
/// make one instance consume a whole shared VPS. The engine accepts this value on a decision
/// boundary only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExternalCpuBudget {
    pub fraction: Fraction,
    pub max_workers: Option<usize>,
    pub revision: u64,
    pub suspend: bool,
    pub lease: Option<Duration>,
}

impl ExternalCpuBudget {
    pub fn new(
        fraction: Fraction,
        max_workers: Option<usize>,
        revision: u64,
    ) -> Result<Self, ConfigError> {
        if fraction == Fraction::ZERO {
            return Err(ConfigError::EmptyFraction);
        }
        if max_workers == Some(0) {
            return Err(ConfigError::ZeroBudget);
        }
        Ok(Self {
            fraction,
            max_workers,
            revision,
            suspend: false,
            lease: None,
        })
    }

    /// A coordinator that only knows a share and does not cap worker slots.
    pub fn share(fraction: Fraction, revision: u64) -> Result<Self, ConfigError> {
        Self::new(fraction, None, revision)
    }

    /// A coordinator that pauses this instance. A suspended instance keeps diagnosing but
    /// admits no tasks.
    #[must_use]
    pub const fn suspended(revision: u64) -> Self {
        Self {
            fraction: Fraction::ONE,
            max_workers: None,
            revision,
            suspend: true,
            lease: None,
        }
    }

    /// Adds a heartbeat deadline. The owner clock supplies the timestamps; the engine reports
    /// the deadline once and keeps the last known budget until the coordinator is explicitly
    /// replaced or removed.
    #[must_use]
    pub fn with_lease(mut self, lease: Duration) -> Self {
        self.lease = Some(lease.max(Duration::from_micros(1)));
        self
    }
}

/// Capacity after the external budget and window length are applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectiveCapacity {
    pub core_micros: u32,
    pub max_workers: usize,
    pub budget_ns: u64,
    pub suspended: bool,
}

fn core_micros_from_cores(cores: usize) -> u32 {
    ((cores.min(u32::MAX as usize) as u64) * ONE_MILLION as u64).min(u32::MAX as u64) as u32
}

fn mul_micros(value: u32, fraction: Fraction) -> u32 {
    ((value as u64 * fraction.get() as u64) / ONE_MILLION as u64).min(u32::MAX as u64) as u32
}

/// Number of CPUs in a Linux cpuset list such as `0-3,8,12-13`.
fn parse_cpu_list(text: &str) -> Option<BTreeSet<u32>> {
    let mut cpus = BTreeSet::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (start, end) = match part.split_once('-') {
            Some((a, b)) => (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?),
            None => {
                let value = part.parse::<u32>().ok()?;
                (value, value)
            }
        };
        if end < start || end.saturating_sub(start) > 65_535 {
            return None;
        }
        for cpu in start..=end {
            cpus.insert(cpu);
        }
    }
    (!cpus.is_empty()).then_some(cpus)
}

#[cfg(test)]
fn parse_cpu_list_count(text: &str) -> Option<usize> {
    parse_cpu_list(text).map(|cpus| cpus.len())
}

fn first_nonempty(path: &str) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn cpuset_list() -> Option<BTreeSet<u32>> {
    for path in [
        "/sys/fs/cgroup/cpuset.cpus.effective",
        "/sys/fs/cgroup/cpuset/cpuset.cpus",
    ] {
        if let Some(text) = first_nonempty(path)
            && let Some(cpus) = parse_cpu_list(&text)
        {
            return Some(cpus);
        }
    }
    None
}

/// Counts unique `(package, core)` pairs visible in `/sys/devices/system/cpu`.
fn linux_physical_cores(allowed: Option<&BTreeSet<u32>>) -> Option<usize> {
    let mut cores = BTreeSet::new();
    let entries = fs::read_dir("/sys/devices/system/cpu").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(index) = name.strip_prefix("cpu").and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if let Some(allowed) = allowed
            && !allowed.contains(&index)
        {
            continue;
        }
        let base = entry.path().join("topology");
        let package = first_nonempty(base.join("physical_package_id").to_str()?)?
            .parse::<u32>()
            .ok()?;
        let core = first_nonempty(base.join("core_id").to_str()?)?
            .parse::<u32>()
            .ok()?;
        cores.insert((package, core));
    }
    (!cores.is_empty()).then_some(cores.len())
}

/// cgroup CPU quota expressed as core-equivalents; `max`/negative quotas mean unlimited.
fn cgroup_quota_micros() -> Option<u32> {
    if let Some(text) = first_nonempty("/sys/fs/cgroup/cpu.max") {
        let mut fields = text.split_whitespace();
        let quota = fields.next()?;
        let period = fields.next()?.parse::<u64>().ok()?;
        if quota == "max" {
            return None;
        }
        let quota = quota.parse::<u64>().ok()?;
        if quota == 0 || period == 0 {
            return None;
        }
        return scaled_ratio(quota, period);
    }

    let quota = first_nonempty("/sys/fs/cgroup/cpu/cpu.cfs_quota_us")?
        .parse::<i64>()
        .ok()?;
    let period = first_nonempty("/sys/fs/cgroup/cpu/cpu.cfs_period_us")?
        .parse::<u64>()
        .ok()?;
    if quota <= 0 || period == 0 {
        return None;
    }
    scaled_ratio(quota as u64, period)
}

fn scaled_ratio(numerator: u64, denominator: u64) -> Option<u32> {
    if denominator == 0 {
        return None;
    }
    Some(
        ((numerator as u128 * ONE_MILLION as u128 / denominator as u128).min(u32::MAX as u128))
            as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cpuset_ranges_without_duplicates() {
        let cpus = parse_cpu_list("0-3,8,12-13").unwrap();
        assert_eq!(cpus.len(), 7);
        assert!(cpus.contains(&12));
        assert_eq!(parse_cpu_list_count("2"), Some(1));
        assert_eq!(parse_cpu_list_count(""), None);
        assert_eq!(parse_cpu_list_count("3-1"), None);
        assert_eq!(parse_cpu_list_count("x"), None);
    }

    #[test]
    fn effective_capacity_respects_external_budget_without_double_headroom() {
        let capacity = CpuCapacity::new(8, 4_000_000);
        let external = ExternalCpuBudget::share(Fraction::from_percent(50), 7).unwrap();
        let effective = capacity.effective(Some(external), Duration::from_millis(40));
        // 4 core-equivalents * 50% = 2 cores, 40 ms per window. The 15% headroom is applied by
        // the controller fraction, not here.
        assert_eq!(effective.core_micros, 2_000_000);
        assert_eq!(effective.max_workers, 2);
        assert_eq!(effective.budget_ns, 80_000_000);
        assert!(!effective.suspended);
    }

    #[test]
    fn sub_core_budget_keeps_one_slot() {
        let capacity = CpuCapacity::new(4, 500_000);
        let effective = capacity.effective(None, Duration::from_millis(10));
        assert_eq!(effective.core_micros, 500_000);
        assert_eq!(effective.max_workers, 1);
        assert_eq!(effective.budget_ns, 5_000_000);
    }

    #[test]
    fn suspended_budget_admits_no_work() {
        let capacity = CpuCapacity::new(8, 8_000_000);
        let effective = capacity.effective(
            Some(ExternalCpuBudget::suspended(3)),
            Duration::from_millis(50),
        );
        assert_eq!(effective.core_micros, 0);
        assert_eq!(effective.budget_ns, 0);
        assert!(effective.suspended);
    }

    #[test]
    fn external_budget_validates_inputs() {
        assert_eq!(
            ExternalCpuBudget::share(Fraction::ZERO, 1).unwrap_err(),
            ConfigError::EmptyFraction
        );
        assert_eq!(
            ExternalCpuBudget::new(Fraction::ONE, Some(0), 1).unwrap_err(),
            ConfigError::ZeroBudget
        );
    }

    #[test]
    fn injected_topology_never_counts_smt_threads_as_full_cores() {
        let logical = 12;
        let conservative = CpuCapacity::new(logical, core_micros_from_cores((logical / 2).max(1)));
        assert_eq!(conservative.core_micros, 6_000_000);
        let quota = scaled_ratio(150_000, 100_000).unwrap();
        assert_eq!(quota, 1_500_000);
        let capped = CpuCapacity::new(logical, conservative.core_micros.min(quota));
        assert_eq!(capped.core_micros, 1_500_000);
    }

    #[test]
    fn detect_never_reports_zero_capacity() {
        let detected = CpuCapacity::detect_with_limitations();
        assert!(detected.capacity.logical_cpus >= 1);
        assert!(detected.capacity.core_micros >= 1);
        // On a 12-thread host without topology the estimate must not exceed 6 core-equivalents.
        if detected.capacity.logical_cpus == 12
            && detected.limitations.contains(&LIMIT_SMT_TOPOLOGY_UNKNOWN)
        {
            assert_eq!(detected.capacity.core_micros, 6_000_000);
        }
    }
}
