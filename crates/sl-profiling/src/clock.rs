//! Monotonic wall clocks and per-thread/per-process CPU clocks.
//!
//! Wall time and CPU time are deliberately read from different sources. Wall time
//! includes sleeps, blocking syscalls, scheduler preemption and time spent in other
//! threads of the same process. CPU time counts only the executing thread (or all
//! threads of a process). Their difference is an upper bound on waiting for that
//! span, not a claim about where the wait occurred.

use std::time::Instant;

#[cfg(target_os = "windows")]
fn filetime_ns(high: u32, low: u32) -> u64 {
    ((u64::from(high) << 32) | u64::from(low)).saturating_mul(100)
}

/// Wall-clock timestamp. `Instant` is monotonic and unaffected by system clock changes.
#[inline]
pub fn wall_now() -> Instant {
    Instant::now()
}

/// Elapsed wall time in nanoseconds, saturated to `u64`.
#[inline]
pub fn wall_ns_since(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Human-readable CPU clock source used by this build.
pub const fn cpu_clock_source() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "GetThreadTimes/GetProcessTimes"
    }
    #[cfg(target_os = "linux")]
    {
        "clock_gettime(CLOCK_THREAD_CPUTIME_ID)/proc/<pid>/stat"
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        "unavailable"
    }
}

/// Nominal resolution of the CPU clock in nanoseconds.
pub const fn cpu_clock_resolution_ns() -> Option<u64> {
    #[cfg(target_os = "windows")]
    {
        // FILETIME ticks are 100 ns. The scheduler may update them less often.
        Some(100)
    }
    #[cfg(target_os = "linux")]
    {
        Some(1)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        None
    }
}

/// CPU time consumed by the calling thread since its start, in nanoseconds.
#[cfg(target_os = "windows")]
pub fn thread_cpu_ns() -> Option<u64> {
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    impl FileTime {
        fn ns(&self) -> u64 {
            filetime_ns(self.high, self.low)
        }
    }

    unsafe extern "system" {
        fn GetCurrentThread() -> isize;
        fn GetThreadTimes(
            thread: isize,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }

    let mut creation = FileTime::default();
    let mut exit = FileTime::default();
    let mut kernel = FileTime::default();
    let mut user = FileTime::default();
    // SAFETY: all four pointers refer to live stack values; the pseudo-handle from
    // GetCurrentThread stays valid for the lifetime of the calling thread.
    let ok = unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    (ok != 0).then(|| kernel.ns().saturating_add(user.ns()))
}

/// CPU time consumed by the calling process, in nanoseconds.
#[cfg(target_os = "windows")]
pub fn process_cpu_ns() -> Option<u64> {
    process_cpu_ns_by_pid(std::process::id())
}

/// CPU time consumed by a process, in nanoseconds.
#[cfg(target_os = "windows")]
pub fn process_cpu_ns_by_pid(pid: u32) -> Option<u64> {
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    impl FileTime {
        fn ns(&self) -> u64 {
            filetime_ns(self.high, self.low)
        }
    }

    unsafe extern "system" {
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> isize;
        fn CloseHandle(handle: isize) -> i32;
        fn GetProcessTimes(
            process: isize,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    // SAFETY: OpenProcess returns either null or an owned handle. The handle is
    // closed on every path below. All output pointers refer to live stack values.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle == 0 {
            return None;
        }
        let mut creation = FileTime::default();
        let mut exit = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        let ok = GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user);
        let _ = CloseHandle(handle);
        (ok != 0).then(|| kernel.ns().saturating_add(user.ns()))
    }
}

