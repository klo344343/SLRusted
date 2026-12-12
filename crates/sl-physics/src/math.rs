//! Vectors, affine transforms and bounding boxes (Unity's conventions: left-handed, y up; a
//! triangle's front face is the one its vertices wind clockwise on, `Cross(b - a, c - a)`).

pub type Vec3 = [f32; 3];

pub fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

pub fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub fn scale(a: Vec3, k: f32) -> Vec3 {
    [a[0] * k, a[1] * k, a[2] * k]
}

pub fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub fn length(a: Vec3) -> f32 {
    dot(a, a).sqrt()
}

pub fn normalized(a: Vec3) -> Vec3 {
    let m = length(a);
    if m > 1e-12 {
        scale(a, 1.0 / m)
    } else {
        [0.0; 3]
    }
}

/// A 3x4 affine transform (rows; the last column is the translation).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine(pub [[f32; 4]; 3]);

impl Affine {
    pub const IDENTITY: Affine = Affine([
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
    ]);

    /// From 12 numbers, row by row.
    pub fn from_rows(m: &[f32; 12]) -> Self {
        Affine([
            [m[0], m[1], m[2], m[3]],
            [m[4], m[5], m[6], m[7]],
            [m[8], m[9], m[10], m[11]],
        ])
    }

    pub fn translation(t: Vec3) -> Self {
        let mut a = Self::IDENTITY;
        for (i, row) in a.0.iter_mut().enumerate() {
            row[3] = t[i];
        }
        a
    }

    /// A per-axis scale (a diagonal linear part, no translation).
    pub fn scaling(s: Vec3) -> Self {
        let mut a = Self::IDENTITY;
        for (i, row) in a.0.iter_mut().enumerate() {
            row[i] = s[i];
        }
        a
    }

    /// Translation and rotation (a quaternion x, y, z, w).
    pub fn from_pose(position: Vec3, q: [f32; 4]) -> Self {
        let [x, y, z, w] = q;
        Affine([
            [
                1.0 - 2.0 * (y * y + z * z),
                2.0 * (x * y - z * w),
                2.0 * (x * z + y * w),
                position[0],
            ],
            [
                2.0 * (x * y + z * w),
                1.0 - 2.0 * (x * x + z * z),
                2.0 * (y * z - x * w),
                position[1],
            ],
            [
                2.0 * (x * z - y * w),
                2.0 * (y * z + x * w),
                1.0 - 2.0 * (x * x + y * y),
                position[2],
            ],
        ])
    }

    pub fn point(&self, p: Vec3) -> Vec3 {
        std::array::from_fn(|i| {
            let r = &self.0[i];
            r[0] * p[0] + r[1] * p[1] + r[2] * p[2] + r[3]
        })
    }

    pub fn vector(&self, v: Vec3) -> Vec3 {
        std::array::from_fn(|i| {
            let r = &self.0[i];
            r[0] * v[0] + r[1] * v[1] + r[2] * v[2]
        })
    }

    /// `self * other`.
    pub fn then(&self, other: &Affine) -> Affine {
        let a = &self.0;
        let b = &other.0;
        Affine(std::array::from_fn(|i| {
            std::array::from_fn(|j| {
                let mut v = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
                if j == 3 {
                    v += a[i][3];
                }
                v
            })
        }))
    }

    pub fn determinant(&self) -> f32 {
        let m = &self.0;
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    }

    /// The inverse, if the linear part is invertible.
    pub fn inverse(&self) -> Option<Affine> {
        let m = &self.0;
        let det = self.determinant();
        if det.abs() < 1e-12 {
            return None;
        }
        let inv_det = 1.0 / det;
        let c = |r0: usize, c0: usize, r1: usize, c1: usize| {
            m[r0][c0] * m[r1][c1] - m[r0][c1] * m[r1][c0]
        };
        let l = [
            [c(1, 1, 2, 2), -c(0, 1, 2, 2), c(0, 1, 1, 2)],
            [-c(1, 0, 2, 2), c(0, 0, 2, 2), -c(0, 0, 1, 2)],
            [c(1, 0, 2, 1), -c(0, 0, 2, 1), c(0, 0, 1, 1)],
        ];
        let l: [[f32; 3]; 3] = l.map(|row| row.map(|v| v * inv_det));
        let t = [m[0][3], m[1][3], m[2][3]];
        Some(Affine(std::array::from_fn(|i| {
            let r = l[i];
            [r[0], r[1], r[2], -(r[0] * t[0] + r[1] * t[1] + r[2] * t[2])]
        })))
    }

