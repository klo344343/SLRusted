//! Rapier contacts for pickups and projectiles. The Unity-style queries use the query world in
//! the parent module. Rapier's broad phase serves queries that specifically need rigid bodies.

pub mod adaptive;
mod contact_trace;
mod contacts;
#[cfg(feature = "experimental-ordinary-moving-gravity")]
mod experimental_moving_gravity;
#[cfg(feature = "experimental-ordinary-box-soft-ccd")]
mod experimental_soft_ccd;
#[cfg(feature = "experimental-ordinary-zero-spin-qa")]
mod experimental_zero_spin_qa;
mod free_fall;
mod geometry;
mod pickup_sleep;
#[cfg(test)]
mod pickup_stack_tests;
#[cfg(test)]
mod unity_kinematic_parity;
pub(crate) use geometry::shape_pose;
pub mod grapple;
mod parallel;

use std::collections::{HashMap, HashSet};
use std::{fmt, sync::OnceLock, time::Duration};

use rapier3d::prelude as r;
use serde::Deserialize;

pub use adaptive::{
    PhysicsBackend, PhysicsCostStats, PhysicsDecision, PhysicsDecisionReason, PhysicsLoad,
    PhysicsRate, PhysicsRateGate,
};
use adaptive::{PhysicsPolicy, PhysicsPolicyConfig};
pub use parallel::{
    ComputeLease, ComputePhase, ComputePhaseOwner, PhysicsExecutor, PhysicsMode, PhysicsModeError,
};

use crate::data::{ContactSettings, DataError, DynamicsData, TerrainData};
use crate::math::Vec3;
use crate::{
    Body, ColliderPlacement, Layers, PhysicsWorld, TriangleMesh, make_instance, scaled_placement,
};
pub use contacts::{ItemContact, MapContact};
use geometry::{Shapes, pose};

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Material {
    pub friction: f32,
    #[serde(default)]
    pub static_friction: Option<f32>,
    pub restitution: f32,
    friction_combine: u8,
    restitution_combine: u8,
}

impl Default for Material {
    fn default() -> Self {
        // Unity's default collider material (no PhysicMaterial assigned).
        Self {
            friction: 0.6,
            static_friction: None,
            restitution: 0.0,
            friction_combine: 0,
            restitution_combine: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct RigidBodyData {
    pub mass: f32,
    #[serde(default = "identity_rotation")]
    pub rotation: [f32; 4],
    pub linear_damping: f32,
    pub angular_damping: f32,
    pub gravity: bool,
    pub kinematic: bool,
    pub constraints: u8,
    #[serde(default)]
    pub center_of_mass: Option<Vec3>,
    #[serde(default)]
    pub inertia: Option<Inertia>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Inertia {
    principal: Vec3,
    rotation: [f32; 4],
}

fn identity_rotation() -> [f32; 4] {
    [0.0, 0.0, 0.0, 1.0]
}

/// Match PhysX's per-step velocity multiplier in Rapier's reciprocal damping formula.
fn physx_damping(coefficient: f32, dt: f32) -> f32 {
    coefficient / (1.0 - coefficient * dt).max(f32::EPSILON)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    pub position: Vec3,
    pub rotation: [f32; 4],
    pub velocity: Vec3,
    pub angular_velocity: Vec3,
    pub sleeping: bool,
}

impl Motion {
    pub fn at(position: Vec3, rotation: [f32; 4]) -> Self {
        Self {
            position,
            rotation,
            velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            sleeping: false,
        }
    }

    fn read(body: &r::RigidBody) -> Self {
        Self {
            position: body.translation().to_array(),
            rotation: body.rotation().to_array(),
            velocity: body.linvel().to_array(),
            angular_velocity: body.angvel().to_array(),
            sleeping: body.is_sleeping(),
        }
    }
}

#[derive(Clone)]
struct Part {
    builder: r::ColliderBuilder,
    volume: f32,
    attachments: Vec<u32>,
}

impl Part {
    fn active(&self, code: u32) -> bool {
        self.attachments.iter().all(|&mask| code & mask != 0)
    }
}

#[derive(Clone)]
struct Prototype {
    body: RigidBodyData,
    parts: Vec<Part>,
}

type PrototypeKey = (u32, Option<i32>);
type PickupGeometry = (PrototypeKey, RigidBodyData, Vec<ColliderPlacement>);

#[derive(Clone, Copy)]
struct Chamber {
    body: r::RigidBodyHandle,
    previous: r::Pose,
    target: r::Pose,
    waypoint: Option<WaypointBounds>,
}

#[derive(Clone, Copy)]
struct WaypointBounds {
    center: r::Vector,
    half: r::Vector,
    radius_squared: f32,
}

impl WaypointBounds {
    fn contains(self, local: r::Vector) -> bool {
        (local - self.center).abs().cmple(self.half).all()
    }
}

/// Trace a single net id in the solver and in the game publisher without enabling global logs.
pub fn traced_item() -> Option<u32> {
    static TRACE: OnceLock<Option<u32>> = OnceLock::new();
    *TRACE.get_or_init(|| std::env::var("SLRUSTED_PHYSICS_TRACE").ok()?.parse().ok())
}

fn trace_elevator() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| std::env::var("SLRUSTED_ELEVATOR_TRACE").as_deref() == Ok("1"))
}

/// Damage/despawn, item ownership, and replication are managed by the game using net IDs.
pub struct Dynamics {
    world: r::PhysicsWorld,
    pool: parallel::PhysicsPool,
    phase: Option<std::sync::Arc<ComputePhase>>,
    adaptive_solver: Option<AdaptiveSolver>,
    step_counts: StepCounts,
    prototypes: HashMap<PrototypeKey, Prototype>,
    items: HashMap<u32, r::RigidBodyHandle>,
    inventory_falls: Vec<r::RigidBodyHandle>,
    #[cfg(feature = "experimental-ordinary-moving-gravity")]
    experimental_raw_falls: HashSet<r::RigidBodyHandle>,
    #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
    experimental_zero_spin_eligible: HashSet<r::RigidBodyHandle>,
    /// Normal pickup bodies receive the authored default angular limit. Keep this
    /// separate from inventory-only raised limits and quiet-energy eligibility.
    pickup_angular_caps: HashSet<r::RigidBodyHandle>,
    /// Per-body angular velocity limits for ordinary inventory bodies: the extracted
    /// `max_angular_speed`, raised to the spawn spin when a throw exceeds it
    /// (`Inventory.CmdDropItem` raises `maxAngularVelocity` the same way). PhysX clamps
    /// angular velocity before the contact solve, so a contact may still push a body
    /// above its limit within that step; the next step clamps it back.
    angular_limits: HashMap<r::RigidBodyHandle, f32>,
    /// Seconds each inventory body has stayed below the extracted sleep energy
    /// threshold. PhysX sleeps bodies by kinetic energy per unit mass, not by
    /// Rapier's point-velocity drift gate; the sustained duration stays Rapier's
    /// existing `time_until_sleep`.
    sleep_energy_times: HashMap<r::RigidBodyHandle, f32>,
    groups: HashMap<u32, Vec<r::ColliderHandle>>,
    /// Exact exported identity for a static or chamber collider, separate from solver friction.
    map_contacts: HashMap<r::ColliderHandle, MapContact>,
    /// Map collider handle → its index in `PhysicsWorld::instances`, so animated door panels
    /// slide the rigid-body collider with the query-world one.
    collider_instance: HashMap<r::ColliderHandle, usize>,
    /// The same mapping for chamber-body colliders, whose indices are in `PhysicsWorld::dynamic`
    /// and whose Rapier poses are local to the chamber body.
    body_collider_instance: HashMap<r::ColliderHandle, usize>,
    /// The map colliders that belong to an animated panel group, so diagnostics can tell them
    /// apart from the group's static furniture.
    panel_colliders: HashSet<r::ColliderHandle>,
    chambers: HashMap<u32, Chamber>,
    contacts: contacts::Contacts,
    trace_step: u64,
    map_layers: u32,
    locker_pickup_layer: u32,
    fixed_step: f64,
    contact_settings: Option<ContactSettings>,
    accumulated: f64,
    dirty: bool,
    /// A body was removed since the last step. Used to release the contact graph once the
    /// dynamic population is empty, instead of leaving it for an unrelated future spawn.
    removals_pending: bool,
    /// Experimental A/B: merge a prototype's mergeable parts into one compound collider.
    /// `SLRUSTED_COMPOUND_PICKUPS=1` enables it for a whole process (tests and the bench).
    compound_pickups: bool,
    shapes: Shapes,
    previously_active: Vec<r::RigidBodyHandle>,
    transported: HashSet<r::RigidBodyHandle>,
    watched: HashSet<u32>,
    watched_steps: Vec<StepStart>,
    pub(crate) skipped_shapes: usize,
    #[cfg(feature = "physics-profiler")]
    advance_phases: AdvancePhases,
}

/// An item at the start of a fixed step, before gravity and contacts.
#[derive(Clone, Copy, Debug)]
pub struct StepStart {
    pub net_id: u32,
    pub motion: Motion,
    /// Scaled time from here to the end of the dynamics update.
    pub seconds_before_update: f64,
}

#[derive(Clone)]
struct AdaptiveSolver {
    policy: PhysicsPolicy,
    stable: parallel::PhysicsPool,
    parallel: parallel::PhysicsPool,
    ccd_bodies: usize,
    kinematics: HashMap<r::RigidBodyHandle, Option<r::Pose>>,
    step_cost: Duration,
    /// Budget for one whole `advance` update, supplied by the owner. `None` uses the conservative
    /// default of half the stepped simulation time.
    cpu_budget: Option<Duration>,
    last_decision: PhysicsDecision,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StepCounts {
    pub sequential: u64,
    pub parallel: u64,
}

/// Rapier stage timings for the last step. See [`Dynamics::step_profile`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StepProfile {
    pub update: Duration,
    pub collision: Duration,
    pub broad_phase: Duration,
    /// The end-of-step AABB refresh for colliders that moved during the step. Part of
    /// `collision`, reported separately so a large awake population can be attributed.
    pub final_broad_phase: Duration,
    pub narrow_phase: Duration,
    pub island_construction: Duration,
    pub island_constraints: Duration,
    pub solver: Duration,
    pub ccd: Duration,
    pub user_changes: Duration,
    pub contact_pairs: usize,
}

/// Where one `advance` update spent its time outside Rapier's own stage counters.
/// Only recorded with the `physics-profiler` feature; every field stays zero otherwise.
///
/// `prescan + step + postscan` is the update's own wall time, so the remainder of the
/// caller-measured wall clock is Rapier bookkeeping the stage counters do not attribute plus
/// the caller's own work.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AdvancePhases {
    pub prescan: Duration,
    pub step: Duration,
    pub postscan: Duration,
}

/// One diagnostic visit over Rapier's contact graph. `tracked` counts every pair the
/// narrow phase still owns, `active` the pairs with a touching manifold in the last step.
/// The graph is cleaned during a step, so after removals `tracked` can exceed the number of
/// live colliders until the pipeline runs again.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ContactCensus {
    pub bodies: usize,
    pub colliders: usize,
    pub tracked_pairs: usize,
    pub active_pairs: usize,
}

impl fmt::Debug for Dynamics {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Dynamics")
            .field("mode", &self.pool.mode())
            .field("pickup_prefabs", &self.prototypes.len())
            .field("items", &self.items.len())
            .field("colliders", &self.world.colliders.len())
            .field("skipped_shapes", &self.skipped_shapes)
            .finish()
    }
}

impl Clone for Dynamics {
    fn clone(&self) -> Self {
        // Rapier's pipelines and CCD solver are workspaces. Clone the snapshot state, including
        // its generational handles and contact graph, and allocate fresh scratch space on use.
        let mut world = r::PhysicsWorld {
            gravity: self.world.gravity,
            integration_parameters: self.world.integration_parameters,
            islands: self.world.islands.clone(),
            broad_phase: self.world.broad_phase.clone(),
            narrow_phase: self.world.narrow_phase.clone(),
            bodies: self.world.bodies.clone(),
            colliders: self.world.colliders.clone(),
            ..Default::default()
        };
        self.pool.attach(&mut world);
        Self {
            world,
            pool: self.pool.clone(),
            phase: self.phase.clone(),
            adaptive_solver: self.adaptive_solver.clone(),
            step_counts: self.step_counts,
            prototypes: self.prototypes.clone(),
            items: self.items.clone(),
            inventory_falls: self.inventory_falls.clone(),
            #[cfg(feature = "experimental-ordinary-moving-gravity")]
            experimental_raw_falls: self.experimental_raw_falls.clone(),
            #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
            experimental_zero_spin_eligible: self.experimental_zero_spin_eligible.clone(),
            pickup_angular_caps: self.pickup_angular_caps.clone(),
            angular_limits: self.angular_limits.clone(),
            sleep_energy_times: self.sleep_energy_times.clone(),
            groups: self.groups.clone(),
            map_contacts: self.map_contacts.clone(),
            collider_instance: self.collider_instance.clone(),
            body_collider_instance: self.body_collider_instance.clone(),
            panel_colliders: self.panel_colliders.clone(),
            chambers: self.chambers.clone(),
            contacts: self.contacts,
            trace_step: self.trace_step,
            map_layers: self.map_layers,
            locker_pickup_layer: self.locker_pickup_layer,
            fixed_step: self.fixed_step,
            contact_settings: self.contact_settings,
            accumulated: self.accumulated,
            dirty: self.dirty,
            removals_pending: self.removals_pending,
            compound_pickups: self.compound_pickups,
            shapes: self.shapes.clone(),
            previously_active: Vec::new(),
            transported: self.transported.clone(),
            watched: self.watched.clone(),
            watched_steps: Vec::new(),
            skipped_shapes: self.skipped_shapes,
            #[cfg(feature = "physics-profiler")]
            advance_phases: self.advance_phases,
        }
    }
}

/// Bound catch-up work after a delayed server frame. Game timers still use their own clocks.
pub const MAX_STEPS_PER_UPDATE: u32 = 4;

/// Default share of one update's stepped simulation time reserved for Rapier when the owner has
/// not published a budget. Keeping half of the frame for gameplay is conservative and prevents a
/// slow parallel step from consuming the whole server tick.
const DEFAULT_PHYSICS_BUDGET_FRACTION: f64 = 0.5;

impl Dynamics {
    pub(crate) fn from_map(
        map: &PhysicsWorld,
        data: &DynamicsData,
        pickups: Vec<PickupGeometry>,
        terrains: Vec<(u32, &TerrainData)>,
        executor: Option<&PhysicsExecutor>,
    ) -> Result<Self, DataError> {
        if !data.fixed_step.is_finite()
            || !(0.0..=1.0).contains(&data.fixed_step)
            || data.fixed_step < f64::from(f32::EPSILON)
            || !data.gravity.into_iter().all(f32::is_finite)
        {
            return Err(DataError::Invalid(
                "invalid dynamics gravity or fixed timestep".into(),
            ));
        }
        let mut world = r::PhysicsWorld {
            gravity: data.gravity.into(),
            ..Default::default()
        };
        world.integration_parameters.dt = data.fixed_step as f32;
        let pool = match executor {
            Some(executor) => executor.pool(),
            None => parallel::PhysicsPool::new(PhysicsMode::Sequential).map_err(|error| {
                DataError::Invalid(format!(
                    "cannot create the sequential physics pool: {error}"
                ))
            })?,
        };
        pool.attach(&mut world);
        if let Some(settings) = data.contact_settings {
            // The extracted map contact settings are the pickup solver's source
            // of truth. Rapier's defaults (4 solver / 1 PGS / 3.0 corrective
            // velocity / 0.02 prediction) are not the native values.
            let p = &mut world.integration_parameters;
            p.num_solver_iterations = settings.solver_iterations as usize;
            p.num_internal_pgs_iterations = settings.solver_velocity_iterations as usize;
            p.normalized_max_corrective_velocity =
                settings.max_depenetration_velocity / p.length_unit;
            p.normalized_prediction_distance = settings.contact_offset * 2.0 / p.length_unit;
        }
        let adaptive_solver = executor
            .and_then(PhysicsExecutor::parallel_pool)
            .map(|parallel| AdaptiveSolver {
                policy: PhysicsPolicy::new(PhysicsPolicyConfig {
                    enabled: true,
                    auto_backend: true,
                    rate: PhysicsRate::Stable,
                    ..PhysicsPolicyConfig::default()
                }),
                stable: pool.clone(),
                parallel,
                ccd_bodies: 0,
                kinematics: HashMap::new(),
                step_cost: Duration::ZERO,
                cpu_budget: None,
                last_decision: PhysicsDecision::default(),
            });
        let mut sim = Self {
            world,
            pool,
            phase: executor.and_then(PhysicsExecutor::compute_phase).cloned(),
            adaptive_solver,
            step_counts: StepCounts::default(),
            prototypes: HashMap::new(),
            items: HashMap::new(),
            inventory_falls: Vec::new(),
            #[cfg(feature = "experimental-ordinary-moving-gravity")]
            experimental_raw_falls: HashSet::new(),
            #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
            experimental_zero_spin_eligible: HashSet::new(),
            pickup_angular_caps: HashSet::new(),
            angular_limits: HashMap::new(),
            sleep_energy_times: HashMap::new(),
            groups: HashMap::new(),
            map_contacts: HashMap::new(),
            collider_instance: HashMap::new(),
            body_collider_instance: HashMap::new(),
            panel_colliders: HashSet::new(),
            chambers: HashMap::new(),
            contacts: contacts::Contacts {
                gravity: data.gravity.into(),
                dt: data.fixed_step as f32,
                restitution_gravity_step: None,
                bounce_threshold: data
                    .contact_settings
                    .map(|settings| settings.bounce_threshold),
                legacy_patch_friction: data.contact_settings.is_some_and(|settings| {
                    // PhysicsManager.m_FrictionType: the serialized patch friction mode.
                    const PATCH_FRICTION: u8 = 0;
                    settings.friction_type == Some(PATCH_FRICTION)
                        && !settings.improved_patch_friction
                }),
            },
            trace_step: 0,
            map_layers: 0,
            locker_pickup_layer: map.layers().mask(&["InteractableNoPlayerCollision"]),
            fixed_step: data.fixed_step,
            contact_settings: data.contact_settings,
            accumulated: 0.0,
            dirty: false,
            removals_pending: false,
            compound_pickups: std::env::var("SLRUSTED_COMPOUND_PICKUPS").as_deref() == Ok("1"),
            shapes: Shapes::default(),
            previously_active: Vec::new(),
            transported: HashSet::new(),
            watched: HashSet::new(),
            watched_steps: Vec::new(),
            skipped_shapes: 0,
            #[cfg(feature = "physics-profiler")]
            advance_phases: AdvancePhases::default(),
        };
        #[cfg(feature = "physics-profiler")]
        if std::env::var("SLRUSTED_RAPIER_PROFILE").as_deref() == Ok("1") {
            sim.enable_profiling();
        }
        for (id, body, placements) in pickups {
            let mut parts = Vec::new();
            let mut layers = 0;
            for placement in placements {
                let Some(part) = make_instance(&map.meshes, &placement) else {
                    continue;
                };
                if part.trigger {
                    continue;
                }
                let Some(builder) = sim.shapes.collider(
                    &part,
                    map.layers(),
                    &map.meshes,
                    true,
                    sim.contacts.legacy_patch_friction,
                ) else {
                    sim.skipped_shapes += 1;
                    continue;
                };
                let volume = builder.shape.mass_properties(1.0).mass();
                if volume.is_finite() && volume > 0.0 {
                    parts.push(Part {
                        builder,
                        volume,
                        attachments: placement.attachments,
                    });
                    layers |= map.layers().colliding_with(part.layer);
                }
            }
            if !parts.is_empty() {
                sim.map_layers |= layers;
                sim.prototypes.insert(id, Prototype { body, parts });
            }
        }
        for (index, terrain) in terrains {
            sim.shapes.insert_terrain(index, terrain)?;
        }
        for (index, inst) in map.instances.iter().enumerate() {
            if !sim.needs_map_collider(inst) {
                continue;
            }
            let Some(builder) = sim
                .shapes
                .collider(inst, map.layers(), &map.meshes, false, false)
            else {
                sim.skipped_shapes += 1;
                continue;
            };
            let handle = sim.world.insert_collider(
                builder
                    .enabled(!map.disabled.contains(&inst.group))
                    .sensor(map.triggers.contains(&inst.group)),
                None,
            );
            if inst.group != 0 {
                sim.groups.entry(inst.group).or_default().push(handle);
                if !inst.panel_motions.is_empty() || inst.panel_center != [0.0; 3] {
                    sim.panel_colliders.insert(handle);
                }
            }
            sim.collider_instance.insert(handle, index);
            sim.map_contacts
                .insert(handle, MapContact::from_instance(inst, None, index));
        }
        for body in &map.bodies {
            sim.insert_chamber(
                body,
                map.layers(),
                &map.meshes,
                &map.disabled,
                &map.triggers,
            );
        }
        // Populate the BVH off the gameplay thread, so the first pickup does not trigger a map rebuild.
        {
            let _phase = sim.phase.as_deref().map(ComputePhase::rapier);
            let world = &mut sim.world;
            sim.pool.install(|| world.detect_collisions(&(), &()));
        }
        Ok(sim)
    }

    fn needs_map_collider(&self, inst: &crate::Instance) -> bool {
        let Some(bit) = 1u32.checked_shl(u32::from(inst.layer)) else {
            return false;
        };
        !inst.trigger && self.map_layers & bit != 0
    }

