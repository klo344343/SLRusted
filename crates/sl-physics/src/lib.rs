//! The facility's collision world and the `UnityEngine.Physics` queries the server makes:
//! `Raycast`, `RaycastAll`, `Linecast`, `SphereCast`, `SphereCastAll`, `CheckSphere` and
//! `OverlapSphere`, filtered by layer masks.
//!
//! Mesh colliders (and the terrain) are triangle meshes shared between their instances; boxes,
//! spheres and capsules are tested analytically. Every instance carries its layer and an
//! optional group; groups (door panels, breakable windows) can be switched off. Bodies
//! (elevator chambers) are sets of colliders that move together; they stay out of the hierarchy
//! and are tested one by one. Every collider can name its owner (the room it belongs to). As in
//! Unity with `queriesHitBackfaces` off, rays and casts only hit the front of surfaces, so a
//! query starting inside a collider does not see it; `sphere_cast` ignores what the sphere
//! overlaps at its start, while `sphere_cast_all` reports initial overlaps at distance 0 as
//! `Physics.SphereCastAll` does.

pub mod bvh;
pub mod data;
pub mod dynamics;
pub mod math;
mod physx_sphere_reference;
mod prediction_sweep;
pub mod query_batch;

use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};

use bvh::Bvh;
use dynamics::{Dynamics, Material};
use math::{
    Aabb, Affine, Vec3, add, closest_on_triangle, cross, dot, length, normalized, q_from_affine,
    q_normalized, q_slerp_identity, ray_triangle, scale, sub,
};

type MeshSweep = fn(&TriangleMesh, &Instance, Vec3, f32, Vec3, f32) -> Option<(f32, Vec3, Vec3)>;

#[derive(Clone, Copy)]
enum SphereMeshMode {
    Standard,
    Prediction,
    Reference,
    Hybrid,
}

/// A triangle mesh in its own space.
#[derive(Clone, Debug)]
pub struct TriangleMesh {
    pub vertices: Vec<Vec3>,
    pub triangles: Vec<[u32; 3]>,
    bvh: Bvh,
    bounds: Aabb,
}

impl TriangleMesh {
    pub fn new(vertices: Vec<Vec3>, triangles: Vec<[u32; 3]>) -> Self {
        let mut triangles: Vec<[u32; 3]> = triangles
            .into_iter()
            .filter(|t| t.iter().all(|&i| (i as usize) < vertices.len()))
            .collect();
        let boxes: Vec<Aabb> = triangles
            .iter()
            .map(|t| {
                let mut b = Aabb::EMPTY;
                for &i in t {
                    b.grow(vertices[i as usize]);
                }
                b
            })
            .collect();
        let mut bounds = Aabb::EMPTY;
        for b in &boxes {
            bounds = bounds.union(b);
        }
        // Triangles are stored in leaf order, so the hierarchy needs no index list.
        let (bvh, order) = Bvh::build_ordered(&boxes);
        triangles = order.iter().map(|&i| triangles[i as usize]).collect();
        Self {
            bvh,
            vertices,
            triangles,
            bounds,
        }
    }

    fn corners(&self, t: u32) -> [Vec3; 3] {
        self.triangles[t as usize].map(|i| self.vertices[i as usize])
    }
}

/// The geometry of a placed collider.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    /// A shared mesh (index into the world's meshes), placed by the instance's transform.
    Mesh(u32),
    /// The unit cube [-0.5, 0.5]³ under the instance's transform.
    Box,
    Sphere {
        center: Vec3,
        radius: f32,
    },
    Capsule {
        a: Vec3,
        b: Vec3,
        radius: f32,
    },
}

/// How many samples the swept bounds of an animated panel take. A rotating leaf traces an arc,
/// so its closed and open boxes alone would leave the hierarchy blind between them.
const PANEL_BOUNDS_SAMPLES: usize = 8;

/// The motion of one animated Unity transform. Vectors are in world space; `progress` runs from 0
/// (closed) to 1 (open). A collider composes every motion of its ancestors, outermost first.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelMotion {
    /// Translation at full open.
    pub delta: Vec3,
    /// The authored pose's offset from the closed pose: doors that spawn open (SCP-914) carry
    /// `-delta` so that progress 0 places their colliders closed.
    pub base: Vec3,
    /// Rotation at full open, about `pivot`; the identity when the transform only moves.
    pub rotation: [f32; 4],
    /// The point the rotation turns about - the panel's origin at the closed pose.
    pub pivot: Vec3,
}

impl PanelMotion {
    /// A panel that only slides (every door panel today).
    pub fn sliding(delta: Vec3, base: Vec3) -> Self {
        Self {
            delta,
            base,
            rotation: [0.0, 0.0, 0.0, 1.0],
            pivot: [0.0; 3],
        }
    }

    /// Whether the motion leaves the collider where it is.
    pub fn is_static(&self) -> bool {
        self.delta == [0.0; 3] && (self.rotation[3].abs() - 1.0).abs() < 1e-6
    }
}

/// The affine an animated panel applies to a collider's closed pose at `progress`, with the
/// collider's own `m_Center` shift applied innermost.
fn panel_motion_affine(motions: &[PanelMotion], center_world: Vec3, progress: f32) -> Affine {
    let mut out = Affine::IDENTITY;
    for motion in motions {
        let step = Affine::translation(add(motion.base, scale(motion.delta, progress)));
        let step = if (motion.rotation[3].abs() - 1.0).abs() < 1e-6 {
            step
        } else {
            let rotation = Affine::from_pose([0.0; 3], q_slerp_identity(motion.rotation, progress));
            let about = Affine::translation(motion.pivot)
                .then(&rotation)
                .then(&Affine::translation(scale(motion.pivot, -1.0)));
            step.then(&about)
        };
        out = out.then(&step);
    }
    out.then(&Affine::translation(scale(center_world, progress)))
}

/// The transform an animated panel applies at `progress` (translation, rotation about its pivot
/// and the collider's own centre shift). Public for the callers that verify against the live
/// flap: a locker's interactable collider rides the same motion.
pub fn panel_pose(motions: &[PanelMotion], center_world: Vec3, progress: f32) -> Affine {
    panel_motion_affine(motions, center_world, progress)
}

/// A placed collider.
#[derive(Clone, Debug)]
pub struct Instance {
    pub shape: Shape,
    pub transform: Affine,
    inverse: Affine,
    /// Whether the transform mirrors (its determinant is negative).
    mirrored: bool,
    pub layer: u8,
    pub trigger: bool,
    /// Stable within the world, including when a moving body is re-posed.
    pub pit_killer: Option<usize>,
    /// 0 for none; groups can be disabled (door panels by door net id).
    pub group: u32,
    /// What the collider belongs to, 0 for nothing (see `Placement`).
    pub owner: u32,
    pub bounds: Aabb,
    material: Material,
    convex: bool,
    /// The animated transforms this collider rides, outermost first (empty = static). `bounds`
    /// covers the whole sweep, so `PhysicsWorld::set_group_progress` re-poses the collider from
    /// `panel_closed` without touching the hierarchy.
    pub(crate) panel_motions: Vec<PanelMotion>,
    /// The pose the motions are applied to (the closed pose).
    pub(crate) panel_closed: Affine,
    /// `BoxCollider.m_Center` animation, in the collider's own space.
    pub(crate) panel_center: Vec3,
    /// Hierarchy path of the collider's GameObject in its prefab (diagnostics).
    pub path: String,
}

/// A collider to place: shape, transform (identity for spheres and capsules, which are in world
/// space), layer, trigger flag, group and owner (a number the caller gives meaning to, 0 for
/// none).
pub type Placement = (Shape, Affine, u8, bool, u32, u32);

#[derive(Clone, Debug)]
pub struct ColliderPlacement {
    pub(crate) geometry: Placement,
    pub(crate) pit_killer: Option<usize>,
    pub(crate) material: Material,
    pub(crate) convex: bool,
    pub(crate) attachments: Vec<u32>,
    /// The animated transforms this collider rides (empty = static), outermost first.
    pub(crate) panel_motions: Vec<PanelMotion>,
    /// `BoxCollider.m_Center` animation, in the collider's own space.
    pub(crate) panel_center: Vec3,
    /// Hierarchy path of the collider's GameObject in its prefab (diagnostics).
    pub(crate) path: String,
}

impl From<Placement> for ColliderPlacement {
    fn from(geometry: Placement) -> Self {
        Self {
            geometry,
            pit_killer: None,
            material: Material::default(),
            convex: false,
            attachments: Vec::new(),
            panel_motions: Vec::new(),
            panel_center: [0.0; 3],
            path: String::new(),
        }
    }
}

/// Colliders that move together, in the body's space.
#[derive(Clone, Debug)]
struct Body {
    id: u32,
    local: Vec<ColliderPlacement>,
    pose: (Vec3, [f32; 4]),
    /// The body's own scale (`Transform.localScale`; 1 for elevator chambers). Applied to the
    /// colliders' local geometry, so a scaled admin toy blocks at its networked size.
    scale: Vec3,
    /// Their first index in `PhysicsWorld::dynamic`.
    first: usize,
}

/// What a query hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub distance: f32,
    pub point: Vec3,
    /// Unit normal of the surface (facing the query).
    pub normal: Vec3,
    pub layer: u8,
    pub group: u32,
    pub owner: u32,
    /// Index of the instance that was hit (see `PhysicsWorld::instance`).
    pub instance: usize,
}

/// A collider overlapping a query volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Overlap {
    pub layer: u8,
    pub group: u32,
    pub owner: u32,
    /// Index of the instance (see `PhysicsWorld::instance`).
    pub instance: usize,
}

/// What a query looks at: a layer mask, and whether triggers count (`QueryTriggerInteraction`;
/// a plain mask hits them, as Unity's queries do by default).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Filter {
    pub layers: u32,
    pub triggers: bool,
}

impl Filter {
    /// `QueryTriggerInteraction.Ignore`, also what a `CharacterController` collides with.
    pub fn solid(layers: u32) -> Self {
        Self {
            layers,
            triggers: false,
        }
    }
}

impl From<u32> for Filter {
    fn from(layers: u32) -> Self {
        Self {
            layers,
            triggers: true,
        }
    }
}

/// `Physics.GetIgnoreLayerCollision` data and layer names.
#[derive(Clone, Debug)]
pub struct Layers {
    pub names: Vec<String>,
    /// Per layer, the mask of layers it collides with.
    pub collision_matrix: Vec<u32>,
}

impl Layers {
    /// `LayerMask.GetMask`: unknown names and indices outside the 32 Unity layers are left out.
    pub fn mask(&self, names: &[&str]) -> u32 {
        names
            .iter()
            .filter_map(|n| self.names.iter().position(|l| l == n))
            .fold(0, |m, i| {
                let Some(bit) = u32::try_from(i).ok().and_then(|i| 1u32.checked_shl(i)) else {
                    return m;
                };
                m | bit
            })
    }

    pub fn index(&self, name: &str) -> Option<u8> {
        self.names
            .iter()
            .position(|l| l == name)
            .and_then(|i| u8::try_from(i).ok())
    }

    /// The layers that collide with `layer`.
    pub fn colliding_with(&self, layer: u8) -> u32 {
        self.collision_matrix
            .get(layer as usize)
            .copied()
            .unwrap_or(u32::MAX)
    }
}

/// Read-only view of a world's layer configuration. It dereferences to [`Layers`] for the existing
/// `mask`/`index`/`colliding_with` call sites but deliberately has no `DerefMut`: layer collisions
/// change query results, so they can only be edited through `PhysicsWorld::set_layer_collision`.
#[derive(Clone, Debug)]
pub struct LayersView(Layers);

impl LayersView {
    /// Consumes the view, for rebuilding a world inside this crate.
    pub fn into_inner(self) -> Layers {
        self.0
    }
}

