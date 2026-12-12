use std::{cmp::Ordering, collections::HashMap, sync::Mutex};

use rapier3d::prelude as r;

use crate::math::Vec3;

/// A solid Rapier collider pair that started touching, from an item's perspective.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ItemContact {
    pub net_id: u32,
    pub other_item: Option<u32>,
    pub mass: f32,
    pub position: Vec3,
    /// Points from the other collider toward this item.
    pub normal: Vec3,
    /// Item velocity minus the other body's velocity at the contact before solving.
    pub relative_velocity: Vec3,
    /// Scaled time from this fixed step to the end of the dynamics update.
    pub seconds_before_update: f64,
}

impl ItemContact {
    pub(super) fn compare(&self, other: &Self) -> Ordering {
        self.net_id
            .cmp(&other.net_id)
            .then_with(|| self.other_item.cmp(&other.other_item))
            .then_with(|| {
                self.position
                    .iter()
                    .zip(other.position)
                    .map(|(left, right)| left.total_cmp(&right))
                    .find(|ordering| ordering.is_ne())
                    .unwrap_or(Ordering::Equal)
            })
    }
}

pub(super) struct ContactStarts<'a> {
    items: &'a HashMap<u32, r::RigidBodyHandle>,
    seconds_before_update: f64,
    output: Mutex<&'a mut Vec<ItemContact>>,
}

impl<'a> ContactStarts<'a> {
    pub(super) fn new(
        items: &'a HashMap<u32, r::RigidBodyHandle>,
        seconds_before_update: f64,
        output: &'a mut Vec<ItemContact>,
    ) -> Self {
        Self {
            items,
            seconds_before_update,
            output: Mutex::new(output),
        }
    }
}

impl r::EventHandler for ContactStarts<'_> {
    fn handle_collision_event(
        &self,
        bodies: &r::RigidBodySet,
        _colliders: &r::ColliderSet,
        event: r::CollisionEvent,
        pair: Option<&r::ContactPair>,
    ) {
        let (r::CollisionEvent::Started(..), Some(pair)) = (event, pair) else {
            return;
        };
        let Some((manifold, contact)) = pair
            .manifolds()
            .iter()
            .flat_map(|m| {
                m.data
                    .solver_contacts
                    .iter()
                    .map(move |contact| (&m.data, contact))
            })
            .min_by(|(_, a), (_, b)| a.dist.total_cmp(&b.dist))
        else {
            return;
        };
        let handles = [manifold.rigid_body1, manifold.rigid_body2];
        let sides = handles.map(|handle| handle.and_then(|h| bodies.get(h)));
        let ids = std::array::from_fn::<_, 2, _>(|side| {
            let body = sides[side]?;
            let id = body.user_data as u32;
            (self.items.get(&id).copied() == handles[side]).then_some(id)
        });
        let (first, second) = manifold.solver_contact_world_points(contact, bodies);
        let position = (first + second) * 0.5;
        let velocity = |side: usize, point| {
            sides[side].map_or(r::Vector::ZERO, |body| body.velocity_at_point(point))
        };
        let relative = velocity(0, first) - velocity(1, second);
        for (side, normal, relative_velocity) in [
            (0, -manifold.normal, relative),
            (1, manifold.normal, -relative),
        ] {
            if let (Some(net_id), Some(body)) = (ids[side], sides[side]) {
                self.output
                    .lock()
                    .expect("physics contact event buffer")
                    .push(ItemContact {
                        net_id,
                        other_item: ids[1 - side],
                        mass: body.mass(),
                        position: position.to_array(),
                        normal: normal.to_array(),
                        relative_velocity: relative_velocity.to_array(),
                        seconds_before_update: self.seconds_before_update,
                    });
            }
        }
    }

    fn handle_contact_force_event(
        &self,
        _: f32,
        _: &r::RigidBodySet,
        _: &r::ColliderSet,
        _: &r::ContactPair,
        _: f32,
    ) {
    }

    fn handle_soft_body_tear_event(&self, _: &r::SoftBodySet, _: &r::SoftBodyTearEvent) {}
}

#[derive(Clone, Copy)]
pub(super) struct Contacts {
    pub gravity: r::Vector,
    pub dt: f32,
    pub bounce_threshold: Option<f32>,
    pub legacy_patch_friction: bool,
}

impl r::PhysicsHooks for Contacts {
    fn modify_solver_contacts(&self, context: &mut r::ContactModificationContext<'_>) {
        let first = &context.colliders[context.collider1];
        let second = &context.colliders[context.collider2];
        let first_body = context
            .rigid_body1
            .and_then(|body| context.bodies.get(body));
        let second_body = context
            .rigid_body2
            .and_then(|body| context.bodies.get(body));
        let Some(contact) = context.rigid_mut() else {
            return;
        };
        // PhysX's legacy patch solver can apply the accumulated normal force to two friction
        // anchors. The official box-on-box fixture reproduces that behavior. Single-point
        // contacts and other shape combinations keep Rapier's native coefficient.
        let anchors = if self.legacy_patch_friction
            && first.shape().as_cuboid().is_some()
            && second.shape().as_cuboid().is_some()
            && contact.solver_contacts.len() >= 2
        {
            2.0
        } else {
            1.0
        };
        let normal = *contact.normal;
        let delta_velocity = |a, b| {
            second_body.map_or(r::Vector::ZERO, |body| body.velocity_at_point(b))
                - first_body.map_or(r::Vector::ZERO, |body| body.velocity_at_point(a))
        };

        let velocity = contact
            .solver_contacts
            .iter()
            .map(|point| delta_velocity(point.anchor1, point.anchor2));
        if *contact.restitution > 0.0
            && let Some(min_speed) = self.bounce_threshold
            && velocity.clone().all(|v| -v.dot(normal) < min_speed)
        {
            *contact.restitution = 0.0;
        }
        let static1 = f32::from_bits(first.user_data as u32);
        let static2 = f32::from_bits(second.user_data as u32);
        *contact.friction *= anchors;
        if static1 == first.friction() && static2 == second.friction() {
            return;
        }
        // Rapier has one coefficient per manifold. Use grip once the tangential motion can be
        // stopped within one step of the kinetic-friction budget on a gravity-supported surface.
        // This approximates the transition to the PhysX static friction regime.
        let stop_speed = *contact.friction * self.gravity.dot(normal).abs() * self.dt;
        if velocity
            .map(|v| (v - normal * v.dot(normal)).length_squared())
            .all(|speed| speed <= stop_speed * stop_speed)
        {
            *contact.friction = anchors
                * r::CoefficientCombineRule::combine(
                    static1,
                    static2,
                    first.friction_combine_rule(),
                    second.friction_combine_rule(),
                );
        }
    }
}
