//! Local OS sampler used only by the monitor process.
//!
//! Per-logical-CPU load and system RAM come from `sysinfo`. The SLRusted process is matched by
//! the pid in the snapshot when available, otherwise by name. This sampling never runs inside
//! the server: it costs the monitored game nothing.

use std::time::Instant;

use serde::Serialize;
use sysinfo::{Pid, Process, ProcessesToUpdate, System};

#[derive(Clone, Debug, Default, Serialize)]
pub struct LocalProcess {
    pub pid: u32,
    /// Percent of one logical CPU, as sysinfo reports it.
    pub cpu_percent: f64,
    pub rss_bytes: u64,
    pub start_unix_secs: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct CoreLoad {
    pub name: String,
    pub usage_percent: f64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct LocalStats {
    #[serde(skip)]
    pub sampled_at: Option<Instant>,
    pub cores: Vec<CoreLoad>,
    pub physical_cores: Option<usize>,
    pub global_cpu_percent: f64,
    pub total_memory_bytes: u64,
    pub used_memory_bytes: u64,
    pub process: Option<LocalProcess>,
    pub error: Option<String>,
}

pub struct LocalSampler {
    system: Option<System>,
    pid_hint: Option<u32>,
    first_sample: bool,
    physical_cores: Option<usize>,
}

impl LocalSampler {
    pub fn new(pid_hint: Option<u32>) -> Self {
        let mut system = System::new_all().ok();
        if let Some(system) = system.as_mut() {
            system.refresh_cpu_all();
            system.refresh_memory();
            system.refresh_processes(ProcessesToUpdate::All, true);
        }
        Self {
            system,
            pid_hint,
            first_sample: true,
            physical_cores: System::physical_core_count().ok(),
        }
    }

    pub fn set_pid(&mut self, pid: Option<u32>) {
        if pid.is_some() && pid != self.pid_hint {
            self.pid_hint = pid;
            self.first_sample = true;
        }
    }

    pub fn sample(&mut self) -> LocalStats {
        let mut stats = LocalStats {
            sampled_at: Some(Instant::now()),
            physical_cores: self.physical_cores,
            ..LocalStats::default()
        };
        let Some(system) = self.system.as_mut() else {
            stats.error = Some("sysinfo could not initialise the local system reader".into());
            return stats;
        };
        system.refresh_cpu_usage();
        system.refresh_memory();
        if let Some(pid) = self.pid_hint {
            system.refresh_processes(ProcessesToUpdate::Some(&[Pid::from_u32(pid)]), true);
        }
        if system.processes().is_empty() || self.pid_hint.is_none() {
            system.refresh_processes(ProcessesToUpdate::All, true);
        }
        stats.global_cpu_percent = f64::from(system.global_cpu_usage());
        stats.total_memory_bytes = system.total_memory();
        stats.used_memory_bytes = system.used_memory();
        stats.cores = system
            .cpus()
            .iter()
            .map(|cpu| CoreLoad {
                name: cpu.name().to_owned(),
                usage_percent: f64::from(cpu.usage()),
            })
            .collect();
        stats.process = find_process(system, self.pid_hint);
        if let Some(process) = &stats.process {
            self.pid_hint.get_or_insert(process.pid);
        }
        // The very first CPU sample has no previous counters; report that instead of zero.
        if self.first_sample {
            stats.global_cpu_percent = f64::NAN;
            if let Some(process) = stats.process.as_mut() {
                process.cpu_percent = f64::NAN;
            }
            for core in &mut stats.cores {
                core.usage_percent = f64::NAN;
            }
            self.first_sample = false;
        }
        stats
    }
}

fn find_process(system: &System, pid_hint: Option<u32>) -> Option<LocalProcess> {
    if let Some(pid) = pid_hint
        && let Some(process) = system.process(Pid::from_u32(pid))
    {
        return Some(from_process(process));
    }
    let mut best: Option<&Process> = None;
    for process in system.processes().values() {
        let name = process.name().to_string_lossy().to_ascii_lowercase();
        if !name.contains("slrusted") || name.contains("sl-monitor") {
            continue;
        }
        if best.is_none_or(|current| process.memory() > current.memory()) {
            best = Some(process);
        }
    }
    best.map(from_process)
}

fn from_process(process: &Process) -> LocalProcess {
    LocalProcess {
        pid: process.pid().as_u32(),
        cpu_percent: f64::from(process.cpu_usage()),
        rss_bytes: process.memory(),
        start_unix_secs: process.start_time(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_sample_has_a_core_list_and_bounded_values() {
        let mut sampler = LocalSampler::new(None);
        let stats = sampler.sample();
        assert!(!stats.cores.is_empty());
        assert!(stats.total_memory_bytes > 0);
        assert!(stats.used_memory_bytes <= stats.total_memory_bytes);
    }
}
