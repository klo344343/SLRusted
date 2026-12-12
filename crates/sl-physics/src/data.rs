//! `colliders.json` (from `tools/asset-extract`): collider data per prefab, turned into meshes
//! and placed where the map generator put the prefabs.

use std::collections::HashMap;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;

use crate::dynamics::{Dynamics, Material, RigidBodyData};
use crate::math::{Affine, Vec3, add, cross, dot, normalized, scale, sub};
use crate::{ColliderPlacement, Layers, PhysicsWorld, Shape, TriangleMesh};

/// Heightmap samples per terrain triangle edge (the surface terrain is 1025² at 14 cm).
const TERRAIN_STEP: usize = 8;
/// `TerrainData.kMaxHeight`.
pub(crate) const TERRAIN_MAX_HEIGHT: f32 = 32766.0;

#[derive(Debug, thiserror::Error)]
pub enum DataError {
    #[error("{0}: {1}")]
    Io(String, std::io::Error),
    #[error("{0}: {1}")]
    Json(String, serde_json::Error),
    #[error("{0}")]
    Invalid(String),
}

#[derive(Clone, Debug, Deserialize)]
pub struct MeshData {
    pub vertices: String,
    pub indices: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TerrainData {
    pub resolution: usize,
    pub scale: [f32; 3],
    pub heights: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "shape", rename_all = "lowercase")]
pub enum ShapeData {
    Box {
        center: Vec3,
        size: Vec3,
    },
    Sphere {
        center: Vec3,
        radius: f32,
    },
    Capsule {
        center: Vec3,
        radius: f32,
        height: f32,
        direction: u8,
    },
    Mesh {
        mesh: usize,
        #[serde(default)]
        convex: bool,
    },
    Terrain {
        terrain: usize,
    },
}