    /// Test the same builder as insert_chamber, without publishing any solver or cache changes.
    /// The scratch cache shares repeated mesh shapes within the prospective commit.
    pub(super) fn chamber_preflight<'a>(
        &'a self,
        layers: &'a Layers,
        meshes: &'a [TriangleMesh],
    ) -> impl FnMut(&crate::Instance) -> bool + 'a {
        let mut scratch = Shapes::default();
        move |instance| {
            !self.needs_map_collider(instance)
                || scratch
                    .collider(instance, layers, meshes, false, false)
                    .is_some()
        }
    }

    pub(super) fn insert_chamber(
        &mut self,
        body: &Body,
        layers: &Layers,
        meshes: &[TriangleMesh],
        disabled: &HashSet<u32>,
        triggers: &HashSet<u32>,
    ) {
        let waypoint = self.chambers.get(&body.id).and_then(|old| old.waypoint);
        self.remove_chamber(body);
        let at = pose(body.pose.0, body.pose.1);
        let body_handle = self
            .world
            .insert_body(r::RigidBodyBuilder::kinematic_position_based().pose(at));
        self.chambers.insert(
            body.id,
            Chamber {
                body: body_handle,
                previous: at,
                target: at,
                waypoint,
            },
        );
        for (k, p) in body.local.iter().enumerate() {
            let Some(inst) = make_instance(meshes, &scaled_placement(body.scale, p)) else {
                continue;
            };
            if !self.needs_map_collider(&inst) {
                continue;
            }
            if let Some(builder) = self.shapes.collider(&inst, layers, meshes, false, false) {
                let collider = self.world.insert_collider(
                    builder
                        .enabled(!disabled.contains(&inst.group))
                        .sensor(triggers.contains(&inst.group)),
                    Some(body_handle),
                );
                self.body_collider_instance.insert(collider, k);
                self.map_contacts
                    .insert(collider, MapContact::from_instance(&inst, Some(body.id), k));
                if inst.group != 0 {
                    self.groups.entry(inst.group).or_default().push(collider);
                    if !inst.panel_motions.is_empty() || inst.panel_center != [0.0; 3] {
                        self.panel_colliders.insert(collider);
                    }
                }
            } else {
                self.skipped_shapes += 1;
            }
        }
        self.dirty = true;
    }

    /// Removes a chamber body (a destroyed admin toy): its colliders leave the solver and any
    /// sleeping pickup they supported wakes up, as `set_group_enabled(false)` does.
    pub(super) fn remove_chamber(&mut self, body: &Body) {
        let Some(old) = self.chambers.remove(&body.id) else {
            return;
        };
        let mut wake = Vec::new();
        for &handle in self.world.bodies[old.body].colliders() {
            for pair in self.world.narrow_phase.contact_pairs_with(handle) {
                let other = if pair.collider1 == handle {
                    pair.collider2
                } else {
                    pair.collider1
                };
                if let Some(parent) = self
                    .world
                    .colliders
                    .get(other)
                    .and_then(r::Collider::parent)
                    && parent != old.body
                {
                    wake.push(parent);
                }
            }
        }
        for parent in wake {
            self.world.bodies[parent].wake_up(true);
            self.sleep_energy_times.remove(&parent);
        }
        for &(_, _, _, _, group, _) in body.local.iter().map(|p| &p.geometry) {
            if let Some(handles) = self.groups.get_mut(&group) {
                handles.retain(|h| self.world.colliders[*h].parent() != Some(old.body));
                if handles.is_empty() {
                    self.groups.remove(&group);
                }
            }
        }
        for handle in self.world.bodies[old.body].colliders().to_vec() {
            self.body_collider_instance.remove(&handle);
            self.map_contacts.remove(&handle);
            self.panel_colliders.remove(&handle);
        }
        self.world.remove_body(old.body);
        self.dirty = true;
        self.removals_pending = true;
    }

    pub(super) fn pose_chamber(&mut self, id: u32, position: Vec3, rotation: [f32; 4]) {
        if let Some(chamber) = self.chambers.get_mut(&id) {
            chamber.target = pose(position, rotation);
            if self.items.is_empty() {
                let body = &mut self.world.bodies[chamber.body];
                body.set_position(chamber.target, false);
                // There may be no fixed step to refresh the attached colliders.
                for &handle in body.colliders() {
                    let collider = &mut self.world.colliders[handle];
                    if let Some(local) = collider.position_wrt_parent().copied() {
                        collider.set_position(chamber.target * local);
                    }
                }
                chamber.previous = chamber.target;
            }
            self.dirty = true;
        }
    }

    pub fn chamber_motion(&self, id: u32) -> Option<Motion> {
        self.world
            .bodies
            .get(self.chambers.get(&id)?.body)
            .map(Motion::read)
    }

    pub fn set_chamber_waypoint(&mut self, id: u32, center: Vec3, size: Vec3) {
        if let Some(chamber) = self.chambers.get_mut(&id) {
            let center = r::Vector::from_array(center);
            let half = r::Vector::from_array(size) * 0.5;
            chamber.waypoint = Some(WaypointBounds {
                center,
                half,
                radius_squared: (center.abs() + half).length_squared(),
            });
        }
    }

    /// Relocates the chamber and its contents between disconnected shafts. Move both Rapier
    /// poses together so the solver never sees the shaft offset as a contact velocity.
    pub fn relocate_chamber(&mut self, id: u32, offset: Vec3) {
        let Some(chamber) = self.chambers.get_mut(&id) else {
            return;
        };
        let offset = r::Vector::from_array(offset);
        if offset == r::Vector::ZERO {
            return;
        }
        let mut destination = *self.world.bodies[chamber.body].position();
        destination.translation += offset;
        chamber.previous.translation += offset;
        chamber.target.translation += offset;
        #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
        let mut qa_moved = Vec::new();
        Self::move_waypoint(
            &mut self.world.bodies,
            &self.items,
            &mut self.transported,
            *chamber,
            destination,
            true,
            #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
            &mut qa_moved,
        );
        #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
        for handle in qa_moved {
            experimental_zero_spin_qa::cancel(self, handle);
        }
        if traced_item().is_some() && trace_elevator() {
            eprintln!("elevator trace relocate chamber={id} offset={offset:?}");
        }
        self.dirty = true;
    }

    fn trace_chamber(&self, net_id: u32) -> Option<(u32, r::Pose)> {
        let item = self.world.bodies.get(*self.items.get(&net_id)?)?;
        self.chambers
            .iter()
            .filter(|(_, c)| c.waypoint.is_some())
            .map(|(&id, c)| (id, *self.world.bodies[c.body].position()))
            .min_by(|(_, a), (_, b)| {
                a.translation
                    .distance_squared(item.translation())
                    .total_cmp(&b.translation.distance_squared(item.translation()))
            })
    }

    fn trace_elevator_step(
        &self,
        net_id: u32,
        (id, before): (u32, r::Pose),
        sleeping_before: bool,
    ) {
        let Some(item) = self
            .items
            .get(&net_id)
            .and_then(|&h| self.world.bodies.get(h))
        else {
            return;
        };
        let after = self.world.bodies[self.chambers[&id].body].position();
        let dt = self.world.integration_parameters.dt;
        let mut pairs = 0;
        let mut points = 0;
        let mut cabin_pairs = 0;
        let mut max_depth = 0.0f32;
        for &handle in item.colliders() {
            for pair in self.world.narrow_phase.contact_pairs_with(handle) {
                if pair.has_any_active_contact() {
                    pairs += 1;
                    let other = if pair.collider1 == handle {
                        pair.collider2
                    } else {
                        pair.collider1
                    };
                    cabin_pairs += usize::from(
                        self.world.colliders[other].parent() == Some(self.chambers[&id].body),
                    );
                    for point in pair.manifolds().iter().flat_map(|m| &m.points) {
                        points += 1;
                        max_depth = max_depth.max(-point.dist);
                    }
                }
            }
        }
        eprintln!(
            "elevator trace step id={net_id} tick={} dt={dt:.8} chamber={id} before={before:?} after={after:?} chamber_velocity={:?} world={:?} local={:?} linear={:?} angular={:?} contact_pairs={pairs} cabin_pairs={cabin_pairs} contact_points={points} max_depth={max_depth:.6} sleeping={sleeping_before}->{}",
            self.trace_step,
            (after.translation - before.translation) / dt,
            item.translation(),
            after.inverse_transform_point(item.translation()),
            item.linvel(),
            item.angvel(),
            item.is_sleeping(),
        );
    }

    /// Unity parents a pickup to its movable waypoint. Express the chamber and passengers in
    /// the new basis before solving. Gravity, impacts and sleeping are then evaluated inside
    /// that frame, with the same world colliders available at both ends of the trip.
    fn move_waypoint(
        bodies: &mut r::RigidBodySet,
        items: &HashMap<u32, r::RigidBodyHandle>,
        transported: &mut HashSet<r::RigidBodyHandle>,
        chamber: Chamber,
        next: r::Pose,
        report_relocation: bool,
        #[cfg(feature = "experimental-ordinary-zero-spin-qa")] qa_moved: &mut Vec<
            r::RigidBodyHandle,
        >,
    ) {
        let start = *bodies[chamber.body].position();
        let delta_rotation = next.rotation * start.rotation.inverse();
        bodies[chamber.body].set_position(next, false);
        let Some(bounds) = chamber.waypoint else {
            return;
        };
        for &handle in items.values() {
            let body = &mut bodies[handle];
            if start.translation.distance_squared(body.translation()) > bounds.radius_squared {
                continue;
            }
            let local = start.inverse_transform_point(body.translation());
            if bounds.contains(local) {
                let position = r::Pose::from_parts(
                    next.transform_point(local),
                    delta_rotation * body.rotation(),
                );
                body.set_position(position, false);
                // PickupStandardPhysics.OnWaypointMoved rotates its relative linear velocity.
                if start.rotation != next.rotation {
                    body.set_linvel(delta_rotation * body.linvel(), false);
                }
                #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
                qa_moved.push(handle); // Awake waypoint transport is not always reported.
                if report_relocation || body.is_sleeping() {
                    transported.insert(handle);
                }
            }
        }
    }

    pub(super) fn set_group_enabled(&mut self, group: u32, enabled: bool) {
        if let Some(handles) = self.groups.get(&group) {
            for &handle in handles {
                self.world.colliders[handle].set_enabled(enabled);
                // A sleeper supported by a disappearing collider must resume falling.
                for pair in self.world.narrow_phase.contact_pairs_with(handle) {
                    let other = if pair.collider1 == handle {
                        pair.collider2
                    } else {
                        pair.collider1
                    };
                    if let Some(parent) = self
                        .world
                        .colliders
                        .get(other)
                        .and_then(r::Collider::parent)
                    {
                        self.world.bodies[parent].wake_up(true);
                        self.sleep_energy_times.remove(&parent);
                    }
                }
            }
            self.dirty = true;
        }
    }

    /// `DoorVariant.SetColliders` while closing: the group's colliders stop generating contacts
    /// (Unity triggers), so pickups fall through a closing door until it solidifies again.
    pub(super) fn set_group_trigger(&mut self, group: u32, trigger: bool) {
        if let Some(handles) = self.groups.get(&group) {
            for &handle in handles {
                self.world.colliders[handle].set_sensor(trigger);
            }
            self.dirty = true;
        }
    }

    /// Poses the group's animated panel colliders where the query world put them
    /// (`PhysicsWorld::set_group_progress`), translation and rotation, so a pickup collides with
    /// the flap where it is now. Only the moving group's few colliders are re-posed; the static
    /// map and the broad-phase hierarchy are untouched.
    pub(super) fn set_group_panel_poses(&mut self, group: u32, moved: &[(usize, Vec3, [f32; 4])]) {
        self.set_panel_poses(group, moved, false);
    }

    pub(super) fn body_panel_affine_rotation(transform: &crate::math::Affine) -> [f32; 4] {
        geometry::split(transform).0.rotation.to_array()
    }

    /// Like `set_group_panel_poses`, for leaves attached to a chamber's rigid body: their poses
    /// are local to that body, so the chamber's own motion still carries them.
    pub(super) fn set_body_panel_poses(&mut self, group: u32, moved: &[(usize, Vec3, [f32; 4])]) {
        self.set_panel_poses(group, moved, true);
    }

    fn set_panel_poses(&mut self, group: u32, moved: &[(usize, Vec3, [f32; 4])], body: bool) {
        let Some(handles) = self.groups.get(&group) else {
            return;
        };
        let mut any = false;
        for &handle in handles {
            let Some(&index) = (if body {
                if self.world.colliders[handle].parent()
                    != self.chambers.get(&group).map(|c| c.body)
                {
                    continue;
                }
                self.body_collider_instance.get(&handle)
            } else {
                self.collider_instance.get(&handle)
            }) else {
                continue;
            };
            let Some(&(_, translation, rotation)) = moved.iter().find(|(i, ..)| *i == index) else {
                continue;
            };
            let position = r::Pose::from_parts(
                r::Vector::from_array(translation),
                r::Rotation::from_array(rotation),
            );
            let collider = &mut self.world.colliders[handle];
            if body {
                let Some(parent) = collider.parent() else {
                    continue;
                };
                if collider.position_wrt_parent() == Some(&position) {
                    continue;
                }
                collider.set_position_wrt_parent(position);
                collider.set_position(self.world.bodies[parent].position() * position);
            } else {
                if *collider.position() == position {
                    continue;
                }
                collider.set_position(position);
            }
            any = true;
        }
        if any {
            // A sleeper resting against a moving leaf must re-evaluate its contacts.
            if let Some(handles) = self.groups.get(&group) {
                for &handle in handles {
                    for pair in self.world.narrow_phase.contact_pairs_with(handle) {
                        let other = if pair.collider1 == handle {
                            pair.collider2
                        } else {
                            pair.collider1
                        };
                        if let Some(parent) = self
                            .world
                            .colliders
                            .get(other)
                            .and_then(r::Collider::parent)
                        {
                            self.world.bodies[parent].wake_up(true);
                            self.sleep_energy_times.remove(&parent);
                        }
                    }
                }
            }
            self.dirty = true;
        }
    }

    fn prototype(
        prototypes: &HashMap<PrototypeKey, Prototype>,
        asset_id: u32,
        item: Option<i32>,
    ) -> Option<&Prototype> {
        prototypes
            .get(&(asset_id, item))
            .or_else(|| prototypes.get(&(asset_id, None)))
    }

    pub fn default_rotation(&self, asset_id: u32, item: i32) -> Option<[f32; 4]> {
        Self::prototype(&self.prototypes, asset_id, Some(item))
            .map(|prototype| prototype.body.rotation)
    }

    pub fn spawn(
        &mut self,
        net_id: u32,
        asset_id: u32,
        motion: Motion,
        mass: Option<f32>,
        ccd: bool,
    ) -> bool {
        self.spawn_item(net_id, asset_id, motion, mass, ccd, None)
    }

    pub fn spawn_item(
        &mut self,
        net_id: u32,
        asset_id: u32,
        motion: Motion,
        mass: Option<f32>,
        ccd: bool,
        item_and_attachments: Option<(i32, u32)>,
    ) -> bool {
        let spawned = self.spawn_with_mass_properties(
            net_id,
            asset_id,
            motion,
            mass,
            ccd,
            item_and_attachments,
            None,
        );
        if spawned {
            let handle = self.items[&net_id];
            if self.world.bodies[handle].is_dynamic() {
                self.pickup_angular_caps.insert(handle);
                #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
                experimental_zero_spin_qa::enroll(self, handle, motion);
                #[cfg(feature = "experimental-ordinary-moving-gravity")]
                if ccd && motion.velocity != [0.0; 3] {
                    experimental_moving_gravity::enroll(self, handle);
                }
            }
        }
        spawned
    }

    /// An ordinary inventory drop (not a throw or a projectile).
    pub fn spawn_inventory_drop(
        &mut self,
        net_id: u32,
        asset_id: u32,
        motion: Motion,
        mass: Option<f32>,
        item_and_attachments: Option<(i32, u32)>,
    ) -> bool {
        let ccd = motion.velocity != [0.0; 3];
        if !self.spawn_item(net_id, asset_id, motion, mass, ccd, item_and_attachments) {
            return false;
        }
        let handle = self.items[&net_id];
        let body = &self.world.bodies[handle];
        if body.is_dynamic()
            && let Some(settings) = self.contact_settings
        {
            // `Inventory.CmdDropItem`: the throw raises the body's angular velocity
            // limit to the imparted spin when that spin exceeds the prefab limit.
            let spin = crate::math::length(motion.angular_velocity);
            let limit = settings.max_angular_speed.max(spin);
            if limit.is_finite() && limit > 0.0 {
                self.angular_limits.insert(handle, limit);
            }
        }
        if body.is_dynamic()
            && !ccd
            && motion.angular_velocity == [0.0; 3]
            && !body.is_sleeping()
            && body.gravity_scale() != 0.0
            && body.linear_damping() == 0.0
            && body.locked_axes().is_empty()
        {
            self.inventory_falls.push(handle);
        }
        true
    }

    /// PhysX clamps the damped angular velocity before solving contacts. Rapier
    /// applies damping at solver writeback. For an overspeed pickup, apply the
    /// cap now and suppress only this step's already-accounted angular damping.
    /// Do not cap the solver's contact impulses: the next step handles them.
    fn clamp_angular_velocities(&mut self, overrides: &mut Vec<(r::RigidBodyHandle, f32)>) {
        let Some(settings) = self.contact_settings else {
            return;
        };
        let default_limit = settings.max_angular_speed;
        let dt = self.world.integration_parameters.dt;
        let mut capped: Vec<_> = self
            .pickup_angular_caps
            .iter()
            .filter_map(|&handle| {
                let body = self.world.bodies.get(handle)?;
                if !body.is_dynamic() || body.is_sleeping() {
                    return None;
                }
                let limit = self
                    .angular_limits
                    .get(&handle)
                    .copied()
                    .unwrap_or(default_limit);
                if !limit.is_finite() || limit <= 0.0 {
                    return None;
                }
                let damping = body.angular_damping();
                let damped = body.angvel() / (1.0 + dt * damping);
                (damped.length_squared() > limit * limit).then_some((
                    body.user_data,
                    handle,
                    limit,
                    damping,
                ))
            })
            .collect();
        // Only actual overspeed bodies are marked modified; use stable pickup order.
        capped.sort_unstable_by_key(|(id, _, _, _)| *id);
        for (_, handle, limit, damping) in capped {
            let body = &mut self.world.bodies[handle];
            body.set_angvel(body.angvel().normalize() * limit, false);
            if damping != 0.0 {
                body.set_angular_damping(0.0);
                overrides.push((handle, damping));
            }
        }
    }

    /// Whether the body currently sits inside some chamber's movable waypoint bounds.
    fn inside_chamber_waypoint(&self, handle: r::RigidBodyHandle) -> bool {
        let Some(body) = self.world.bodies.get(handle) else {
            return false;
        };
        let position = body.translation();
        self.chambers.values().any(|chamber| {
            let Some(bounds) = chamber.waypoint else {
                return false;
            };
            let start = *self.world.bodies[chamber.body].position();
            start.translation.distance_squared(position) <= bounds.radius_squared
                && bounds.contains(start.inverse_transform_point(position))
        })
    }

    /// `ThrowableItem.PropelBody` sets the Unity rigid body's centre of mass to its local origin.
    pub fn spawn_thrown_projectile(
        &mut self,
        net_id: u32,
        asset_id: u32,
        motion: Motion,
        mass: f32,
    ) -> bool {
        self.spawn_with_mass_properties(
            net_id,
            asset_id,
            motion,
            Some(mass),
            true,
            None,
            Some([0.0; 3]),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_with_mass_properties(
        &mut self,
        net_id: u32,
        asset_id: u32,
        motion: Motion,
        mass: Option<f32>,
        ccd: bool,
        item_and_attachments: Option<(i32, u32)>,
        center: Option<Vec3>,
    ) -> bool {
        if self.items.contains_key(&net_id) {
            return false;
        }
        let item = item_and_attachments.map(|(item, _)| item);
        let Some(proto) = Self::prototype(&self.prototypes, asset_id, item) else {
            return false;
        };
        let code = item_and_attachments.map_or(0, |(_, code)| code);
        let active_parts = || proto.parts.iter().filter(|part| part.active(code));
        let volume: f32 = active_parts().map(|part| part.volume).sum();
        if volume == 0.0 {
            return false;
        }
        let settings = proto.body;
        let kind = if settings.kinematic {
            r::RigidBodyBuilder::kinematic_position_based()
        } else {
            r::RigidBodyBuilder::dynamic()
        };
        let total_mass = mass
            .filter(|m| m.is_finite() && *m > 0.0)
            .unwrap_or(settings.mass);
        // Old collider exports keep their existing behavior until regenerated.
        let damping = |coefficient| {
            if self.contacts.bounce_threshold.is_some() {
                physx_damping(coefficient, self.fixed_step as f32)
            } else {
                coefficient
            }
        };
        let body = self.world.insert_body(
            kind.pose(pose(motion.position, motion.rotation))
                .linvel(motion.velocity.into())
                .angvel(motion.angular_velocity.into())
                .gravity_scale(if settings.gravity { 1.0 } else { 0.0 })
                .linear_damping(damping(settings.linear_damping))
                .angular_damping(damping(settings.angular_damping))
                .locked_axes(geometry::constraints(settings.constraints))
                .sleeping(motion.sleeping)
                .ccd_enabled(ccd)
                .user_data(u128::from(net_id)),
        );
        Self::install_pickup_colliders(
            &mut self.world,
            body,
            active_parts().collect(),
            total_mass,
            volume,
            self.compound_pickups,
        );
        Self::set_pickup_mass_properties(&mut self.world, body, settings, total_mass, center);
        if traced_item() == Some(net_id) {
            let properties = self.world.bodies[body].mass_properties().local_mprops;
            eprintln!(
                "physics trace spawn id={net_id} mass={} local_com={:?} inertia={:?}",
                properties.mass(),
                properties.local_com,
                properties.principal_inertia()
            );
        }
        self.items.insert(net_id, body);
        if let Some(adaptive) = &mut self.adaptive_solver {
            if settings.kinematic {
                adaptive.kinematics.insert(body, None);
            } else if ccd {
                adaptive.ccd_bodies += 1;
            }
        }
        self.dirty = true;
        true
    }

    fn install_pickup_colliders(
        world: &mut r::PhysicsWorld,
        body: r::RigidBodyHandle,
        active: Vec<&Part>,
        total_mass: f32,
        volume: f32,
        compound_pickups: bool,
    ) {
        let merged = compound_pickups
            .then(|| Self::compound_builder(&active, total_mass))
            .flatten();
        if let Some(builder) = merged {
            world.insert_collider(
                builder.active_events(r::ActiveEvents::COLLISION_EVENTS),
                Some(body),
            );
        } else {
            for part in active {
                let collider = part
                    .builder
                    .clone()
                    .active_events(r::ActiveEvents::COLLISION_EVENTS)
                    .mass(total_mass * (part.volume / volume));
                world.insert_collider(collider, Some(body));
            }
        }
    }

    fn set_pickup_mass_properties(
        world: &mut r::PhysicsWorld,
        body: r::RigidBodyHandle,
        settings: RigidBodyData,
        total_mass: f32,
        center: Option<Vec3>,
    ) {
        world.bodies[body].recompute_mass_properties_from_colliders(&world.colliders);
        let center = center.or(settings.center_of_mass);
        if center.is_some() || settings.inertia.is_some() {
            let rb = &mut world.bodies[body];
            let mut properties = rb.mass_properties().local_mprops;
            if let Some(center) = center {
                properties.local_com = center.into();
            }
            if let Some(inertia) = settings.inertia {
                properties = r::MassProperties::with_principal_inertia_frame(
                    properties.local_com,
                    total_mass,
                    inertia.principal.into(),
                    r::Rotation::from_array(inertia.rotation).normalize(),
                );
            }
            for &part in rb.colliders() {
                world.colliders[part].set_density(0.0);
            }
            rb.set_additional_mass_properties(properties, false);
            rb.recompute_mass_properties_from_colliders(&world.colliders);
        }
    }

    /// `FirearmWorldmodel.Setup`: change the enabled geometry without replacing the pickup's
    /// rigid body or re-evaluating the CCD mode from its current velocity.
    pub fn update_pickup_attachments(
        &mut self,
        net_id: u32,
        asset_id: u32,
        item: i32,
        code: u32,
    ) -> bool {
        let (Some(&body), Some(proto)) = (
            self.items.get(&net_id),
            Self::prototype(&self.prototypes, asset_id, Some(item)),
        ) else {
            return false;
        };
        let active: Vec<_> = proto
            .parts
            .iter()
            .filter(|part| part.active(code))
            .collect();
        let volume: f32 = active.iter().map(|part| part.volume).sum();
        if volume == 0.0 {
            return false;
        }
        let rigid_body = &mut self.world.bodies[body];
        let mass = rigid_body.mass();
        let removed = rigid_body.colliders().to_vec();
        // Discard the old mass contribution before making new properties from the new geometry.
        if proto.body.center_of_mass.is_some() || proto.body.inertia.is_some() {
            rigid_body.set_additional_mass(0.0, false);
        }
        for handle in removed {
            self.world.colliders.remove(
                handle,
                &mut self.world.islands,
                &mut self.world.bodies,
                &mut self.world.soft_bodies,
                false,
            );
        }
        Self::install_pickup_colliders(
            &mut self.world,
            body,
            active,
            mass,
            volume,
            self.compound_pickups,
        );
        Self::set_pickup_mass_properties(&mut self.world, body, proto.body, mass, None);
        #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
        experimental_zero_spin_qa::cancel(self, body);
        self.dirty = true;
        true
    }

    /// Experimental A/B switch for the compound representation. Off in production.
    pub fn set_compound_pickups(&mut self, enabled: bool) {
        self.compound_pickups = enabled;
    }

    pub fn compound_pickups(&self) -> bool {
        self.compound_pickups
    }

    /// One compound collider for every part, or `None` when the parts cannot share one collider
    /// (different layers, materials, groups, hooks or sensor flags). The compound keeps each
    /// part's local pose, so geometry is unchanged. `mass(total)` scales the compound's own mass
    /// properties, which are the sum of the parts at unit density: the same distribution the
    /// per-part `mass(total * volume / sum)` insertion produces.
    fn compound_builder(parts: &[&Part], total_mass: f32) -> Option<r::ColliderBuilder> {
        let base = &parts.first()?.builder;
        if parts.len() < 2
            || parts
                .iter()
                .skip(1)
                .any(|part| !Self::mergeable_colliders(base, &part.builder))
        {
            return None;
        }
        let shapes: Vec<(r::Pose, r::SharedShape)> = parts
            .iter()
            .map(|part| (part.builder.position, part.builder.shape.clone()))
            .collect();
        let mut builder = r::ColliderBuilder::compound(shapes);
        builder.mass_properties = r::ColliderMassProps::Mass(total_mass);
        builder.friction = base.friction;
        builder.friction_combine_rule = base.friction_combine_rule;
        builder.restitution = base.restitution;
        builder.restitution_combine_rule = base.restitution_combine_rule;
        builder.active_collision_types = base.active_collision_types;
        builder.active_hooks = base.active_hooks;
        builder.active_events = base.active_events;
        builder.user_data = base.user_data;
        builder.collision_groups = base.collision_groups;
        builder.solver_groups = base.solver_groups;
        builder.enabled = base.enabled;
        builder.contact_force_event_threshold = base.contact_force_event_threshold;
        builder.contact_skin = base.contact_skin;
        Some(builder)
    }

    /// Everything a compound has to hoist to one collider must match between parts.
    fn mergeable_colliders(a: &r::ColliderBuilder, b: &r::ColliderBuilder) -> bool {
        a.is_sensor == b.is_sensor
            && a.friction == b.friction
            && a.friction_combine_rule == b.friction_combine_rule
            && a.restitution == b.restitution
            && a.restitution_combine_rule == b.restitution_combine_rule
            && a.active_collision_types == b.active_collision_types
            && a.active_hooks == b.active_hooks
            && a.active_events == b.active_events
            && a.user_data == b.user_data
            && a.collision_groups == b.collision_groups
            && a.solver_groups == b.solver_groups
            && a.enabled == b.enabled
            && a.contact_force_event_threshold == b.contact_force_event_threshold
            && a.contact_skin == b.contact_skin
    }

    pub fn remove(&mut self, net_id: u32) -> bool {
        let Some(handle) = self.items.remove(&net_id) else {
            return false;
        };
        if let Some(adaptive) = &mut self.adaptive_solver {
            adaptive.kinematics.remove(&handle);
            if self.world.bodies[handle].is_dynamic() && self.world.bodies[handle].is_ccd_enabled()
            {
                adaptive.ccd_bodies -= 1;
            }
        }
        self.watched.remove(&net_id);
        self.inventory_falls.retain(|&falling| falling != handle);
        #[cfg(feature = "experimental-ordinary-moving-gravity")]
        self.experimental_raw_falls.remove(&handle);
        #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
        self.experimental_zero_spin_eligible.remove(&handle);
        self.pickup_angular_caps.remove(&handle);
        self.angular_limits.remove(&handle);
        self.sleep_energy_times.remove(&handle);
        self.world.remove_body(handle);
        self.dirty = true;
        self.removals_pending = true;
        true
    }

    /// Records where this item is at the start of every fixed step (`watched_steps`), for rules
    /// that need the state before a collision.
    ///
    /// One that was thrown also gets the displacement of an ordinary drop (`free_fall`), so that
    /// it reaches a surface in the same step as in Unity.
    pub fn watch(&mut self, net_id: u32) {
        let Some(&handle) = self.items.get(&net_id) else {
            return;
        };
        self.watched.insert(net_id);
        #[cfg(feature = "experimental-ordinary-moving-gravity")]
        experimental_moving_gravity::stop(self, handle);
        #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
        experimental_zero_spin_qa::cancel(self, handle); // Existing watched eligibility decides anew.
        let body = &self.world.bodies[handle];
        if body.is_dynamic()
            && !body.is_sleeping()
            && body.linvel() != r::Vector::ZERO
            && body.gravity_scale() != 0.0
            && body.linear_damping() == 0.0
            && body.locked_axes().is_empty()
            && !self.inventory_falls.contains(&handle)
        {
            self.inventory_falls.push(handle);
        }
    }

    /// The awake watched items at the start of each fixed step of the last update, oldest first.
    pub fn watched_steps(&self) -> &[StepStart] {
        &self.watched_steps
    }

    pub fn motion(&self, net_id: u32) -> Option<Motion> {
        Some(Motion::read(
            self.world.bodies.get(*self.items.get(&net_id)?)?,
        ))
    }

    /// The fixed simulation interval exported from the Unity time settings.
    pub fn fixed_step(&self) -> f64 {
        self.fixed_step
    }

    pub fn contact_settings(&self) -> Option<ContactSettings> {
        self.contact_settings
    }

    pub(super) fn pickup_friction(&self, asset_id: u32, surface: Material) -> Option<(f32, f32)> {
        let part = &Self::prototype(&self.prototypes, asset_id, None)?
            .parts
            .first()?
            .builder;
        let combine = |first, second| {
            r::CoefficientCombineRule::combine(
                first,
                second,
                part.friction_combine_rule,
                geometry::combine(surface.friction_combine),
            )
        };
        Some((
            combine(
                f32::from_bits(part.user_data as u32),
                surface.static_friction.unwrap_or(surface.friction),
            ),
            combine(part.friction, surface.friction),
        ))
    }

    pub(super) fn pickup_restitution(
        &self,
        asset_id: u32,
        surface: Material,
        incoming_normal_speed: f32,
    ) -> Option<f32> {
        let part = &Self::prototype(&self.prototypes, asset_id, None)?
            .parts
            .first()?
            .builder;
        if self
            .contacts
            .bounce_threshold
            .is_some_and(|min| incoming_normal_speed < min)
        {
            return Some(0.0);
        }
        Some(r::CoefficientCombineRule::combine(
            part.restitution,
            surface.restitution,
            part.restitution_combine_rule,
            geometry::combine(surface.restitution_combine),
        ))
    }

    pub(super) fn body_panel_pose(&self, group: u32, index: usize) -> Option<(Vec3, [f32; 4])> {
        let body = self.chambers.get(&group)?.body;
        let mut matches = self.groups.get(&group)?.iter().filter_map(|handle| {
            let collider = self.world.colliders.get(*handle)?;
            (collider.parent() == Some(body)
                && self.body_collider_instance.get(handle) == Some(&index))
            .then_some(collider.position())
        });
        let pose = matches.next()?;
        matches
            .next()
            .is_none()
            .then(|| (pose.translation.to_array(), pose.rotation.to_array()))
    }

    /// The world positions of a door group's rigid-body panel colliders (the ones pickups
    /// collide with), for diagnostics and tests that compare them with the query world.
    pub fn group_panel_positions(&self, group: u32) -> Vec<[f32; 3]> {
        self.groups
            .get(&group)
            .map(|handles| {
                handles
                    .iter()
                    .filter(|h| self.panel_colliders.contains(h))
                    .filter_map(|&h| self.world.colliders.get(h))
                    .map(|c| c.position().translation.to_array())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The world poses of the map colliders an item currently touches, with their user data
    /// (static friction bits), sensor flag and the query world's matching instance (group,
    /// layer, path), for diagnostics.
    pub fn item_contacts(&self, net_id: u32) -> Vec<([f32; 3], bool, u128)> {
        let Some(&handle) = self.items.get(&net_id) else {
            return Vec::new();
        };
        let Some(body) = self.world.bodies.get(handle) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for &c in body.colliders() {
            for pair in self.world.narrow_phase.contact_pairs_with(c) {
                if !pair.has_any_active_contact() {
                    continue;
                }
                let other = if pair.collider1 == c {
                    pair.collider2
                } else {
                    pair.collider1
                };
                if let Some(collider) = self.world.colliders.get(other) {
                    out.push((
                        collider.position().translation.to_array(),
                        collider.is_sensor(),
                        collider.user_data,
                    ));
                }
            }
        }
        out
    }

    /// Match a pickup's actual colliders, including sleeping and kinematic bodies.
    pub fn item_intersects_box(
        &self,
        net_id: u32,
        center: Vec3,
        half_extents: Vec3,
    ) -> Option<bool> {
        self.item_intersects_box_on_layers(net_id, center, half_extents, u32::MAX)
    }

    /// `LockerWaypoint.AdoptPickups` detects only the authored pickup layer.
    pub fn locker_pickup_intersects_box(
        &self,
        net_id: u32,
        center: Vec3,
        half_extents: Vec3,
    ) -> Option<bool> {
        self.item_intersects_box_on_layers(net_id, center, half_extents, self.locker_pickup_layer)
    }

    fn item_intersects_box_on_layers(
        &self,
        net_id: u32,
        center: Vec3,
        half_extents: Vec3,
        mask: u32,
    ) -> Option<bool> {
        let body = self.world.bodies.get(*self.items.get(&net_id)?)?;
        let chamber = r::Cuboid::new(r::Vector::from_array(half_extents));
        let pose = r::Pose::from_translation(r::Vector::from_array(center));
        Some(body.colliders().iter().any(|&handle| {
            let collider = &self.world.colliders[handle];
            let position = collider
                .position_wrt_parent()
                .map_or(*collider.position(), |local| body.position() * local);
            collider.is_enabled()
                && collider.collision_groups().memberships.bits() & mask != 0
                && rapier3d::parry::query::intersection_test(
                    &pose,
                    &chamber,
                    &position,
                    collider.shape(),
                )
                .is_ok_and(|hit| hit.intersecting)
        }))
    }

    /// `LockerWaypoint.RevalidateAdoptedPickups` wakes retained rigid bodies.
    pub fn wake_pickup(&mut self, id: u32) {
        #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
        if let Some(&handle) = self.items.get(&id) {
            experimental_zero_spin_qa::cancel(self, handle);
        }
        if let Some(&handle) = self.items.get(&id)
            && let Some(body) = self.world.bodies.get_mut(handle)
        {
            body.wake_up(true);
            self.sleep_energy_times.remove(&handle);
            self.dirty = true;
        }
    }

    /// A locker waypoint moves a dynamic pickup's parent without replacing its velocities.
    pub fn transport_pickup(
        &mut self,
        id: u32,
        position: Vec3,
        rotation: [f32; 4],
        delta: [f32; 4],
    ) {
        let Some(&handle) = self.items.get(&id) else {
            return;
        };
        let body = &mut self.world.bodies[handle];
        let delta = pose([0.0; 3], delta).rotation;
        body.set_position(pose(position, rotation), false);
        body.set_linvel(delta * body.linvel(), false);
        self.transported.insert(handle);
        #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
        experimental_zero_spin_qa::cancel(self, handle);
        self.dirty = true;
    }

    pub fn teleport(&mut self, net_id: u32, position: Vec3, rotation: [f32; 4]) -> bool {
        let Some(&handle) = self.items.get(&net_id) else {
            return false;
        };
        #[cfg(feature = "experimental-ordinary-moving-gravity")]
        experimental_moving_gravity::stop(self, handle);
        #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
        experimental_zero_spin_qa::cancel(self, handle);
        let Some(body) = self.world.bodies.get_mut(handle) else {
            return false;
        };
        body.set_position(pose(position, rotation), true);
        self.sleep_energy_times.remove(&handle);
        self.dirty = true;
        true
    }

    /// Eject a Pocket Dimension pickup with the stock return velocity rather than its old motion.
    pub fn return_pocket_pickup(
        &mut self,
        net_id: u32,
        position: Vec3,
        rotation: [f32; 4],
        lateral_drift: [f32; 2],
    ) -> bool {
        let vertical_speed = self.world.gravity.y;
        let Some(&handle) = self.items.get(&net_id) else {
            return false;
        };
        #[cfg(feature = "experimental-ordinary-moving-gravity")]
        experimental_moving_gravity::stop(self, handle);
        #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
        experimental_zero_spin_qa::cancel(self, handle);
        let Some(body) = self.world.bodies.get_mut(handle) else {
            return false;
        };
        body.set_linvel(
            [lateral_drift[0], vertical_speed, lateral_drift[1]].into(),
            true,
        );
        body.set_position(pose(position, rotation), true);
        self.sleep_energy_times.remove(&handle);
        self.dirty = true;
        true
    }

    pub fn apply_impulse(&mut self, net_id: u32, impulse: Vec3) -> bool {
        if let Some(body) = self.dynamic_body_mut(net_id) {
            body.apply_impulse(impulse.into(), true);
            self.dirty = true;
            return true;
        }
        false
    }

    /// Apply a linear impulse at a world-space point and an additional world-space angular impulse.
    pub fn apply_point_and_angular_impulse(&mut self, net_id: u32, impulse: Vec3, point: Vec3, torque: Vec3) -> bool {
        if let Some(body) = self.dynamic_body_mut(net_id) {
            body.apply_impulse_at_point(impulse.into(), point.into(), true);
            body.apply_torque_impulse(torque.into(), true);
            self.dirty = true;
            return true;
        }
        false
    }

    pub fn apply_velocity_change(&mut self, net_id: u32, change: Vec3) -> bool {
        if let Some(body) = self.dynamic_body_mut(net_id) {
            body.apply_impulse(r::Vector::from_array(change) * body.mass(), true);
            self.dirty = true;
            return true;
        }
        false
    }

    pub fn apply_velocity_change_at_point(
        &mut self,
        net_id: u32,
        change: Vec3,
        point: Vec3,
    ) -> bool {
        if let Some(body) = self.dynamic_body_mut(net_id) {
            // Unity ForceMode.VelocityChange at a point adds the linear delta
            // independently of mass and the moment arm × delta independently
            // of inertia. Newton-second impulses use inverse inertia instead.
            let change = r::Vector::from_array(change);
            let arm = r::Vector::from_array(point) - body.center_of_mass();
            let mut angular_change = arm.cross(change);
            let axes = body.locked_axes();
            if axes.contains(r::LockedAxes::ROTATION_LOCKED_X) {
                angular_change.x = 0.0;
            }
            if axes.contains(r::LockedAxes::ROTATION_LOCKED_Y) {
                angular_change.y = 0.0;
            }
            if axes.contains(r::LockedAxes::ROTATION_LOCKED_Z) {
                angular_change.z = 0.0;
            }
            // Keep the existing linear impulse path (including translation
            // locks and wake behavior); a zero angular delta must not wake.
            body.apply_impulse(change * body.mass(), true);
            if angular_change != r::Vector::ZERO {
                body.set_angvel(body.angvel() + angular_change, true);
            }
            self.dirty = true;
            return true;
        }
        false
    }

    fn dynamic_body_mut(&mut self, net_id: u32) -> Option<&mut r::RigidBody> {
        let handle = *self.items.get(&net_id)?;
        #[cfg(feature = "experimental-ordinary-moving-gravity")]
        experimental_moving_gravity::stop(self, handle);
        #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
        experimental_zero_spin_qa::cancel(self, handle);
        let body = self
            .world
            .bodies
            .get_mut(handle)
            .filter(|body| body.is_dynamic())?;
        // Gameplay impulses strongly wake the body. The authored quiet-energy
        // timer must start over too, rather than immediately voting to sleep.
        self.sleep_energy_times.remove(&handle);
        Some(body)
    }

    /// The narrow-phase hits of the sphere against item colliders, including sleepers. A compound
    /// pickup can appear once per overlapping collider. The result follows the last fixed step.
    pub fn overlap_sphere(
        &self,
        center: Vec3,
        radius: f32,
        mask: u32,
        mut hit: impl FnMut(u32, Vec3, Vec3, f32),
    ) {
        let filter = |_: r::ColliderHandle, collider: &r::Collider| {
            collider.collision_groups().memberships.bits() & mask != 0
        };
        let ball = r::Ball::new(radius);
        let center = r::Vector::from_array(center);
        for (_, collider) in self.world.intersect_shape(
            r::Pose::from_translation(center),
            &ball,
            r::QueryFilter::only_dynamic().predicate(&filter),
        ) {
            if let Some(body) = collider
                .parent()
                .and_then(|handle| self.world.bodies.get(handle))
            {
                let mut point = body.center_of_mass();
                let mut best = f32::INFINITY;
                for &part in body.colliders() {
                    let part = &self.world.colliders[part];
                    let closest = part.shape().project_point(part.position(), center, true);
                    if closest.is_inside {
                        point = body.center_of_mass();
                        break;
                    }
                    let distance = center.distance_squared(closest.point);
                    if distance < best {
                        point = closest.point;
                        best = distance;
                    }
                }
                hit(
                    body.user_data as u32,
                    body.translation().to_array(),
                    point.to_array(),
                    body.mass(),
                );
            }
        }
    }

    /// Advances fixed steps from the simulation clock. The caller owns and reuses the output
    /// buffer. It receives awake bodies and their final transition to sleep, without a walk over
    /// the sleeping population.
    pub fn advance(&mut self, game_dt: f64, updated: &mut Vec<(u32, Motion)>) {
        self.advance_inner(game_dt, updated, None);
    }

    /// Also records solid contact starts during every fixed substep of this update.
    pub fn advance_with_contacts(
        &mut self,
        game_dt: f64,
        updated: &mut Vec<(u32, Motion)>,
        item_contacts: &mut Vec<ItemContact>,
    ) {
        item_contacts.clear();
        self.advance_inner(game_dt, updated, Some(item_contacts));
    }

    fn advance_inner(
        &mut self,
        game_dt: f64,
        updated: &mut Vec<(u32, Motion)>,
        mut item_contacts: Option<&mut Vec<ItemContact>>,
    ) {
        updated.clear();
        self.watched_steps.clear();
        #[cfg(feature = "physics-profiler")]
        {
            self.advance_phases = AdvancePhases::default();
        }
        if self.items.is_empty() {
            // The last body is gone: drop the contact graph now. Without this the narrow phase
            // keeps every stale pair (and its allocations) until an unrelated future body forces
            // a step, because the early return below never drains `ColliderSet::take_removed`.
            self.release_empty_population();
        }
        if self.items.is_empty()
            || (!self.dirty && self.world.active_bodies().all(|(_, b)| !b.is_dynamic()))
        {
            // An empty scene is a restart boundary. Timings from the previous scene must not bias
            // backend selection after the next spawn.
            if self.items.is_empty()
                && let Some(adaptive) = &mut self.adaptive_solver
            {
                adaptive.policy.reset();
                adaptive.step_cost = Duration::ZERO;
                adaptive.last_decision = PhysicsDecision::default();
            }
            self.accumulated = 0.0;
            self.transported.clear();
            return;
        }
        let carried_time = self.accumulated;
        let frame_dt = game_dt
            .max(0.0)
            .min(self.fixed_step * f64::from(MAX_STEPS_PER_UPDATE));
        self.accumulated += frame_dt;
        let steps = (((self.accumulated + self.fixed_step * 1e-6) / self.fixed_step) as u32)
            .min(MAX_STEPS_PER_UPDATE);
        if steps == 0 {
            for chamber in self.chambers.values_mut() {
                chamber.previous = chamber.target;
            }
            // A shaft change may occur on a game frame without a fixed physics step.
            for handle in self.transported.drain() {
                if let Some(body) = self.world.bodies.get(handle) {
                    updated.push((body.user_data as u32, Motion::read(body)));
                }
            }
            return;
        }
        self.accumulated = (self.accumulated - f64::from(steps) * self.fixed_step).max(0.0);
        #[cfg(feature = "physics-profiler")]
        let prescan_start = std::time::Instant::now();
        self.previously_active.clear();
        self.previously_active.extend(
            self.world
                .active_bodies()
                .filter_map(|(handle, b)| b.is_dynamic().then_some(handle)),
        );
        self.select_adaptive_solver(steps);
        #[cfg(feature = "physics-profiler")]
        let prescan = prescan_start.elapsed();
        match self.pool.mode() {
            PhysicsMode::Sequential => self.step_counts.sequential += u64::from(steps),
            PhysicsMode::Parallel { .. } => self.step_counts.parallel += u64::from(steps),
        }
        let started = self
            .adaptive_solver
            .as_ref()
            .map(|_| std::time::Instant::now());
        #[cfg(feature = "physics-profiler")]
        let step_start = std::time::Instant::now();
        let trace = traced_item();
        let phase = self.phase.clone();
        let lease = phase.as_deref().map(ComputePhase::rapier);
        let mut energy_sleep_overrides = Vec::new();
        let mut angular_damping_overrides = Vec::new();
        for step in 1..=steps {
            let cabin_trace = trace
                .filter(|_| trace_elevator())
                .and_then(|id| Some((id, self.trace_chamber(id)?, self.motion(id)?.sleeping)));
            // Sample the gameplay trajectory at this fixed tick, including carried fractional time.
            let t = ((f64::from(step) * self.fixed_step - carried_time) / frame_dt).clamp(0.0, 1.0)
                as f32;
            #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
            let mut qa_moved = Vec::new();
            for chamber in self.chambers.values() {
                let body = &mut self.world.bodies[chamber.body];
                if chamber.previous != chamber.target || *body.position() != chamber.target {
                    let next = chamber.previous.lerp(&chamber.target, t);
                    if chamber.waypoint.is_none() {
                        body.set_next_kinematic_position(next);
                    } else if *body.position() != next {
                        Self::move_waypoint(
                            &mut self.world.bodies,
                            &self.items,
                            &mut self.transported,
                            *chamber,
                            next,
                            false,
                            #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
                            &mut qa_moved,
                        );
                    }
                }
            }
            #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
            for handle in qa_moved {
                experimental_zero_spin_qa::cancel(self, handle);
            }
            self.clamp_angular_velocities(&mut angular_damping_overrides);
            #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
            experimental_zero_spin_qa::prune(self);
            #[cfg(feature = "experimental-ordinary-box-soft-ccd")]
            experimental_soft_ccd::prepare(self);
            pickup_sleep::prepare(self, &mut energy_sleep_overrides);
            #[cfg(feature = "experimental-ordinary-moving-gravity")]
            let raw_fall_step = experimental_moving_gravity::prepare(self);
            for &net_id in &self.watched {
                let Some(motion) = self.motion(net_id).filter(|motion| !motion.sleeping) else {
                    continue;
                };
                self.watched_steps.push(StepStart {
                    net_id,
                    motion,
                    seconds_before_update: frame_dt * (1.0 - f64::from(t)) + self.fixed_step,
                });
            }
            let contact_trace = trace
                .filter(|_| contact_trace::enabled())
                .and_then(|id| self.items.get(&id).copied())
                .map(|handle| contact_trace::Step::before(&self.world, handle));
            #[cfg(feature = "profiling")]
            let _step_span = sl_profiling::begin(sl_profiling::scopes::RAPIER_STEP);
            // With a single CCD substep (the production default), Rapier
            // integrates the complete fixed interval before motion clamping.
            // Do not infer the shorter intervals when multi-pass CCD is enabled,
            // nor apply this during zero-dt cleanup calls outside this loop.
            let params = self.world.integration_parameters;
            let hooks = contacts::Contacts {
                restitution_gravity_step: (params.max_ccd_substeps <= 1 && params.dt > 0.0)
                    .then_some(self.world.gravity * params.dt),
                ..self.contacts
            };
            if let Some(output) = item_contacts.as_deref_mut() {
                let first = output.len();
                let events = contacts::ContactStarts::new(
                    &self.items,
                    &self.map_contacts,
                    frame_dt * (1.0 - f64::from(t)),
                    output,
                );
                self.world.step_with_events(&hooks, &events);
                output[first..].sort_unstable_by(ItemContact::compare);
            } else {
                self.world.step_with_events(&hooks, &());
            }
            for (handle, damping) in angular_damping_overrides.drain(..) {
                if let Some(body) = self.world.bodies.get_mut(handle) {
                    body.set_angular_damping(damping);
                }
            }
            if let Some(snapshot) = contact_trace {
                snapshot.log_after(&self.world, self.trace_step + 1);
            }
            #[cfg(feature = "experimental-ordinary-moving-gravity")]
            experimental_moving_gravity::prune_after(self, raw_fall_step);
            free_fall::finish(
                &mut self.world,
                &mut self.inventory_falls,
                &self.transported,
            );
            pickup_sleep::finish(self, &mut energy_sleep_overrides);
            #[cfg(feature = "experimental-ordinary-moving-gravity")]
            experimental_moving_gravity::retain_pending(self);
            #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
            experimental_zero_spin_qa::prune(self);
            if let Some(net_id) = trace {
                self.trace_step += 1;
                if let Some(motion) = self.motion(net_id) {
                    eprintln!(
                        "physics trace step id={net_id} tick={} frame_dt={game_dt:.6} substep={step}/{steps} {motion:?}",
                        self.trace_step
                    );
                    let body = &self.world.bodies[self.items[&net_id]];
                    let activation = body.activation();
                    eprintln!(
                        "physics trace activation id={net_id} tick={} energy_per_mass={:.9} quiet_seconds={:.6} required_seconds={:.6}",
                        self.trace_step,
                        body.kinetic_energy() / body.mass(),
                        activation.time_since_can_sleep,
                        activation.time_until_sleep,
                    );
                }
            }
            if let Some((id, chamber, sleeping)) = cabin_trace {
                self.trace_elevator_step(id, chamber, sleeping);
            }
        }
        drop(lease);
        #[cfg(feature = "physics-profiler")]
        let step_time = step_start.elapsed();
        if let (Some(adaptive), Some(start)) = (&mut self.adaptive_solver, started) {
            adaptive.step_cost = start.elapsed() / steps;
        }
        // The first substep drained `ColliderSet::take_removed`, so a later empty state does
        // not need to release the graph again.
        self.removals_pending = false;
        self.dirty = false;
        #[cfg(feature = "physics-profiler")]
        let postscan_start = std::time::Instant::now();
        for chamber in self.chambers.values_mut() {
            chamber.previous = chamber.target;
            self.dirty |= *self.world.bodies[chamber.body].position() != chamber.target;
        }
        for (_, body) in self.world.active_bodies() {
            if body.is_dynamic() && !body.is_sleeping() {
                updated.push((body.user_data as u32, Motion::read(body)));
            }
        }
        for &handle in &self.previously_active {
            if let Some(body) = self.world.bodies.get(handle).filter(|b| b.is_sleeping()) {
                updated.push((body.user_data as u32, Motion::read(body)));
                self.transported.remove(&handle);
            }
        }
        for handle in self.transported.drain() {
            if let Some(body) = self.world.bodies.get(handle).filter(|b| b.is_sleeping()) {
                updated.push((body.user_data as u32, Motion::read(body)));
            }
        }
        #[cfg(feature = "physics-profiler")]
        {
            self.advance_phases = AdvancePhases {
                prescan,
                step: step_time,
                postscan: postscan_start.elapsed(),
            };
        }
    }

    pub fn body_count(&self) -> usize {
        self.items.len()
    }

    pub fn collider_count(&self) -> usize {
        self.world.colliders.len()
    }

    /// Rapier colliders of a collision group, and how many of them are enabled. A group is
    /// disabled without removing its shapes (door panels, the chopper's `Colliders` node).
    pub fn group_colliders(&self, group: u32) -> (usize, usize) {
        let handles = self.groups.get(&group).map(Vec::as_slice).unwrap_or(&[]);
        let enabled = handles
            .iter()
            .filter(|h| {
                self.world
                    .colliders
                    .get(**h)
                    .is_some_and(|c| c.is_enabled())
            })
            .count();
        (handles.len(), enabled)
    }

    /// Diagnostic snapshot of all tracked narrow-phase pairs and pairs with active contacts.
    /// Call at sample boundaries: counting walks the narrow-phase graph.
    pub fn contact_pair_counts(&self) -> (usize, usize) {
        self.world
            .contact_pairs()
            .fold((0, 0), |(all, active), pair| {
                (all + 1, active + usize::from(pair.has_any_active_contact()))
            })
    }

    /// Number of persistent islands occupied by tracked dynamic item bodies.
    pub fn item_island_count(&self) -> usize {
        self.items
            .values()
            .filter_map(|&handle| {
                self.world
                    .bodies
                    .get(handle)
                    .filter(|body| body.is_dynamic())?;
                self.world
                    .islands
                    .persistent_island_of(&self.world.bodies, handle)
            })
            .collect::<std::collections::HashSet<_>>()
            .len()
    }

    pub fn active_body_count(&self) -> usize {
        self.world
            .active_bodies()
            .filter(|(_, b)| b.is_dynamic() && !b.is_sleeping())
            .count()
    }

    /// Full body census for sampled diagnostics. The step loop does not need this scan.
    pub fn body_census(&self) -> (usize, usize, usize) {
        let mut active = 0;
        let mut sleeping = 0;
        let mut kinematic = 0;
        for (_, body) in self.world.bodies.iter() {
            if body.is_kinematic() {
                kinematic += 1;
            } else if body.is_dynamic() {
                if body.is_sleeping() {
                    sleeping += 1;
                } else {
                    active += 1;
                }
            }
        }
        (active, sleeping, kinematic)
    }

    pub fn pickup_prefab_count(&self) -> usize {
        self.prototypes.len()
    }

    pub fn shared_mesh_count(&self) -> usize {
        self.shapes.mesh_count()
    }

    pub fn skipped_shape_count(&self) -> usize {
        self.skipped_shapes
    }

    /// Selects the experimental execution backend. The pool is built once here and reused by
    /// every subsequent step; the default remains sequential in every build.
    pub fn set_physics_mode(&mut self, mode: PhysicsMode) -> Result<(), PhysicsModeError> {
        if self.phase.is_some() {
            return Err(PhysicsModeError::SharedExecutor);
        }
        let pool = parallel::PhysicsPool::new(mode)?;
        pool.attach(&mut self.world);
        self.pool = pool;
        self.adaptive_solver = None;
        Ok(())
    }

    fn select_adaptive_solver(&mut self, steps: u32) {
        let Some(adaptive) = &mut self.adaptive_solver else {
            return;
        };
        let step_interval = Duration::from_secs_f64(self.fixed_step);
        let budget = adaptive.cpu_budget.map_or_else(
            || step_interval.mul_f64(DEFAULT_PHYSICS_BUDGET_FRACTION),
            |remaining| remaining / steps,
        );
        let running_backend = match self.pool.mode() {
            PhysicsMode::Sequential => PhysicsBackend::Sequential,
            PhysicsMode::Parallel { .. } => PhysicsBackend::Parallel,
        };
        let mut load = PhysicsLoad {
            awake: self.previously_active.len(),
            // Include sleeping CCD bodies, which a contact may wake in this step.
            ccd: adaptive.ccd_bodies,
            moving_chambers: self
                .chambers
                .values()
                .filter(|chamber| {
                    chamber.previous != chamber.target
                        || *self.world.bodies[chamber.body].position() != chamber.target
                })
                .count(),
            step_cost: adaptive.step_cost,
            backend: running_backend,
            cpu_budget: budget,
            ..PhysicsLoad::default()
        };
        for (&handle, previous) in &mut adaptive.kinematics {
            let body = &self.world.bodies[handle];
            let pose = *body.position();
            load.moving_kinematic +=
                usize::from(*previous != Some(pose) || body.next_position() != &pose);
            *previous = Some(pose);
        }
        let decision = adaptive.policy.update(load, step_interval * steps);
        adaptive.last_decision = decision;
        let next = match decision.backend {
            PhysicsBackend::Sequential => &adaptive.stable,
            PhysicsBackend::Parallel => &adaptive.parallel,
        };
        if self.pool.mode() != next.mode() {
            next.attach(&mut self.world);
            self.pool = next.clone();
        }
    }

    /// Execution backend used by the current pipeline.
    pub fn physics_mode(&self) -> PhysicsMode {
        self.pool.mode()
    }

    /// Fixed integration steps actually executed since the scene was built.
    pub fn step_counts(&self) -> StepCounts {
        self.step_counts
    }

    /// Rapier's own stage timers for the last step. They only record when the crate is built
    /// with the `profiler` feature (SLRusted's `physics-profiler`); otherwise every duration is
    /// zero while `contact_pairs` is still exact.
    pub fn step_profile(&self) -> StepProfile {
        let stages = &self.world.physics_pipeline.counters.stages;
        let cd = &self.world.physics_pipeline.counters.cd;
        StepProfile {
            update: stages.update_time.time(),
            collision: stages.collision_detection_time.time(),
            broad_phase: cd.broad_phase_time.time(),
            final_broad_phase: cd.final_broad_phase_time.time(),
            narrow_phase: cd.narrow_phase_time.time(),
            island_construction: stages.island_construction_time.time(),
            island_constraints: stages.island_constraints_collection_time.time(),
            solver: stages.solver_time.time(),
            ccd: stages.ccd_time.time(),
            user_changes: stages.user_changes.time(),
            contact_pairs: cd.ncontact_pairs,
        }
    }

    /// Diagnostic for the parallel investigation: how many distinct persistent islands the
    /// awake bodies occupy, and how many bodies share the largest one.
    ///
    /// Rapier 0.36 merges every awake body into a single awake island, so this normally returns
    /// `(1, awake)` even for a scene of unconnected items. It is returned so a measurement can
    /// show that island-level partitioning is not a lever the host can pull: the parallel solver
    /// splits work by colouring constraints inside that island, not by island. Never call it per
    /// tick; it walks every awake body.
    pub fn awake_island_shape(&self) -> (usize, usize) {
        use std::collections::HashMap;
        let mut sizes: HashMap<u32, usize> = HashMap::new();
        let mut unknown = 0usize;
        for (handle, body) in self.world.active_bodies() {
            if !body.is_dynamic() {
                continue;
            }
            match self
                .world
                .islands
                .persistent_island_of(&self.world.bodies, handle)
            {
                Some(island) => *sizes.entry(island).or_default() += 1,
                None => unknown += 1,
            }
        }
        (
            sizes.len() + usize::from(unknown > 0),
            sizes.values().copied().max().unwrap_or(0),
        )
    }

    /// Time split of the last `advance` outside Rapier's stage counters. Zero unless the crate
    /// is built with `physics-profiler`, and zero when the update took no fixed step.
    pub fn advance_phases(&self) -> AdvancePhases {
        #[cfg(feature = "physics-profiler")]
        {
            self.advance_phases
        }
        #[cfg(not(feature = "physics-profiler"))]
        {
            AdvancePhases::default()
        }
    }

    /// Releases the whole contact graph after the last dynamic body was removed, then lets the
    /// collision-only pipeline forget the removed collider proxies. Returns true when it ran.
    ///
    /// Synchronize pending removals with the island manager before dropping contact arenas.
    /// Rapier's zero-length step updates contact bookkeeping without integrating bodies.
    fn release_empty_population(&mut self) -> bool {
        if !self.removals_pending {
            return false;
        }
        self.removals_pending = false;
        // The island manager keeps persistent links into the narrow phase. Discarding that
        // graph before processing removals leaves stale links when elevator bodies survive.
        let dt = self.world.integration_parameters.dt;
        self.world.integration_parameters.dt = 0.0;
        {
            let _phase = self.phase.as_deref().map(ComputePhase::rapier);
            self.world.step_with_events(&self.contacts, &());
        }
        self.world.integration_parameters.dt = dt;
        // The narrow phase owns the pair graph; the staged solver inside the pipeline owns the
        // largest per-contact arenas. Both are sized by the dead wave and would otherwise stay
        // allocated for the rest of the scene. The island manager is deliberately kept: live
        // bodies hold island indices that only Rapier can invalidate, and a fresh manager
        // corrupts kinematic integration (an elevator cabin stops for a step).
        let counters_enabled = self.world.physics_pipeline.counters.enabled();
        self.world.narrow_phase = r::NarrowPhase::new();
        self.world.physics_pipeline = r::PhysicsPipeline::new();
        // A parallel build configured a persistent Rayon pool on the old pipeline.
        self.pool.attach(&mut self.world);
        if counters_enabled {
            self.world.physics_pipeline.counters.enable();
        }
        true
    }

    /// Applies every pending collider/body removal to the broad and narrow phases without
    /// integrating or solving. Rapier drains `ColliderSet::take_removed()` only inside a
    /// pipeline pass, so a removal followed by an early-returning `advance` would keep the
    /// old contact graph alive until some future body triggers a step.
    pub fn flush_pending_changes(&mut self) {
        let contacts = self.contacts;
        let _phase = self.phase.as_deref().map(ComputePhase::rapier);
        let world = &mut self.world;
        self.pool
            .install(|| world.detect_collisions(&contacts, &()));
    }

    /// O(pairs) diagnostic census of Rapier's rigid-body world. Never call it per tick.
    pub fn contact_census(&self) -> ContactCensus {
        let mut census = ContactCensus {
            bodies: self.world.bodies.len(),
            colliders: self.world.colliders.len(),
            ..ContactCensus::default()
        };
        for pair in self.world.narrow_phase.contact_pairs() {
            census.tracked_pairs += 1;
            if pair.has_any_active_contact() {
                census.active_pairs += 1;
            }
        }
        census
    }

    /// Sets the CPU budget for one whole `advance` update. The owner supplies this from its single
    /// managed CPU budget; physics never starts a second scheduler. `Duration::ZERO` forces the
    /// stable/sequential path.
    pub fn set_physics_cpu_budget(&mut self, budget: Duration) {
        if let Some(adaptive) = &mut self.adaptive_solver {
            adaptive.cpu_budget = Some(budget);
        }
    }

    /// Returns to the conservative default budget of half the stepped simulation time.
    pub fn clear_physics_cpu_budget(&mut self) {
        if let Some(adaptive) = &mut self.adaptive_solver {
            adaptive.cpu_budget = None;
        }
    }

    /// Last adaptive decision, when the experimental backend is enabled. Diagnostics only.
    pub fn physics_decision(&self) -> Option<PhysicsDecision> {
        self.adaptive_solver
            .as_ref()
            .map(|adaptive| adaptive.last_decision)
    }

    /// Per-backend cost histories, when the experimental backend is enabled. Diagnostics only.
    pub fn physics_costs(&self) -> Option<PhysicsCostStats> {
        self.adaptive_solver
            .as_ref()
            .map(|adaptive| adaptive.policy.cost_stats())
    }

    pub fn enable_profiling(&mut self) {
        self.world.physics_pipeline.counters.enable();
    }

    pub fn profiling_enabled(&self) -> bool {
        cfg!(feature = "physics-profiler") && self.world.physics_pipeline.counters.enabled()
    }

    /// Broad, final broad and narrow phase wall time of the last profiled step.
    pub fn last_collision_costs(&self) -> [Duration; 3] {
        let counters = &self.world.physics_pipeline.counters.cd;
        [
            counters.broad_phase_time.time(),
            counters.final_broad_phase_time.time(),
            counters.narrow_phase_time.time(),
        ]
    }

    pub fn last_step_costs(&self) -> (Duration, Duration) {
        let stats = &self.world.physics_pipeline.counters.stages;
        (
            stats.collision_detection_time.time(),
            stats.solver_time.time(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Affine;
    use crate::{Placement, Shape};

    const ASSET: u32 = 123;
    const ID: u32 = 456;
    const GROUP: u32 = 7;
    const CHAMBER: u32 = 8;
    const STEP: f64 = 0.02;
    const ROTATION: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
    const DEFAULT: u8 = 0;
    const PICKUP: u8 = 1;
    const MASK: u32 = 1 << PICKUP;

    fn cuboid(at: Vec3, size: Vec3, group: u32, trigger: bool) -> Placement {
        (
            Shape::Box,
            crate::data::box_transform(&Affine::IDENTITY, at, size),
            DEFAULT,
            trigger,
            group,
            0,
        )
    }

    fn world() -> PhysicsWorld {
        world_with_executor(None)
    }

    #[cfg(feature = "experimental-ordinary-box-soft-ccd")]
    fn experimental_cuboid_world() -> PhysicsWorld {
        let mut map = world();
        let sim = map.dynamics_mut().unwrap();
        let settings = inventory_contact_settings();
        sim.contact_settings = Some(settings);
        sim.world.integration_parameters.num_solver_iterations =
            settings.solver_iterations as usize;
        sim.world.integration_parameters.num_internal_pgs_iterations =
            settings.solver_velocity_iterations as usize;
        sim.world
            .integration_parameters
            .normalized_prediction_distance = settings.contact_offset * 2.0;
        sim.world
            .integration_parameters
            .normalized_max_corrective_velocity = settings.max_depenetration_velocity;
        let part = &mut sim.prototypes.get_mut(&(ASSET, None)).unwrap().parts[0];
        part.builder.shape = r::SharedShape::cuboid(0.1, 0.1, 0.1);
        part.volume = part.builder.shape.mass_properties(1.0).mass();
        map
    }

    #[cfg(feature = "experimental-ordinary-box-friction-offset")]
    #[test]
    fn experimental_box_friction_offset_keeps_normal_contact_and_close_grip() {
        for (gap, separated) in [(0.03, false), (0.06, true)] {
            let mut map = experimental_cuboid_world();
            let sim = map.dynamics_mut().unwrap();
            // This lightweight base fixture was authored without Physics contact
            // settings; production config enables MODIFY_SOLVER_CONTACTS for
            // cuboid patch friction. Exercise the same hook in the witness.
            sim.contacts.legacy_patch_friction = true;
            let part = &mut sim.prototypes.get_mut(&(ASSET, None)).unwrap().parts[0];
            part.builder = part
                .builder
                .clone()
                .active_hooks(r::ActiveHooks::MODIFY_SOLVER_CONTACTS);
            assert!(sim.spawn_item(
                ID,
                ASSET,
                Motion {
                    velocity: [3., -5., 0.],
                    ..Motion::at([0., 0.1 + gap, 0.], ROTATION)
                },
                Some(1.),
                true,
                None
            ));
            sim.advance(STEP, &mut Vec::new());
            let body = &sim.world.bodies[sim.items[&ID]];
            let manifests: Vec<_> = body
                .colliders()
                .iter()
                .flat_map(|&part| sim.world.narrow_phase.contact_pairs_with(part))
                .filter(|pair| pair.has_any_active_contact())
                .flat_map(|pair| pair.manifolds())
                .filter(|m| !m.data.solver_contacts.is_empty())
                .collect();
            assert!(!manifests.is_empty(), "gap={gap}");
            assert!(body.is_ccd_enabled());
            assert!(body.linvel().y > -5.0, "normal response missing gap={gap}");
            if separated {
                assert!(manifests.iter().all(|m| m.data.friction == 0.0));
                assert!((body.linvel().x - 3.).abs() < 1e-5, "early drag gap={gap}");
            } else {
                assert!(manifests.iter().any(|m| m.data.friction > 0.0));
                assert!(body.linvel().x < 2.99, "close grip gap={gap}");
            }
        }
    }
    #[cfg(feature = "experimental-ordinary-box-soft-ccd")]
    #[test]
    fn experimental_box_soft_ccd_retains_hard_ccd_and_uses_actual_step_prediction() {
        let mut map = experimental_cuboid_world();
        let sim = map.dynamics_mut().unwrap();
        let motion = Motion {
            velocity: [3.0, 0.0, 0.0],
            ..Motion::at([0.0, 2.0, 0.0], ROTATION)
        };
        assert!(sim.spawn_item(ID, ASSET, motion, Some(1.0), true, None));
        let handle = sim.items[&ID];
        experimental_soft_ccd::prepare(sim);
        let dt = sim.world.integration_parameters.dt;
        let expected = (3.0 + sim.world.gravity.length() * dt) * dt;
        assert!((sim.world.bodies[handle].soft_ccd_prediction() - expected).abs() < 1e-6);
        assert!(sim.world.bodies[handle].is_ccd_enabled());
        sim.world.bodies[handle].set_linvel([0.01, 0.0, 0.0].into(), true);
        experimental_soft_ccd::prepare(sim);
        assert_eq!(sim.world.bodies[handle].soft_ccd_prediction(), 0.0);
        assert!(sim.world.bodies[handle].is_ccd_enabled());
    }

    #[cfg(feature = "experimental-ordinary-box-soft-ccd")]
    #[test]
    fn experimental_box_soft_ccd_excludes_other_motion_paths() {
        for variant in ["sphere", "compound", "pure_drop", "watched", "projectile"] {
            let mut map = match variant {
                "sphere" => world(),
                "compound" => world_with_three_part_pickup(),
                _ => experimental_cuboid_world(),
            };
            let sim = map.dynamics_mut().unwrap();
            let motion = Motion {
                velocity: if variant == "pure_drop" {
                    [0.; 3]
                } else {
                    [3., 0., 0.]
                },
                ..Motion::at([0., 2., 0.], ROTATION)
            };
            let spawned = if variant == "projectile" {
                sim.spawn_thrown_projectile(ID, ASSET, motion, 1.)
            } else if variant == "pure_drop" {
                sim.spawn_inventory_drop(ID, ASSET, motion, Some(1.), None)
            } else {
                sim.spawn_item(ID, ASSET, motion, Some(1.), true, None)
            };
            assert!(spawned);
            if variant == "watched" {
                sim.watch(ID);
            }
            experimental_soft_ccd::prepare(sim);
            assert_eq!(
                sim.world.bodies[sim.items[&ID]].soft_ccd_prediction(),
                0.0,
                "{variant}"
            );
        }
    }

    #[cfg(feature = "experimental-ordinary-box-soft-ccd")]
    #[test]
    fn experimental_box_soft_ccd_keeps_fast_wall_and_floor_support() {
        let mut map = experimental_cuboid_world();
        let sim = map.dynamics_mut().unwrap();
        assert!(sim.spawn_item(
            ID,
            ASSET,
            Motion {
                velocity: [30., 0., 0.],
                ..Motion::at([0., 0.35, 0.], ROTATION)
            },
            Some(1.),
            true,
            None
        ));
        let handle = sim.items[&ID];
        let mut updates = Vec::new();
        for tick in 1..=250 {
            sim.advance(STEP, &mut updates);
            let motion = sim.motion(ID).unwrap();
            assert!(
                motion.position[0] < 1.9 && motion.position[1] > 0.04,
                "wall/floor tick{tick}: {motion:?}"
            );
            assert!(sim.world.bodies[handle].is_ccd_enabled());
        }
    }

    #[cfg(feature = "experimental-ordinary-box-soft-ccd")]
    #[test]
    fn experimental_box_soft_ccd_keeps_moving_pickup_stack_support() {
        let mut map = experimental_cuboid_world();
        let sim = map.dynamics_mut().unwrap();
        assert!(sim.spawn_inventory_drop(
            ID,
            ASSET,
            Motion::at([0., 0.12, 0.], ROTATION),
            Some(1.),
            None
        ));
        assert!(sim.spawn_item(
            ID + 1,
            ASSET,
            Motion {
                velocity: [0., -3., 0.],
                ..Motion::at([0., 0.8, 0.], ROTATION)
            },
            Some(1.),
            true,
            None
        ));
        let mut updates = Vec::new();
        for tick in 1..=250 {
            sim.advance(STEP, &mut updates);
            for id in [ID, ID + 1] {
                let m = sim.motion(id).unwrap();
                assert!(
                    m.position[1] > 0.04,
                    "pickup {id} sank below floor tick{tick}: {m:?}"
                );
            }
        }
    }

    #[test]
    fn inventory_drop_matches_single_step_gravity_at_120_tps() {
        let mut map = world();
        let sim = map.dynamics_mut().unwrap();
        let initial = Motion::at([0.0, 5.0, 0.0], ROTATION);
        assert!(sim.spawn_inventory_drop(ID, ASSET, initial, None, None));
        let control = ID + 1;
        assert!(sim.spawn(
            control,
            ASSET,
            Motion::at([1.0, 5.0, 0.0], ROTATION),
            None,
            false
        ));
        let mut updated = Vec::new();
        for _ in 0..48 {
            sim.advance(1.0 / 120.0, &mut updated);
        }
        let corrected = sim.motion(ID).unwrap();
        let uncorrected = sim.motion(control).unwrap();
        let (ticks, dt) = (20.0_f32, STEP as f32);
        let g = sim.world.gravity.y;
        let expected_y = initial.position[1] + g * dt * dt * ticks * (ticks + 1.0) / 2.0;
        assert!(
            (corrected.position[1] - expected_y).abs() < 2e-5,
            "{corrected:?}"
        );
        assert!((corrected.velocity[1] - g * dt * ticks).abs() < 2e-5);
        assert_eq!(corrected.velocity, uncorrected.velocity);
        let n = sim.world.integration_parameters.num_solver_iterations as f32;
        let expected_gap = -g * dt * dt * ticks * (1.0 - n.recip()) / 2.0;
        assert!((uncorrected.position[1] - corrected.position[1] - expected_gap).abs() < 2e-5);
        let part = sim.world.bodies[sim.items[&ID]].colliders()[0];
        assert_eq!(
            sim.world.colliders[part].position().translation.to_array(),
            corrected.position
        );
    }

    #[test]
    fn publishes_the_start_of_solid_pickup_contacts_at_every_game_tick_rate() {
        for rate in [60, 120, 255] {
            let mut map = world();
            let sim = map.dynamics_mut().unwrap();
            let mut motion = Motion::at([0.0, 1.0, 0.0], ROTATION);
            motion.velocity = [0.0, -2.0, 0.0];
            assert!(sim.spawn(ID, ASSET, motion, None, false));
            let mut updated = Vec::new();
            let mut contacts = Vec::new();
            let mut floor_contacts = Vec::new();
            for _ in 0..rate {
                sim.advance_with_contacts(1.0 / f64::from(rate), &mut updated, &mut contacts);
                floor_contacts.extend(contacts.iter().copied());
            }
            let [contact] = floor_contacts.as_slice() else {
                panic!("expected one solid contact at {rate} TPS, got {floor_contacts:?}");
            };
            assert_eq!(contact.net_id, ID);
            assert_eq!(contact.other_item, None);
            assert_eq!(
                contact.other_map,
                Some(MapContact {
                    group: GROUP,
                    owner: 0,
                    layer: DEFAULT,
                    body: None,
                    instance: 0,
                    keycard_reader: None,
                })
            );
            assert!(contact.linear_relative_velocity[1] < -2.0, "{contact:?}");
            assert_eq!(contact.mass, 2.0);
            assert!(contact.position[1].abs() < 0.03, "{contact:?}");
            assert!(contact.normal[1] > 0.99, "{contact:?}");
            assert!(contact.relative_velocity[1] < -2.0, "{contact:?}");
            assert!((0.0..1.0 / f64::from(rate)).contains(&contact.seconds_before_update));
        }
    }

    fn world_with_executor(executor: Option<&PhysicsExecutor>) -> PhysicsWorld {
        let layers = Layers {
            names: vec!["Default".into(), "Item".into()],
            collision_matrix: vec![MASK, 1 << DEFAULT],
        };
        let mut map = PhysicsWorld::new(
            layers,
            vec![],
            vec![
                cuboid([0.0, -0.5, 0.0], [8.0, 1.0, 8.0], GROUP, false),
                cuboid([2.0, 1.0, 0.0], [0.25, 2.0, 8.0], 0, false),
                cuboid([0.0, 0.75, 0.0], [8.0, 0.1, 8.0], 0, true),
            ],
        );
        map.add_body(
            CHAMBER,
            vec![cuboid([0.0, -0.5, 0.0], [4.0, 1.0, 4.0], 0, false)],
        );
        assert!(map.set_body_pose(CHAMBER, [12.0, 0.0, 0.0], ROTATION));
        let ball = (
            Shape::Sphere {
                center: [0.0; 3],
                radius: 0.2,
            },
            Affine::IDENTITY,
            PICKUP,
            false,
            0,
            0,
        );
        let spec = RigidBodyData {
            mass: 2.0,
            rotation: ROTATION,
            linear_damping: 0.0,
            angular_damping: 0.05,
            gravity: true,
            kinematic: false,
            constraints: 0,
            center_of_mass: None,
            inertia: None,
        };
        let data = DynamicsData {
            gravity: [0.0, -9.81, 0.0],
            fixed_step: STEP,
            pickups: HashMap::new(),
            variants: HashMap::new(),
            contact_settings: None,
        };
        attach_with_executor(&mut map, data, spec, ball, executor);
        map
    }

    #[cfg(feature = "experimental-ordinary-moving-gravity")]
    fn moving_gravity_world(shape: r::SharedShape) -> PhysicsWorld {
        let mut map = world();
        let sim = map.dynamics_mut().unwrap();
        let settings = inventory_contact_settings();
        sim.contact_settings = Some(settings);
        sim.world.integration_parameters.num_solver_iterations =
            settings.solver_iterations as usize;
        sim.world.integration_parameters.num_internal_pgs_iterations =
            settings.solver_velocity_iterations as usize;
        sim.world
            .integration_parameters
            .normalized_prediction_distance = settings.contact_offset * 2.0;
        let part = &mut sim.prototypes.get_mut(&(ASSET, None)).unwrap().parts[0];
        part.builder.shape = shape;
        part.volume = part.builder.shape.mass_properties(1.0).mass();
        map
    }

    #[cfg(feature = "experimental-ordinary-moving-gravity")]
    #[test]
    fn raw_moving_gravity_matches_single_step_positions_and_keeps_velocity() {
        for shape in [
            r::SharedShape::ball(0.1),
            r::SharedShape::cuboid(0.13, 0.046, 0.098),
            r::SharedShape::cuboid(0.0266, 0.0266, 0.00675),
        ] {
            for spin in [0., 4.] {
                let mut map = moving_gravity_world(shape.clone());
                let sim = map.dynamics_mut().unwrap();
                assert!(sim.spawn_item(
                    ID,
                    ASSET,
                    Motion {
                        velocity: [1.5, 0., 0.],
                        angular_velocity: [spin, 0., 0.],
                        ..Motion::at([0., 3., 0.], ROTATION)
                    },
                    Some(0.7),
                    true,
                    None
                ));
                let handle = sim.items[&ID];
                let eligible = !cfg!(feature = "experimental-ordinary-zero-spin-qa")
                    || (spin == 0. && shape.as_cuboid().is_some());
                assert_eq!(sim.experimental_raw_falls.contains(&handle), eligible);
                let mut updates = Vec::new();
                for tick in 1..=24 {
                    sim.advance(STEP, &mut updates);
                    let m = sim.motion(ID).unwrap();
                    let t = tick as f32;
                    let dt = STEP as f32;
                    let n = sim.world.integration_parameters.num_solver_iterations as f32;
                    let term = if eligible { t + 1.0 } else { t + 1.0 / n };
                    let expected_y = 3.0 - 9.81 * dt * dt * t * term * 0.5;
                    assert!(
                        (m.position[1] - expected_y).abs() < 0.0001,
                        "tick={tick} spin={spin}: {m:?} expected {expected_y}"
                    );
                    assert!((m.velocity[1] + 9.81 * dt * t).abs() < 0.00002);
                    assert!((m.velocity[0] - 1.5).abs() < 0.00001);
                }
                assert_eq!(sim.experimental_raw_falls.contains(&handle), eligible);
                if !eligible {
                    assert_eq!(sim.world.bodies[handle].soft_ccd_prediction(), 0.0);
                }
                assert!(sim.world.bodies[handle].is_ccd_enabled());
            }
        }
    }

    #[cfg(feature = "experimental-ordinary-moving-gravity")]
    #[test]
    fn raw_moving_gravity_stops_on_hard_ccd_clamp_and_never_resumes() {
        let mut map = moving_gravity_world(r::SharedShape::cuboid(0.1, 0.1, 0.1));
        let sim = map.dynamics_mut().unwrap();
        assert!(sim.spawn_item(
            ID,
            ASSET,
            Motion {
                velocity: [30., 0., 0.],
                angular_velocity: [
                    if cfg!(feature = "experimental-ordinary-zero-spin-qa") {
                        0.
                    } else {
                        4.
                    },
                    0.,
                    0.
                ],
                ..Motion::at([1.5, 1.3, 0.], ROTATION)
            },
            Some(0.7),
            true,
            None
        ));
        let handle = sim.items[&ID];
        assert!(sim.experimental_raw_falls.contains(&handle));
        let mut updates = Vec::new();
        sim.advance(STEP, &mut updates);
        assert!(!sim.experimental_raw_falls.contains(&handle));
        assert!(!sim.inventory_falls.contains(&handle));
        assert!(sim.motion(ID).unwrap().position[0] < 1.9);
        for _ in 0..250 {
            sim.advance(STEP, &mut updates);
            let m = sim.motion(ID).unwrap();
            assert!(m.position[0] < 1.9 && m.position[1] > 0.04, "{m:?}");
            assert!(!sim.experimental_raw_falls.contains(&handle));
        }
        assert!(sim.world.bodies[handle].is_ccd_enabled());
    }

    #[cfg(feature = "experimental-ordinary-moving-gravity")]
    #[test]
    fn raw_moving_gravity_ownership_transfers_to_watch_and_external_impulse_ends_trial() {
        let mut map =
            moving_gravity_world(if cfg!(feature = "experimental-ordinary-zero-spin-qa") {
                r::SharedShape::cuboid(0.1, 0.1, 0.1)
            } else {
                r::SharedShape::ball(0.1)
            });
        let sim = map.dynamics_mut().unwrap();
        let motion = Motion {
            velocity: [1.5, 0., 0.],
            ..Motion::at([0., 3., 0.], ROTATION)
        };
        assert!(sim.spawn_item(ID, ASSET, motion, Some(0.7), true, None));
        let handle = sim.items[&ID];
        sim.watch(ID);
        assert!(!sim.experimental_raw_falls.contains(&handle));
        assert_eq!(
            sim.inventory_falls.iter().filter(|&&h| h == handle).count(),
            1
        );
        assert!(sim.remove(ID));
        assert!(sim.spawn_item(ID, ASSET, motion, Some(0.7), true, None));
        let next = sim.items[&ID];
        assert!(sim.experimental_raw_falls.contains(&next));
        assert!(sim.apply_velocity_change(ID, [0., 1., 0.]));
        assert!(!sim.experimental_raw_falls.contains(&next));
        assert!(!sim.inventory_falls.contains(&next));
        assert!(sim.remove(ID));
        assert!(sim.spawn_thrown_projectile(ID, ASSET, motion, 1.));
        assert!(!sim.experimental_raw_falls.contains(&sim.items[&ID]));
    }

    #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
    #[test]
    fn zero_spin_qa_is_initial_only_and_clones_removes_and_excludes_external_motion() {
        let mut map = experimental_cuboid_world();
        let sim = map.dynamics_mut().unwrap();
        let motion = Motion {
            velocity: [3., 0., 0.],
            ..Motion::at([0., 2., 0.], ROTATION)
        };
        assert!(sim.spawn_item(ID, ASSET, motion, Some(0.7), true, None));
        let handle = sim.items[&ID];
        assert!(sim.experimental_zero_spin_eligible.contains(&handle));
        assert!(sim.experimental_raw_falls.contains(&handle));
        // Angular motion can be generated by the solver after spawn; the classifier
        // must not flip from step to step with that motion.
        sim.world.bodies[handle].set_angvel([4., 0., 0.].into(), false);
        experimental_zero_spin_qa::prune(sim);
        experimental_soft_ccd::prepare(sim);
        assert!(sim.experimental_zero_spin_eligible.contains(&handle));
        assert!(sim.world.bodies[handle].soft_ccd_prediction() > 0.0);
        let mut cloned = sim.clone();
        assert!(cloned.experimental_zero_spin_eligible.contains(&handle));
        assert!(cloned.remove(ID));
        assert!(!cloned.experimental_zero_spin_eligible.contains(&handle));
        assert!(sim.experimental_zero_spin_eligible.contains(&handle));
        assert!(sim.apply_velocity_change(ID, [0., 1., 0.]));
        assert!(!sim.experimental_zero_spin_eligible.contains(&handle));
        assert!(!sim.experimental_raw_falls.contains(&handle));
        assert_eq!(sim.world.bodies[handle].soft_ccd_prediction(), 0.);
        assert!(sim.remove(ID));
        let spun = Motion {
            angular_velocity: [4., 0., 0.],
            ..motion
        };
        assert!(sim.spawn_item(ID, ASSET, spun, Some(0.7), true, None));
        let next = sim.items[&ID];
        // An initially spun body may later be stationary in angle; still native baseline.
        sim.world.bodies[next].set_angvel(r::Vector::ZERO, false);
        experimental_zero_spin_qa::prune(sim);
        experimental_soft_ccd::prepare(sim);
        assert!(!sim.experimental_zero_spin_eligible.contains(&next));
        assert!(!sim.experimental_raw_falls.contains(&next));
        assert_eq!(sim.world.bodies[next].soft_ccd_prediction(), 0.);
        assert!(sim.world.bodies[next].is_ccd_enabled());
    }

    #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
    #[test]
    fn zero_spin_qa_excludes_constraints_nonccd_sleep_and_forces() {
        for variant in [
            "no_ccd",
            "global_ccd0",
            "locked",
            "sleep",
            "force",
            "watch",
            "teleport",
            "projectile",
        ] {
            let mut map = experimental_cuboid_world();
            let sim = map.dynamics_mut().unwrap();
            if variant == "global_ccd0" {
                sim.world.integration_parameters.max_ccd_substeps = 0;
            }
            let motion = Motion {
                velocity: [3., 0., 0.],
                ..Motion::at([0., 2., 0.], ROTATION)
            };
            if variant == "projectile" {
                assert!(sim.spawn_thrown_projectile(ID, ASSET, motion, 1.));
            } else {
                assert!(sim.spawn_item(ID, ASSET, motion, Some(0.7), variant != "no_ccd", None));
            }
            let h = sim.items[&ID];
            match variant {
                "locked" => {
                    sim.world.bodies[h].set_locked_axes(r::LockedAxes::TRANSLATION_LOCKED_X, false)
                }
                "sleep" => sim.world.bodies[h].sleep(),
                "force" => sim.world.bodies[h].add_force([1., 0., 0.].into(), true),
                "watch" => sim.watch(ID),
                "teleport" => {
                    assert!(sim.teleport(ID, [0., 2.5, 0.], ROTATION));
                }
                _ => {}
            }
            experimental_zero_spin_qa::prune(sim);
            experimental_soft_ccd::prepare(sim);
            assert!(
                !sim.experimental_zero_spin_eligible.contains(&h),
                "{variant}"
            );
            assert!(!sim.experimental_raw_falls.contains(&h), "{variant}");
            assert_eq!(sim.world.bodies[h].soft_ccd_prediction(), 0., "{variant}");
        }
    }

    #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
    #[test]
    fn zero_spin_qa_excludes_initial_chamber_contents_and_entering_awake_pickups() {
        let mut map = experimental_cuboid_world();
        let sim = map.dynamics_mut().unwrap();
        sim.set_chamber_waypoint(CHAMBER, [0., 1., 0.], [4., 2., 4.]);
        let motion = Motion {
            velocity: [3., 0., 0.],
            ..Motion::at([12., 1.5, 0.], ROTATION)
        };
        assert!(sim.spawn_item(ID, ASSET, motion, Some(0.7), true, None));
        let h = sim.items[&ID];
        assert!(sim.inside_chamber_waypoint(h));
        assert!(!sim.experimental_zero_spin_eligible.contains(&h));
        assert!(!sim.experimental_raw_falls.contains(&h));
        assert!(sim.remove(ID));
        let entering = Motion {
            position: [9.96, 1.5, 0.],
            ..motion
        };
        assert!(sim.spawn_item(ID, ASSET, entering, Some(0.7), true, None));
        let h = sim.items[&ID];
        assert!(!sim.inside_chamber_waypoint(h));
        assert!(sim.experimental_zero_spin_eligible.contains(&h));
        sim.advance(STEP, &mut Vec::new());
        assert!(sim.inside_chamber_waypoint(h));
        assert!(!sim.motion(ID).unwrap().sleeping);
        assert!(!sim.experimental_zero_spin_eligible.contains(&h));
        assert!(!sim.experimental_raw_falls.contains(&h));
        assert_eq!(sim.world.bodies[h].soft_ccd_prediction(), 0.);
        assert!(sim.world.bodies[h].is_ccd_enabled());
    }

    #[cfg(feature = "experimental-ordinary-zero-spin-qa")]
    #[test]
    fn zero_spin_qa_cancels_actual_awake_waypoint_motion_even_without_relocation_report() {
        for report in [false, true] {
            let mut map = experimental_cuboid_world();
            let sim = map.dynamics_mut().unwrap();
            // Waypoint bounds arrive after ordinary spawn: ensure the body was enrolled
            // and has a nonzero predictive horizon before the real transport call.
            let m = Motion {
                velocity: [3., 0., 0.],
                ..Motion::at([12., 1.5, 0.], ROTATION)
            };
            assert!(sim.spawn_item(ID, ASSET, m, Some(0.7), true, None));
            let h = sim.items[&ID];
            assert!(sim.experimental_zero_spin_eligible.contains(&h));
            experimental_soft_ccd::prepare(sim);
            assert!(sim.world.bodies[h].soft_ccd_prediction() > 0.0);
            sim.set_chamber_waypoint(CHAMBER, [0., 1., 0.], [4., 2., 4.]);
            assert!(sim.inside_chamber_waypoint(h));
            if report {
                sim.relocate_chamber(CHAMBER, [0., 0.2, 0.]);
            } else {
                sim.pose_chamber(CHAMBER, [12., 0.2, 0.], ROTATION);
                sim.advance(STEP, &mut Vec::new());
            }
            let after = sim.motion(ID).unwrap();
            assert!(!after.sleeping && after.position[1] > 1.6, "{after:?}");
            assert!(
                !sim.experimental_zero_spin_eligible.contains(&h),
                "report={report}"
            );
            assert!(!sim.experimental_raw_falls.contains(&h));
            assert_eq!(sim.world.bodies[h].soft_ccd_prediction(), 0.);
            assert!(sim.world.bodies[h].is_ccd_enabled());
        }
    }
    fn attach(map: &mut PhysicsWorld, data: DynamicsData, spec: RigidBodyData, ball: Placement) {
        attach_with_executor(map, data, spec, ball, None);
    }

    #[test]
    fn locker_revalidation_wakes_sleeping_pickup() {
        let mut map = world();
        let sim = map.dynamics_mut().unwrap();
        assert!(sim.spawn(
            ID,
            ASSET,
            Motion::at([0.0, 3.0, 0.0], ROTATION),
            None,
            false
        ));
        sim.locker_pickup_layer = MASK;
        assert_eq!(
            sim.locker_pickup_intersects_box(ID, [0.0, 3.0, 0.0], [1.0; 3]),
            Some(true)
        );
        sim.locker_pickup_layer = 1 << DEFAULT;
        assert_eq!(
            sim.locker_pickup_intersects_box(ID, [0.0, 3.0, 0.0], [1.0; 3]),
            Some(false)
        );
        let handle = sim.items[&ID];
        sim.world.bodies[handle].sleep();
        assert!(sim.motion(ID).unwrap().sleeping);
        sim.wake_pickup(ID);
        assert!(!sim.motion(ID).unwrap().sleeping);
        let mut updates = Vec::new();
        sim.advance(STEP, &mut updates);
        assert!(updates.iter().any(|(id, _)| *id == ID));
    }

    fn attach_with_executor(
        map: &mut PhysicsWorld,
        data: DynamicsData,
        spec: RigidBodyData,
        ball: Placement,
        executor: Option<&PhysicsExecutor>,
    ) {
        map.dynamics = Some(Box::new(
            Dynamics::from_map(
                map,
                &data,
                vec![((ASSET, None), spec, vec![ball.into()])],
                Vec::new(),
                executor,
            )
            .unwrap(),
        ));
    }

    #[cfg(feature = "rapier-parallel")]
    #[test]
    fn a_small_awake_population_stays_sequential_with_a_parallel_executor() {
        // Round 4 measured the break-even at ~32 awake bodies (`docs/round4-simulation-report.md`):
        // below it the pool dispatch and cross-worker coordination cost more than they save, so
        // the automatic backend must not engage. 16 bodies is safely inside the sequential region.
        let executor = PhysicsExecutor::new(PhysicsMode::with_workers(2).unwrap()).unwrap();
        let mut map = world_with_executor(Some(&executor));
        let sim = map.dynamics_mut().unwrap();
        for i in 0..16 {
            let position = [(i % 4) as f32 - 1.5, 12.0, (i / 4) as f32 - 1.5];
            assert!(sim.spawn(2000 + i, ASSET, Motion::at(position, ROTATION), None, false));
        }
        for _ in 0..40 {
            // Exercise the population gate in isolation. Real step wall time can legitimately
            // trigger the separate heavy-cost gate under slow or contended test runs.
            map.dynamics_mut()
                .unwrap()
                .adaptive_solver
                .as_mut()
                .unwrap()
                .step_cost = Duration::ZERO;
            advance(&mut map, 1);
        }
        let sim = map.dynamics().unwrap();
        let counts = sim.step_counts();
        assert_eq!(counts.parallel, 0);
        assert_eq!(counts.sequential, 40);
        assert_eq!(sim.physics_mode(), PhysicsMode::Sequential);
        let decision = sim
            .physics_decision()
            .expect("the executor enables the policy");
        assert_eq!(decision.backend, PhysicsBackend::Sequential);
    }

    #[cfg(feature = "physics-profiler")]
    #[test]
    fn advance_phases_are_recorded_for_a_stepped_update() {
        let mut map = world();
        let sim = map.dynamics_mut().unwrap();
        assert!(sim.spawn(
            ID,
            ASSET,
            Motion::at([0.0, 3.0, 0.0], ROTATION),
            None,
            false
        ));
        advance(&mut map, 1);
        let phases = map.dynamics().unwrap().advance_phases();
        assert!(phases.step > Duration::ZERO);
        // The bridge passes are cheap but must have been measured in the same update.
        assert!(phases.prescan <= phases.step);
        assert!(phases.postscan <= phases.step);

        let sim = map.dynamics_mut().unwrap();
        sim.advance(0.0, &mut Vec::new());
        assert_eq!(sim.advance_phases(), AdvancePhases::default());
    }

    #[cfg(feature = "rapier-parallel")]
    #[test]
    fn adaptive_executor_runs_fixed_steps_with_parity_and_falls_back_for_ccd() {
        let executor = PhysicsExecutor::new(PhysicsMode::with_workers(2).unwrap()).unwrap();
        let mut control = world();
        let mut adaptive = world_with_executor(Some(&executor));
        for map in [&mut control, &mut adaptive] {
            let sim = map.dynamics_mut().unwrap();
            for i in 0..72 {
                let position = [(i % 9) as f32 - 4.0, 12.0, (i / 9) as f32 - 4.0];
                assert!(sim.spawn(1000 + i, ASSET, Motion::at(position, ROTATION), None, false));
            }
        }
        for _ in 0..24 {
            advance(&mut control, 1);
            advance(&mut adaptive, 1);
            for id in 1000..1072 {
                assert_eq!(
                    control.dynamics().unwrap().motion(id),
                    adaptive.dynamics().unwrap().motion(id)
                );
            }
        }
        let before = adaptive.dynamics().unwrap().step_counts();
        assert!(before.parallel > 0);
        assert_eq!(before.sequential + before.parallel, 24);
        for map in [&mut control, &mut adaptive] {
            let sim = map.dynamics_mut().unwrap();
            assert!(sim.spawn(ID, ASSET, Motion::at([0.0, 2.0, 0.0], ROTATION), None, true));
            advance(map, 1);
        }
        let sim = adaptive.dynamics().unwrap();
        assert_eq!(sim.physics_mode(), PhysicsMode::Sequential);
        assert_eq!(sim.step_counts().sequential, before.sequential + 1);
        assert_eq!(sim.step_counts().parallel, before.parallel);
        assert_eq!(sim.motion(ID), control.dynamics().unwrap().motion(ID));
    }

    #[cfg(feature = "rapier-parallel")]
    #[test]
    fn shared_dynamics_retains_its_persistent_executor() {
        let phase = std::sync::Arc::new(ComputePhase::default());
        let executor = PhysicsExecutor::new(PhysicsMode::with_workers(2).unwrap())
            .unwrap()
            .with_compute_phase(phase.clone());
        let mut map = world_with_executor(Some(&executor));
        let sim = map.dynamics_mut().unwrap();
        assert!(std::sync::Arc::ptr_eq(sim.phase.as_ref().unwrap(), &phase));
        assert!(std::sync::Arc::ptr_eq(
            sim.clone().phase.as_ref().unwrap(),
            &phase
        ));
        assert_eq!(
            sim.set_physics_mode(PhysicsMode::Sequential),
            Err(PhysicsModeError::SharedExecutor)
        );
        assert!(
            phase.try_gameplay().is_some(),
            "initial setup releases the phase"
        );
    }

    #[cfg(feature = "rapier-parallel")]
    #[test]
    fn explicit_zero_cpu_budget_keeps_sequential_and_runs_every_fixed_step() {
        let executor = PhysicsExecutor::new(PhysicsMode::with_workers(2).unwrap()).unwrap();
        let mut map = world_with_executor(Some(&executor));
        let sim = map.dynamics_mut().unwrap();
        sim.set_physics_cpu_budget(Duration::ZERO);
        for i in 0..72 {
            let position = [(i % 9) as f32 - 4.0, 12.0, (i / 9) as f32 - 4.0];
            assert!(sim.spawn(1000 + i, ASSET, Motion::at(position, ROTATION), None, false));
        }
        for _ in 0..24 {
            advance(&mut map, 1);
        }
        let sim = map.dynamics().unwrap();
        let counts = sim.step_counts();
        assert_eq!(counts.sequential, 24);
        assert_eq!(counts.parallel, 0);
        assert_eq!(sim.physics_mode(), PhysicsMode::Sequential);
        assert_eq!(
            sim.physics_decision().map(|d| d.reason),
            Some(PhysicsDecisionReason::CpuBudgetExhausted)
        );
    }

    #[cfg(feature = "rapier-parallel")]
    #[test]
    fn explicit_budget_does_not_change_the_fixed_step_accumulator() {
        let executor = PhysicsExecutor::new(PhysicsMode::with_workers(2).unwrap()).unwrap();
        let mut map = world_with_executor(Some(&executor));
        let sim = map.dynamics_mut().unwrap();
        sim.set_physics_cpu_budget(Duration::from_millis(1));
        assert!(sim.spawn(
            ID,
            ASSET,
            Motion::at([0.0, 1.5, 0.0], ROTATION),
            None,
            false
        ));

        sim.advance(STEP * 0.5, &mut Vec::new());
        let counts = sim.step_counts();
        assert_eq!(counts.sequential + counts.parallel, 0);
        sim.advance(STEP * 0.5, &mut Vec::new());
        let counts = sim.step_counts();
        assert_eq!(counts.sequential + counts.parallel, 1);
    }

    #[cfg(feature = "rapier-parallel")]
    #[test]
    fn removing_the_last_body_resets_adaptive_cost_history() {
        let executor = PhysicsExecutor::new(PhysicsMode::with_workers(2).unwrap()).unwrap();
        let mut map = world_with_executor(Some(&executor));
        let sim = map.dynamics_mut().unwrap();
        for i in 0..72 {
            let position = [(i % 9) as f32 - 4.0, 12.0, (i / 9) as f32 - 4.0];
            assert!(sim.spawn(1000 + i, ASSET, Motion::at(position, ROTATION), None, false));
        }
        for _ in 0..24 {
            advance(&mut map, 1);
        }
        let sim = map.dynamics().unwrap();
        assert!(
            sim.physics_costs()
                .is_some_and(|costs| costs.parallel_samples > 0)
        );

        let sim = map.dynamics_mut().unwrap();
        for id in 1000..1072 {
            assert!(sim.remove(id));
        }
        advance(&mut map, 1);
        let sim = map.dynamics().unwrap();
        assert_eq!(sim.physics_costs(), Some(PhysicsCostStats::default()));
        assert_eq!(sim.physics_decision(), Some(PhysicsDecision::default()));
    }

    /// A pickup prototype with the HE layout: a sphere plus two capsules whose collider
    /// attributes match, so the compound path can merge them.
    fn world_with_three_part_pickup() -> PhysicsWorld {
        let mut map = world_with_executor(None);
        let spec = RigidBodyData {
            mass: 1.0,
            rotation: ROTATION,
            linear_damping: 0.0,
            angular_damping: 0.0,
            gravity: true,
            kinematic: false,
            constraints: 0,
            center_of_mass: None,
            inertia: None,
        };
        let parts = vec![
            (
                Shape::Sphere {
                    center: [0.0; 3],
                    radius: 0.11,
                },
                Affine::IDENTITY,
                PICKUP,
                false,
                0,
                0,
            ),
            (
                Shape::Capsule {
                    a: [0.0, 0.0, 0.06],
                    b: [0.0, 0.0, -0.06],
                    radius: 0.045,
                },
                Affine::IDENTITY,
                PICKUP,
                false,
                0,
                0,
            ),
            (
                Shape::Capsule {
                    a: [0.0, 0.04, 0.0],
                    b: [0.0, -0.04, 0.0],
                    radius: 0.04,
                },
                Affine::IDENTITY,
                PICKUP,
                false,
                0,
                0,
            ),
        ];
        let data = DynamicsData {
            gravity: [0.0, -9.81, 0.0],
            fixed_step: STEP,
            pickups: HashMap::new(),
            variants: HashMap::new(),
            contact_settings: None,
        };
        // `HegProjectile` material: 0.6 restitution, 0.5 friction.
        let placements: Vec<ColliderPlacement> = parts
            .into_iter()
            .map(|part| {
                let mut placement: ColliderPlacement = part.into();
                placement.material.restitution = 0.6;
                placement.material.static_friction = Some(0.5);
                placement
            })
            .collect();
        map.dynamics = Some(Box::new(
            Dynamics::from_map(
                &map,
                &data,
                vec![((ASSET, None), spec, placements)],
                Vec::new(),
                None,
            )
            .unwrap(),
        ));
        map
    }

    fn thrown(position: Vec3) -> Motion {
        Motion {
            position,
            rotation: ROTATION,
            velocity: [1.5, 0.0, 0.5],
            angular_velocity: [0.0, 2.0, 0.0],
            sleeping: false,
        }
    }

    #[test]
    fn pocket_return_replaces_linear_velocity_without_losing_spin() {
        let mut map = world_with_three_part_pickup();
        let sim = map.dynamics_mut().unwrap();
        sim.world.gravity.y = -7.25;
        let before = thrown([0.0, 3.0, 0.0]);
        assert!(sim.spawn_item(ID, ASSET, before, Some(0.8), false, None));

        let exit_position = [1.0, 12.0, 3.0];
        let lateral_drift = [0.2, -0.2];
        assert!(sim.return_pocket_pickup(ID, exit_position, before.rotation, lateral_drift));

        let after = sim.motion(ID).expect("return retains the same pickup");
        assert_eq!(after.position, exit_position);
        assert_eq!(after.rotation, before.rotation);
        assert_eq!(after.velocity, [0.2, -7.25, -0.2]);
        assert_eq!(after.angular_velocity, before.angular_velocity);
        assert!(!after.sleeping);
    }

    #[test]
    fn changing_attachments_keeps_the_rigid_body_and_its_motion() {
        let mut map = world_with_three_part_pickup();
        let sim = map.dynamics_mut().unwrap();
        let proto = sim.prototypes.get_mut(&(ASSET, None)).unwrap();
        proto.parts[1].attachments = vec![1];
        proto.parts[2].attachments = vec![2];
        let motion = thrown([0.0, 3.0, 0.0]);
        assert!(sim.spawn_item(ID, ASSET, motion, Some(0.8), true, Some((1, 3))));
        let handle = sim.items[&ID];
        assert_eq!(sim.world.bodies[handle].colliders().len(), 3);

        assert!(sim.update_pickup_attachments(ID, ASSET, 1, 1));
        assert_eq!(sim.items[&ID], handle);
        assert_eq!(sim.world.bodies[handle].colliders().len(), 2);
        assert!((sim.world.bodies[handle].mass() - 0.8).abs() < 1e-6);
        assert!(sim.world.bodies[handle].is_ccd_enabled());
        assert_eq!(sim.motion(ID), Some(motion));
    }

    #[test]
    fn pickup_sweep_combines_restitution_and_suppresses_slow_bounces() {
        let mut map = world_with_three_part_pickup();
        map.dynamics_mut().unwrap().contacts.bounce_threshold = Some(2.0);
        // The extracted HE material has 0.6 restitution and the fixture floor has 0.
        assert_eq!(map.pickup_restitution_at(ASSET, 0, 15.0), Some(0.3));
        assert_eq!(map.pickup_restitution_at(ASSET, 0, 1.0), Some(0.0));
    }

    /// The compound keeps the per-part mass distribution: same total mass, centre of mass and
    /// principal inertia as three separate colliders.
    #[test]
    fn compound_preserves_mass_properties() {
        let mut separate = world_with_three_part_pickup();
        let mut compound = world_with_three_part_pickup();
        // Explicit, so the process-wide experiment switch cannot flip both sides.
        separate.dynamics_mut().unwrap().set_compound_pickups(false);
        compound.dynamics_mut().unwrap().set_compound_pickups(true);
        for map in [&mut separate, &mut compound] {
            let sim = map.dynamics_mut().unwrap();
            assert!(sim.spawn(ID, ASSET, thrown([0.0, 5.0, 0.0]), None, false));
        }
        assert_eq!(
            compound.dynamics().unwrap().contact_census().colliders,
            separate.dynamics().unwrap().contact_census().colliders - 2,
            "three parts become one collider"
        );
        let mprops = |map: &PhysicsWorld| {
            let sim = map.dynamics().unwrap();
            let body = sim.items[&ID];
            sim.world.bodies[body].mass_properties().local_mprops
        };
        let (a, b) = (mprops(&separate), mprops(&compound));
        assert!((a.mass() - b.mass()).abs() < 1e-5, "{a:?} vs {b:?}");
        for axis in 0..3 {
            assert!((a.local_com[axis] - b.local_com[axis]).abs() < 1e-5);
        }
        let (ia, ib) = (a.principal_inertia(), b.principal_inertia());
        for axis in 0..3 {
            assert!(
                (ia[axis] - ib[axis]).abs() < 1e-4,
                "inertia {ia:?} vs {ib:?}"
            );
        }
    }

    /// A thrown compound body follows the same trajectory, bounces on the same floor and keeps
    /// contacts. Tolerance covers solver ordering, not a different physical model.
    #[test]
    fn compound_matches_the_separate_trajectory_and_contacts() {
        let mut separate = world_with_three_part_pickup();
        let mut compound = world_with_three_part_pickup();
        // Explicit, so the process-wide experiment switch cannot flip both sides.
        separate.dynamics_mut().unwrap().set_compound_pickups(false);
        compound.dynamics_mut().unwrap().set_compound_pickups(true);
        let mut worst = 0.0f32;
        for map in [&mut separate, &mut compound] {
            let sim = map.dynamics_mut().unwrap();
            assert!(sim.spawn(ID, ASSET, thrown([0.0, 2.0, 0.0]), None, true));
        }
        for _ in 0..240 {
            advance(&mut separate, 1);
            advance(&mut compound, 1);
            let a = separate.dynamics().unwrap().motion(ID).unwrap();
            let b = compound.dynamics().unwrap().motion(ID).unwrap();
            for axis in 0..3 {
                worst = worst.max((a.position[axis] - b.position[axis]).abs());
            }
        }
        // Measured representation drift for a spinning slide with the HE material over 4.8 s:
        // ~6.6 cm, while the vertical drop stays within 1 cm. This is the reason the compound
        // stays an opt-in experiment instead of the production representation.
        assert!(worst < 0.08, "trajectories diverged by {worst} m");
        let a = separate.dynamics().unwrap().motion(ID).unwrap();
        let b = compound.dynamics().unwrap().motion(ID).unwrap();
        for axis in 0..3 {
            assert!((a.velocity[axis] - b.velocity[axis]).abs() < 0.25);
        }
        let census = compound.dynamics().unwrap().contact_census();
        assert!(census.tracked_pairs > 0, "the floor contact disappeared");
    }

    /// Parts that cannot share one collider (different friction here) keep the separate path.
    #[test]
    fn compound_falls_back_when_part_attributes_differ() {
        let mut map = world_with_three_part_pickup();
        let base = map.dynamics().unwrap().contact_census().colliders;
        let sim = map.dynamics_mut().unwrap();
        sim.set_compound_pickups(true);
        sim.prototypes.get_mut(&(ASSET, None)).unwrap().parts[1]
            .builder
            .friction = 0.4;
        assert!(sim.spawn(ID, ASSET, thrown([0.0, 5.0, 0.0]), None, false));
        assert_eq!(
            sim.contact_census().colliders - base,
            3,
            "a mismatched part must not be merged silently"
        );
    }

    /// A vertical drop with the HE material must bounce to the same apex and rest at the same
    /// height. This isolates the contact model from long sliding friction.
    #[test]
    fn compound_matches_a_vertical_drop_and_bounce() {
        let mut separate = world_with_three_part_pickup();
        let mut compound = world_with_three_part_pickup();
        // Explicit, so the process-wide experiment switch cannot flip both sides.
        separate.dynamics_mut().unwrap().set_compound_pickups(false);
        compound.dynamics_mut().unwrap().set_compound_pickups(true);
        for map in [&mut separate, &mut compound] {
            let sim = map.dynamics_mut().unwrap();
            let motion = Motion {
                position: [0.0, 2.0, 0.0],
                rotation: ROTATION,
                velocity: [0.0; 3],
                angular_velocity: [0.0; 3],
                sleeping: false,
            };
            assert!(sim.spawn(ID, ASSET, motion, None, true));
        }
        let mut apex = [0.0f32; 2];
        let mut resting = [[0.0f32; 2]; 2];
        for step in 0..240 {
            advance(&mut separate, 1);
            advance(&mut compound, 1);
            for (index, map) in [&separate, &compound].into_iter().enumerate() {
                let motion = map.dynamics().unwrap().motion(ID).unwrap();
                if step < 60 {
                    apex[index] = apex[index].max(motion.position[1]);
                }
                resting[index] = [motion.position[0], motion.position[1]];
            }
        }
        assert!(
            (apex[0] - apex[1]).abs() < 0.01,
            "bounce apex {} vs {}",
            apex[0],
            apex[1]
        );
        for axis in 0..2 {
            assert!(
                (resting[0][axis] - resting[1][axis]).abs() < 0.01,
                "resting pose {:?} vs {:?}",
                resting[0],
                resting[1]
            );
        }
    }

    /// CCD uses the compound shape like any other: a fast fall must still stop on the floor.
    #[test]
    fn compound_ccd_stops_a_fast_fall_on_the_floor() {
        let mut map = world_with_three_part_pickup();
        map.dynamics_mut().unwrap().set_compound_pickups(true);
        let motion = Motion {
            position: [0.0, 5.0, 0.0],
            rotation: ROTATION,
            velocity: [0.0, -60.0, 0.0],
            angular_velocity: [0.0; 3],
            sleeping: false,
        };
        assert!(
            map.dynamics_mut()
                .unwrap()
                .spawn(ID, ASSET, motion, None, true)
        );
        let mut lowest = f32::INFINITY;
        for _ in 0..120 {
            advance(&mut map, 1);
            let y = map.dynamics().unwrap().motion(ID).unwrap().position[1];
            lowest = lowest.min(y);
        }
        // 60 m/s covers 1.2 m per fixed step; without CCD the body passes through the floor.
        // With restitution 0.6 it may bounce far, so only the floor crossing is asserted.
        assert!(
            lowest > -0.2,
            "the fast body passed through the floor (lowest y={lowest})"
        );
        let y = map.dynamics().unwrap().motion(ID).unwrap().position[1];
        assert!(y.is_finite());
    }

    /// The last body of a wave frees Rapier's contact graph and solver workspaces right away.
    /// Before this, the graph of a dead wave stayed allocated until an unrelated spawn stepped
    /// the pipeline, and `advance` kept reporting the stale pairs.
    #[test]
    fn removing_the_last_body_releases_the_contact_graph() {
        let mut map = world();
        {
            let sim = map.dynamics_mut().unwrap();
            #[cfg(feature = "physics-profiler")]
            sim.enable_profiling();
            for i in 0..40 {
                assert!(sim.spawn(
                    1000 + i,
                    ASSET,
                    Motion::at([0.0, 0.0, 0.0], ROTATION),
                    None,
                    false
                ));
            }
        }
        advance(&mut map, 1);
        let before = map.dynamics().unwrap().contact_census();
        assert_eq!(before.bodies, 41, "forty pickups and the chamber");
        assert!(
            before.tracked_pairs >= 40,
            "every body pairs with the floor: {before:?}"
        );
        assert!(before.active_pairs > 0);

        {
            let sim = map.dynamics_mut().unwrap();
            for i in 0..40 {
                assert!(sim.remove(1000 + i));
            }
            assert_eq!(sim.contact_census().tracked_pairs, before.tracked_pairs);
        }
        advance(&mut map, 1);
        let after = map.dynamics().unwrap().contact_census();
        assert_eq!(map.dynamics().unwrap().body_census(), (0, 0, 1));
        #[cfg(feature = "physics-profiler")]
        assert!(map.dynamics().unwrap().profiling_enabled());
        assert_eq!(after.bodies, 1, "only the chamber body remains");
        assert_eq!(after.tracked_pairs, 0, "the stale contact graph is gone");
        assert_eq!(after.active_pairs, 0);
        assert_eq!(after.colliders, 3, "the map colliders and the chamber stay");

        // A new wave starts from a clean graph and still collides.
        {
            let sim = map.dynamics_mut().unwrap();
            assert!(sim.spawn(
                2000,
                ASSET,
                Motion::at([0.0, 0.0, 0.0], ROTATION),
                None,
                false
            ));
            assert!(sim.spawn(
                2001,
                ASSET,
                Motion::at([0.1, 0.0, 0.0], ROTATION),
                None,
                false
            ));
        }
        advance(&mut map, 1);
        let wave = map.dynamics().unwrap();
        assert!(wave.contact_census().tracked_pairs > 0);
        assert!(wave.contact_census().active_pairs > 0);
        let motion = wave.motion(2000).unwrap();
        assert!(motion.position.iter().all(|v| v.is_finite()));
    }

    /// Repeated spawn/remove waves must not accumulate collider handles or graph pairs.
    #[test]
    fn repeated_waves_release_the_graph_each_cycle() {
        let mut map = world();
        let baseline = map.dynamics().unwrap().contact_census();
        for cycle in 0..3u32 {
            {
                let sim = map.dynamics_mut().unwrap();
                for i in 0..20 {
                    assert!(sim.spawn(
                        cycle * 100 + i,
                        ASSET,
                        Motion::at([0.0, 0.0, 0.0], ROTATION),
                        None,
                        false
                    ));
                }
            }
            advance(&mut map, 1);
            let live = map.dynamics().unwrap().contact_census();
            assert!(live.tracked_pairs > 0, "cycle {cycle} produced no pairs");
            assert_eq!(live.bodies, baseline.bodies + 20);
            {
                let sim = map.dynamics_mut().unwrap();
                for i in 0..20 {
                    assert!(sim.remove(cycle * 100 + i));
                }
            }
            advance(&mut map, 1);
            let released = map.dynamics().unwrap().contact_census();
            assert_eq!(released.tracked_pairs, 0, "cycle {cycle} kept pairs");
            assert_eq!(released.bodies, baseline.bodies);
            assert_eq!(
                released.colliders, baseline.colliders,
                "cycle {cycle} leaked colliders"
            );
        }
    }

    /// Removing one body out of a live population must not drop warm-start state of the others.
    #[test]
    fn partial_removal_keeps_the_live_contact_graph() {
        let mut map = world();
        {
            let sim = map.dynamics_mut().unwrap();
            assert!(sim.spawn(
                3000,
                ASSET,
                Motion::at([0.0, 0.0, 0.0], ROTATION),
                None,
                false
            ));
            assert!(sim.spawn(
                3001,
                ASSET,
                Motion::at([0.05, 0.0, 0.0], ROTATION),
                None,
                false
            ));
        }
        advance(&mut map, 1);
        let before = map.dynamics().unwrap().contact_census();
        {
            let sim = map.dynamics_mut().unwrap();
            assert!(sim.remove(3001));
            assert_eq!(sim.body_count(), 1);
        }
        advance(&mut map, 1);
        let after = map.dynamics().unwrap().contact_census();
        assert_eq!(after.bodies, 2, "pickup and chamber");
        assert!(
            after.tracked_pairs > 0,
            "the surviving body keeps its contacts: {before:?} -> {after:?}"
        );
    }

    fn advance(map: &mut PhysicsWorld, ticks: usize) -> bool {
        let mut updated = Vec::new();
        let mut sent_sleep = false;
        for _ in 0..ticks {
            map.dynamics_mut().unwrap().advance(STEP, &mut updated);
            sent_sleep |= updated
                .iter()
                .any(|&(id, motion)| id == ID && motion.sleeping);
        }
        sent_sleep
    }

    #[test]
    fn sleeps_remains_queryable_wakes_and_removes_all_handles() {
        let mut map = world();
        let sim = map.dynamics_mut().unwrap();
        let fixed_count = sim.collider_count();
        assert!(sim.spawn(
            ID,
            ASSET,
            Motion::at([0.0, 1.5, 0.0], ROTATION),
            None,
            false
        ));
        assert!(advance(&mut map, 240));
        let sim = map.dynamics_mut().unwrap();
        let resting = sim.motion(ID).unwrap();
        assert!(resting.sleeping);
        assert!((resting.position[1] - 0.2).abs() < 0.02, "{resting:?}");
        let mut found = Vec::new();
        sim.overlap_sphere(resting.position, 0.3, MASK, |id, _, _, _| found.push(id));
        assert_eq!(found, [ID]);
        assert!(sim.apply_impulse(ID, [0.0, 4.0, 0.0]));
        advance(&mut map, 10);
        let sim = map.dynamics_mut().unwrap();
        assert!(sim.motion(ID).unwrap().position[1] > resting.position[1] + 0.1);
        assert!(sim.remove(ID));
        assert_eq!(sim.body_count(), 0);
        assert_eq!(sim.collider_count(), fixed_count);
        assert_eq!(sim.motion(ID), None);
        sim.overlap_sphere(resting.position, 2.0, MASK, |_, _, _, _| {
            panic!("removed collider")
        });
    }

    #[test]
    fn ordinary_inventory_drop_reports_sleep_once_and_wakes_on_nonzero_impulse() {
        let mut map = world();
        let sim = map.dynamics_mut().unwrap();
        assert!(sim.spawn_inventory_drop(
            ID,
            ASSET,
            Motion::at([0.0, 1.5, 0.0], ROTATION),
            None,
            None,
        ));
        let mut updated = Vec::new();
        let mut sleep_updates = 0;
        for _ in 0..150 {
            sim.advance(STEP, &mut updated);
            sleep_updates += updated
                .iter()
                .filter(|(id, m)| *id == ID && m.sleeping)
                .count();
        }
        assert_eq!(sleep_updates, 1);
        assert!(sim.motion(ID).unwrap().sleeping);
        assert!(sim.apply_impulse(ID, [0.0; 3]));
        sim.advance(STEP, &mut updated);
        assert!(updated.is_empty());
        assert!(sim.motion(ID).unwrap().sleeping);

        assert!(sim.apply_impulse(ID, [0.0, 4.0, 0.0]));
        assert!(!sim.motion(ID).unwrap().sleeping);
        sim.advance(STEP, &mut updated);
        assert!(
            updated
                .iter()
                .any(|(id, m)| *id == ID && !m.sleeping && m.velocity[1] > 0.0)
        );
    }

    fn inventory_contact_settings() -> crate::data::ContactSettings {
        crate::data::ContactSettings {
            bounce_threshold: 2.0,
            contact_offset: 0.01,
            max_depenetration_velocity: 10.0,
            max_angular_speed: 7.0,
            sleep_energy_threshold: 0.005,
            solver_iterations: 6,
            solver_velocity_iterations: 1,
            friction_type: Some(0),
            improved_patch_friction: false,
        }
    }

    #[test]
    fn pickup_world_applies_extracted_contact_solver_settings() {
        let map = world();
        let data = DynamicsData {
            gravity: [0.0, -9.81, 0.0],
            fixed_step: STEP,
            pickups: HashMap::new(),
            variants: HashMap::new(),
            contact_settings: Some(inventory_contact_settings()),
        };
        let sim = Dynamics::from_map(&map, &data, Vec::new(), Vec::new(), None).unwrap();
        let p = &sim.world.integration_parameters;
        assert_eq!(p.num_solver_iterations, 6);
        assert_eq!(p.num_internal_pgs_iterations, 1);
        assert!((p.normalized_max_corrective_velocity - 10.0).abs() < 1e-6);
        assert!((p.normalized_prediction_distance - 0.02).abs() < 1e-6);
    }

    #[test]
    fn native_default_pickup_angular_cap_preserves_raised_throw_and_sleep_eligibility() {
        // Unity 6000.4.11f1 native-run04:
        // initial spin12, damping .05 => default cap7 on step1, 6.993 on step2.
        // Inventory throw raises its limit to12 => 11.988, 11.976012.
        for (inventory, expected) in [(false, [7.0, 6.993]), (true, [11.988, 11.976012])] {
            let mut map = world();
            let sim = map.dynamics_mut().unwrap();
            sim.contact_settings = Some(inventory_contact_settings());
            sim.contacts.bounce_threshold = Some(2.0);
            let spec = &mut sim.prototypes.get_mut(&(ASSET, None)).unwrap().body;
            spec.gravity = false;
            spec.angular_damping = 0.05;
            let mut start = Motion::at([0.0, 10.0, 0.0], ROTATION);
            start.angular_velocity = [0.0, 12.0, 0.0];
            if inventory {
                assert!(sim.spawn_inventory_drop(ID, ASSET, start, None, None));
            } else {
                assert!(sim.spawn_item(ID, ASSET, start, None, false, None));
            }
            let handle = sim.items[&ID];
            // Only ordinary inventory drops participate in authored quiet-energy tracking.
            assert_eq!(sim.angular_limits.contains_key(&handle), inventory);
            let damping = sim.world.bodies[handle].angular_damping();
            assert_eq!(sim.motion(ID).unwrap().angular_velocity[1], 12.0);
            for (step, want) in expected.into_iter().enumerate() {
                sim.advance(STEP, &mut Vec::new());
                let motion = sim.motion(ID).unwrap();
                assert!(
                    (motion.angular_velocity[1] - want).abs() < 0.0001,
                    "inventory={inventory}, step={}, actual={:?}, expected={want}",
                    step + 1,
                    motion.angular_velocity
                );
                assert_eq!(
                    sim.world.bodies[handle].angular_damping(),
                    damping,
                    "per-step clamp must not persistently change damping"
                );
                assert!(!motion.sleeping);
                assert_eq!(sim.angular_limits.contains_key(&handle), inventory);
            }
        }
    }

    #[test]
    fn projectile_path_does_not_inherit_the_generic_pickup_limit() {
        let mut map = world();
        let sim = map.dynamics_mut().unwrap();
        sim.contact_settings = Some(inventory_contact_settings());
        sim.contacts.bounce_threshold = Some(2.0);
        let spec = &mut sim.prototypes.get_mut(&(ASSET, None)).unwrap().body;
        spec.gravity = false;
        spec.angular_damping = 0.05;
        let mut start = Motion::at([0.0, 10.0, 0.0], ROTATION);
        start.angular_velocity = [0.0, 12.0, 0.0];
        assert!(sim.spawn_thrown_projectile(ID, ASSET, start, 1.0));
        sim.advance(STEP, &mut Vec::new());
        assert!((sim.motion(ID).unwrap().angular_velocity[1] - 11.988).abs() < 0.0001);
    }

    #[test]
    fn inventory_angular_clamp_uses_prefab_limit_raised_by_throw_spin() {
        let mut map = world_with_three_part_pickup();
        let sim = map.dynamics_mut().unwrap();
        sim.contact_settings = Some(inventory_contact_settings());
        // A throw spin above the prefab limit raises the limit (`CmdDropItem`).
        let mut thrown_motion = Motion::at([0.0, 3.0, 0.0], ROTATION);
        thrown_motion.angular_velocity = [0.0, 20.0, 0.0];
        assert!(sim.spawn_inventory_drop(ID, ASSET, thrown_motion, Some(0.5), None));
        let handle = sim.items[&ID];
        sim.world.bodies[handle].set_angvel(r::Vector::new(0.0, 30.0, 0.0), false);
        advance(&mut map, 1);
        let motion = map.dynamics().unwrap().motion(ID).unwrap();
        assert!(
            (crate::math::length(motion.angular_velocity) - 20.0).abs() < 0.01,
            "{motion:?}"
        );
        assert!(map.dynamics_mut().unwrap().remove(ID));

        // Without a throw spin the prefab limit applies.
        let sim = map.dynamics_mut().unwrap();
        assert!(sim.spawn_inventory_drop(
            ID,
            ASSET,
            Motion::at([0.0, 3.0, 0.0], ROTATION),
            Some(0.5),
            None
        ));
        let handle = sim.items[&ID];
        sim.world.bodies[handle].set_angvel(r::Vector::new(0.0, 30.0, 0.0), false);
        advance(&mut map, 1);
        let motion = map.dynamics().unwrap().motion(ID).unwrap();
        assert!(
            (crate::math::length(motion.angular_velocity) - 7.0).abs() < 0.01,
            "{motion:?}"
        );
    }

    #[test]
    fn inventory_body_below_sleep_energy_sleeps_after_the_sustained_interval() {
        let mut map = world_with_three_part_pickup();
        let sim = map.dynamics_mut().unwrap();
        sim.contact_settings = Some(inventory_contact_settings());
        let mut motion = Motion::at([0.0, 3.0, 0.0], ROTATION);
        motion.angular_velocity = [0.0, 1.2, 0.0];
        assert!(sim.spawn_inventory_drop(ID, ASSET, motion, Some(0.5), None));
        let handle = sim.items[&ID];
        // Rapier's drift gate would keep this spinning body awake indefinitely;
        // its kinetic energy per unit mass stays below the Unity threshold.
        sim.world.bodies[handle].set_gravity_scale(0.0, false);
        advance(&mut map, 10);
        assert!(
            !map.dynamics().unwrap().motion(ID).unwrap().sleeping,
            "must stay awake below the sustained interval"
        );
        advance(&mut map, 30);
        let motion = map.dynamics().unwrap().motion(ID).unwrap();
        assert!(motion.sleeping, "{motion:?}");
        assert_eq!(motion.angular_velocity, [0.0; 3]);
    }

    #[test]
    fn inventory_explicit_wake_restarts_quiet_energy_interval() {
        for action in 0..6 {
            let mut map = world_with_three_part_pickup();
            let sim = map.dynamics_mut().unwrap();
            sim.contact_settings = Some(inventory_contact_settings());
            assert!(sim.spawn_inventory_drop(
                ID,
                ASSET,
                Motion::at([0.0, 3.0, 0.0], ROTATION),
                Some(0.5),
                None,
            ));
            let handle = sim.items[&ID];
            sim.world.bodies[handle].set_gravity_scale(0.0, false);
            // A quiet member of an active contact island can accrue the full
            // energy interval without the island actually electing to sleep.
            // Model that state independent of contact solver ordering.
            sim.sleep_energy_times
                .insert(handle, r::RigidBodyActivation::default_time_until_sleep());
            match action {
                0 => sim.wake_pickup(ID),
                1 => assert!(sim.teleport(ID, [0.25, 3.0, 0.0], ROTATION)),
                2 => assert!(sim.apply_impulse(ID, [0.001, 0.0, 0.0])),
                3 => assert!(sim.apply_velocity_change(ID, [0.001, 0.0, 0.0])),
                4 => assert!(sim.apply_velocity_change_at_point(
                    ID,
                    [0.001, 0.0, 0.0],
                    [0.0, 3.0, 0.0],
                )),
                5 => assert!(sim.return_pocket_pickup(ID, [0.25, 3.0, 0.0], ROTATION, [0.0; 2])),
                _ => unreachable!(),
            }
            assert!(
                !sim.sleep_energy_times.contains_key(&handle),
                "action {action} retained stale dwell"
            );
            advance(&mut map, 1);
            assert!(
                !map.dynamics().unwrap().motion(ID).unwrap().sleeping,
                "action {action} slept immediately after waking"
            );
        }
    }

    #[test]
    fn wall_contact_and_disabling_support() {
        let mut map = world();
        let mut body = Motion::at([0.0, 1.0, 0.0], ROTATION);
        body.velocity = [30.0, 0.0, 0.0];
        assert!(
            map.dynamics_mut()
                .unwrap()
                .spawn(ID, ASSET, body, None, true)
        );
        advance(&mut map, 240);
        let before = map.dynamics().unwrap().motion(ID).unwrap();
        assert!(before.position[0] < 1.9, "{before:?}");
        map.set_group_enabled(GROUP, false);
        advance(&mut map, 25);
        let after = map.dynamics().unwrap().motion(ID).unwrap();
        assert!(after.position[1] < -0.5, "{after:?}");
    }

    #[test]
    fn moving_chamber_carries_a_sleeping_pickup() {
        let mut map = world();
        assert!(map.dynamics_mut().unwrap().spawn(
            ID,
            ASSET,
            Motion::at([12.0, 0.8, 0.0], ROTATION),
            None,
            false,
        ));
        assert!(advance(&mut map, 240));
        {
            let sim = map.dynamics_mut().unwrap();
            sim.contact_settings = Some(inventory_contact_settings());
            // The carried bodies are inventory drops in the real server: register
            // the energy-sleep bookkeeping and put the rested body to sleep.
            sim.angular_limits
                .insert(sim.items[&ID], Default::default());
            sim.world.bodies[sim.items[&ID]].sleep();
            sim.set_chamber_waypoint(CHAMBER, [0.0, 1.0, 0.0], [4.0, 4.0, 4.0]);
        }
        for tick in 1..=50 {
            map.set_body_pose(CHAMBER, [12.0, tick as f32 * 0.025, 0.0], ROTATION);
            advance(&mut map, 1);
        }
        let after = map.dynamics().unwrap().motion(ID).unwrap();
        assert!((after.position[1] - 1.45).abs() < 0.1, "{after:?}");
        // The chamber stops: the carried pickup must stay supported by its floor.
        assert!(advance(&mut map, 120));
        let stopped = map.dynamics().unwrap().motion(ID).unwrap();
        assert!(
            (stopped.position[1] - after.position[1]).abs() < 0.05,
            "pickup fell after the chamber stopped: {after:?} -> {stopped:?}"
        );
    }

    #[test]
    fn chamber_samples_constant_velocity_between_game_frames() {
        let mut map = world();
        assert!(map.dynamics_mut().unwrap().spawn(
            ID,
            ASSET,
            Motion::at([0.0, 1.5, 0.0], ROTATION),
            None,
            false,
        ));
        let mut updates = Vec::new();
        let mut elapsed = 0.0;
        let mut ticks = 0;
        for frame_dt in [1.0 / 60.0, 1.0 / 75.0, 1.0 / 45.0]
            .into_iter()
            .cycle()
            .take(40)
        {
            elapsed += frame_dt;
            map.set_body_pose(CHAMBER, [12.0, elapsed as f32, 0.0], ROTATION);
            let sim = map.dynamics_mut().unwrap();
            sim.advance(frame_dt, &mut updates);
            ticks = (ticks..)
                .take_while(|&n| (n + 1) as f64 * STEP <= elapsed + 1e-8)
                .last()
                .map_or(ticks, |tick| tick + 1);
            let y = sim.world.bodies[sim.chambers[&CHAMBER].body]
                .translation()
                .y;
            assert!(
                (y - ticks as f32 * STEP as f32).abs() < 1e-5,
                "frame {elapsed}: {y}"
            );
        }
    }

    #[test]
    fn rescaling_a_body_preserves_collision_group_state() {
        let mut map = world();
        let group = CHAMBER;
        map.add_body(CHAMBER, vec![cuboid([0.0; 3], [2.0; 3], group, false)]);
        map.set_group_enabled(group, false);
        map.set_group_trigger(group, true);

        assert!(map.set_body_transform(CHAMBER, [0.0; 3], ROTATION, Some([2.0; 3])));
        let sim = map.dynamics().unwrap();
        let handles = &sim.groups[&group];
        assert_eq!(handles.len(), 1);
        assert!(!sim.world.colliders[handles[0]].is_enabled());
        assert!(sim.world.colliders[handles[0]].is_sensor());

        map.set_group_enabled(group, true);
        map.set_group_trigger(group, false);
        let sim = map.dynamics().unwrap();
        let collider = &sim.world.colliders[sim.groups[&group][0]];
        assert!(collider.is_enabled());
        assert!(!collider.is_sensor());
    }

    #[test]
    fn a_moving_body_panel_keeps_its_animated_offset_after_a_step() {
        let mut map = world();
        let mut leaf = crate::ColliderPlacement::from(cuboid([0.0; 3], [1.0; 3], CHAMBER, false));
        leaf.panel_motions
            .push(crate::PanelMotion::sliding([0.0, 0.0, 2.0], [0.0; 3]));
        map.add_body_with_metadata(CHAMBER, [leaf]);
        map.register_body_panels(CHAMBER);
        assert!(map.set_body_pose(CHAMBER, [12.0, 0.0, 0.0], ROTATION));
        map.set_group_progress(CHAMBER, 1.0);
        assert_eq!(
            map.dynamics().unwrap().group_panel_positions(CHAMBER),
            vec![[12.0, 0.0, 2.0]],
        );
        assert!(map.dynamics_mut().unwrap().spawn(
            ID,
            ASSET,
            Motion::at([0.0, 3.0, 0.0], ROTATION),
            None,
            false,
        ));
        assert!(map.set_body_pose(CHAMBER, [12.0, 1.0, 0.0], ROTATION));
        advance(&mut map, 1);

        assert_eq!(
            map.dynamics().unwrap().group_panel_positions(CHAMBER),
            vec![[12.0, 1.0, 2.0]],
        );
    }

    #[test]
    fn removing_an_unrelated_body_keeps_panel_indices_valid() {
        let mut map = world();
        let panel_body = CHAMBER + 1;
        let mut leaf =
            crate::ColliderPlacement::from(cuboid([0.0; 3], [1.0; 3], panel_body, false));
        leaf.panel_motions
            .push(crate::PanelMotion::sliding([0.0, 0.0, 2.0], [0.0; 3]));
        map.add_body_with_metadata(panel_body, [leaf]);
        map.register_body_panels(panel_body);
        assert!(map.set_body_pose(panel_body, [12.0, 1.0, 0.0], ROTATION));
        assert!(map.remove_body(CHAMBER));
        map.set_group_progress(panel_body, 1.0);

        let poses = map.group_panel_poses(panel_body);
        assert_eq!(poses.len(), 1);
        assert_eq!(poses[0].1, [12.0, 1.0, 2.0]);
        assert_eq!(
            map.dynamics().unwrap().group_panel_positions(panel_body),
            vec![poses[0].1]
        );
        assert!(map.remove_body(panel_body));
        assert!(!map.has_group_panels(panel_body));
    }

    #[test]
    fn pickup_collision_replay_matches_at_60_120_and_255_tps() {
        let replay = |tps| {
            let mut map = world();
            let sim = map.dynamics_mut().unwrap();
            let mut start = Motion::at([0.0, 2.0, 0.0], ROTATION);
            start.velocity = [3.0, 0.0, 0.0];
            assert!(sim.spawn(ID, ASSET, start, None, false));
            let mut updated = Vec::new();
            for _ in 0..tps {
                sim.advance(1.0 / f64::from(tps), &mut updated);
            }
            let motion = sim.motion(ID).unwrap();
            assert!(motion.position[0] < 2.0, "{motion:?}");
            assert!((motion.position[1] - 0.2).abs() < 0.02, "{motion:?}");
            (sim.step_counts().sequential, motion)
        };

        let baseline = replay(60);
        assert_eq!(baseline.0, 50);
        assert_eq!(replay(120), baseline);
        assert_eq!(replay(255), baseline);
    }

    #[test]
    fn maps_fixed_step_velocity_decay_for_both_damping_axes() {
        let mut map = world();
        let sim = map.dynamics_mut().unwrap();
        sim.contacts.bounce_threshold = Some(2.0);
        let spec = &mut sim.prototypes.get_mut(&(ASSET, None)).unwrap().body;
        spec.gravity = false;
        spec.linear_damping = 1.0;
        spec.angular_damping = 3.0;
        let mut start = Motion::at([0.0, 10.0, 0.0], ROTATION);
        start.velocity = [2.0, 0.0, 0.0];
        start.angular_velocity = [0.0, 3.0, 0.0];
        assert!(sim.spawn(ID, ASSET, start, None, false));
        sim.advance(STEP, &mut Vec::new());
        let motion = sim.motion(ID).unwrap();
        assert!((motion.velocity[0] - 2.0 * (1.0 - STEP as f32)).abs() < 1e-6);
        assert!((motion.angular_velocity[1] - 3.0 * (1.0 - 3.0 * STEP as f32)).abs() < 1e-6);
    }

    #[test]
    fn native_offset_velocity_change_is_independent_of_mass_and_inertia() {
        // Unity 6000.4.11f1 native-run04, low offset control:
        // delta v=.5 along X at .25 along Y yields delta omega=-.125 along Z
        // for both .7 kg and 2 kg. Radial run06 confirms the same force mode.
        for mass in [0.7, 2.0] {
            let mut map = world();
            let sim = map.dynamics_mut().unwrap();
            let spec = &mut sim.prototypes.get_mut(&(ASSET, None)).unwrap().body;
            spec.gravity = false;
            spec.linear_damping = 0.0;
            spec.angular_damping = 0.0;
            let start = Motion::at([0.0, 10.0, 0.0], ROTATION);
            assert!(sim.spawn_item(ID, ASSET, start, Some(mass), false, None));
            let handle = sim.items[&ID];
            let center = sim.world.bodies[handle].center_of_mass();
            let offset = center + r::Vector::new(0.0, 0.25, 0.0);
            assert!(sim.apply_velocity_change_at_point(ID, [0.5, 0.0, 0.0], offset.to_array()));
            sim.advance(STEP, &mut Vec::new());
            let motion = sim.motion(ID).unwrap();
            assert!(
                (motion.velocity[0] - 0.5).abs() < 1e-5,
                "mass={mass} {motion:?}"
            );
            assert!(
                (motion.angular_velocity[2] + 0.125).abs() < 1e-5,
                "mass={mass} {motion:?}"
            );
            // At the center there is no angular delta, and Newton-second impulse
            // remains mass-dependent. The velocity-change API does not redefine impulse.
            let center = sim.world.bodies[handle].center_of_mass().to_array();
            assert!(sim.apply_velocity_change_at_point(ID, [0.5, 0.0, 0.0], center));
            assert!(sim.apply_impulse(ID, [mass, 0.0, 0.0]));
            let motion = sim.motion(ID).unwrap();
            assert!((motion.velocity[0] - 2.0).abs() < 1e-5);
            assert!((motion.angular_velocity[2] + 0.125).abs() < 1e-5);
        }
    }

    #[test]
    fn offset_velocity_change_keeps_locked_rotation_and_zero_change_sleep() {
        let mut map = world();
        let sim = map.dynamics_mut().unwrap();
        let spec = &mut sim.prototypes.get_mut(&(ASSET, None)).unwrap().body;
        spec.gravity = false;
        spec.constraints = 1 << 6; // Unity freeze rotation Z.
        let mut start = Motion::at([0.0, 10.0, 0.0], ROTATION);
        start.sleeping = true;
        assert!(sim.spawn_item(ID, ASSET, start, Some(0.7), false, None));
        let handle = sim.items[&ID];
        let offset = sim.world.bodies[handle].center_of_mass() + r::Vector::new(0.0, 0.25, 0.0);
        assert!(sim.apply_velocity_change_at_point(ID, [0.0; 3], offset.to_array()));
        assert!(sim.motion(ID).unwrap().sleeping);
        assert!(sim.apply_velocity_change_at_point(ID, [0.5, 0.0, 0.0], offset.to_array()));
        let motion = sim.motion(ID).unwrap();
        assert!(!motion.sleeping);
        assert!((motion.velocity[0] - 0.5).abs() < 1e-5);
        assert_eq!(motion.angular_velocity, [0.0; 3]);
    }

    #[test]
    fn preserves_mass_and_throw_center_across_recreation_and_impulses() {
        let mut map = world();
        let sim = map.dynamics_mut().unwrap();
        let proto = sim.prototypes.get_mut(&(ASSET, None)).unwrap();
        proto.body.center_of_mass = Some([0.0, 0.15, 0.0]);
        proto.body.inertia = Some(Inertia {
            principal: [0.4, 0.5, 0.6],
            rotation: ROTATION,
        });
        let start = Motion::at([0.0, 1.0, 0.0], ROTATION);
        assert!(sim.spawn(ID, ASSET, start, Some(2.0), false));
        let body = &sim.world.bodies[sim.items[&ID]];
        assert_eq!(body.mass_properties().local_mprops.local_com.y, 0.15);
        assert!((body.mass_properties().local_mprops.principal_inertia().y - 0.5).abs() < 1e-6);
        assert!(sim.apply_impulse(ID, [4.0, 0.0, 0.0]));
        assert!((sim.motion(ID).unwrap().velocity[0] - 2.0).abs() < 1e-5);
        assert!(sim.remove(ID));
        assert!(sim.spawn_thrown_projectile(ID, ASSET, start, 8.0));
        assert_eq!(
            sim.world.bodies[sim.items[&ID]].center_of_mass().to_array(),
            start.position
        );
        for _ in 0..2 {
            let body = sim.dynamic_body_mut(ID).unwrap();
            body.sleep();
            assert!(sim.apply_impulse(ID, [4.0, 0.0, 0.0]));
            let motion = sim.motion(ID).unwrap();
            assert!(!motion.sleeping);
            assert!((motion.velocity[0] - 0.5).abs() < 1e-5);
        }
    }

    #[test]
    fn a_pickup_can_settle_and_wake_after_two_blast_style_impulses() {
        let mut map = world();
        assert!(map.dynamics_mut().unwrap().spawn(
            ID,
            ASSET,
            Motion::at([0.0, 1.5, 0.0], ROTATION),
            None,
            false,
        ));
        for _ in 0..2 {
            advance(&mut map, 200);
            let sim = map.dynamics_mut().unwrap();
            let rest = sim.motion(ID).unwrap();
            assert!(rest.sleeping);
            assert!(sim.apply_velocity_change_at_point(ID, [0.0, 2.0, 0.0], rest.position));
            let moving = sim.motion(ID).unwrap();
            assert!(!moving.sleeping && moving.velocity[1] > 1.9);
        }
    }

    #[test]
    fn gravity_contact_restitution_matches_post_gravity_threshold_and_speed() {
        // Measured on Unity 6000.4.11f1 with the exported PB2 physics settings:
        // a ball initially touching a static floor has three incoming speeds
        // straddling the 2 m/s bounce threshold after the gravity increment.
        for inventory in [false, true] {
            for (incoming, native_outgoing) in [(1.7, 0.0), (1.9, 1.25772), (2.05, 1.34772)] {
                let mut map = world();
                let sim = map.dynamics_mut().unwrap();
                sim.contacts.bounce_threshold = Some(2.0);
                let part = &mut sim.prototypes.get_mut(&(ASSET, None)).unwrap().parts[0];
                part.builder = part
                    .builder
                    .clone()
                    .restitution(0.6)
                    .restitution_combine_rule(r::CoefficientCombineRule::Max)
                    .active_hooks(r::ActiveHooks::MODIFY_SOLVER_CONTACTS);
                let motion = Motion {
                    velocity: [0.0, -incoming, 0.0],
                    ..Motion::at([0.0, 0.2, 0.0], ROTATION)
                };
                let spawned = if inventory {
                    sim.spawn_inventory_drop(ID, ASSET, motion, Some(1.0), None)
                } else {
                    sim.spawn_item(ID, ASSET, motion, Some(1.0), false, None)
                };
                assert!(spawned);
                sim.advance(STEP, &mut Vec::new());
                let actual = sim.motion(ID).unwrap().velocity[1];
                assert!(
                    (actual - native_outgoing).abs() < 0.002,
                    "inventory={inventory} incoming={incoming}: outgoing {actual} vs {native_outgoing}"
                );
            }
        }
    }

    #[test]
    fn gravity_restitution_keeps_unmeasured_material_and_step_paths_bounded() {
        // Fully elastic materials have special persistent-contact behavior.
        // Multi-pass CCD may split the gravity increment; neither is adapted.
        // A gravity-free contact has no increment to adapt.
        for (restitution, gravity_scale, max_ccd_substeps, incoming, expected) in [
            (1.0, 1.0, 1, 1.9, 0.0),
            (0.6, 1.0, 2, 1.9, 0.0),
            (0.6, 0.0, 1, 2.05, 1.23),
            // Do not turn a sub-unit material into a restitution >= 1.
            (0.95, 1.0, 1, 1.9, 1.805),
        ] {
            let mut map = world();
            let sim = map.dynamics_mut().unwrap();
            sim.contacts.bounce_threshold = Some(2.0);
            sim.world.integration_parameters.max_ccd_substeps = max_ccd_substeps;
            let part = &mut sim.prototypes.get_mut(&(ASSET, None)).unwrap().parts[0];
            part.builder = part
                .builder
                .clone()
                .restitution(restitution)
                .restitution_combine_rule(r::CoefficientCombineRule::Max)
                .active_hooks(r::ActiveHooks::MODIFY_SOLVER_CONTACTS);
            let motion = Motion {
                velocity: [0.0, -incoming, 0.0],
                ..Motion::at([0.0, 0.2, 0.0], ROTATION)
            };
            assert!(sim.spawn_item(ID, ASSET, motion, Some(1.0), false, None));
            sim.world.bodies[sim.items[&ID]].set_gravity_scale(gravity_scale, false);
            sim.advance(STEP, &mut Vec::new());
            let actual = sim.motion(ID).unwrap().velocity[1];
            assert!(
                (actual - expected).abs() < 0.002,
                "e={restitution} g={gravity_scale} substeps={max_ccd_substeps}: {actual} vs {expected}"
            );
        }
    }

    #[test]
    fn gravity_restitution_keeps_compound_bodies_on_the_legacy_contact_path() {
        // Two ball parts form two manifolds against one floor. The single-ball
        // rule must not partially compensate either contact, whether separate
        // colliders or the experimental merged compound collider are used.
        for merged in [false, true] {
            for restitution in [0.6, 0.9] {
                let mut candidate = world();
                let sim = candidate.dynamics_mut().unwrap();
                sim.contacts.bounce_threshold = Some(2.0);
                sim.set_compound_pickups(merged);
                let proto = sim.prototypes.get_mut(&(ASSET, None)).unwrap();
                let mut part = proto.parts[0].clone();
                part.builder = part
                    .builder
                    .clone()
                    .restitution(restitution)
                    .restitution_combine_rule(r::CoefficientCombineRule::Max)
                    .active_hooks(r::ActiveHooks::MODIFY_SOLVER_CONTACTS);
                let mut second = part.clone();
                part.builder.position = r::Pose::from_translation([-0.3, 0.0, 0.0].into());
                second.builder.position = r::Pose::from_translation([0.3, 0.0, 0.0].into());
                proto.parts = vec![part, second];
                let motion = Motion {
                    velocity: [0.0, -2.05, 0.0],
                    ..Motion::at([0.0, 0.2, 0.0], ROTATION)
                };
                assert!(sim.spawn_item(ID, ASSET, motion, Some(1.0), false, None));
                let attached = sim.world.bodies[sim.items[&ID]].colliders();
                assert_eq!(attached.len(), if merged { 1 } else { 2 });
                if merged {
                    assert!(
                        sim.world.colliders[attached[0]]
                            .shape()
                            .as_compound()
                            .is_some()
                    );
                }
                let mut legacy = candidate.clone();
                let mut updates = Vec::new();
                // The old hook is represented exactly by the same Contacts
                // instance without a supplied gravity increment. No changes to
                // the stepping or collision model in production are needed.
                for tick in 1..=90 {
                    let sim = candidate.dynamics_mut().unwrap();
                    sim.advance(STEP, &mut updates);
                    let reference = legacy.dynamics_mut().unwrap();
                    assert!(reference.contacts.restitution_gravity_step.is_none());
                    reference.world.step_with_events(&reference.contacts, &());
                    assert_eq!(
                        sim.motion(ID),
                        reference.motion(ID),
                        "merged={merged} e={restitution} tick={tick}"
                    );
                }
            }
        }
    }

    #[test]
    fn simple_ball_restitution_matches_native_corner_and_inclined_normals() {
        for inventory in [false, true] {
            for angle in [None, Some(30.0_f32), Some(45.0)] {
                let mut map = world();
                let sim = map.dynamics_mut().unwrap();
                sim.contacts.bounce_threshold = Some(2.0);
                let part = &mut sim.prototypes.get_mut(&(ASSET, None)).unwrap().parts[0];
                part.builder = part
                    .builder
                    .clone()
                    .restitution(0.6)
                    .restitution_combine_rule(r::CoefficientCombineRule::Max)
                    .friction(0.0)
                    .user_data(0)
                    .friction_combine_rule(r::CoefficientCombineRule::Min)
                    .active_hooks(r::ActiveHooks::MODIFY_SOLVER_CONTACTS);
                // Native incline fixture has zero dynamic AND static friction.
                // The contact hook reads static friction from collider user_data.
                for (_, collider) in sim.world.colliders.iter_mut() {
                    collider.set_friction(0.0);
                    collider.user_data = 0;
                }
                let (position, velocity, normal, expected_tangent) = if let Some(degrees) = angle {
                    // Rotate the fixture's single solid floor around the origin.
                    let radians = degrees.to_radians();
                    let rotation = r::Rotation::from_rotation_z(radians);
                    let normal = rotation * r::Vector::Y;
                    let floor = sim.groups[&GROUP][0];
                    sim.world.colliders[floor]
                        .set_position(r::Pose::from_parts(-normal * 0.5, rotation));
                    let gravity_step = sim.world.gravity * STEP as f32;
                    let tangent = gravity_step - normal * gravity_step.dot(normal);
                    (normal * 0.2, -normal * 2.05, normal, tangent)
                } else {
                    // Existing wall spans x=1.875..2.125. Ball touches floor and
                    // wall at x=1.675 with orthogonal normal approach speeds.
                    (
                        [1.675, 0.2, 0.0].into(),
                        [2.05, -2.05, 0.0].into(),
                        r::Vector::Y,
                        [-1.23, 0.0, 0.0].into(),
                    )
                };
                let motion = Motion {
                    velocity: velocity.to_array(),
                    ..Motion::at(position.to_array(), ROTATION)
                };
                let spawned = if inventory {
                    sim.spawn_inventory_drop(ID, ASSET, motion, Some(1.0), None)
                } else {
                    sim.spawn_item(ID, ASSET, motion, Some(1.0), false, None)
                };
                assert!(spawned);
                sim.advance(STEP, &mut Vec::new());
                let v = r::Vector::from_array(sim.motion(ID).unwrap().velocity);
                let native_normal = 0.6 * (2.05 - sim.world.gravity.dot(normal) * STEP as f32);
                assert!(
                    (v.dot(normal) - native_normal).abs() < 0.002,
                    "inventory={inventory} angle={angle:?}: {v:?}"
                );
                let tangent = v - normal * v.dot(normal);
                assert!(
                    (tangent - expected_tangent).length() < 0.002,
                    "inventory={inventory} angle={angle:?}: {tangent:?}"
                );
            }
        }
    }

    #[test]
    fn suppresses_small_bounces_and_preserves_large_rebounds() {
        let mut map = world();
        let sim = map.dynamics_mut().unwrap();
        sim.contacts.bounce_threshold = Some(2.0);
        let part = &mut sim.prototypes.get_mut(&(ASSET, None)).unwrap().parts[0];
        part.builder = part
            .builder
            .clone()
            .restitution(1.0)
            .restitution_combine_rule(r::CoefficientCombineRule::Max)
            .active_hooks(r::ActiveHooks::MODIFY_SOLVER_CONTACTS);
        let mut samples = Vec::new();
        for (id, start_y) in [(ID, 0.25), (ID + 1, 1.25)] {
            assert!(sim.spawn(
                id,
                ASSET,
                Motion::at([f32::from((id != ID) as u8), start_y, 0.0], ROTATION),
                None,
                false
            ));
        }
        let mut rebound = [0.0_f32; 2];
        for _ in 0..65 {
            sim.advance(STEP, &mut samples);
            for (i, speed) in rebound.iter_mut().enumerate() {
                *speed = speed.max(sim.motion(ID + i as u32).unwrap().velocity[1]);
            }
        }
        assert!(rebound[0] < 0.2 && rebound[1] > 2.0, "{rebound:?}");
    }

    fn slide_samples(static_friction: f32, improved_patch_friction: bool) -> Vec<[f32; 2]> {
        // Matches the controlled fixture in SLOracle.PhysicsProbe.
        let mut map = world();
        let old = map.dynamics.take().unwrap();
        let mut spec = old.prototypes[&(ASSET, None)].body;
        const FREEZE_ROTATION: u8 = 0b0111_0000; // UnityEngine.RigidbodyConstraints.FreezeRotation.
        spec.constraints = FREEZE_ROTATION;
        let material = Material {
            friction: 0.2,
            static_friction: Some(static_friction),
            ..Default::default()
        };
        let mut slider = ColliderPlacement::from(cuboid([0.0; 3], [0.4; 3], 0, false));
        slider.geometry.2 = PICKUP;
        slider.material = material;
        let mut floors = Vec::new();
        let mut starts = Vec::new();
        for (z, degrees) in [(12.0, 0.0_f32), (-12.0, 25.0)] {
            let rotation = r::Rotation::from_rotation_z(degrees.to_radians());
            let origin = r::Vector::new(0.0, 0.0, z);
            let normal = rotation * r::Vector::Y;
            let center = origin - normal * 0.5;
            let floor = cuboid([0.0; 3], [20.0, 1.0, 4.0], 0, false);
            let mut placement = ColliderPlacement::from(floor);
            placement.geometry.1 =
                Affine::from_pose(center.to_array(), rotation.to_array()).then(&floor.1);
            placement.material = material;
            floors.push(placement);
            starts.push(Motion::at(
                (origin + normal * 0.2).to_array(),
                rotation.to_array(),
            ));
        }
        let map = PhysicsWorld::from_placements(map.layers().clone(), vec![], floors);
        let data = DynamicsData {
            gravity: old.world.gravity.to_array(),
            fixed_step: STEP,
            pickups: HashMap::new(),
            variants: HashMap::new(),
            contact_settings: Some(crate::data::ContactSettings {
                bounce_threshold: 2.0,
                contact_offset: 0.01,
                max_depenetration_velocity: 10.0,
                max_angular_speed: 7.0,
                sleep_energy_threshold: 0.005,
                solver_iterations: 6,
                solver_velocity_iterations: 1,
                friction_type: Some(0),
                improved_patch_friction,
            }),
        };
        let mut sim = Dynamics::from_map(
            &map,
            &data,
            vec![((ASSET, None), spec, vec![slider])],
            vec![],
            None,
        )
        .unwrap();
        for (i, start) in starts.iter().enumerate() {
            assert!(sim.spawn(ID + i as u32, ASSET, *start, Some(1.0), false));
        }
        let mut updates = Vec::new();
        (0..=240)
            .map(|tick| {
                let positions = std::array::from_fn(|i| {
                    sim.motion(ID + i as u32).unwrap().position[0] - starts[i].position[0]
                });
                if tick == 20 {
                    assert!(sim.apply_velocity_change(ID, [2.0, 0.0, 0.0]));
                }
                sim.advance(STEP, &mut updates);
                positions
            })
            .collect()
    }

    #[test]
    fn static_grip_holds_on_slope_while_kinetic_friction_slows_sliding() {
        let grip = slide_samples(0.8, false);
        let kinetic_only = slide_samples(0.2, false);
        assert!(grip[65][1].abs() < 0.02, "{:?}", grip[65]);
        assert!(kinetic_only[65][1] < -0.3, "{:?}", kinetic_only[65]);
        assert!(grip[50][0] > 0.4 && (grip[200][0] - grip[210][0]).abs() < 0.01);
    }

    #[test]
    fn compares_sliding_and_grip_with_official_server() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/research/physics/sliding.json");
        if !path.exists() {
            return;
        }
        let reference: Vec<[f32; 2]> =
            serde_json::from_reader(std::fs::File::open(path).unwrap()).unwrap();
        let measured = slide_samples(0.8, false);
        let native = slide_samples(0.8, true);
        assert_eq!(reference.len(), measured.len());
        for tick in [20, 35, 50, 65, 150, 240] {
            let slope = reference[tick][1] - reference[0][1];
            assert!(
                (measured[tick][1] - slope).abs() < 0.05,
                "slope tick {tick}: {:?}, {:?}",
                measured[tick],
                reference[tick]
            );
            assert!(
                (measured[tick][0] - reference[tick][0]).abs() < 0.12,
                "slide tick {tick}: {:?}, {:?}",
                measured[tick],
                reference[tick]
            );
        }
        eprintln!(
            "horizontal travel at tick 240: PhysX {:.4} m, Rapier native {:.4} m, adapted {:.4} m",
            reference[240][0], native[240][0], measured[240][0],
        );
        assert!(
            (measured[240][0] - reference[240][0]).abs()
                < (native[240][0] - reference[240][0]).abs()
        );
    }

    #[test]
    fn pickup_collisions_transfer_momentum_and_rotation_settles() {
        let mut map = world();
        let old = map.dynamics.take().unwrap();
        assert!(map.set_layer_collision(PICKUP, PICKUP, true));
        let mut spec = old.prototypes[&(ASSET, None)].body;
        spec.gravity = false;
        let ball = (
            Shape::Sphere {
                center: [0.0; 3],
                radius: 0.2,
            },
            Affine::IDENTITY,
            PICKUP,
            false,
            0,
            0,
        );
        let data = DynamicsData {
            gravity: old.world.gravity.to_array(),
            fixed_step: STEP,
            pickups: HashMap::new(),
            variants: HashMap::new(),
            contact_settings: None,
        };
        attach(&mut map, data.clone(), spec, ball);
        let sim = map.dynamics_mut().unwrap();
        let mut first = Motion::at([-0.5, 1.5, 0.0], ROTATION);
        first.velocity = [2.0, 0.0, 0.0];
        assert!(sim.spawn(ID, ASSET, first, None, false));
        assert!(sim.spawn(
            ID + 1,
            ASSET,
            Motion::at([0.5, 1.5, 0.0], ROTATION),
            None,
            false
        ));
        advance(&mut map, 24);
        let sim = map.dynamics().unwrap();
        assert!(sim.motion(ID + 1).unwrap().velocity[0] > 0.5);
        assert!(sim.motion(ID).unwrap().velocity[0] < 1.5);

        spec.gravity = true;
        let mut part = cuboid([0.0; 3], [0.3, 0.25, 0.15], 0, false);
        part.2 = PICKUP;
        attach(&mut map, data, spec, part);
        let mut start = Motion::at([0.0, 0.6, 0.0], ROTATION);
        start.angular_velocity = [0.0, 0.0, 4.0];
        assert!(
            map.dynamics_mut()
                .unwrap()
                .spawn(ID, ASSET, start, None, false)
        );
        advance(&mut map, 10);
        assert_ne!(
            map.dynamics().unwrap().motion(ID).unwrap().rotation,
            ROTATION
        );
        assert!(advance(&mut map, 400));
        let rest = map.dynamics().unwrap().motion(ID).unwrap();
        assert!(
            rest.sleeping && rest.angular_velocity == [0.0; 3],
            "{rest:?}"
        );
    }

    #[test]
    fn fixed_step_accumulates_idle_time_and_bounds_catchup() {
        let mut map = world();
        let sim = map.dynamics_mut().unwrap();
        let initial = Motion::at([0.0, 1.5, 0.0], ROTATION);
        assert!(sim.spawn(ID, ASSET, initial, None, false));
        let mut updated = Vec::new();
        sim.advance(STEP * 0.5, &mut updated);
        assert!(updated.is_empty());
        assert_eq!(sim.motion(ID), Some(initial));
        sim.advance(STEP * 0.5, &mut updated);
        assert_eq!(updated.len(), 1);
        sim.advance(5.0, &mut updated);
        let motion = sim.motion(ID).unwrap();
        let expected = -9.81 * (MAX_STEPS_PER_UPDATE + 1) as f32 * STEP as f32;
        assert!((motion.velocity[1] - expected).abs() < 1e-5, "{motion:?}");
    }

    #[test]
    fn reflected_mesh_uses_the_same_front_face_as_bvh_queries() {
        let layers = Layers {
            names: vec!["Default".into(), "Item".into()],
            collision_matrix: vec![MASK, 1 << DEFAULT],
        };
        let ground = TriangleMesh::new(
            vec![
                [-2.0, 0.0, -2.0],
                [-2.0, 0.0, 2.0],
                [2.0, 0.0, -2.0],
                [2.0, 0.0, 2.0],
            ],
            vec![[0, 1, 2], [1, 3, 2]],
        );
        let transform = Affine([
            [-1.5, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 0.75, 0.0],
        ]);
        let mut map = PhysicsWorld::new(
            layers,
            vec![ground],
            vec![(Shape::Mesh(0), transform, DEFAULT, false, 0, 0)],
        );
        assert!(
            map.raycast([0.0, 1.0, 0.0], [0.0, -1.0, 0.0], 2.0, 1 << DEFAULT)
                .is_some()
        );
        assert!(
            map.raycast([0.0, -1.0, 0.0], [0.0, 1.0, 0.0], 2.0, 1 << DEFAULT)
                .is_none()
        );
        let data = DynamicsData {
            gravity: [0.0, -9.81, 0.0],
            fixed_step: STEP,
            pickups: HashMap::new(),
            variants: HashMap::new(),
            contact_settings: None,
        };
        let spec = RigidBodyData {
            mass: 2.0,
            rotation: ROTATION,
            linear_damping: 0.0,
            angular_damping: 0.05,
            gravity: true,
            kinematic: false,
            constraints: 0,
            center_of_mass: None,
            inertia: None,
        };
        let ball = (
            Shape::Sphere {
                center: [0.0; 3],
                radius: 0.2,
            },
            Affine::IDENTITY,
            PICKUP,
            false,
            0,
            0,
        );
        attach(&mut map, data, spec, ball);
        let mut from_below = Motion::at([0.0, -0.7, 0.0], ROTATION);
        from_below.velocity = [0.0, 6.0, 0.0];
        assert!(
            map.dynamics_mut()
                .unwrap()
                .spawn(ID, ASSET, from_below, None, false)
        );
        advance(&mut map, 15);
        let above = map.dynamics().unwrap().motion(ID).unwrap();
        assert!(above.position[1] > 0.25, "{above:?}");
        advance(&mut map, 240);
        let supported = map.dynamics().unwrap().motion(ID).unwrap();
        assert!((supported.position[1] - 0.2).abs() < 0.02, "{supported:?}");
    }

    #[test]
    fn compares_drop_rest_and_wake_with_the_official_server() {
        #[derive(Deserialize)]
        struct Probe {
            fixed_step: f64,
            samples: Vec<Sample>,
        }
        #[derive(Deserialize)]
        struct Sample {
            height: f32,
            sleeping: bool,
        }
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/research/physics/physics.json");
        if !path.exists() {
            return;
        }
        let oracle: Probe = serde_json::from_reader(std::fs::File::open(path).unwrap()).unwrap();
        assert!(
            (oracle.fixed_step - STEP).abs() < 1e-6,
            "record with idle mode disabled"
        );
        assert_eq!(oracle.samples.len(), 241);
        let mut map = world();
        let sim = map.dynamics_mut().unwrap();
        assert!(sim.spawn(
            ID,
            ASSET,
            Motion::at([0.0, 1.5, 0.0], ROTATION),
            None,
            false
        ));
        let mut updated = Vec::new();
        let mut maximum_sampled_error = 0.0_f32;
        for (tick, sample) in oracle.samples.iter().enumerate() {
            let motion = sim.motion(ID).unwrap();
            if matches!(tick, 8 | 16 | 80 | 200 | 210 | 220 | 240) {
                let error = (motion.position[1] - sample.height).abs();
                maximum_sampled_error = maximum_sampled_error.max(error);
                assert!(
                    error < 0.055,
                    "tick {tick}: Rapier {}, PhysX {}",
                    motion.position[1],
                    sample.height
                );
            }
            if matches!(tick, 200 | 210) {
                assert_eq!(motion.sleeping, sample.sleeping, "tick {tick}");
            }
            if tick == 200 {
                assert!(sim.apply_impulse(ID, [0.0, 4.0, 0.0]));
            }
            sim.advance(STEP, &mut updated);
        }
        eprintln!("PhysX comparison: maximum selected height error {maximum_sampled_error:.6} m");
    }
}
