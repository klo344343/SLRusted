//! Diagnostic scalar port of the PhysX 4.1 sphere/triangle and mesh sweep.
//! See GuMidphaseBV4, GuBV4_SphereSweep, GuSweepsMesh and GuSweepSphereTriangle.
//! The Rust collision export supplies affine matrices and its own BVH, not cooked BV4.

//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions
// are met:
//  * Redistributions of source code must retain the above copyright
//    notice, this list of conditions and the following disclaimer.
//  * Redistributions in binary form must reproduce the above copyright
//    notice, this list of conditions and the following disclaimer in the
//    documentation and/or other materials provided with the distribution.
//  * Neither the name of NVIDIA CORPORATION nor the names of its
//    contributors may be used to endorse or promote products derived
//    from this software without specific prior written permission.
//
// THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS ''AS IS'' AND ANY
// EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
// IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR
// PURPOSE ARE DISCLAIMED.  IN NO EVENT SHALL THE COPYRIGHT OWNER OR
// CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
// EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
// PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
// PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY
// OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
// (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
// OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
//
// Copyright (c) 2008-2021 NVIDIA Corporation. All rights reserved.
// Copyright (c) 2004-2008 AGEIA Technologies, Inc. All rights reserved.
// Copyright (c) 2001-2004 NovodeX AG. All rights reserved.

use super::*;
use crate::math::closest_on_triangle_ordered;

const SAME_DISTANCE: f32 = 1e-3; // GuInternal.h
const PARALLEL_RAY_TRIANGLE: f32 = 1e-5; // GuSweepSphereTriangle.cpp
const RAY_SURFACE_OFFSET: f32 = 10.0; // GuIntersectionRay.h

type Impact = (f32, Vec3, Vec3);

#[derive(Clone, Copy)]
struct Sweep {
    center: Vec3,
    dir: Vec3,
    radius: f32,
}

pub(super) fn sweep_mesh(
    mesh: &TriangleMesh,
    inst: &Instance,
    origin: Vec3,
    radius: f32,
    dir: Vec3,
    limit: f32,
) -> Option<Impact> {
    // The inverse affine produces a conservative vertex-space swept AABB test.
    // It replaces the native BV4 stream and mesh-scale box optimization, not the
    // sweep itself. The scaled narrow phase must use world-space spheres.
    let offset = sub(origin, inst.transform.0.map(|row| row[3]));
    let local_origin = inst.inverse.vector(offset);
    let local_dir = inst.inverse.vector(dir);
    let pad = inst
        .inverse
        .0
        .map(|[x, y, z, _]| radius * length([x, y, z]));
    let (query, scaled) = mesh_query(inst, origin, dir, radius);
    let mut closest = if scaled {
        limit + SAME_DISTANCE
    } else {
        f32::MAX
    };
    let mut alignment = 2.0;
    let mut selected: Option<(f32, [Vec3; 3])> = None;
    let inv_dir = local_dir.map(|v| 1.0 / v);
    mesh.bvh
        .ray_padded(local_origin, local_dir, pad, limit, |index, node_limit| {
            let mut tri = mesh.corners(index);
            // Per-triangle local AABB is a conservative candidate filter; leaves of
            // the exported BVH are not the same as the native cooked leaves.
            if triangle_bounds(&tri)
                .ray_padded(pad, local_origin, inv_dir, limit)
                .is_none()
            {
                return Some(node_limit);
            }
            if scaled {
                if inst.mirrored {
                    tri.swap(1, 2);
                }
                tri = tri.map(|v| inst.transform.point(v)); // Cm::Matrix34::transform
            }
            let current = selected.map_or(limit, |hit| hit.0);
            let narrow_limit = current + SAME_DISTANCE * current.max(1.0);
            let Some((t, score, _)) = query.triangle(tri, scaled.then_some(narrow_limit)) else {
                return Some(node_limit);
            };
            if prediction_sweep::keep_triangle(t, score, closest, alignment, limit) {
                closest = closest.min(t);
                alignment = score;
                selected = Some((t, tri));
            }
            // UnityEngine.Physics.SphereCast does not expose initial-overlap hits.
            // A zero hit wins the internal mesh query, so discard the entire mesh.
            if t == 0.0 {
                None
            } else {
                Some(selected.map_or(node_limit, |hit| hit.0))
            }
        });
    let (t, [a, b, c]) = selected.filter(|hit| hit.0 > 0.0)?;
    Some(query.contact(inst, scaled, t, [a, b, c]))
}

