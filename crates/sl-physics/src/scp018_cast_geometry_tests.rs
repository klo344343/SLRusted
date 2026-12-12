//! Reduced geometry fixtures for two saved SCP-018 TrySphereCast calls (Unity 14.2.9).
use super::*;

const RADIUS: f32 = 0.0467;
const TUNNELS: Affine = Affine([
    [-0.72744906, 0.0, -8.6718677e-7, 22.638216],
    [0.0, 0.72744906, 0.0, 100.0],
    [8.6718677e-7, 0.0, -0.72744906, 75.06797],
]);

fn cast(
    vertices: Vec<Vec3>,
    triangles: Vec<[u32; 3]>,
    origin: Vec3,
    direction: Vec3,
    limit: f32,
    transform: Affine,
) -> Hit {
    let world = PhysicsWorld::new(
        Layers {
            names: vec!["Default".into()],
            collision_matrix: vec![1],
        },
        vec![TriangleMesh::new(vertices, triangles)],
        vec![(Shape::Mesh(0), transform, 0, false, 0, 0)],
    );
    world
        .sphere_cast_scp018(origin, RADIUS, direction, limit, Filter::solid(1))
        .expect("the sphere reaches the tunnel surface")
}

#[test]
fn scp018_cast_direction_matches_native_query_bits() {
    // Unity 14.2.9 exact-260866326-v2, first TrySphereCast call.
    let direction = [0xb620_df71, 0x3dc6_5877, 0xbf7e_cbec].map(f32::from_bits);
    assert_eq!(
        PhysicsWorld::scp018_query_direction(direction).map(f32::to_bits),
        [0xb620_df72, 0x3dc6_5878, 0xbf7e_cbed],
    );
}

#[test]
fn scp018_cast_fourth_bounce_hits_exported_floor_triangle() {
    let hit = cast(
        vec![
            [-3.8932126, -1.04518285e-5, 2.7166624],
            [-41.18835, -1.04518285e-5, -2.517743],
            [-41.18835, -1.04518285e-5, 2.7166624],
        ],
        vec![[0, 1, 2]],
        [31.320313, 100.592186, 73.26172],
        [-2.2093434e-6, -0.7612963, 0.6484042],
        1.648927 + 0.04,
        TUNNELS,
    );
    assert!((hit.distance - 0.7165333).abs() < 2e-6);
    // This is a face hit. The native contact normal has a small lateral component even
    // though the face itself is horizontal. On the identical captured input the
    // gameplay (hybrid) sweep reproduces the native adjusted point and normal
    // bitwise, unlike the plain prediction sweep ([41fa8fff, ..], [-0.0, 1, 0]);
    // the distance stays one ULP below the native result.
    assert_eq!(
        hit.point.map(f32::to_bits),
        [0x41fa_9001, 0x42c7_ffff, 0x4293_73e0]
    );
    assert_eq!(
        hit.normal.map(f32::to_bits),
        [0xb8ab_4ed6, 0x3f80_0000, 0x0000_0000]
    );
}

#[test]
fn scp018_cast31_edge_distance_matches_native_bits() {
    // Exact cast #31 (seed 260866326): the same edge geometry as the tenth
    // bounce. The prediction sweep's capsule distance is 15 ULP above the
    // native result; the gameplay hybrid sweep must match it bitwise, with
    // the native adjusted point and normal.
    let vertices = vec![
        [-3.8932126, 3.271493, -2.517743],
        [-41.18835, 3.271493, -2.1905928],
        [-41.18835, 3.271493, -2.517743],
    ];
    let hit = cast(
        vertices,
        vec![[0, 1, 2]],
        [31.320313, 101.36562, 77.73855],
        [-7.739666e-5, 0.7344341, -0.67868006],
        1.6654519 + 0.04,
        TUNNELS,
    );
    assert_eq!(hit.distance.to_bits(), 0x3fa8_a69d);
    assert_eq!(
        hit.point.map(f32::to_bits),
        [0x41fa_8fdd, 0x42cc_c27b, 0x4299_b244]
    );
    assert_eq!(
        hit.normal.map(f32::to_bits),
        [0xba40_ba69, 0xbf7f_216f, 0xbda8_a31c]
    );
}

