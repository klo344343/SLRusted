//! One shared compute runtime for SLRusted subsystems.
//!
//! The crate is isolated from the game state: callers submit closures over immutable snapshots
//! and apply returned values on the owner thread. The default parallel mode creates a fixed set
//! of long-lived workers with per-worker deques, cross-worker stealing and bounded injection
//! queues. [`Runtime::sequential`] executes the same jobs inline in submission order.
//!
//! # Example
//!
//! ```
//! use sl_worker_pool::{Runtime, RuntimeConfig};
//!
//! let runtime = Runtime::new(RuntimeConfig::default().with_workers(2))?;
//! let first = runtime.spawn(|| 20usize)?;
//! let second = runtime.spawn(|| 22usize)?;
//! assert_eq!(first.wait()? + second.wait()?, 42);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Progress contract
//!
//! The caller owns the dependency graph. A job waiting on its own handle, or a nested wait cycle
//! spanning different workers, gets [`TaskFailure::CyclicWait`]. A `depends_on` entry naming the
//! submitting task is rejected with [`SubmitError::CyclicDependency`]; declared `reads`, `writes`
//! and other dependencies are **not** ordered by the pool. The owner must form a DAG and apply
//! results in graph order. Completion order is never a commit order.
//!
//! # Lifetime and thread-safety limits
//!
//! [`Scope`] is neither `Send` nor `Sync`, and a closure borrowing a local value cannot escape
//! the scope. Both of these are compile errors:
//!
//! ```compile_fail
//! use sl_worker_pool::Scope;
//! fn assert_send<T: Send>() {}
//! fn assert_sync<T: Sync>() {}
//! assert_send::<Scope<'static>>();
//! assert_sync::<Scope<'static>>();
//! ```
//!
//! ```compile_fail
//! use sl_worker_pool::{Runtime, RuntimeConfig};
//! let runtime = Runtime::new(RuntimeConfig::default().with_workers(1)).unwrap();
//! let mut escaped: Option<Box<dyn FnOnce()>> = None;
//! runtime
//!     .scope(|scope| {
//!         let value = String::from("local");
//!         let _ = scope.spawn(|| println!("{value}"));
//!         escaped = Some(Box::new(|| println!("{value}")));
//!     })
//!     .unwrap();
//! drop(escaped);
//! ```

mod config;
mod metadata;
mod runtime;
mod telemetry;

pub use config::{
    ConfigError, DEFAULT_MAX_NESTING, DEFAULT_QUEUE_CAPACITY, ExecutionMode, MAX_WORKERS,
    RuntimeConfig, SubmitPolicy, affinity_cpu_count, cgroup_cpu_limit, cgroup_cpuset_count,
    recommended_workers,
};
pub use metadata::{
    GroupBudget, GroupId, Lane, ResourceId, TaskId, TaskSpec, default_group_budget,
};
pub use runtime::{
    JoinHandle, Runtime, RuntimeError, RuntimeHandle, Scope, ScopeError, SubmitError, TaskFailure,
};
pub use telemetry::RuntimeStats;

#[cfg(feature = "rayon-bridge")]
mod bridge;
#[cfg(feature = "rayon-bridge")]
pub use bridge::{BridgeError, RayonBridge};
