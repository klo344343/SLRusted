//! `VisionInformation.GetVisionInformation`: whether a camera sees a target point — the same
//! floor, the trigger distance (halved inside the facility when fog is checked), the screen-edge
//! view cone and the line of sight on `VisionLayerMask`. Darkness (`CheckIsInDarkness`) is not
//! simulated; SCP-244 fog occlusion (`Scp244Utils.CheckVisibility`) is left to the caller.

use sl_physics::PhysicsWorld;

use crate::geometry::{Camera, Vec3, angle_2d, dot, length, move_towards, normalized, sub};
use crate::scp173::Y_SCREEN_EDGE;

/// `VisionInformation.SameFloorDistanceThreshold`.
const SAME_FLOOR: f32 = 50.0;
/// Surface positions are above the facility zones (the surface room is at y 300).
const SURFACE_MIN_Y: f32 = 200.0;

/// The collision world with `VisionInformation.VisionLayerMask` (`Door`, `Default`).
#[derive(Clone, Copy)]
pub struct Vision<'a> {
    pub world: &'a PhysicsWorld,
    mask: u32,
}

impl<'a> Vision<'a> {
    pub fn new(world: &'a PhysicsWorld) -> Self {
        Self {
            world,
            mask: world.layers().mask(&["Door", "Default"]),
        }
    }

    /// `TargetVisibilityUnobstructed`.
    pub fn unobstructed(&self, from: Vec3, to: Vec3) -> bool {
        !self.world.linecast(from, to, self.mask)
    }
}

/// `GetVisionInformation(source, sourceCam, target, targetRadius, visionTriggerDistance,
/// checkFog, checkLineOfSight: true, 0, checkInDarkness: false).IsLooking`.
///
/// `x_screen_edge` is the source's `AspectRatioSync.XScreenEdge`. Without a collision world the
/// line of sight is unobstructed.
#[allow(clippy::too_many_arguments)]
pub fn is_looking(
    camera: &Camera,
    body_position: Vec3,
    x_screen_edge: f32,
    target: Vec3,
    target_radius: f32,
    trigger_distance: f32,
    check_fog: bool,
    vision: Option<Vision<'_>>,
) -> bool {
    // TargetOnTheSameFloor gates everything.
    if (camera.position[1] - target[1]).abs() >= SAME_FLOOR {
        return false;
    }
    let direction = sub(target, camera.position);
    let distance = length(direction);
    if trigger_distance > 0.0 {
        let on_surface = target[1] > SURFACE_MIN_Y;
        let max = if !check_fog || on_surface {
            trigger_distance
        } else {
            trigger_distance / 2.0
        };
        if distance > max {
            return false;
        }
    }
    let in_view = if distance < target_radius {
        // Inside the target's radius only the hub's forward direction matters.
        dot(
            camera.body_forward(),
            normalized(sub(target, body_position)),
        ) > 0.0
    } else {
        // TargetInCustomViewDirection (Scp244 fog is not checked here).
        let mut local = camera.inverse_transform_point(target);
        local[0] = move_towards(local[0], 0.0, target_radius);
        local[1] = move_towards(local[1], 0.0, target_radius);
        angle_2d([0.0, 1.0], [local[0], local[2]]) < x_screen_edge
            && angle_2d([0.0, 1.0], [local[1], local[2]]) < Y_SCREEN_EDGE
    };
    if !in_view {
        return false;
    }
    vision.is_none_or(|v| v.unobstructed(camera.position, target))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::add;
    use crate::scp173::x_screen_edge;

    fn camera(z: f32, yaw: f32) -> Camera {
        Camera {
            position: [0.0, 0.628, z],
            yaw,
            pitch: 0.0,
        }
    }

    #[test]
    fn view_cone_distance_and_floor() {
        let cam = camera(0.0, 0.0);
        let edge = x_screen_edge(16.0 / 9.0);
        let ahead = [0.0, 0.0, 10.0];
        assert!(is_looking(
            &cam,
            cam.position,
            edge,
            ahead,
            0.36,
            100.0,
            false,
            None
        ));
        // Behind the camera.
        assert!(!is_looking(
            &cam,
            cam.position,
            edge,
            [0.0, 0.0, -10.0],
            0.36,
            100.0,
            false,
            None
        ));
        // Out of the trigger distance; fog halves it inside the facility.
        assert!(!is_looking(
            &cam,
            cam.position,
            edge,
            [0.0, 0.0, 60.0],
            0.36,
            100.0,
            true,
            None
        ));
        assert!(is_looking(
            &cam,
            cam.position,
            edge,
            [0.0, 0.0, 40.0],
            0.36,
            100.0,
            true,
            None
        ));
        // A different floor.
        assert!(!is_looking(
            &cam,
            cam.position,
            edge,
            add(ahead, [0.0, 60.0, 0.0]),
            0.36,
            0.0,
            false,
            None
        ));
        // Outside the horizontal cone but inside the target radius allowance.
        assert!(!is_looking(
            &cam,
            cam.position,
            edge,
            [15.0, 0.0, 10.0],
            0.36,
            0.0,
            false,
            None
        ));
        assert!(is_looking(
            &cam,
            cam.position,
            edge,
            [0.3, 0.0, 10.0],
            0.36,
            0.0,
            false,
            None
        ));
    }
}
