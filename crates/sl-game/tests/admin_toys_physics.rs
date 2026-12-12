//! Admin toys' server-side collision bodies: primitives block players while invisible, flags
//! and shape changes rebuild only the toy's body (never the static hierarchy), scale and pose
//! follow the SyncVars, capybara/target colliders come from the extracted prefabs, and the
//! invisible interactable sits on a layer players pass through. Needs the extracted data.

use std::{path::Path, sync::Arc};

use sl_game::admin_toys::{AdminToys, Interact, Pose, ToyKind};
use sl_game::waypoints::Waypoints;
use sl_net::world::{NetObject, World};
use sl_net::{MirrorServer, ServerConfig};
use sl_physics::data::{ColliderFile, WorldBuilder};
use sl_physics::{Filter, Layers, PhysicsWorld};

struct Fixture {
    toys: AdminToys,
    world: World,
    server: MirrorServer,
    waypoints: Waypoints,
    physics: PhysicsWorld,
    colliders: Arc<ColliderFile>,
    static_count: usize,
}

fn fixture() -> Option<Fixture> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let (schema, identities, colliders) = (
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/colliders.json"),
    );
    if !schema.exists() || !identities.exists() || !colliders.exists() {
        eprintln!("skipped: extracted data missing");
        return None;
    }
    let schema = Arc::new(sl_proto::Schema::load(&schema).unwrap());
    let templates = sl_proto::Templates::load(&schema, &identities).unwrap();
    let colliders = Arc::new(ColliderFile::load(&colliders).unwrap());
    assert!(
        !colliders.primitive_meshes.is_empty(),
        "regenerate colliders.json (primitive_meshes)"
    );
    assert!(
        colliders.prefabs.contains_key("toy:CapybaraToy"),
        "regenerate colliders.json (toy colliders)"
    );
    let mut toys = AdminToys::with_schema(schema);
    toys.set_camera_map_count(Some(0));
    toys.load(&templates);
    toys.set_colliders(Some(colliders.clone()));
    // An empty query world with the game's layers: the toys' bodies are the only colliders.
    let physics = PhysicsWorld::new(
        Layers {
            names: colliders.layers.clone(),
            collision_matrix: colliders.collision_matrix.clone(),
        },
        vec![],
        vec![],
    );
    let static_count = physics.instances().len();
    let mut world = World::new();
    let mut server = MirrorServer::new(ServerConfig::default());
    server.on_connected(1, 0.0);
    world.add_player(&mut server, 1, NetObject::new(0, 1, vec![]), 0.0);
    Some(Fixture {
        toys,
        world,
        server,
        waypoints: Waypoints::default(),
        physics,
        colliders,
        static_count,
    })
}

impl Fixture {
    fn spawn(&mut self, kind: ToyKind, args: &[&str], now: f64) -> u32 {
        self.toys
            .spawn(
                kind,
                1,
                args,
                Pose {
                    camera: [0.0, 2.0, 0.0],
                    camera_rotation: [0.0, 0.0, 0.0, 1.0],
                    feet: [0.0, 0.0, 0.0],
                    yaw: 0.0,
                    fpc: true,
                    room: [0, 0, 0],
                },
                Some(&mut self.physics),
                &mut self.world,
                &mut self.waypoints,
                &mut self.server,
                now,
            )
            .unwrap()
    }

    /// What a player's capsule collides with (`FpcStateProcessor`'s mask).
    fn player_mask(&self) -> u32 {
        let player = self.physics.layers().index("Player").unwrap();
        self.physics.layers().colliding_with(player)
    }

    fn hit(&self, toy: u32) -> Option<sl_physics::Hit> {
        // A ray along +x at the spawn camera height toward the toy at the origin.
        self.physics
            .raycast(
                [-5.0, 2.0, 0.0],
                [1.0, 0.0, 0.0],
                10.0,
                Filter::solid(u32::MAX),
            )
            .filter(|h| h.owner == toy)
    }
}

