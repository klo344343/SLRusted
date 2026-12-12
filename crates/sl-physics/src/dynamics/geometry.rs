use std::collections::HashMap;

use rapier3d::prelude as r;

use crate::data::{DataError, TERRAIN_MAX_HEIGHT, TerrainData, decode};
use crate::math::{Affine, Vec3};
use crate::{Instance, Layers, Shape, TriangleMesh};

// Keep Unity's numeric XYZ basis. Both quaternion implementations apply the same algebra to
// those components, so poses, angular velocity and cross products all use the same convention.
pub(super) fn pose(position: Vec3, rotation: [f32; 4]) -> r::Pose {
    r::Pose::from_parts(
        position.into(),
        r::Rotation::from_array(rotation).normalize(),
    )
}

#[derive(Clone, Default)]
pub(super) struct Shapes {
    meshes: HashMap<(u32, bool, [i64; 9]), r::SharedShape>,
    terrains: HashMap<u32, (r::SharedShape, r::Vector)>,
}

impl Shapes {
    pub(super) fn mesh_count(&self) -> usize {
        self.meshes.len()
    }

    pub(super) fn insert_terrain(
        &mut self,
        index: u32,
        terrain: &TerrainData,
    ) -> Result<(), DataError> {
        let res = terrain.resolution;
        let raw = decode(&terrain.heights)?;
        if res < 2
            || res
                .checked_mul(res)
                .is_none_or(|samples| samples > raw.len() / 2)
        {
            return Err(DataError::Invalid("terrain heightmap too small".into()));
        }
        // Array2 is column-major. Unity supplies samples in Z rows with X varying fastest.
        let heights = (0..res)
            .flat_map(|x| {
                let raw = &raw;
                (0..res).map(move |z| {
                    let at = (z * res + x) * 2;
                    f32::from(i16::from_le_bytes([raw[at], raw[at + 1]])) / TERRAIN_MAX_HEIGHT
                })
            })
            .collect();
        let [x, y, z] = terrain.scale;
        let intervals = (res - 1) as f32;
        let scale = r::Vector::new(x * intervals, y, z * intervals);
        let shape = r::SharedShape::heightfield_with_flags(
            rapier3d::parry::utils::Array2::new(res, res, heights),
            scale,
            rapier3d::parry::shape::HeightFieldFlags::FIX_INTERNAL_EDGES,
        );
        let center = r::Vector::new(scale.x * 0.5, 0.0, scale.z * 0.5);
        self.terrains.insert(index, (shape, center));
        Ok(())
    }

