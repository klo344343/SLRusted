//! Optional Rayon bridge for Rapier and other CPU libraries.
//!
//! A Rayon pool normally creates its own OS threads. Here each Rayon worker loop is submitted
//! as one long-lived job to the shared pool, so Rapier's `parallel` feature can use the same
//! worker budget without spawning a second pool. The bridge is opt-in and is not production
//! wiring: its owner must drop it before the runtime and must not submit nested jobs to the
//! same saturated pool from inside Rayon code.
//!
//! At least one pool worker is always left free. That worker can drain nested work or a
//! sequential fallback path instead of waiting for a Rayon job that can never finish. The bridge
//! is a preparation point only: it does not wire Rapier into the production server.

use std::io;
use std::sync::Arc;

use rayon::ThreadPoolBuilder;

use crate::{GroupBudget, GroupId, RuntimeHandle, SubmitError, SubmitPolicy, TaskSpec};

/// Failure while attaching a foreign compute backend to the pool.
#[derive(Clone, Debug, thiserror::Error)]
pub enum BridgeError {
    #[error("the Rayon bridge needs at least one worker")]
    ZeroWorkers,
    #[error("requested {requested} Rayon workers but the pool has {available}")]
    TooManyWorkers { requested: usize, available: usize },
    #[error("the pool has {available} workers; a bridge always needs a spare worker")]
    NoSpareWorker { available: usize },
    #[error("the Rayon bridge requires a parallel runtime")]
    SequentialRuntime,
    #[error("a Rayon bridge is already attached to group {0:?}")]
    GroupAlreadyAttached(GroupId),
    #[error("failed to submit a Rayon worker job: {0}")]
    Submit(SubmitError),
    #[error("failed to build the Rayon pool: {0}")]
    Build(String),
}

/// A Rayon pool whose worker loops occupy jobs in the shared pool.
pub struct RayonBridge {
    pool: Option<Arc<rayon::ThreadPool>>,
    runtime: RuntimeHandle,
    group: GroupId,
    workers: usize,
    previous_budget: GroupBudget,
}

impl RayonBridge {
    /// Attaches `workers` Rayon worker loops to `runtime` using `group`'s budget.
    ///
    /// The pool must have at least two workers; `workers` must leave one unoccupied worker.
    pub fn attach(
        runtime: &RuntimeHandle,
        group: GroupId,
        workers: usize,
    ) -> Result<Self, BridgeError> {
        if workers == 0 {
            return Err(BridgeError::ZeroWorkers);
        }
        let available = runtime.total_workers();
        if runtime.is_sequential() {
            return Err(BridgeError::SequentialRuntime);
        }
        if workers > available {
            return Err(BridgeError::TooManyWorkers {
                requested: workers,
                available,
            });
        }
        if workers >= available {
            return Err(BridgeError::NoSpareWorker { available });
        }
        if runtime.bridge_group_claimed(group) {
            return Err(BridgeError::GroupAlreadyAttached(group));
        }
        if !runtime.reserve_bridge_workers(group, workers) {
            return Err(BridgeError::NoSpareWorker { available });
        }

        let previous_budget = runtime.group_budget(group);
        if let Err(error) = runtime.set_group_budget(
            group,
            GroupBudget::with_in_flight(u32::try_from(workers).unwrap_or(u32::MAX), workers),
        ) {
            runtime.release_bridge_workers(group, workers);
            return Err(BridgeError::Submit(error));
        }

        let worker_runtime = runtime.clone();
        let spec = TaskSpec {
            group,
            ..TaskSpec::default()
        };
        let builder = ThreadPoolBuilder::new()
            .num_threads(workers)
            .spawn_handler({
                move |builder| {
                    let spec = spec.clone();
                    worker_runtime
                        .spawn_with_policy(spec, SubmitPolicy::Reject, move || builder.run())
                        .map_err(|error| io::Error::other(error.to_string()))?;
                    Ok(())
                }
            });

        let pool = match builder.build() {
            Ok(pool) => Arc::new(pool),
            Err(error) => {
                runtime.release_bridge_workers(group, workers);
                let _ = runtime.set_group_budget(group, previous_budget);
                return Err(BridgeError::Build(error.to_string()));
            }
        };
        Ok(Self {
            pool: Some(pool),
            runtime: runtime.clone(),
            group,
            workers,
            previous_budget,
        })
    }

    /// The pool to pass to `PhysicsWorld::physics_pipeline.set_thread_pool`.
    ///
    /// Returns `None` after the bridge is detached; callers must keep the bridge alive.
    pub fn pool(&self) -> Option<Arc<rayon::ThreadPool>> {
        self.pool.as_ref().map(Arc::clone)
    }

    /// Runs work on the bridged Rayon pool.
    pub fn install<F, R>(&self, job: F) -> R
    where
        F: FnOnce() -> R + Send,
        R: Send,
    {
        self.pool
            .as_ref()
            .expect("the bridge is still attached")
            .install(job)
    }
}

impl Drop for RayonBridge {
    fn drop(&mut self) {
        // Dropping the Rayon pool lets its worker loops return; only then may the shared pool
        // run its own shutdown barrier.
        self.pool.take();
        let _ = self
            .runtime
            .set_group_budget(self.group, self.previous_budget);
        self.runtime
            .release_bridge_workers(self.group, self.workers);
    }
}
