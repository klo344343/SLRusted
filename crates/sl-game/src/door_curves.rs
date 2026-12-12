//! Evaluation of locally extracted Unity streamed door-animation keys.
//!
//! These functions evaluate recorded Animator times and weights. They are not yet wired to
//! collision posing or to the Animator state machine.

use sl_physics::math::Affine;
use sl_proto::templates::{DoorCompiledClip, DoorCompiledCurves};

/// Evaluate Unity's compiled cubic segment `[time, cubic, quadratic, linear, value]`.
pub fn sample(keys: &[[f32; 5]], time: f32) -> Option<f32> {
    if !time.is_finite() || keys.is_empty() || keys.iter().flatten().any(|v| !v.is_finite()) {
        return None;
    }
    let mut previous = keys[0];
    if time <= previous[0] {
        return Some(previous[4]);
    }
    for &next in &keys[1..] {
        if next[0] < previous[0] {
            return None;
        }
        if time < next[0] {
            let dt = time - previous[0];
            return Some(((previous[1] * dt + previous[2]) * dt + previous[3]) * dt + previous[4]);
        }
        previous = next;
    }
    Some(previous[4])
}

/// Local position for one binding at a recorded normalized Animator state time.
pub fn position(clip: &DoorCompiledClip, path: &str, normalized: f32) -> Option<[f32; 3]> {
    if !normalized.is_finite() || !clip.clip_duration.is_finite() || clip.clip_duration <= 0.0 {
        return None;
    }
    let binding = clip
        .bindings
        .iter()
        .find(|b| b.path == path && b.attribute == 1)?;
    if binding.curves.len() != 3 {
        return None;
    }
    let time = normalized.clamp(0.0, 1.0) * clip.clip_duration;
    Some([
        sample(&binding.curves[0], time)?,
        sample(&binding.curves[1], time)?,
        sample(&binding.curves[2], time)?,
    ])
}

/// Local rotation from a streamed Euler (attribute 4, three curves) or
/// quaternion (attribute 2, four curves) binding.
pub fn rotation(clip: &DoorCompiledClip, path: &str, normalized: f32) -> Option<[f32; 4]> {
    if !normalized.is_finite() || !clip.clip_duration.is_finite() || clip.clip_duration <= 0.0 {
        return None;
    }
    let time = normalized.clamp(0.0, 1.0) * clip.clip_duration;
    if let Some(binding) = clip
        .bindings
        .iter()
        .find(|b| b.path == path && b.attribute == 2 && b.curves.len() == 4)
    {
        return Some(crate::geometry::normalize_quaternion([
            sample(&binding.curves[0], time)?,
            sample(&binding.curves[1], time)?,
            sample(&binding.curves[2], time)?,
            sample(&binding.curves[3], time)?,
        ]));
    }
    let binding = clip
        .bindings
        .iter()
        .find(|b| b.path == path && b.attribute == 4 && b.curves.len() == 3)?;
    Some(crate::geometry::euler(
        sample(&binding.curves[0], time)?,
        sample(&binding.curves[1], time)?,
        sample(&binding.curves[2], time)?,
    ))
}

/// Blend two evaluated local positions with the recorded Animator transition weight.
pub fn blend(from: [f32; 3], to: [f32; 3], weight: f32) -> Option<[f32; 3]> {
    if !weight.is_finite()
        || !(0.0..=1.0).contains(&weight)
        || from.iter().chain(&to).any(|v| !v.is_finite())
    {
        return None;
    }
    Some(std::array::from_fn(|i| {
        from[i] * (1.0 - weight) + to[i] * weight
    }))
}

/// Timing of a two-state Animator with fixed-duration transitions, in simulation seconds.
/// `begin` is called only after BasicDoor's interruption threshold permits a target change.
#[derive(Clone, Copy, Debug)]
pub struct Playback {
    state_open: bool,
    state_time: f32,
    transition: Option<Transition>,
}

#[derive(Clone, Copy, Debug)]
struct Transition {
    target_open: bool,
    target_time: f32,
    elapsed: f32,
    just_started: bool,
}

impl Playback {
    pub fn settled(open: bool) -> Self {
        Self {
            state_open: open,
            state_time: 1.0,
            transition: None,
        }
    }