fn mesh_query(inst: &Instance, origin: Vec3, dir: Vec3, radius: f32) -> (Sweep, bool) {
    let offset = sub(origin, inst.transform.0.map(|row| row[3]));
    let local_origin = inst.inverse.vector(offset);
    let local_dir = inst.inverse.vector(dir);
    let column_norm2 = |i| {
        dot(
            inst.transform.0.map(|row| row[i]),
            inst.transform.0.map(|row| row[i]),
        )
    };
    let scaled = inst.mirrored || (0..3).any(|i| column_norm2(i) != 1.0);
    let query = if scaled {
        Sweep {
            center: origin,
            dir,
            radius,
        }
    } else {
        Sweep {
            center: local_origin,
            dir: local_dir,
            radius,
        }
    };
    (query, scaled)
}

/// Sweep one already-selected triangle with the reference narrow phase.
/// Returns the impact and whether it is a face hit (the hybrid path keeps the
/// prediction distance for face hits, where it matches the native result,
/// and takes the reference distance for edge/vertex hits).
pub(super) fn sweep_triangle(
    inst: &Instance,
    origin: Vec3,
    dir: Vec3,
    radius: f32,
    mut vertices: [Vec3; 3],
) -> Option<(Impact, bool)> {
    let (query, scaled) = mesh_query(inst, origin, dir, radius);
    if scaled {
        if inst.mirrored {
            vertices.swap(1, 2);
        }
        vertices = vertices.map(|v| inst.transform.point(v));
    }
    let (t, _, face) = query.triangle(vertices, None)?;
    Some((query.contact(inst, scaled, t, vertices), face))
}

/// Reconstruct only the contact, on the already selected prediction triangle and distance.
pub(super) fn reconstruct_contact(
    inst: &Instance,
    origin: Vec3,
    radius: f32,
    dir: Vec3,
    distance: f32,
    mut vertices: [Vec3; 3],
) -> Impact {
    let (query, scaled) = mesh_query(inst, origin, dir, radius);
    if scaled {
        if inst.mirrored {
            vertices.swap(1, 2);
        }
        // Use the same world vertices as the scaled candidate score.
        vertices = vertices.map(|[x, y, z]| {
            inst.transform
                .0
                .map(|[a, b, c, p]| ((p + a * x) + b * y) + c * z)
        });
    }
    query.contact(inst, scaled, distance, vertices)
}

impl Sweep {
    fn contact(self, inst: &Instance, scaled: bool, t: f32, [a, b, c]: [Vec3; 3]) -> Impact {
        let center = add(self.center, scale(self.dir, t));
        let point = closest_on_triangle_ordered::<true>(center, a, b, c);
        let delta = sub(center, point);
        let normal = if length(delta) < 1e-3 {
            normalized(cross(sub(b, a), sub(c, a)))
        } else {
            normalized(delta)
        };
        if scaled {
            (t, point, normal)
        } else {
            (
                t,
                inst.transform.point(point),
                inst.transform.vector(normal),
            )
        }
    }
    fn triangle(self, tri: [Vec3; 3], scaled_limit: Option<f32>) -> Option<(f32, f32, bool)> {
        let [a, b, c] = tri;
        let ab = sub(b, a);
        let ac = sub(c, a);
        let raw_normal = cross(ab, ac);
        if dot(raw_normal, self.dir) > 0.0 {
            return None;
        }
        let magnitude = length(raw_normal);
        if magnitude == 0.0 {
            return None;
        }
        let normal = scale(raw_normal, 1.0 / magnitude);
        let delta = sub(
            closest_on_triangle_ordered::<true>(self.center, a, b, c),
            self.center,
        );
        if dot(delta, delta) <= self.radius * self.radius {
            return Some((0.0, -dot(normal, self.dir).abs(), false));
        }
        if scaled_limit.is_some_and(|lim| self.cull(tri, lim)) {
            return None;
        }
        let r = scale(normal, self.radius);
        let r = if dot(self.dir, r) >= 0.0 {
            scale(r, -1.0)
        } else {
            r
        };
        let p = cross(self.dir, ac);
        let det = dot(ab, p);
        if det.abs() < PARALLEL_RAY_TRIANGLE {
            return None;
        }
        let inv = 1.0 / det;
        let shifted = sub(sub(self.center, r), a);
        let u = dot(shifted, p) * inv;
        let q = cross(shifted, ab);
        let v = dot(self.dir, q) * inv;
        let uv = u + v;
        let mut face = false;
        let t = if (0.0..=1.0).contains(&u) && v >= 0.0 && uv <= 1.0 {
            face = true;
            dot(ac, q) * inv
        } else {
            let vertex_or_edge = |i: usize, j: usize, k: usize| {
                let point = add(add(scale(b, u), scale(c, v)), scale(a, (1.0 - u) - v));
                [j, k].into_iter().find(|&adjacent| {
                    let edge = sub(tri[i], tri[adjacent]);
                    dot(edge, sub(point, tri[adjacent])) < dot(edge, edge)
                })
            };
            let (i, j) = if u < 0.0 && v < 0.0 {
                (0, vertex_or_edge(0, 1, 2))
            } else if u < 0.0 && uv > 1.0 {
                (2, vertex_or_edge(2, 0, 1))
            } else if u < 0.0 {
                (0, Some(2))
            } else if v < 0.0 && uv > 1.0 {
                (1, vertex_or_edge(1, 0, 2))
            } else if v < 0.0 {
                (0, Some(1))
            } else {
                (1, Some(2))
            };
            match j {
                None => ray_vertex(self.center, self.dir, tri[i], self.radius)?,
                Some(j) => ray_edge(self.center, self.dir, tri[i], tri[j], self.radius)?,
            }
        };
        (t >= 0.0 && scaled_limit.is_none_or(|lim| t <= lim))
            .then(|| (t, -dot(normal, self.dir).abs(), face))
    }

