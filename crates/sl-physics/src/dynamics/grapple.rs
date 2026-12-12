//! Articulated grapple bodies in the facility's coordinate system.
use super::{Dynamics, geometry::pose};
use crate::math::{Affine, Vec3, q_from_affine};
use rapier3d::prelude as r;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Deserialize)]
struct Node {
    id: i64,
    parent: Option<i64>,
    pos: Vec3,
    rot: [f32; 4],
    scale: Vec3,
}
#[derive(Deserialize)]
struct Component {
    id: i64,
    node: i64,
    #[serde(rename = "type")]
    kind: String,
    values: Value,
}
#[derive(Deserialize)]
pub struct Rig {
    nodes: Vec<Node>,
    components: Vec<Component>,
    materials: HashMap<String, Value>,
    #[serde(rename = "AllRigidbodies")]
    bodies: [i64; 11],
    #[serde(rename = "RootRigidbody")]
    root: i64,
    #[serde(rename = "JointsToLimpify")]
    limp: Vec<i64>,
    #[serde(rename = "CollidersToRemovePhysicsMaterials")]
    smooth: Vec<i64>,
    pounce_attachments: Vec<Vec<Node>>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct BodyState {
    pub position: Vec3,
    pub rotation: [f32; 4],
    pub velocity: Vec3,
    pub angular_velocity: Vec3,
}

fn number(v: &Value) -> Option<f32> {
    let f = v.as_f64()? as f32;
    f.is_finite().then_some(f)
}
fn vector(v: &Value) -> Option<r::Vector> {
    Some(r::Vector::new(
        number(&v["x"])?,
        number(&v["y"])?,
        number(&v["z"])?,
    ))
}
fn child(parent: r::Pose, scale: r::Vector, n: &Node) -> (r::Pose, r::Vector) {
    let local = pose((r::Vector::from(n.pos) * scale).to_array(), n.rot);
    (parent * local, scale * r::Vector::from(n.scale))
}

/// An independent island shares nearby map shapes without exposing its bodies as pickups.
pub struct Articulation {
    world: r::PhysicsWorld,
    handles: [r::RigidBodyHandle; 11],
    attachment: r::Pose,
    limp: Vec<(r::ImpulseJointHandle, r::GenericJoint)>,
    materials: Vec<r::ColliderHandle>,
    nearby: HashMap<r::ColliderHandle, r::ColliderHandle>,
    pub mass: f32,
}

fn joint(
    c: &Component,
    parent: (r::Pose, r::Vector),
    body: (r::Pose, r::Vector),
    limp: bool,
) -> Option<r::GenericJoint> {
    let v = &c.values;
    let x = vector(&v["m_Axis"])?;
    let y = vector(&v["m_SecondaryAxis"])?;
    let z = x.cross(y);
    let axes = Affine::from_rows(&[x.x, y.x, z.x, 0., x.y, y.y, z.y, 0., x.z, y.z, z.z, 0.]);
    let local = pose(
        (vector(&v["m_Anchor"])? * body.1).to_array(),
        q_from_affine(&axes),
    );
    let mut other = parent.0.inverse() * body.0 * local;
    other.translation = vector(&v["m_ConnectedAnchor"])? * parent.1;
    // Unity records the connected body's twist relative to the joint owner.
    // Reversing this order flips asymmetric knee and elbow limits.
    let mut builder = r::GenericJointBuilder::new(r::JointAxesMask::LOCKED_SPHERICAL_AXES)
        .local_frame1(local)
        .local_frame2(other)
        .contacts_enabled(v["m_EnableCollision"].as_bool()?);
    let q = &v["m_TargetRotation"];
    let target = r::Rotation::from_xyzw(
        number(&q["x"])?,
        number(&q["y"])?,
        number(&q["z"])?,
        number(&q["w"])?,
    )
    .normalize();
    // q and -q represent the same pose. Use the shortest arc for the joint motor.
    let target = if target.w < 0. { -target } else { target }.to_scaled_axis();
    let spring = number(&v["m_SlerpDrive"]["positionSpring"])?;
    let damping = number(&v["m_SlerpDrive"]["positionDamper"])?;
    for (i, (axis, key, limit)) in [
        (
            r::JointAxis::AngX,
            "m_AngularXMotion",
            "m_HighAngularXLimit",
        ),
        (r::JointAxis::AngY, "m_AngularYMotion", "m_AngularYLimit"),
        (r::JointAxis::AngZ, "m_AngularZMotion", "m_AngularZLimit"),
    ]
    .into_iter()
    .enumerate()
    {
        // Unity ConfigurableJointMotion.Limited.
        const LIMITED: u64 = 1;
        if limp || v[key].as_u64()? == LIMITED {
            let hi = number(&v[limit]["limit"])?.to_radians();
            let lo = if i == 0 {
                number(&v["m_LowAngularXLimit"]["limit"])?.to_radians()
            } else {
                -hi
            };
            if lo > hi {
                return None;
            }
            builder = builder.limits(axis, [lo, hi]);
        }
        if !limp && spring > 0. {
            builder = builder
                .motor_model(axis, r::MotorModel::ForceBased)
                .motor_position(axis, target[i], spring, damping);
        }
    }
    Some(builder.build())
}

impl Rig {
    pub fn spawn(
        &self,
        facility: &crate::PhysicsWorld,
        position: Vec3,
        rotation: [f32; 4],
    ) -> Option<Articulation> {
        if self.bodies[0] != self.root {
            return None;
        }
        let map = facility.dynamics()?;
        // All eleven colliders belong to the prefab's Ragdoll layer.
        let layers = facility.layers();
        let groups = r::InteractionGroups::new(
            r::Group::from_bits_retain(layers.mask(&["Ragdoll"])),
            r::Group::from_bits_retain(layers.colliding_with(layers.index("Ragdoll")?)),
            r::InteractionTestMode::And,
        );
        let mut world = r::PhysicsWorld {
            gravity: map.world.gravity,
            integration_parameters: map.world.integration_parameters,
            ..Default::default()
        };
        if let Some(settings) = map.contact_settings() {
            // Keep the map solver's temporal subdivision. Unity's position
            // iterations are not a Rapier substep count.
            let p = &mut world.integration_parameters;
            p.warmstart_joints = true;
            p.normalized_prediction_distance = settings.contact_offset * 2. / p.length_unit;
            p.normalized_max_corrective_velocity =
                settings.max_depenetration_velocity / p.length_unit;
        }
        let origin = pose(position, rotation);
        let mut transforms = HashMap::new();
        for node in &self.nodes {
            let t = match node.parent {
                None => (origin, r::Vector::from(node.scale)),
                Some(id) => {
                    let (p, s) = *transforms.get(&id)?;
                    child(p, s, node)
                }
            };
            transforms.insert(node.id, t);
        }
        let mut attachment = (r::Pose::IDENTITY, r::Vector::ONE);
        for node in self.pounce_attachments.first()? {
            attachment = child(attachment.0, attachment.1, node);
        }
        let mut bodies = HashMap::new();
        let mut handles = Vec::new();
        let mut materials = Vec::new();
        let mut mass = 0.;
        for &id in &self.bodies {
            let rb = self
                .components
                .iter()
                .find(|c| c.id == id && c.kind == "Rigidbody")?;
            let &(transform, scale) = transforms.get(&rb.node)?;
            let c = self
                .components
                .iter()
                .find(|c| c.node == rb.node && c.kind.ends_with("Collider"))?;
            let v = &c.values;
            let center = vector(&v["m_Center"])? * scale;
            let mut shape = match c.kind.as_str() {
                "BoxCollider" => {
                    let h = vector(&v["m_Size"])? * scale * 0.5;
                    r::ColliderBuilder::cuboid(h.x, h.y, h.z)
                }
                "SphereCollider" => {
                    r::ColliderBuilder::ball(number(&v["m_Radius"])? * scale.max_element())
                }
                "CapsuleCollider" if v["m_Direction"] == 1 => {
                    let radius = number(&v["m_Radius"])? * scale.x.max(scale.z);
                    r::ColliderBuilder::capsule_y(
                        (number(&v["m_Height"])? * scale.y * 0.5 - radius).max(0.),
                        radius,
                    )
                }
                _ => return None,
            };
            shape = shape.friction(super::Material::default().friction);
            if let Some(mat) = self.materials.get(&format!(
                "{}:{}",
                v["m_Material"]["m_FileID"], v["m_Material"]["m_PathID"]
            )) {
                shape = shape
                    .friction_combine_rule(super::geometry::combine(
                        u8::try_from(mat["m_FrictionCombine"].as_u64()?).ok()?,
                    ))
                    .restitution_combine_rule(super::geometry::combine(
                        u8::try_from(mat["m_BounceCombine"].as_u64()?).ok()?,
                    ))
                    .friction(number(&mat["m_DynamicFriction"])?)
                    .restitution(number(&mat["m_Bounciness"])?);
            }
            let b = &rb.values;
            let m = number(&b["m_Mass"])?;
            mass += m;
            shape = shape.translation(center).collision_groups(groups);
            if b["m_ImplicitTensor"].as_bool()? {
                shape = shape.mass(m);
            } else {
                shape = shape.mass_properties(r::MassProperties::new(
                    r::Vector::ZERO,
                    m,
                    vector(&b["m_InertiaTensor"])?,
                ));
            }
            let mut builder = r::RigidBodyBuilder::dynamic()
                .pose(transform)
                .linear_damping(number(&b["m_LinearDamping"])?)
                .angular_damping(number(&b["m_AngularDamping"])?);
            if id == self.root {
                builder = builder.linvel(origin.rotation * r::Vector::Z);
            }
            let (handle, col) = world.insert(builder, shape);
            if self.smooth.contains(&c.id) {
                materials.push(col);
            }
            handles.push(handle);
            bodies.insert(id, (handle, rb.node));
        }
        let mut limp = Vec::new();
        for c in self
            .components
            .iter()
            .filter(|c| c.kind == "ConfigurableJoint")
        {
            let &(parent, id) = bodies.get(&c.values["m_ConnectedBody"]["m_PathID"].as_i64()?)?;
            let &(body, _) = bodies.values().find(|(_, id)| *id == c.node)?;
            let a = *transforms.get(&id)?;
            let b = *transforms.get(&c.node)?;
            let handle = world.insert_impulse_joint(body, parent, joint(c, a, b, false)?);
            if self.limp.contains(&c.id) {
                limp.push((handle, joint(c, a, b, true)?));
            }
        }
        if world.impulse_joints.len() + 1 != handles.len() {
            return None;
        }
        Some(Articulation {
            world,
            handles: handles.try_into().ok()?,
            attachment: attachment.0,
            limp,
            materials,
            nearby: HashMap::new(),
            mass,
        })
    }
}

impl Articulation {
    pub fn abandoned(&mut self) {
        // Stop reusing impulses when the driven joints switch to passive limits.
        self.world.integration_parameters.warmstart_joints = false;
        for (handle, rest) in self.limp.drain(..) {
            if let Some(j) = self.world.impulse_joints.get_mut(handle, true) {
                j.data = rest;
            }
        }
        for handle in self.materials.drain(..) {
            let col = &mut self.world.colliders[handle];
            col.set_friction(super::Material::default().friction);
            col.set_friction_combine_rule(r::CoefficientCombineRule::Average);
            col.set_restitution_combine_rule(r::CoefficientCombineRule::Average);
        }
    }
    pub fn attachment(&self, position: Vec3, rotation: [f32; 4]) -> (Vec3, [f32; 4]) {
        let t = pose(position, rotation) * self.attachment;
        (t.translation.to_array(), t.rotation.to_array())
    }
    pub fn states(&self) -> [BodyState; 11] {
        self.handles.map(|h| {
            let b = &self.world.bodies[h];
            BodyState {
                position: b.translation().to_array(),
                rotation: b.rotation().to_array(),
                velocity: b.linvel().to_array(),
                angular_velocity: b.angvel().to_array(),
            }
        })
    }
    pub fn snap(&mut self, position: Vec3, velocity: Vec3) {
        let root = &mut self.world.bodies[self.handles[0]];
        root.set_translation(position.into(), true);
        root.set_linvel(velocity.into(), true);
    }
    pub fn apply(&mut self, force: Vec3, acceleration: Vec3) {
        let root = &mut self.world.bodies[self.handles[0]];
        // The dragger supplies continuous force and angular acceleration for
        // this fixed interval. Distribute them over all solver substeps.
        root.add_force(force.into(), true);
        let torque =
            root.mass_properties().effective_angular_inertia() * r::Vector::from(acceleration);
        root.add_torque(torque, true);
    }
    pub fn step(&mut self, map: &Dynamics) {
        use rapier3d::parry::bounding_volume::BoundingVolume;
        let dt = self.world.integration_parameters.dt;
        let mut bounds = self
            .world
            .colliders
            .iter()
            .filter(|(_, c)| c.parent().is_some())
            .map(|(_, c)| c.compute_aabb())
            .reduce(|a, b| a.merged(&b))
            .expect("rig colliders");
        let reach = self
            .handles
            .iter()
            .map(|&h| self.world.bodies[h].linvel().length() * dt)
            .fold(0., f32::max);
        bounds.loosen(reach + self.world.integration_parameters.prediction_distance());
        let mut old = std::mem::take(&mut self.nearby);
        let filter = r::QueryFilter::exclude_dynamic().exclude_sensors();
        for (key, col) in map.world.intersect_aabb_conservative(bounds, filter) {
            if !col.is_enabled() {
                continue;
            }
            let h = if let Some(h) = old.remove(&key) {
                self.world.colliders[h].set_position(*col.position());
                h
            } else {
                self.world.insert_collider(
                    r::ColliderBuilder::new(col.shared_shape().clone())
                        .position(*col.position())
                        .collision_groups(col.collision_groups())
                        .friction_combine_rule(col.friction_combine_rule())
                        .restitution_combine_rule(col.restitution_combine_rule())
                        .friction(col.friction())
                        .restitution(col.restitution()),
                    None,
                )
            };
            self.nearby.insert(key, h);
        }
        for h in old.into_values() {
            self.world.remove_collider(h);
        }
        if let Some(settings) = map.contact_settings() {
            for h in self.handles {
                let b = &mut self.world.bodies[h];
                let speed = b.angvel().length();
                if speed > settings.max_angular_speed && speed > 0. {
                    b.set_angvel(b.angvel() * (settings.max_angular_speed / speed), false);
                }
            }
        }
        self.world.step();
        let root = &mut self.world.bodies[self.handles[0]];
        root.reset_forces(false);
        root.reset_torques(false);
    }
}
