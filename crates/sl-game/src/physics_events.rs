//! Authoritative physics samples for consumers running on the gameplay tick.

use sl_net::server::ConnectionId;
use sl_physics::dynamics::ItemContact;

use crate::geometry::Vec3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MovementEvent {
    pub connection: ConnectionId,
    pub net_id: u32,
    pub role: i8,
    pub role_started_at: f64,
    pub network_time: f64,
    pub simulation_time: f64,
    pub simulation_dt: f32,
    /// World-space positions around this motor update, after any platform carry.
    pub from: Vec3,
    pub to: Vec3,
    /// FPC movement state after stamina and movement modifiers.
    pub movement_state: u8,
    pub max_horizontal_speed: f32,
    pub was_grounded: bool,
    pub grounded: bool,
    pub noclip: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PickupContactEvent {
    pub item_type: i32,
    /// Network time of the gameplay update publishing this batch.
    pub network_time: f64,
    /// Scaled time of the fixed substep that detected the contact.
    pub simulation_time: f64,
    pub contact: ItemContact,
}

/// A batch is available after pickup dynamics and motor updates in the same gameplay tick.
/// The next update clears it even when the simulation has no work.
#[derive(Default)]
pub struct PhysicsEvents {
    pub(crate) movement: Vec<MovementEvent>,
    pub(crate) pickup_contacts: Vec<PickupContactEvent>,
}

impl PhysicsEvents {
    pub fn movement(&self) -> &[MovementEvent] {
        &self.movement
    }

    pub fn pickup_contacts(&self) -> &[PickupContactEvent] {
        &self.pickup_contacts
    }

    pub(crate) fn clear(&mut self) {
        self.movement.clear();
        self.pickup_contacts.clear();
    }
}