#[cfg(target_os = "linux")]
fn clock_gettime(clock_id: i32) -> Option<u64> {
    #[repr(C)]
    #[derive(Default)]
    struct Timespec {
        seconds: i64,
        nanoseconds: i64,
    }

    unsafe extern "C" {
        fn clock_gettime(clock_id: i32, time: *mut Timespec) -> i32;
    }

    let mut time = Timespec::default();
    // SAFETY: `time` is a valid, writable Timespec for the duration of the call.
    let ok = unsafe { clock_gettime(clock_id, &mut time) };
    if ok != 0 || time.seconds < 0 || time.nanoseconds < 0 {
        return None;
    }
    Some(
        (time.seconds as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(time.nanoseconds as u64),
    )
}

/// CPU time consumed by the calling thread since its start, in nanoseconds.
#[cfg(target_os = "linux")]
pub fn thread_cpu_ns() -> Option<u64> {
    const CLOCK_THREAD_CPUTIME_ID: i32 = 3;
    clock_gettime(CLOCK_THREAD_CPUTIME_ID)
}

/// CPU time consumed by the calling process, in nanoseconds.
#[cfg(target_os = "linux")]
pub fn process_cpu_ns() -> Option<u64> {
    const CLOCK_PROCESS_CPUTIME_ID: i32 = 2;
    clock_gettime(CLOCK_PROCESS_CPUTIME_ID)
}

/// CPU time consumed by a process, in nanoseconds, read from `/proc`.
#[cfg(target_os = "linux")]
pub fn process_cpu_ns_by_pid(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The comm field is parenthesized and may itself contain spaces and ')' characters.
    let end_comm = stat.rfind(')')? + 1;
    let fields: Vec<&str> = stat[end_comm..].split_whitespace().collect();
    // After ')' the fields start with state (field 3); utime/stime are fields 14/15.
    let utime = fields.get(11)?.parse::<u64>().ok()?;
    let stime = fields.get(12)?.parse::<u64>().ok()?;

    unsafe extern "C" {
        fn sysconf(name: i32) -> i64;
    }
    const SC_CLK_TCK: i32 = 2;
    // SAFETY: sysconf takes no pointers and is safe to call with a valid name.
    let ticks_per_second = unsafe { sysconf(SC_CLK_TCK) };
    let ticks_per_second = if ticks_per_second > 0 {
        ticks_per_second as u64
    } else {
        100
    };
    Some(utime.saturating_add(stime).saturating_mul(1_000_000_000) / ticks_per_second)
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub fn thread_cpu_ns() -> Option<u64> {
    None
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub fn process_cpu_ns() -> Option<u64> {
    None
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub fn process_cpu_ns_by_pid(_pid: u32) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[cfg(target_os = "windows")]
    #[test]
    fn filetime_ticks_are_converted_to_nanoseconds() {
        assert_eq!(filetime_ns(0, 123), 12_300);
        assert_eq!(filetime_ns(1, 0), (1_u64 << 32) * 100);
        assert_eq!(filetime_ns(u32::MAX, u32::MAX), u64::MAX);
    }

    #[test]
    fn wall_clock_is_monotonic() {
        let start = wall_now();
        let first = wall_ns_since(start);
        let second = wall_ns_since(start);
        assert!(second >= first);
    }

    #[test]
    fn thread_cpu_does_not_exceed_process_cpu() {
        let (Some(thread), Some(process)) = (thread_cpu_ns(), process_cpu_ns()) else {
            return; // Unsupported platform: no CPU clock, wall measurements still work.
        };
        assert!(
            thread <= process,
            "thread {thread} ns > process {process} ns"
        );
    }

    #[test]
    fn process_cpu_by_pid_tracks_work() {
        let pid = std::process::id();
        let Some(before) = process_cpu_ns_by_pid(pid) else {
            return; // Unsupported platform: wall measurements still work.
        };
        // Windows updates process times in scheduler ticks (~15.625 ms), so a
        // short spin can see the same value twice. A longer spin keeps the
        // assertion meaningful without depending on a single tick boundary.
        let until = Instant::now() + Duration::from_millis(250);
        let mut work = 0_u64;
        while Instant::now() < until {
            work = work.wrapping_add(std::hint::black_box(1));
        }
        std::hint::black_box(work);
        let Some(after) = process_cpu_ns_by_pid(pid) else {
            return;
        };
        assert!(
            after > before,
            "process CPU clock did not advance: {before} -> {after}"
        );
    }
}
