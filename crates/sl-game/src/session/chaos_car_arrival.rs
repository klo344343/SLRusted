use super::Session;
use crate::chaoscar::arrival::{Arrival, Data};
use crate::geometry::Vec3;

impl Session {
    pub fn set_chaos_car_arrival(&mut self, data: Data) {
        self.chaos_car_arrival = Some(Arrival::new(data));
    }

    pub(super) fn start_chaos_car_arrival(&mut self, now: f64) {
        if let Some(arrival) = &mut self.chaos_car_arrival {
            arrival.trigger(now);
        }
    }

    /// Stock ChaosCarAnimPlayer.LastFrame; zero before the first arrival.
    pub fn chaos_car_arrival_frame(&self, now: f64) -> i32 {
        self.chaos_car_arrival.as_ref().map_or(0, |a| a.frame(now))
    }

    pub(super) fn tick_chaos_car_arrival(&mut self, now: f64) {
        if let Some(arrival) = &mut self.chaos_car_arrival {
            arrival.update(now);
        }
    }

    pub(super) fn chaos_car_arrival_touches(
        &self,
        position: Vec3,
        radius: f32,
        height: f32,
        now: f64,
    ) -> bool {
        let Some(arrival) = &self.chaos_car_arrival else {
            return false;
        };
        if !arrival.active(now) {
            return false;
        }
        let Some(room) = (0..self.rooms.room_count()).find(|&index| {
            self.rooms.room_prefab(index) == Some(arrival.data.room_prefab.as_str())
        }) else {
            return false;
        };
        let Some(room_position) = self.rooms.room_position(room) else {
            return false;
        };
        let Some(room_rotation) = self.rooms.room_rotation(room) else {
            return false;
        };
        arrival.touches(now, room_position, room_rotation, position, radius, height)
    }
}