impl Deref for LayersView {
    type Target = Layers;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<Layers> for LayersView {
    fn from(layers: Layers) -> Self {
        Self(layers)
    }
}

/// The closest point of segment `a b` to `p`.
pub(crate) fn closest_on_segment(p: Vec3, a: Vec3, b: Vec3) -> Vec3 {
    let ab = sub(b, a);
    let len2 = dot(ab, ab);
    if len2 <= 0.0 {
        return a;
    }
    let t = (dot(sub(p, a), ab) / len2).clamp(0.0, 1.0);
    add(a, scale(ab, t))
}

/// Entry distance of a ray (unit `dir`) into a sphere from outside.
fn ray_sphere(origin: Vec3, dir: Vec3, center: Vec3, radius: f32) -> Option<f32> {
    let oc = sub(origin, center);
    let c = dot(oc, oc) - radius * radius;
    if c <= 0.0 {
        return None;
    }
    let b = dot(oc, dir);
    let disc = b * b - c;
    if disc < 0.0 || b > 0.0 {
        return None;
    }
    Some(-b - disc.sqrt())
}

/// Entry distance of a ray (unit `dir`) into a capsule from outside.
fn ray_capsule(origin: Vec3, dir: Vec3, a: Vec3, b: Vec3, radius: f32) -> Option<f32> {
    let r2 = radius * radius;
    let start = sub(origin, closest_on_segment(origin, a, b));
    if dot(start, start) <= r2 {
        return None;
    }
    let mut best: Option<f32> = None;
    let mut take = |t: f32| {
        if t >= 0.0 && best.is_none_or(|b| t < b) {
            best = Some(t);
        }
    };
    // The cylinder between the caps.
    let axis = sub(b, a);
    let len = length(axis);
    if len > 1e-6 {
        let n = scale(axis, 1.0 / len);
        let oa = sub(origin, a);
        let d_perp = sub(dir, scale(n, dot(dir, n)));
        let o_perp = sub(oa, scale(n, dot(oa, n)));
        let qa = dot(d_perp, d_perp);
        let qb = 2.0 * dot(o_perp, d_perp);
        let qc = dot(o_perp, o_perp) - r2;
        let disc = qb * qb - 4.0 * qa * qc;
        if qa > 1e-12 && disc >= 0.0 {
            let t = (-qb - disc.sqrt()) / (2.0 * qa);
            let along = dot(add(oa, scale(dir, t)), n);
            if (0.0..=len).contains(&along) {
                take(t);
            }
        }
    }
    for c in [a, b] {
        if let Some(t) = ray_sphere(origin, dir, c, radius) {
            take(t);
        }
    }
    best
}

/// The 12 outward triangles of the unit cube [-0.5, 0.5]³ (corners ordered by bit: x, y, z).
const BOX_TRIANGLES: [[usize; 3]; 12] = [
    [0, 2, 3],
    [0, 3, 1],
    [4, 5, 7],
    [4, 7, 6],
    [0, 1, 5],
    [0, 5, 4],
    [2, 6, 7],
    [2, 7, 3],
    [0, 4, 6],
    [0, 6, 2],
    [1, 3, 7],
    [1, 7, 5],
];

/// The AABB of one triangle. The mesh BVH culls leaves; this tighter per-triangle test keeps
/// thin and diagonal triangles out of the exact ray/sphere math inside a visited leaf.
fn triangle_bounds([a, b, c]: &[Vec3; 3]) -> Aabb {
    Aabb {
        min: std::array::from_fn(|i| a[i].min(b[i]).min(c[i])),
        max: std::array::from_fn(|i| a[i].max(b[i]).max(c[i])),
    }
}

/// Entry of a swept sphere (unit `dir`) into one triangle within `limit`: distance, contact point
/// and world normal.
#[allow(clippy::too_many_arguments)]
fn sphere_triangle(
    origin: Vec3,
    radius: f32,
    dir: Vec3,
    limit: f32,
    a: Vec3,
    b: Vec3,
    c: Vec3,
    mirrored: bool,
    initial_overlap: bool,
) -> Option<(f32, Vec3, Vec3)> {
    let (b, c) = if mirrored { (c, b) } else { (b, c) };
    let n = normalized(cross(sub(b, a), sub(c, a)));
    if n == [0.0; 3] {
        return None;
    }
    let r2 = radius * radius;
    let p0 = closest_on_triangle(origin, a, b, c);
    let d0 = sub(origin, p0);
    if dot(d0, d0) <= r2 {
        if initial_overlap
            && (dot(sub(origin, a), n) >= 0.0
                || (dot(n, dir) < 0.0 && dot(sub(p0, origin), dir) > 0.0))
        {
            return Some((0.0, p0, scale(dir, -1.0)));
        }
        return None;
    }
    if dot(n, dir) >= 0.0 {
        return None;
    }
    // Interior hit on the shifted front face (always precedes any edge capsule).
    let shifted = sub(origin, scale(n, radius));
    if let Some((t, true)) = ray_triangle(shifted, dir, a, b, c) {
        return (t <= limit).then(|| (t, add(shifted, scale(dir, t)), n));
    }
    // Boundary hit on the three edge capsules (including the three corner spheres).
    let mut best: Option<(f32, Vec3, Vec3)> = None;
    for (u, v) in [(a, b), (b, c), (c, a)] {
        let cur = best.map_or(limit, |(bt, _, _)| bt);
        if let Some(t) = ray_capsule(origin, dir, u, v, radius)
            && t <= cur
        {
            let center = add(origin, scale(dir, t));
            let p = closest_on_segment(center, u, v);
            let normal = normalized(sub(center, p));
            best = Some((t, p, if normal == [0.0; 3] { n } else { normal }));
        } else if initial_overlap {
            let p = closest_on_segment(origin, u, v);
            let sd = sub(origin, p);
            if dot(sd, sd) <= r2
                && (dot(sub(origin, a), n) >= 0.0 || dot(sub(p, origin), dir) > 0.0)
            {
                return Some((0.0, p, scale(dir, -1.0)));
            }
        }
    }
    best
}

/// Process-wide identity source for independent collision worlds. A clone or a second facility is
/// never allowed to validate a batch prepared for another instance, even at the same revision.
static NEXT_WORLD_ID: AtomicU64 = AtomicU64::new(1);

fn next_world_id() -> u64 {
    let mut id = NEXT_WORLD_ID.fetch_add(1, Ordering::Relaxed);
    if id == 0 {
        // Zero is reserved as "no world": the only way to reach it is a full u64 wrap.
        id = NEXT_WORLD_ID.fetch_add(1, Ordering::Relaxed).max(1);
    }
    id
}

/// The collision world: static colliders in a hierarchy, and moving bodies.
#[derive(Debug)]
pub struct PhysicsWorld {
    /// Layer data is read through [`PhysicsWorld::layers`]; edits go through
    /// [`PhysicsWorld::set_layer_collision`] so they bump the revision.
    layers: LayersView,
    /// Identity of this world instance. A result carries it together with `revision`.
    world_id: u64,
    meshes: Vec<TriangleMesh>,
    instances: Vec<Instance>,
    tlas: Bvh,
    disabled: HashSet<u32>,
    /// Groups whose colliders are triggers right now (`DoorVariant.SetColliders` while closing).
    triggers: HashSet<u32>,
    /// Animated door panel groups: their colliders' closed poses and current progress.
    panels: HashMap<u32, PanelGroup>,
    bodies: Vec<Body>,
    /// One broad-phase box per body, parallel to `bodies`: the union of its current dynamic
    /// instances. Keeps queries from testing every body collider in every query.
    body_bounds: Vec<Aabb>,
    /// The colliders of every body where it is now; hit indices continue after `instances`.
    dynamic: Vec<Instance>,
    /// Shared meshes built from `ColliderFile.meshes` on demand (admin toy bodies).
    shared_data_meshes: HashMap<usize, u32>,
    dynamics: Option<Box<Dynamics>>,
    /// Incremented by every mutation that can change query results. A `query_batch::QueryView`
    /// records it so callers can prove that results belong to the frame they prepared.
    revision: u64,
}

impl Clone for PhysicsWorld {
    /// A clone is a distinct world: it gets a new identity, so an uncommitted batch from the source
    /// world cannot be applied to it even though the geometry is initially identical.
    fn clone(&self) -> Self {
        Self {
            layers: self.layers.clone(),
            world_id: next_world_id(),
            meshes: self.meshes.clone(),
            instances: self.instances.clone(),
            tlas: self.tlas.clone(),
            disabled: self.disabled.clone(),
            triggers: self.triggers.clone(),
            panels: self.panels.clone(),
            bodies: self.bodies.clone(),
            body_bounds: self.body_bounds.clone(),
            dynamic: self.dynamic.clone(),
            shared_data_meshes: self.shared_data_meshes.clone(),
            dynamics: self.dynamics.clone(),
            revision: self.revision,
        }
    }
}

/// One collider of an animated panel group: its index, closed-pose geometry and the motions it
/// rides (outermost first). Body colliders live in `PhysicsWorld::dynamic` instead of
/// A panel's static instance index, or its stable local index for a moving body.
#[derive(Clone, Debug)]
struct PanelEntry {
    index: usize,
    closed: Affine,
    shape: Shape,
    motions: Vec<PanelMotion>,
    center_world: Vec3,
}

/// The animated panels of one door group, sliding between the closed and open poses. A chamber's
/// inner leaves are attached to a moving body and use `body = Some(id)`.
#[derive(Clone, Debug)]
struct PanelGroup {
    entries: Vec<PanelEntry>,
    progress: f32,
    body: Option<u32>,
}

/// Extra half-width needed between two sampled poses of a rotating panel. Every motion in
/// `panel_motion_affine` is rigid, so a point entering motion `j` at distance `reach` from its
/// pivot moves at most `delta + angle * reach` per unit progress; `radius` tracks a bound on that
/// point's distance from the origin through the outer motions. Sliding panels need no margin: a
/// translated box's AABB is linear in progress, so the sampled union already covers the sweep.
fn panel_sweep_margin(
    motions: &[PanelMotion],
    bounds: &Aabb,
    center_world: Vec3,
    samples: usize,
) -> f32 {
    if motions
        .iter()
        .all(|m| (m.rotation[3].abs() - 1.0).abs() < 1e-6)
    {
        return 0.0;
    }
    let half = scale(sub(bounds.max, bounds.min), 0.5);
    // `then` composes matrices left-to-right, so the animated center translation is
    // applied first to a point. Walk the remaining transforms in reverse application order.
    let mut radius = length(bounds.center()) + length(half) + length(center_world);
    let mut speed = length(center_world);
    for m in motions.iter().rev() {
        let shift = length(m.base).max(length(add(m.base, m.delta)));
        let angle = if (m.rotation[3].abs() - 1.0).abs() < 1e-6 {
            0.0
        } else {
            2.0 * q_normalized(m.rotation)[3].abs().clamp(0.0, 1.0).acos()
        };
        let reach = radius + length(m.pivot);
        speed += length(m.delta) + angle * reach;
        radius += shift + 2.0 * length(m.pivot);
    }
    // The rotation is compounded with slerp at constant angular speed; `speed` bounds the path
    // of every collider point. `1e-4` covers f32 rounding in the sampled transforms.
    speed / samples as f32 + 1e-4
}

/// A placed collider with its bounds, or `None` when its transform cannot be inverted or its
/// mesh is missing. Animated door panels get bounds covering their whole closed-to-open sweep.
fn make_instance(meshes: &[TriangleMesh], placement: &ColliderPlacement) -> Option<Instance> {
    let (shape, transform, layer, trigger, group, owner) = placement.geometry;
    let unit = Aabb {
        min: [-0.5; 3],
        max: [0.5; 3],
    };
    let inverse = transform.inverse()?;
    let bounds = match shape {
        Shape::Mesh(m) => meshes.get(m as usize)?.bounds.transformed(&transform),
        Shape::Box => unit.transformed(&transform),
        Shape::Sphere { center, radius } => Aabb {
            min: center.map(|c| c - radius),
            max: center.map(|c| c + radius),
        },
        Shape::Capsule { a, b, radius } => Aabb {
            min: std::array::from_fn(|i| a[i].min(b[i]) - radius),
            max: std::array::from_fn(|i| a[i].max(b[i]) + radius),
        },
    };
    let bounds = if placement.panel_motions.is_empty() && placement.panel_center == [0.0; 3] {
        bounds
    } else {
        // Union the whole sweep of the panel motion: a rotating leaf traces an arc, so its closed
        // and open boxes alone would leave the hierarchy blind between them.
        let center_world = transform.vector(placement.panel_center);
        let margin = panel_sweep_margin(
            &placement.panel_motions,
            &bounds,
            center_world,
            PANEL_BOUNDS_SAMPLES,
        );
        let pad = [margin; 3];
        let mut swept = Aabb::EMPTY;
        for step in 0..=PANEL_BOUNDS_SAMPLES {
            let progress = step as f32 / PANEL_BOUNDS_SAMPLES as f32;
            let motion = panel_motion_affine(&placement.panel_motions, center_world, progress);
            swept = swept.union(&bounds.transformed(&motion).padded(pad));
        }
        swept
    };
    Some(Instance {
        shape,
        transform,
        inverse,
        mirrored: transform.determinant() < 0.0,
        layer,
        trigger,
        pit_killer: placement.pit_killer,
        group,
        owner,
        bounds,
        material: placement.material,
        convex: placement.convex,
        panel_motions: placement.panel_motions.clone(),
        panel_closed: transform,
        panel_center: placement.panel_center,
        path: placement.path.clone(),
    })
}

/// The body's world transform (`Transform.localPosition/localRotation`).
pub(crate) fn body_pose(body: &Body) -> Affine {
    Affine::from_pose(body.pose.0, body.pose.1)
}

/// A body-local placement under the body's `localScale`. Boxes and meshes scale their
/// transform; Unity scales a sphere/capsule collider's radius by the largest lossy-axis scale
/// and its center per axis.
pub(crate) fn scaled_placement(scale: Vec3, p: &ColliderPlacement) -> ColliderPlacement {
    if scale == [1.0; 3] {
        return p.clone();
    }
    let (shape, transform, layer, trigger, group, owner) = p.geometry;
    let max = scale[0].abs().max(scale[1].abs()).max(scale[2].abs());
    let mul = |v: Vec3| std::array::from_fn(|i| v[i] * scale[i]);
    let (shape, transform) = match shape {
        Shape::Sphere { center, radius } => (
            Shape::Sphere {
                center: mul(center),
                radius: radius * max,
            },
            transform,
        ),
        Shape::Capsule { a, b, radius } => (
            Shape::Capsule {
                a: mul(a),
                b: mul(b),
                radius: radius * max,
            },
            transform,
        ),
        other => (other, Affine::scaling(scale).then(&transform)),
    };
    ColliderPlacement {
        geometry: (shape, transform, layer, trigger, group, owner),
        ..p.clone()
    }
}

/// A placement moved by `pose` (spheres and capsules carry their coordinates in the shape).
fn posed(pose: &Affine, p: &ColliderPlacement) -> ColliderPlacement {
    let (shape, transform, layer, trigger, group, owner) = p.geometry;
    let (shape, transform) = match shape {
        Shape::Sphere { center, radius } => (
            Shape::Sphere {
                center: pose.point(center),
                radius,
            },
            transform,
        ),
        Shape::Capsule { a, b, radius } => (
            Shape::Capsule {
                a: pose.point(a),
                b: pose.point(b),
                radius,
            },
            transform,
        ),
        other => (other, pose.then(&transform)),
    };
    ColliderPlacement {
        geometry: (shape, transform, layer, trigger, group, owner),
        panel_motions: p.panel_motions.clone(),
        panel_center: p.panel_center,
        ..p.clone()
    }
}

impl PhysicsWorld {
    pub fn new(layers: Layers, meshes: Vec<TriangleMesh>, placed: Vec<Placement>) -> Self {
        Self::from_placements(layers, meshes, placed.into_iter().map(Into::into))
    }

    fn from_placements(
        layers: Layers,
        meshes: Vec<TriangleMesh>,
        placed: impl IntoIterator<Item = ColliderPlacement>,
    ) -> Self {
        let mut instances: Vec<Instance> = placed
            .into_iter()
            .filter_map(|p| make_instance(&meshes, &p))
            .collect();
        let boxes: Vec<Aabb> = instances.iter().map(|i| i.bounds).collect();
        let (tlas, order) = Bvh::build_ordered(&boxes);
        instances = order
            .iter()
            .map(|&i| instances[i as usize].clone())
            .collect();
        Self {
            layers: LayersView::from(layers),
            world_id: next_world_id(),
            meshes,
            tlas,
            instances,
            disabled: HashSet::new(),
            triggers: HashSet::new(),
            panels: HashMap::new(),
            bodies: Vec::new(),
            body_bounds: Vec::new(),
            dynamic: Vec::new(),
            shared_data_meshes: HashMap::new(),
            dynamics: None,
            revision: 0,
        }
    }

    /// Monotonic counter of geometry-changing operations (see `query_batch::QueryView`).
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Identity of this world instance, independent of its geometry version.
    pub fn world_id(&self) -> u64 {
        self.world_id
    }

    /// The complete identity a batch result must carry: world instance plus geometry version.
    pub fn batch_stamp(&self) -> query_batch::BatchStamp {
        query_batch::BatchStamp::new(self.world_id, self.revision)
    }

    /// Read-only layer configuration. Use `set_layer_collision` to edit it.
    pub fn layers(&self) -> &Layers {
        &self.layers
    }

    /// Symmetric `Physics.IgnoreLayerCollision` edit. Returns false for an unknown layer and does
    /// not bump the revision when the matrix already has the requested state.
    pub fn set_layer_collision(&mut self, a: u8, b: u8, collide: bool) -> bool {
        let (Some(bit_b), Some(bit_a)) = (
            1u32.checked_shl(u32::from(b)),
            1u32.checked_shl(u32::from(a)),
        ) else {
            return false;
        };
        let (a, b) = (usize::from(a), usize::from(b));
        let matrix = &mut self.layers.0.collision_matrix;
        if a >= matrix.len() || b >= matrix.len() {
            return false;
        }
        let (before_a, before_b) = (matrix[a], matrix[b]);
        let (after_a, after_b) = if collide {
            (before_a | bit_b, before_b | bit_a)
        } else {
            (before_a & !bit_b, before_b & !bit_a)
        };
        if (before_a, before_b) == (after_a, after_b) {
            return false;
        }
        matrix[a] = after_a;
        matrix[b] = after_b;
        Self::bump_revision(&mut self.world_id, &mut self.revision);
        true
    }

    /// Increments the revision. On overflow the world gets a fresh identity, so a batch prepared
    /// against `u64::MAX` can never validate against revision zero of the same object.
    fn bump_revision(world_id: &mut u64, revision: &mut u64) {
        if *revision == u64::MAX {
            *world_id = next_world_id();
            *revision = 0;
        } else {
            *revision += 1;
        }
    }

    /// The static colliders.
    pub fn instances(&self) -> &[Instance] {
        &self.instances
    }

    /// Number of body-local colliders appended after the static instances.
    pub fn dynamic_count(&self) -> usize {
        self.dynamic.len()
    }

    /// A collider by the index a hit names (static ones, then the bodies').
    pub fn instance(&self, index: usize) -> Option<&Instance> {
        match index.checked_sub(self.instances.len()) {
            None => self.instances.get(index),
            Some(i) => self.dynamic.get(i),
        }
    }

    /// Effective restitution for a simplified sweep using a pickup's first authored collider.
    pub fn pickup_restitution_at(
        &self,
        asset_id: u32,
        collider: usize,
        incoming_normal_speed: f32,
    ) -> Option<f32> {
        self.dynamics()?.pickup_restitution(
            asset_id,
            self.instance(collider)?.material,
            incoming_normal_speed,
        )
    }

    /// Closest front-side point at the start of a sphere's physical step, not its sweep impact.
    pub fn sphere_contact_at(
        &self,
        index: usize,
        center: Vec3,
        reach: f32,
    ) -> Option<(Vec3, Vec3)> {
        let inst = self.instance(index)?;
        let query = Aabb {
            min: center.map(|c| c - reach),
            max: center.map(|c| c + reach),
        };
        let mut best = None;
        let mut closest = f32::INFINITY;
        self.instance_contacts(
            index,
            inst,
            center,
            reach,
            Filter::solid(u32::MAX),
            &query,
            &mut |_, _, point, face| {
                let delta = sub(center, point);
                let d2 = dot(delta, delta);
                if d2 < closest && dot(face, delta) >= 0.0 {
                    best = Some((point, if d2 > 0.0 { normalized(delta) } else { face }));
                    closest = d2;
                }
                true
            },
        );
        best
    }