#[derive(Clone, Debug, Deserialize)]
pub struct ColliderData {
    pub layer: u8,
    #[serde(default)]
    pub trigger: bool,
    /// An enabled `PitKiller` on this trigger's GameObject.
    #[serde(default)]
    pub pit_killer: bool,
    /// GameObject to prefab root, 3x4 rows.
    pub matrix: [f32; 12],
    /// The closest `NetworkIdentity` above the collider (hierarchy path).
    pub identity: Option<String>,
    /// Asset file and component path ID of the closest `NetworkIdentity`.
    #[serde(default)]
    pub identity_source: Option<String>,
    pub path: String,
    #[serde(default)]
    pub material: Material,
    /// A collider on an attachment exists when at least one bit of each ancestor mask is set.
    #[serde(default)]
    pub attachments: Vec<u32>,
    /// `WallableSmallNodeRoomConnector` wall panel ("forward"/"back"): inactive in the prefab,
    /// enabled by `ServerDetectWalls` when its raycast finds no wall. Grouped by the door's net id.
    #[serde(default)]
    pub wall_panel: Option<String>,
    /// Collider is driven by a runtime animation rather than baked into the room. The value names
    /// the animator (`"chopper"`); the server skips such colliders in static placement when the
    /// animation file is available and registers them as a moving body instead.
    #[serde(default)]
    pub animated: Option<String>,
    #[serde(flatten)]
    pub shape: ShapeData,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ColliderFile {
    pub layers: Vec<String>,
    pub collision_matrix: Vec<u32>,
    pub meshes: Vec<MeshData>,
    pub terrains: Vec<TerrainData>,
    /// By "room:<mapgen room key>" and "connector:<prefab name>".
    pub prefabs: HashMap<String, Vec<ColliderData>>,
    /// `WallableSmallNodeRoomConnector` raycast origins per connector prefab (local space).
    #[serde(default)]
    pub connector_walls: HashMap<String, ConnectorWallData>,
    /// Unity's built-in primitive meshes by `PrimitiveType` name, as indices into `meshes`
    /// (`PrimitiveObjectToy.SetPrimitive` assigns them at runtime).
    #[serde(default)]
    pub primitive_meshes: HashMap<String, usize>,
    #[serde(default)]
    pub dynamics: Option<DynamicsData>,
}

/// `WallableSmallNodeRoomConnector._forwardWallRaycastOrigin` / `_backWallRaycastOrigin`.
#[derive(Clone, Debug, Deserialize)]
pub struct ConnectorWallData {
    pub forward_origin: Vec3,
    pub back_origin: Vec3,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DynamicsData {
    pub gravity: Vec3,
    pub fixed_step: f64,
    pub pickups: HashMap<u32, RigidBodyData>,
    #[serde(default)]
    pub variants: HashMap<i32, u32>,
    #[serde(default)]
    pub contact_settings: Option<ContactSettings>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct ContactSettings {
    pub bounce_threshold: f32,
    pub contact_offset: f32,
    pub max_depenetration_velocity: f32,
    pub max_angular_speed: f32,
    pub sleep_energy_threshold: f32,
    pub solver_iterations: u32,
    pub solver_velocity_iterations: u32,
    #[serde(default)]
    pub friction_type: Option<u8>,
    #[serde(default)]
    pub improved_patch_friction: bool,
}

impl ColliderFile {
    /// Old exports contain no PitKiller markers.
    pub fn has_pit_killer_metadata(&self) -> bool {
        self.prefabs
            .values()
            .flatten()
            .any(|collider| collider.pit_killer)
    }

    pub fn load(path: &Path) -> Result<Self, DataError> {
        let name = path.display().to_string();
        // Streamed: the file is not held in memory as a whole.
        let file = std::fs::File::open(path).map_err(|e| DataError::Io(name.clone(), e))?;
        serde_json::from_reader(std::io::BufReader::new(file)).map_err(|e| DataError::Json(name, e))
    }
}

pub(crate) fn decode(b64: &str) -> Result<Vec<u8>, DataError> {
    STANDARD
        .decode(b64)
        .map_err(|e| DataError::Invalid(format!("base64: {e}")))
}

pub(crate) fn mesh_from_data(m: &MeshData) -> Result<TriangleMesh, DataError> {
    let v = decode(&m.vertices)?;
    let i = decode(&m.indices)?;
    let floats: Vec<f32> = v
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let vertices: Vec<Vec3> = floats
        .as_chunks::<3>()
        .0
        .iter()
        .map(|c| [c[0], c[1], c[2]])
        .collect();
    let indices: Vec<u32> = i
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let triangles = indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| [t[0], t[1], t[2]])
        .collect();
    Ok(TriangleMesh::new(vertices, triangles))
}

/// Triangles wound so that their front faces away from `inside(point)`.
fn outward(
    vertices: Vec<Vec3>,
    triangles: Vec<[u32; 3]>,
    inside: impl Fn(Vec3) -> Vec3,
) -> TriangleMesh {
    let triangles = triangles
        .into_iter()
        .map(|[a, b, c]| {
            let (pa, pb, pc) = (
                vertices[a as usize],
                vertices[b as usize],
                vertices[c as usize],
            );
            let centroid = scale(add(add(pa, pb), pc), 1.0 / 3.0);
            let n = cross(sub(pb, pa), sub(pc, pa));
            if dot(n, sub(centroid, inside(centroid))) < 0.0 {
                [a, c, b]
            } else {
                [a, b, c]
            }
        })
        .collect();
    TriangleMesh::new(vertices, triangles)
}

fn terrain_mesh(t: &TerrainData) -> Result<TriangleMesh, DataError> {
    let raw = decode(&t.heights)?;
    let heights: Vec<i16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    let res = t.resolution;
    if heights.len() < res * res || res < 2 {
        return Err(DataError::Invalid("terrain heightmap too small".into()));
    }
    let mut samples: Vec<usize> = (0..res)
        .step_by(TERRAIN_STEP)
        .chain(std::iter::once(res - 1))
        .collect();
    samples.dedup();
    let n = samples.len();
    let mut vertices = Vec::with_capacity(n * n);
    // heights[z * resolution + x].
    for &z in &samples {
        for &x in &samples {
            let h = heights[z * res + x] as f32 / TERRAIN_MAX_HEIGHT;
            vertices.push([x as f32 * t.scale[0], h * t.scale[1], z as f32 * t.scale[2]]);
        }
    }
    let mut triangles = Vec::with_capacity((n - 1) * (n - 1) * 2);
    for z in 0..n as u32 - 1 {
        for x in 0..n as u32 - 1 {
            let a = z * n as u32 + x;
            let b = a + 1;
            let c = a + n as u32;
            let d = c + 1;
            triangles.push([a, c, b]);
            triangles.push([b, c, d]);
        }
    }
    // Facing up.
    Ok(outward(vertices, triangles, |p| [p[0], p[1] - 1.0, p[2]]))
}

/// The length of a transform's column `i` (the scale along that local axis).
fn axis_scale(m: &Affine, i: usize) -> f32 {
    let c = [m.0[0][i], m.0[1][i], m.0[2][i]];
    dot(c, c).sqrt()
}

/// A box collider's unit cube transform: the GameObject's transform, then the box's center and
/// size.
pub fn box_transform(transform: &Affine, center: Vec3, size: Vec3) -> Affine {
    transform.then(&Affine([
        [size[0].abs(), 0.0, 0.0, center[0]],
        [0.0, size[1].abs(), 0.0, center[1]],
        [0.0, 0.0, size[2].abs(), center[2]],
    ]))
}

pub(crate) fn primitive_geometry(shape: &ShapeData, transform: &Affine) -> Option<(Shape, Affine)> {
    Some(match *shape {
        ShapeData::Box { center, size } => (Shape::Box, box_transform(transform, center, size)),
        ShapeData::Sphere { center, radius } => {
            // SphereCollider uses the largest scale of the three axes.
            let s = (0..3).map(|i| axis_scale(transform, i)).fold(0.0, f32::max);
            (
                Shape::Sphere {
                    center: transform.point(center),
                    radius: radius * s,
                },
                Affine::IDENTITY,
            )
        }
        ShapeData::Capsule {
            center,
            radius,
            height,
            direction,
        } => {
            // CapsuleCollider scales the radius on the two transverse axes and the height along its axis.
            let axis = usize::from(direction).min(2);
            let s = (0..3)
                .filter(|&i| i != axis)
                .map(|i| axis_scale(transform, i))
                .fold(0.0, f32::max);
            let radius = radius * s;
            let half = (height * axis_scale(transform, axis) * 0.5 - radius).max(0.0);
            let mut dir = [0.0; 3];
            dir[axis] = 1.0;
            let center = transform.point(center);
            let offset = scale(normalized(transform.vector(dir)), half);
            (
                Shape::Capsule {
                    a: sub(center, offset),
                    b: add(center, offset),
                    radius,
                },
                Affine::IDENTITY,
            )
        }
        ShapeData::Mesh { .. } | ShapeData::Terrain { .. } => return None,
    })
}

/// The front-face distance to a box, sphere or capsule placed by a current transform.
/// Uses the same primitive geometry as `WorldBuilder` without building a collision world.
pub fn raycast_primitive(
    shape: &ShapeData,
    transform: &Affine,
    origin: Vec3,
    dir: Vec3,
    limit: f32,
) -> Option<f32> {
    let (shape, transform) = primitive_geometry(shape, transform)?;
    crate::ray_primitive(shape, &transform.inverse()?, origin, dir, limit)
        .map(|(distance, _)| distance)
}

/// Whether a sphere overlaps a box, sphere or capsule placed by a current transform
/// (`Physics.OverlapSphere` against one collider).
pub fn sphere_overlaps_primitive(
    shape: &ShapeData,
    transform: &Affine,
    center: Vec3,
    radius: f32,
) -> bool {
    let Some((shape, transform)) = primitive_geometry(shape, transform) else {
        return false;
    };
    let near = |p: Vec3| {
        let d = crate::math::sub(center, p);
        crate::math::dot(d, d) <= radius * radius
    };
    match shape {
        crate::Shape::Box => {
            let Some(inverse) = transform.inverse() else {
                return false;
            };
            let local = inverse.point(center);
            let clamped = local.map(|c| c.clamp(-0.5, 0.5));
            near(transform.point(clamped))
        }
        crate::Shape::Sphere {
            center: c,
            radius: r,
        } => crate::math::length(crate::math::sub(center, c)) <= r + radius,
        crate::Shape::Capsule { a, b, radius: r } => {
            let axis = crate::closest_on_segment(center, a, b);
            crate::math::length(crate::math::sub(center, axis)) <= r + radius
        }
        crate::Shape::Mesh(_) => false,
    }
}

/// A moving body's id, local colliders, and the pose at which it is first registered.
type BodyEntry = (u32, Vec<ColliderPlacement>, (Vec3, [f32; 4]));

/// Builds the collision world from prefabs placed in the world.
pub struct WorldBuilder<'a> {
    data: &'a ColliderFile,
    meshes: Vec<TriangleMesh>,
    /// Shared meshes of `data.meshes`, by index, once built.
    shared: HashMap<usize, u32>,
    terrains: HashMap<usize, u32>,
    placed: Vec<ColliderPlacement>,
    bodies: Vec<BodyEntry>,
    next_pit_killer: usize,
}

impl<'a> WorldBuilder<'a> {
    pub fn new(data: &'a ColliderFile) -> Self {
        Self {
            data,
            meshes: Vec::new(),
            shared: HashMap::new(),
            terrains: HashMap::new(),
            placed: Vec::new(),
            bodies: Vec::new(),
            next_pit_killer: 0,
        }
    }

