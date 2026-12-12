//! Relative positioning: positions travel as an offset from the closest waypoint
//! (`RelativePosition`), so they stay precise in a 16-bit fixed point format.
//!
//! The waypoints here are the `NetIdWaypoint`s of spawned objects (clients number them from 32
//! in the order of their net ids, so both sides agree on the ids without sending them) and the
//! movable waypoints of elevator chambers (`ElevatorWaypoint`), whose ids are synced and which
//! take every position inside the chamber's bounds.

use std::collections::{BTreeMap, HashMap, VecDeque};

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};
use sl_physics::dynamics::Motion;
use sl_physics::math::{Affine, q_from_affine};

use crate::geometry::{Vec3, add, multiply, normalize_quaternion, sub};

/// `NetIdWaypoint.Offset`.
const FIRST_ID: u8 = 32;
/// `RelativePosition.Accuracy`.
const ACCURACY: f32 = 256.0;
/// `AdminToyWaypoint.BacktrackFrameCount` and `BacktrackFixedUpdateCooldown + 1`.
const TOY_POSE_SAMPLES: usize = 15;
const TOY_SAMPLE_STEPS: f64 = 4.0;

#[derive(Clone, Debug, Default)]
pub struct Waypoints {
    /// (waypoint id, world position).
    list: Vec<(u8, [f32; 3])>,
    movable: Vec<Movable>,
    lockers: BTreeMap<u8, (LockerFrame, bool)>,
    /// `AdminToyWaypoint`s of spawned `WaypointToy`s.
    toy: Vec<AdminToyWaypoint>,
    toy_history: HashMap<u8, VecDeque<ToyPose>>,
    toy_sample_slot: Option<u64>,
    toy_sample_period: f64,
}

/// `LockerWaypoint`: a moving transform with a pickup-selection AABB, not an elevator.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LockerFrame {
    pub pose: Affine,
    pub center: Vec3,
    pub extents: Vec3,
}

impl LockerFrame {
    pub(crate) fn bounds(self) -> (Vec3, Vec3) {
        let rotation = q_from_affine(&self.pose);
        let center = add(self.pose.point([0.0; 3]), rotate(rotation, self.center));
        // Unity's LockerWaypoint rotates the extent vector, then takes its component-wise abs.
        let extent = rotate(rotation, self.extents).map(f32::abs);
        (center, extent)
    }

    pub(crate) fn contains(self, position: Vec3) -> bool {
        let (center, extent) = self.bounds();
        sub(position, center)
            .into_iter()
            .zip(extent)
            .all(|(v, e)| v.abs() <= e)
    }
}

#[derive(Clone, Copy, Debug)]
struct ToyPose {
    position: Vec3,
    rotation: [f32; 4],
}

impl ToyPose {
    fn interpolate(self, older: Self, fraction: f32) -> Self {
        let facing: f32 = self
            .rotation
            .into_iter()
            .zip(older.rotation)
            .map(|(a, b)| a * b)
            .sum();
        let older_rotation = if facing < 0.0 {
            older.rotation.map(|v| -v)
        } else {
            older.rotation
        };
        Self {
            position: std::array::from_fn(|i| {
                self.position[i] + (older.position[i] - self.position[i]) * fraction
            }),
            rotation: normalize_quaternion(std::array::from_fn(|i| {
                self.rotation[i] + (older_rotation[i] - self.rotation[i]) * fraction
            })),
        }
    }
}

/// An `AdminToyWaypoint`: the waypoint of a `WaypointToy`, with the toy's bounds, priority and
/// pose. Its ids share the `WaypointBase` table with the net-id and elevator waypoints.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AdminToyWaypoint {
    pub id: u8,
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    /// `WaypointToy.BoundsSize`.
    pub size: [f32; 3],
    /// `AdminToyWaypoint.Priority`.
    pub priority: f32,
    pub is_static: bool,
}