    /// Contact normal for a sphere centre at `center` against one mesh
    /// instance, computed in mesh-local space and rotated to world space.
    /// PhysX generates mesh contacts in local space (PCM sphere-mesh and the
    /// mesh sweep both transform the sphere into shape space); a world-space
    /// cross product of transformed vertices loses the ~1e-6 normal components
    /// that the native solver produces (f32 cancellation at world magnitudes
    /// of tens of metres), which shows up as a missing lateral impulse.
    pub fn mesh_contact_normal(&self, index: usize, center: Vec3) -> Option<Vec3> {
        let inst = self.instance(index)?;
        let Shape::Mesh(m) = inst.shape else {
            return None;
        };
        let mesh = &self.meshes[m as usize];
        let local_center = inst.inverse.point(center);
        let mut best: Option<([Vec3; 3], Vec3, f32)> = None;
        for tri in &mesh.triangles {
            let verts = tri.map(|i| mesh.vertices[i as usize]);
            let p = closest_on_triangle(local_center, verts[0], verts[1], verts[2]);
            let d = sub(local_center, p);
            let d2 = dot(d, d);
            if best.is_none_or(|(_, _, bd)| d2 < bd) {
                best = Some((verts, p, d2));
            }
        }
        let (verts, p, _) = best?;
        let [a, b, c] = verts;
        // Barycentric coordinates of the closest point (f64: classification
        // only, the normal itself is computed in f32 below).
        let (a, b, c, p) = (
            a.map(f64::from),
            b.map(f64::from),
            c.map(f64::from),
            p.map(f64::from),
        );
        let sub64 = |x: [f64; 3], y: [f64; 3]| [x[0] - y[0], x[1] - y[1], x[2] - y[2]];
        let dot64 = |x: [f64; 3], y: [f64; 3]| x[0] * y[0] + x[1] * y[1] + x[2] * y[2];
        let v0 = sub64(b, a);
        let v1 = sub64(c, a);
        let v2 = sub64(p, a);
        let d00 = dot64(v0, v0);
        let d01 = dot64(v0, v1);
        let d11 = dot64(v1, v1);
        let d20 = dot64(v2, v0);
        let d21 = dot64(v2, v1);
        let denom = d00 * d11 - d01 * d01;
        let (bv, bw) = if denom != 0.0 {
            (
                (d11 * d20 - d01 * d21) / denom,
                (d00 * d21 - d01 * d20) / denom,
            )
        } else {
            (0.0, 0.0)
        };
        let bu = 1.0 - bv - bw;
        let local_normal = if bu > 1e-9 && bv > 1e-9 && bw > 1e-9 {
            // Face interior: the (local) face normal.
            let [a, b, c] = verts;
            normalized(cross(sub(b, a), sub(c, a)))
        } else {
            normalized(sub(local_center, p.map(|x| x as f32)))
        };
        if local_normal == [0.0; 3] {
            return None;
        }
        let world = inst.transform.vector(local_normal);
        let normalized_world = normalized(world);
        (normalized_world != [0.0; 3]).then_some(normalized_world)
    }

    /// Static and dynamic friction combined from the authored materials.
    pub fn pickup_friction_at(&self, asset_id: u32, index: usize) -> Option<(f32, f32)> {
        self.dynamics()?
            .pickup_friction(asset_id, self.instance(index)?.material)
    }

    /// A point inside a collider's current shape: the box's origin, the sphere's or capsule's
    /// centre, or the mesh's transformed bounds centre. For diagnostics and tests that probe a
    /// moving flap where it is now (a mesh's transform origin can sit outside its geometry).
    pub fn instance_interior_point(&self, index: usize) -> Option<Vec3> {
        let inst = self.instance(index)?;
        Some(match inst.shape {
            Shape::Mesh(mesh) => self
                .meshes
                .get(mesh as usize)?
                .bounds
                .transformed(&inst.transform)
                .center(),
            Shape::Box => inst.transform.point([0.0; 3]),
            Shape::Sphere { center, .. } => center,
            Shape::Capsule { a, b, .. } => [
                (a[0] + b[0]) * 0.5,
                (a[1] + b[1]) * 0.5,
                (a[2] + b[2]) * 0.5,
            ],
        })
    }

    /// Recomputes one body's broad-phase box from the dynamic instances it owns. Bounds are kept
    /// in step with every pose, scale and panel change; the static hierarchy is unaffected.
    fn update_body_bounds(&mut self, index: usize) {
        let first = self.bodies[index].first;
        let end = self
            .bodies
            .get(index + 1)
            .map_or(self.dynamic.len(), |next| next.first);
        let mut bounds = Aabb::EMPTY;
        for inst in &self.dynamic[first..end] {
            bounds = bounds.union(&inst.bounds);
        }
        self.body_bounds[index] = bounds;
    }

    /// Visits the colliders of the bodies whose broad-phase box passes `intersects`. `visit`
    /// returns false to stop early. This replaces a linear walk over every dynamic collider.
    fn walk_dynamic(
        &self,
        limit: f32,
        intersects: impl Fn(&Aabb, f32) -> bool,
        mut visit: impl FnMut(usize, &Instance) -> bool,
    ) {
        let base = self.instances.len();
        for (index, bounds) in self.body_bounds.iter().enumerate() {
            if !intersects(bounds, limit) {
                continue;
            }
            let body = &self.bodies[index];
            let end = self
                .bodies
                .get(index + 1)
                .map_or(self.dynamic.len(), |next| next.first);
            for k in body.first..end {
                if !visit(base + k, &self.dynamic[k]) {
                    return;
                }
            }
        }
    }

    /// Adds a body (replacing one with the same id): colliders in its own space, at the origin
    /// until `set_body_pose`. Mesh shapes index this world's meshes (`WorldBuilder::add_body`).
    pub fn add_body(&mut self, id: u32, local: Vec<Placement>) {
        self.add_body_with_metadata(id, local.into_iter().map(Into::into));
    }

    fn add_body_with_metadata(
        &mut self,
        id: u32,
        local: impl IntoIterator<Item = ColliderPlacement>,
    ) {
        self.remove_body(id);
        // Only colliders that can be placed keep a slot.
        let local = local
            .into_iter()
            .filter(|p| make_instance(&self.meshes, p).is_some())
            .collect();
        self.bodies.push(Body {
            id,
            local,
            pose: ([0.0; 3], [0.0, 0.0, 0.0, 1.0]),
            scale: [1.0; 3],
            first: 0,
        });
        self.rebuild_dynamic();
        if let Some(dynamics) = self.dynamics.as_deref_mut() {
            let body = &self.bodies[self.bodies.len() - 1];
            dynamics.insert_chamber(
                body,
                &self.layers,
                &self.meshes,
                &self.disabled,
                &self.triggers,
            );
        }
        Self::bump_revision(&mut self.world_id, &mut self.revision);
    }

    /// Adds a shared triangle mesh (Unity's built-in primitive meshes for admin toys), returning
    /// its index for `Shape::Mesh`.
    pub fn add_mesh(&mut self, mesh: TriangleMesh) -> u32 {
        self.meshes.push(mesh);
        Self::bump_revision(&mut self.world_id, &mut self.revision);
        self.meshes.len() as u32 - 1
    }

    /// The collider placements of a prefab key in the body's own space (for `add_body`), or
    /// `None` for an unknown key. Mesh shapes index this world's meshes.
    pub fn body_placements(
        &mut self,
        data: &data::ColliderFile,
        key: &str,
        group: u32,
        owner: u32,
    ) -> Option<Vec<Placement>> {
        let colliders = data.prefabs.get(key)?;
        let mut out = Vec::new();
        for c in colliders {
            let transform = Affine::from_rows(&c.matrix);
            let (shape, placed) = match &c.shape {
                data::ShapeData::Mesh { mesh, convex } => {
                    let index = self.shared_mesh(data, *mesh)?;
                    let mut placement = ColliderPlacement::from((
                        Shape::Mesh(index),
                        transform,
                        c.layer,
                        c.trigger,
                        group,
                        owner,
                    ));
                    placement.convex = *convex;
                    out.push(placement.geometry);
                    continue;
                }
                primitive => data::primitive_geometry(primitive, &transform)?,
            };
            out.push((shape, placed, c.layer, c.trigger, group, owner));
        }
        Some(out)
    }

    /// A shared mesh of `data.meshes`, built once per world.
    pub fn shared_mesh(&mut self, data: &data::ColliderFile, index: usize) -> Option<u32> {
        if let Some(&m) = self.shared_data_meshes.get(&index) {
            return Some(m);
        }
        let mesh = data::mesh_from_data(data.meshes.get(index)?).ok()?;
        let m = self.add_mesh(mesh);
        self.shared_data_meshes.insert(index, m);
        Some(m)
    }

    /// Removes a body and its colliders (a destroyed admin toy). The other bodies' colliders
    /// keep their poses; the static hierarchy is untouched. Returns false for an unknown id.
    pub fn remove_body(&mut self, id: u32) -> bool {
        let Some(index) = self.bodies.iter().position(|b| b.id == id) else {
            return false;
        };
        let body = self.bodies.remove(index);
        if self
            .panels
            .get(&id)
            .is_some_and(|group| group.body == Some(id))
        {
            self.panels.remove(&id);
        }
        if let Some(dynamics) = self.dynamics.as_deref_mut() {
            dynamics.remove_chamber(&body);
        }
        self.rebuild_dynamic();
        Self::bump_revision(&mut self.world_id, &mut self.revision);
        true
    }

    /// The dynamic collider list, rebuilt from the bodies' current poses and scales.
    fn rebuild_dynamic(&mut self) {
        self.dynamic.clear();
        for body in &mut self.bodies {
            body.first = self.dynamic.len();
            let pose = body_pose(body);
            for p in &body.local {
                let p = scaled_placement(body.scale, p);
                if let Some(i) = make_instance(&self.meshes, &posed(&pose, &p)) {
                    self.dynamic.push(i);
                }
            }
        }
        self.body_bounds.clear();
        for index in 0..self.bodies.len() {
            self.body_bounds.push(Aabb::EMPTY);
            self.update_body_bounds(index);
        }
    }

    /// Current pose of a body, for animators that own no physics state of their own.
    pub fn body_pose(&self, id: u32) -> Option<(Vec3, [f32; 4])> {
        self.bodies.iter().find(|b| b.id == id).map(|b| b.pose)
    }

    /// All registered bodies and their current poses, so an animator can find the ones it drives
    /// without knowing which room instances were spawned this round.
    pub fn bodies(&self) -> Vec<(u32, Vec3, [f32; 4])> {
        self.bodies
            .iter()
            .map(|b| (b.id, b.pose.0, b.pose.1))
            .collect()
    }

    /// Moves a body. Returns false for an unknown id.
    pub fn set_body_pose(&mut self, id: u32, position: Vec3, rotation: [f32; 4]) -> bool {
        self.set_body_transform(id, position, rotation, None)
    }

    /// Moves and (optionally) rescales a body: `Transform.localPosition/localRotation` and
    /// `localScale` of a networked object. Only the body's few colliders are re-posed.
    pub fn set_body_transform(
        &mut self,
        id: u32,
        position: Vec3,
        rotation: [f32; 4],
        scale: Option<Vec3>,
    ) -> bool {
        let Some(index) = self.bodies.iter().position(|b| b.id == id) else {
            return false;
        };
        let scale = scale.unwrap_or(self.bodies[index].scale);
        if self.bodies[index].pose == (position, rotation) && self.bodies[index].scale == scale {
            return true;
        }
        self.bodies[index].pose = (position, rotation);
        let rescaled = self.bodies[index].scale != scale;
        self.bodies[index].scale = scale;
        if let Some(dynamics) = self.dynamics.as_deref_mut() {
            dynamics.pose_chamber(id, position, rotation);
            if rescaled
                // Rapier colliders cannot rescale in place: reinsert the body's shapes.
                && let Some(body) = self.bodies.get(index)
            {
                dynamics.insert_chamber(
                    body,
                    &self.layers,
                    &self.meshes,
                    &self.disabled,
                    &self.triggers,
                );
            }
        }
        let pose = body_pose(&self.bodies[index]);
        let first = self.bodies[index].first;
        for (k, p) in self.bodies[index].local.iter().enumerate() {
            let p = scaled_placement(self.bodies[index].scale, p);
            if let (Some(i), Some(slot)) = (
                make_instance(&self.meshes, &posed(&pose, &p)),
                self.dynamic.get_mut(first + k),
            ) {
                *slot = i;
            }
        }
        self.update_body_bounds(index);
        Self::bump_revision(&mut self.world_id, &mut self.revision);
        true
    }

    /// Triangles stored (shared meshes once).
    pub fn triangle_count(&self) -> usize {
        self.meshes.iter().map(|m| m.triangles.len()).sum()
    }

    /// Switches a group's colliders on or off.
    pub fn set_group_enabled(&mut self, group: u32, enabled: bool) {
        let changed = if enabled {
            self.disabled.remove(&group)
        } else {
            self.disabled.insert(group)
        };
        if changed {
            Self::bump_revision(&mut self.world_id, &mut self.revision);
            if let Some(dynamics) = self.dynamics.as_deref_mut() {
                dynamics.set_group_enabled(group, enabled);
            }
        }
    }

    /// Registers the animated panels of a group: every static collider of the group that rides an
    /// animated transform (a door leaf, a locker flap). Their bounds already cover the sweep, so
    /// `set_group_progress` re-poses them without touching the hierarchy.
    pub fn register_group_panels(&mut self, group: u32) {
        let entries: Vec<PanelEntry> = self
            .instances
            .iter()
            .enumerate()
            .filter(|(_, i)| {
                i.group == group && (!i.panel_motions.is_empty() || i.panel_center != [0.0; 3])
            })
            .map(|(index, i)| PanelEntry {
                index,
                closed: i.panel_closed,
                shape: i.shape,
                motions: i.panel_motions.clone(),
                center_world: i.panel_closed.vector(i.panel_center),
            })
            .collect();
        if entries.is_empty() {
            self.panels.remove(&group);
        } else {
            self.panels.insert(
                group,
                PanelGroup {
                    entries,
                    progress: 0.0,
                    body: None,
                },
            );
        }
        Self::bump_revision(&mut self.world_id, &mut self.revision);
    }

    /// Registers the inner-door panels of a moving body (an elevator chamber) under the body's
    /// id. The group is the chamber's net id, so `set_group_progress` drives only those leaves.
    pub fn register_body_panels(&mut self, id: u32) {
        let Some(index) = self.bodies.iter().position(|b| b.id == id) else {
            return;
        };
        let entries: Vec<PanelEntry> = self.bodies[index]
            .local
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.panel_motions.is_empty() || p.panel_center != [0.0; 3])
            .map(|(k, p)| {
                let (shape, closed, _, _, _, _) = p.geometry;
                PanelEntry {
                    index: k,
                    closed,
                    shape,
                    motions: p.panel_motions.clone(),
                    center_world: closed.vector(p.panel_center),
                }
            })
            .collect();
        if entries.is_empty() {
            self.panels.remove(&id);
        } else {
            self.panels.insert(
                id,
                PanelGroup {
                    entries,
                    progress: 0.0,
                    body: Some(id),
                },
            );
        }
        Self::bump_revision(&mut self.world_id, &mut self.revision);
    }

