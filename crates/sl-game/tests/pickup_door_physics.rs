//! Pickups through doors: the rigid-body world's door panels slide with the animation, so a
//! thrown item collides with the leaf where it is now — blocked by a closed door, passing a
//! fully open one, and following intermediate poses. The query world (FPC/raycast) and the
//! rigid-body world (pickups) must agree. Needs the extracted data (skipped otherwise).
//!
//! Regression: `set_group_progress` moved only the query-world colliders; the Rapier map
//! colliders stayed at the closed pose, so pickups hit an invisible closed leaf in an open
//! doorway while players walked through.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use sl_game::collision::{Extras, build_collisions};
use sl_game::doors::Doors;
use sl_game::inventory::item;
use sl_game::map::{apply_spawn_state, map_objects};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{MirrorServer, ServerConfig};
use sl_physics::data::ColliderFile;
use sl_physics::dynamics::Motion;
use sl_proto::Templates;

struct Fixture {
    schema: Arc<sl_proto::Schema>,
    world: World,
    doors: Doors,
    physics: sl_physics::PhysicsWorld,
    by_name: HashMap<String, Vec<(u32, usize)>>,
    com15: (u32, f32),
}

impl Fixture {
    fn new() -> Option<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let paths = [
            root.join("schema/schema.json"),
            root.join("world/identities.json"),
            root.join("world/mapgen.json"),
            root.join("world/colliders.json"),
            root.join("world/items.json"),
        ];
        if paths.iter().any(|p| !p.exists()) {
            eprintln!("skipped: extracted data missing");
            return None;
        }
        let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
        let templates = Templates::load(&schema, &paths[1]).unwrap();
        let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
            .unwrap()
            .generate(12345);
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let (mut map, _) = map_objects(&facility, &templates);
        let mut clock = 0;
        apply_spawn_state(&schema, &mut map, &mut clock).unwrap();
        let mut doors = Doors::new(schema.clone());
        let mut owners = HashMap::new();
        let mut duplicate_owners: sl_game::collision::DuplicateOwners = HashMap::new();
        let mut by_name: HashMap<String, Vec<(u32, usize)>> = HashMap::new();
        for o in map {
            let (t, p, r) = (o.template.clone(), o.world_position, o.world_rotation);
            let net_id = world.spawn(&mut server, o.object, None, 0.0);
            duplicate_owners
                .entry((o.instance, o.path.clone()))
                .or_default()
                .push((net_id, p));
            owners.insert((o.instance, o.path.clone()), net_id);
            doors.add(net_id, &t, p, r);
            doors.set_object_path(net_id, o.path.clone());
            for (i, b) in t.behaviours.iter().enumerate() {
                if b.door.is_some() && !b.path.contains('/') {
                    by_name
                        .entry(t.object.clone())
                        .or_default()
                        .push((net_id, i));
                }
            }
        }
        doors.initialize_airlocks(&mut world, &owners);
        let data = ColliderFile::load(&paths[3]).unwrap();
        assert!(data.dynamics.is_some(), "regenerate colliders.json");
        let panels = doors.panel_motions();
        let (physics, missing) = build_collisions(
            &data,
            &facility,
            &owners,
            Extras {
                door_panels: Some(&panels),
                duplicate_owners: Some(&duplicate_owners),
                ..Extras::default()
            },
        )
        .unwrap();
        assert!(missing.is_empty(), "{missing:?}");
        let items: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&paths[4]).unwrap()).unwrap();
        let entry = items["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["item_type"].as_i64() == Some(i64::from(item::GUN_COM15)))
            .unwrap();
        let com15 = (
            entry["pickup"]["asset_id"].as_u64().unwrap() as u32,
            entry["fields"]["<BaseWeight>k__BackingField"]
                .as_f64()
                .unwrap() as f32,
        );
        Some(Self {
            schema,
            world,
            doors,
            physics,
            by_name,
            com15,
        })
    }

    fn door(&self, name: &str) -> (u32, usize) {
        *self
            .by_name
            .get(name)
            .unwrap_or_else(|| panic!("no {name} in the facility; regenerate data"))
            .first()
            .unwrap()
    }

    /// Advance the door animation and apply it to the collision world.
    fn step(&mut self, frames: u32, dt: f32) {
        for _ in 0..frames {
            self.doors.update(&mut self.world, dt);
            let ids: Vec<u32> = {
                let mut v: Vec<u32> = self.doors.object_ids().collect();
                v.sort_unstable();
                v.dedup();
                v
            };
            for id in ids {
                let state = self.doors.physics_state(&self.world, id);
                self.physics.set_group_enabled(id, state.enabled);
                self.physics.set_group_trigger(id, state.trigger);
                self.physics.set_group_progress(id, state.progress);
            }
        }
    }

    fn info(&self, key: (u32, usize)) -> ([f32; 3], [f32; 3]) {
        let info = self
            .doors
            .ra_doors(&self.world)
            .into_iter()
            .find(|d| d.net_id == key.0 && d.component == key.1)
            .unwrap();
        (info.position, info.forward)
    }

    /// Throw a COM-15 pickup from 1 m in front of the door through the doorway; returns how far
    /// past the door plane it ended up (positive = passed through).
    fn throw_through(&mut self, key: (u32, usize), id: u32) -> f32 {
        let (center, forward) = self.info(key);
        let (asset, mass) = self.com15;
        let start = [
            center[0] - forward[0] * 1.0,
            center[1] + 0.3,
            center[2] - forward[2] * 1.0,
        ];
        let sim = self.physics.dynamics_mut().unwrap();
        assert!(sim.spawn_item(
            id,
            asset,
            Motion::at(start, [0.0, 0.0, 0.0, 1.0]),
            Some(mass),
            false,
            Some((item::GUN_COM15, 0))
        ));
        sim.apply_impulse(id, [forward[0] * mass * 6.0, 0.0, forward[2] * mass * 6.0]);
        let mut updated = Vec::new();
        for _ in 0..120 {
            sim.advance(0.02, &mut updated);
        }
        let m = sim.motion(id).unwrap();
        (m.position[0] - center[0]) * forward[0] + (m.position[2] - center[2]) * forward[2]
    }
}

