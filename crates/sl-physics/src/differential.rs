//! Test-only oracle for the query optimizations in `337cfc3` and `57e53eb`.
//!
//! `Reference` reproduces the pre-optimization query paths: static BVH traversal plus a linear
//! walk over every dynamic collider, no `body_bounds` and no per-triangle AABB prefilter. The
//! exact intersection math (`ray_triangle`, `sphere_triangle`, `ray_primitive` and the contact
//! enumeration) is shared with the optimized path, so a mismatch points at broad phase,
//! traversal order or the prefilter rather than at the primitives themselves.

use super::*;

struct Reference<'a>(&'a PhysicsWorld);

impl Reference<'_> {
    /// Front-face ray hit without the per-triangle AABB prefilter (the `337cfc3^` path).
    fn ray_instance(
        &self,
        inst: &Instance,
        origin: Vec3,
        dir: Vec3,
        limit: f32,
    ) -> Option<(f32, Vec3)> {
        match inst.shape {
            Shape::Mesh(m) => {
                let mesh = &self.0.meshes[m as usize];
                let o = inst.inverse.point(origin);
                let d = inst.inverse.vector(dir);
                let mut best: Option<(f32, u32)> = None;
                mesh.bvh.ray(o, d, limit, |t, lim| {
                    let [a, b, c] = mesh.corners(t);
                    if let Some((dist, true)) = ray_triangle(o, d, a, b, c)
                        && dist <= lim
                    {
                        best = Some((dist, t));
                        return Some(dist);
                    }
                    Some(lim)
                });
                let (dist, t) = best?;
                let [a, b, c] = mesh.corners(t);
                let n = Affine::normal_from_inverse(&inst.inverse, cross(sub(b, a), sub(c, a)));
                Some((dist, normalized(n)))
            }
            primitive => ray_primitive(primitive, &inst.inverse, origin, dir, limit),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn hit_ray(
        &self,
        index: usize,
        inst: &Instance,
        origin: Vec3,
        dir: Vec3,
        inv_dir: Vec3,
        limit: f32,
        mask: Filter,
    ) -> Option<Hit> {
        if !self.0.active(inst, mask)
            || inst
                .bounds
                .padded([0.0; 3])
                .ray(origin, inv_dir, limit)
                .is_none()
        {
            return None;
        }
        let (distance, normal) = self.ray_instance(inst, origin, dir, limit)?;
        Some(Hit {
            distance,
            point: add(origin, scale(dir, distance)),
            normal,
            layer: inst.layer,
            group: inst.group,
            owner: inst.owner,
            instance: index,
        })
    }

    fn walk_ray(
        &self,
        origin: Vec3,
        dir: Vec3,
        mut max: f32,
        mask: Filter,
        mut visit: impl FnMut(Hit) -> f32,
    ) {
        if max < 0.0 || dir == [0.0; 3] {
            return;
        }
        let inv_dir = dir.map(|d| 1.0 / d);
        self.0.tlas.ray(origin, dir, max, |index, limit| {
            let index = index as usize;
            if let Some(hit) = self.hit_ray(
                index,
                &self.0.instances[index],
                origin,
                dir,
                inv_dir,
                limit,
                mask,
            ) {
                max = max.min(visit(hit));
                return Some(max);
            }
            Some(limit)
        });
        for (k, inst) in self.0.dynamic.iter().enumerate() {
            if let Some(hit) = self.hit_ray(
                self.0.instances.len() + k,
                inst,
                origin,
                dir,
                inv_dir,
                max,
                mask,
            ) {
                max = max.min(visit(hit));
            }
        }
    }

    fn raycast(&self, origin: Vec3, dir: Vec3, max: f32, mask: Filter) -> Option<Hit> {
        let mut best = None;
        self.walk_ray(origin, normalized(dir), max, mask, |hit| {
            if best.is_none_or(|b: Hit| hit.distance < b.distance) {
                best = Some(hit);
            }
            best.map_or(max, |b: Hit| b.distance)
        });
        best
    }

    fn raycast_all(&self, origin: Vec3, dir: Vec3, max: f32, mask: Filter) -> Vec<Hit> {
        let mut hits = Vec::new();
        self.walk_ray(origin, normalized(dir), max, mask, |hit| {
            hits.push(hit);
            max
        });
        hits.sort_by(|a, b| {
            a.distance
                .total_cmp(&b.distance)
                .then(a.instance.cmp(&b.instance))
        });
        hits
    }

    fn linecast(&self, from: Vec3, to: Vec3, mask: Filter) -> bool {
        let d = sub(to, from);
        let len = length(d);
        len > 0.0 && self.raycast(from, d, len, mask).is_some()
    }

    fn sphere_contacts(
        &self,
        center: Vec3,
        radius: f32,
        mask: Filter,
        mut visit: impl FnMut(usize, u32, Vec3, Vec3) -> bool,
    ) {
        if radius < 0.0 {
            return;
        }
        let query = Aabb {
            min: center.map(|c| c - radius),
            max: center.map(|c| c + radius),
        };
        let mut keep_going = true;
        self.0.tlas.overlap(&query, |index| {
            let index = index as usize;
            keep_going = self.0.instance_contacts(
                index,
                &self.0.instances[index],
                center,
                radius,
                mask,
                &query,
                &mut visit,
            );
            keep_going
        });
        for (k, inst) in self.0.dynamic.iter().enumerate() {
            if !keep_going {
                return;
            }
            keep_going = self.0.instance_contacts(
                self.0.instances.len() + k,
                inst,
                center,
                radius,
                mask,
                &query,
                &mut visit,
            );
        }
    }

    fn check_sphere(&self, center: Vec3, radius: f32, mask: Filter) -> bool {
        let mut any = false;
        self.sphere_contacts(center, radius, mask, |_, _, _, _| {
            any = true;
            false
        });
        any
    }

    fn overlap_sphere(&self, center: Vec3, radius: f32, mask: Filter) -> Vec<Overlap> {
        if radius < 0.0 {
            return Vec::new();
        }
        let query = Aabb {
            min: center.map(|c| c - radius),
            max: center.map(|c| c + radius),
        };
        let mut out = Vec::new();
        let mut push = |index: usize, inst: &Instance| {
            if !self.0.instance_contacts(
                index,
                inst,
                center,
                radius,
                mask,
                &query,
                &mut |_, _, _, _| false,
            ) {
                out.push(Overlap {
                    layer: inst.layer,
                    group: inst.group,
                    owner: inst.owner,
                    instance: index,
                });
            }
        };
        self.0.tlas.overlap(&query, |index| {
            let index = index as usize;
            push(index, &self.0.instances[index]);
            true
        });
        for (k, inst) in self.0.dynamic.iter().enumerate() {
            push(self.0.instances.len() + k, inst);
        }
        out.sort_by_key(|o| o.instance);
        out
    }

    /// Swept-sphere hit without the per-triangle AABB prefilter (the `337cfc3^` path).
    #[allow(clippy::too_many_arguments)]
    fn sphere_instance(
        &self,
        inst: &Instance,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        limit: f32,
        initial_overlap: bool,
    ) -> Option<(f32, Vec3, Vec3)> {
        match inst.shape {
            Shape::Mesh(m) => {
                let mesh = &self.0.meshes[m as usize];
                let o = inst.inverse.point(origin);
                let d = inst.inverse.vector(dir);
                let inv_m = &inst.inverse.0;
                let pad: Vec3 = std::array::from_fn(|i| {
                    radius * length([inv_m[i][0], inv_m[i][1], inv_m[i][2]])
                });
                let mut best: Option<(f32, Vec3, Vec3)> = None;
                let mut best_overlap_d2 = f32::INFINITY;
                mesh.bvh.ray_padded(o, d, pad, limit, |t, lim| {
                    let [a, b, c] = mesh.corners(t).map(|v| inst.transform.point(v));
                    if let Some((dist, point, normal)) = sphere_triangle(
                        origin,
                        radius,
                        dir,
                        lim,
                        a,
                        b,
                        c,
                        inst.mirrored,
                        initial_overlap,
                    ) {
                        if dist == 0.0 {
                            let d0 = sub(origin, point);
                            let d2 = dot(d0, d0);
                            if best.is_none_or(|(bd, _, _)| bd > 0.0) || d2 < best_overlap_d2 {
                                best_overlap_d2 = d2;
                                best = Some((0.0, point, normal));
                            }
                            return Some(0.0);
                        }
                        if best.is_none_or(|(bd, _, _)| dist < bd) {
                            best = Some((dist, point, normal));
                        }
                        return Some(dist);
                    }
                    Some(lim)
                });
                best
            }
            Shape::Box => {
                let local = inst.inverse.point(origin);
                let clamped = local.map(|c| c.clamp(-0.5, 0.5));
                let p0 = inst.transform.point(clamped);
                let d0 = sub(origin, p0);
                if dot(d0, d0) <= radius * radius {
                    return initial_overlap.then_some((0.0, p0, scale(dir, -1.0)));
                }
                let corners: [Vec3; 8] = std::array::from_fn(|k| {
                    inst.transform.point([
                        if k & 1 == 0 { -0.5 } else { 0.5 },
                        if k & 2 == 0 { -0.5 } else { 0.5 },
                        if k & 4 == 0 { -0.5 } else { 0.5 },
                    ])
                });
                let mut best: Option<(f32, Vec3, Vec3)> = None;
                for [i0, i1, i2] in BOX_TRIANGLES {
                    let lim = best.map_or(limit, |(bt, _, _)| bt);
                    if let Some(hit) = sphere_triangle(
                        origin,
                        radius,
                        dir,
                        lim,
                        corners[i0],
                        corners[i1],
                        corners[i2],
                        inst.mirrored,
                        initial_overlap,
                    ) && best.is_none_or(|(bt, _, _)| hit.0 < bt)
                    {
                        best = Some(hit);
                    }
                }
                best
            }
            Shape::Sphere { center, radius: r } => {
                let oc = sub(origin, center);
                let sum_r = r + radius;
                if dot(oc, oc) <= sum_r * sum_r {
                    return initial_overlap.then(|| {
                        let d = normalized(oc);
                        let p = if d == [0.0; 3] {
                            add(center, scale(dir, -r))
                        } else {
                            add(center, scale(d, r))
                        };
                        (0.0, p, scale(dir, -1.0))
                    });
                }
                let t = ray_sphere(origin, dir, center, sum_r).filter(|&t| t <= limit)?;
                let p_s = add(origin, scale(dir, t));
                let n = normalized(sub(p_s, center));
                Some((t, add(center, scale(n, r)), n))
            }
            Shape::Capsule { a, b, radius: r } => {
                let axis0 = closest_on_segment(origin, a, b);
                let start = sub(origin, axis0);
                let sum_r = r + radius;
                if dot(start, start) <= sum_r * sum_r {
                    return initial_overlap.then(|| {
                        let d = normalized(start);
                        let p = if d == [0.0; 3] {
                            add(axis0, scale(dir, -r))
                        } else {
                            add(axis0, scale(d, r))
                        };
                        (0.0, p, scale(dir, -1.0))
                    });
                }
                let t = ray_capsule(origin, dir, a, b, sum_r).filter(|&t| t <= limit)?;
                let p_s = add(origin, scale(dir, t));
                let axis = closest_on_segment(p_s, a, b);
                let n = normalized(sub(p_s, axis));
                Some((t, add(axis, scale(n, r)), n))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn hit_sphere(
        &self,
        index: usize,
        inst: &Instance,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        inv_dir: Vec3,
        limit: f32,
        mask: Filter,
        initial_overlap: bool,
    ) -> Option<Hit> {
        if !self.0.active(inst, mask)
            || inst
                .bounds
                .padded([radius; 3])
                .ray(origin, inv_dir, limit)
                .is_none()
        {
            return None;
        }
        let (distance, point, normal) =
            self.sphere_instance(inst, origin, radius, dir, limit, initial_overlap)?;
        Some(Hit {
            distance,
            point,
            normal,
            layer: inst.layer,
            group: inst.group,
            owner: inst.owner,
            instance: index,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_sphere(
        &self,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        mut max: f32,
        mask: Filter,
        initial_overlap: bool,
        mut visit: impl FnMut(Hit) -> f32,
    ) {
        if max < 0.0 || dir == [0.0; 3] {
            return;
        }
        let inv_dir = dir.map(|d| 1.0 / d);
        self.0
            .tlas
            .ray_padded(origin, dir, [radius; 3], max, |index, limit| {
                let index = index as usize;
                if let Some(hit) = self.hit_sphere(
                    index,
                    &self.0.instances[index],
                    origin,
                    radius,
                    dir,
                    inv_dir,
                    limit,
                    mask,
                    initial_overlap,
                ) {
                    max = max.min(visit(hit));
                    return Some(max);
                }
                Some(limit)
            });
        for (k, inst) in self.0.dynamic.iter().enumerate() {
            if let Some(hit) = self.hit_sphere(
                self.0.instances.len() + k,
                inst,
                origin,
                radius,
                dir,
                inv_dir,
                max,
                mask,
                initial_overlap,
            ) {
                max = max.min(visit(hit));
            }
        }
    }

    fn sphere_cast(
        &self,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        mask: Filter,
    ) -> Option<Hit> {
        if radius <= 0.0 {
            return self.raycast(origin, dir, max, mask);
        }
        let mut best = None;
        self.walk_sphere(origin, radius, normalized(dir), max, mask, false, |hit| {
            if best.is_none_or(|b: Hit| hit.distance < b.distance) {
                best = Some(hit);
            }
            best.map_or(max, |b: Hit| b.distance)
        });
        best
    }

    fn sphere_cast_all(
        &self,
        origin: Vec3,
        radius: f32,
        dir: Vec3,
        max: f32,
        mask: Filter,
    ) -> Vec<Hit> {
        if radius <= 0.0 {
            return self.raycast_all(origin, dir, max, mask);
        }
        let mut hits = Vec::new();
        self.walk_sphere(origin, radius, normalized(dir), max, mask, true, |hit| {
            hits.push(hit);
            max
        });
        hits.sort_by(|a, b| {
            a.distance
                .total_cmp(&b.distance)
                .then(a.instance.cmp(&b.instance))
        });
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn unit(&mut self) -> f32 {
            ((self.next() >> 11) as f32 / (1u64 << 53) as f32) * 2.0 - 1.0
        }

        fn range(&mut self, lo: f32, hi: f32) -> f32 {
            lo + (self.unit() + 1.0) * 0.5 * (hi - lo)
        }

        fn triple(&mut self, lo: f32, hi: f32) -> Vec3 {
            [self.range(lo, hi), self.range(lo, hi), self.range(lo, hi)]
        }

        fn quaternion(&mut self) -> [f32; 4] {
            let axis = normalized(self.triple(-1.0, 1.0));
            let angle = self.range(-std::f32::consts::PI, std::f32::consts::PI);
            let s = (angle * 0.5).sin();
            [axis[0] * s, axis[1] * s, axis[2] * s, (angle * 0.5).cos()]
        }
    }

    fn box_at(center: Vec3, size: Vec3) -> Affine {
        Affine::translation(center).then(&Affine::from_rows(&[
            size[0], 0.0, 0.0, 0.0, 0.0, size[1], 0.0, 0.0, 0.0, 0.0, size[2], 0.0,
        ]))
    }

    fn placed(
        shape: Shape,
        transform: Affine,
        layer: u8,
        trigger: bool,
        group: u32,
    ) -> ColliderPlacement {
        ColliderPlacement {
            geometry: (shape, transform, layer, trigger, group, group + 100),
            ..ColliderPlacement::from((Shape::Box, Affine::IDENTITY, 0, false, 0, 0))
        }
    }

    /// Mixed static/dynamic world with rotations, non-uniform scales, triggers, layers and both
    /// static and body-borne animated panels.
    fn fixture(seed: u64) -> PhysicsWorld {
        let mut rng = Rng(seed);
        let layers = Layers {
            names: vec!["Default".into(), "Door".into(), "Glass".into()],
            collision_matrix: vec![u32::MAX; 3],
        };
        let quad = TriangleMesh::new(
            vec![
                [-2.0, -2.0, 0.0],
                [-2.0, 2.0, 0.0],
                [2.0, 2.0, 0.0],
                [2.0, -2.0, 0.0],
            ],
            vec![[0, 1, 2], [0, 2, 3]],
        );
        let slanted = TriangleMesh::new(
            vec![[-1.5, -0.7, 0.0], [1.7, -0.2, 0.1], [0.2, 1.3, -0.1]],
            vec![[0, 1, 2]],
        );
        let mut static_placements = Vec::new();
        for k in 0..18 {
            let center = [
                rng.range(-8.0, 8.0),
                rng.range(0.5, 4.0),
                rng.range(-8.0, 8.0),
            ];
            let pose = Affine::from_pose(center, rng.quaternion());
            let raw_size = rng.triple(0.4, 2.0);
            let size = std::array::from_fn(|i| raw_size[i] * [1.0, 0.7, 1.4][i]);
            let layer = (k % 3) as u8;
            let shape = match k % 4 {
                0 => Shape::Box,
                1 => Shape::Sphere {
                    center: [0.0; 3],
                    radius: rng.range(0.3, 1.0),
                },
                2 => Shape::Capsule {
                    a: [-0.4, -0.8, 0.0],
                    b: [0.6, 0.9, 0.2],
                    radius: rng.range(0.15, 0.6),
                },
                _ => Shape::Mesh(k % 2),
            };
            static_placements.push(placed(
                shape,
                pose.then(&box_at([0.0; 3], size)),
                layer,
                k % 5 == 0,
                k / 5 + 1,
            ));
        }
        // A rotating static leaf: its sampled swept bounds cover the whole opening arc.
        let mut rotating = placed(
            Shape::Box,
            box_at([3.0, 2.0, 3.0], [3.0, 0.4, 0.5]),
            1,
            false,
            50,
        );
        rotating.panel_motions.push(PanelMotion {
            delta: [0.0, 0.0, 0.0],
            base: [0.0; 3],
            rotation: [
                0.0,
                (std::f32::consts::PI * 0.5 * 0.5).sin(),
                0.0,
                (std::f32::consts::PI * 0.5 * 0.5).cos(),
            ],
            pivot: [3.0, 2.0, 3.0],
        });
        static_placements.push(rotating);
        let mut w = PhysicsWorld::from_placements(layers, vec![quad, slanted], static_placements);
        w.register_group_panels(50);

        let first = vec![
            placed(Shape::Box, box_at([0.0; 3], [1.2, 1.0, 0.4]), 1, false, 60),
            placed(
                Shape::Sphere {
                    center: [1.1, 0.0, 0.0],
                    radius: 0.4,
                },
                Affine::IDENTITY,
                0,
                false,
                60,
            ),
            placed(
                Shape::Capsule {
                    a: [-1.2, -0.5, 0.2],
                    b: [-1.2, 0.7, 0.2],
                    radius: 0.3,
                },
                Affine::IDENTITY,
                2,
                true,
                60,
            ),
        ];
        w.add_body(1, first.into_iter().map(|p| p.geometry).collect());
        assert!(w.set_body_transform(
            1,
            [rng.range(-2.0, 2.0), 2.0, rng.range(-2.0, 2.0)],
            rng.quaternion(),
            Some([1.3, 0.8, 1.1])
        ));

        let mut leaf = placed(
            Shape::Box,
            box_at([1.0, 0.0, 0.0], [2.0, 0.3, 0.4]),
            1,
            false,
            70,
        );
        leaf.panel_motions
            .push(PanelMotion::sliding([0.0, 0.0, 3.0], [0.0; 3]));
        w.add_body_with_metadata(2, std::iter::once(leaf));
        assert!(w.set_body_pose(2, [-3.0, 1.5, 0.0], rng.quaternion()));
        w.register_body_panels(2);

        w.set_group_trigger(60, true);
        w.set_group_enabled(1, false);
        w
    }

    fn compare(
        w: &PhysicsWorld,
        tag: &str,
        origin: Vec3,
        dir: Vec3,
        max: f32,
        radius: f32,
        mask: Filter,
    ) {
        let old = Reference(w);
        let ndir = normalized(dir);
        let ray = w.raycast(origin, dir, max, mask);
        let old_ray = old.raycast(origin, dir, max, mask);
        assert_eq!(
            ray, old_ray,
            "{tag}: raycast {origin:?} {dir:?} {max} {mask:?}"
        );
        let all = w.raycast_all(origin, dir, max, mask);
        let old_all = old.raycast_all(origin, dir, max, mask);
        assert_eq!(
            all, old_all,
            "{tag}: raycast_all {origin:?} {dir:?} {max} {mask:?}"
        );
        let line_to = add(origin, scale(ndir, max));
        assert_eq!(
            w.linecast(origin, line_to, mask),
            old.linecast(origin, line_to, mask),
            "{tag}: linecast {origin:?} {dir:?} {max} {mask:?}"
        );
        assert_eq!(
            w.check_sphere(origin, radius, mask),
            old.check_sphere(origin, radius, mask),
            "{tag}: check_sphere {origin:?} r={radius} {mask:?}"
        );
        assert_eq!(
            w.overlap_sphere(origin, radius, mask),
            old.overlap_sphere(origin, radius, mask),
            "{tag}: overlap_sphere {origin:?} r={radius} {mask:?}"
        );
        let cast = w.sphere_cast(origin, radius, dir, max, mask);
        let old_cast = old.sphere_cast(origin, radius, dir, max, mask);
        assert_eq!(
            cast, old_cast,
            "{tag}: sphere_cast {origin:?} {dir:?} {max} r={radius} {mask:?}"
        );
        let casts = w.sphere_cast_all(origin, radius, dir, max, mask);
        let old_casts = old.sphere_cast_all(origin, radius, dir, max, mask);
        assert_eq!(
            casts, old_casts,
            "{tag}: sphere_cast_all {origin:?} {dir:?} {max} r={radius} {mask:?}"
        );
    }

    /// The sampled sweep of a rotating box must enclose its intermediate poses. A long, thin
    /// panel reaches its widest AABB between the 45-degree samples, not at them.
    #[test]
    fn rotating_panel_swept_bounds_stay_conservative() {
        let mut p = placed(Shape::Box, box_at([0.0; 3], [3.0, 0.1, 0.1]), 0, false, 90);
        let rotation = std::f32::consts::FRAC_PI_2;
        p.panel_motions.push(PanelMotion {
            delta: [0.0; 3],
            base: [0.0; 3],
            rotation: [0.0, 0.0, (rotation * 0.5).sin(), (rotation * 0.5).cos()],
            pivot: [0.0; 3],
        });
        let layers = Layers {
            names: vec!["Default".into()],
            collision_matrix: vec![u32::MAX],
        };
        let w = PhysicsWorld::from_placements(layers, Vec::new(), std::iter::once(p));
        let swept = w.instances[0].bounds;
        let closed = Aabb {
            min: [-1.5, -0.05, -0.05],
            max: [1.5, 0.05, 0.05],
        };
        for step in 0..=200 {
            let progress = step as f32 / 200.0;
            let actual = closed.transformed(&panel_pose(
                &w.instances[0].panel_motions,
                [0.0; 3],
                progress,
            ));
            assert!(
                swept
                    .min
                    .iter()
                    .zip(actual.min)
                    .all(|(s, a)| *s <= a + 1e-5)
                    && swept
                        .max
                        .iter()
                        .zip(actual.max)
                        .all(|(s, a)| *s >= a - 1e-5),
                "sweep {swept:?} misses progress {progress} at {actual:?}"
            );
        }
    }

    #[test]
    fn randomized_rotating_panel_sweeps_are_conservative() {
        for seed in 0..24u64 {
            let mut rng = Rng(seed * 2654435761 + 17);
            let mut p = placed(
                Shape::Box,
                Affine::from_pose(rng.triple(-4.0, 4.0), rng.quaternion())
                    .then(&box_at([0.0; 3], rng.triple(0.4, 3.0))),
                0,
                false,
                90 + seed as u32,
            );
            let closed = Aabb {
                min: [-0.5; 3],
                max: [0.5; 3],
            }
            .transformed(&p.geometry.1);
            p.panel_center = rng.triple(-0.5, 0.5);
            for _ in 0..(seed % 3 + 1) {
                p.panel_motions.push(PanelMotion {
                    delta: rng.triple(-3.0, 3.0),
                    base: rng.triple(-1.0, 1.0),
                    rotation: rng.quaternion(),
                    pivot: rng.triple(-3.0, 3.0),
                });
            }
            let motion_count = p.panel_motions.len();
            let layers = Layers {
                names: vec!["Default".into()],
                collision_matrix: vec![u32::MAX],
            };
            let w = PhysicsWorld::from_placements(layers, Vec::new(), std::iter::once(p));
            let swept = w.instances[0].bounds;
            let center_world = w.instances[0]
                .panel_closed
                .vector(w.instances[0].panel_center);
            for step in 0..=64 {
                let progress = step as f32 / 64.0;
                let actual = closed.transformed(&panel_pose(
                    &w.instances[0].panel_motions,
                    center_world,
                    progress,
                ));
                assert!(
                    swept
                        .min
                        .iter()
                        .zip(actual.min)
                        .all(|(s, a)| *s <= a + 1e-4)
                        && swept
                            .max
                            .iter()
                            .zip(actual.max)
                            .all(|(s, a)| *s >= a - 1e-4),
                    "seed={seed} motions={motion_count} sweep {swept:?} misses progress {progress} at {actual:?}"
                );
            }
        }
    }

    #[test]
    fn rotating_panel_query_finds_the_between_samples_pose() {
        let mut p = placed(Shape::Box, box_at([0.0; 3], [3.0, 0.1, 0.1]), 0, false, 90);
        p.panel_motions.push(PanelMotion {
            delta: [0.0; 3],
            base: [0.0; 3],
            rotation: [
                0.0,
                0.0,
                (std::f32::consts::FRAC_PI_4).sin(),
                (std::f32::consts::FRAC_PI_4).cos(),
            ],
            pivot: [0.0; 3],
        });
        let layers = Layers {
            names: vec!["Default".into()],
            collision_matrix: vec![u32::MAX],
        };
        let mut w = PhysicsWorld::from_placements(layers, Vec::new(), std::iter::once(p));
        w.register_group_panels(90);
        w.set_group_progress(90, 0.005);
        let all = Filter::from(1);
        let origin = [-3.0, 0.0, 0.0];
        let dir = [1.0, 0.0, 0.0];
        let hit = w
            .raycast(origin, dir, 6.0, all)
            .expect("the ray must find the leaf between sampled sweep bounds");
        assert_eq!(hit.owner, 190);
        assert!((hit.distance - 1.4996).abs() < 1e-3, "{hit:?}");
        compare(&w, "rotating leaf", origin, dir, 6.0, 0.049, all);
    }

    #[test]
    fn thin_triangle_grazing_queries_match_reference() {
        let layers = Layers {
            names: vec!["Default".into()],
            collision_matrix: vec![u32::MAX],
        };
        let mesh = TriangleMesh::new(
            vec![[-1.5, -0.8, 0.0], [1.7, -0.2, 0.1], [0.2, 1.3, -0.1]],
            vec![[0, 1, 2]],
        );
        let pose = Affine::from_pose(
            [0.0, 0.0, 2.0],
            [
                0.0,
                0.0,
                std::f32::consts::FRAC_PI_6.sin(),
                std::f32::consts::FRAC_PI_6.cos(),
            ],
        );
        let w = PhysicsWorld::new(
            layers,
            vec![mesh],
            vec![(
                Shape::Mesh(0),
                pose.then(&box_at([0.0; 3], [1.4, 0.8, 1.0])),
                0,
                false,
                11,
                11,
            )],
        );
        let all = Filter::from(1);
        let solid = Filter::solid(1);
        for i in 0..24 {
            for j in 0..12 {
                let origin = [
                    -1.7 + i as f32 * 0.15,
                    -1.0 + j as f32 * 0.2,
                    0.9 + (i % 3) as f32 * 0.08,
                ];
                let dir = normalized([
                    0.1 * (j as f32 - 6.0),
                    0.05 * (i as f32 - 12.0),
                    if i % 5 == 0 { -1.0 } else { 1.0 },
                ]);
                for radius in [0.0, 0.049, 0.3] {
                    let tag = format!("grazing i={i} j={j} r={radius}");
                    compare(&w, &tag, origin, dir, 3.0, radius, all);
                    compare(&w, &tag, origin, dir, 3.0, radius, solid);
                }
            }
        }
    }

    #[test]
    fn fixed_seeds_match_pre_optimization_queries() {
        for seed in [1u64, 7, 12345, 0x5eed_1234] {
            let mut rng = Rng(seed ^ 0xa5a5_a5a5);
            let mut w = fixture(seed);
            let all = w.layers().mask(&["Default", "Door", "Glass"]);
            for progress in [0.0, 0.375, 1.0] {
                w.set_group_progress(50, progress);
                w.set_group_progress(2, progress);
                for step in 0..24 {
                    let origin = rng.triple(-12.0, 12.0);
                    let dir = if step % 7 == 0 {
                        // Zero and axis-aligned negative components exercise slab-edge NaNs.
                        [
                            [0.0; 3],
                            [0.0, 0.0, -1.0],
                            [-1.0, 0.0, 0.0],
                            [0.0, -1.0, 0.0],
                        ][step % 4]
                    } else {
                        normalized(rng.triple(-1.0, 1.0))
                    };
                    let max = [1.0, 5.0, 20.0][step % 3];
                    let radius = [0.0, 0.049, 0.3, 1.75][step % 4];
                    let mask = match step % 4 {
                        0 => Filter::from(all),
                        1 => Filter::solid(all),
                        2 => Filter::from(w.layers().mask(&["Door"])),
                        _ => Filter::solid(w.layers().mask(&["Default", "Glass"])),
                    };
                    let tag = format!("seed={seed:x} progress={progress} step={step}");
                    compare(&w, &tag, origin, dir, max, radius, mask);
                }
            }
        }
    }

    #[test]
    fn dynamic_updates_and_removal_match_pre_optimization_queries() {
        let mut w = fixture(42);
        let all = Filter::from(w.layers().mask(&["Default", "Door", "Glass"]));
        let solid = Filter::solid(w.layers().mask(&["Default", "Door", "Glass"]));
        let origin = [-4.0, 1.5, 1.0];
        let dir = [0.0, 0.0, 1.0];
        for (i, pose) in [[-4.0, 1.5, -2.0], [-4.0, 1.5, 1.0], [-4.0, 1.5, 4.0]]
            .into_iter()
            .enumerate()
        {
            assert!(w.set_body_pose(2, pose, [0.0, 0.0, 0.0, 1.0]));
            for progress in [0.0, 0.5, 1.0] {
                w.set_group_progress(2, progress);
                for mask in [all, solid] {
                    let tag = format!("pose={i} progress={progress} mask={mask:?}");
                    compare(&w, &tag, origin, dir, 20.0, 0.049, mask);
                    compare(&w, &tag, pose, [1.0, -2.0, 3.0], 12.0, 0.6, mask);
                }
            }
        }
        assert!(w.remove_body(1));
        compare(&w, "after body removal", origin, dir, 20.0, 0.3, all);
        w.add_body(
            1,
            vec![(Shape::Box, box_at([0.0; 3], [1.0; 3]), 0, false, 80, 80)],
        );
        assert!(w.set_body_pose(1, [-4.0, 1.5, 3.0], [0.0, 0.0, 0.0, 1.0]));
        compare(&w, "after body re-add", origin, dir, 20.0, 0.3, all);
        assert!(w.set_body_transform(
            1,
            [-4.0, 1.5, 3.0],
            [0.0, 0.0, 0.0, 1.0],
            Some([2.5, 0.4, 1.7])
        ));
        compare(&w, "after resize", origin, dir, 20.0, 0.3, all);
        w.set_group_trigger(60, false);
        w.set_group_enabled(1, true);
        compare(&w, "after group flags", origin, dir, 20.0, 0.3, all);
        compare(&w, "after group flags solid", origin, dir, 20.0, 0.3, solid);
    }

    #[test]
    fn callback_early_exit_and_equal_distance_order_match() {
        let mut w = fixture(99);
        w.set_group_progress(50, 1.0);
        let all = w.layers().mask(&["Default", "Door", "Glass"]);
        let origin = [0.0, 2.0, -10.0];
        let dir = [0.0, 0.0, 1.0];
        compare(
            &w,
            "equal-distance corridor",
            origin,
            dir,
            30.0,
            2.0,
            Filter::from(all),
        );

        // Stop at the first contact: the visited instances and their order must not change when
        // `body_bounds` skips bodies that cannot contribute.
        let old = Reference(&w);
        let mut seen_new = Vec::new();
        w.sphere_contacts(origin, 6.0, Filter::from(all), |index, tri, _, _| {
            seen_new.push((index, tri));
            seen_new.len() < 2
        });
        let mut seen_old = Vec::new();
        old.sphere_contacts(origin, 6.0, Filter::from(all), |index, tri, _, _| {
            seen_old.push((index, tri));
            seen_old.len() < 2
        });
        assert_eq!(seen_new, seen_old);
    }

    #[test]
    fn rotating_panel_with_offset_center_has_conservative_swept_bounds() {
        let mut placement = placed(Shape::Box, box_at([0.0; 3], [1.0; 3]), 0, false, 91);
        placement.panel_center = [1000.0, 0.0, 0.0];
        let half_angle = std::f32::consts::FRAC_PI_4;
        placement.panel_motions.push(PanelMotion {
            delta: [0.0; 3],
            base: [0.0; 3],
            rotation: [0.0, 0.0, half_angle.sin(), half_angle.cos()],
            pivot: [0.0; 3],
        });
        let layers = Layers {
            names: vec!["Default".into()],
            collision_matrix: vec![u32::MAX],
        };
        let world = PhysicsWorld::from_placements(layers, Vec::new(), std::iter::once(placement));
        let swept = world.instances[0].bounds;
        let closed = Aabb {
            min: [-0.5; 3],
            max: [0.5; 3],
        };
        for step in 0..=1000 {
            let progress = step as f32 / 1000.0;
            let actual = closed.transformed(&panel_pose(
                &world.instances[0].panel_motions,
                [1000.0, 0.0, 0.0],
                progress,
            ));
            assert!(
                swept
                    .min
                    .iter()
                    .zip(actual.min)
                    .all(|(s, a)| *s <= a + 1e-5)
                    && swept
                        .max
                        .iter()
                        .zip(actual.max)
                        .all(|(s, a)| *s >= a - 1e-5),
                "sweep {swept:?} misses progress {progress} at {actual:?}"
            );
        }
    }
}
