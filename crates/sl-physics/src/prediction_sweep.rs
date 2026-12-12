//! Candidate selection for the SCP-018 prediction sphere cast.
use super::*;

// PhysX 4.1 GuInternal.h. Used only between triangles of a single collider.
const SAME_DISTANCE: f32 = 1e-3;

type Impact = (f32, Vec3, Vec3);

pub(super) fn sweep_mesh(
    mesh: &TriangleMesh,
    inst: &Instance,
    origin: Vec3,
    radius: f32,
    dir: Vec3,
    limit: f32,
) -> Option<Impact> {
    sweep_mesh_selected(mesh, inst, origin, radius, dir, limit).map(|(hit, _)| hit)
}

pub(super) fn sweep_mesh_hybrid(
    mesh: &TriangleMesh,
    inst: &Instance,
    origin: Vec3,
    radius: f32,
    dir: Vec3,
    limit: f32,
) -> Option<Impact> {
    let (hit, vertices) = sweep_mesh_selected(mesh, inst, origin, radius, dir, limit)?;
    // On edge/vertex hits the prediction sweep's capsule distance can differ
    // from the PhysX result by several ULPs (cast #31: +15 ULP), while the
    // reference narrow phase reproduces the native distance bitwise. Face
    // hits keep the prediction distance, which already matches natively;
    // the reference face distance does not.
    if let Some((impact, face)) =
        physx_sphere_reference::sweep_triangle(inst, origin, dir, radius, vertices)
        && !face
    {
        let tolerance = SAME_DISTANCE * hit.0.max(1.0);
        if (impact.0 - hit.0).abs() <= tolerance {
            return Some(impact);
        }
    }
    Some(physx_sphere_reference::reconstruct_contact(
        inst, origin, radius, dir, hit.0, vertices,
    ))
}

fn sweep_mesh_selected(
    mesh: &TriangleMesh,
    inst: &Instance,
    origin: Vec3,
    radius: f32,
    dir: Vec3,
    limit: f32,
) -> Option<(Impact, [Vec3; 3])> {
    let local_origin = inst.inverse.point(origin);
    let local_dir = inst.inverse.vector(dir);
    let inv_dir = local_dir.map(|d| 1.0 / d);
    let pad = inst
        .inverse
        .0
        .map(|[x, y, z, _]| radius * length([x, y, z]));
    let mut nearest = limit + SAME_DISTANCE;
    let mut alignment = 2.0;
    let mut best = None;
    mesh.bvh
        .ray_padded(local_origin, local_dir, pad, limit, |t, bound| {
            let vertices = mesh.corners(t);
            if triangle_bounds(&vertices)
                .ray_padded(pad, local_origin, inv_dir, bound)
                .is_none()
            {
                return Some(bound);
            }
            let [a, b, c] = vertices.map(|v| inst.transform.point(v));
            let Some(hit) =
                sphere_triangle(origin, radius, dir, bound, a, b, c, inst.mirrored, false)
            else {
                return Some(bound);
            };
            let unit_scale = inst.transform.0.map(|[x, y, z, _]| length([x, y, z])) == [1.0; 3];
            let (score_vertices, score_dir) = if unit_scale {
                (vertices, local_dir)
            } else {
                (
                    vertices.map(|[x, y, z]| {
                        inst.transform
                            .0
                            .map(|[a, b, c, p]| ((p + a * x) + b * y) + c * z)
                    }),
                    dir,
                )
            };
            let [a, b, c] = score_vertices;
            let edge = if unit_scale { sub(c, a) } else { sub(c, b) };
            let score = -dot(normalized(cross(sub(b, a), edge)), score_dir).abs();
            if keep_triangle(hit.0, score, nearest, alignment, limit) {
                nearest = nearest.min(hit.0);
                alignment = score;
                best = Some((hit, vertices));
            }
            // Keep near candidates reachable despite the closest hit found so far.
            Some(limit.min(nearest + SAME_DISTANCE * nearest.max(1.0)))
        });
    best
}

pub(super) fn keep_triangle(
    distance: f32,
    score: f32,
    nearest: f32,
    alignment: f32,
    limit: f32,
) -> bool {
    let epsilon = SAME_DISTANCE * 1.0_f32.max(distance.max(nearest));
    distance <= limit
        && (distance < nearest - epsilon
            || (distance < nearest + epsilon && score < alignment)
            || (score == alignment && distance < nearest)
            || distance == 0.0)
}