#[test]
fn invisible_primitives_still_block_players() {
    let Some(mut f) = fixture() else { return };
    // Collidable but NOT visible: the renderer is off, the collider stays.
    let toy = f.spawn(
        ToyKind::PrimitiveObject,
        &["PrimitiveObject", "Cube", "#ffffff", "2", "Collidable"],
        0.0,
    );
    let hit = f.hit(toy).expect("the invisible cube blocks");
    assert!(
        (hit.distance - 4.0).abs() < 1e-4,
        "unit cube scaled 2: {hit:?}"
    );
    assert_eq!(hit.layer, 0, "layer Default");
    // The player's collision mask includes Default.
    let player_hit = f
        .physics
        .raycast(
            [-5.0, 2.0, 0.0],
            [1.0, 0.0, 0.0],
            10.0,
            Filter::solid(f.player_mask()),
        )
        .expect("players collide with it");
    assert_eq!(player_hit.owner, toy);

    // Visible but NOT collidable: no body at all.
    let ghost = f.spawn(
        ToyKind::PrimitiveObject,
        &["PrimitiveObject", "Cube", "#ffffff", "2", "Visible"],
        1.0,
    );
    assert!(f.hit(ghost).is_none());
    // Move it aside so the rays tell the two toys apart.
    assert!(f.toys.set_transform(
        ghost,
        Some([0.0, 2.0, 20.0]),
        None,
        None,
        &mut f.world,
        &mut f.waypoints,
        Some(&mut f.physics),
        &mut f.server,
        1.5,
    ));
    let ghost_ray = |p: &PhysicsWorld| {
        p.raycast(
            [-5.0, 2.0, 20.0],
            [1.0, 0.0, 0.0],
            10.0,
            Filter::solid(u32::MAX),
        )
        .filter(|h| h.owner == ghost)
    };
    assert!(ghost_ray(&f.physics).is_none());
    // Turning Collidable on gives it a body; turning it off removes it.
    assert!(
        f.toys
            .set_primitive_flags(ghost, 3, &mut f.world, Some(&mut f.physics))
    );
    assert!(ghost_ray(&f.physics).is_some());
    assert!(
        f.toys
            .set_primitive_flags(ghost, 2, &mut f.world, Some(&mut f.physics))
    );
    assert!(ghost_ray(&f.physics).is_none());
    // The static hierarchy was never rebuilt.
    assert_eq!(f.physics.instances().len(), f.static_count);
}

#[test]
fn primitive_shape_scale_and_pose_follow_the_sync_vars() {
    let Some(mut f) = fixture() else { return };
    let toy = f.spawn(
        ToyKind::PrimitiveObject,
        &[
            "PrimitiveObject",
            "Cube",
            "#ffffff",
            "2",
            "Collidable, Visible",
        ],
        0.0,
    );
    assert!((f.hit(toy).unwrap().distance - 4.0).abs() < 1e-4);
    // Scale 4: the cube's face moves from x=-1 to x=-2.
    assert!(f.toys.set_transform(
        toy,
        None,
        None,
        Some([4.0; 3]),
        &mut f.world,
        &mut f.waypoints,
        Some(&mut f.physics),
        &mut f.server,
        1.0,
    ));
    assert!((f.hit(toy).unwrap().distance - 3.0).abs() < 1e-4);
    // Move it away: the ray misses.
    assert!(f.toys.set_transform(
        toy,
        Some([0.0, 2.0, 10.0]),
        None,
        None,
        &mut f.world,
        &mut f.waypoints,
        Some(&mut f.physics),
        &mut f.server,
        2.0,
    ));
    assert!(f.hit(toy).is_none());
    assert!(f.toys.set_transform(
        toy,
        Some([0.0, 2.0, 0.0]),
        None,
        None,
        &mut f.world,
        &mut f.waypoints,
        Some(&mut f.physics),
        &mut f.server,
        3.0,
    ));
    // Cube -> Sphere: the body is rebuilt from Unity's sphere mesh (radius 0.5 * scale 4 = 2).
    assert!(
        f.toys
            .set_primitive_type(toy, 0, &mut f.world, Some(&mut f.physics))
    );
    let hit = f.hit(toy).expect("the sphere blocks");
    assert!((hit.distance - 3.0).abs() < 0.05, "sphere r=2: {hit:?}");
    // Every primitive type gets a body from the extracted meshes.
    for name in f.colliders.primitive_meshes.keys() {
        let index = ["Sphere", "Capsule", "Cylinder", "Cube", "Plane", "Quad"]
            .iter()
            .position(|n| n == name)
            .unwrap() as i32;
        assert!(
            f.toys
                .set_primitive_type(toy, index, &mut f.world, Some(&mut f.physics)),
            "{name}"
        );
    }
    // Destroy removes the body.
    f.toys.destroy_with_physics(
        toy,
        &mut f.world,
        &mut f.waypoints,
        Some(&mut f.physics),
        &mut f.server,
        4.0,
    );
    assert!(f.hit(toy).is_none());
    assert_eq!(f.physics.instances().len(), f.static_count);
}