#[test]
fn scp018_cast_tenth_bounce_edge_normal_exists_on_native_triangle() {
    let vertices = vec![
        [-3.8932126, 3.271493, -2.517743],
        [-41.18835, 3.271493, -2.1905928],
        [-41.18835, 3.271493, -2.517743],
        [-3.8932126, 3.271493, -2.1905928],
    ];
    let sweep = |triangles, scale_factor: f32| {
        let (vertices, transform) = if scale_factor == 0.0 {
            (vertices.clone(), TUNNELS)
        } else {
            let factor = 0.72744906 / scale_factor;
            let pose =
                Affine::from_pose([22.638216, 100.0, 75.06797], [0.0, 1.0, 0.0, -5.9604645e-7]);
            (
                vertices.iter().map(|&v| scale(v, factor)).collect(),
                pose.then(&Affine::scaling([scale_factor; 3])),
            )
        };
        cast(
            vertices,
            triangles,
            [31.320313, 101.36562, 77.73855],
            [-7.739666e-5, 0.7344341, -0.67868006],
            1.6654519 + 0.04,
            transform,
        )
    };
    let triangle_22 = [0, 1, 2];
    let triangle_23 = [0, 3, 1];
    let edge = sweep(vec![triangle_22], 0.0);
    assert!((edge.distance - 1.3175846).abs() < 5e-6);
    assert!(length(sub(edge.normal, [-0.0007351996, -0.9966039, -0.08234236])) < 3e-4);
    let face = sweep(vec![triangle_23], 0.0);
    assert_eq!(face.normal, [0.0, -1.0, 0.0]);
    assert!((edge.distance - face.distance - 0.000214338).abs() < 5e-6);
    for mut triangles in [[triangle_22, triangle_23], [triangle_23, triangle_22]] {
        for factor in [0.0, 0.5, 2.0] {
            let hit = sweep(triangles.to_vec(), factor);
            assert!(
                (hit.distance - 1.3175846).abs() < 5e-6,
                "scale {factor}: {hit:?}"
            );
            assert!(length(sub(hit.normal, edge.normal)) < 3e-4);
        }
        let baked = sweep(triangles.to_vec(), 1.0);
        assert!((baked.distance - 1.317_369_5).abs() < 5e-6);
        assert_eq!(baked.normal, face.normal);
        for triangle in &mut triangles {
            triangle.rotate_left(1);
        }
        let cycled = sweep(triangles.to_vec(), 0.0);
        assert!((cycled.distance - 1.317_370_3).abs() < 5e-6);
        assert_eq!(cycled.normal, face.normal);
    }
}

// The native mesh Oracle also cast at the incoming direction from the
// continuous Rust replay. The edge must win on that input too, independent
// of whether the earlier bounces supplied the exact Unity direction.
#[test]
fn scp018_cast_nearby_tenth_bounce_keeps_native_edge() {
    let vertices = vec![
        [-3.8932126, 3.271493, -2.517743],
        [-41.18835, 3.271493, -2.1905928],
        [-41.18835, 3.271493, -2.517743],
        [-3.8932126, 3.271493, -2.1905928],
    ];
    let origin = [31.320313, 101.36562, 77.73855];
    let direction = [-2.660221e-6, 0.7344337, -0.67868054];
    let pair = cast(
        vertices.clone(),
        vec![[0, 1, 2], [0, 3, 1]],
        origin,
        direction,
        1.6654519 + 0.04,
        TUNNELS,
    );
    let edge = cast(
        vertices,
        vec![[0, 1, 2]],
        origin,
        direction,
        1.6654519 + 0.04,
        TUNNELS,
    );
    assert_eq!(pair.distance, edge.distance);
    assert_eq!(pair.normal, edge.normal);
    assert!((pair.distance - 1.3175889).abs() < 5e-6);
    assert!(length(sub(pair.normal, [-0.0007351996, -0.9966039, -0.08234236])) < 3e-4);
}