    pub(super) fn collider(
        &mut self,
        inst: &Instance,
        layers: &Layers,
        meshes: &[TriangleMesh],
        dynamic: bool,
        legacy_patch_friction: bool,
    ) -> Option<r::ColliderBuilder> {
        let (shape, at) = match inst.shape {
            Shape::Box => {
                let (at, residual) = split(&inst.transform);
                let half = residual.diagonal().abs() * 0.5;
                let shape = if (residual - r::Matrix::from_diagonal(residual.diagonal()))
                    .to_cols_array()
                    .into_iter()
                    .all(|v| v.abs() <= 1e-6)
                {
                    r::SharedShape::cuboid(half.x, half.y, half.z)
                } else {
                    // A rotated child of a nonuniformly scaled parent can be sheared.
                    let vertices = std::array::from_fn::<_, 8, _>(|i| {
                        let corner = std::array::from_fn(|axis| ((i >> axis) & 1) as f32 - 0.5);
                        residual * r::Vector::from_array(corner)
                    });
                    r::SharedShape::convex_hull(&vertices)?
                };
                (shape, at)
            }
            Shape::Sphere { center, radius } => (
                r::SharedShape::ball(radius),
                r::Pose::from_translation(center.into()),
            ),
            Shape::Capsule { a, b, radius } => {
                let center = (r::Vector::from_array(a) + r::Vector::from_array(b)) * 0.5;
                (
                    r::SharedShape::capsule(
                        r::Vector::from_array(a) - center,
                        r::Vector::from_array(b) - center,
                        radius,
                    ),
                    r::Pose::from_translation(center),
                )
            }
            Shape::Mesh(index) if self.terrains.contains_key(&index) => {
                if dynamic {
                    return None;
                }
                let (shape, center) = self.terrains.get(&index)?;
                let at = r::Vector::from_array(inst.transform.point([0.0; 3])) + *center;
                (shape.clone(), r::Pose::from_translation(at))
            }
            Shape::Mesh(index) => {
                if dynamic && !inst.convex {
                    return None;
                }
                let (at, residual) = split(&inst.transform);
                // Rotate/translate instances without rebuilding their mesh BVH. Round only the
                // lookup key so equivalent scaled copies share despite quaternion round-off.
                let scale = residual
                    .to_cols_array()
                    .map(|v| (f64::from(v) * 100_000.0).round() as i64);
                let key = (index, inst.convex, scale);
                let shape = if let Some(shape) = self.meshes.get(&key) {
                    shape.clone()
                } else {
                    let mesh = meshes.get(index as usize)?;
                    let vertices: Vec<_> = mesh
                        .vertices
                        .iter()
                        .map(|&p| residual * r::Vector::from_array(p))
                        .collect();
                    let shape = if inst.convex {
                        r::SharedShape::convex_hull(&vertices)?
                    } else {
                        let mut triangles = mesh.triangles.clone();
                        if inst.mirrored {
                            // Preserve the front normal under a reflected local transform.
                            for triangle in &mut triangles {
                                triangle.swap(1, 2);
                            }
                        }
                        r::SharedShape::trimesh_with_flags(
                            vertices,
                            triangles,
                            r::TriMeshFlags::FIX_INTERNAL_EDGES,
                        )
                        .ok()?
                    };
                    self.meshes.insert(key, shape.clone());
                    shape
                };
                (shape, at)
            }
        };
        let material = inst.material;
        let static_friction = material.static_friction.unwrap_or(material.friction);
        let patch = legacy_patch_friction && shape.as_cuboid().is_some();
        let hooks = if static_friction != material.friction || material.restitution > 0.0 || patch {
            r::ActiveHooks::MODIFY_SOLVER_CONTACTS
        } else {
            r::ActiveHooks::empty()
        };
        let membership = 1u32.checked_shl(u32::from(inst.layer))?;
        let group = r::InteractionGroups::new(
            r::Group::from_bits_retain(membership),
            r::Group::from_bits_retain(layers.colliding_with(inst.layer)),
            r::InteractionTestMode::And,
        );
        Some(
            r::ColliderBuilder::new(shape)
                .position(at)
                .collision_groups(group)
                .active_hooks(hooks)
                .user_data(static_friction.to_bits().into())
                .friction(material.friction)
                .restitution(material.restitution)
                .friction_combine_rule(combine(material.friction_combine))
                .restitution_combine_rule(combine(material.restitution_combine)),
        )
    }
}

fn split(affine: &Affine) -> (r::Pose, r::Matrix) {
    let columns = std::array::from_fn::<_, 3, _>(|i| {
        r::Vector::new(affine.0[0][i], affine.0[1][i], affine.0[2][i])
    });
    let [x, y, z] = columns;
    let x_axis = x.normalize();
    let z_axis = x_axis.cross(y).normalize();
    let basis = r::Matrix::from_cols(x_axis, z_axis.cross(x_axis), z_axis);
    let residual = basis.transpose() * r::Matrix::from_cols(x, y, z);
    let translation = affine.point([0.0; 3]);
    (
        r::Pose::from_parts(translation.into(), r::Rotation::from_mat3(&basis)),
        residual,
    )
}

pub(super) fn combine(mode: u8) -> r::CoefficientCombineRule {
    use r::CoefficientCombineRule::{Average, Max, Min, Multiply};
    // UnityEngine.PhysicsMaterialCombine.
    match mode {
        1 => Multiply,
        2 => Min,
        3 => Max,
        _ => Average,
    }
}

pub(super) fn constraints(raw: u8) -> r::LockedAxes {
    // UnityEngine.RigidbodyConstraints.
    const POSITION_X: u8 = 1 << 1;
    const ROTATION_X: u8 = 1 << 4;
    let flags = [
        (POSITION_X, r::LockedAxes::TRANSLATION_LOCKED_X),
        (POSITION_X << 1, r::LockedAxes::TRANSLATION_LOCKED_Y),
        (POSITION_X << 2, r::LockedAxes::TRANSLATION_LOCKED_Z),
        (ROTATION_X, r::LockedAxes::ROTATION_LOCKED_X),
        (ROTATION_X << 1, r::LockedAxes::ROTATION_LOCKED_Y),
        (ROTATION_X << 2, r::LockedAxes::ROTATION_LOCKED_Z),
    ];
    flags
        .into_iter()
        .filter_map(|(bit, flag)| (raw & bit != 0).then_some(flag))
        .collect()
}