    fn cull(self, tri: [Vec3; 3], limit: f32) -> bool {
        let centroid = scale(add(add(tri[0], tri[1]), tri[2]), 1.0 / 3.0);
        let d = sub(centroid, self.center);
        let along = dot(d, self.dir).clamp(0.0, limit);
        let d = length(sub(d, scale(self.dir, along))) - self.radius - 0.0001;
        if d >= 0.0
            && tri.iter().all(|&p| {
                let r = sub(centroid, p);
                d * d > dot(r, r)
            })
        {
            return true;
        }
        let origin = dot(self.center, self.dir);
        let projection = tri.map(|p| dot(p, self.dir));
        let radius = self.radius + (0.001 + SAME_DISTANCE);
        projection.into_iter().all(|v| v > origin + limit + radius)
            || projection.into_iter().all(|v| v < origin - radius)
    }
}

fn ray_vertex(center: Vec3, dir: Vec3, vertex: Vec3, r: f32) -> Option<f32> {
    let shift = (length(sub(center, vertex)) - r - RAY_SURFACE_OFFSET).max(0.0);
    let delta = sub(vertex, add(center, scale(dir, shift)));
    let p = dot(dir, delta);
    let off2 = dot(delta, delta);
    let r2 = r * r;
    if off2 <= r2 {
        return Some(shift);
    }
    let radicand = r2 - (off2 - p * p);
    (p > 0.0 && radicand >= 0.0).then(|| p - radicand.sqrt() + shift)
}

