//! Allocation census for the same workloads as runtime_session. Use runtime_session for timing.

#[path = "runtime_session.rs"]
mod runtime_session;

use runtime_session::log;

#[cfg(feature = "profiling")]
#[global_allocator]
static ALLOCATOR: sl_profiling::CountingAllocator = sl_profiling::CountingAllocator;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(feature = "profiling")]
    sl_profiling::mark_counting_allocator_installed();
    runtime_session::main()
}