#[test]
fn capybara_and_target_colliders_come_from_the_prefabs() {
    let Some(mut f) = fixture() else { return };
    let capybara = f.spawn(ToyKind::Capybara, &["Capybara"], 0.0);
    let overlaps = f
        .physics
        .overlap_sphere([0.0, 0.5, 0.0], 2.0, Filter::solid(u32::MAX));
    assert!(
        overlaps.iter().any(|o| o.owner == capybara),
        "the capybara's prefab colliders are placed"
    );
    assert!(
        f.toys
            .set_capybara_collisions(capybara, false, &mut f.world, Some(&mut f.physics))
    );
    let overlaps = f
        .physics
        .overlap_sphere([0.0, 0.5, 0.0], 2.0, Filter::solid(u32::MAX));
    assert!(!overlaps.iter().any(|o| o.owner == capybara));
    assert!(
        f.toys
            .set_capybara_collisions(capybara, true, &mut f.world, Some(&mut f.physics))
    );
    let overlaps = f
        .physics
        .overlap_sphere([0.0, 0.5, 0.0], 2.0, Filter::solid(u32::MAX));
    assert!(overlaps.iter().any(|o| o.owner == capybara));

    // The shooting targets keep their extracted root colliders as bodies.
    for kind in [
        ToyKind::SportTarget,
        ToyKind::DboyTarget,
        ToyKind::BinaryTarget,
    ] {
        let toy = f.spawn(kind, &[kind.prefab()], 1.0);
        let position = f.world.get(toy).unwrap().position;
        let overlaps = f
            .physics
            .overlap_sphere(position, 5.0, Filter::solid(u32::MAX));
        assert!(
            overlaps.iter().any(|o| o.owner == toy),
            "{} has its prefab colliders",
            kind.prefab()
        );
        // The Remove button destroys the body too.
        assert_eq!(
            f.toys.interact(
                1,
                toy,
                5,
                true,
                &mut f.world,
                &mut f.waypoints,
                Some(&mut f.physics),
                &mut f.server,
                2.0,
            ),
            Interact::Destroyed
        );
        let overlaps = f
            .physics
            .overlap_sphere(position, 5.0, Filter::solid(u32::MAX));
        assert!(!overlaps.iter().any(|o| o.owner == toy));
    }
    assert_eq!(f.physics.instances().len(), f.static_count);
}

#[test]
fn invisible_interactable_is_on_a_layer_players_pass_through() {
    let Some(mut f) = fixture() else { return };
    let toy = f.spawn(
        ToyKind::InvisibleInteractable,
        &["Interactable", "Box", "2"],
        0.0,
    );
    // The interaction raycast (everything but Ignore Raycast) finds it on layer 9.
    let hit = f
        .physics
        .raycast(
            [-5.0, 2.0, 0.0],
            [1.0, 0.0, 0.0],
            10.0,
            Filter::solid(!(1 << 2)),
        )
        .expect("the interactable is raycastable");
    assert_eq!(hit.owner, toy);
    assert_eq!(hit.layer, 9, "InteractableNoPlayerCollision");
    // The player's collision mask excludes that layer: players walk through.
    let player_hit = f.physics.raycast(
        [-5.0, 2.0, 0.0],
        [1.0, 0.0, 0.0],
        10.0,
        Filter::solid(f.player_mask()),
    );
    assert!(player_hit.is_none(), "players pass through in vanilla");
    assert_eq!(f.physics.instances().len(), f.static_count);
}

#[test]
fn toys_spawned_before_physics_get_bodies_when_it_arrives() {
    let Some(mut f) = fixture() else { return };
    // Spawn without a physics world (the collision build is still running).
    let toy = f
        .toys
        .spawn(
            ToyKind::PrimitiveObject,
            1,
            &[
                "PrimitiveObject",
                "Cube",
                "#ffffff",
                "2",
                "Collidable, Visible",
            ],
            Pose {
                camera: [0.0, 2.0, 0.0],
                camera_rotation: [0.0, 0.0, 0.0, 1.0],
                feet: [0.0, 0.0, 0.0],
                yaw: 0.0,
                fpc: true,
                room: [0, 0, 0],
            },
            None,
            &mut f.world,
            &mut f.waypoints,
            &mut f.server,
            0.0,
        )
        .unwrap();
    assert!(f.hit(toy).is_none());
    f.toys.attach_physics(&mut f.physics, &f.world);
    assert!(
        f.hit(toy).is_some(),
        "the body arrives with the physics world"
    );
    // Attaching again is a no-op for toys that already have bodies.
    f.toys.attach_physics(&mut f.physics, &f.world);
    assert!(f.hit(toy).is_some());
}

