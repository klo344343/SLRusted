//! `RoomUtils`: which room, and so which `FacilityZone`, a position is in.

use std::collections::HashMap;

use sl_mapgen::Facility;
use sl_net::ConnectionId;
use sl_physics::PhysicsWorld;

use crate::collision::ELEVATOR_OWNER;
use crate::geometry::{Bounds, Vec3};

/// `MapGeneration.FacilityZone`.
pub mod zone {
    pub const NONE: i32 = 0;
    pub const LIGHT_CONTAINMENT: i32 = 1;
    pub const HEAVY_CONTAINMENT: i32 = 2;
    pub const ENTRANCE: i32 = 3;
    pub const SURFACE: i32 = 4;
    pub const OTHER: i32 = 5;
}

/// `MapGeneration.RoomName` values the game logic names.
pub mod room_name {
    pub const POCKET: i32 = 36;
}

/// `RoomIdentifier.GridScale`.
pub(crate) const GRID_SCALE: Vec3 = [15.0, 100.0, 15.0];
/// `RoomUtils.TryRaycastRoom`: how far up and down room colliders are looked for.
const RAYCAST_DISTANCE: f32 = 15.0;
/// `RoomUtils.RoomDetectionMask`.
pub(crate) const DETECTION_LAYERS: [&str; 3] = ["Default", "InvisibleCollider", "Fence"];

/// `RoomUtils.PositionToCoords` (`Mathf.RoundToInt` rounds halves to even).
pub fn coords(position: Vec3) -> [i32; 3] {
    std::array::from_fn(|i| (position[i] / GRID_SCALE[i]).round_ties_even() as i32)
}

/// `RoomIdentifier.RoomsByCoords`: every room registers the grid cell of its position.
#[derive(Default)]
pub struct Rooms {
    zones: HashMap<[i32; 3], i32>,
    /// The room index registered at each grid cell.
    index: HashMap<[i32; 3], usize>,
    /// (position, zone) of every room by index: what collider owners point to.
    rooms: Vec<(Vec3, i32)>,
    /// The room root's world rotation by index.
    rotations: Vec<[f32; 4]>,
    /// `RoomIdentifier.Name` of every room by index.
    names: Vec<i32>,
    /// The spawned prefab key of every room by index (`SpawnedRoom::prefab`).
    prefabs: Vec<String>,
    /// The mapgen room key (`SpawnedRoom::room`): the key of the room's collider prefab.
    room_keys: Vec<String>,
    bounds: Vec<Option<Bounds>>,
    /// `CurrentRoomPlayerCache.TryGetLastValid`: the zone of the last room each player was in.
    last_known: HashMap<ConnectionId, i32>,
    last_known_room: HashMap<ConnectionId, usize>,
}

impl Rooms {
    pub fn new(facility: &Facility) -> Self {
        Self {
            zones: facility
                .rooms
                .iter()
                .map(|r| (coords(r.position), r.zone))
                .collect(),
            index: facility
                .rooms
                .iter()
                .enumerate()
                .map(|(i, r)| (coords(r.position), i))
                .collect(),
            rooms: facility
                .rooms
                .iter()
                .map(|r| (r.position, r.zone))
                .collect(),
            rotations: facility.rooms.iter().map(|r| r.rotation).collect(),
            names: facility.rooms.iter().map(|r| r.name).collect(),
            prefabs: facility.rooms.iter().map(|r| r.prefab.clone()).collect(),
            room_keys: facility.rooms.iter().map(|r| r.room.clone()).collect(),
            bounds: facility
                .rooms
                .iter()
                .map(|r| r.world_bounds.map(|[min, max]| Bounds { min, max }))
                .collect(),
            last_known: HashMap::new(),
            last_known_room: HashMap::new(),
        }
    }

    /// `RoomIdentifier.Name` of the room at `index`.
    pub fn room_name(&self, index: usize) -> Option<i32> {
        self.names.get(index).copied()
    }

    /// The number of registered rooms.
    pub fn count(&self) -> usize {
        self.rooms.len()
    }

    /// Every room whose `RoomIdentifier.Name` is `name`.
    pub fn rooms_named(&self, name: i32) -> Vec<usize> {
        self.names
            .iter()
            .enumerate()
            .filter(|(_, n)| **n == name)
            .map(|(i, _)| i)
            .collect()
    }

    /// `RoomIdentifier.transform.position` of the room at `index`.
    pub fn room_position(&self, index: usize) -> Option<Vec3> {
        self.rooms.get(index).map(|r| r.0)
    }

