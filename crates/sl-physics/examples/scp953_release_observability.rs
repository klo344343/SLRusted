//! Offline *observability* experiment, not a production solver or a parity oracle.
//! Construct all extracted bodies and their connected joint anchors. With identical
//! initial world poses and root velocity, change only the linear velocity of one
//! child. If the root differs one fixed tick later, root-only release samples do not
//! determine the state of this system. No recorded root is used to drive a body.
//!
//! The experiment isolates coupling: no floor, gameplay, drives, or invented hand
//! trajectory. Linear locks are native; Rapier angular limits approximate PhysX D6
//! swing cones. These outputs must not be used as evidence of in-game parity.
use rapier3d::prelude as r;
use serde::Deserialize;
use serde_json::Value as J;
use std::collections::{BTreeMap, HashMap};

#[derive(Deserialize)]
struct Rig {
    nodes: Vec<Node>,
    components: Vec<Comp>,
    #[serde(rename = "RootRigidbody")]
    root: i64,
    #[serde(rename = "JointsToLimpify")]
    limp: Vec<i64>,
}
#[derive(Deserialize)]
struct Node {
    id: i64,
    parent: Option<i64>,
    pos: [f32; 3],
    rot: [f32; 4],
    scale: [f32; 3],
}
#[derive(Deserialize)]
struct Comp {
    id: i64,
    node: i64,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    values: J,
}
struct NodePose {
    pos: r::Vector,
    rot: r::Rotation,
    scale: r::Vector,
}
fn num(v: &J) -> f32 {
    v.as_f64().expect("numeric prefab field") as f32
}
fn v3(v: &J) -> r::Vector {
    r::Vector::new(num(&v["x"]), num(&v["y"]), num(&v["z"]))
}
fn run(rig: &Rig, change_spine: bool) -> ([f32; 3], [f32; 4], usize, usize) {
    let mut scene = r::PhysicsWorld::new();
    scene.gravity = r::Vector::new(0.0, -9.81, 0.0);
    scene.integration_parameters.dt = 0.02;
    let mut poses = HashMap::<i64, NodePose>::new();
    for n in &rig.nodes {
        let rot = r::Rotation::from_array(n.rot).normalize();
        let scale = r::Vector::from_array(n.scale);
        let pos = r::Vector::from_array(n.pos);
        let p = if let Some(parent) = n.parent {
            let b = &poses[&parent];
            NodePose {
                pos: b.pos + b.rot * (b.scale * pos),
                rot: (b.rot * rot).normalize(),
                scale: b.scale * scale,
            }
        } else {
            // SpawnNew replaces the prefab root GameObject position and orientation.
            NodePose {
                pos: r::Vector::new(1.0, 12.0, -2.0),
                rot: r::Rotation::IDENTITY,
                scale,
            }
        };
        poses.insert(n.id, p);
    }
    let mut body = BTreeMap::new();
    let mut node_for_body = BTreeMap::new();
    let mut bynode = BTreeMap::new();
    for c in rig.components.iter().filter(|c| c.kind == "Rigidbody") {
        let p = &poses[&c.node];
        let k = &c.values;
        let shape = rig
            .components
            .iter()
            .find(|it| it.node == c.node && it.kind.ends_with("Collider"))
            .expect("one collider per body");
        let s = &shape.values;
        let sc = p.scale.abs();
        let collider = match shape.kind.as_str() {
            "BoxCollider" => {
                let v = v3(&s["m_Size"]) * sc * 0.5;
                r::ColliderBuilder::cuboid(v.x, v.y, v.z)
            }
            "SphereCollider" => r::ColliderBuilder::ball(num(&s["m_Radius"]) * sc.max_element()),
            "CapsuleCollider" => {
                let d = s["m_Direction"].as_u64().unwrap() as usize;
                let scales = sc.to_array();
                let rad = num(&s["m_Radius"]) * scales[(d + 1) % 3].max(scales[(d + 2) % 3]);
                let half = (num(&s["m_Height"]) * scales[d] * 0.5 - rad).max(0.0);
                match d {
                    0 => r::ColliderBuilder::capsule_x(half, rad),
                    1 => r::ColliderBuilder::capsule_y(half, rad),
                    2 => r::ColliderBuilder::capsule_z(half, rad),
                    _ => unreachable!(),
                }
            }
            _ => unreachable!(),
        };
        // Isolate inter-body coupling; collision groups disable contacts, not joints.
        let rb = r::RigidBodyBuilder::dynamic()
            .pose(r::Pose::from_parts(p.pos, p.rot))
            .linear_damping(num(&k["m_LinearDamping"]))
            .angular_damping(num(&k["m_AngularDamping"]));
        let rb = if change_spine && c.name == "SpineMiddle" {
            rb.linvel(r::Vector::new(0.0, 0.0, 1.0))
        } else {
            rb
        };
        let shape = collider
            .translation(p.scale * v3(&s["m_Center"]))
            .mass(num(&k["m_Mass"]))
            .sensor(true);
        let (h, _) = scene.insert(rb, shape);
        body.insert(c.id, h);
        node_for_body.insert(c.id, c.node);
        bynode.insert(c.node, h);
    }
    for c in rig
        .components
        .iter()
        .filter(|c| c.kind == "ConfigurableJoint")
    {
        let k = &c.values;
        let parent = k["m_ConnectedBody"]["m_PathID"].as_i64().unwrap();
        let p = &poses[&node_for_body[&parent]];
        let b = &poses[&c.node];
        for key in ["m_XMotion", "m_YMotion", "m_ZMotion"] {
            assert_eq!(k[key], 0);
        }
        let mut joint = r::GenericJoint::new(r::JointAxesMask::LOCKED_SPHERICAL_AXES);
        let x = v3(&k["m_Axis"]).normalize();
        let z = x.cross(v3(&k["m_SecondaryAxis"])).normalize();
        let y = z.cross(x);
        let frame = r::Rotation::from_mat3(&r::Matrix::from_cols(x, y, z));
        joint.set_local_frame1(r::Pose::from_parts(
            p.scale * v3(&k["m_ConnectedAnchor"]),
            p.rot.conjugate() * b.rot * frame,
        ));
        joint.set_local_frame2(r::Pose::from_parts(b.scale * v3(&k["m_Anchor"]), frame));
        joint.set_contacts_enabled(false);
        for (axis, name, lo, hi) in [
            (
                r::JointAxis::AngX,
                "m_AngularXMotion",
                num(&k["m_LowAngularXLimit"]["limit"]),
                num(&k["m_HighAngularXLimit"]["limit"]),
            ),
            (
                r::JointAxis::AngY,
                "m_AngularYMotion",
                -num(&k["m_AngularYLimit"]["limit"]),
                num(&k["m_AngularYLimit"]["limit"]),
            ),
            (
                r::JointAxis::AngZ,
                "m_AngularZMotion",
                -num(&k["m_AngularZLimit"]["limit"]),
                num(&k["m_AngularZLimit"]["limit"]),
            ),
        ] {
            let mode = if rig.limp.contains(&c.id) {
                1
            } else {
                k[name].as_i64().unwrap()
            };
            match mode {
                0 => {
                    joint.lock_axes(axis.into());
                }
                1 if lo == hi => {
                    joint.lock_axes(axis.into());
                }
                1 => {
                    joint.set_limits(axis, [lo.to_radians(), hi.to_radians()]);
                }
                2 => {}
                _ => panic!("joint motion"),
            }
        }
        scene.insert_impulse_joint(body[&parent], bynode[&c.node], joint);
    }
    let root = body[&rig.root];
    let initial = scene.bodies[root].translation().to_array();
    assert_eq!(initial, [1.0, 12.0, -2.0]);
    assert_eq!(scene.bodies[root].linvel().to_array(), [0.0; 3]);
    scene.step();
    (
        scene.bodies[root].translation().to_array(),
        scene.bodies[root].rotation().to_array(),
        body.len(),
        scene.impulse_joints().count(),
    )
}
fn main() {
    let path = std::env::args_os()
        .nth(1)
        .expect("path to local grapple-rig-v2.json");
    let rig: Rig = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let (a, ar, b, j) = run(&rig, false);
    let (z, zr, c, k) = run(&rig, true);
    assert_eq!((b, j), (11, 10));
    assert_eq!((b, j), (c, k));
    let delta = (r::Vector::from_array(a) - r::Vector::from_array(z)).length();
    println!(
        "controlled 11-body/10-joint roots after one 20ms step: A={a:?}, B={z:?}; delta={delta:.9} m; rotations A={ar:?}, B={zr:?}"
    );
    assert!(
        delta > 1e-6 && delta.is_finite(),
        "independent hidden limb velocity must matter"
    );
}