#[test]
fn parented_bodies_follow_the_parent_chain() {
    let Some(mut f) = fixture() else { return };
    let parent = f.spawn(
        ToyKind::PrimitiveObject,
        &["PrimitiveObject", "Cube", "#ffffff", "1", "Collidable"],
        0.0,
    );
    let child = f.spawn(
        ToyKind::PrimitiveObject,
        &["PrimitiveObject", "Cube", "#ffffff", "1", "Collidable"],
        0.1,
    );
    assert!(f.toys.set_transform(
        child,
        Some([3.0, 0.0, 0.0]),
        None,
        None,
        &mut f.world,
        &mut f.waypoints,
        Some(&mut f.physics),
        &mut f.server,
        1.0,
    ));
    assert!(f.toys.set_parent(
        child,
        parent,
        &mut f.world,
        &mut f.waypoints,
        Some(&mut f.physics),
        &mut f.server,
        2.0,
    ));
    // The child's body sits at parent + local = [3, 2, 0].
    let hit = f
        .physics
        .raycast(
            [-5.0, 2.0, 0.0],
            [1.0, 0.0, 0.0],
            10.0,
            Filter::solid(u32::MAX),
        )
        .unwrap();
    assert_eq!(hit.owner, parent, "the parent is hit first at x=-0.5");
    let hits = f.physics.raycast_all(
        [-5.0, 2.0, 0.0],
        [1.0, 0.0, 0.0],
        10.0,
        Filter::solid(u32::MAX),
    );
    let child_hit = hits
        .iter()
        .find(|h| h.owner == child)
        .expect("the child blocks too");
    assert!((child_hit.distance - 7.5).abs() < 1e-3, "{child_hit:?}");
    // Moving the parent moves the child's body without a new SyncVar for the child.
    assert!(f.toys.set_transform(
        parent,
        Some([0.0, 2.0, 5.0]),
        None,
        None,
        &mut f.world,
        &mut f.waypoints,
        Some(&mut f.physics),
        &mut f.server,
        3.0,
    ));
    let overlaps = f
        .physics
        .overlap_sphere([3.0, 2.0, 5.0], 0.2, Filter::solid(u32::MAX));
    assert!(
        overlaps.iter().any(|o| o.owner == child),
        "the child followed"
    );
    assert_eq!(f.physics.instances().len(), f.static_count);
}

#[test]
fn many_bodies_do_not_rebuild_the_static_world() {
    let Some(mut f) = fixture() else { return };
    // A map-sized static world: the toy changes must not touch its hierarchy. One room's
    // colliders at the origin are enough (the full map needs mapgen room keys).
    let mut builder = WorldBuilder::new(&f.colliders);
    let room = f
        .colliders
        .prefabs
        .keys()
        .find(|k| k.starts_with("room:"))
        .expect("room colliders")
        .clone();
    assert!(
        builder
            .add_prefab(&room, [0.0; 3], [0.0, 0.0, 0.0, 1.0], 1, |_| 0)
            .unwrap()
    );
    let map = builder.build();
    let static_count = map.instances().len();
    assert!(static_count > 0);
    f.physics = map;
    let mut ids = Vec::new();
    for i in 0..50 {
        ids.push(f.spawn(
            ToyKind::PrimitiveObject,
            &["PrimitiveObject", "Cube", "#ffffff", "1", "Collidable"],
            i as f64,
        ));
    }
    assert_eq!(f.physics.instances().len(), static_count);
    for (i, id) in ids.iter().enumerate() {
        assert!(f.toys.set_transform(
            *id,
            Some([i as f32, 100.0, 0.0]),
            None,
            None,
            &mut f.world,
            &mut f.waypoints,
            Some(&mut f.physics),
            &mut f.server,
            100.0 + i as f64,
        ));
    }
    assert_eq!(f.physics.instances().len(), static_count);
    for id in &ids {
        f.toys.destroy_with_physics(
            *id,
            &mut f.world,
            &mut f.waypoints,
            Some(&mut f.physics),
            &mut f.server,
            200.0,
        );
    }
    assert_eq!(f.physics.instances().len(), static_count);
}
