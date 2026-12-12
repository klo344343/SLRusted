//! Match the gravity displacement of a single Unity step for an unobstructed inventory drop.

use std::collections::HashSet;

use rapier3d::parry::{bounding_volume::BoundingVolume, query};
use rapier3d::prelude as r;

pub(super) fn finish(
    world: &mut r::PhysicsWorld,
    falls: &mut Vec<r::RigidBodyHandle>,
    transported: &HashSet<r::RigidBodyHandle>,
) {
    let params = world.integration_parameters;
    // This is for the single outer step, not a sequence of CCD TOI passes.
    if falls.is_empty() || params.max_ccd_substeps > 1 || params.num_solver_iterations <= 1 {
        return;
    }
    let n = params.num_solver_iterations as f32;
    // Both solvers advance velocity before position. With N equal substeps Rapier's
    // gravity term is a*h²*(N+1)/(2N); Unity's single step uses a*h².
    let correction = world.gravity * (params.dt * params.dt * (1.0 - n.recip()) / 2.0);
    // Decide against one post-solver snapshot. Publishing a correction while testing
    // another pickup would make the obstacle check depend on spawn order.
    falls.retain(|&handle| {
        let body = &world.bodies[handle];
        if !body.is_enabled() || body.is_sleeping() || transported.contains(&handle) {
            return false;
        }
        let delta = correction * body.gravity_scale();
        if delta == r::Vector::ZERO {
            return true;
        }
        // Leave Rapier's contact and CCD results alone. Also check the extra displacement
        // before moving: a contact not yet detected by the solver must not be crossed.
        if body.colliders().iter().any(|&part| {
            world
                .contact_pairs_with(part)
                .any(|p| p.has_any_active_contact())
                || blocked(world, handle, part, delta)
        }) {
            return false;
        }
        true
    });
    for &handle in falls.iter() {
        let body = &world.bodies[handle];
        let translation = body.translation() + correction * body.gravity_scale();
        world.bodies[handle].set_translation(translation, false);
        // Keep the published body, part poses and BVH in sync even between fixed steps.
        let body = &world.bodies[handle];
        for &part in body.colliders() {
            let collider = &mut world.colliders[part];
            if let Some(local) = collider.position_wrt_parent() {
                collider.set_position(body.position() * local);
            }
            if collider.is_enabled() {
                let aabb = collider.compute_broad_phase_aabb(&params, &world.bodies);
                world.broad_phase.set_aabb(&params, part, aabb);
            }
        }
    }
}

