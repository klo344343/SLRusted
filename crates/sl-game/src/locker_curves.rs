//! Native evaluation of locally extracted locker chamber Animator curves.
//!
//! A locker chamber drives one clip with an `isOpen` bool, just like a door, but its clip also
//! rotates hinged leaves and carries a static child (the inner glass door) with an animated
//! parent. The linear flap model in `lockers` interpolates between the authored and open poses;
//! this module evaluates the clip's streamed polynomial keys instead, so the intermediate poses
//! match the original Animator.
//!
//! Each streamed transform binding is evaluated in its authored hierarchy chain: animated nodes
//! take their sampled local pose, the rest keep the authored one, and the chain is composed into
//! the identity root's space. A panel's world motion is then
//! `root * current * authored^-1 * root^-1`, the transform that carries the collider from the
//! authored pose to the current one.
//!
//! Not every extracted clip can be evaluated this way. Clips that move a `BoxCollider.m_Center`,
//! use a quaternion or single-axis Euler binding, lack the authored chain, or whose state
//! endpoints disagree with the authored rest pose keep the linear approximation; `new` rejects
//! them so the caller can fall back.

use std::collections::HashMap;

use sl_physics::math::{Affine, q_from_affine};
use sl_proto::templates::{DoorCompiledClip, DoorCompiledCurves, TransformLocal};

use crate::door_curves::{Playback, blend, position, rotation};

/// Largest accepted position difference, in metres, between a clip endpoint and the authored
/// rest pose (or between the two states' shared pose).
const POSITION_EPSILON: f32 = 1e-3;
/// Largest accepted rotation difference, in degrees, for the same comparisons.
const ROTATION_EPSILON: f32 = 0.05;

/// A chamber animation whose streamed curves can be evaluated natively.
#[derive(Clone, Debug)]
pub struct ChamberCurves {
    curves: DoorCompiledCurves,
    paths: Vec<CurvePath>,
}

#[derive(Clone, Debug)]
struct CurvePath {
    /// Path relative to the locker's identity root.
    path: String,
    /// The authored hierarchy from the identity root (exclusive) to this transform (inclusive).
    chain: Vec<ChainNode>,
    /// The authored local pose of this transform.
    authored_local: TransformLocal,
    /// The authored chain, composed in the identity root's space.
    authored: Affine,
    /// The clip animates this transform's local position.
    has_position: bool,
    /// The clip animates this transform's local Euler rotation.
    has_rotation: bool,
}

#[derive(Clone, Debug)]
struct ChainNode {
    path: String,
    local: TransformLocal,
}

#[derive(Clone, Copy)]
struct LocalPose {
    position: [f32; 3],
    rotation: [f32; 4],
    scale: [f32; 3],
}

impl LocalPose {
    fn authored(local: &TransformLocal) -> Self {
        Self {
            position: local.local_position,
            rotation: local.local_rotation,
            scale: local.local_scale,
        }
    }

    fn affine(self) -> Affine {
        Affine::from_pose(self.position, self.rotation).then(&Affine::scaling(self.scale))
    }
}

impl ChamberCurves {
    /// The clips the playback drives (their timing and transition durations).
    pub(crate) fn compiled(&self) -> &DoorCompiledCurves {
        &self.curves
    }

    /// Validates and prepares a chamber's clips. `linear_paths` are the chamber's animated panel
    /// paths from the linear model, relative to the locker root; every extracted binding must be
    /// one of them so the collision group actually contains its colliders.
    pub fn new(curves: &DoorCompiledCurves, linear_paths: &[&str]) -> Option<Self> {
        if curves.open.speed <= 0.0
            || curves.open.clip_duration <= 0.0
            || curves.close.clip_duration <= 0.0
            || !curves.open.speed.is_finite()
            || !curves.close.speed.is_finite()
        {
            return None;
        }
        let open = channels(&curves.open)?;
        let close = channels(&curves.close)?;
        if open != close {
            return None;
        }
        let expected: std::collections::HashSet<&str> = linear_paths.iter().copied().collect();
        let animated: std::collections::HashSet<&str> = open.keys().map(String::as_str).collect();
        if animated != expected {
            return None;
        }
        let mut paths = Vec::with_capacity(open.len());
        for (path, (has_position, has_rotation)) in &open {
            let binding = curves
                .open
                .bindings
                .iter()
                .find(|b| b.path == *path && into_channel(b).is_some())?;
            let chain = binding
                .chain
                .as_ref()?
                .iter()
                .map(|node| ChainNode {
                    path: node.path.clone(),
                    local: node.local.clone(),
                })
                .collect::<Vec<_>>();
            // The closed clip must describe the same authored hierarchy for the shared pose.
            let other = curves
                .close
                .bindings
                .iter()
                .find(|b| b.path == *path && into_channel(b).is_some())?;
            if !same_chain(&chain, other.chain.as_ref()?) {
                return None;
            }
            let mut authored = Affine::IDENTITY;
            for node in &chain {
                authored = authored.then(&LocalPose::authored(&node.local).affine());
            }
            paths.push(CurvePath {
                path: path.clone(),
                chain,
                authored_local: binding.local.as_ref()?.clone(),
                authored,
                has_position: *has_position,
                has_rotation: *has_rotation,
            });
        }
        let curves = curves.clone();
        let chamber = Self { curves, paths };
        chamber.validate_endpoints()?;
        Some(chamber)
    }

