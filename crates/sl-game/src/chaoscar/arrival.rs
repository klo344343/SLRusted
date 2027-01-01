//! Server-owned replay of the stock CI arrival animation. Coordinates are local
//! to its receiver parent; no client-supplied role poses participate here.
use std::path::Path;

use serde::Deserialize;
use sl_physics::data::{ShapeData, box_overlaps_primitive};
use sl_physics::math::Affine;

use crate::geometry::{Vec3, add, length, multiply, normalize_quaternion, rotate, scale, sub};

pub const CONTACT: usize = usize::MAX;
const STEP: f64 = 0.03999999910593033;

#[derive(Clone, Debug, Deserialize)]
struct Frame {
    position: Vec3,
    rotation: [f32; 4],
}

#[derive(Clone, Debug, Deserialize)]
pub struct Data {
    pub room_prefab: String,
    parent_position: Vec3,
    parent_rotation: [f32; 4],
    bumper_center: Vec3,
    bumper_half: Vec3,
    bumper_rotation: [f32; 4],
    speed_threshold: f32,
    frames: Vec<Frame>,
}

impl Data {
    pub fn load(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let data: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        let valid_vec = |v: Vec3| v.iter().all(|v| v.is_finite());
        let valid_rot = |q: [f32; 4]| {
            q.iter().all(|v| v.is_finite())
                && (q.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 0.01
        };
        if data.room_prefab.is_empty()
            || !(2..=10_000).contains(&data.frames.len())
            || !data.speed_threshold.is_finite()
            || data.speed_threshold < 0.0
            || !valid_vec(data.parent_position)
            || !valid_rot(data.parent_rotation)
            || !valid_vec(data.bumper_center)
            || !valid_vec(data.bumper_half)
            || !data.bumper_half.iter().all(|v| *v > 0.0)
            || !valid_rot(data.bumper_rotation)
            || !data
                .frames
                .iter()
                .all(|f| valid_vec(f.position) && valid_rot(f.rotation))
        {
            return Err("invalid authored CI arrival geometry or trajectory".into());
        }
        Ok(data)
    }
}

pub struct Arrival {
    pub data: Data,
    started: Option<f64>,
    last_frame: i32,
}

impl Arrival {
    pub fn new(data: Data) -> Self {
        Self {
            data,
            started: None,
            last_frame: 0,
        }
    }

    pub fn trigger(&mut self, now: f64) {
        self.started = Some(now);
        // Vanilla LastFrame is static and changes only on the next Update.
    }

    pub fn update(&mut self, now: f64) {
        let Some(start) = self.started else { return };
        let sample = ((now - start).max(0.0) / STEP).floor() as usize;
        if sample >= self.data.frames.len() - 1 {
            self.started = None;
        } else {
            self.last_frame = sample as i32;
        }
    }

    pub fn frame(&self, now: f64) -> i32 {
        if let Some(start) = self.started {
            let frame = ((now - start).max(0.0) / STEP).floor() as usize;
            if frame < self.data.frames.len() - 1 {
                return frame as i32;
            }
        }
        self.last_frame
    }

    pub fn active(&self, now: f64) -> bool {
        self.started.is_some_and(|start| {
            let time = (now - start) / STEP;
            time.is_finite() && time >= 0.0 && time < (self.data.frames.len() - 1) as f64
        })
    }

    pub fn touches(
        &self,
        now: f64,
        room_position: Vec3,
        room_rotation: [f32; 4],
        player_center: Vec3,
        radius: f32,
        height: f32,
    ) -> bool {
        let Some(start) = self.started else {
            return false;
        };
        let sample = (now - start) / STEP;
        if !sample.is_finite() || sample < 0.0 || sample >= (self.data.frames.len() - 1) as f64 {
            return false;
        }
        let i = sample.floor() as usize;
        let a = &self.data.frames[i];
        let b = &self.data.frames[i + 1];
        // ChaosCarDataReceiver.Apply derives speed from adjacent fixed-step samples.
        if length(sub(b.position, a.position)) / STEP as f32 <= self.data.speed_threshold {
            return false;
        }
        let fraction = (sample - i as f64) as f32;
        let parent_rotation = multiply(room_rotation, self.data.parent_rotation);
        let parent_origin = add(
            room_position,
            rotate(room_rotation, self.data.parent_position),
        );
        let position = add(a.position, scale(sub(b.position, a.position), fraction));
        let orientation = multiply(parent_rotation, slerp(a.rotation, b.rotation, fraction));
        let origin = add(parent_origin, rotate(parent_rotation, position));
        let center = add(origin, rotate(orientation, self.data.bumper_center));
        let rotation = multiply(orientation, self.data.bumper_rotation);
        if !radius.is_finite() || radius <= 0.0 || !height.is_finite() || height <= 0.0 {
            return false;
        }
        // Reject distant capsules cheaply before constructing narrow-phase shapes.
        if length(sub(player_center, center))
            > length(self.data.bumper_half) + (height * 0.5).max(radius)
        {
            return false;
        }
        box_overlaps_primitive(
            &ShapeData::Capsule {
                center: [0.0; 3],
                radius,
                height,
                direction: 1,
            },
            &Affine::translation(player_center),
            center,
            self.data.bumper_half,
            rotation,
        )
    }
}

fn slerp(a: [f32; 4], mut b: [f32; 4], t: f32) -> [f32; 4] {
    let a = normalize_quaternion(a);
    b = normalize_quaternion(b);
    let mut dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    if dot < 0.0 {
        b = b.map(|x| -x);
        dot = -dot;
    }
    if dot > 0.9995 {
        return normalize_quaternion(std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t));
    }
    let angle = dot.clamp(-1.0, 1.0).acos();
    let wa = ((1.0 - t) * angle).sin() / angle.sin();
    let wb = (t * angle).sin() / angle.sin();
    normalize_quaternion(std::array::from_fn(|i| wa * a[i] + wb * b[i]))
}