fn blocked(
    world: &r::PhysicsWorld,
    body: r::RigidBodyHandle,
    part: r::ColliderHandle,
    delta: r::Vector,
) -> bool {
    let collider = &world.colliders[part];
    if !collider.is_enabled() || collider.is_sensor() {
        return false;
    }
    let prediction = world.integration_parameters.prediction_distance();
    let aabb = collider.compute_collision_aabb(prediction);
    let swept = aabb.merged(&aabb.translated(delta));
    let filter = r::QueryFilter {
        exclude_rigid_body: Some(body),
        groups: Some(collider.collision_groups()),
        ..r::QueryFilter::default().exclude_sensors()
    };
    world
        .intersect_aabb_conservative(swept, filter)
        .any(|(_, other)| {
            other.is_enabled()
                && collider.solver_groups().test(other.solver_groups())
                && !matches!(
                    query::cast_shapes(
                        collider.position(),
                        delta,
                        collider.shape(),
                        other.position(),
                        r::Vector::ZERO,
                        other.shape(),
                        query::ShapeCastOptions {
                            max_time_of_impact: 1.0,
                            target_distance: prediction
                                + collider.contact_skin()
                                + other.contact_skin(),
                            ..Default::default()
                        },
                    ),
                    Ok(None)
                )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn correction_checks_other_falls_before_moving_any_of_them() {
        for reverse in [false, true] {
            let mut world = r::PhysicsWorld::default();
            world.integration_parameters.dt = 0.02;
            world.integration_parameters.normalized_prediction_distance = 0.002;
            let add = |world: &mut r::PhysicsWorld, y| {
                let body =
                    world.insert_body(r::RigidBodyBuilder::dynamic().translation(r::Vector::Y * y));
                world.insert_collider(r::ColliderBuilder::ball(0.1), Some(body));
                body
            };
            let lower = add(&mut world, 0.0);
            let upper = add(&mut world, 0.203);
            let mut falls = if reverse {
                vec![upper, lower]
            } else {
                vec![lower, upper]
            };
            let dt = world.integration_parameters.dt;
            world.integration_parameters.dt = 0.0;
            world.step();
            world.integration_parameters.dt = dt;
            finish(&mut world, &mut falls, &HashSet::new());
            assert_eq!(falls, vec![lower]);
            assert_eq!(world.bodies[upper].translation().y, 0.203);
            assert!(world.bodies[lower].translation().y < 0.0);
        }
    }

    #[test]
    fn active_solver_contact_keeps_the_post_step_pose_and_velocity() {
        let mut world = r::PhysicsWorld::default();
        world.integration_parameters.dt = 0.02;
        world.insert_collider(
            r::ColliderBuilder::cuboid(1.0, 0.05, 1.0).translation(r::Vector::Y * -0.05),
            None,
        );
        // Start slightly overlapping and moving towards the floor: Rapier, not finish(),
        // owns the resulting motion for this step.
        let body = world.insert_body(
            r::RigidBodyBuilder::dynamic()
                .translation(r::Vector::Y * 0.099)
                .linvel(-r::Vector::Y),
        );
        let part = world.insert_collider(r::ColliderBuilder::ball(0.1), Some(body));
        world.step();
        assert!(
            world
                .contact_pairs_with(part)
                .any(|pair| pair.has_any_active_contact())
        );
        let (pose, linvel, angvel) = (
            *world.bodies[body].position(),
            world.bodies[body].linvel(),
            world.bodies[body].angvel(),
        );
        let mut falls = vec![body];
        finish(&mut world, &mut falls, &HashSet::new());
        assert!(falls.is_empty());
        assert_eq!(*world.bodies[body].position(), pose);
        assert_eq!(world.bodies[body].linvel(), linvel);
        assert_eq!(world.bodies[body].angvel(), angvel);
    }

    #[test]
    fn correction_does_not_cross_a_solid_or_resume_after_contact() {
        let mut world = r::PhysicsWorld::default();
        world.integration_parameters.dt = 0.02;
        world.integration_parameters.normalized_prediction_distance = 0.002;
        // Lower face at +3 mm: outside the 2 mm prediction margin at the start,
        // but inside that margin after the extra gravity displacement (1.47 mm).
        world.insert_collider(
            r::ColliderBuilder::cuboid(1.0, 0.05, 1.0).translation(r::Vector::Y * -0.05),
            None,
        );
        let body =
            world.insert_body(r::RigidBodyBuilder::dynamic().translation(r::Vector::Y * 0.103));
        world.insert_collider(r::ColliderBuilder::ball(0.1), Some(body));
        let dt = world.integration_parameters.dt;
        world.integration_parameters.dt = 0.0;
        world.step(); // Publish the test geometry without integrating it.
        world.integration_parameters.dt = dt;
        let before = *world.bodies[body].position();
        let mut falls = vec![body];
        finish(&mut world, &mut falls, &HashSet::new());
        assert_eq!(*world.bodies[body].position(), before);
        assert!(falls.is_empty());
        // Removing the obstacle later must not restart the one-shot fall correction.
        world.bodies[body].set_translation(r::Vector::Y, false);
        finish(&mut world, &mut falls, &HashSet::new());
        assert_eq!(world.bodies[body].translation(), r::Vector::Y);
    }
}