    /// Places a prefab's colliders at a position and rotation, owned by `owner`. `group` gives
    /// the group of each collider (0 for always on). Returns false for an unknown prefab.
    pub fn add_prefab(
        &mut self,
        key: &str,
        position: Vec3,
        rotation: [f32; 4],
        owner: u32,
        group: impl FnMut(&ColliderData) -> u32,
    ) -> Result<bool, DataError> {
        self.add_prefab_with_panels(key, position, rotation, owner, group, |_| {
            (Vec::new(), [0.0; 3])
        })
    }

    /// Like `add_prefab`, with `panel` giving each collider's `(closed -> open world translation,
    /// authored-pose offset from closed)` for animated door panels (zero for static colliders).
    pub fn add_prefab_with_panels(
        &mut self,
        key: &str,
        position: Vec3,
        rotation: [f32; 4],
        owner: u32,
        group: impl FnMut(&ColliderData) -> u32,
        panel: impl FnMut(&ColliderData) -> (Vec<crate::PanelMotion>, Vec3),
    ) -> Result<bool, DataError> {
        self.add_prefab_with_panels_filtered(key, position, rotation, owner, group, panel, |_| true)
    }

    /// Like `add_prefab_with_panels`, but only keeps the colliders `keep` accepts. Used for a
    /// prefab whose animated colliders are registered as a moving body instead of static geometry.
    #[allow(clippy::too_many_arguments)]
    pub fn add_prefab_with_panels_filtered(
        &mut self,
        key: &str,
        position: Vec3,
        rotation: [f32; 4],
        owner: u32,
        group: impl FnMut(&ColliderData) -> u32,
        panel: impl FnMut(&ColliderData) -> (Vec<crate::PanelMotion>, Vec3),
        keep: impl FnMut(&ColliderData) -> bool,
    ) -> Result<bool, DataError> {
        let root = Affine::from_pose(position, rotation);
        let Some(placed) = self.place(key, &root, owner, group, keep, panel)? else {
            return Ok(false);
        };
        self.placed.extend(placed);
        Ok(true)
    }