    /// The normal transform: the inverse transpose applied to a local normal, given the inverse.
    pub fn normal_from_inverse(inverse: &Affine, n: Vec3) -> Vec3 {
        let m = &inverse.0;
        [
            m[0][0] * n[0] + m[1][0] * n[1] + m[2][0] * n[2],
            m[0][1] * n[0] + m[1][1] * n[1] + m[2][1] * n[2],
            m[0][2] * n[0] + m[1][2] * n[1] + m[2][2] * n[2],
        ]
    }
}

/// An axis-aligned box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Aabb {
    pub const EMPTY: Aabb = Aabb {
        min: [f32::INFINITY; 3],
        max: [f32::NEG_INFINITY; 3],
    };

    pub fn grow(&mut self, p: Vec3) {
        self.min = std::array::from_fn(|i| self.min[i].min(p[i]));
        self.max = std::array::from_fn(|i| self.max[i].max(p[i]));
    }

    pub fn union(&self, o: &Aabb) -> Aabb {
        Aabb {
            min: std::array::from_fn(|i| self.min[i].min(o.min[i])),
            max: std::array::from_fn(|i| self.max[i].max(o.max[i])),
        }
    }

    pub fn center(&self) -> Vec3 {
        std::array::from_fn(|i| (self.min[i] + self.max[i]) * 0.5)
    }

    pub fn overlaps(&self, o: &Aabb) -> bool {
        (0..3).all(|i| self.min[i] <= o.max[i] && o.min[i] <= self.max[i])
    }

    /// Grown by `pad` on each side.
    pub fn padded(&self, pad: Vec3) -> Aabb {
        Aabb {
            min: sub(self.min, pad),
            max: add(self.max, pad),
        }
    }

    /// The box around this one under a transform.
    pub fn transformed(&self, m: &Affine) -> Aabb {
        let mut out = Aabb::EMPTY;
        for k in 0..8 {
            let p = [
                if k & 1 == 0 { self.min[0] } else { self.max[0] },
                if k & 2 == 0 { self.min[1] } else { self.max[1] },
                if k & 4 == 0 { self.min[2] } else { self.max[2] },
            ];
            out.grow(m.point(p));
        }
        out
    }

    /// The entry distance of a ray (`inv_dir` = 1 / direction) within [0, max].
    pub fn ray(&self, origin: Vec3, inv_dir: Vec3, max: f32) -> Option<f32> {
        self.ray_padded([0.0; 3], origin, inv_dir, max)
    }

    /// Like `ray`, with the box grown by `pad` on each side. Padding is applied per axis inside
    /// the slab test instead of building a temporary box: swept queries do this for every BVH
    /// node and every triangle bounds test.
    pub fn ray_padded(&self, pad: Vec3, origin: Vec3, inv_dir: Vec3, max: f32) -> Option<f32> {
        let mut t0 = 0.0f32;
        let mut t1 = max;
        for i in 0..3 {
            let min = self.min[i] - pad[i];
            let max_i = self.max[i] + pad[i];
            if min > max_i {
                return None;
            }
            let a = (min - origin[i]) * inv_dir[i];
            let b = (max_i - origin[i]) * inv_dir[i];
            // NaN (0 * inf on a slab edge) keeps the current range.
            if a.is_nan() || b.is_nan() {
                continue;
            }
            let (near, far) = if a <= b { (a, b) } else { (b, a) };
            if near > t0 {
                t0 = near;
            }
            if far < t1 {
                t1 = far;
            }
            if t0 > t1 {
                return None;
            }
        }
        (t0 <= t1).then_some(t0)
    }
}

/// A quaternion product (x, y, z, w), Unity's convention.
pub fn q_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

