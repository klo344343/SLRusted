//! Runtime configuration and CPU-capacity detection.
//!
//! The pool never pins threads to cores. Affinity and cgroup data only cap the number of
//! long-lived workers so that existing network, console and CLR threads keep headroom.

#[cfg(any(target_os = "linux", test))]
use std::collections::BTreeSet;
use std::time::Duration;

/// Hard ceiling for one pool. Prevents an accidental spawn storm on large hosts.
pub const MAX_WORKERS: usize = 64;
/// Default total number of queued jobs across injection queues and worker deques.
pub const DEFAULT_QUEUE_CAPACITY: usize = 4096;
/// Default limit for nested job submission depth.
pub const DEFAULT_MAX_NESTING: usize = 8;

/// Whether jobs are executed by worker threads or inline in submission order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ExecutionMode {
    /// No worker threads. Every job runs inline on the submitting thread.
    Sequential,
    /// A fixed set of long-lived workers with work stealing.
    #[default]
    Parallel,
}

impl ExecutionMode {
    /// `true` only for the inline fallback.
    pub const fn is_sequential(self) -> bool {
        matches!(self, Self::Sequential)
    }
}

/// What a submission does when the bounded queue is full.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SubmitPolicy {
    /// Refuse the job and return [`SubmitError::QueueFull`](crate::SubmitError::QueueFull).
    #[default]
    Reject,
    /// A worker assists queued work while waiting; an external submitter parks on the condvar.
    /// A structurally stuck queue is rejected instead of waiting forever.
    Block,
    /// Run the job on the submitting thread. Callers must opt into this explicitly.
    RunInline,
}

/// Configuration for [`Runtime::new`](crate::Runtime::new).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeConfig {
    pub(crate) mode: ExecutionMode,
    /// `0` means auto-detect; otherwise the exact persistent worker count.
    pub(crate) workers: usize,
    /// CPUs kept free for existing server threads and the CLR when auto-detecting.
    pub(crate) reserve_threads: usize,
    pub(crate) queue_capacity: usize,
    /// `0` disables the byte budget; callers with dynamic payloads must set it explicitly.
    pub(crate) queue_byte_budget: usize,
    pub(crate) max_nesting: usize,
    pub(crate) submit_policy: SubmitPolicy,
    pub(crate) park_timeout: Duration,
    pub(crate) thread_name: String,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            mode: ExecutionMode::Parallel,
            workers: 0,
            reserve_threads: 2,
            queue_capacity: DEFAULT_QUEUE_CAPACITY,
            queue_byte_budget: 0,
            max_nesting: DEFAULT_MAX_NESTING,
            submit_policy: SubmitPolicy::Reject,
            park_timeout: Duration::from_millis(25),
            thread_name: "slr-worker".to_owned(),
        }
    }
}

impl RuntimeConfig {
    /// A fallback that spawns no threads and executes every job inline.
    pub fn sequential() -> Self {
        Self {
            mode: ExecutionMode::Sequential,
            workers: 0,
            reserve_threads: 0,
            ..Self::default()
        }
    }

    /// Exact worker count. `0` keeps auto-detection.
    pub fn with_workers(mut self, workers: usize) -> Self {
        self.workers = workers;
        self
    }

    /// CPUs reserved for non-pool threads during auto-detection.
    pub fn with_reserve_threads(mut self, reserve: usize) -> Self {
        self.reserve_threads = reserve;
        self
    }

    /// Maximum number of jobs waiting in all queues combined.
    pub fn with_queue_capacity(mut self, capacity: usize) -> Self {
        self.queue_capacity = capacity;
        self
    }

    /// Maximum estimated bytes held in all queues. `0` leaves only the task-count limit active.
    ///
    /// The pool does not measure payload size. Subsystems with dynamic payloads must set
    /// `TaskSpec::estimated_bytes`; a zero estimate means the caller accepts the task-count-only
    /// contract.
    pub fn with_queue_byte_budget(mut self, bytes: usize) -> Self {
        self.queue_byte_budget = bytes;
        self
    }

    /// Maximum nested submission depth, counted from the owner thread as zero.
    pub fn with_max_nesting(mut self, depth: usize) -> Self {
        self.max_nesting = depth;
        self
    }

    /// Overload policy used by submissions without an explicit policy.
    pub fn with_submit_policy(mut self, policy: SubmitPolicy) -> Self {
        self.submit_policy = policy;
        self
    }

    /// Upper bound for one idle condvar wait. Wake-ups from submissions are immediate.
    pub fn with_park_timeout(mut self, timeout: Duration) -> Self {
        self.park_timeout = timeout;
        self
    }

