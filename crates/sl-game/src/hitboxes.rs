//! `CharacterModel` hitboxes (`HitboxIdentity`), posed in the model's coordinate system and
//! turned with the player's model root.

use std::collections::HashMap;

use serde::Deserialize;
use sl_physics::PhysicsWorld;
use sl_physics::data::{ColliderData, ColliderFile, ShapeData, WorldBuilder, raycast_primitive};
use sl_physics::math::Affine;

use crate::geometry::{Vec3, add, length, multiply, rotate, scale, sub};

pub mod locomotion;

/// A role's model as `roles.json` has it (`movement.model`).
#[derive(Clone, Debug, Deserialize)]
pub struct ModelData {
    #[serde(default)]
    pub prefab: String,
    /// The model root under the player (`CharacterModel.Setup` keeps the template's pose).
    pub local_position: Vec3,
    pub local_rotation: [f32; 4],
    pub colliders: Vec<HitboxColliderData>,
}

/// A collider of a hitbox, from the model root (3x4 rows).
#[derive(Clone, Debug, Deserialize)]
pub struct HitboxColliderData {
    /// The index in `CharacterModel.Hitboxes`.
    pub hitbox: usize,
    /// `HitboxType`.
    #[serde(rename = "type")]
    pub kind: u8,
    pub matrix: [f32; 12],
    #[serde(flatten)]
    pub shape: ShapeData,
}

/// What a ray hit of a model.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelHit {
    pub distance: f32,
    /// The index in `CharacterModel.Hitboxes`.
    pub index: u8,
    /// `HitboxType`.
    pub kind: u8,
}

/// A role's hitboxes in model space.
#[derive(Clone, Debug)]
pub struct ModelHitboxes {
    world: PhysicsWorld,
    local_position: Vec3,
    local_rotation: [f32; 4],
    kinds: HashMap<usize, u8>,
    colliders: Vec<HitboxColliderData>,
    prefab: String,
}

/// The rotation of a player turned `yaw` degrees (`Quaternion.Euler(0, yaw, 0)`).
fn yaw_rotation(yaw: f32) -> [f32; 4] {
    let half = yaw.to_radians() / 2.0;
    [0.0, half.sin(), 0.0, half.cos()]
}