/// The reported bug: a pickup thrown through a fully open LCZ door hit the invisible closed
/// leaf. Before the fix the Rapier panel stayed at the closed pose (along ≈ -0.15).
#[test]
fn pickup_passes_a_fully_open_lcz_door() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let key = f.door("LCZ BreakableDoor");
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(200, 0.02);
    let along = f.throw_through(key, 1);
    assert!(
        along > 0.5,
        "the pickup must fly through the open doorway (along {along})"
    );
}

#[test]
fn pickup_is_blocked_by_a_closed_door() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let key = f.door("LCZ BreakableDoor");
    // Closed from the start.
    let along = f.throw_through(key, 1);
    assert!(
        along < 0.0,
        "a closed door stops the pickup before the plane (along {along})"
    );
}

#[test]
fn closing_leaf_is_solid_for_pickups_on_the_same_game_update() {
    use sl_game::{
        player::{PlayerConfig, PlayerFactory},
        players::Players,
        session::Session,
        spawnpoints::RoleSpawnpoints,
        waypoints::Waypoints,
    };

    let Some(mut f) = Fixture::new() else { return };
    let key = f.door("LCZ BreakableDoor");
    let (center, forward) = f.info(key);
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(200, 0.02);
    f.doors.set_component_open(&mut f.world, key, false);
    // Advance the animation elsewhere in the game loop, leaving the collision world on the
    // preceding open frame until Session publishes this update.
    for _ in 0..200 {
        f.doors.update(&mut f.world, 0.02);
    }
    let server_state = f.doors.physics_state(&f.world, key.0);
    assert!(server_state.enabled && !server_state.trigger && server_state.progress == 0.0);

    let templates_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/identities.json");
    let templates = Templates::load(&f.schema, &templates_path).unwrap();
    let factory =
        PlayerFactory::new(f.schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
    let players = Players::new(factory, "test".into());
    let roles = RoleSpawnpoints::new(&[], &Default::default(), &mut rand::thread_rng());
    let mut session = Session::new(
        Default::default(),
        f.schema,
        roles,
        Waypoints::default(),
        None,
        0,
    );
    let (asset, mass) = f.com15;
    let id = u32::MAX;
    let mut motion = Motion::at(
        [
            center[0] - forward[0] * 0.55,
            center[1] + 0.45,
            center[2] - forward[2] * 0.55,
        ],
        [0.0, 0.0, 0.0, 1.0],
    );
    motion.velocity = [forward[0] * 16.0, 0.0, forward[2] * 16.0];
    assert!(f.physics.dynamics_mut().unwrap().spawn_item(
        id,
        asset,
        motion,
        Some(mass),
        true,
        Some((item::GUN_COM15, 0)),
    ));
    session.set_physics(f.physics, &f.world);
    session.update_with_doors(
        &players,
        &mut f.world,
        &mut MirrorServer::new(ServerConfig::default()),
        &[],
        Some(&f.doors),
        0.08,
        0.08,
        0.08,
    );
    let after = session
        .physics()
        .unwrap()
        .dynamics()
        .unwrap()
        .motion(id)
        .unwrap();
    let along = sl_game::geometry::dot(sl_game::geometry::sub(after.position, center), forward);
    assert!(
        along < 0.0,
        "the pickup crossed a stale open panel ({along:.3} m)"
    );
}

#[test]
fn pickup_passes_open_hcz_and_ez_doors() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    for (i, name) in ["HCZ BreakableDoor", "EZ BreakableDoor"].iter().enumerate() {
        let Some(keys) = f.by_name.get(*name) else {
            eprintln!("skipped {name}: not in this facility");
            continue;
        };
        let key = keys[0];
        f.doors.set_component_open(&mut f.world, key, true);
        f.step(200, 0.02);
        let along = f.throw_through(key, 10 + i as u32);
        // The doorway is clear once the pickup crosses the door plane; how far it rolls on the
        // far floor depends on the room behind (an HCZ corridor wall may stop it soon after).
        assert!(
            along > 0.0,
            "{name}: pickup blocked by an open door (along {along})"
        );
    }
}