    /// Prefix for worker thread names.
    pub fn with_thread_name(mut self, name: impl Into<String>) -> Self {
        self.thread_name = name.into();
        self
    }

    /// Effective persistent worker count after config validation.
    pub fn resolved_workers(&self) -> usize {
        match self.mode {
            ExecutionMode::Sequential => 0,
            ExecutionMode::Parallel if self.workers > 0 => self.workers.min(MAX_WORKERS),
            ExecutionMode::Parallel => recommended_workers(self.reserve_threads),
        }
    }

    /// Rejects impossible settings before any thread is created.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.mode == ExecutionMode::Parallel && self.workers > MAX_WORKERS {
            return Err(ConfigError::TooManyWorkers {
                requested: self.workers,
                maximum: MAX_WORKERS,
            });
        }
        if self.queue_capacity == 0 {
            return Err(ConfigError::ZeroQueueCapacity);
        }
        if self.max_nesting == 0 {
            return Err(ConfigError::ZeroNestingLimit);
        }
        if self.park_timeout.is_zero() {
            return Err(ConfigError::ZeroParkTimeout);
        }
        Ok(())
    }
}

/// Invalid pool settings.
#[derive(Clone, Debug, thiserror::Error, Eq, PartialEq)]
pub enum ConfigError {
    #[error("worker count {requested} exceeds the hard limit {maximum}")]
    TooManyWorkers { requested: usize, maximum: usize },
    #[error("queue capacity must be greater than zero")]
    ZeroQueueCapacity,
    #[error("nested task depth limit must be greater than zero")]
    ZeroNestingLimit,
    #[error("worker park timeout must be greater than zero")]
    ZeroParkTimeout,
}

/// Conservative number of workers from the CPU capacity visible to this process.
///
/// The result is `min(available_parallelism, affinity CPUs, cgroup quota, cpuset CPUs)` minus
/// `reserve_threads`, clamped to `[1, MAX_WORKERS]`. No affinity is applied to spawned workers.
pub fn recommended_workers(reserve_threads: usize) -> usize {
    let available = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .max(1);
    let capacity = available
        .min(affinity_cpu_count().unwrap_or(available).max(1))
        .min(cgroup_cpu_limit().unwrap_or(usize::MAX).max(1))
        .min(cgroup_cpuset_count().unwrap_or(usize::MAX).max(1));
    capacity
        .saturating_sub(reserve_threads)
        .clamp(1, MAX_WORKERS)
}