    /// Adds a prefab as a moving body (`PhysicsWorld::set_body_pose`), keeping the colliders
    /// `keep` accepts. Returns false for an unknown prefab.
    pub fn add_body(
        &mut self,
        id: u32,
        key: &str,
        owner: u32,
        keep: impl FnMut(&ColliderData) -> bool,
    ) -> Result<bool, DataError> {
        self.add_body_at(
            id,
            key,
            [0.0; 3],
            [0.0, 0.0, 0.0, 1.0],
            owner,
            keep,
            |_| 0,
            |_| (Vec::new(), [0.0; 3]),
        )
    }

    /// Like `add_body`, with `group` and `panel` giving each body-local collider its collision
    /// group and its closed -> open motion. Used for an elevator chamber's inner leaves: they
    /// ride the chamber and animate independently, while the rest of the body stays static.
    pub fn add_body_with_panels(
        &mut self,
        id: u32,
        key: &str,
        owner: u32,
        keep: impl FnMut(&ColliderData) -> bool,
        group: impl FnMut(&ColliderData) -> u32,
        panel: impl FnMut(&ColliderData) -> (Vec<crate::PanelMotion>, Vec3),
    ) -> Result<bool, DataError> {
        self.add_body_at(
            id,
            key,
            [0.0; 3],
            [0.0, 0.0, 0.0, 1.0],
            owner,
            keep,
            group,
            panel,
        )
    }

