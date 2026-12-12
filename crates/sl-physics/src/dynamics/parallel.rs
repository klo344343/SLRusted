//! Optional runtime selection for Rapier's step backend.
//!
//! The production default is sequential: no extra worker threads are created by this crate.
//! The `rapier-parallel` feature compiles Rapier's Rayon paths in; selecting
//! [`PhysicsMode::Parallel`] then uses one persistent, dedicated pool. Pools are built once when
//! the mode is selected and reused by every step, so a physics tick never spawns threads.

use std::str::FromStr;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};

use rapier3d::prelude as r;
use thiserror::Error;

/// How a Rapier step is executed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PhysicsMode {
    /// One worker. This is the default in every build.
    #[default]
    Sequential,
    /// Rapier's parallel broad/narrow phase and solver on a dedicated pool of `workers` threads.
    Parallel {
        #[allow(missing_docs)]
        workers: usize,
    },
}

impl PhysicsMode {
    /// Builds a parallel mode, rejecting a zero-sized pool.
    pub fn with_workers(workers: usize) -> Result<Self, PhysicsModeError> {
        if workers == 0 {
            return Err(PhysicsModeError::ZeroWorkers);
        }
        Ok(Self::Parallel { workers })
    }

    /// Number of workers the mode asks for.
    pub fn workers(self) -> usize {
        match self {
            Self::Sequential => 1,
            Self::Parallel { workers } => workers,
        }
    }
}

#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum PhysicsModeError {
    #[error("unknown physics mode {0:?}; expected seq or par")]
    Unknown(String),
    #[error("Rapier worker count must be greater than zero")]
    ZeroWorkers,
    #[error("parallel Rapier physics requires the sl-physics/rapier-parallel feature")]
    ParallelUnavailable,
    #[error("a Dynamics instance using a shared compute phase cannot replace its executor")]
    SharedExecutor,
    #[cfg(feature = "rapier-parallel")]
    #[error("failed to build the Rapier worker pool: {0}")]
    Pool(String),
}

impl FromStr for PhysicsMode {
    type Err = PhysicsModeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (name, workers) = match text.split_once(':') {
            Some((name, workers)) => (
                name,
                Some(
                    workers
                        .parse::<usize>()
                        .map_err(|_| PhysicsModeError::Unknown(text.into()))?,
                ),
            ),
            None => (text, None),
        };
        match name {
            "seq" | "sequential" if workers.is_none() => Ok(Self::Sequential),
            "par" | "parallel" => match workers {
                Some(count) => Self::with_workers(count),
                None => {
                    let available =
                        std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
                    Ok(Self::Parallel { workers: available })
                }
            },
            _ => Err(PhysicsModeError::Unknown(text.into())),
        }
    }
}

/// A pool owned by one `Dynamics` instance and attached to Rapier's pipeline.
#[derive(Clone)]
pub(crate) struct PhysicsPool {
    mode: PhysicsMode,
    #[cfg(feature = "rapier-parallel")]
    pool: Option<std::sync::Arc<rapier3d::rayon::ThreadPool>>,
}

/// Persistent Rapier executor owned by the caller. Reusing it across scene builds
/// keeps worker count independent of the lifetime of any one collision world.
#[derive(Clone)]
pub struct PhysicsExecutor {
    stable: PhysicsPool,
    parallel: Option<PhysicsPool>,
    phase: Option<std::sync::Arc<ComputePhase>>,
}

/// A lease shared by the existing executors. The guard covers the synchronous pool call,
/// including its join. No simulation state lives inside the mutex.
#[derive(Default)]
pub struct ComputePhase {
    gate: Mutex<()>,
    owner: AtomicU8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum ComputePhaseOwner {
    #[default]
    Idle,
    Gameplay,
    Rapier,
}

pub struct ComputeLease<'a> {
    phase: &'a ComputePhase,
    _guard: MutexGuard<'a, ()>,
}