fn ray_edge(center: Vec3, dir: Vec3, a: Vec3, b: Vec3, r: f32) -> Option<f32> {
    let w = sub(b, a);
    let diff = sub(center, a);
    let t = dot(diff, w);
    let dd = dot(w, w);
    let q = if t <= 0.0 {
        diff
    } else if t >= dd {
        sub(diff, w)
    } else {
        sub(diff, scale(w, t / dd))
    };
    let shift = length(q) - r;
    if shift <= 0.0 {
        return Some(0.0);
    }
    let shift = (shift - RAY_SURFACE_OFFSET).max(0.0);
    let origin = add(center, scale(dir, shift));
    let wl = length(w);
    if wl <= 1e-6 {
        return ray_vertex(origin, dir, a, r).map(|t| t + shift);
    }
    let w = scale(w, 1.0 / wl);
    let [wx, wy, wz] = w;
    let u = if wx.abs() >= wy.abs() {
        let rec = 1.0 / (wx * wx + wz * wz).sqrt();
        [-wz * rec, 0.0, wx * rec]
    } else {
        let rec = 1.0 / (wy * wy + wz * wz).sqrt();
        [0.0, wz * rec, -wy * rec]
    };
    let v = normalized(cross(w, u));
    let project = |p| [dot(u, p), dot(v, p), dot(w, p)];
    let local_dir = project(dir);
    let dl = length(local_dir);
    let inv_dl = if dl != 0.0 { 1.0 / dl } else { 0.0 };
    let [dx, dy, dz] = scale(local_dir, inv_dl);
    let [px, py, pz] = project(sub(origin, a));
    let r2 = r * r;
    if dz.abs() >= 1.0 - f32::EPSILON || dl < f32::EPSILON {
        let axis = dot(dir, w);
        let discriminant = r2 - px * px - py * py;
        if discriminant < 0.0 || axis == 0.0 {
            return None;
        }
        let root = discriminant.sqrt();
        let [lo, hi] = if axis < 0.0 {
            [pz + root, -(wl - pz + root)]
        } else {
            [-(pz + root), wl - pz + root]
        };
        return Some((lo * inv_dl).min(hi * inv_dl) + shift);
    }
    let qa = dx * dx + dy * dy;
    let mut qb = px * dx + py * dy;
    let mut qc = px * px + py * py - r2;
    let disc = qb * qb - qa * qc;
    if disc < 0.0 {
        return None;
    }
    if disc == 0.0 {
        let t = -qb / qa;
        if (0.0..=wl).contains(&(pz + t * dz)) {
            return Some(t * inv_dl + shift);
        }
    }
    let root = disc.sqrt();
    let inv_qa = 1.0 / qa;
    let mut hits = [f32::MAX; 2];
    let mut n = 0;
    let mut push = |t: f32| {
        hits[n] = t * inv_dl;
        n += 1;
        (n == 2).then(|| hits[0].min(hits[1]) + shift)
    };
    if disc > 0.0 {
        for t in [(-qb - root) * inv_qa, (-qb + root) * inv_qa] {
            if (-1e-3..=wl + 1e-3).contains(&(pz + t * dz))
                && let Some(hit) = push(t)
            {
                return Some(hit);
            }
        }
    }
    qb += pz * dz;
    qc += pz * pz;
    for upper in [false, true] {
        if upper {
            qb -= dz * wl;
            qc += wl * (wl - 2.0 * pz);
        }
        let d = qb * qb - qc;
        if d < 0.0 {
            continue;
        }
        let root = d.sqrt();
        let roots = if d == 0.0 {
            [-qb, -qb]
        } else {
            [-qb - root, -qb + root]
        };
        for &t in &roots[..if d == 0.0 { 1 } else { 2 }] {
            let z = pz + t * dz;
            if ((upper && z >= wl) || (!upper && z <= 0.0))
                && let Some(hit) = push(t)
            {
                return Some(hit);
            }
        }
    }
    (n == 1).then(|| hits[0] + shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRI: [Vec3; 3] = [[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]];
    const DOWN: Vec3 = [0.0, 0.0, -1.0];

    #[test]
    fn reference_sweep_classifies_face_edge_vertex_and_overlap() {
        let cast = |center| {
            Sweep {
                center,
                dir: DOWN,
                radius: 0.5,
            }
            .triangle(TRI, Some(2.0))
        };
        assert_eq!(cast([0.5, 0.5, 2.0]), Some((1.5, -1.0, true)));
        assert!((cast([0.5, -0.3, 2.0]).unwrap().0 - 1.6).abs() < 1e-6);
        let vertex_time = 2.0 - (0.25_f32 - 0.18).sqrt();
        assert!((cast([-0.3, -0.3, 2.0]).unwrap().0 - vertex_time).abs() < 1e-6);
        assert_eq!(cast([0.5, 0.5, 0.25]), Some((0.0, -1.0, false)));
        assert_eq!(cast([-0.5, -0.5, 2.0]), None);
        assert_eq!(
            Sweep {
                center: [0.5, 0.5, -2.0],
                dir: [0.0, 0.0, 1.0],
                radius: 0.5
            }
            .triangle(TRI, Some(2.0)),
            None
        );
    }

    #[test]
    fn reference_sweep_preserves_world_radius_and_flips_mirrored_winding() {
        let make_world = |transform| {
            PhysicsWorld::new(
                Layers {
                    names: vec!["Default".into()],
                    collision_matrix: vec![1],
                },
                vec![TriangleMesh::new(TRI.to_vec(), vec![[0, 1, 2]])],
                vec![(Shape::Mesh(0), transform, 0, false, 0, 0)],
            )
        };
        let pose = Affine::translation([3.0, 4.0, 5.0]);
        for sx in [-2.0, 1.0, 2.0] {
            let sz = if sx == 1.0 { 1.0 } else { 3.0 };
            let world = make_world(pose.then(&Affine::scaling([sx, 1.0, sz])));
            let origin = [3.0 + sx * 0.5, 4.5, 7.0];
            let cast = |origin, limit| {
                world.diagnostic_sphere_cast_scp018_reference(
                    origin,
                    0.5,
                    DOWN,
                    limit,
                    Filter::solid(1),
                )
            };
            let hit = cast(origin, 2.0).expect("hit within query distance");
            assert_eq!(hit.distance.to_bits(), 1.5f32.to_bits());
            assert_eq!(hit.point, [origin[0], origin[1], 5.0]);
            assert_eq!(hit.normal, [0.0, 0.0, 1.0]);
            assert!(cast(origin, 1.0).is_none());
            assert!(cast([origin[0], origin[1], 5.25], 2.0).is_none());
        }
    }
}