    /// Every animated path's world-space motion for the playback's current state.
    pub fn motions(&self, playback: &Playback, root: Affine) -> Option<Vec<(String, Affine)>> {
        let (source_open, source_time, target_open, target_time, weight) =
            playback.state(&self.curves);
        let source = if source_open {
            &self.curves.open
        } else {
            &self.curves.close
        };
        let target = if target_open {
            &self.curves.open
        } else {
            &self.curves.close
        };
        let current = evaluate(
            &self.paths,
            source,
            state_normalized(source, source_time),
            target,
            state_normalized(target, target_time),
            weight,
        )?;
        // `motion` carries a world-space collider point from the authored pose to the current one:
        // `root * current * authored^-1 * root^-1`.
        self.paths
            .iter()
            .zip(current)
            .map(|(path, current)| {
                let current = root.then(&current);
                let authored = root.then(&path.authored);
                Some((path.path.clone(), current.then(&authored.inverse()?)))
            })
            .collect()
    }

    /// The clip endpoints must reproduce the authored closed pose and meet each other where the
    /// two states swap, otherwise the animation would jump on every toggle.
    fn validate_endpoints(&self) -> Option<()> {
        let close_end = if self.curves.close.speed < 0.0 {
            0.0
        } else {
            1.0
        };
        let close_start = if self.curves.close.speed < 0.0 {
            1.0
        } else {
            0.0
        };
        let open0 = self.state_poses(&self.curves.open, 0.0);
        let open1 = self.state_poses(&self.curves.open, 1.0);
        let close0 = self.state_poses(&self.curves.close, close_start);
        let close1 = self.state_poses(&self.curves.close, close_end);
        for (index, path) in self.paths.iter().enumerate() {
            if !same_pose(&open0[index], &path.authored)
                || !same_pose(&close1[index], &path.authored)
                || !same_pose(&open1[index], &close0[index])
            {
                return None;
            }
        }
        Some(())
    }

    fn state_poses(&self, clip: &DoorCompiledClip, normalized: f32) -> Vec<Affine> {
        evaluate(&self.paths, clip, normalized, clip, normalized, 1.0)
            .unwrap_or_else(|| vec![Affine::IDENTITY; self.paths.len()])
    }
}

/// A binding attribute as `(position, rotation)`, or None for a channel this evaluator cannot
/// reproduce.
fn into_channel(binding: &sl_proto::templates::DoorCurveBinding) -> Option<(bool, bool)> {
    match (binding.attribute, binding.custom_type) {
        (1, 0) if binding.curves.len() == 3 => Some((true, false)),
        // Quaternion binding (15.0 pedestal clips): four component curves.
        (2, 0) if binding.curves.len() == 4 => Some((false, true)),
        // `localEulerAnglesRaw` with all three axes; a single-axis hint cannot rebuild a pose.
        (4, 4) if binding.curves.len() == 3 => Some((false, true)),
        _ => None,
    }
}

/// `path -> (has position, has rotation)` for one clip.
fn channels(clip: &DoorCompiledClip) -> Option<HashMap<String, (bool, bool)>> {
    let mut out: HashMap<String, (bool, bool)> = HashMap::new();
    for binding in &clip.bindings {
        let (position, rotation) = into_channel(binding)?;
        let entry = out.entry(binding.path.clone()).or_insert((false, false));
        if (position && entry.0) || (rotation && entry.1) {
            return None;
        }
        entry.0 |= position;
        entry.1 |= rotation;
    }
    Some(out)
}

fn same_chain(a: &[ChainNode], b: &[sl_proto::templates::TransformChainNode]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(node, other)| {
            node.path == other.path
                && close_enough(&node.local.local_position, &other.local.local_position)
                && close_enough(&node.local.local_rotation, &other.local.local_rotation)
                && close_enough(&node.local.local_scale, &other.local.local_scale)
        })
}

fn close_enough(a: &[f32], b: &[f32]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= 1e-6)
}