pub fn q_conj(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

pub fn q_normalized(q: [f32; 4]) -> [f32; 4] {
    let length = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if length > 1e-12 {
        q.map(|v| v / length)
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// `rotate(q, v)`: the vector turned by a unit quaternion.
pub fn q_rotate(q: [f32; 4], v: Vec3) -> Vec3 {
    let [x, y, z, w] = q;
    let (tx, ty, tz) = (
        2.0 * (y * v[2] - z * v[1]),
        2.0 * (z * v[0] - x * v[2]),
        2.0 * (x * v[1] - y * v[0]),
    );
    [
        v[0] + w * tx + (y * tz - z * ty),
        v[1] + w * ty + (z * tx - x * tz),
        v[2] + w * tz + (x * ty - y * tx),
    ]
}

/// `q` conjugated into another frame: `frame * q * frame⁻¹`.
pub fn q_rebased(q: [f32; 4], frame: [f32; 4]) -> [f32; 4] {
    q_mul(q_mul(frame, q), q_conj(frame))
}

/// `slerp(identity, q, t)`; a negative `t` extrapolates through the inverse rotation, which is
/// how a reversing animation reads.
pub fn q_slerp_identity(q: [f32; 4], t: f32) -> [f32; 4] {
    let q = q_normalized(q);
    let dot = q[3].clamp(-1.0, 1.0);
    let angle = dot.acos();
    let sin = angle.sin();
    let q = if dot < 0.0 {
        [-q[0], -q[1], -q[2], -q[3]]
    } else {
        q
    };
    let dot = dot.abs();
    if sin.abs() < 1e-6 {
        // Near identity: the linear part is exact enough and avoids a 0/0.
        let v = [q[0] * t, q[1] * t, q[2] * t, 1.0];
        return q_normalized(v);
    }
    let angle = dot.acos();
    let (s0, s1) = ((1.0 - t) * angle, t * angle);
    let (w0, w1) = (s0.sin() / sin, s1.sin() / sin);
    q_normalized([q[0] * w1, q[1] * w1, q[2] * w1, w0 + q[3] * w1])
}

/// The rotation part of a transform as a quaternion (columns normalised first, so a uniformly
/// scaled parent still yields a rotation).
pub fn q_from_affine(m: &Affine) -> [f32; 4] {
    let columns: [Vec3; 3] = std::array::from_fn(|c| [m.0[0][c], m.0[1][c], m.0[2][c]]);
    let lengths = columns.map(|column| length(column).max(1e-12));
    let a = scale(columns[0], 1.0 / lengths[0]);
    let b = scale(columns[1], 1.0 / lengths[1]);
    let c = scale(columns[2], 1.0 / lengths[2]);
    let (a, b, c) = if dot(a, cross(b, c)) < 0.0 {
        (scale(a, -1.0), b, c)
    } else {
        (a, b, c)
    };
    let trace = a[0] + b[1] + c[2];
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [
            (b[2] - c[1]) / s,
            (c[0] - a[2]) / s,
            (a[1] - b[0]) / s,
            0.25 * s,
        ]
    } else if a[0] > b[1] && a[0] > c[2] {
        let s = (1.0 + a[0] - b[1] - c[2]).sqrt() * 2.0;
        [
            0.25 * s,
            (b[0] + a[1]) / s,
            (c[0] + a[2]) / s,
            (b[2] - c[1]) / s,
        ]
    } else if b[1] > c[2] {
        let s = (1.0 + b[1] - a[0] - c[2]).sqrt() * 2.0;
        [
            (b[0] + a[1]) / s,
            0.25 * s,
            (c[1] + b[2]) / s,
            (c[0] - a[2]) / s,
        ]
    } else {
        let s = (1.0 + c[2] - a[0] - b[1]).sqrt() * 2.0;
        [
            (c[0] + a[2]) / s,
            (c[1] + b[2]) / s,
            0.25 * s,
            (a[1] - b[0]) / s,
        ]
    };
    q_normalized(q)
}

/// The point of triangle `a b c` closest to `p` (Ericson, Real-Time Collision Detection 5.1.5).
pub fn closest_on_triangle(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    closest_on_triangle_ordered::<false>(p, a, b, c)
}

pub(crate) fn closest_on_triangle_ordered<const LEFT_ASSOC: bool>(
    p: Vec3,
    a: Vec3,
    b: Vec3,
    c: Vec3,
) -> Vec3 {
    let ab = sub(b, a);
    let ac = sub(c, a);
    let ap = sub(p, a);
    let d1 = dot(ab, ap);
    let d2 = dot(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = sub(p, b);
    let d3 = dot(ab, bp);
    let d4 = dot(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return add(a, scale(ab, d1 / (d1 - d3)));
    }
    let cp = sub(p, c);
    let d5 = dot(ab, cp);
    let d6 = dot(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return add(a, scale(ac, d2 / (d2 - d6)));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        return add(b, scale(sub(c, b), (d4 - d3) / ((d4 - d3) + (d5 - d6))));
    }
    let denom = 1.0 / (va + vb + vc);
    if LEFT_ASSOC {
        add(add(a, scale(ab, vb * denom)), scale(ac, vc * denom))
    } else {
        add(a, add(scale(ab, vb * denom), scale(ac, vc * denom)))
    }
}

/// Möller–Trumbore: the distance along the ray and whether the front face was hit.
pub fn ray_triangle(origin: Vec3, dir: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Option<(f32, bool)> {
    let e1 = sub(b, a);
    let e2 = sub(c, a);
    let p = cross(dir, e2);
    let det = dot(e1, p);
    if det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let s = sub(origin, a);
    let u = dot(s, p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = cross(s, e1);
    let v = dot(dir, q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = dot(e2, q) * inv;
    if t < 0.0 {
        return None;
    }
    let front = dot(dir, cross(e1, e2)) < 0.0;
    Some((t, front))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn affine_inverse_and_pose() {
        let half = std::f32::consts::FRAC_PI_4;
        let m = Affine::from_pose([1.0, 2.0, 3.0], [0.0, half.sin(), 0.0, half.cos()]);
        // 90 degrees about y: +z goes to +x.
        let p = m.point([0.0, 0.0, 1.0]);
        assert!((p[0] - 2.0).abs() < 1e-5 && (p[2] - 3.0).abs() < 1e-5);
        let inv = m.inverse().unwrap();
        let back = inv.point(p);
        assert!(
            back.iter()
                .zip([0.0, 0.0, 1.0])
                .all(|(a, b)| (a - b).abs() < 1e-5)
        );
        let scaled =
            Affine::from_rows(&[2.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        assert!(scaled.determinant() < 0.0);
        assert_eq!(
            scaled
                .then(&Affine::translation([1.0, 1.0, 1.0]))
                .point([0.0; 3]),
            [2.0, -1.0, 1.0]
        );
    }

    #[test]
    fn triangle_queries() {
        // A floor triangle facing up (clockwise seen from above in Unity's left-handed axes).
        let (a, b, c) = ([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]);
        assert!(cross(sub(b, a), sub(c, a))[1] > 0.0);
        let (t, front) = ray_triangle([0.2, 1.0, 0.2], [0.0, -1.0, 0.0], a, b, c).unwrap();
        assert!((t - 1.0).abs() < 1e-6 && front);
        let (_, front) = ray_triangle([0.2, -1.0, 0.2], [0.0, 1.0, 0.0], a, b, c).unwrap();
        assert!(!front);
        let p = closest_on_triangle([0.2, 5.0, 0.2], a, b, c);
        assert!((p[0] - 0.2).abs() < 1e-6 && p[1] == 0.0 && (p[2] - 0.2).abs() < 1e-6);
        let bx = Aabb {
            min: [0.0; 3],
            max: [1.0; 3],
        };
        assert_eq!(
            bx.ray([-1.0, 0.5, 0.5], [1.0, f32::INFINITY, f32::INFINITY], 5.0),
            Some(1.0)
        );
        assert_eq!(
            bx.ray(
                [-1.0, 0.0, 1.0],
                [1.0, f32::INFINITY, f32::NEG_INFINITY],
                5.0
            ),
            Some(1.0)
        );
        assert_eq!(
            bx.ray([-1.0, 2.0, 0.5], [1.0, f32::INFINITY, f32::INFINITY], 5.0),
            None
        );
        let inv = [1.0, f32::INFINITY, f32::INFINITY];
        assert_eq!(
            bx.ray_padded([0.5; 3], [-1.0, 0.5, 0.5], inv, 5.0),
            Some(0.5)
        );
        assert_eq!(
            bx.ray_padded([0.25; 3], [-1.0, 1.2, 0.5], inv, 5.0),
            Some(0.75)
        );
        assert_eq!(bx.ray_padded([0.25; 3], [-1.0, 1.3, 0.5], inv, 5.0), None);
    }
}