impl AdminToyWaypoint {
    /// `AdminToyWaypoint.SqrDistanceTo`.
    fn sqr_distance_to(&self, pos: [f32; 3]) -> f32 {
        // `Priority * Priority * Mathf.Sign(Priority)`; `Mathf.Sign(0)` is 1.
        let num = self.priority * self.priority * if self.priority < 0.0 { -1.0 } else { 1.0 };
        let v = sub(self.position, pos);
        if self.is_static {
            return crate::geometry::dot(v, v) - num;
        }
        let local = rotate(conjugate(self.rotation), v);
        let offset = [
            self.size[0] / 2.0 - local[0].abs(),
            self.size[1] / 2.0 - local[1].abs(),
            self.size[2] / 2.0 - local[2].abs(),
        ];
        if offset.iter().all(|o| *o >= 0.0) {
            crate::geometry::dot(local, local) - num
        } else {
            f32::MAX
        }
    }
}

/// An `ElevatorWaypoint`: the chamber's pose and its bounds (center local to the chamber, size).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Movable {
    id: u8,
    position: [f32; 3],
    rotation: [f32; 4],
    center: [f32; 3],
    size: [f32; 3],
    radius_squared: f32,
    /// The chamber's pose and velocity at the fixed physics step it was sampled at.
    physics_motion: Option<Motion>,
}

fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    crate::geometry::rotate(q, v)
}

fn conjugate(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

impl Movable {
    fn local(&self, pos: [f32; 3]) -> [f32; 3] {
        rotate(conjugate(self.rotation), sub(pos, self.position))
    }

    /// `ElevatorChamber.WorldspaceBounds.Contains`.
    fn contains(&self, pos: [f32; 3]) -> bool {
        if crate::geometry::sqr_distance(self.position, pos) > self.radius_squared {
            return false;
        }
        let local = sub(self.local(pos), self.center);
        (0..3).all(|i| local[i].abs() <= self.size[i] / 2.0)
    }

    fn at_physics_sample(mut self) -> Self {
        if let Some(motion) = self.physics_motion {
            self.position = motion.position;
            self.rotation = motion.rotation;
        }
        self
    }

    fn relative(&self, local: [f32; 3]) -> RelativePosition {
        let (x, ok_x) = compress(local[0]);
        let (y, ok_y) = compress(local[1]);
        let (z, ok_z) = compress(local[2]);
        RelativePosition {
            waypoint: self.id,
            x,
            y,
            z,
            out_of_range: !(ok_x && ok_y && ok_z),
        }
    }

    fn map_motion(self, from: Self, motion: Motion) -> Motion {
        if self.position == from.position && self.rotation == from.rotation {
            return motion;
        }
        let delta = multiply(self.rotation, conjugate(from.rotation));
        Motion {
            position: add(
                self.position,
                rotate(self.rotation, from.local(motion.position)),
            ),
            rotation: multiply(delta, motion.rotation),
            velocity: rotate(delta, motion.velocity),
            angular_velocity: rotate(delta, motion.angular_velocity),
            sleeping: motion.sleeping,
        }
    }
}

/// `movable_sample`: the waypoint id, its gameplay pose, its rotation and the fixed-step pose
/// with the chamber's velocity.
pub(crate) type MovableSample = (u8, [f32; 3], [f32; 4], Option<Motion>);

/// A `RelativePosition`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelativePosition {
    pub waypoint: u8,
    pub x: i16,
    pub y: i16,
    pub z: i16,
    pub out_of_range: bool,
}

fn compress(v: f32) -> (i16, bool) {
    let n = v * ACCURACY;
    if n < -32768.0 {
        (i16::MIN, false)
    } else if n > 32767.0 {
        (i16::MAX, false)
    } else {
        // `(short)num` truncates toward zero.
        (n as i16, true)
    }
}