    /// Adds a body whose local colliders are authored in prefab-root space and whose initial world
    /// pose is `position`/`rotation`. An animation replaces that pose from the first frame on.
    #[allow(clippy::too_many_arguments)]
    pub fn add_body_at(
        &mut self,
        id: u32,
        key: &str,
        position: Vec3,
        rotation: [f32; 4],
        owner: u32,
        keep: impl FnMut(&ColliderData) -> bool,
        group: impl FnMut(&ColliderData) -> u32,
        panel: impl FnMut(&ColliderData) -> (Vec<crate::PanelMotion>, Vec3),
    ) -> Result<bool, DataError> {
        // Local colliders stay in prefab-root space: `PhysicsWorld` applies the body pose once at
        // each tick, so baking it in here would move them twice.
        let Some(placed) = self.place(key, &Affine::IDENTITY, owner, group, keep, panel)? else {
            return Ok(false);
        };
        self.bodies.push((id, placed, (position, rotation)));
        Ok(true)
    }

    /// A prefab's colliders under `root`.
    fn place(
        &mut self,
        key: &str,
        root: &Affine,
        owner: u32,
        mut group: impl FnMut(&ColliderData) -> u32,
        mut keep: impl FnMut(&ColliderData) -> bool,
        mut panel: impl FnMut(&ColliderData) -> (Vec<crate::PanelMotion>, Vec3),
    ) -> Result<Option<Vec<ColliderPlacement>>, DataError> {
        let Some(colliders) = self.data.prefabs.get(key) else {
            return Ok(None);
        };
        let mut out = Vec::new();
        for c in colliders.iter().filter(|c| keep(c)) {
            let transform = root.then(&Affine::from_rows(&c.matrix));
            let (shape, placed) = match &c.shape {
                ShapeData::Mesh { mesh, .. } => {
                    let m = match self.shared.get(mesh) {
                        Some(&m) => m,
                        None => {
                            let data = self.data.meshes.get(*mesh).ok_or_else(|| {
                                DataError::Invalid(format!("mesh {mesh} missing"))
                            })?;
                            let m = self.push(mesh_from_data(data)?);
                            self.shared.insert(*mesh, m);
                            m
                        }
                    };
                    (Shape::Mesh(m), transform)
                }
                ShapeData::Terrain { terrain } => {
                    let m = match self.terrains.get(terrain) {
                        Some(&m) => m,
                        None => {
                            let data = self.data.terrains.get(*terrain).ok_or_else(|| {
                                DataError::Invalid(format!("terrain {terrain} missing"))
                            })?;
                            let m = self.push(terrain_mesh(data)?);
                            self.terrains.insert(*terrain, m);
                            m
                        }
                    };
                    // Terrains ignore rotation and scale.
                    (
                        Shape::Mesh(m),
                        Affine::translation(transform.point([0.0; 3])),
                    )
                }
                primitive => primitive_geometry(primitive, &transform)
                    .ok_or_else(|| DataError::Invalid("unsupported collider primitive".into()))?,
            };
            let (panel_motions, panel_center) = panel(c);
            let pit_killer = (c.trigger && c.pit_killer).then(|| {
                let id = self.next_pit_killer;
                self.next_pit_killer += 1;
                id
            });
            out.push(ColliderPlacement {
                geometry: (shape, placed, c.layer, c.trigger, group(c), owner),
                pit_killer,
                material: c.material,
                convex: matches!(c.shape, ShapeData::Mesh { convex: true, .. }),
                attachments: c.attachments.clone(),
                panel_motions,
                panel_center,
                path: c.path.clone(),
            });
        }
        Ok(Some(out))
    }

    fn push(&mut self, mesh: TriangleMesh) -> u32 {
        self.meshes.push(mesh);
        self.meshes.len() as u32 - 1
    }

    pub fn build(self) -> PhysicsWorld {
        self.finish()
    }

    /// Builds the query world and, when available, its extracted rigid-body world.
    pub fn build_with_dynamics(self) -> Result<PhysicsWorld, DataError> {
        self.build_with_dynamics_executor(None)
    }