    /// The number of generated rooms.
    pub fn room_count(&self) -> usize {
        self.rooms.len()
    }

    /// The room root's world rotation (`Scp3114InitialRagdollSpawner` transforms its local
    /// spawn poses by `foundRoom.transform`).
    pub fn room_rotation(&self, index: usize) -> Option<[f32; 4]> {
        self.rotations.get(index).copied()
    }

    /// The spawned prefab key of the room (`SpawnedRoom::prefab`), for the holiday spawnpoints
    /// `data/world/seasonal.json` keyed by prefab name.
    pub fn room_prefab(&self, index: usize) -> Option<&str> {
        self.prefabs.get(index).map(String::as_str)
    }

    /// The mapgen room key (`SpawnedRoom::room`) of the room at `index`.
    pub fn room_key(&self, index: usize) -> Option<&str> {
        self.room_keys.get(index).map(String::as_str)
    }

    /// Every room's index and world position.
    pub fn all_positions(&self) -> impl Iterator<Item = (usize, Vec3)> + '_ {
        self.rooms.iter().enumerate().map(|(i, (p, _))| (i, *p))
    }

    /// The index of the room whose origin is closest to `position`.
    pub fn nearest_room(&self, position: Vec3) -> Option<usize> {
        self.closest_index(position)
    }

    pub(crate) fn has_renderer_bounds(&self) -> bool {
        self.bounds.iter().any(Option::is_some)
    }

    pub(crate) fn renderer_bounds(&self, index: usize) -> Option<Bounds> {
        self.bounds.get(index).copied().flatten()
    }

    pub(crate) fn grid_room(&self, coords: [i32; 3]) -> Option<usize> {
        self.index.get(&coords).copied()
    }

    /// `RoomUtils.TryGetRoom`: the room index at a position.
    pub fn room_at(&self, position: Vec3, physics: Option<&PhysicsWorld>) -> Option<usize> {
        if let Some(index) = self.grid_room(coords(position)) {
            return Some(index);
        }
        let physics = physics?;
        let mask = physics.layers().mask(&DETECTION_LAYERS);
        for dir in [[0.0, 1.0, 0.0], [0.0, -1.0, 0.0]] {
            let Some(hit) = physics.raycast(position, dir, RAYCAST_DISTANCE, mask) else {
                continue;
            };
            match hit.owner {
                0 => {}
                ELEVATOR_OWNER => {
                    if let Some(index) = self.closest_index(hit.point) {
                        return Some(index);
                    }
                }
                owner => {
                    return self
                        .rooms
                        .get(owner as usize - 1)
                        .map(|_| owner as usize - 1);
                }
            }
        }
        None
    }

    /// `RoomIdentifier.MainCoords` of the room at `position`, or of the nearest room
    /// (`Scp079CameraToy.SetRoom`'s fallback). `[0, 0, 0]` when there are no rooms.
    pub fn main_coords(&self, position: Vec3, physics: Option<&PhysicsWorld>) -> [i8; 3] {
        self.room_at(position, physics)
            .or_else(|| self.closest_index(position))
            .and_then(|i| self.rooms.get(i))
            .map_or([0; 3], |r| coords(r.0).map(|v| v as i8))
    }

    /// The `FacilityZone` of the room at `index` (what collider owners and
    /// `FacilityObjects::blackout_zone` point to).
    pub fn room_zone(&self, index: usize) -> i32 {
        self.rooms.get(index).map_or(zone::NONE, |r| r.1)
    }

    /// `Vector3.GetZone` (`TryGetRoom`): the zone of the room registered at the position's
    /// cell, else of the room whose collider is within 15 m above, else below (multi-cell rooms,
    /// shafts, connectors). A chamber's collider gives the room closest to the hit.
    pub fn zone_at(&self, position: Vec3, physics: Option<&PhysicsWorld>) -> i32 {
        if let Some(z) = self.grid_zone(position) {
            return z;
        }
        let Some(physics) = physics else {
            return zone::NONE;
        };
        let mask = physics.layers().mask(&DETECTION_LAYERS);
        for dir in [[0.0, 1.0, 0.0], [0.0, -1.0, 0.0]] {
            let Some(hit) = physics.raycast(position, dir, RAYCAST_DISTANCE, mask) else {
                continue;
            };
            if let Some(z) = self.zone_from_hit(&hit) {
                return z;
            }
        }
        zone::NONE
    }

    /// `RoomIdentifier.RoomsByCoords` lookup without the collider fallback. `None` means the
    /// position is outside every registered grid cell and `zone_at` would raycast for it.
    pub(crate) fn grid_zone(&self, position: Vec3) -> Option<i32> {
        self.zones.get(&coords(position)).copied()
    }

    /// The zone a `TryRaycastRoom` hit identifies, or `None` for an unowned collider.
    pub(crate) fn zone_from_hit(&self, hit: &sl_physics::Hit) -> Option<i32> {
        match hit.owner {
            0 => None,
            ELEVATOR_OWNER => self.closest(hit.point),
            owner => self.rooms.get(owner as usize - 1).map(|room| room.1),
        }
    }

    /// The raycast filter `TryRaycastRoom` uses. The visibility preparation tags its batched
    /// queries with the same filter so their results match `zone_at`.
    pub(crate) fn detection_mask(physics: &PhysicsWorld) -> sl_physics::Filter {
        physics.layers().mask(&DETECTION_LAYERS).into()
    }

    /// `TryRaycastRoom`'s vertical probe distance.
    pub(crate) const RAY_DISTANCE: f32 = RAYCAST_DISTANCE;

    fn closest_index(&self, position: Vec3) -> Option<usize> {
        self.rooms
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                let d = |p: &Vec3| (0..3).map(|i| (p[i] - position[i]).powi(2)).sum::<f32>();
                d(&a.0).total_cmp(&d(&b.0))
            })
            .map(|(i, _)| i)
    }

    fn closest(&self, position: Vec3) -> Option<i32> {
        self.rooms
            .iter()
            .map(|(p, z)| {
                (
                    (0..3).map(|i| (p[i] - position[i]).powi(2)).sum::<f32>(),
                    *z,
                )
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, z)| z)
    }

    /// `CurrentRoomPlayerCache` update: a player's current zone, remembered while it is valid.
    pub fn track(
        &mut self,
        conn: ConnectionId,
        position: Vec3,
        physics: Option<&PhysicsWorld>,
    ) -> i32 {
        let room = self.room_at(position, physics);
        if let Some(room) = room {
            self.last_known_room.insert(conn, room);
        }
        let zone = room.map_or_else(|| self.zone_at(position, physics), |i| self.room_zone(i));
        if zone != zone::NONE {
            self.last_known.insert(conn, zone);
        }
        zone
    }

    /// `GetLastKnownZone`.
    pub fn last_known_zone(&self, conn: ConnectionId) -> i32 {
        self.last_known.get(&conn).copied().unwrap_or(zone::NONE)
    }

    pub(crate) fn last_known_room(&self, conn: ConnectionId) -> Option<usize> {
        self.last_known_room.get(&conn).copied()
    }

    pub fn forget(&mut self, conn: ConnectionId) {
        self.last_known.remove(&conn);
        self.last_known_room.remove(&conn);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_cells_round_halves_to_even() {
        assert_eq!(coords([7.4, 0.0, -7.4]), [0, 0, 0]);
        assert_eq!(coords([7.5, 49.0, 22.5]), [0, 0, 2]);
        assert_eq!(coords([30.0, -1000.0, -15.0]), [2, -10, -1]);
    }

    #[test]
    fn room_indices_and_names() {
        let mut rooms = Rooms::default();
        rooms.rooms.push(([0.0; 3], zone::LIGHT_CONTAINMENT));
        rooms.rooms.push(([15.0; 3], zone::HEAVY_CONTAINMENT));
        rooms.names = vec![0, 7];
        rooms.index.insert(coords([0.0; 3]), 0);
        assert_eq!(rooms.room_at([0.0; 3], None), Some(0));
        assert_eq!(rooms.room_at([15.0; 3], None), None);
        assert_eq!(rooms.rooms_named(7), vec![1]);
        assert_eq!(rooms.room_name(1), Some(7));
        assert_eq!(rooms.room_position(1), Some([15.0; 3]));
        assert_eq!(rooms.room_zone(1), zone::HEAVY_CONTAINMENT);
        assert_eq!(rooms.room_zone(2), zone::NONE);
    }

    #[test]
    fn last_known_zone_survives_unknown_cells() {
        let mut rooms = Rooms::default();
        rooms.zones.insert([0, 0, 0], zone::LIGHT_CONTAINMENT);
        assert_eq!(
            rooms.track(1, [1.0, 1.0, 1.0], None),
            zone::LIGHT_CONTAINMENT
        );
        assert_eq!(rooms.track(1, [500.0, 1.0, 1.0], None), zone::NONE);
        assert_eq!(rooms.last_known_zone(1), zone::LIGHT_CONTAINMENT);
        rooms.forget(1);
        assert_eq!(rooms.last_known_zone(1), zone::NONE);
    }
}