    /// Moves a group's animated panels to `progress` (0 = closed pose, 1 = open pose), translating
    /// and rotating each collider about its pivot. Only the moving group's few colliders are
    /// re-posed; settled groups are skipped entirely. Chamber leaves are posed in their body's
    /// space, so they follow the chamber as well as the animation. The rigid-body world's matching
    /// colliders take the same pose, so pickups collide with the leaf where it is now.
    pub fn set_group_progress(&mut self, group: u32, progress: f32) {
        let Some(panel) = self.panels.get_mut(&group) else {
            return;
        };
        let progress = progress.clamp(0.0, 1.0);
        if panel.progress == progress {
            return;
        }
        panel.progress = progress;
        Self::bump_revision(&mut self.world_id, &mut self.revision);
        let body_id = panel.body;
        let mut moved: Vec<(usize, Vec3, [f32; 4])> = Vec::new();
        for entry in &panel.entries {
            let motion = panel_motion_affine(&entry.motions, entry.center_world, progress);
            let transform = motion.then(&entry.closed);
            let Some(inverse) = transform.inverse() else {
                continue;
            };
            let shape = match entry.shape {
                Shape::Sphere { center, radius } => Shape::Sphere {
                    center: motion.point(center),
                    radius,
                },
                Shape::Capsule { a, b, radius } => Shape::Capsule {
                    a: motion.point(a),
                    b: motion.point(b),
                    radius,
                },
                other => other,
            };
            // Spheres and capsules carry their centre in the shape (their transform stays at the
            // origin), so the rigid-body pose comes from the shape, not the transform column.
            let rotation = q_from_affine(&transform);
            let translation = match shape {
                Shape::Sphere { center, .. } => center,
                Shape::Capsule { a, b, .. } => [
                    (a[0] + b[0]) * 0.5,
                    (a[1] + b[1]) * 0.5,
                    (a[2] + b[2]) * 0.5,
                ],
                _ => [transform.0[0][3], transform.0[1][3], transform.0[2][3]],
            };
            if let Some(id) = body_id {
                let Some(body) = self.bodies.iter_mut().find(|b| b.id == id) else {
                    continue;
                };
                let Some(local) = body.local.get_mut(entry.index) else {
                    continue;
                };
                let (_, _, layer, trigger, group, owner) = local.geometry;
                local.geometry = (shape, transform, layer, trigger, group, owner);
                // The motion is now baked in: the body's later poses must not apply it twice,
                // and its bounds should cover the leaf where it is, not the whole old sweep.
                local.panel_motions.clear();
                local.panel_center = [0.0; 3];
            } else {
                let Some(inst) = self.instances.get_mut(entry.index) else {
                    continue;
                };
                // `bounds` keeps the full sweep: the static hierarchy stays valid at every
                // progress without rebuilding the BVH.
                inst.transform = transform;
                inst.inverse = inverse;
                inst.mirrored = transform.determinant() < 0.0;
                inst.shape = shape;
            }
            moved.push((entry.index, translation, rotation));
        }
        if body_id.is_some() {
            if let Some(dynamics) = self.dynamics.as_deref_mut() {
                dynamics.set_body_panel_poses(group, &moved);
            }
            // Rebuild only the moved chamber's rendered instances from its baked local poses.
            if let Some(id) = body_id
                && let Some(index) = self.bodies.iter().position(|b| b.id == id)
            {
                let body = &self.bodies[index];
                let pose = body_pose(body);
                for (k, local) in body.local.iter().enumerate() {
                    let p = scaled_placement(body.scale, local);
                    if let (Some(i), Some(slot)) = (
                        make_instance(&self.meshes, &posed(&pose, &p)),
                        self.dynamic.get_mut(body.first + k),
                    ) {
                        *slot = i;
                    }
                }
                self.update_body_bounds(index);
            }
        } else if let Some(dynamics) = self.dynamics.as_deref_mut() {
            dynamics.set_group_panel_poses(group, &moved);
        }
    }

    /// Applies independently evaluated world-space motions to static door leaves. Each path is
    /// matched against descendants of the animated transform; unmatched colliders are unchanged.
    /// This does not drive an Animator: the caller supplies the motion from its authored pose.
    pub fn set_group_panel_affines(&mut self, group: u32, motions: &[(String, Affine)]) -> bool {
        let Some(panel) = self.panels.get(&group) else {
            return false;
        };
        // Moving-body panels require body-local poses and are deliberately not handled here.
        if panel.body.is_some()
            || motions
                .iter()
                .any(|(_, m)| m.0.iter().flatten().any(|v| !v.is_finite()) || m.inverse().is_none())
        {
            return false;
        }
        let entries = panel.entries.clone();
        let mut moved = Vec::new();
        let mut expanded = false;
        for entry in entries {
            let Some(instance) = self.instances.get_mut(entry.index) else {
                continue;
            };
            let Some((_, motion)) = motions
                .iter()
                .filter(|(path, _)| {
                    instance.path == *path || instance.path.starts_with(&format!("{path}/"))
                })
                .max_by_key(|(path, _)| path.len())
            else {
                continue;
            };
            let transform = motion.then(&entry.closed);
            let Some(inverse) = transform.inverse() else {
                return false;
            };
            let shape = match entry.shape {
                Shape::Sphere { center, radius } => Shape::Sphere {
                    center: motion.point(center),
                    radius,
                },
                Shape::Capsule { a, b, radius } => Shape::Capsule {
                    a: motion.point(a),
                    b: motion.point(b),
                    radius,
                },
                other => other,
            };
            let bounds = match shape {
                Shape::Mesh(id) => match self.meshes.get(id as usize) {
                    Some(mesh) => mesh.bounds.transformed(&transform),
                    None => return false,
                },
                Shape::Box => Aabb {
                    min: [-0.5; 3],
                    max: [0.5; 3],
                }
                .transformed(&transform),
                Shape::Sphere { center, radius } => Aabb {
                    min: center.map(|v| v - radius),
                    max: center.map(|v| v + radius),
                },
                Shape::Capsule { a, b, radius } => Aabb {
                    min: std::array::from_fn(|i| a[i].min(b[i]) - radius),
                    max: std::array::from_fn(|i| a[i].max(b[i]) + radius),
                },
            };
            let union = instance.bounds.union(&bounds);
            if union.min != instance.bounds.min || union.max != instance.bounds.max {
                instance.bounds = union;
                expanded = true;
            }
            instance.transform = transform;
            instance.inverse = inverse;
            instance.mirrored = transform.determinant() < 0.0;
            instance.shape = shape;
            let translation = match shape {
                Shape::Sphere { center, .. } => center,
                Shape::Capsule { a, b, .. } => std::array::from_fn(|i| (a[i] + b[i]) * 0.5),
                _ => [transform.0[0][3], transform.0[1][3], transform.0[2][3]],
            };
            moved.push((entry.index, translation, q_from_affine(&transform)));
        }
        if moved.is_empty() {
            return false;
        }
        if expanded {
            self.tlas.refit(
                &self
                    .instances
                    .iter()
                    .map(|instance| instance.bounds)
                    .collect::<Vec<_>>(),
            );
        }
        if let Some(dynamics) = self.dynamics.as_deref_mut() {
            dynamics.set_group_panel_poses(group, &moved);
        }
        Self::bump_revision(&mut self.world_id, &mut self.revision);
        true
    }

    /// The current animation progress of a door group's panels (0 when it has none).
    pub fn group_progress(&self, group: u32) -> f32 {
        self.panels.get(&group).map_or(0.0, |p| p.progress)
    }

    /// Whether a group has animated panels registered.
    pub fn has_group_panels(&self, group: u32) -> bool {
        self.panels.contains_key(&group)
    }

    /// The number of animated panel colliders registered for a group.
    pub fn group_panel_count(&self, group: u32) -> usize {
        self.panels.get(&group).map_or(0, |p| p.entries.len())
    }

    fn panel_instance_base(&self, group: &PanelGroup) -> usize {
        group
            .body
            .and_then(|id| self.bodies.iter().find(|body| body.id == id))
            .map_or(0, |body| self.instances.len() + body.first)
    }