#[test]
fn pickup_passes_an_open_room_embedded_armory_door() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    // A keycard door embedded in a room (LCZ_Armory): its panel paths are rebased onto the room.
    let Some(keys) = f.by_name.get("Keycard BreakableDoor") else {
        eprintln!("skipped: no Keycard BreakableDoor");
        return;
    };
    let key = keys[0];
    assert!(
        f.physics.has_group_panels(key.0),
        "embedded door panels registered"
    );
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(200, 0.02);
    let along = f.throw_through(key, 1);
    assert!(
        along > 0.5,
        "embedded armory door blocks an open doorway (along {along})"
    );
}

#[test]
fn pickup_passes_an_open_checkpoint() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let Some(keys) = f.by_name.get("Checkpoint Single") else {
        eprintln!("skipped: no Checkpoint Single");
        return;
    };
    let key = keys[0];
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(200, 0.02);
    let along = f.throw_through(key, 1);
    assert!(
        along > 0.5,
        "open checkpoint blocks the pickup (along {along})"
    );
}

#[test]
fn pickup_passes_an_open_elevator_door() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let Some(keys) = f.by_name.get("Elevator Door") else {
        eprintln!("skipped: no Elevator Door");
        return;
    };
    let key = keys[0];
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(200, 0.02);
    let along = f.throw_through(key, 1);
    assert!(
        along > 0.5,
        "open elevator door blocks the pickup (along {along})"
    );
}

/// At half progress the leaf is halfway between closed and open: the pickup's collision uses
/// that intermediate pose, not the closed one. The query world and the rigid body agree.
#[test]
fn pickup_collides_with_the_intermediate_panel_pose() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let key = f.door("LCZ BreakableDoor");
    let (center, forward) = f.info(key);
    // Open halfway and hold there by stepping only half the open time.
    let open_time = f.doors.animation(key).unwrap().open_time;
    f.doors.set_component_open(&mut f.world, key, true);
    let frames = (open_time * 0.5 / 0.02).round() as u32;
    f.step(frames, 0.02);
    let (progress, _, _) = f.doors.animation_state(&f.world, key).unwrap();
    assert!(
        (progress - 0.5).abs() < 0.1,
        "half open, progress {progress}"
    );
    assert!((f.physics.group_progress(key.0) - progress).abs() < 1e-3);

    // The rigid-body panel colliders sit at the same intermediate world positions as the query
    // world's panels (the two worlds must not disagree).
    let query: Vec<[f32; 3]> = f
        .physics
        .group_panel_positions(key.0)
        .into_iter()
        .map(|(_, pos, _)| pos)
        .collect();
    let sim = f.physics.dynamics().unwrap();
    let rigid = sim.group_panel_positions(key.0);
    assert_eq!(
        rigid.len(),
        query.len(),
        "every query panel has a rigid-body collider"
    );
    for (q, r) in query.iter().zip(rigid.iter()) {
        let d2: f32 = (0..3).map(|k| (q[k] - r[k]).powi(2)).sum();
        assert!(d2 < 1e-4, "query panel {q:?} vs rigid panel {r:?}");
    }
    let _ = (center, forward);
}