impl Drop for ComputeLease<'_> {
    fn drop(&mut self) {
        self.phase
            .owner
            .store(ComputePhaseOwner::Idle as u8, Ordering::Relaxed);
    }
}

impl ComputePhase {
    pub fn try_gameplay(&self) -> Option<ComputeLease<'_>> {
        let guard = match self.gate.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(err)) => err.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        Some(self.acquired(ComputePhaseOwner::Gameplay, guard))
    }

    pub(crate) fn rapier(&self) -> ComputeLease<'_> {
        let guard = self.gate.lock().unwrap_or_else(|err| err.into_inner());
        self.acquired(ComputePhaseOwner::Rapier, guard)
    }

    fn acquired<'a>(
        &'a self,
        owner: ComputePhaseOwner,
        guard: MutexGuard<'a, ()>,
    ) -> ComputeLease<'a> {
        self.owner.store(owner as u8, Ordering::Relaxed);
        ComputeLease {
            phase: self,
            _guard: guard,
        }
    }

    /// Instantaneous telemetry sample. Admission is governed by the mutex.
    pub fn owner(&self) -> ComputePhaseOwner {
        match self.owner.load(Ordering::Relaxed) {
            value if value == ComputePhaseOwner::Gameplay as u8 => ComputePhaseOwner::Gameplay,
            value if value == ComputePhaseOwner::Rapier as u8 => ComputePhaseOwner::Rapier,
            _ => ComputePhaseOwner::Idle,
        }
    }
}

impl PhysicsExecutor {
    /// Checks the feature in this crate, including Cargo feature unification.
    pub const fn parallel_compiled() -> bool {
        cfg!(feature = "rapier-parallel")
    }

    pub fn new(mode: PhysicsMode) -> Result<Self, PhysicsModeError> {
        let stable = PhysicsPool::new(PhysicsMode::Sequential)?;
        let parallel = match mode {
            PhysicsMode::Sequential => None,
            PhysicsMode::Parallel { .. } => Some(PhysicsPool::new(mode)?),
        };
        Ok(Self {
            stable,
            parallel,
            phase: None,
        })
    }

    pub fn mode(&self) -> PhysicsMode {
        self.parallel.as_ref().unwrap_or(&self.stable).mode()
    }

    pub(crate) fn pool(&self) -> PhysicsPool {
        self.stable.clone()
    }

    pub(crate) fn parallel_pool(&self) -> Option<PhysicsPool> {
        self.parallel.clone()
    }

    pub fn with_compute_phase(mut self, phase: std::sync::Arc<ComputePhase>) -> Self {
        self.phase = Some(phase);
        self
    }

    pub fn compute_phase(&self) -> Option<&std::sync::Arc<ComputePhase>> {
        self.phase.as_ref()
    }
}

impl PhysicsPool {
    pub(crate) fn new(mode: PhysicsMode) -> Result<Self, PhysicsModeError> {
        if matches!(mode, PhysicsMode::Parallel { workers: 0 }) {
            return Err(PhysicsModeError::ZeroWorkers);
        }
        #[cfg(feature = "rapier-parallel")]
        {
            use rapier3d::rayon::ThreadPoolBuilder;

            let label = match mode {
                PhysicsMode::Sequential => "slr-physics-seq",
                PhysicsMode::Parallel { .. } => "slr-physics-par",
            };
            let pool = ThreadPoolBuilder::new()
                .num_threads(mode.workers())
                .thread_name(move |index| format!("{label}-{index}"))
                .build()
                .map_err(|error| PhysicsModeError::Pool(error.to_string()))?;
            Ok(Self {
                mode,
                pool: Some(std::sync::Arc::new(pool)),
            })
        }
        #[cfg(not(feature = "rapier-parallel"))]
        {
            match mode {
                PhysicsMode::Sequential => Ok(Self { mode }),
                PhysicsMode::Parallel { .. } => Err(PhysicsModeError::ParallelUnavailable),
            }
        }
    }