    pub fn begin(&mut self, open: bool) {
        self.transition = Some(Transition {
            target_open: open,
            target_time: 0.0,
            elapsed: 0.0,
            just_started: true,
        });
    }

    pub fn advance(&mut self, curves: &DoorCompiledCurves, dt: f32) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let clip = |open| if open { &curves.open } else { &curves.close };
        let rate = |c: &DoorCompiledClip| c.speed.abs() / c.clip_duration.max(f32::MIN_POSITIVE);
        if let Some(t) = &mut self.transition {
            if t.just_started {
                t.just_started = false;
                return;
            }
            self.state_time += dt * rate(clip(self.state_open));
            t.target_time += dt * rate(clip(t.target_open));
            t.elapsed += dt;
            if t.elapsed >= clip(t.target_open).transition_duration {
                self.state_open = t.target_open;
                self.state_time = t.target_time;
                self.transition = None;
            }
        } else {
            self.state_time += dt * rate(clip(self.state_open));
        }
    }

    /// Source and destination state, their normalized times, and destination blend weight.
    pub fn state(&self, curves: &DoorCompiledCurves) -> (bool, f32, bool, f32, f32) {
        match self.transition {
            Some(t) => {
                let clip = if t.target_open {
                    &curves.open
                } else {
                    &curves.close
                };
                let weight = if clip.transition_duration <= 0.0 {
                    1.0
                } else {
                    (t.elapsed / clip.transition_duration).clamp(0.0, 1.0)
                };
                (
                    self.state_open,
                    self.state_time,
                    t.target_open,
                    t.target_time,
                    weight,
                )
            }
            None => (
                self.state_open,
                self.state_time,
                self.state_open,
                self.state_time,
                1.0,
            ),
        }
    }

    pub fn settled_at_target(&self) -> bool {
        self.transition.is_none() && self.state_time >= 1.0
    }
}

/// A leaf's world-space motion relative to the authored closed pose, using Animator state times
/// and transition weight. The caller must pass the actual Animator timing and destination weight.
#[allow(clippy::too_many_arguments)]
pub fn leaf_motion(
    root: Affine,
    closed: &DoorCompiledClip,
    source: &DoorCompiledClip,
    source_time: f32,
    target: &DoorCompiledClip,
    target_time: f32,
    weight: f32,
    path: &str,
) -> Option<Affine> {
    let binding = target
        .bindings
        .iter()
        .find(|b| b.path == path && b.attribute == 1)?;
    let p = binding.parent_matrix;
    let parent = Affine([p[0], p[1], p[2]]);
    let closed_pos = position(closed, path, 1.0)?;
    let closed_rot = rotation(closed, path, 1.0)?;
    let source_pos = position(source, path, source_time)?;
    let target_pos = position(target, path, target_time)?;
    let result_pos = blend(source_pos, target_pos, weight)?;
    let source_rot = rotation(source, path, source_time)?;
    let mut target_rot = rotation(target, path, target_time)?;
    if source_rot
        .iter()
        .zip(target_rot)
        .map(|(a, b)| a * b)
        .sum::<f32>()
        < 0.0
    {
        target_rot = target_rot.map(|x| -x);
    }
    let result_rot = crate::geometry::normalize_quaternion(std::array::from_fn(|i| {
        source_rot[i] * (1.0 - weight) + target_rot[i] * weight
    }));
    let parent_world = root.then(&parent);
    let original = parent_world.then(&Affine::from_pose(closed_pos, closed_rot));
    let desired = parent_world.then(&Affine::from_pose(result_pos, result_rot));
    Some(desired.then(&original.inverse()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streamed_curve_uses_the_left_segment_and_exact_key_boundaries() {
        let keys = [[0.0, 1.0, 2.0, 3.0, 4.0], [1.0, 0.0, 0.0, 0.0, 10.0]];
        assert_eq!(sample(&keys, 0.5), Some(6.125));
        assert_eq!(sample(&keys, 1.0), Some(10.0));
        assert_eq!(sample(&keys, f32::NAN), None);
        assert_eq!(blend([0.0; 3], [2.0; 3], 0.25), Some([0.5; 3]));
    }
}