/// Number of CPUs in the process affinity mask, when the platform exposes it.
pub fn affinity_cpu_count() -> Option<usize> {
    #[cfg(target_os = "linux")]
    {
        const CPU_SETSIZE: usize = 1024;
        #[repr(C)]
        struct CpuSet {
            bits: [u64; CPU_SETSIZE / 64],
        }

        unsafe extern "C" {
            fn sched_getaffinity(pid: i32, cpusetsize: usize, mask: *mut CpuSet) -> i32;
        }

        let mut set = CpuSet {
            bits: [0; CPU_SETSIZE / 64],
        };
        // SAFETY: `set` is aligned, zero-initialized and exactly `CPU_SETSIZE` bits long; the FFI
        // writes only within that buffer and reports failure with a nonzero return value.
        let result = unsafe { sched_getaffinity(0, size_of::<CpuSet>(), &mut set) };
        if result != 0 {
            return None;
        }
        Some(set.bits.iter().map(|word| word.count_ones() as usize).sum())
    }
    #[cfg(target_os = "windows")]
    {
        use std::ffi::c_void;

        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut c_void;
            fn GetProcessAffinityMask(
                process: *mut c_void,
                process_mask: *mut usize,
                system_mask: *mut usize,
            ) -> i32;
        }

        let mut process_mask = 0usize;
        let mut system_mask = 0usize;
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle that must not be closed, and both
        // mask pointers reference aligned locals that live for the whole FFI call.
        let result = unsafe {
            GetProcessAffinityMask(GetCurrentProcess(), &mut process_mask, &mut system_mask)
        };
        if result == 0 {
            return None;
        }
        Some(process_mask.count_ones() as usize)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

/// cgroup CPU quota converted to a whole-worker ceiling. Returns `None` when unlimited.
pub fn cgroup_cpu_limit() -> Option<usize> {
    #[cfg(target_os = "linux")]
    {
        if let Some(text) = read_cgroup_file("/sys/fs/cgroup/cpu.max") {
            return parse_cpu_max(&text);
        }
        let quota = read_cgroup_file("/sys/fs/cgroup/cpu/cpu.cfs_quota_us")?
            .parse::<i64>()
            .ok()?;
        let period = read_cgroup_file("/sys/fs/cgroup/cpu/cpu.cfs_period_us")?
            .parse::<i64>()
            .ok()?;
        if quota <= 0 || period <= 0 {
            return None;
        }
        Some(((quota + period - 1) / period) as usize)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Number of CPUs in the effective cpuset, when the platform exposes it.
pub fn cgroup_cpuset_count() -> Option<usize> {
    #[cfg(target_os = "linux")]
    {
        for path in [
            "/sys/fs/cgroup/cpuset.cpus.effective",
            "/sys/fs/cgroup/cpuset/cpuset.cpus",
        ] {
            if let Some(text) = read_cgroup_file(path) {
                return parse_cpu_list(&text);
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(target_os = "linux")]
fn read_cgroup_file(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_owned())
}

/// Parses cgroup v2 `cpu.max`: `"max 100000"` is unlimited, otherwise `quota/period`.
#[cfg(any(target_os = "linux", test))]
fn parse_cpu_max(text: &str) -> Option<usize> {
    let mut fields = text.split_whitespace();
    let quota = fields.next()?;
    let period = fields.next()?;
    if quota == "max" {
        return None;
    }
    let quota = quota.parse::<i64>().ok()?;
    let period = period.parse::<i64>().ok()?;
    if quota <= 0 || period <= 0 {
        return None;
    }
    Some(((quota + period - 1) / period) as usize)
}

/// Parses Linux cpuset ranges such as `"0-3,8,10-11"` into a unique CPU count.
#[cfg(any(target_os = "linux", test))]
fn parse_cpu_list(text: &str) -> Option<usize> {
    let mut cpus = BTreeSet::new();
    for item in text.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let (first, last) = match item.split_once('-') {
            Some((first, last)) => (first.parse::<usize>().ok()?, last.parse::<usize>().ok()?),
            None => {
                let cpu = item.parse::<usize>().ok()?;
                (cpu, cpu)
            }
        };
        if last < first {
            return None;
        }
        for cpu in first..=last {
            cpus.insert(cpu);
        }
    }
    if cpus.is_empty() {
        None
    } else {
        Some(cpus.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cgroup_cpu_max_handles_unlimited_fractional_and_invalid_values() {
        assert_eq!(parse_cpu_max("max 100000"), None);
        assert_eq!(parse_cpu_max("100000 100000"), Some(1));
        assert_eq!(parse_cpu_max("50000 100000"), Some(1));
        assert_eq!(parse_cpu_max("250000 100000"), Some(3));
        assert_eq!(parse_cpu_max("0 100000"), None);
        assert_eq!(parse_cpu_max("garbage 100000"), None);
    }

    #[test]
    fn cpuset_ranges_are_counted_once() {
        assert_eq!(parse_cpu_list("0-3,8,10-11"), Some(7));
        assert_eq!(parse_cpu_list("0-3,2,8,10-11"), Some(7));
        assert_eq!(parse_cpu_list("2"), Some(1));
        assert_eq!(parse_cpu_list(""), None);
        assert_eq!(parse_cpu_list("5-3"), None);
        assert_eq!(parse_cpu_list("x"), None);
    }

    #[test]
    fn configuration_is_validated_before_thread_creation() {
        assert!(RuntimeConfig::default().validate().is_ok());
        assert!(RuntimeConfig::sequential().validate().is_ok());
        assert_eq!(
            RuntimeConfig::default()
                .with_workers(MAX_WORKERS + 1)
                .validate(),
            Err(ConfigError::TooManyWorkers {
                requested: MAX_WORKERS + 1,
                maximum: MAX_WORKERS
            })
        );
        assert_eq!(
            RuntimeConfig::default().with_queue_capacity(0).validate(),
            Err(ConfigError::ZeroQueueCapacity)
        );
        assert_eq!(
            RuntimeConfig::default().with_max_nesting(0).validate(),
            Err(ConfigError::ZeroNestingLimit)
        );
        assert_eq!(
            RuntimeConfig::default()
                .with_park_timeout(Duration::ZERO)
                .validate(),
            Err(ConfigError::ZeroParkTimeout)
        );
    }

    #[test]
    fn capacity_detection_is_never_zero() {
        let detected = recommended_workers(usize::MAX);
        assert!((1..=MAX_WORKERS).contains(&detected));
    }
}