impl Waypoints {
    /// `NetIdWaypoint.Update`: ids by ascending net id. `objects` are (net id, world position).
    pub fn from_net_ids(mut objects: Vec<(u32, [f32; 3])>) -> Self {
        objects.sort_by_key(|(net_id, _)| *net_id);
        let list = objects
            .into_iter()
            .take(255 - FIRST_ID as usize)
            .enumerate()
            .map(|(i, (_, p))| (FIRST_ID + i as u8, p))
            .collect();
        Self {
            list,
            ..Self::default()
        }
    }

    /// `WaypointBase.TryGetWaypoint`: whether the id resolves to a static, movable or toy anchor.
    pub fn has(&self, id: u8) -> bool {
        self.list.iter().any(|(i, _)| *i == id)
            || self.movable.iter().any(|m| m.id == id)
            || self.toy.iter().any(|t| t.id == id)
            || self.lockers.contains_key(&id)
    }

    /// `WaypointBase.FindFreeId`: the first id in 1..=254 no waypoint holds. `AssignSelfToList`
    /// limits the table to 254 waypoints, so one is always free.
    pub fn claim_id(&self) -> Option<u8> {
        (1..=254u8).find(|&id| !self.has(id))
    }

    pub(crate) fn set_locker_frame(&mut self, id: u8, frame: LockerFrame, active: bool) {
        // Keep the ID reserved after the zero assignment, as LockerWaypoint does.
        self.lockers.insert(id, (frame, active));
    }

    /// `AdminToyWaypoint.ServerAssignId`: claims an id and adds the toy's waypoint.
    pub fn add_toy_waypoint(
        &mut self,
        position: [f32; 3],
        rotation: [f32; 4],
        size: [f32; 3],
        priority: f32,
        is_static: bool,
    ) -> Option<u8> {
        let id = self.claim_id()?;
        self.toy.push(AdminToyWaypoint {
            id,
            position,
            rotation,
            size,
            priority,
            is_static,
        });
        Some(id)
    }

    /// `WaypointBase.OnDestroy`: frees a toy waypoint's id.
    pub fn remove_toy_waypoint(&mut self, id: u8) -> bool {
        let before = self.toy.len();
        self.toy.retain(|t| t.id != id);
        self.toy_history.remove(&id);
        self.toy.len() != before
    }

    /// `AdminToyWaypoint.IsStatic`/`Priority` changes (the toy's `LateUpdate`).
    pub fn set_toy_waypoint_params(&mut self, id: u8, priority: f32, is_static: bool) {
        if let Some(t) = self.toy.iter_mut().find(|t| t.id == id) {
            if t.is_static != is_static {
                self.toy_history.remove(&id);
            }
            t.priority = priority;
            t.is_static = is_static;
        }
    }

    /// `WaypointToy.BoundsSize`.
    pub fn set_toy_waypoint_size(&mut self, id: u8, size: [f32; 3]) {
        if let Some(t) = self.toy.iter_mut().find(|t| t.id == id) {
            t.size = size;
        }
    }

    /// `WaypointToy.UpdateWaypointChildren`: the waypoint's pose follows the toy's transform.
    pub fn move_toy_waypoint(&mut self, id: u8, position: [f32; 3], rotation: [f32; 4]) {
        if let Some(t) = self.toy.iter_mut().find(|t| t.id == id) {
            t.position = position;
            t.rotation = rotation;
        }
    }

    /// Sample movable admin toy transforms on the cadence of `AdminToyWaypoint.FixedUpdate`.
    pub(crate) fn sample_toy_history(&mut self, simulation_now: f64, fixed_step: f64) {
        if self.toy.is_empty() {
            return;
        }
        let period = fixed_step * TOY_SAMPLE_STEPS;
        let slot = (simulation_now / period + 1e-6) as u64;
        if self.toy_sample_slot == Some(slot) {
            return;
        }
        self.toy_sample_period = period;
        self.toy_sample_slot = Some(slot);
        for toy in self.toy.iter().filter(|toy| !toy.is_static) {
            let history = self.toy_history.entry(toy.id).or_default();
            if history.len() == TOY_POSE_SAMPLES {
                history.pop_back();
            }
            history.push_front(ToyPose {
                position: toy.position,
                rotation: toy.rotation,
            });
        }
    }