    /// Each of a group's panel colliders' current world pose: translation, rotation and prefab
    /// path, for diagnostics (`SLRUSTED_PHYSICS_TRACE=<group>`).
    pub fn group_panel_poses(&self, group: u32) -> Vec<(usize, Vec3, [f32; 4], &str)> {
        self.panels
            .get(&group)
            .map(|p| {
                let base = self.panel_instance_base(p);
                p.entries
                    .iter()
                    .filter_map(|e| {
                        let index = base + e.index;
                        let inst = self.instance(index)?;
                        let t = &inst.transform.0;
                        Some((
                            index,
                            [t[0][3], t[1][3], t[2][3]],
                            q_from_affine(&inst.transform),
                            inst.path.as_str(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The current world-space translation column of each of a group's panel colliders, with
    /// their instance indices and prefab paths, for diagnostics (`SLRUSTED_DOOR_TRACE=<net-id>`).
    pub fn group_panel_positions(&self, group: u32) -> Vec<(usize, Vec3, &str)> {
        self.panels
            .get(&group)
            .map(|p| {
                let base = self.panel_instance_base(p);
                p.entries
                    .iter()
                    .filter_map(|e| {
                        let index = base + e.index;
                        let inst = self.instance(index)?;
                        let t = &inst.transform.0;
                        Some((index, [t[0][3], t[1][3], t[2][3]], inst.path.as_str()))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `DoorVariant.SetColliders`: a closing door's colliders become triggers until passage is
    /// no longer approved. Solid queries (`Filter::solid`) skip them; trigger queries still hit.
    pub fn set_group_trigger(&mut self, group: u32, trigger: bool) {
        let changed = if trigger {
            self.triggers.insert(group)
        } else {
            self.triggers.remove(&group)
        };
        if changed {
            Self::bump_revision(&mut self.world_id, &mut self.revision);
            if let Some(dynamics) = self.dynamics.as_deref_mut() {
                dynamics.set_group_trigger(group, trigger);
            }
        }
    }

    /// Whether a group's colliders are triggers right now.
    pub fn group_trigger(&self, group: u32) -> bool {
        self.triggers.contains(&group)
    }

    pub fn dynamics(&self) -> Option<&Dynamics> {
        self.dynamics.as_deref()
    }

    pub fn dynamics_mut(&mut self) -> Option<&mut Dynamics> {
        // The caller can mutate rigid bodies through the returned handle. Conservatively retire any
        // view made before this call, even if the caller only reads.
        Self::bump_revision(&mut self.world_id, &mut self.revision);
        self.dynamics.as_deref_mut()
    }

    fn active(&self, i: &Instance, filter: Filter) -> bool {
        // Layer indices outside Unity's 32-bit mask cannot be selected by a filter.
        let Some(bit) = 1u32.checked_shl(u32::from(i.layer)) else {
            return false;
        };
        filter.layers & bit != 0
            && (filter.triggers || (!i.trigger && !self.triggers.contains(&i.group)))
            && (i.group == 0 || !self.disabled.contains(&i.group))
    }

    /// The front-face hit of one instance within `limit`: distance and world normal.
    fn ray_instance(
        &self,
        inst: &Instance,
        origin: Vec3,
        dir: Vec3,
        limit: f32,
    ) -> Option<(f32, Vec3)> {
        match inst.shape {
            Shape::Mesh(m) => {
                let mesh = &self.meshes[m as usize];
                // In the mesh's space the distance along the transformed (unnormalized) direction
                // is the world distance.
                let o = inst.inverse.point(origin);
                let d = inst.inverse.vector(dir);
                let inv_d = d.map(|v| 1.0 / v);
                let mut best: Option<(f32, u32)> = None;
                mesh.bvh.ray(o, d, limit, |t, lim| {
                    let corners = mesh.corners(t);
                    if triangle_bounds(&corners).ray(o, inv_d, lim).is_none() {
                        return Some(lim);
                    }
                    let [a, b, c] = corners;
                    if let Some((dist, true)) = ray_triangle(o, d, a, b, c)
                        && dist <= lim
                    {
                        best = Some((dist, t));
                        return Some(dist);
                    }
                    Some(lim)
                });
                let (dist, t) = best?;
                let [a, b, c] = mesh.corners(t);
                let n = Affine::normal_from_inverse(&inst.inverse, cross(sub(b, a), sub(c, a)));
                Some((dist, normalized(n)))
            }
            primitive => ray_primitive(primitive, &inst.inverse, origin, dir, limit),
        }
    }

    /// `ray_instance` as a `Hit` when `inst` is active and its box is entered within `limit`.
    #[allow(clippy::too_many_arguments)]
    fn hit_ray(
        &self,
        index: usize,
        inst: &Instance,
        origin: Vec3,
        dir: Vec3,
        inv_dir: Vec3,
        limit: f32,
        mask: Filter,
    ) -> Option<Hit> {
        if !self.active(inst, mask) || inst.bounds.ray(origin, inv_dir, limit).is_none() {
            return None;
        }
        let (dist, normal) = self.ray_instance(inst, origin, dir, limit)?;
        Some(Hit {
            distance: dist,
            point: add(origin, scale(dir, dist)),
            normal,
            layer: inst.layer,
            group: inst.group,
            owner: inst.owner,
            instance: index,
        })
    }

    /// Visits ray hits; `visit` returns the new maximum distance.
    fn walk_ray(
        &self,
        origin: Vec3,
        dir: Vec3,
        mut max: f32,
        mask: Filter,
        mut visit: impl FnMut(Hit) -> f32,
    ) {
        if max < 0.0 || dir == [0.0; 3] {
            return;
        }
        let inv_dir = dir.map(|d| 1.0 / d);
        self.tlas.ray(origin, dir, max, |index, limit| {
            let inst = &self.instances[index as usize];
            if let Some(hit) = self.hit_ray(index as usize, inst, origin, dir, inv_dir, limit, mask)
            {
                max = max.min(visit(hit));
                return Some(max);
            }
            Some(limit)
        });
        self.walk_dynamic(
            max,
            |bounds, limit| bounds.ray(origin, inv_dir, limit).is_some(),
            |index, inst| {
                if let Some(hit) = self.hit_ray(index, inst, origin, dir, inv_dir, max, mask) {
                    max = max.min(visit(hit));
                }
                true
            },
        );
    }

    /// `Physics.Raycast`: the closest front face along `dir` within `max`.
    pub fn raycast(
        &self,
        origin: Vec3,
        dir: Vec3,
        max: f32,
        filter: impl Into<Filter>,
    ) -> Option<Hit> {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::PHYSICS_QUERY);
        let mut best: Option<Hit> = None;
        self.walk_ray(origin, normalized(dir), max, filter.into(), |hit| {
            let d = hit.distance;
            if best.is_none_or(|b| d < b.distance) {
                best = Some(hit);
            }
            best.map_or(max, |b| b.distance)
        });
        best
    }

    /// `Physics.RaycastAll`: every collider whose front face is hit along `dir` within `max`
    /// (the closest hit per collider), sorted by `distance`.
    pub fn raycast_all(
        &self,
        origin: Vec3,
        dir: Vec3,
        max: f32,
        filter: impl Into<Filter>,
    ) -> Vec<Hit> {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::PHYSICS_QUERY);
        let mut hits = Vec::new();
        self.walk_ray(origin, normalized(dir), max, filter.into(), |hit| {
            hits.push(hit);
            max
        });
        hits.sort_by(|a, b| {
            a.distance
                .total_cmp(&b.distance)
                .then(a.instance.cmp(&b.instance))
        });
        hits
    }

    /// `Physics.Linecast`: whether anything is between `from` and `to`.
    pub fn linecast(&self, from: Vec3, to: Vec3, mask: impl Into<Filter>) -> bool {
        let d = sub(to, from);
        let len = length(d);
        len > 0.0 && self.raycast(from, d, len, mask).is_some()
    }

    /// Surfaces overlapping a sphere: (instance, triangle (0 for primitives), closest point,
    /// outward unit normal); `visit` returns false to stop.
    fn sphere_contacts(
        &self,
        center: Vec3,
        radius: f32,
        mask: Filter,
        mut visit: impl FnMut(usize, u32, Vec3, Vec3) -> bool,
    ) {
        if radius < 0.0 {
            return;
        }
        let query = Aabb {
            min: center.map(|c| c - radius),
            max: center.map(|c| c + radius),
        };
        let mut keep_going = true;
        self.tlas.overlap(&query, |index| {
            keep_going = self.instance_contacts(
                index as usize,
                &self.instances[index as usize],
                center,
                radius,
                mask,
                &query,
                &mut visit,
            );
            keep_going
        });
        if !keep_going {
            return;
        }
        self.walk_dynamic(
            0.0,
            |bounds, _| bounds.overlaps(&query),
            |index, inst| {
                keep_going =
                    self.instance_contacts(index, inst, center, radius, mask, &query, &mut visit);
                keep_going
            },
        );
    }

    /// `sphere_contacts` for one collider; false once `visit` asks to stop.
    #[allow(clippy::too_many_arguments)]
    fn instance_contacts(
        &self,
        index: usize,
        inst: &Instance,
        center: Vec3,
        radius: f32,
        mask: Filter,
        query: &Aabb,
        visit: &mut impl FnMut(usize, u32, Vec3, Vec3) -> bool,
    ) -> bool {
        let r2 = radius * radius;
        {
            if !self.active(inst, mask) || !inst.bounds.overlaps(query) {
                return true;
            }
            let near = |p: Vec3| {
                let d = sub(center, p);
                dot(d, d) <= r2
            };
            let outward = |p: Vec3, fallback: Vec3| {
                let n = normalized(sub(center, p));
                if n == [0.0; 3] { fallback } else { n }
            };
            match inst.shape {
                Shape::Mesh(m) => {
                    let mesh = &self.meshes[m as usize];
                    let local = query.transformed(&inst.inverse);
                    let mut keep_going = true;
                    mesh.bvh.overlap(&local, |t| {
                        let [a, b, c] = mesh.corners(t).map(|v| inst.transform.point(v));
                        let p = closest_on_triangle(center, a, b, c);
                        if near(p) {
                            let mut n = normalized(cross(sub(b, a), sub(c, a)));
                            if inst.mirrored {
                                n = scale(n, -1.0);
                            }
                            keep_going = visit(index, t, p, n);
                        }
                        keep_going
                    });
                    keep_going
                }
                Shape::Box => {
                    let local = inst.inverse.point(center);
                    let clamped = local.map(|c| c.clamp(-0.5, 0.5));
                    let p = inst.transform.point(clamped);
                    if near(p) {
                        visit(index, 0, p, outward(p, [0.0, 1.0, 0.0]))
                    } else {
                        true
                    }
                }
                Shape::Sphere {
                    center: c,
                    radius: r,
                } => {
                    let dir = normalized(sub(center, c));
                    let p = add(c, scale(dir, r));
                    if length(sub(center, c)) <= r + radius {
                        visit(
                            index,
                            0,
                            p,
                            if dir == [0.0; 3] {
                                [0.0, 1.0, 0.0]
                            } else {
                                dir
                            },
                        )
                    } else {
                        true
                    }
                }
                Shape::Capsule { a, b, radius: r } => {
                    let axis = closest_on_segment(center, a, b);
                    let dir = normalized(sub(center, axis));
                    let p = add(axis, scale(dir, r));
                    if length(sub(center, axis)) <= r + radius {
                        visit(
                            index,
                            0,
                            p,
                            if dir == [0.0; 3] {
                                [0.0, 1.0, 0.0]
                            } else {
                                dir
                            },
                        )
                    } else {
                        true
                    }
                }
            }
        }
    }

    /// Enabled `PitKiller` volumes touched by an upright CharacterController capsule.
    pub fn pit_killer_contacts(
        &self,
        mut center: Vec3,
        radius: f32,
        height: f32,
        layers: u32,
    ) -> Vec<usize> {
        // A capsule is a sphere swept along its axis, including initial overlap.
        let half_axis = (height * 0.5 - radius).max(0.0);
        let extent = [radius, half_axis + radius, radius];
        let query = Aabb {
            min: sub(center, extent),
            max: add(center, extent),
        };
        center[1] -= half_axis;
        let mut contacts = Vec::new();
        let mut visit = |inst: &Instance| {
            if let Some(id) = inst.pit_killer
                && inst.bounds.overlaps(&query)
                && self.active(inst, layers.into())
                && self
                    .sphere_instance(
                        inst,
                        center,
                        radius,
                        [0.0, 1.0, 0.0],
                        half_axis * 2.0,
                        true,
                        |_| true,
                    )
                    .is_some()
            {
                contacts.push(id);
            }
            true
        };
        self.tlas
            .overlap(&query, |index| visit(&self.instances[index as usize]));
        self.walk_dynamic(
            0.0,
            |bounds, _| bounds.overlaps(&query),
            |_, inst| visit(inst),
        );
        contacts
    }

    /// `Physics.CheckSphere`.
    pub fn check_sphere(&self, center: Vec3, radius: f32, mask: impl Into<Filter>) -> bool {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::PHYSICS_QUERY);
        let mut any = false;
        self.sphere_contacts(center, radius, mask.into(), |_, _, _, _| {
            any = true;
            false
        });
        any
    }

    /// The outward normal of the deepest surface overlapping the sphere, if any:
    /// penetration depth is `radius - distance(center, closest point)` per surface.
    /// Unlike `sphere_cast_all`'s initial overlaps (normal `-dir`), this is the
    /// surface's own normal, which a capsule sweep needs to stop and slide when it
    /// starts a step already penetrating (e.g. after a teleport against a door).
    pub fn sphere_overlap_normal(
        &self,
        center: Vec3,
        radius: f32,
        filter: impl Into<Filter>,
    ) -> Option<Vec3> {
        self.sphere_overlap_normal_matching(center, radius, filter, |_| true)
    }

    /// Like `sphere_overlap_normal`, but only surfaces whose normal `accepts_normal`
    /// accepts take part in the deepest-surface selection: a rejected deeper surface
    /// (e.g. a walkable floor) does not mask a shallower accepted one (e.g. a wall
    /// the sphere is also penetrating).
    pub fn sphere_overlap_normal_matching(
        &self,
        center: Vec3,
        radius: f32,
        filter: impl Into<Filter>,
        accepts_normal: impl Fn(Vec3) -> bool,
    ) -> Option<Vec3> {
        let mut deepest: Option<(f32, Vec3)> = None;
        self.sphere_contacts(center, radius, filter.into(), |_, _, point, normal| {
            if !accepts_normal(normal) {
                return true;
            }
            let depth = radius - length(sub(center, point));
            if deepest.is_none_or(|(d, _)| depth > d) {
                deepest = Some((depth, normal));
            }
            true
        });
        deepest.map(|(_, normal)| normal)
    }

    /// `Physics.OverlapSphere`: every collider overlapping the sphere.
    pub fn overlap_sphere(
        &self,
        center: Vec3,
        radius: f32,
        filter: impl Into<Filter>,
    ) -> Vec<Overlap> {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::PHYSICS_QUERY);
        if radius < 0.0 {
            return Vec::new();
        }
        let mask = filter.into();
        let query = Aabb {
            min: center.map(|c| c - radius),
            max: center.map(|c| c + radius),
        };
        let mut out = Vec::new();
        let mut push = |index: usize, inst: &Instance| {
            if !self.instance_contacts(
                index,
                inst,
                center,
                radius,
                mask,
                &query,
                &mut |_, _, _, _| false,
            ) {
                out.push(Overlap {
                    layer: inst.layer,
                    group: inst.group,
                    owner: inst.owner,
                    instance: index,
                });
            }
        };
        self.tlas.overlap(&query, |index| {
            let i = index as usize;
            push(i, &self.instances[i]);
            true
        });
        self.walk_dynamic(
            0.0,
            |bounds, _| bounds.overlaps(&query),
            |index, inst| {
                push(index, inst);
                true
            },
        );
        out.sort_by_key(|o| o.instance);
        out
    }

    /// The closest swept-sphere hit of one instance within `limit`: distance, contact point and
    /// world normal.
    #[allow(clippy::too_many_arguments)]
    fn sphere_instance(
        &self,
        inst: &Instance,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        limit: f32,
        initial_overlap: bool,
        accepts_normal: impl Fn(Vec3) -> bool,
    ) -> Option<(f32, Vec3, Vec3)> {
        let inv_dir = dir.map(|v| 1.0 / v);
        let hit = match inst.shape {
            Shape::Mesh(m) => {
                let mesh = &self.meshes[m as usize];
                let o = inst.inverse.point(origin);
                let d = inst.inverse.vector(dir);
                let inv_m = &inst.inverse.0;
                let pad: Vec3 = std::array::from_fn(|i| {
                    radius * length([inv_m[i][0], inv_m[i][1], inv_m[i][2]])
                });
                let inv_d = d.map(|v| 1.0 / v);
                let mut best: Option<(f32, Vec3, Vec3)> = None;
                let mut best_overlap_d2 = f32::INFINITY;
                mesh.bvh.ray_padded(o, d, pad, limit, |t, lim| {
                    let corners = mesh.corners(t);
                    if triangle_bounds(&corners)
                        .ray_padded(pad, o, inv_d, lim)
                        .is_none()
                    {
                        return Some(lim);
                    }
                    let [a, b, c] = corners.map(|v| inst.transform.point(v));
                    if let Some((dist, point, normal)) = sphere_triangle(
                        origin,
                        radius,
                        dir,
                        lim,
                        a,
                        b,
                        c,
                        inst.mirrored,
                        initial_overlap,
                    ) && accepts_normal(normal)
                    {
                        if dist == 0.0 {
                            let d0 = sub(origin, point);
                            let d2 = dot(d0, d0);
                            if best.is_none_or(|(bd, _, _)| bd > 0.0) || d2 < best_overlap_d2 {
                                best_overlap_d2 = d2;
                                best = Some((0.0, point, normal));
                            }
                            return Some(0.0);
                        }
                        if best.is_none_or(|(bd, _, _)| dist < bd) {
                            best = Some((dist, point, normal));
                        }
                        return Some(dist);
                    }
                    Some(lim)
                });
                best
            }
            Shape::Box => {
                let local = inst.inverse.point(origin);
                let clamped = local.map(|c| c.clamp(-0.5, 0.5));
                let p0 = inst.transform.point(clamped);
                let d0 = sub(origin, p0);
                if dot(d0, d0) <= radius * radius {
                    return initial_overlap.then_some((0.0, p0, scale(dir, -1.0)));
                }
                let corners: [Vec3; 8] = std::array::from_fn(|k| {
                    inst.transform.point([
                        if k & 1 == 0 { -0.5 } else { 0.5 },
                        if k & 2 == 0 { -0.5 } else { 0.5 },
                        if k & 4 == 0 { -0.5 } else { 0.5 },
                    ])
                });
                let mut best: Option<(f32, Vec3, Vec3)> = None;
                for [i0, i1, i2] in BOX_TRIANGLES {
                    let lim = best.map_or(limit, |(bt, _, _)| bt);
                    let tri = [corners[i0], corners[i1], corners[i2]];
                    if triangle_bounds(&tri)
                        .ray_padded([radius; 3], origin, inv_dir, lim)
                        .is_none()
                    {
                        continue;
                    }
                    if let Some(hit) = sphere_triangle(
                        origin,
                        radius,
                        dir,
                        lim,
                        tri[0],
                        tri[1],
                        tri[2],
                        inst.mirrored,
                        initial_overlap,
                    ) && accepts_normal(hit.2)
                        && best.is_none_or(|(bt, _, _)| hit.0 < bt)
                    {
                        best = Some(hit);
                    }
                }
                best
            }
            Shape::Sphere { center, radius: r } => {
                let oc = sub(origin, center);
                let sum_r = r + radius;
                if dot(oc, oc) <= sum_r * sum_r {
                    return initial_overlap.then(|| {
                        let d = normalized(oc);
                        let p = if d == [0.0; 3] {
                            add(center, scale(dir, -r))
                        } else {
                            add(center, scale(d, r))
                        };
                        (0.0, p, scale(dir, -1.0))
                    });
                }
                let t = ray_sphere(origin, dir, center, sum_r).filter(|&t| t <= limit)?;
                let p_s = add(origin, scale(dir, t));
                let n = normalized(sub(p_s, center));
                Some((t, add(center, scale(n, r)), n))
            }
            Shape::Capsule { a, b, radius: r } => {
                let axis0 = closest_on_segment(origin, a, b);
                let start = sub(origin, axis0);
                let sum_r = r + radius;
                if dot(start, start) <= sum_r * sum_r {
                    return initial_overlap.then(|| {
                        let d = normalized(start);
                        let p = if d == [0.0; 3] {
                            add(axis0, scale(dir, -r))
                        } else {
                            add(axis0, scale(d, r))
                        };
                        (0.0, p, scale(dir, -1.0))
                    });
                }
                let t = ray_capsule(origin, dir, a, b, sum_r).filter(|&t| t <= limit)?;
                let p_s = add(origin, scale(dir, t));
                let axis = closest_on_segment(p_s, a, b);
                let n = normalized(sub(p_s, axis));
                Some((t, add(axis, scale(n, r)), n))
            }
        };
        hit.filter(|(_, _, normal)| accepts_normal(*normal))
    }

    /// `sphere_instance` as a `Hit` when `inst` is active and its padded box is entered within
    /// `limit`.
    #[allow(clippy::too_many_arguments)]
    fn hit_sphere(
        &self,
        index: usize,
        inst: &Instance,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        inv_dir: Vec3,
        limit: f32,
        mask: Filter,
        initial_overlap: bool,
        mesh_mode: SphereMeshMode,
        accepts_normal: impl Fn(Vec3) -> bool,
    ) -> Option<Hit> {
        if !self.active(inst, mask)
            || inst
                .bounds
                .ray_padded([radius; 3], origin, inv_dir, limit)
                .is_none()
        {
            return None;
        }
        let mesh_sweep = match mesh_mode {
            SphereMeshMode::Standard => None,
            SphereMeshMode::Prediction => Some(prediction_sweep::sweep_mesh as MeshSweep),
            SphereMeshMode::Reference => Some(physx_sphere_reference::sweep_mesh as MeshSweep),
            SphereMeshMode::Hybrid => Some(prediction_sweep::sweep_mesh_hybrid as MeshSweep),
        };
        let (distance, point, normal) = if let (Shape::Mesh(mesh), Some(sweep)) =
            (inst.shape, mesh_sweep)
            && !inst.convex
        {
            sweep(
                &self.meshes[mesh as usize],
                inst,
                origin,
                radius,
                dir,
                limit,
            )
        } else {
            self.sphere_instance(
                inst,
                origin,
                radius,
                dir,
                limit,
                initial_overlap,
                accepts_normal,
            )
        }?;
        Some(Hit {
            distance,
            point,
            normal,
            layer: inst.layer,
            group: inst.group,
            owner: inst.owner,
            instance: index,
        })
    }

    /// Visits swept-sphere hits; `visit` returns the new maximum distance.
    #[allow(clippy::too_many_arguments)]
    fn walk_sphere(
        &self,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        mut max: f32,
        mask: Filter,
        initial_overlap: bool,
        mesh_mode: SphereMeshMode,
        accepts_normal: impl Fn(Vec3) -> bool,
        mut visit: impl FnMut(Hit) -> f32,
    ) {
        if max < 0.0 || dir == [0.0; 3] {
            return;
        }
        let inv_dir = dir.map(|d| 1.0 / d);
        let pad = [radius; 3];
        self.tlas.ray_padded(origin, dir, pad, max, |index, limit| {
            let inst = &self.instances[index as usize];
            if let Some(hit) = self.hit_sphere(
                index as usize,
                inst,
                origin,
                radius,
                dir,
                inv_dir,
                limit,
                mask,
                initial_overlap,
                mesh_mode,
                &accepts_normal,
            ) {
                max = max.min(visit(hit));
                return Some(max);
            }
            Some(limit)
        });
        self.walk_dynamic(
            max,
            |bounds, limit| bounds.ray_padded(pad, origin, inv_dir, limit).is_some(),
            |index, inst| {
                if let Some(hit) = self.hit_sphere(
                    index,
                    inst,
                    origin,
                    radius,
                    dir,
                    inv_dir,
                    max,
                    mask,
                    initial_overlap,
                    mesh_mode,
                    &accepts_normal,
                ) {
                    max = max.min(visit(hit));
                }
                true
            },
        );
    }

    /// `Physics.SphereCast`: the first front face the sphere touches moving along `dir` within
    /// `max`. Colliders overlapping the sphere at `origin` are ignored. Even a very thin sphere is
    /// swept as a sphere: SCP-173 pilots with 0.025 m and SCP-018 bounces with 0.0467 m, both well
    /// below any arbitrary cut-off.
    pub fn sphere_cast(
        &self,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        filter: impl Into<Filter>,
    ) -> Option<Hit> {
        self.sphere_cast_with_normal(origin, radius, dir, max, filter, |_| true)
    }

    /// Mesh-compatible swept sphere for the SCP-018 prediction phase.
    pub fn sphere_cast_scp018(
        &self,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        filter: impl Into<Filter>,
    ) -> Option<Hit> {
        let filter = filter.into();
        if radius <= 0.0 {
            return self.sphere_cast(origin, radius, dir, max, filter);
        }
        self.sphere_cast_scp018_unit(
            origin,
            radius,
            Self::scp018_query_direction(dir),
            max,
            filter,
            // KeepTriangle selection, then the PhysX reference contact
            // recomputation. On identical captured inputs this matches the
            // native 14.2.9 result bitwise far more often than the plain
            // prediction sweep (18 of 81 casts, 10x lower normal RMS in the
            // hybrid-pass matrix), and the seeded exact replay stays bitwise
            // equal through segment 7 instead of segment 2.
            SphereMeshMode::Hybrid,
        )
    }

    /// Old direction normalization for Oracle A/B comparisons only.
    #[doc(hidden)]
    pub fn diagnostic_sphere_cast_scp018_legacy_direction(
        &self,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        filter: Filter,
    ) -> Option<Hit> {
        self.sphere_cast_scp018_with_mesh(
            origin,
            radius,
            dir,
            max,
            filter,
            SphereMeshMode::Prediction,
        )
    }

    /// Experimental comparison only. The live SCP-018 path never calls this.
    #[doc(hidden)]
    pub fn diagnostic_sphere_cast_scp018_reference(
        &self,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        filter: impl Into<Filter>,
    ) -> Option<Hit> {
        self.sphere_cast_scp018_with_mesh(
            origin,
            radius,
            dir,
            max,
            filter.into(),
            SphereMeshMode::Reference,
        )
    }

    /// Experimental reconstruction after the live predictor selects a triangle.
    #[doc(hidden)]
    pub fn diagnostic_sphere_cast_scp018_hybrid(
        &self,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        filter: impl Into<Filter>,
    ) -> Option<Hit> {
        self.sphere_cast_scp018_with_mesh(
            origin,
            radius,
            dir,
            max,
            filter.into(),
            SphereMeshMode::Hybrid,
        )
    }

    /// Unity Mono preserves intermediate precision in the managed magnitude expression.
    #[doc(hidden)]
    pub fn scp018_query_direction(dir: Vec3) -> Vec3 {
        let [x, y, z] = dir.map(f64::from);
        let magnitude = (x * x + y * y + z * z).sqrt() as f32;
        if magnitude > 1e-12 {
            dir.map(|d| d / magnitude)
        } else {
            [0.0; 3]
        }
    }

    #[doc(hidden)]
    pub fn diagnostic_sphere_cast_scp018_precise_direction(
        &self,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        filter: Filter,
        hybrid: bool,
    ) -> Option<Hit> {
        self.sphere_cast_scp018_unit(
            origin,
            radius,
            Self::scp018_query_direction(dir),
            max,
            filter,
            if hybrid {
                SphereMeshMode::Hybrid
            } else {
                SphereMeshMode::Prediction
            },
        )
    }

    /// Compare the three mesh paths with the direction already normalized by Unity.
    #[doc(hidden)]
    pub fn diagnostic_sphere_cast_scp018_native_direction(
        &self,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        filter: impl Into<Filter>,
    ) -> [Option<Hit>; 3] {
        let filter = filter.into();
        [
            SphereMeshMode::Prediction,
            SphereMeshMode::Reference,
            SphereMeshMode::Hybrid,
        ]
        .map(|mode| self.sphere_cast_scp018_unit(origin, radius, dir, max, filter, mode))
    }

    fn sphere_cast_scp018_with_mesh(
        &self,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        filter: Filter,
        mesh_mode: SphereMeshMode,
    ) -> Option<Hit> {
        if radius <= 0.0 {
            return self.sphere_cast(origin, radius, dir, max, filter);
        }
        let dir = if length(dir) > 1e-12 {
            dir.map(|d| d / length(dir))
        } else {
            [0.0; 3]
        };
        self.sphere_cast_scp018_unit(origin, radius, dir, max, filter, mesh_mode)
    }

    fn sphere_cast_scp018_unit(
        &self,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        filter: Filter,
        mesh_mode: SphereMeshMode,
    ) -> Option<Hit> {
        let mut best: Option<Hit> = None;
        self.walk_sphere(
            origin,
            radius,
            dir,
            max,
            filter,
            false,
            mesh_mode,
            |_| true,
            |hit| {
                if best.is_none_or(|b| hit.distance < b.distance) {
                    best = Some(hit);
                }
                best.map_or(max, |b| b.distance)
            },
        );
        best
    }

    /// Sweeps a sphere for the first contact whose normal is accepted. Rejected faces leave the
    /// sweep's distance unchanged, including when a later face belongs to the same mesh. A
    /// non-positive radius uses the closest ray hit of each collider.
    pub fn sphere_cast_with_normal(
        &self,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        filter: impl Into<Filter>,
        accepts_normal: impl Fn(Vec3) -> bool,
    ) -> Option<Hit> {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::PHYSICS_QUERY);
        let mask = filter.into();
        let mut best: Option<Hit> = None;
        let mut visit = |hit: Hit| {
            let d = hit.distance;
            if best.is_none_or(|b| d < b.distance) {
                best = Some(hit);
            }
            best.map_or(max, |b| b.distance)
        };
        let dir = normalized(dir);
        if radius <= 0.0 {
            self.walk_ray(origin, dir, max, mask, |hit| {
                if accepts_normal(hit.normal) {
                    visit(hit)
                } else {
                    max
                }
            });
        } else {
            self.walk_sphere(
                origin,
                radius,
                dir,
                max,
                mask,
                false,
                SphereMeshMode::Standard,
                accepts_normal,
                visit,
            );
        }
        best
    }

    /// `Physics.SphereCastAll`: every collider the sphere hits moving along `dir` within `max`
    /// (the closest hit per collider), sorted by `distance`. Colliders already overlapping the
    /// sphere at `origin` are included at `distance = 0.0` with `normal = -dir`.
    pub fn sphere_cast_all(
        &self,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        filter: impl Into<Filter>,
    ) -> Vec<Hit> {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::PHYSICS_QUERY);
        let mask = filter.into();
        if radius <= 0.0 {
            return self.raycast_all(origin, dir, max, mask);
        }
        let mut hits = Vec::new();
        self.walk_sphere(
            origin,
            radius,
            normalized(dir),
            max,
            mask,
            true,
            SphereMeshMode::Standard,
            |_| true,
            |hit| {
                hits.push(hit);
                max
            },
        );
        hits.sort_by(|a, b| {
            a.distance
                .total_cmp(&b.distance)
                .then(a.instance.cmp(&b.instance))
        });
        hits
    }
}

fn ray_primitive(
    shape: Shape,
    inverse: &Affine,
    origin: Vec3,
    dir: Vec3,
    limit: f32,
) -> Option<(f32, Vec3)> {
    match shape {
        Shape::Box => {
            let o = inverse.point(origin);
            let d = inverse.vector(dir);
            // Outside the box only (back faces are not hit).
            if o.iter().all(|c| c.abs() <= 0.5) {
                return None;
            }
            let inv = d.map(|c| 1.0 / c);
            let (mut t0, mut t1, mut axis) = (0.0f32, limit, 0usize);
            for i in 0..3 {
                let a = (-0.5 - o[i]) * inv[i];
                let b = (0.5 - o[i]) * inv[i];
                let (near, far) = if a <= b { (a, b) } else { (b, a) };
                if near > t0 {
                    t0 = near;
                    axis = i;
                }
                if far < t1 {
                    t1 = far;
                }
                if t0 > t1 {
                    return None;
                }
            }
            let mut n = [0.0; 3];
            n[axis] = -d[axis].signum();
            Some((t0, normalized(Affine::normal_from_inverse(inverse, n))))
        }
        Shape::Sphere { center, radius } => {
            let t = ray_sphere(origin, dir, center, radius).filter(|t| *t <= limit)?;
            Some((t, normalized(sub(add(origin, scale(dir, t)), center))))
        }
        Shape::Capsule { a, b, radius } => {
            let t = ray_capsule(origin, dir, a, b, radius).filter(|t| *t <= limit)?;
            let p = add(origin, scale(dir, t));
            Some((t, normalized(sub(p, closest_on_segment(p, a, b)))))
        }
        Shape::Mesh(_) => None,
    }
}

#[cfg(test)]
mod differential;
#[cfg(test)]
mod scp018_cast_geometry_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn world() -> PhysicsWorld {
        let layers = Layers {
            names: vec!["Default".into(), "Door".into()],
            collision_matrix: vec![u32::MAX; 2],
        };
        // A floor (a flat box) and a wall at z = 5 (a door panel in group 7), as unit cubes
        // scaled into place.
        let cube = |center: Vec3, size: Vec3| {
            Affine::translation(center).then(&Affine::from_rows(&[
                size[0], 0.0, 0.0, 0.0, 0.0, size[1], 0.0, 0.0, 0.0, 0.0, size[2], 0.0,
            ]))
        };
        PhysicsWorld::new(
            layers,
            Vec::new(),
            vec![
                (
                    Shape::Box,
                    cube([0.0, -0.5, 0.0], [20.0, 1.0, 20.0]),
                    0,
                    false,
                    0,
                    3,
                ),
                (
                    Shape::Box,
                    cube([0.0, 1.5, 5.0], [4.0, 3.0, 0.2]),
                    1,
                    false,
                    7,
                    0,
                ),
                (
                    Shape::Capsule {
                        a: [5.0, 0.5, 0.0],
                        b: [5.0, 1.5, 0.0],
                        radius: 0.5,
                    },
                    Affine::IDENTITY,
                    0,
                    false,
                    0,
                    0,
                ),
            ],
        )
    }

    #[test]
    fn rays_and_lines() {
        let mut w = world();
        let all = w.layers().mask(&["Default", "Door"]);
        let hit = w
            .raycast([0.0, 1.0, 0.0], [0.0, 0.0, 1.0], 10.0, all)
            .unwrap();
        assert!((hit.distance - 4.9).abs() < 1e-4);
        assert!((hit.normal[2] + 1.0).abs() < 1e-4);
        assert_eq!(hit.group, 7);
        assert!(
            w.raycast(
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                10.0,
                w.layers().mask(&["Default"])
            )
            .is_none()
        );
        let down = w
            .raycast([0.0, 1.0, 0.0], [0.0, -1.0, 0.0], 10.0, all)
            .unwrap();
        assert!((down.distance - 1.0).abs() < 1e-4 && down.normal[1] > 0.99);
        assert_eq!(down.owner, 3);
        // From inside the floor nothing is hit going down (back faces).
        assert!(
            w.raycast([0.0, -0.5, 0.0], [0.0, -1.0, 0.0], 10.0, all)
                .is_none()
        );
        assert!(w.linecast([0.0, 1.0, 0.0], [0.0, 1.0, 8.0], all));
        w.set_group_enabled(7, false);
        assert!(!w.linecast([0.0, 1.0, 0.0], [0.0, 1.0, 8.0], all));
        // The capsule: its side, then its top cap.
        let side = w
            .raycast([2.0, 1.0, 0.0], [1.0, 0.0, 0.0], 10.0, all)
            .unwrap();
        assert!((side.distance - 2.5).abs() < 1e-4);
        let top = w
            .raycast([5.0, 4.0, 0.0], [0.0, -1.0, 0.0], 10.0, all)
            .unwrap();
        assert!((top.distance - 2.0).abs() < 1e-4 && top.normal[1] > 0.99);
    }

    #[test]
    fn solid_queries_skip_triggers() {
        let layers = Layers {
            names: vec!["Default".into()],
            collision_matrix: vec![1],
        };
        let w = PhysicsWorld::new(
            layers,
            Vec::new(),
            vec![(
                Shape::Sphere {
                    center: [0.0, 0.0, 5.0],
                    radius: 1.0,
                },
                Affine::IDENTITY,
                0,
                true,
                0,
                0,
            )],
        );
        assert!(w.linecast([0.0; 3], [0.0, 0.0, 10.0], 1));
        assert!(!w.linecast([0.0; 3], [0.0, 0.0, 10.0], Filter::solid(1)));
        assert!(!w.check_sphere([0.0, 0.0, 5.0], 0.5, Filter::solid(1)));
    }

    #[test]
    fn bodies_move_with_their_pose() {
        let mut w = world();
        let all = u32::MAX;
        // A 2 m wide platform (a box and a sphere on it), placed under (20, 5, 0) and moved.
        let platform =
            Affine::from_rows(&[2.0, 0.0, 0.0, 0.0, 0.0, 0.2, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0]);
        w.add_body(
            9,
            vec![
                (Shape::Box, platform, 0, false, 0, 5),
                (
                    Shape::Sphere {
                        center: [0.0, 0.5, 0.0],
                        radius: 0.25,
                    },
                    Affine::IDENTITY,
                    0,
                    false,
                    0,
                    5,
                ),
            ],
        );
        assert!(w.set_body_pose(9, [20.0, 5.0, 0.0], [0.0, 0.0, 0.0, 1.0]));
        let hit = w
            .raycast([20.0, 10.0, 0.0], [0.0, -1.0, 0.0], 20.0, all)
            .unwrap();
        // The sphere's top at 5.75.
        assert!((hit.distance - 4.25).abs() < 1e-4, "{hit:?}");
        assert_eq!(hit.owner, 5);
        assert_eq!(w.instance(hit.instance).unwrap().owner, 5);
        let floor = w
            .raycast([20.6, 10.0, 0.0], [0.0, -1.0, 0.0], 20.0, all)
            .unwrap();
        assert!((floor.distance - 4.9).abs() < 1e-4, "{floor:?}");
        assert!(w.check_sphere([20.0, 5.2, 0.5], 0.15, all));
        let landing = w
            .sphere_cast([20.0, 8.0, 0.8], 0.3, [0.0, -1.0, 0.0], 5.0, all)
            .unwrap();
        assert!((landing.distance - 2.6).abs() < 0.02, "{landing:?}");
        // Moved down by 2 m: the old place is empty, the new one is hit.
        w.set_body_pose(9, [20.0, 3.0, 0.0], [0.0, 0.0, 0.0, 1.0]);
        assert!(!w.check_sphere([20.0, 5.2, 0.5], 0.15, all));
        let lower = w
            .raycast([20.6, 10.0, 0.0], [0.0, -1.0, 0.0], 20.0, all)
            .unwrap();
        assert!((lower.distance - 6.9).abs() < 1e-4);
        assert!(!w.set_body_pose(10, [0.0; 3], [0.0, 0.0, 0.0, 1.0]));
    }

    #[test]
    fn bodies_scale_and_remove_without_touching_the_static_world() {
        let mut w = world();
        let all = u32::MAX;
        let static_hits = w.raycast_all([0.0, 1.0, -5.0], [0.0, 0.0, 1.0], 20.0, all);
        // A unit cube (a PrimitiveObjectToy's BoxCollider) at (20, 5, 0), scaled 2x4x2.
        w.add_body(9, vec![(Shape::Box, Affine::IDENTITY, 0, false, 9, 5)]);
        w.set_body_transform(
            9,
            [20.0, 5.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            Some([2.0, 4.0, 2.0]),
        );
        // The scaled top is at y = 7, the side at x = 19.
        let top = w
            .raycast([20.0, 10.0, 0.0], [0.0, -1.0, 0.0], 20.0, all)
            .unwrap();
        assert!((top.distance - 3.0).abs() < 1e-4, "{top:?}");
        let side = w
            .raycast([15.0, 5.0, 0.0], [1.0, 0.0, 0.0], 20.0, all)
            .unwrap();
        assert!((side.distance - 4.0).abs() < 1e-4, "{side:?}");
        // A sphere collider scales its center per axis and radius by the largest axis.
        w.add_body(
            10,
            vec![(
                Shape::Sphere {
                    center: [1.0, 0.0, 0.0],
                    radius: 0.5,
                },
                Affine::IDENTITY,
                0,
                false,
                10,
                0,
            )],
        );
        w.set_body_transform(
            10,
            [30.0, 5.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            Some([2.0, 1.0, 1.0]),
        );
        let ball = w
            .raycast([25.0, 5.0, 0.0], [1.0, 0.0, 0.0], 20.0, all)
            .unwrap();
        // Center 32, radius 1 (0.5 * max scale 2): front at 31.
        assert!((ball.distance - 6.0).abs() < 1e-4, "{ball:?}");
        // Removing a body frees its colliders; the other body and the static world stay.
        assert!(w.remove_body(9));
        assert!(!w.remove_body(9));
        assert!(
            w.raycast([15.0, 5.0, 0.0], [1.0, 0.0, 0.0], 4.5, all)
                .is_none(),
            "the removed cube's face is gone"
        );
        let ball = w
            .raycast([25.0, 5.0, 0.0], [1.0, 0.0, 0.0], 20.0, all)
            .unwrap();
        assert!((ball.distance - 6.0).abs() < 1e-4);
        assert_eq!(
            w.raycast_all([0.0, 1.0, -5.0], [0.0, 0.0, 1.0], 20.0, all),
            static_hits
        );
        // Disabling the removed toy's group is harmless.
        w.set_group_enabled(9, false);
        w.set_group_enabled(9, true);
    }

    /// The dynamic broad phase must follow poses and scales: a stale body box would make every
    /// query either miss a moved collider or walk its old colliders needlessly.
    #[test]
    fn dynamic_broad_phase_tracks_body_bounds() {
        let mut w = world();
        let all = u32::MAX;
        w.add_body(9, vec![(Shape::Box, Affine::IDENTITY, 0, false, 9, 9)]);
        let rotation = [0.0, 0.0, 0.0, 1.0];
        assert!(w.set_body_pose(9, [40.0, 0.0, 0.0], rotation));
        let far = Aabb {
            min: [39.0, -1.0, -1.0],
            max: [41.0, 1.0, 1.0],
        };
        assert!(w.body_bounds[0].overlaps(&far));
        assert_eq!(
            w.raycast([40.0, 5.0, 0.0], [0.0, -1.0, 0.0], 10.0, all)
                .unwrap()
                .owner,
            9
        );
        assert!(w.check_sphere([40.0, 0.0, 0.0], 0.2, all));
        assert!(
            w.overlap_sphere([40.0, 0.0, 0.0], 0.2, all)
                .iter()
                .any(|o| o.owner == 9)
        );
        assert_eq!(
            w.sphere_cast([40.0, 3.0, 0.0], 0.2, [0.0, -1.0, 0.0], 5.0, all)
                .unwrap()
                .owner,
            9
        );

        assert!(w.set_body_pose(9, [-40.0, 0.0, 0.0], rotation));
        assert!(!w.body_bounds[0].overlaps(&far));
        assert!(
            w.raycast([40.0, 5.0, 0.0], [0.0, -1.0, 0.0], 10.0, all)
                .is_none()
        );

        assert!(w.set_body_transform(9, [40.0, 0.0, 0.0], rotation, Some([4.0, 1.0, 1.0])));
        assert!(w.body_bounds[0].max[0] > 41.5);
        assert_eq!(
            w.raycast([41.5, 5.0, 0.0], [0.0, -1.0, 0.0], 10.0, all)
                .unwrap()
                .owner,
            9
        );
    }

    /// A chamber leaf's broad-phase box starts as its whole closed-to-open sweep and shrinks to
    /// the baked pose once the animation applies; queries must follow it in both states.
    #[test]
    fn body_panel_bounds_follow_baked_progress() {
        let mut w = world();
        let all = u32::MAX;
        let mut leaf = ColliderPlacement::from((Shape::Box, Affine::IDENTITY, 0, false, 40, 40));
        leaf.panel_motions
            .push(PanelMotion::sliding([0.0, 0.0, 4.0], [0.0; 3]));
        w.add_body_with_metadata(40, std::iter::once(leaf));
        assert!(w.set_body_pose(40, [30.0, 5.0, 0.0], [0.0, 0.0, 0.0, 1.0]));
        w.register_body_panels(40);
        let swept = w.body_bounds[0];
        assert!(swept.min[2] < 1.0 && swept.max[2] > 3.0);
        assert_eq!(
            w.raycast([30.0, 5.0, -2.0], [0.0, 0.0, 1.0], 10.0, all)
                .unwrap()
                .owner,
            40
        );

        w.set_group_progress(40, 1.0);
        let open = w.body_bounds[0];
        assert!(open.min[2] > swept.min[2] + 3.0);
        assert_eq!(
            w.raycast([30.0, 5.0, 8.0], [0.0, 0.0, -1.0], 10.0, all)
                .unwrap()
                .owner,
            40
        );
        assert!(
            w.raycast([30.0, 5.0, 0.5], [0.0, 0.0, -1.0], 10.0, all)
                .is_none()
        );
    }

    #[test]
    fn explicit_panel_pose_updates_static_queries_beyond_original_sweep() {
        let mut leaf = ColliderPlacement::from((Shape::Box, Affine::IDENTITY, 0, false, 40, 40));
        leaf.path = "Door/Leaf/Collider".into();
        leaf.panel_motions
            .push(PanelMotion::sliding([0.0, 0.0, 1.0], [0.0; 3]));
        let layers = Layers {
            names: vec!["test".into()],
            collision_matrix: vec![1],
        };
        let mut w = PhysicsWorld::from_placements(layers, vec![], [leaf]);
        w.register_group_panels(40);
        assert!(
            w.raycast([0.0, 0.0, -2.0], [0.0, 0.0, 1.0], 4.0, u32::MAX)
                .is_some()
        );
        assert!(w.set_group_panel_affines(
            40,
            &[("Door/Leaf".into(), Affine::translation([8.0, 0.0, 0.0]))]
        ));
        assert!(
            w.raycast([0.0, 0.0, -2.0], [0.0, 0.0, 1.0], 4.0, u32::MAX)
                .is_none()
        );
        assert!(
            w.raycast([8.0, 0.0, -2.0], [0.0, 0.0, 1.0], 4.0, u32::MAX)
                .is_some()
        );
        assert!(w.set_group_panel_affines(40, &[("Door/Leaf".into(), Affine::IDENTITY)]));
        assert!(
            w.raycast([0.0, 0.0, -2.0], [0.0, 0.0, 1.0], 4.0, u32::MAX)
                .is_some()
        );
    }

    #[test]
    fn explicit_panel_rotation_changes_collisions() {
        let mut leaf = ColliderPlacement::from((
            Shape::Box,
            Affine::scaling([2.0, 1.0, 0.2]),
            0,
            false,
            40,
            40,
        ));
        leaf.path = "Door/Leaf/Collider".into();
        leaf.panel_motions
            .push(PanelMotion::sliding([0.0, 0.0, 1.0], [0.0; 3]));
        let layers = Layers {
            names: vec!["test".into()],
            collision_matrix: vec![1],
        };
        let mut w = PhysicsWorld::from_placements(layers, vec![], [leaf]);
        w.register_group_panels(40);
        assert!(w.check_sphere([0.8, 0.0, 0.0], 0.05, u32::MAX));
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let rotation = Affine::from_pose([0.0; 3], [0.0, s, 0.0, s]);
        assert!(w.set_group_panel_affines(40, &[("Door/Leaf".into(), rotation)]));
        assert!(!w.check_sphere([0.8, 0.0, 0.0], 0.05, u32::MAX));
        assert!(w.check_sphere([0.0, 0.0, 0.8], 0.05, u32::MAX));
    }

    #[test]
    fn sphere_contacts_stops_before_dynamic_bodies() {
        let mut w = world();
        w.add_body(9, vec![(Shape::Box, Affine::IDENTITY, 0, false, 9, 9)]);
        let mut visits = 0;
        w.sphere_contacts([0.0, 0.3, 0.0], 0.36, u32::MAX.into(), |_, _, _, _| {
            visits += 1;
            false
        });
        assert_eq!(visits, 1);
    }

    #[test]
    fn spheres() {
        let w = world();
        let all = u32::MAX;
        assert!(w.check_sphere([0.0, 0.3, 0.0], 0.36, all));
        assert!(!w.check_sphere([0.0, 1.0, 0.0], 0.36, all));
        assert!(w.check_sphere([5.0, 2.2, 0.0], 0.36, all));
        let hit = w
            .sphere_cast([0.0, 2.0, 0.0], 0.36, [0.0, -1.0, 0.0], 3.6, all)
            .unwrap();
        assert!((hit.distance - 1.64).abs() < 0.01, "{hit:?}");
        assert!(hit.normal[1] > 0.99);
        // Starting in contact with the floor, it is ignored.
        assert!(
            w.sphere_cast([0.0, 0.3, 0.0], 0.36, [0.0, -1.0, 0.0], 3.0, all)
                .is_none()
        );
    }

    fn box_at(center: Vec3, size: Vec3) -> Affine {
        Affine::translation(center).then(&Affine::from_rows(&[
            size[0], 0.0, 0.0, 0.0, 0.0, size[1], 0.0, 0.0, 0.0, 0.0, size[2], 0.0,
        ]))
    }

    fn corridor_world() -> PhysicsWorld {
        const LAYER_DEFAULT: u8 = 0;
        const LAYER_DOOR: u8 = 1;
        const LAYER_GLASS: u8 = 2;

        let layers = Layers {
            names: vec!["Default".into(), "Door".into(), "Glass".into()],
            collision_matrix: vec![u32::MAX; 3],
        };
        // A 4x4 wall quad at z = 0 facing -z, split into two triangles to verify per-instance
        // deduplication on multi-triangle meshes.
        let quad = TriangleMesh::new(
            vec![
                [-2.0, -2.0, 0.0],
                [-2.0, 2.0, 0.0],
                [2.0, 2.0, 0.0],
                [2.0, -2.0, 0.0],
            ],
            vec![[0, 1, 2], [0, 2, 3]],
        );
        let mut w = PhysicsWorld::new(
            layers,
            vec![quad],
            vec![
                // Window at z = 3.0 (thickness 0.1 -> front at z = 2.95), group 10, owner 1.
                (
                    Shape::Box,
                    box_at([0.0, 1.0, 3.0], [2.0, 2.0, 0.1]),
                    LAYER_GLASS,
                    false,
                    10,
                    1,
                ),
                // Trigger sphere at z = 4.5 (radius 0.4 -> front at z = 4.1), owner 2.
                (
                    Shape::Sphere {
                        center: [0.0, 1.0, 4.5],
                        radius: 0.4,
                    },
                    Affine::IDENTITY,
                    LAYER_GLASS,
                    true,
                    0,
                    2,
                ),
                // Door panel at z = 6.0 (thickness 0.2 -> front at z = 5.9), group 20, owner 3.
                (
                    Shape::Box,
                    box_at([0.0, 1.0, 6.0], [2.0, 2.0, 0.2]),
                    LAYER_DOOR,
                    false,
                    20,
                    3,
                ),
                // Off-axis pillar at x = 0.45, z = 8.0 (radius 0.2): missed by a center ray, hit
                // by a sphere of radius 0.3 (0.45 < 0.2 + 0.3).
                (
                    Shape::Capsule {
                        a: [0.45, 0.0, 8.0],
                        b: [0.45, 2.0, 8.0],
                        radius: 0.2,
                    },
                    Affine::IDENTITY,
                    LAYER_DEFAULT,
                    false,
                    0,
                    4,
                ),
                // Two-triangle mesh wall at z = 10.0 facing -z, owner 5.
                (
                    Shape::Mesh(0),
                    Affine::translation([0.0, 1.0, 10.0]),
                    LAYER_DEFAULT,
                    false,
                    0,
                    5,
                ),
            ],
        );
        // Moving body (e.g. elevator door/chamber) in group 30, owner 6, initially at z = 7.0.
        w.add_body(
            1,
            vec![(
                Shape::Box,
                box_at([0.0, 0.0, 0.0], [2.0, 2.0, 0.2]),
                LAYER_DOOR,
                false,
                30,
                6,
            )],
        );
        assert!(w.set_body_pose(1, [0.0, 1.0, 7.0], [0.0, 0.0, 0.0, 1.0]));
        w
    }

    #[test]
    fn raycast_all_and_sphere_cast_all_order_and_filter() {
        let mut w = corridor_world();
        let all = w.layers().mask(&["Default", "Door", "Glass"]);
        let solid = Filter::solid(all);
        let door_glass = w.layers().mask(&["Door", "Glass"]);

        // Center ray hits window (2.95), trigger (4.1), door (5.9), body (6.9), mesh wall (10.0),
        // skipping the off-axis capsule at x = 0.45.
        let rays = w.raycast_all([0.0, 1.0, 0.0], [0.0, 0.0, 1.0], 20.0, all);
        let owners: Vec<u32> = rays.iter().map(|h| h.owner).collect();
        assert_eq!(owners, vec![1, 2, 3, 6, 5]);
        assert!((rays[0].distance - 2.95).abs() < 1e-4);
        assert!((rays[1].distance - 4.1).abs() < 1e-4);
        assert!((rays[2].distance - 5.9).abs() < 1e-4);
        assert!((rays[3].distance - 6.9).abs() < 1e-4);
        assert!((rays[4].distance - 10.0).abs() < 1e-4);

        // Sphere of radius 0.3 hits all of the above plus the off-axis capsule at x = 0.45, z = 8.0
        // (entry at 8.0 - sqrt(0.5^2 - 0.45^2)), and still reports the 2-triangle mesh once.
        let hits = w.sphere_cast_all([0.0, 1.0, 0.0], 0.3, [0.0, 0.0, 1.0], 20.0, all);
        let hit_owners: Vec<u32> = hits.iter().map(|h| h.owner).collect();
        assert_eq!(hit_owners, vec![1, 2, 3, 6, 4, 5]);
        assert!(
            hits.windows(2)
                .all(|pair| pair[0].distance <= pair[1].distance)
        );
        assert!((hits[0].distance - 2.65).abs() < 1e-4);
        assert!((hits[1].distance - 3.8).abs() < 1e-4);
        assert!((hits[2].distance - 5.6).abs() < 1e-4);
        assert!((hits[3].distance - 6.6).abs() < 1e-4);
        let expected_pillar = 8.0 - (0.5f32 * 0.5 - 0.45 * 0.45).sqrt();
        assert!((hits[4].distance - expected_pillar).abs() < 1e-4);
        assert!((hits[5].distance - 9.7).abs() < 1e-4);

        // `Filter::solid` skips triggers; layer masks and `max` distance filter as expected.
        let solid_owners: Vec<u32> = w
            .sphere_cast_all([0.0, 1.0, 0.0], 0.3, [0.0, 0.0, 1.0], 20.0, solid)
            .into_iter()
            .map(|h| h.owner)
            .collect();
        assert_eq!(solid_owners, vec![1, 3, 6, 4, 5]);

        let dg_owners: Vec<u32> = w
            .sphere_cast_all(
                [0.0, 1.0, 0.0],
                0.3,
                [0.0, 0.0, 1.0],
                6.0,
                Filter::solid(door_glass),
            )
            .into_iter()
            .map(|h| h.owner)
            .collect();
        assert_eq!(dg_owners, vec![1, 3]);

        // Disabling window (10) and door (20) groups skips them; moving the body re-orders it.
        w.set_group_enabled(10, false);
        w.set_group_enabled(20, false);
        assert!(w.set_body_pose(1, [0.0, 1.0, 9.0], [0.0, 0.0, 0.0, 1.0]));
        let after: Vec<(u32, u32)> = w
            .sphere_cast_all([0.0, 1.0, 0.0], 0.3, [0.0, 0.0, 1.0], 20.0, solid)
            .into_iter()
            .map(|h| (h.owner, h.group))
            .collect();
        assert_eq!(after, vec![(4, 0), (6, 30), (5, 0)]);

        // Disabling the dynamic body's group skips it too; re-enabling restores the window.
        w.set_group_enabled(30, false);
        w.set_group_enabled(10, true);
        let restored: Vec<u32> = w
            .raycast_all([0.0, 1.0, 0.0], [0.0, 0.0, 1.0], 20.0, solid)
            .into_iter()
            .map(|h| h.owner)
            .collect();
        assert_eq!(restored, vec![1, 5]);

        // Degenerate inputs.
        assert!(
            w.sphere_cast_all([0.0, 1.0, 0.0], 0.3, [0.0; 3], 20.0, all)
                .is_empty()
        );
        assert!(
            w.sphere_cast_all([0.0, 1.0, 0.0], 0.3, [0.0, 0.0, 1.0], -1.0, all)
                .is_empty()
        );
        assert_eq!(
            w.sphere_cast_all([0.0, 1.0, 0.0], 0.0, [0.0, 0.0, 1.0], 20.0, solid),
            w.raycast_all([0.0, 1.0, 0.0], [0.0, 0.0, 1.0], 20.0, solid)
        );
    }

    #[test]
    fn sphere_cast_all_reports_initial_overlap_at_zero() {
        let w = corridor_world();
        let solid = Filter::solid(w.layers().mask(&["Default", "Door", "Glass"]));

        // Origin at z = 2.6 with radius = 0.5 overlaps the window at z = [2.95, 3.05] (dist 0.35).
        // `sphere_cast` ignores the initial overlap and hits the door at z = 5.9 (5.9 - 0.5 = 5.4 -> d = 2.8).
        let single = w
            .sphere_cast([0.0, 1.0, 2.6], 0.5, [0.0, 0.0, 1.0], 10.0, solid)
            .unwrap();
        assert_eq!(single.owner, 3);
        assert!((single.distance - 2.8).abs() < 1e-4);

        // `sphere_cast_all` includes the initially overlapped window at distance 0 with normal -dir,
        // followed by the downstream hits in ascending distance order.
        let all = w.sphere_cast_all([0.0, 1.0, 2.6], 0.5, [0.0, 0.0, 1.0], 10.0, solid);
        assert_eq!(all[0].owner, 1);
        assert_eq!(all[0].group, 10);
        assert_eq!(all[0].distance, 0.0);
        assert_eq!(all[0].normal, [0.0, 0.0, -1.0]);
        assert_eq!(all[1].owner, 3);
        assert!((all[1].distance - 2.8).abs() < 1e-4);

        // Starting behind the single-sided mesh wall at z = 10.0 (z = 10.2, facing -z) and casting
        // away in +z does not falsely report the mesh's back face.
        let behind = w.sphere_cast_all([0.0, 1.0, 10.2], 0.3, [0.0, 0.0, 1.0], 5.0, solid);
        assert!(behind.is_empty(), "{behind:?}");
    }

    #[test]
    fn sphere_overlap_normal_reports_the_surface_normal() {
        let w = corridor_world();
        let solid = Filter::solid(w.layers().mask(&["Default", "Door", "Glass"]));
        // The window's front face (z = 2.95) overlaps a 0.5 sphere at z = 2.6:
        // the deepest surface normal points back at the sphere center.
        assert_eq!(
            w.sphere_overlap_normal([0.0, 1.0, 2.6], 0.5, solid),
            Some([0.0, 0.0, -1.0])
        );
        // No overlap just outside the sphere's reach.
        assert_eq!(w.sphere_overlap_normal([0.0, 1.0, 2.3], 0.5, solid), None);

        // Only accepted surfaces take part in the selection: a deeper walkable
        // floor must not mask a shallower wall, and separating motion over that
        // wall is not opposing. Centre (0.5, 0.2, 0), radius 0.3 overlaps the
        // floor (top y = 0, depth 0.1, normal +y) and the wall (front x = 0.75,
        // depth 0.05, normal -x).
        let floor_and_wall = PhysicsWorld::new(
            Layers {
                names: vec!["Default".into()],
                collision_matrix: vec![1],
            },
            Vec::new(),
            vec![
                (
                    Shape::Box,
                    box_at([0.0, -0.5, 0.0], [4.0, 1.0, 4.0]),
                    0,
                    false,
                    0,
                    0,
                ),
                (
                    Shape::Box,
                    box_at([0.8, 0.55, 0.0], [0.1, 1.1, 4.0]),
                    0,
                    false,
                    0,
                    0,
                ),
            ],
        );
        let solid = Filter::solid(floor_and_wall.layers().mask(&["Default"]));
        let floor = floor_and_wall
            .sphere_overlap_normal([0.5, 0.2, 0.0], 0.3, solid)
            .expect("the deeper floor must be selected without filtering");
        assert!(length(sub(floor, [0.0, 1.0, 0.0])) < 1e-5, "{floor:?}");
        let opposing_non_walkable = |normal: Vec3, dir: Vec3| {
            normal[1] < std::f32::consts::FRAC_1_SQRT_2 && dot(dir, normal) < 0.0
        };
        let wall = floor_and_wall
            .sphere_overlap_normal_matching([0.5, 0.2, 0.0], 0.3, solid, |normal| {
                opposing_non_walkable(normal, [1.0, 0.0, 0.0])
            })
            .expect("the filter must select the shallower, opposing wall");
        assert!(length(sub(wall, [-1.0, 0.0, 0.0])) < 1e-5, "{wall:?}");
        assert_eq!(
            floor_and_wall.sphere_overlap_normal_matching([0.5, 0.2, 0.0], 0.3, solid, |normal| {
                opposing_non_walkable(normal, [-1.0, 0.0, 0.0])
            }),
            None
        );
    }

    /// A sphere thinner than 5 cm must still be swept: `Physics.SphereCast(0.025)` (SCP-173's
    /// teleport pilot) and `SphereCast(0.0467)` (SCP-018) are real callers. Before the fix this
    /// silently degraded to a center ray, delaying the hit by up to the radius and losing
    /// off-axis contacts, while `SphereCastAll` kept sweeping at the very same radius.
    #[test]
    fn sphere_cast_sweeps_radii_below_005_meters() {
        let w = corridor_world();
        let all = Filter::solid(w.layers().mask(&["Default", "Door", "Glass"]));
        let default = Filter::solid(w.layers().mask(&["Default"]));

        // The window's front face is at z = 2.95: the center ray reaches it at 0.06, the sphere
        // at 0.06 - radius. 0.05 is the old threshold, so the two sides must meet continuously.
        let small = w
            .sphere_cast([0.0, 1.0, 2.89], 0.049, [0.0, 0.0, 1.0], 5.0, all)
            .expect("a 0.049 m sphere near the window");
        assert!(
            (small.distance - 0.011).abs() < 1e-4,
            "0.049 m sphere hit at {}, expected 0.011",
            small.distance
        );
        let at_threshold = w
            .sphere_cast([0.0, 1.0, 2.89], 0.05, [0.0, 0.0, 1.0], 5.0, all)
            .expect("a 0.05 m sphere near the window");
        assert!((at_threshold.distance - 0.01).abs() < 1e-4);
        let swept_all = w.sphere_cast_all([0.0, 1.0, 2.89], 0.049, [0.0, 0.0, 1.0], 5.0, all);
        assert_eq!(swept_all.first().map(|h| h.owner), Some(1));
        assert!((swept_all[0].distance - 0.011).abs() < 1e-4);

        // The off-axis pillar (x = 0.45, radius 0.2) is missed by a center ray at x = 0.23 but
        // touched by a 0.049 m sphere at 8 - sqrt(0.249^2 - 0.22^2).
        assert!(
            w.raycast([0.23, 1.0, 0.0], [0.0, 0.0, 1.0], 9.0, default)
                .is_none(),
            "the control ray must miss the pillar"
        );
        let pillar = w
            .sphere_cast([0.23, 1.0, 0.0], 0.049, [0.0, 0.0, 1.0], 9.0, default)
            .expect("a small sphere must still catch the off-axis pillar");
        let expected = 8.0 - (0.249f32 * 0.249 - 0.22 * 0.22).sqrt();
        assert!(
            (pillar.distance - expected).abs() < 1e-3,
            "off-axis hit at {}, expected {expected}",
            pillar.distance
        );
    }

    /// The per-triangle AABB prefilter must stay conservative for thin spheres: face hits,
    /// off-edge capsule hits and initial overlaps all live at the edge of the padded box.
    #[test]
    fn mesh_triangle_prefilter_keeps_thin_face_edge_and_initial_contacts() {
        let layers = Layers {
            names: vec!["Default".into()],
            collision_matrix: vec![1],
        };
        let quad = TriangleMesh::new(
            vec![
                [-1.0, -1.0, 0.0],
                [-1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.0, -1.0, 0.0],
            ],
            vec![[0, 1, 2], [0, 2, 3]],
        );
        let w = PhysicsWorld::new(
            layers,
            vec![quad],
            vec![(
                Shape::Mesh(0),
                Affine::translation([0.0, 0.0, 10.0]),
                0,
                false,
                1,
                1,
            )],
        );
        let radius = 0.049;
        let dir = [0.0, 0.0, 1.0];
        let face = w
            .sphere_cast([0.0, 0.0, 9.0], radius, dir, 3.0, 1)
            .expect("a thin sphere must hit the mesh face");
        assert!((face.distance - (1.0 - radius)).abs() < 1e-4, "{face:?}");

        // The centre ray passes just outside the quad; only the sphere's edge capsule reaches it.
        let offset = 0.04;
        let edge = w
            .sphere_cast([1.0 + offset, 0.0, 9.0], radius, dir, 3.0, 1)
            .expect("a thin sphere must hit the quad's edge");
        let expected = 1.0 - (radius * radius - offset * offset).sqrt();
        assert!((edge.distance - expected).abs() < 1e-3, "{edge:?}");

        // Starting already inside the padded triangle: `SphereCast` ignores it, `SphereCastAll`
        // reports distance zero with the normal facing back along the sweep.
        assert!(
            w.sphere_cast([0.0, 0.0, 9.97], radius, dir, 3.0, 1)
                .is_none()
        );
        let overlaps = w.sphere_cast_all([0.0, 0.0, 9.97], radius, dir, 3.0, 1);
        assert_eq!(overlaps.len(), 1, "{overlaps:?}");
        assert_eq!(overlaps[0].distance, 0.0);
        assert_eq!(overlaps[0].normal, [0.0, 0.0, -1.0]);
    }

    #[test]
    fn overlap_sphere_deduplicates_and_filters() {
        let mut w = corridor_world();
        let all = w.layers().mask(&["Default", "Door", "Glass"]);
        let solid = Filter::solid(all);
        let door_only = w.layers().mask(&["Door"]);

        // Sphere centered at z = 6.5 with radius = 4.0 reaches:
        // window (z = 3.05, d = 3.45), trigger (z = 4.5, d = 2.0), door (z = 6.0, d = 0.4),
        // dynamic body (z = 7.0, d = 0.4), pillar (x = 0.45, z = 8.0), and 2-triangle mesh (z = 10.0, d = 3.5).
        let hits = w.overlap_sphere([0.0, 1.0, 6.5], 4.0, all);
        let owners: Vec<u32> = hits.iter().map(|o| o.owner).collect();
        assert_eq!(owners, vec![1, 2, 3, 4, 5, 6]);
        for o in &hits {
            let inst = w.instance(o.instance).unwrap();
            assert_eq!(
                (o.layer, o.group, o.owner),
                (inst.layer, inst.group, inst.owner)
            );
        }

        // Solid filter excludes the trigger (owner 2).
        let solid_owners: Vec<u32> = w
            .overlap_sphere([0.0, 1.0, 6.5], 4.0, solid)
            .into_iter()
            .map(|o| o.owner)
            .collect();
        assert_eq!(solid_owners, vec![1, 3, 4, 5, 6]);

        // Layer mask `Door` keeps only the static door (group 20) and dynamic body (group 30);
        // disabling group 20 and moving the body out of range leaves none.
        let doors: Vec<u32> = w
            .overlap_sphere([0.0, 1.0, 6.5], 4.0, door_only)
            .into_iter()
            .map(|o| o.group)
            .collect();
        assert_eq!(doors, vec![20, 30]);

        w.set_group_enabled(20, false);
        assert!(w.set_body_pose(1, [0.0, 1.0, 20.0], [0.0, 0.0, 0.0, 1.0]));
        assert!(w.overlap_sphere([0.0, 1.0, 6.5], 4.0, door_only).is_empty());
        assert!(w.overlap_sphere([0.0, 1.0, 6.5], -0.1, all).is_empty());
    }

    #[test]
    fn multi_node_bvh_and_grazing_geometry() {
        const LAYER_DEFAULT: u8 = 0;
        let layers = Layers {
            names: vec!["Default".into()],
            collision_matrix: vec![1],
        };
        let quad = TriangleMesh::new(
            vec![
                [-1.0, -1.0, 0.0],
                [-1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.0, -1.0, 0.0],
            ],
            vec![[0, 1, 2], [0, 2, 3]],
        );
        // 24 panes along +z (exceeding `LEAF_SIZE = 8` so the TLAS splits across multiple levels),
        // ending with a mirrored mesh (`scale_x = -1`, `determinant < 0`) at z = 25.0.
        let mut placed: Vec<Placement> = (1..=24)
            .map(|i| {
                (
                    Shape::Box,
                    box_at([0.0, 0.0, i as f32], [2.0, 2.0, 0.1]),
                    LAYER_DEFAULT,
                    false,
                    i,
                    i,
                )
            })
            .collect();
        let mirrored = Affine::translation([0.0, 0.0, 25.0]).then(&Affine::from_rows(&[
            -1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0,
        ]));
        placed.push((Shape::Mesh(0), mirrored, LAYER_DEFAULT, false, 25, 25));
        // Off-axis box at x in [0.2, 2.2], z in [26.0, 28.0]: grazed on its vertical x = 0.2 edge
        // by a radius 0.5 sphere along x = 0, y = 0.
        placed.push((
            Shape::Box,
            box_at([1.2, 0.0, 27.0], [2.0, 2.0, 2.0]),
            LAYER_DEFAULT,
            false,
            26,
            26,
        ));
        let mut w = PhysicsWorld::new(layers, vec![quad], placed);
        w.set_group_enabled(12, false);

        let hits = w.sphere_cast_all([0.0; 3], 0.5, [0.0, 0.0, 1.0], 30.0, 1);
        let expected_groups: Vec<u32> = (1..=26).filter(|&g| g != 12).collect();
        let got_groups: Vec<u32> = hits.iter().map(|h| h.group).collect();
        assert_eq!(got_groups, expected_groups);
        assert!(
            hits.windows(2)
                .all(|pair| pair[0].distance < pair[1].distance)
        );

        // Mirrored mesh at z = 25.0 hit at 24.5 with front normal -z.
        let mesh_hit = hits.iter().find(|h| h.group == 25).unwrap();
        assert!((mesh_hit.distance - 24.5).abs() < 1e-4);
        assert!((mesh_hit.normal[2] + 1.0).abs() < 1e-4);

        // Grazing box edge at x = 0.2, z = 26.0 hit at 26.0 - sqrt(0.5^2 - 0.2^2).
        let edge_hit = hits.last().unwrap();
        let expected_edge = 26.0 - (0.5f32 * 0.5 - 0.2 * 0.2).sqrt();
        assert!((edge_hit.distance - expected_edge).abs() < 1e-4);
        assert!((edge_hit.point[0] - 0.2).abs() < 1e-4 && (edge_hit.point[2] - 26.0).abs() < 1e-4);

        // `overlap_sphere` across internal BVH splits.
        let mut overlapped: Vec<u32> = w
            .overlap_sphere([0.0, 0.0, 12.0], 2.1, 1)
            .into_iter()
            .map(|o| o.group)
            .collect();
        overlapped.sort_unstable();
        assert_eq!(overlapped, vec![10, 11, 13, 14]);
    }
}