fn conjugate(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

impl ModelHitboxes {
    /// `None` for a model without hitbox colliders.
    pub fn new(data: &ModelData) -> Option<Self> {
        if data.colliders.is_empty() {
            return None;
        }
        let mut prefabs: HashMap<String, Vec<ColliderData>> = HashMap::new();
        let mut kinds = HashMap::new();
        for c in &data.colliders {
            kinds.insert(c.hitbox, c.kind);
            prefabs
                .entry(c.hitbox.to_string())
                .or_default()
                .push(ColliderData {
                    material: Default::default(),
                    attachments: Vec::new(),
                    wall_panel: None,
                    animated: None,
                    layer: 0,
                    trigger: false,
                    pit_killer: false,
                    matrix: c.matrix,
                    identity: None,
                    identity_source: None,
                    path: String::new(),
                    shape: c.shape.clone(),
                });
        }
        let file = ColliderFile {
            dynamics: None,
            layers: vec!["Hitbox".into()],
            collision_matrix: vec![1],
            meshes: Vec::new(),
            terrains: Vec::new(),
            prefabs,
            connector_walls: HashMap::new(),
            primitive_meshes: HashMap::new(),
        };
        let mut builder = WorldBuilder::new(&file);
        for &index in kinds.keys() {
            // The owner is the hitbox index + 1.
            builder
                .add_prefab(
                    &index.to_string(),
                    [0.0; 3],
                    [0.0, 0.0, 0.0, 1.0],
                    index as u32 + 1,
                    |_| 0,
                )
                .ok()?;
        }
        Some(Self {
            world: builder.build(),
            local_position: data.local_position,
            local_rotation: data.local_rotation,
            kinds,
            colliders: data.colliders.clone(),
            prefab: data.prefab.clone(),
        })
    }

    pub(crate) fn matches_capture(&self, prefab: &str, hitboxes: usize) -> bool {
        self.prefab == prefab && self.kinds.keys().max().is_some_and(|&last| last < hitboxes)
    }

    /// The first hitbox along a ray within `max`, for a player whose capsule is centered at
    /// `center` and who looks `yaw` degrees around.
    pub fn raycast(
        &self,
        center: Vec3,
        yaw: f32,
        origin: Vec3,
        dir: Vec3,
        max: f32,
    ) -> Option<ModelHit> {
        self.raycast_scaled(center, yaw, [1.0; 3], origin, dir, max)
    }

    /// `raycast` with the owner's `FpcScaleController.Scale`. The hitboxes remain in model space
    /// and the input ray range and returned distance use world units.
    pub fn raycast_scaled(
        &self,
        center: Vec3,
        yaw: f32,
        scale: Vec3,
        origin: Vec3,
        dir: Vec3,
        max: f32,
    ) -> Option<ModelHit> {
        let (local_origin, local_dir, units_per_meter) =
            self.model_ray(center, yaw, scale, origin, dir)?;
        let hit = self
            .world
            .raycast(local_origin, local_dir, max * units_per_meter, 1)?;
        let index = hit.owner.checked_sub(1)? as usize;
        Some(ModelHit {
            distance: hit.distance / units_per_meter,
            index: index as u8,
            kind: self.kinds.get(&index).copied().unwrap_or(0),
        })
    }

    /// Raycast the primitive colliders at the supplied native poses, indexed by `HitboxIdentity`.
    /// Each matrix places that hitbox in model space with its animated hierarchy and scale.
    pub fn raycast_in_pose(
        &self,
        center: Vec3,
        yaw: f32,
        matrices: &[[f32; 12]],
        origin: Vec3,
        dir: Vec3,
        max: f32,
    ) -> Option<ModelHit> {
        self.raycast_in_pose_scaled(center, yaw, matrices, [1.0; 3], origin, dir, max)
    }

    /// `raycast_in_pose` with the owner's scale: the pose matrices are in the model's local
    /// space, and the ray is divided by the scale in `model_ray`.
    #[allow(clippy::too_many_arguments)]
    pub fn raycast_in_pose_scaled(
        &self,
        center: Vec3,
        yaw: f32,
        matrices: &[[f32; 12]],
        scale: Vec3,
        origin: Vec3,
        dir: Vec3,
        max: f32,
    ) -> Option<ModelHit> {
        let (origin, dir, units_per_meter) = self.model_ray(center, yaw, scale, origin, dir)?;
        let local_limit = max * units_per_meter;
        self.colliders
            .iter()
            .filter_map(|collider| {
                let matrix = Affine::from_rows(matrices.get(collider.hitbox)?);
                let distance =
                    raycast_primitive(&collider.shape, &matrix, origin, dir, local_limit)?;
                Some(ModelHit {
                    distance: distance / units_per_meter,
                    index: u8::try_from(collider.hitbox).ok()?,
                    kind: collider.kind,
                })
            })
            .min_by(|a, b| a.distance.total_cmp(&b.distance))
    }

    fn model_ray(
        &self,
        center: Vec3,
        yaw: f32,
        scale: Vec3,
        origin: Vec3,
        dir: Vec3,
    ) -> Option<(Vec3, Vec3, f32)> {
        let body = yaw_rotation(yaw);
        // CharacterModel.OnPlayerMove: TransformPoint scales the model offset by the hub's
        // localScale. The model is a child of the hub (SetModel: SetParent(Hub.transform)),
        // so its hitboxes inherit the scale; dividing the ray by it undoing that.
        let offset = [
            self.local_position[0] * scale[0],
            self.local_position[1] * scale[1],
            self.local_position[2] * scale[2],
        ];
        let root_position = add(center, rotate(body, offset));
        // `CharacterModel.OnPlayerMove`: the prefab's offset multiplies the owner's yaw.
        let inverse = conjugate(multiply(self.local_rotation, body));
        let local_origin = rotate(inverse, sub(origin, root_position));
        let local_dir = rotate(inverse, dir);
        let local_dir = std::array::from_fn(|axis| local_dir[axis] / scale[axis]);
        let local_length = length(local_dir);
        let units_per_meter = local_length / length(dir);
        if !units_per_meter.is_finite() || units_per_meter <= 0.0 {
            return None;
        }
        Some((
            [
                local_origin[0] / scale[0],
                local_origin[1] / scale[1],
                local_origin[2] / scale[2],
            ],
            local_dir.map(|component| component / local_length),
            units_per_meter,
        ))
    }

    /// `Physics.OverlapCapsule` against the model's hitboxes, approximated by spheres sampled
    /// every half radius along the sweep: the `HitboxIdentity` index of the first hitbox the
    /// capsule touches, in flight order.
    pub fn overlap_capsule(
        &self,
        center: Vec3,
        yaw: f32,
        from: Vec3,
        to: Vec3,
        radius: f32,
    ) -> Option<u8> {
        let delta = sub(to, from);
        let distance = length(delta);
        let steps = (distance / (radius * 0.5).max(0.02)).ceil().max(1.0) as usize;
        for step in 0..=steps {
            let t = step as f32 / steps as f32;
            let point = add(from, scale(delta, t));
            if let Some(&index) = self.overlap_sphere(center, yaw, point, radius).first() {
                return Some(index);
            }
        }
        None
    }

    /// The `HitboxType` of a `HitboxIdentity` index.
    pub fn hitbox_kind(&self, index: u8) -> u8 {
        self.kinds.get(&(index as usize)).copied().unwrap_or(0)
    }

    /// `Physics.OverlapSphere` against the model's hitboxes: the indices of the hitboxes the
    /// sphere overlaps, for a player whose capsule is centered at `center` and who looks `yaw`.
    pub fn overlap_sphere(&self, center: Vec3, yaw: f32, sphere: Vec3, radius: f32) -> Vec<u8> {
        let body = yaw_rotation(yaw);
        let root_position = add(center, rotate(body, self.local_position));
        let inverse = conjugate(multiply(self.local_rotation, body));
        let local = rotate(inverse, sub(sphere, root_position));
        let mut out: Vec<u8> = self
            .colliders
            .iter()
            .filter(|c| {
                sl_physics::data::sphere_overlaps_primitive(
                    &c.shape,
                    &Affine::from_rows(&c.matrix),
                    local,
                    radius,
                )
            })
            .filter_map(|c| u8::try_from(c.hitbox).ok())
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A body box (hitbox 0) and a head sphere (hitbox 1) on a model whose root is 1 m below the
    /// player's center.
    fn model() -> ModelHitboxes {
        let identity = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        ModelHitboxes::new(&ModelData {
            prefab: String::new(),
            local_position: [0.0, -1.0, 0.0],
            local_rotation: [0.0, 0.0, 0.0, 1.0],
            colliders: vec![
                HitboxColliderData {
                    hitbox: 0,
                    kind: 0,
                    matrix: identity,
                    shape: ShapeData::Box {
                        center: [0.0, 1.0, 0.0],
                        size: [0.6, 0.8, 0.2],
                    },
                },
                HitboxColliderData {
                    hitbox: 1,
                    kind: 2,
                    matrix: identity,
                    shape: ShapeData::Sphere {
                        center: [0.0, 1.7, 0.0],
                        radius: 0.12,
                    },
                },
            ],
        })
        .unwrap()
    }

    #[test]
    fn rays_find_the_hitbox_in_the_players_pose() {
        let m = model();
        let center = [10.0, 5.0, 0.0];
        // From the front (-z) at chest and head height.
        let body = m
            .raycast(center, 0.0, [10.0, 5.0, -5.0], [0.0, 0.0, 1.0], 10.0)
            .unwrap();
        assert_eq!((body.index, body.kind), (0, 0));
        assert!((body.distance - 4.9).abs() < 1e-4);
        let head = m
            .raycast(center, 0.0, [10.0, 5.7, -5.0], [0.0, 0.0, 1.0], 10.0)
            .unwrap();
        assert_eq!((head.index, head.kind), (1, 2));
        // Beside the body: 0.25 m off the center hits the 0.6 m wide box facing front, but not
        // once the player turned 90 degrees (the box is 0.2 m deep).
        let side = [10.25, 5.0, -5.0];
        assert!(
            m.raycast(center, 0.0, side, [0.0, 0.0, 1.0], 10.0)
                .is_some()
        );
        assert!(
            m.raycast(center, 90.0, side, [0.0, 0.0, 1.0], 10.0)
                .is_none()
        );
        // Out of reach.
        assert!(
            m.raycast(center, 0.0, [10.0, 5.0, -5.0], [0.0, 0.0, 1.0], 4.0)
                .is_none()
        );
    }

    /// Damage hitboxes are a private query world. They are never inserted into the map's
    /// `PhysicsWorld` or its Rapier dynamics, so they cannot push a character controller.
    #[test]
    fn hitbox_world_is_query_only_and_separate_from_player_collision() {
        let m = model();
        assert_eq!(m.world.layers().names, ["Hitbox"]);
        assert_eq!(m.world.layers().collision_matrix, [1]);
        assert!(m.world.dynamics().is_none());
        assert!(m.world.instances().iter().all(|c| c.layer == 0));
    }

    #[test]
    fn scaled_animated_and_static_hitboxes_use_world_ray_distances() {
        let model = model();
        let center = [0.0; 3];
        let scale = [1.5, 1.0, 2.0];
        let origin = [0.0, 0.7, -5.0];
        let direction = [0.0, 0.0, 1.0];
        let identity = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let pose = [identity, identity];

        assert!(
            model
                .raycast_scaled(center, 0.0, scale, origin, direction, 4.7)
                .is_none()
        );
        assert!(
            model
                .raycast_in_pose_scaled(center, 0.0, &pose, scale, origin, direction, 4.7)
                .is_none()
        );
        let static_hit = model
            .raycast_scaled(center, 0.0, scale, origin, direction, 5.0)
            .unwrap();
        let animated_hit = model
            .raycast_in_pose_scaled(center, 0.0, &pose, scale, origin, direction, 5.0)
            .unwrap();
        assert_eq!((static_hit.index, animated_hit.index), (1, 1));
        assert!((static_hit.distance - 4.76).abs() < 1e-4, "{static_hit:?}");
        assert!(
            (animated_hit.distance - static_hit.distance).abs() < 1e-4,
            "{animated_hit:?}"
        );
    }

    #[test]
    fn model_rotation_offset_precedes_owner_rotation() {
        let mut model = model();
        let half_turn = std::f32::consts::FRAC_1_SQRT_2;
        model.local_position = [0.0; 3];
        model.local_rotation = [half_turn, 0.0, 0.0, half_turn];

        // The local +Y head turns into world +Z with the prefab's X rotation.
        // Applying the owner's Y rotation last would put it on +X instead.
        let head = model
            .raycast([0.0; 3], 90.0, [0.0, 1.0, 1.7], [0.0, -1.0, 0.0], 2.0)
            .unwrap();
        assert_eq!(head.index, 1);
        assert!((head.distance - 0.88).abs() < 1e-4);
    }
}