    /// `WaypointBacktracker`: only admin toys keep a negative-time transform. Resolve in that
    /// frame for the shot without changing the live transform used by movement or replication.
    pub(crate) fn shot_frame(
        &self,
        relative: &RelativePosition,
        rotation: [f32; 4],
        lag: f64,
    ) -> (Vec3, [f32; 4]) {
        let Some(history) = self.toy_history.get(&relative.waypoint) else {
            return (
                self.world(relative),
                self.world_rotation(relative.waypoint, rotation),
            );
        };
        let age = (lag / self.toy_sample_period).clamp(0.0, (history.len() - 1) as f64);
        let frame = age.floor() as usize;
        let older = (frame + 1).min(history.len() - 1);
        let pose = history[frame].interpolate(history[older], (age - frame as f64) as f32);
        (
            add(pose.position, rotate(pose.rotation, relative.offset())),
            multiply(pose.rotation, rotation),
        )
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Whether `id` is a movable waypoint (an elevator chamber).
    pub fn is_movable(&self, id: u8) -> bool {
        self.movable.iter().any(|m| m.id == id)
    }

    /// `ElevatorChamber.WorldspaceBounds.Contains`, including the surface cabins.
    pub fn inside_elevator(&self, position: [f32; 3]) -> bool {
        self.movable.iter().any(|m| m.contains(position))
    }

    /// None for a non-cabin frame; a cabin's membership is determined by its actual bounds.
    pub(crate) fn cabin_contains(&self, waypoint: u8, position: Vec3) -> Option<bool> {
        self.movable
            .iter()
            .find(|m| m.id == waypoint)
            .map(|m| m.contains(position))
    }

    /// Places a movable waypoint (an elevator chamber).
    pub fn set_movable(
        &mut self,
        id: u8,
        position: [f32; 3],
        rotation: [f32; 4],
        center: [f32; 3],
        size: [f32; 3],
    ) {
        let m = Movable {
            id,
            position,
            rotation,
            center,
            size,
            radius_squared: (0..3)
                .map(|i| (center[i].abs() + size[i] / 2.0).powi(2))
                .sum(),
            physics_motion: None,
        };
        match self.movable.iter_mut().find(|x| x.id == id) {
            Some(x) => {
                *x = Movable {
                    physics_motion: x.physics_motion,
                    ..m
                }
            }
            None => self.movable.push(m),
        }
    }

    pub fn set_physics_sample(&mut self, id: u8, motion: Motion) {
        if let Some(m) = self.movable.iter_mut().find(|m| m.id == id) {
            m.physics_motion = Some(motion);
        }
    }

    /// An incoming world pose is expressed in the gameplay waypoint. Place the new rigid
    /// body at the same local pose using the chamber's current fixed-step sample.
    pub fn spawn_motion(&self, motion: Motion) -> Motion {
        self.movable
            .iter()
            .rev()
            .find(|m| m.physics_motion.is_some() && m.contains(motion.position))
            .map_or(motion, |m| m.at_physics_sample().map_motion(*m, motion))
    }

    /// The movable waypoint whose gameplay bounds contain `position`: `(id, gameplay pose,
    /// fixed-step sample with the chamber velocity)`. Only used by the physics traces.
    pub(crate) fn movable_sample(&self, position: [f32; 3]) -> Option<MovableSample> {
        self.movable
            .iter()
            .rev()
            .find(|m| m.contains(position))
            .map(|m| (m.id, m.position, m.rotation, m.physics_motion))
    }

    /// Select and encode the waypoint in the same space and at the same time as the body.
    /// The gameplay pose is needed for proximity checks and world collision queries.
    pub fn project_physics(&self, motion: Motion) -> (Motion, RelativePosition) {
        let (motion, relative) = self.project_pickup(motion);
        (
            motion,
            relative.unwrap_or_else(|| self.relative_static(motion.position)),
        )
    }

    pub(crate) fn project_pickup(&self, motion: Motion) -> (Motion, Option<RelativePosition>) {
        for &m in self.movable.iter().rev() {
            let sampled = m.at_physics_sample();
            if sampled.contains(motion.position) {
                return (
                    m.map_motion(sampled, motion),
                    Some(m.relative(sampled.local(motion.position))),
                );
            }
        }
        (motion, None)
    }

    /// Pickup snapshots prefer the active locker frame. Do not change player/elevator routing.
    pub(crate) fn relative_pickup(&self, pos: Vec3) -> RelativePosition {
        self.locker_relative(pos)
            .unwrap_or_else(|| self.relative(pos))
    }

    pub(crate) fn locker_relative(&self, pos: Vec3) -> Option<RelativePosition> {
        self.lockers
            .iter()
            .rev()
            .find_map(|(&id, &(frame, active))| {
                if !active || !frame.contains(pos) {
                    return None;
                }
                let [x, y, z] = frame.pose.inverse()?.point(pos).map(compress);
                Some(RelativePosition {
                    waypoint: id,
                    x: x.0,
                    y: y.0,
                    z: z.0,
                    out_of_range: !(x.1 && y.1 && z.1),
                })
            })
    }

    /// `new RelativePosition(worldPos)`: the closest waypoint (the last of equals), or id 0; an
    /// elevator chamber the position is in comes first.
    pub fn relative(&self, pos: [f32; 3]) -> RelativePosition {
        if let Some(m) = self.movable.iter().rev().find(|m| m.contains(pos)) {
            return m.relative(m.local(pos));
        }
        self.relative_static(pos)
    }

    pub(crate) fn relative_static(&self, pos: [f32; 3]) -> RelativePosition {
        let mut best = (f32::MAX, None);
        for (id, p) in &self.list {
            let d: f32 = (0..3).map(|i| (pos[i] - p[i]).powi(2)).sum();
            if d <= best.0 {
                best = (d, Some((*id, *p)));
            }
        }
        for t in &self.toy {
            let d = t.sqr_distance_to(pos);
            if d < f32::MAX && d <= best.0 {
                best = (d, Some((t.id, t.position)));
            }
        }
        let Some((waypoint, origin)) = best.1 else {
            return RelativePosition {
                waypoint: 0,
                x: 0,
                y: 0,
                z: 0,
                out_of_range: false,
            };
        };
        // A toy waypoint expresses the offset in its own rotated frame
        // (`AdminToyWaypoint.GetRelativePosition`).
        let offset = match self.toy.iter().find(|t| t.id == waypoint) {
            Some(t) => rotate(conjugate(t.rotation), sub(pos, t.position)),
            None => sub(pos, origin),
        };
        let (x, ok_x) = compress(offset[0]);
        let (y, ok_y) = compress(offset[1]);
        let (z, ok_z) = compress(offset[2]);
        RelativePosition {
            waypoint,
            x,
            y,
            z,
            out_of_range: !(ok_x && ok_y && ok_z),
        }
    }

    /// Whether a position is inside any elevator chamber's bounds
    /// (`ElevatorChamber.WorldspaceBounds.Contains`).
    pub fn in_movable(&self, position: [f32; 3]) -> bool {
        self.movable.iter().any(|m| m.contains(position))
    }

    /// `RelativePosition.Position`.
    pub fn world(&self, rel: &RelativePosition) -> [f32; 3] {
        let offset = rel.offset();
        if let Some((frame, _)) = self.lockers.get(&rel.waypoint) {
            return frame.pose.point(offset);
        }
        if let Some(m) = self.movable.iter().find(|m| m.id == rel.waypoint) {
            return crate::geometry::add(m.position, rotate(m.rotation, offset));
        }
        if let Some(t) = self.toy.iter().find(|t| t.id == rel.waypoint) {
            return crate::geometry::add(t.position, rotate(t.rotation, offset));
        }
        match self.list.iter().find(|(id, _)| *id == rel.waypoint) {
            Some((_, p)) => std::array::from_fn(|i| p[i] + offset[i]),
            None => offset,
        }
    }

    /// `WaypointBase.GetRelativeRotation`: movable waypoints and admin toys change orientation.
    pub(crate) fn relative_rotation(&self, id: u8, rotation: [f32; 4]) -> [f32; 4] {
        self.frame_rotation(id).map_or(rotation, |frame| {
            crate::geometry::multiply(conjugate(frame), rotation)
        })
    }

    /// `WaypointBase.GetWorldRotation`: movable waypoints and admin toys change orientation.
    pub fn world_rotation(&self, id: u8, rotation: [f32; 4]) -> [f32; 4] {
        self.frame_rotation(id)
            .map_or(rotation, |frame| crate::geometry::multiply(frame, rotation))
    }

    fn frame_rotation(&self, id: u8) -> Option<[f32; 4]> {
        self.movable
            .iter()
            .find(|m| m.id == id)
            .map(|m| m.rotation)
            .or_else(|| self.toy.iter().find(|t| t.id == id).map(|t| t.rotation))
            .or_else(|| {
                self.lockers
                    .get(&id)
                    .map(|(frame, _)| q_from_affine(&frame.pose))
            })
    }

    /// `WaypointBase.GetWorldRotation(id, Quaternion.Euler(0, yaw, 0)).eulerAngles.y`.
    /// `FpcMouseLook` syncs the look yaw relative to the waypoint the player is in, so a look
    /// inside a rotated chamber or toy is expressed in that waypoint's frame.
    pub fn world_yaw(&self, id: u8, yaw: f32) -> f32 {
        if self.frame_rotation(id).is_some() {
            crate::geometry::yaw_of(self.world_rotation(id, crate::geometry::yaw_rotation(yaw)))
        } else {
            yaw
        }
    }

    /// `WaypointBase.GetRelativeRotation(id, Quaternion.Euler(0, yaw, 0)).eulerAngles.y`.
    pub fn relative_yaw(&self, id: u8, yaw: f32) -> f32 {
        if self.frame_rotation(id).is_some() {
            crate::geometry::yaw_of(self.relative_rotation(id, crate::geometry::yaw_rotation(yaw)))
        } else {
            yaw
        }
    }
}

impl RelativePosition {
    /// No waypoint (id 0).
    pub const NONE: RelativePosition = RelativePosition {
        waypoint: 0,
        x: 0,
        y: 0,
        z: 0,
        out_of_range: false,
    };