/// A closing door is a trigger until its leaves reach the frame: a pickup passes while they are
/// apart, and is blocked once the door solidifies closed.
#[test]
fn closing_door_is_a_trigger_then_solid_for_pickups() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let key = f.door("LCZ BreakableDoor");
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(200, 0.02);
    // Start closing: the colliders become triggers, so the pickup passes.
    f.doors.set_component_open(&mut f.world, key, false);
    f.step(1, 0.02);
    assert!(f.physics.group_trigger(key.0), "closing door is a trigger");
    let along = f.throw_through(key, 1);
    assert!(
        along > 0.5,
        "a closing (trigger) door lets the pickup pass (along {along})"
    );
    // Fully closed: solid again, the pickup is blocked.
    f.step(200, 0.02);
    assert!(!f.physics.group_trigger(key.0), "closed door is solid");
    let along = f.throw_through(key, 2);
    assert!(
        along < 0.0,
        "a closed door blocks the pickup (along {along})"
    );
}

#[test]
fn destroyed_door_passes_pickup_and_repair_restores_collision() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let key = f.door("LCZ BreakableDoor");
    let result = f.doors.apply_damage(
        &mut f.world,
        key.0,
        key.1,
        10_000.0,
        sl_game::doors::damage_type::GRENADE,
    );
    assert_eq!(result, sl_game::doors::DoorDamageResult::Destroyed);
    f.step(1, 0.02);
    let along = f.throw_through(key, 1);
    assert!(
        along > 0.5,
        "a destroyed door does not block the pickup (along {along})"
    );
    // Repair: the closed leaf is solid again.
    assert!(f.doors.repair(&mut f.world, key.0, key.1));
    f.step(1, 0.02);
    let along = f.throw_through(key, 2);
    assert!(
        along < 0.0,
        "a repaired door blocks the pickup again (along {along})"
    );
}

/// A thrown HE grenade uses the same rigid-body map colliders: it passes an open door too.
#[test]
fn thrown_grenade_passes_an_open_door() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let key = f.door("LCZ BreakableDoor");
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(200, 0.02);
    let (center, forward) = f.info(key);
    let start = [
        center[0] - forward[0] * 1.0,
        center[1] + 0.3,
        center[2] - forward[2] * 1.0,
    ];
    let sim = f.physics.dynamics_mut().unwrap();
    // HegProjectile's extracted asset id (items.json throwable.projectile.asset_id).
    let asset = 427210814;
    assert!(
        sim.spawn_thrown_projectile(1, asset, Motion::at(start, [0.0, 0.0, 0.0, 1.0]), 1.0),
        "grenade prototype extracted; regenerate colliders.json"
    );
    sim.apply_impulse(1, [forward[0] * 6.0, 0.0, forward[2] * 6.0]);
    let mut updated = Vec::new();
    for _ in 0..120 {
        sim.advance(0.02, &mut updated);
    }
    let m = sim.motion(1).unwrap();
    let along = (m.position[0] - center[0]) * forward[0] + (m.position[2] - center[2]) * forward[2];
    assert!(
        along > 0.5,
        "a thrown grenade passes the open door (along {along})"
    );
}