fn same_pose(a: &Affine, b: &Affine) -> bool {
    let position = |m: &Affine| [m.0[0][3], m.0[1][3], m.0[2][3]];
    let (p, other_p) = (position(a), position(b));
    let distance = (0..3).map(|i| (p[i] - other_p[i]).abs()).sum::<f32>();
    let (q, other_q) = (q_from_affine(a), q_from_affine(b));
    let dot = q
        .iter()
        .zip(other_q)
        .map(|(x, y)| x * y)
        .sum::<f32>()
        .abs()
        .clamp(0.0, 1.0);
    distance <= POSITION_EPSILON && 2.0 * dot.acos().to_degrees() <= ROTATION_EPSILON
}

/// The clip's normalized time for an Animator state time. A negative state speed plays the clip
/// backwards, so state time 0 is the clip's end and state time 1 its start.
fn state_normalized(clip: &DoorCompiledClip, state_time: f32) -> f32 {
    let time = state_time.clamp(0.0, 1.0);
    if clip.speed < 0.0 { 1.0 - time } else { time }
}

/// Composes every path's chain with the source and target clips' local poses blended by `weight`.
fn evaluate(
    paths: &[CurvePath],
    source: &DoorCompiledClip,
    source_normalized: f32,
    target: &DoorCompiledClip,
    target_normalized: f32,
    weight: f32,
) -> Option<Vec<Affine>> {
    let index: HashMap<&str, usize> = paths
        .iter()
        .enumerate()
        .map(|(i, path)| (path.path.as_str(), i))
        .collect();
    let mut locals: Vec<Option<LocalPose>> = vec![None; paths.len()];
    for (i, path) in paths.iter().enumerate() {
        let mut pose = LocalPose::authored(&path.authored_local);
        if path.has_position {
            let from = position(source, &path.path, source_normalized)?;
            let to = position(target, &path.path, target_normalized)?;
            pose.position = blend(from, to, weight)?;
        }
        if path.has_rotation {
            let from = rotation(source, &path.path, source_normalized)?;
            let mut to = rotation(target, &path.path, target_normalized)?;
            if from.iter().zip(to).map(|(a, b)| a * b).sum::<f32>() < 0.0 {
                to = to.map(|v| -v);
            }
            pose.rotation = crate::geometry::normalize_quaternion(std::array::from_fn(|k| {
                from[k] * (1.0 - weight) + to[k] * weight
            }));
        }
        locals[i] = Some(pose);
    }
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let mut matrix = Affine::IDENTITY;
        for node in &path.chain {
            let local = match index.get(node.path.as_str()) {
                Some(&i) => locals[i].unwrap_or_else(|| LocalPose::authored(&node.local)),
                None => LocalPose::authored(&node.local),
            };
            matrix = matrix.then(&local.affine());
        }
        out.push(matrix);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sl_proto::templates::DoorCurveBinding;

    fn binding(path: &str, attribute: u32, custom: u32, keys: [[f32; 5]; 3]) -> DoorCurveBinding {
        DoorCurveBinding {
            path: path.into(),
            attribute,
            custom_type: custom,
            parent_matrix: [[0.0; 4]; 4],
            curves: keys.iter().map(|key| vec![*key]).collect(),
            local: Some(TransformLocal {
                local_position: [0.0; 3],
                local_rotation: [0.0, 0.0, 0.0, 1.0],
                local_scale: [1.0; 3],
            }),
            chain: Some(vec![sl_proto::templates::TransformChainNode {
                path: path.into(),
                local: TransformLocal {
                    local_position: [0.0; 3],
                    local_rotation: [0.0, 0.0, 0.0, 1.0],
                    local_scale: [1.0; 3],
                },
            }]),
        }
    }

    fn clip(bindings: Vec<DoorCurveBinding>, speed: f32) -> DoorCompiledClip {
        DoorCompiledClip {
            clip_duration: 1.0,
            speed,
            transition_duration: 0.25,
            bindings,
        }
    }

    #[test]
    fn quaternion_bindings_are_supported_and_single_axis_euler_is_rejected() {
        // 15.0 pedestal clips bind the flap with a quaternion (attribute 2,
        // four component curves); the constant identity quaternion must pass.
        let constant = |v: f32| vec![[0.0, 0.0, 0.0, 0.0, v], [1.0, 0.0, 0.0, 0.0, v]];
        let mut quat_binding = binding("a", 2, 0, [[0.0; 5]; 3]);
        quat_binding.curves = vec![constant(0.0), constant(0.0), constant(0.0), constant(1.0)];
        let quaternion = DoorCompiledCurves {
            open: clip(vec![quat_binding.clone()], 1.0),
            close: clip(vec![quat_binding], 1.0),
        };
        assert!(ChamberCurves::new(&quaternion, &["a"]).is_some());
        let single = DoorCompiledCurves {
            open: clip(vec![binding("a", 4, 1, [[0.0; 5]; 3])], 1.0),
            close: clip(vec![binding("a", 4, 1, [[0.0; 5]; 3])], 1.0),
        };
        assert!(ChamberCurves::new(&single, &["a"]).is_none());
    }
}