#[cfg(test)]
mod tests {
    use super::*;
    const Q: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

    fn data() -> Data {
        Data {
            room_prefab: "Synthetic Room".into(),
            parent_position: [0.0; 3],
            parent_rotation: Q,
            bumper_center: [0.0, 1.0, 1.0],
            bumper_half: [0.5, 0.5, 0.25],
            bumper_rotation: Q,
            speed_threshold: 2.0,
            frames: vec![
                Frame {
                    position: [0.0; 3],
                    rotation: Q,
                },
                Frame {
                    position: [0.0, 0.0, 1.0],
                    rotation: Q,
                },
                Frame {
                    position: [0.0, 0.0, 1.0],
                    rotation: Q,
                },
                Frame {
                    position: [0.0, 0.0, 2.0],
                    rotation: Q,
                },
            ],
        }
    }

    #[test]
    #[ignore = "requires admitted exact PB2 arrival trajectory"]
    fn admitted_pb2_arrival_uses_all_authored_frames_and_moving_bumper() {
        let root = std::path::PathBuf::from(std::env::var_os("SLRUSTED_TEST_DATA").expect("admitted PB2 data"));
        let data = Data::load(&root.join("world/chaoscar-arrival.json")).unwrap();
        assert_eq!(data.frames.len(), 875);
        assert_eq!(data.room_prefab, "SurfaceZone_ArtPass");
        let mut a = Arrival::new(data);
        a.trigger(10.0);
        for frame in [0, 180, 350, 550, 670, 873] {
            let now = 10.0 + STEP * (frame as f64 + 0.5);
            a.update(now);
            assert_eq!(a.frame(now), frame);
            assert!(a.active(now));
        }
        let mut moving = 0;
        let mut stationary = 0;
        for i in 0..a.data.frames.len()-1 {
            let first = &a.data.frames[i];
            let second = &a.data.frames[i+1];
            let center = add(first.position, rotate(first.rotation, a.data.bumper_center));
            let now = 10.0 + STEP * (i as f64 + 0.0001);
            let expected = length(sub(second.position, first.position)) / STEP as f32 > a.data.speed_threshold;
            assert_eq!(a.touches(now, [0.0;3], Q, center, 0.2, 1.0), expected, "frame {i}");
            if expected { moving += 1; } else { stationary += 1; }
        }
        assert!(moving > 0 && stationary > 0);
        a.update(10.0 + STEP * 875.0);
        assert!(!a.active(10.0 + STEP * 875.0));
        assert_eq!(a.frame(10.0 + STEP * 900.0), 873);
    }

    #[test]
    fn arrival_box_only_overlaps_while_authored_motion_is_active() {
        let mut a = Arrival::new(data());
        let near = [10.0, 1.0, 1.5];
        let room = [10.0, 0.0, 0.0];
        let test = |a: &Arrival, now, p| a.touches(now, room, Q, p, 0.2, 1.0);
        assert!(!test(&a, 0.0, near));
        a.trigger(0.0);
        assert!(test(&a, STEP * 0.5, near));
        assert!(!test(&a, STEP * 0.5, [20.0, 1.0, 1.5]));
        assert!(!test(&a, STEP * 1.5, [10.0, 1.0, 2.0]));
        a.update(STEP * 2.5);
        assert_eq!(a.frame(STEP * 2.5), 2);
        a.update(STEP * 3.0);
        assert_eq!(a.frame(STEP * 4.0), 2);
        assert!(!test(&a, STEP * 4.0, near));
    }
}