    pub(crate) fn mode(&self) -> PhysicsMode {
        self.mode
    }

    /// Rapier's separate collision-only pipeline does not use `PhysicsPipeline::set_thread_pool`.
    /// Install it explicitly so its parallel iterators use this pool instead of the global one.
    pub(crate) fn install(&self, work: impl FnOnce() + Send) {
        #[cfg(feature = "rapier-parallel")]
        if let Some(pool) = &self.pool {
            pool.install(work);
            return;
        }
        work();
    }

    /// Points Rapier at this instance's persistent pool. Rapier clones the `Arc` into the
    /// pipeline, so every later `step` runs inside the same pool without building a new one.
    pub(crate) fn attach(&self, _world: &mut r::PhysicsWorld) {
        #[cfg(feature = "rapier-parallel")]
        if let Some(pool) = &self.pool {
            _world.physics_pipeline.set_thread_pool(Some(pool.clone()));
        }
    }

    #[cfg(all(test, feature = "rapier-parallel"))]
    fn pool(&self) -> &std::sync::Arc<rapier3d::rayon::ThreadPool> {
        self.pool
            .as_ref()
            .expect("a parallel build always has a pool")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry_tracks_only_the_current_compute_lease() {
        let phase = ComputePhase::default();
        assert_eq!(phase.owner(), ComputePhaseOwner::Idle);
        let rapier = phase.rapier();
        assert_eq!(phase.owner(), ComputePhaseOwner::Rapier);
        assert!(phase.try_gameplay().is_none());
        drop(rapier);
        let gameplay = phase.try_gameplay().unwrap();
        assert_eq!(phase.owner(), ComputePhaseOwner::Gameplay);
        drop(gameplay);
        assert_eq!(phase.owner(), ComputePhaseOwner::Idle);
    }

    #[cfg(feature = "rapier-parallel")]
    #[test]
    fn collision_only_work_runs_in_the_configured_pool() {
        let pool = PhysicsPool::new(PhysicsMode::Sequential).unwrap();
        pool.install(|| {
            assert_eq!(std::thread::current().name(), Some("slr-physics-seq-0"));
            assert_eq!(rapier3d::rayon::current_num_threads(), 1);
        });
    }

    #[test]
    fn sequential_is_the_default_and_zero_workers_is_rejected() {
        assert_eq!(PhysicsMode::default(), PhysicsMode::Sequential);
        assert!(matches!(
            PhysicsPool::new(PhysicsMode::Parallel { workers: 0 }),
            Err(PhysicsModeError::ZeroWorkers)
        ));
        assert_eq!(
            PhysicsMode::with_workers(0),
            Err(PhysicsModeError::ZeroWorkers)
        );
        assert_eq!(
            PhysicsMode::with_workers(3),
            Ok(PhysicsMode::Parallel { workers: 3 })
        );
        assert_eq!(PhysicsMode::Sequential.workers(), 1);
    }

    #[test]
    fn mode_strings_are_parsed_without_ad_hoc_bench_logic() {
        assert_eq!("seq".parse(), Ok(PhysicsMode::Sequential));
        assert_eq!("sequential".parse(), Ok(PhysicsMode::Sequential));
        assert_eq!("par:2".parse(), Ok(PhysicsMode::Parallel { workers: 2 }));
        assert_eq!(
            "parallel:6".parse(),
            Ok(PhysicsMode::Parallel { workers: 6 })
        );
        assert!("par".parse::<PhysicsMode>().is_ok());
        assert!("par:0".parse::<PhysicsMode>().is_err());
        assert!("seq:2".parse::<PhysicsMode>().is_err());
        assert!("gpu".parse::<PhysicsMode>().is_err());
    }

    #[test]
    fn unavailable_parallel_mode_is_reported() {
        let result = PhysicsPool::new(PhysicsMode::Parallel { workers: 2 });
        #[cfg(feature = "rapier-parallel")]
        assert!(result.is_ok());
        #[cfg(not(feature = "rapier-parallel"))]
        assert_eq!(result.err(), Some(PhysicsModeError::ParallelUnavailable));
    }

    #[cfg(feature = "rapier-parallel")]
    mod parallel {
        use super::*;

        fn world_with_pile() -> r::PhysicsWorld {
            let mut world = r::PhysicsWorld::new();
            world.gravity = r::Vector::new(0.0, -9.81, 0.0);
            world.integration_parameters.dt = 1.0 / 60.0;
            world.insert(
                r::RigidBodyBuilder::fixed().translation(r::Vector::new(0.0, -0.5, 0.0)),
                r::ColliderBuilder::cuboid(30.0, 0.5, 30.0),
            );
            for index in 0..18 {
                let x = (index % 6) as f32 * 0.82 - 2.05 + index as f32 * 0.003;
                let y = 0.6 + (index / 6) as f32 * 0.82;
                let z = ((index * 7) % 5) as f32 * 0.4 - 0.8;
                world.insert(
                    r::RigidBodyBuilder::dynamic()
                        .translation(r::Vector::new(x, y, z))
                        .linvel(r::Vector::new(x * 0.05, 0.0, z * 0.05)),
                    r::ColliderBuilder::cuboid(0.35, 0.35, 0.35),
                );
            }
            world
        }

        fn snapshot(world: &r::PhysicsWorld) -> Vec<(u32, Vec<u32>)> {
            let mut out: Vec<_> = world
                .bodies
                .iter()
                .map(|(handle, body)| {
                    let mut bits = Vec::with_capacity(27);
                    for value in body.translation().to_array() {
                        bits.push(value.to_bits());
                    }
                    for value in body.rotation().to_array() {
                        bits.push(value.to_bits());
                    }
                    for value in body.linvel().to_array() {
                        bits.push(value.to_bits());
                    }
                    for value in body.angvel().to_array() {
                        bits.push(value.to_bits());
                    }
                    bits.push(u32::from(body.is_sleeping()));
                    (handle.into_raw_parts().0, bits)
                })
                .collect();
            out.sort_by_key(|(handle, _)| *handle);
            out
        }

        #[test]
        fn a_pool_is_built_once_and_reused_by_the_pipeline() {
            let sequential = PhysicsPool::new(PhysicsMode::Sequential).unwrap();
            let parallel = PhysicsPool::new(PhysicsMode::Parallel { workers: 2 }).unwrap();
            let mut world = r::PhysicsWorld::new();

            sequential.attach(&mut world);
            assert_eq!(world.physics_pipeline.num_threads(), Some(1));
            assert!(std::sync::Arc::ptr_eq(
                sequential.pool(),
                &world.physics_pipeline.thread_pool().unwrap()
            ));

            parallel.attach(&mut world);
            assert_eq!(world.physics_pipeline.num_threads(), Some(2));
            assert!(std::sync::Arc::ptr_eq(
                parallel.pool(),
                &world.physics_pipeline.thread_pool().unwrap()
            ));

            sequential.attach(&mut world);
            assert_eq!(world.physics_pipeline.num_threads(), Some(1));
            assert!(std::sync::Arc::ptr_eq(
                sequential.pool(),
                &world.physics_pipeline.thread_pool().unwrap()
            ));
        }

        #[test]
        fn pool_size_does_not_change_bit_patterns() {
            let sequential = PhysicsPool::new(PhysicsMode::Sequential).unwrap();
            let parallel = PhysicsPool::new(PhysicsMode::Parallel { workers: 3 }).unwrap();
            let mut one = world_with_pile();
            let mut many = world_with_pile();
            sequential.attach(&mut one);
            parallel.attach(&mut many);

            for _ in 0..180 {
                one.step();
                many.step();
                assert_eq!(snapshot(&one), snapshot(&many));
            }
        }
    }
}