    /// Use the caller's persistent executor for every step of the new world.
    pub fn build_with_dynamics_executor(
        mut self,
        executor: Option<&crate::dynamics::PhysicsExecutor>,
    ) -> Result<PhysicsWorld, DataError> {
        let Some(data) = self.data.dynamics.as_ref() else {
            return Ok(self.build());
        };
        let mut pickups = Vec::with_capacity(data.pickups.len());
        for (&asset, &body) in &data.pickups {
            let key = format!("pickup:{asset}");
            if let Some(parts) = self.place(
                &key,
                &Affine::IDENTITY,
                0,
                |_| 0,
                |_| true,
                |_| (Vec::new(), [0.0; 3]),
            )? {
                pickups.push(((asset, None), body, parts));
            }
        }
        for (&item, &asset) in &data.variants {
            let key = format!("pickup-item:{item}");
            if let Some(&body) = data.pickups.get(&asset)
                && let Some(parts) = self.place(
                    &key,
                    &Affine::IDENTITY,
                    0,
                    |_| 0,
                    |_| true,
                    |_| (Vec::new(), [0.0; 3]),
                )?
            {
                pickups.push(((asset, Some(item)), body, parts));
            }
        }
        let terrains: Vec<_> = self
            .terrains
            .iter()
            .map(|(&source, &mesh)| (mesh, &self.data.terrains[source]))
            .collect();
        let mut world = self.finish();
        world.dynamics = Some(Box::new(Dynamics::from_map(
            &world, data, pickups, terrains, executor,
        )?));
        Ok(world)
    }

    fn finish(self) -> PhysicsWorld {
        let layers = Layers {
            names: self.data.layers.clone(),
            collision_matrix: self.data.collision_matrix.clone(),
        };
        let mut world = PhysicsWorld::from_placements(layers, self.meshes, self.placed);
        for (id, placed, (position, rotation)) in self.bodies {
            world.add_body_with_metadata(id, placed);
            world.set_body_pose(id, position, rotation);
        }
        world
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitives_from_data() {
        let file: ColliderFile = serde_json::from_str(
            r#"{"layers": ["Default"], "collision_matrix": [1], "meshes": [], "terrains": [],
                "prefabs": {"room:x": [
                  {"layer": 0, "matrix": [2,0,0,0, 0,2,0,0, 0,0,2,0], "identity": null,
                   "path": "x/c", "shape": "capsule", "center": [0, 0, 0], "radius": 0.25,
                   "height": 1, "direction": 1},
                  {"layer": 0, "matrix": [1,0,0,0, 0,1,0,0, 0,0,1,0], "identity": null,
                   "path": "x/b", "shape": "box", "center": [0, 0, 10], "size": [2, 2, 2]}
                ]}}"#,
        )
        .unwrap();
        let mut b = WorldBuilder::new(&file);
        assert!(
            b.add_prefab("room:x", [0.0, 0.0, 3.0], [0.0, 0.0, 0.0, 1.0], 1, |_| 0)
                .unwrap()
        );
        let world = b.build();
        // Scaled by 2: radius 0.5, height 2 (caps 1 m above and below the center).
        let hit = world
            .raycast([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 10.0, 1)
            .unwrap();
        assert!((hit.distance - 2.5).abs() < 1e-4, "{hit:?}");
        let top = world
            .raycast([0.0, 3.0, 3.0], [0.0, -1.0, 0.0], 10.0, 1)
            .unwrap();
        assert!((top.distance - 2.0).abs() < 1e-4, "{top:?}");
        // The box at z = 13 (center 10 + prefab 3), 2 m wide.
        let far = world
            .raycast([0.0, 0.0, 4.0], [0.0, 0.0, 1.0], 20.0, 1)
            .unwrap();
        assert!((far.distance - 8.0).abs() < 1e-4, "{far:?}");
    }

    #[test]
    fn json_shapes() {
        let c: ColliderData = serde_json::from_str(
            r#"{"layer": 27, "trigger": false, "matrix": [1,0,0,0, 0,1,0,0, 0,0,1,0],
                "identity": "Door", "path": "Door/Panel", "shape": "box",
                "center": [0, 1, 0], "size": [1, 2, 0.1]}"#,
        )
        .unwrap();
        assert!(matches!(c.shape, ShapeData::Box { .. }));
        assert_eq!(c.identity.as_deref(), Some("Door"));
    }
}
