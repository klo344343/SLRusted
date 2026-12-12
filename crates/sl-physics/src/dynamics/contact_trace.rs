//! Opt-in, owner-thread readback. Do not run a second collision pass: it would replace manifolds.

use std::sync::OnceLock;

use rapier3d::prelude as r;

pub(super) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("SLRUSTED_PHYSICS_CONTACT_TRACE").as_deref() == Ok("1"))
}

pub(super) struct Step {
    handle: r::RigidBodyHandle,
    before: super::Motion,
    com: r::Vector,
}

impl Step {
    pub(super) fn before(world: &r::PhysicsWorld, handle: r::RigidBodyHandle) -> Self {
        let body = &world.bodies[handle];
        Self {
            handle,
            before: super::Motion::read(body),
            com: *body.position() * body.local_center_of_mass(),
        }
    }

    pub(super) fn log_after(self, world: &r::PhysicsWorld, tick: u64) {
        let body = &world.bodies[self.handle];
        let com = *body.position() * body.local_center_of_mass();
        eprintln!(
            "contact step tick={tick} prediction={} ccd={} com_before={:?} com_after={com:?} before={:?} after={:?}",
            world.integration_parameters.prediction_distance(),
            body.is_ccd_enabled(),
            self.com,
            self.before,
            super::Motion::read(body),
        );
        for (part, &handle) in body.colliders().iter().enumerate() {
            let own = &world.colliders[handle];
            let shape = own.shape().shape_type();
            let local_pose = own.position_wrt_parent();
            eprintln!(
                "contact part tick={tick} part={part} shape={shape:?} local_pose={local_pose:?}"
            );
            for pair in world.narrow_phase.contact_pairs_with(handle) {
                let own_first = pair.collider1 == handle;
                let other_handle = if own_first {
                    pair.collider2
                } else {
                    pair.collider1
                };
                let other = &world.colliders[other_handle];
                let other_shape = other.shape().shape_type();
                let other_pose = other.position();
                let skin_sum = own.contact_skin() + other.contact_skin();
                eprintln!(
                    "contact pair tick={tick} part={part} other={other_handle:?} other_shape={other_shape:?} other_pose={other_pose:?} skin_sum={skin_sum} active={}",
                    pair.has_any_active_contact()
                );
                // Clustered pairs write impulses to solver_manifolds(), not to the raw
                // per-triangle points. Retain the latter for the geometry comparison.
                for (index, manifold) in pair.manifolds().iter().enumerate() {
                    let subshape = if own_first {
                        manifold.subshape2
                    } else {
                        manifold.subshape1
                    };
                    let triangle = other.shape().as_trimesh().map(|mesh| {
                        let triangle = mesh.triangle(subshape);
                        [triangle.a, triangle.b, triangle.c].map(|vertex| *other_pose * vertex)
                    });
                    eprintln!(
                        "contact geometry tick={tick} part={part} index={index} subshape={subshape} triangle={triangle:?} points={}",
                        manifold.points.len()
                    );
                }
                for (index, manifold) in pair.solver_manifolds().iter().enumerate() {
                    let normal = if own_first {
                        -manifold.data.normal
                    } else {
                        manifold.data.normal
                    };
                    eprintln!(
                        "contact manifold tick={tick} part={part} index={index} normal={normal:?} points={} solver_points={} friction={} restitution={}",
                        manifold.points.len(),
                        manifold.data.solver_contacts.len(),
                        manifold.data.friction,
                        manifold.data.restitution
                    );
                    for (i, point) in manifold.points.iter().enumerate() {
                        let solver = manifold
                            .data
                            .solver_contacts
                            .iter()
                            .find(|c| c.contact_indices()[0] as usize == i);
                        // The resolved anchors move with the bodies. Use the solver's frozen arm
                        // for the normal angular impulse, not a moment about the post-step pose.
                        let anchors_after = solver.map(|c| {
                            let (p1, p2) =
                                manifold.data.solver_contact_world_points(c, &world.bodies);
                            if own_first { (p1, p2) } else { (p2, p1) }
                        });
                        let arm = if own_first {
                            point.data.solver_dp1
                        } else {
                            point.data.solver_dp2
                        };
                        let normal_impulse = point.data.impulse;
                        let normal_moment = arm.cross(normal * normal_impulse);
                        eprintln!(
                            "contact point tick={tick} part={part} index={index} point={i} gap={} solver_gap={:?} anchors_after={anchors_after:?} arm={arm:?} jn={normal_impulse} jt_first={:?} jt_warm_first={:?} jt_warm_world_first={:?} ln={normal_moment:?}",
                            point.dist,
                            solver.map(|c| c.dist),
                            point.data.tangent_impulse,
                            point.data.warmstart_tangent_impulse,
                            point.data.warmstart_tangent_world
                        );
                    }
                }
            }
        }
    }
}