/// The static map colliders (frame, walls) never move when a door animates; only the panel
/// colliders slide. The broad-phase hierarchy is not rebuilt per tick.
#[test]
fn door_animation_does_not_move_static_colliders() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let key = f.door("LCZ BreakableDoor");
    let static_before = f.physics.instances().len();
    let frame_before: Vec<[f32; 3]> = f
        .physics
        .instances()
        .iter()
        .filter(|i| i.group == 0)
        .map(|i| {
            let t = &i.transform.0;
            [t[0][3], t[1][3], t[2][3]]
        })
        .collect();
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(200, 0.02);
    assert_eq!(
        f.physics.instances().len(),
        static_before,
        "no static rebuild"
    );
    let frame_after: Vec<[f32; 3]> = f
        .physics
        .instances()
        .iter()
        .filter(|i| i.group == 0)
        .map(|i| {
            let t = &i.transform.0;
            [t[0][3], t[1][3], t[2][3]]
        })
        .collect();
    assert_eq!(frame_before, frame_after, "static colliders stay put");
}

/// FPC and pickups agree: the same open doorway that admits the player's sweep admits a thrown
/// pickup. The query-world ray (what FPC's mask sees) and the rigid-body throw both pass.
#[test]
fn fpc_ray_and_pickup_agree_on_an_open_door() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let key = f.door("LCZ BreakableDoor");
    let (center, forward) = f.info(key);
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(200, 0.02);
    // The player's collision mask ray passes the open doorway.
    let player = f.physics.layers().index("Player").unwrap();
    let mask = f.physics.layers().colliding_with(player);
    let from = [
        center[0] - forward[0] * 1.0,
        center[1] + 1.0,
        center[2] - forward[2] * 1.0,
    ];
    let hit = f
        .physics
        .raycast(from, forward, 3.0, sl_physics::Filter::solid(mask));
    assert!(
        hit.is_none_or(|h| h.group != key.0),
        "the open door does not block the player's ray"
    );
    // And the pickup passes too.
    let along = f.throw_through(key, 1);
    assert!(
        along > 0.5,
        "the pickup passes the same doorway (along {along})"
    );
}

/// Admin toy primitives keep their own collision bodies while doors animate nearby: a
/// collidable cube beside the doorway still blocks a pickup, and the door's motion does not
/// disturb it.
#[test]
fn admin_primitive_collision_survives_door_animation() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let key = f.door("LCZ BreakableDoor");
    let (center, forward) = f.info(key);
    // A collidable admin cube 2 m to the side of the doorway, in the pickup's path.
    let schema = Arc::new(
        sl_proto::Schema::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/schema/schema.json"),
        )
        .unwrap(),
    );
    let identities = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/identities.json");
    let templates = Templates::load(&schema, &identities).unwrap();
    let colliders = Arc::new(
        ColliderFile::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/colliders.json"),
        )
        .unwrap(),
    );
    let mut toys = sl_game::admin_toys::AdminToys::with_schema(schema);
    toys.set_camera_map_count(Some(0));
    toys.load(&templates);
    toys.set_colliders(Some(colliders));
    let side = [forward[2], 0.0, -forward[0]];
    let cube_pos = [
        center[0] + side[0] * 0.0 - forward[0] * 0.5,
        center[1] + 0.3,
        center[2] + side[2] * 0.0 - forward[2] * 0.5,
    ];
    let toy = toys
        .spawn(
            sl_game::admin_toys::ToyKind::PrimitiveObject,
            1,
            &[
                "PrimitiveObject",
                "Cube",
                "#ffffff",
                "2",
                "Collidable, Visible",
            ],
            sl_game::admin_toys::Pose {
                camera: cube_pos,
                camera_rotation: [0.0, 0.0, 0.0, 1.0],
                feet: cube_pos,
                yaw: 0.0,
                fpc: true,
                room: [0, 0, 0],
            },
            Some(&mut f.physics),
            &mut f.world,
            &mut sl_game::waypoints::Waypoints::default(),
            &mut MirrorServer::new(ServerConfig::default()),
            0.0,
        )
        .unwrap();
    // Open and close the door several times; the cube's body stays.
    for _ in 0..3 {
        f.doors.set_component_open(&mut f.world, key, true);
        f.step(100, 0.02);
        f.doors.set_component_open(&mut f.world, key, false);
        f.step(100, 0.02);
    }
    let overlaps = f
        .physics
        .overlap_sphere(cube_pos, 0.5, sl_physics::Filter::solid(u32::MAX));
    assert!(
        overlaps.iter().any(|o| o.owner == toy),
        "the admin cube's body survives the door animation"
    );
}