    fn offset(&self) -> Vec3 {
        [self.x, self.y, self.z].map(|value| f32::from(value) / ACCURACY)
    }

    /// `ReadRelativePosition`.
    pub fn read(r: &mut NetworkReader) -> Result<Self, ReadError> {
        let waypoint = r.read_u8()?;
        if waypoint == 0 {
            return Ok(Self::NONE);
        }
        Ok(Self {
            waypoint,
            x: r.read_i16()?,
            y: r.read_i16()?,
            z: r.read_i16()?,
            out_of_range: false,
        })
    }

    pub fn write(&self, w: &mut NetworkWriter) {
        w.write_u8(self.waypoint);
        if self.waypoint > 0 {
            w.write_i16(self.x).write_i16(self.y).write_i16(self.z);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_shots_use_the_sampled_toy_position_and_rotation() {
        let mut waypoints = Waypoints::default();
        let identity = crate::geometry::yaw_rotation(0.0);
        let turned = crate::geometry::yaw_rotation(90.0);
        let id = waypoints
            .add_toy_waypoint([0.0; 3], identity, [20.0; 3], 0.0, false)
            .unwrap();
        let relative = waypoints.relative([0.0, 0.0, 1.0]);
        let step = crate::grenades::PHYSICS_STEP;
        waypoints.sample_toy_history(0.0, step);
        waypoints.move_toy_waypoint(id, [4.0, 0.0, 0.0], turned);
        waypoints.sample_toy_history(step * TOY_SAMPLE_STEPS, step);
        let (position, aim) =
            waypoints.shot_frame(&relative, identity, step * TOY_SAMPLE_STEPS / 2.0);
        let root_half = std::f32::consts::FRAC_1_SQRT_2;
        assert!(crate::geometry::length(sub(position, [2.0 + root_half, 0.0, root_half])) < 1e-5);
        assert!((crate::geometry::yaw_of(aim) - 45.0).abs() < 1e-4);
        assert!(crate::geometry::length(sub(waypoints.world(&relative), [5.0, 0.0, 0.0])) < 1e-5);
        waypoints.set_toy_waypoint_params(id, 0.0, true);
        assert_eq!(
            waypoints.shot_frame(&relative, identity, 0.08).0,
            waypoints.world(&relative)
        );
    }

    #[test]
    fn closest_waypoint_by_net_id_order() {
        let w = Waypoints::from_net_ids(vec![(9, [100.0, 0.0, 0.0]), (3, [0.0, 0.0, 0.0])]);
        let r = w.relative([1.0, 2.0, -0.5]);
        assert_eq!(
            (r.waypoint, r.x, r.y, r.z, r.out_of_range),
            (32, 256, 512, -128, false)
        );
        assert_eq!(w.world(&r), [1.0, 2.0, -0.5]);
        assert_eq!(w.relative([99.0, 0.0, 0.0]).waypoint, 33);
        assert!(w.relative([500.0, 0.0, 0.0]).out_of_range);
    }

    #[test]
    fn synced_look_yaw_is_relative_to_the_movable_waypoint() {
        let mut w = Waypoints::from_net_ids(vec![(5, [0.0; 3])]);
        // A cabin whose doors face +X: `Quaternion.Euler(0, 90, 0)`.
        let rotation = crate::geometry::yaw_rotation(90.0);
        w.set_movable(1, [10.0, 0.0, 0.0], rotation, [0.0; 3], [5.0; 3]);
        // Looking along world +Z is a world yaw of 0 and a cabin-relative yaw of 270.
        let relative = w.relative_yaw(1, 0.0);
        assert!((relative - 270.0).abs() < 1e-3, "{relative}");
        let world = w.world_yaw(1, relative);
        assert!(world.min(360.0 - world) < 1e-3, "{world}");
        // Outside a movable waypoint the synced value is a world yaw already.
        assert_eq!(w.world_yaw(32, 47.0), 47.0);
        assert_eq!(w.relative_yaw(32, 47.0), 47.0);
        // A cabin turned by 180 degrees maps a view the same way round.
        let half = crate::geometry::yaw_rotation(180.0);
        w.set_movable(2, [0.0; 3], half, [0.0; 3], [5.0; 3]);
        assert!(w.world_yaw(2, w.relative_yaw(2, 30.0)) - 30.0 < 1e-3);
    }

    #[test]
    fn toy_waypoint_uses_its_bounds_and_rotation() {
        let mut waypoints = Waypoints::default();
        let rotation = crate::geometry::yaw_rotation(90.0);
        let id = waypoints
            .add_toy_waypoint([10.0, 0.0, 0.0], rotation, [2.0, 4.0, 6.0], 0.0, false)
            .unwrap();
        let pos = [12.0, 1.0, 0.0];
        let rel = waypoints.relative(pos);
        assert_eq!(rel.waypoint, id);
        assert!(crate::geometry::length(sub(waypoints.world(&rel), pos)) < 2.0 / 256.0);
        assert_eq!(waypoints.relative([10.0, 0.0, 2.0]), RelativePosition::NONE);
        let relative_yaw = waypoints.relative_yaw(id, 30.0);
        assert!((relative_yaw - 300.0).abs() < 1e-3);
        assert!((waypoints.world_yaw(id, relative_yaw) - 30.0).abs() < 1e-3);
    }

    #[test]
    fn locker_waypoint_keeps_pickup_local_to_animated_frame() {
        let mut w = Waypoints::from_net_ids(vec![(5, [10.0, 2.0, -4.0])]);
        let id = w.claim_id().unwrap();
        let closed = Affine::from_pose([10.0, 2.0, -4.0], crate::geometry::yaw_rotation(90.0));
        let frame = LockerFrame {
            pose: closed,
            center: [0.0; 3],
            extents: [2.0, 2.0, 2.0],
        };
        let local = [0.25, -0.5, 0.75];
        w.set_locker_frame(id, frame, true);
        let world = closed.point(local);
        let relative = w.relative_pickup(world);
        assert_eq!(relative.waypoint, id);
        assert_eq!(w.world(&relative), world);
        let actual = w.world_rotation(id, crate::geometry::yaw_rotation(0.0));
        let expected = crate::geometry::multiply(
            crate::geometry::yaw_rotation(90.0),
            crate::geometry::yaw_rotation(0.0),
        );
        assert!(
            crate::geometry::length(crate::geometry::sub(
                [actual[0], actual[1], actual[2]],
                [expected[0], expected[1], expected[2]],
            )) < 1e-5
        );

        let open = LockerFrame {
            pose: Affine::from_pose([12.0, 2.0, -4.0], crate::geometry::yaw_rotation(90.0)),
            ..frame
        };
        w.set_locker_frame(id, open, true);
        assert!(
            crate::geometry::length(crate::geometry::sub(
                w.world(&relative),
                open.pose.point(local)
            )) < 1e-5
        );
        w.set_locker_frame(id, open, false);
        let world_position = open.pose.point(local);
        let ordinary = w.relative_pickup(world_position);
        assert_eq!(ordinary.waypoint, FIRST_ID);
        assert!(crate::geometry::length(sub(w.world(&ordinary), world_position)) < 2.0 / 256.0);
    }

    #[test]
    fn moving_cabin_uses_one_local_pose_for_spawn_and_replication() {
        let mut w = Waypoints::from_net_ids(vec![(5, [0.0; 3])]);
        let rotation = crate::geometry::yaw_rotation(90.0);
        let initial = Motion {
            velocity: [2.0, -1.0, 0.0],
            angular_velocity: [0.5, 2.0, -3.0],
            ..Motion::at([10.5, 310.0, -3.0], rotation)
        };
        w.set_movable(1, [10.0, 309.0, -3.0], rotation, [0.0, 1.0, 0.0], [5.0; 3]);
        w.set_physics_sample(1, Motion::at([30.0, -104.0, 60.0], [0.0, 0.0, 0.0, 1.0]));
        let solver = w.spawn_motion(initial);
        assert!(crate::geometry::length(sub(solver.position, [30.0, -103.0, 60.5])) < 1e-4);
        let (projected, relative) = w.project_physics(solver);
        assert_eq!(relative.waypoint, 1);
        assert_eq!(relative.y, 256);
        assert!(crate::geometry::length(sub(projected.position, initial.position)) < 1e-4);
        assert!(crate::geometry::length(sub(projected.velocity, initial.velocity)) < 1e-4);
        assert!(
            crate::geometry::length(sub(projected.angular_velocity, initial.angular_velocity))
                < 1e-4
        );
        assert!(crate::geometry::length(sub(w.world(&relative), initial.position)) < 0.005);
        assert!(
            w.project_physics(initial).1.out_of_range,
            "the game pose is not the physics pose"
        );
    }
}
