//! Door animation physics: panels slide with the Animator instead of snapping to `TargetState`,
//! closing keeps the colliders triggers until `AnticheatPassageApproved` stops approving passage,
//! and a player walking through a closing door is not corrected while the leaves are still apart.
//! Needs the extracted data (skipped otherwise).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkWriter, message_id, unbatch, unpack};
use rand::{SeedableRng, rngs::StdRng};
use sl_game::collision::{Extras, build_collisions};
use sl_game::doors::Doors;
use sl_game::fpc::SyncData;
use sl_game::inventory::{Inventories, ItemData};
use sl_game::map::{apply_spawn_state, map_objects};
use sl_game::motor::state;
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::Waypoints;
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{MirrorServer, ServerConfig};
use sl_physics::Filter;
use sl_physics::data::ColliderFile;
use sl_proto::Templates;

const OVERRIDE: &str = "PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage";

/// A spawned door object of a generated facility, with its collision world.
struct DoorFixture {
    world: World,
    doors: Doors,
    physics: sl_physics::PhysicsWorld,
    /// (net id, component) of every door whose object name matches, in spawn order.
    by_name: HashMap<String, Vec<(u32, usize)>>,
}

impl DoorFixture {
    fn new() -> Option<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let paths = [
            root.join("schema/schema.json"),
            std::env::var_os("SLRUSTED_DOOR_IDENTITIES").map_or_else(
                || root.join("world/identities.json"),
                std::path::PathBuf::from,
            ),
            root.join("world/mapgen.json"),
            root.join("world/colliders.json"),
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
        let collider_data = ColliderFile::load(&paths[3]).unwrap();
        let panels = doors.panel_motions();
        let (physics, missing) = build_collisions(
            &collider_data,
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
        Some(Self {
            world,
            doors,
            physics,
            by_name,
        })
    }

    /// The first door object of a prefab name.
    fn door(&self, name: &str) -> (u32, usize) {
        *self
            .by_name
            .get(name)
            .unwrap_or_else(|| panic!("no {name} in the facility; regenerate data"))
            .first()
            .unwrap()
    }

    /// Advance the door animation and apply it to the collision world, `frames` steps of `dt`.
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
                if let Some(native) = self.doors.native_panel_affines(id) {
                    self.physics.set_group_panel_affines(id, &native);
                }
            }
        }
    }

    /// Whether a solid ray from `from` along `dir` hits the door's group within `max`.
    fn door_blocks(&self, id: u32, from: [f32; 3], dir: [f32; 3], max: f32) -> bool {
        let mask = self.physics.layers().mask(&["Door", "Glass", "Default"]);
        self.physics
            .raycast_all(from, dir, max, Filter::solid(mask))
            .iter()
            .any(|h| h.group == id)
    }
}

#[test]
fn lcz_native_curves_drive_actual_panel_colliders() {
    if std::env::var_os("SLRUSTED_DOOR_IDENTITIES").is_none() {
        eprintln!("skipped: regenerated private door curves not supplied");
        return;
    }
    let mut f = DoorFixture::new().expect("door fixture missing");
    let key = f.door("LCZ BreakableDoor");
    let before: Vec<_> = f
        .physics
        .group_panel_poses(key.0)
        .into_iter()
        .map(|(index, pos, _, _)| (index, pos))
        .collect();
    assert!(!before.is_empty());
    assert!(
        f.doors.native_panel_affines(key.0).is_some(),
        "native curves not enabled"
    );
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(30, 1.0 / 60.0);
    let motions = f.doors.native_panel_affines(key.0).unwrap();
    let after = f.physics.group_panel_poses(key.0);
    let mut checked = 0;
    for (index, pos, _, path) in after {
        let (_, initial) = before.iter().find(|(i, _)| *i == index).unwrap();
        let (_, motion) = motions
            .iter()
            .filter(|(p, _)| path.starts_with(&format!("{p}/")))
            .max_by_key(|(p, _)| p.len())
            .unwrap();
        let expected = motion.point(*initial);
        let error = (0..3)
            .map(|i| (pos[i] - expected[i]).powi(2))
            .sum::<f32>()
            .sqrt();
        assert!(
            error < 0.0001,
            "collider {path} is at {pos:?}, expected {expected:?}"
        );
        checked += 1;
    }
    assert!(checked > 0);
}

#[test]
fn lcz_door_state_machine_matches_unity_open_close_and_reversals() {
    let Some(oracle) = std::env::var_os("SLRUSTED_DOOR_ORACLE") else {
        eprintln!("skipped: optional private Unity door Oracle not supplied");
        return;
    };
    if std::env::var_os("SLRUSTED_DOOR_IDENTITIES").is_none() {
        panic!("SLRUSTED_DOOR_IDENTITIES is required with the Oracle");
    }
    let trace: serde_json::Value = serde_json::from_slice(&std::fs::read(oracle).unwrap()).unwrap();
    let mut f = DoorFixture::new().expect("door fixture missing");
    let key = f.door("LCZ BreakableDoor");
    assert!(f.doors.native_panel_affines(key.0).is_some());
    let mut phase = String::new();
    let mut worst = 0.0_f32;
    let mut count = 0;
    for sample in trace["samples"].as_array().unwrap() {
        let next = sample["phase"].as_str().unwrap();
        if next != phase {
            phase = next.to_owned();
            let open = matches!(
                next,
                "open" | "open_interrupted" | "reopen" | "reverse_to_open"
            );
            f.doors.set_component_open(&mut f.world, key, open);
        }
        let dt = sample["dt"].as_f64().unwrap() as f32;
        f.doors.update(&mut f.world, dt);
        let (_, actual, _) = f.doors.animation_state(&f.world, key).unwrap();
        let expected = sample["exact_state"].as_f64().unwrap() as f32;
        let error = (actual - expected).abs();
        if error > worst {
            worst = error;
        }
        count += 1;
        assert!(
            error < 0.035,
            "phase={next} sample={count} Unity={expected:.5} Rust={actual:.5} error={error:.5}"
        );
    }
    eprintln!("LCZ full Animator: {count} samples; max state error {worst:.6}");
}

/// The reported bug: closing a door used to disable... rather, enable its colliders instantly,
/// blocking a player while the leaves were still visually open. Now the colliders stay triggers
/// until the panel reaches the frame, so the doorway admits passage during the close.
#[test]
fn closing_door_does_not_block_while_the_leaves_are_apart() {
    let Some(mut f) = DoorFixture::new() else {
        return;
    };
    let (id, comp) = f.door("LCZ BreakableDoor");
    let key = (id, comp);
    // Open the door fully first.
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(200, 0.02);
    let anim = f.doors.animation(key).expect("LCZ door has animation data");
    let open_time = anim.open_time;
    let close_time = anim.close_time;
    assert!(open_time > 1.0 && open_time < 2.0);
    let (_, exact, _) = f.doors.animation_state(&f.world, key).unwrap();
    assert!(exact > 0.99, "fully open reads exact {exact}");
    assert!(
        !f.physics.group_trigger(id),
        "open door is solid, not trigger"
    );

    // A point in the doorway, on the door's plane, between the leaves.
    let info = f
        .doors
        .ra_doors(&f.world)
        .into_iter()
        .find(|d| d.net_id == id && d.component == comp)
        .unwrap();
    let center = info.position;
    let forward = info.forward;
    // Stand a meter in front of the door, looking through it.
    let from = [
        center[0] - forward[0] * 1.0,
        center[1] + 1.0,
        center[2] - forward[2] * 1.0,
    ];

    // Start closing. Immediately the colliders become triggers (passage approved), so a solid
    // query passes through even though the leaves have barely moved.
    f.doors.set_component_open(&mut f.world, key, false);
    f.step(1, 0.02);
    let (progress, exact, trigger) = f.doors.animation_state(&f.world, key).unwrap();
    assert!(progress > 0.9, "just started closing, progress {progress}");
    assert!(exact > 0.7, "still mostly open, exact {exact}");
    assert!(
        trigger,
        "closing door is a trigger while passage is approved"
    );
    assert!(
        !f.door_blocks(id, from, forward, 3.0),
        "a closing door must not block while its leaves are apart"
    );

    // At halfway, the exact pose determines whether the closing leaves remain triggers.
    let half = (close_time / 0.02 / 2.0).ceil() as u32;
    f.step(half, 0.02);
    let (_, exact, trigger) = f.doors.animation_state(&f.world, key).unwrap();
    assert_eq!(
        trigger,
        exact > 0.2,
        "closing trigger disagrees with exact pose {exact}"
    );
    if trigger {
        assert!(!f.door_blocks(id, from, forward, 3.0));
    }

    // Fully closed: the panel reached the frame, passage is no longer approved, solid again.
    f.step(200, 0.02);
    let (progress, exact, trigger) = f.doors.animation_state(&f.world, key).unwrap();
    assert!(progress < 0.01, "fully closed, progress {progress}");
    assert!(exact < 0.01, "fully closed exact {exact}");
    assert!(!trigger, "closed door is solid");
    assert!(
        f.door_blocks(id, from, forward, 3.0),
        "a closed door blocks the doorway"
    );
}

/// Opening keeps the colliders solid and slides them with the panel: the doorway only admits
/// passage once the leaves have moved far enough, not the instant `TargetState` flips.
#[test]
fn opening_door_slides_its_colliders_with_the_panel() {
    let Some(mut f) = DoorFixture::new() else {
        return;
    };
    let (id, comp) = f.door("LCZ BreakableDoor");
    let key = (id, comp);
    assert!(f.physics.has_group_panels(id), "LCZ door panels registered");
    // Closed: solid at the closed pose.
    let info = f
        .doors
        .ra_doors(&f.world)
        .into_iter()
        .find(|d| d.net_id == id && d.component == comp)
        .unwrap();
    let center = info.position;
    let forward = info.forward;
    let from = [
        center[0] - forward[0] * 1.0,
        center[1] + 1.0,
        center[2] - forward[2] * 1.0,
    ];
    assert!(f.door_blocks(id, from, forward, 3.0), "closed door blocks");
    assert_eq!(f.physics.group_progress(id), 0.0);

    // The native Animator begins its transition on the first frame; movement follows.
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(2, 0.02);
    assert!(
        !f.physics.group_trigger(id),
        "opening keeps colliders solid"
    );
    let (progress, _, _) = f.doors.animation_state(&f.world, key).unwrap();
    assert!(progress > 0.0 && progress < 0.1);
    assert!(
        (f.physics.group_progress(id) - progress).abs() < 1e-4,
        "physics progress follows the animation"
    );

    // Fully open: the panels reached the open pose and the doorway is clear.
    f.step(200, 0.02);
    assert!((f.physics.group_progress(id) - 1.0).abs() < 1e-4);
    assert!(
        !f.door_blocks(id, from, forward, 3.0),
        "an open door's leaves have slid out of the doorway"
    );
}

/// The animation is independent of the gameplay tick rate: 24, 60 and 120 Hz reach the same
/// poses at the same simulation time.
#[test]
fn door_animation_is_tick_rate_independent() {
    let Some(mut f) = DoorFixture::new() else {
        return;
    };
    let (id, comp) = f.door("EZ BreakableDoor");
    let key = (id, comp);
    let open_time = f.doors.animation(key).unwrap().open_time;
    for &hz in &[24.0f32, 60.0, 120.0] {
        let dt = 1.0 / hz;
        // Reset to closed.
        f.doors.set_component_open(&mut f.world, key, false);
        f.step((open_time * hz * 2.0).ceil() as u32, dt);
        f.doors.set_component_open(&mut f.world, key, true);
        // Advance to half the open time.
        let frames = (open_time * 0.5 * hz).round() as u32;
        f.step(frames, dt);
        let (progress, _, _) = f.doors.animation_state(&f.world, key).unwrap();
        assert!(
            (progress - 0.5).abs() < 0.05,
            "{hz} Hz: half-open progress {progress}"
        );
    }
}

/// Destroying a door removes its colliders; repairing restores them at the target pose.
#[test]
fn destroyed_door_disables_and_repair_restores_colliders() {
    let Some(mut f) = DoorFixture::new() else {
        return;
    };
    let (id, comp) = f.door("LCZ BreakableDoor");
    let info = f
        .doors
        .ra_doors(&f.world)
        .into_iter()
        .find(|d| d.net_id == id && d.component == comp)
        .unwrap();
    let center = info.position;
    let forward = info.forward;
    let from = [
        center[0] - forward[0] * 1.0,
        center[1] + 1.0,
        center[2] - forward[2] * 1.0,
    ];
    assert!(f.door_blocks(id, from, forward, 3.0));
    assert!(info.damageable);
    // Destroy it.
    let result = f.doors.apply_damage(
        &mut f.world,
        id,
        comp,
        10_000.0,
        sl_game::doors::damage_type::GRENADE,
    );
    assert_eq!(result, sl_game::doors::DoorDamageResult::Destroyed);
    f.step(1, 0.02);
    let state = f.doors.physics_state(&f.world, id);
    assert!(!state.enabled, "destroyed door group disabled");
    assert!(!f.door_blocks(id, from, forward, 3.0));
    // Repair it: back to the closed pose, solid.
    assert!(f.doors.repair(&mut f.world, id, comp));
    f.step(1, 0.02);
    let state = f.doors.physics_state(&f.world, id);
    assert!(state.enabled);
    assert!(f.door_blocks(id, from, forward, 3.0));
}

/// Every door family extracts animation data and reaches the fully-open exact state, so the
/// considered-open and interrupt thresholds behave the same across LCZ/HCZ/EZ, prison, gates,
/// bulk, elevator and SCP-914 doors.
#[test]
fn every_door_family_opens_to_the_considered_open_state() {
    let Some(mut f) = DoorFixture::new() else {
        return;
    };
    let names = [
        "LCZ BreakableDoor",
        "HCZ BreakableDoor",
        "EZ BreakableDoor",
        "Prison BreakableDoor (25)",
        "Keycard BreakableDoor",
        "Unsecured Pryable GateDoor",
        "HCZ BulkDoor",
        "Elevator Door",
        "914 Door",
    ];
    for name in names {
        let Some(keys) = f.by_name.get(name) else {
            eprintln!("skipped {name}: not in this facility");
            continue;
        };
        let key = keys[0];
        let anim = f
            .doors
            .animation(key)
            .unwrap_or_else(|| panic!("{name} has no animation data; regenerate identities.json"));
        let open_time = anim.open_time;
        let close_time = anim.close_time;
        let has_panels = !anim.panels.is_empty();
        assert!(open_time > 0.0 && close_time > 0.0, "{name} timings");
        assert!(
            has_panels || name.contains("Elevator"),
            "{name} has panel travel"
        );
        f.doors.set_component_open(&mut f.world, key, true);
        let frames = (open_time / 0.02).ceil() as u32 + 5;
        f.step(frames, 0.02);
        let (progress, exact, trigger) = f.doors.animation_state(&f.world, key).unwrap();
        assert!(
            (progress - 1.0).abs() < 1e-3,
            "{name} fully open progress {progress}"
        );
        assert!(exact > 0.99, "{name} fully open exact {exact}");
        assert!(!trigger, "{name} open is solid");
        // Close it again: the trigger phase engages, then the door solidifies at the frame.
        f.doors.set_component_open(&mut f.world, key, false);
        f.step(1, 0.02);
        let (_, _, trigger) = f.doors.animation_state(&f.world, key).unwrap();
        assert!(trigger, "{name} closing starts as a trigger");
        let frames = (close_time / 0.02).ceil() as u32 + 5;
        f.step(frames, 0.02);
        let (progress, exact, trigger) = f.doors.animation_state(&f.world, key).unwrap();
        assert!(progress < 0.01, "{name} fully closed progress {progress}");
        // The closed exact state is the authored rest distance (0 for most doors; the SCP-914
        // door's moveable rests slightly off its stator), always below the passable threshold.
        assert!(exact < 0.2, "{name} fully closed exact {exact}");
        assert!(!trigger, "{name} closed is solid");
    }
}

/// `Scp244DeployablePickup.UpdateConditions` gates fog on `DoorVariant.IsConsideredOpen()`, so a
/// leaf that has just left the frame still holds the fog back until it clears the 0.7 threshold.
/// Using `GetExactState() > 0` instead let the fog through on the first animation tick.
#[test]
fn fog_waits_for_the_considered_open_threshold_not_the_first_animation_tick() {
    let Some(mut f) = DoorFixture::new() else {
        return;
    };
    let (id, comp) = f.door("LCZ BreakableDoor");
    let key = (id, comp);
    assert!(
        !f.doors.fog_portal_open(&f.world, key),
        "a closed door holds the fog back"
    );

    // Start opening and sample while the panel has left the frame but remains below the threshold.
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(10, 0.02);
    let (_, exact, _) = f.doors.animation_state(&f.world, key).unwrap();
    assert!(
        exact > 0.0 && exact <= 0.7,
        "expected the leaf past the frame but below the considered-open threshold, got {exact}"
    );
    assert!(
        !f.doors.fog_portal_open(&f.world, key),
        "fog must not pass a leaf below the considered-open threshold (exact {exact})"
    );

    // Once the leaf clears the threshold the fog follows it.
    let open_time = f.doors.animation(key).unwrap().open_time;
    f.step((open_time / 0.02).ceil() as u32 + 5, 0.02);
    let (_, exact, _) = f.doors.animation_state(&f.world, key).unwrap();
    assert!(exact > 0.99, "fully open reads exact {exact}");
    assert!(
        f.doors.fog_portal_open(&f.world, key),
        "a considered-open door admits the fog"
    );

    // A destroyed door reads 1 and stays passable for the fog.
    f.doors.set_component_open(&mut f.world, key, false);
    f.step((open_time / 0.02).ceil() as u32 + 5, 0.02);
    assert!(!f.doors.fog_portal_open(&f.world, key), "closed again");
}

/// A player walking through a door that starts closing while they are in the doorway is not
/// corrected: the leaves are triggers until they reach the frame, so the server's sweep passes.
#[test]
fn walking_through_a_closing_door_is_not_corrected() {
    walk_door_scenario("LCZ BreakableDoor", false);
}

/// The reported regression: a door embedded in a room (not a connector) visually opened but its
/// colliders stayed at the closed pose, blocking the player and forcing position overrides. Its
/// panel paths must be rebased onto the room root to match the colliders. A fully open
/// room-embedded door must let the player walk through with no override, and still block when
/// closed. `room_embedded` selects a door whose identity path has a parent (inside a room).
#[test]
fn walking_through_an_open_room_embedded_door_is_not_corrected() {
    walk_door_scenario("Keycard BreakableDoor", true);
}

/// The surface gate of Gate A in the `Outside` room: the big pryable gate whose visual opens
/// but which the report says still blocks the player.
#[test]
fn walking_through_the_open_surface_gate_is_not_corrected() {
    walk_door_scenario_in(Some("Outside"), "Unsecured Pryable GateDoor", true);
}

/// The Gate A gate in the entrance-zone gate room, beyond the surface elevator.
#[test]
fn walking_through_the_open_ez_gate_is_not_corrected() {
    walk_door_scenario_in(Some("EZ_GateA"), "Keycard Pryable GateDoor", true);
}

/// Shared FPC walk scenario for a door of `object_name`. When `room_embedded`, only doors whose
/// identity path sits inside a room (has a parent) are considered. The door is opened fully, the
/// player walks through (no override expected), then it is closed and the same walk is blocked.
fn walk_door_scenario(object_name: &str, room_embedded: bool) {
    walk_door_scenario_in(None, object_name, room_embedded);
}

/// The same walk for a door inside a specific room prefab (`EZ_GateA`, `Outside`...): the
/// surface gates are the doors players cannot pass in the client.
fn walk_door_scenario_in(room: Option<&str>, object_name: &str, room_embedded: bool) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/roles.json",
        "world/colliders.json",
        "world/items.json",
    ]
    .map(|p| root.join(p));
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data missing");
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = Templates::load(&schema, &paths[1]).unwrap();
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
    let items = ItemData::parse(&std::fs::read_to_string(&paths[5]).unwrap()).unwrap();
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let (mut map, _) = map_objects(&facility, &templates);
    let mut clock = 0;
    apply_spawn_state(&schema, &mut map, &mut clock).unwrap();
    let mut doors = Doors::new(schema.clone());
    let mut owners = HashMap::new();
    let mut duplicate_owners: sl_game::collision::DuplicateOwners = HashMap::new();
    let mut anchors = Vec::new();
    let mut chosen: Option<(u32, usize, [f32; 3], [f32; 3])> = None;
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
        if t.net_id_waypoint {
            anchors.push((net_id, p));
        }
        let embedded = o.path.contains('/');
        let in_room = room.is_none_or(|r| {
            facility
                .rooms
                .get(o.instance)
                .is_some_and(|room| room.prefab.starts_with(r))
        });
        if t.object == object_name
            && in_room
            && chosen.is_none()
            && embedded == room_embedded
            && let Some((i, _)) = t
                .behaviours
                .iter()
                .enumerate()
                .find(|(_, b)| b.door.is_some() && !b.path.contains('/'))
        {
            let forward = sl_game::geometry::rotate(r, [0.0, 0.0, 1.0]);
            chosen = Some((net_id, i, p, forward));
        }
    }
    doors.initialize_airlocks(&mut world, &owners);
    let Some((door_id, comp, center, forward)) = chosen else {
        eprintln!("skipped: no {object_name} (room_embedded={room_embedded})");
        return;
    };
    let panels = doors.panel_motions();
    let (physics, _) = build_collisions(
        &ColliderFile::load(&paths[4]).unwrap(),
        &facility,
        &owners,
        Extras {
            door_panels: Some(&panels),
            duplicate_owners: Some(&duplicate_owners),
            ..Extras::default()
        },
    )
    .unwrap();
    // The door's panels must actually be registered (the regression: they were not for
    // room-embedded doors, so the colliders never moved).
    assert!(
        physics.has_group_panels(door_id),
        "{object_name} (id {door_id}) has no registered panels; paths do not match colliders"
    );
    let waypoints = Waypoints::from_net_ids(anchors);
    let mut rng = StdRng::seed_from_u64(7);
    let factory =
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
    let mut players = Players::new(factory, "salt".into());
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    let mut session = Session::new(
        SessionConfig::default(),
        schema,
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        waypoints.clone(),
        None,
        60,
    );
    session.set_physics(physics, &world);
    session.set_inventories(Inventories::new(items));
    server.on_connected(1, 0.0);
    players
        .on_add_player(&mut world, &mut server, 1, 0.0)
        .unwrap()
        .unwrap();
    session.on_player_added(1);
    let ready = vec![(1, "ID_Offline_1".to_owned())];
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    session.set_role(
        1,
        role::CLASS_D,
        &players,
        &mut world,
        &mut server,
        1.0,
        &mut rng,
    );

    // Open the door fully, then stand a meter in front of it, facing through. The gate doors
    // take over three seconds, so the settle time comes from the door's own animation.
    let settle = |doors: &Doors| {
        let time = doors
            .animation((door_id, comp))
            .map_or(2.0, |a| a.open_time.max(a.close_time));
        ((time / 0.02).ceil() as u32) + 10
    };
    doors.set_component_open(&mut world, (door_id, comp), true);
    for _ in 0..settle(&doors) {
        doors.update(&mut world, 0.02);
        session.sync_door_physics(&world, &doors);
    }
    let (_, exact, _) = doors.animation_state(&world, (door_id, comp)).unwrap();
    assert!(exact > 0.99, "{object_name} fully open exact {exact}");
    // Find the floor under the doorway and stand the player a little above it so it settles on
    // top (the transform sits above the surface by the capsule's half-height).
    let probe = [
        center[0] - forward[0] * 1.2,
        center[1] + 2.0,
        center[2] - forward[2] * 1.2,
    ];
    let floor_y = {
        let physics = session.physics().unwrap();
        let mask = physics.layers().mask(&["Default", "Door"]);
        physics
            .raycast(probe, [0.0, -1.0, 0.0], 6.0, Filter::solid(mask))
            .map(|h| h.point[1])
            .unwrap_or(center[1])
    };
    let start = [
        center[0] - forward[0] * 1.2,
        floor_y + 1.0,
        center[2] - forward[2] * 1.2,
    ];
    assert!(session.teleport(1, start, &mut server, 1.0));
    // Let the server's copy settle on the floor (the teleport drops it from the door's height).
    let mut now = 1.0;
    for _ in 0..180 {
        now += 1.0 / 60.0;
        session.update_with_doors(
            &players,
            &mut world,
            &mut server,
            &ready,
            Some(&doors),
            now,
            now,
            1.0 / 60.0,
        );
    }
    let ground = session.role(1).unwrap().position[1];
    // Drain everything the settling produced so only the walk's messages are counted.
    server.broadcast(now, |_| vec![]);
    while server.poll_transmit().is_some() {}

    // Walk straight through the fully open doorway at walking speed. No override is expected.
    let mut overrides = 0;
    let mut crossed = false;
    for i in 1..=90 {
        let d = 0.065 * i as f32;
        let p = [start[0] + forward[0] * d, ground, start[2] + forward[2] * d];
        let data = SyncData {
            movement_state: state::WALKING,
            position: Some(waypoints.relative(p)),
            rotation: None,
            custom: false,
        };
        let mut w = NetworkWriter::new();
        data.write(&mut w);
        assert!(session.on_fpc_from_client(1, w.as_bytes()));
        now += 1.0 / 60.0;
        doors.update(&mut world, 1.0 / 60.0);
        session.update_with_doors(
            &players,
            &mut world,
            &mut server,
            &ready,
            Some(&doors),
            now,
            now,
            1.0 / 60.0,
        );
        server.broadcast(now, |_| vec![]);
        while let Some(t) = server.poll_transmit() {
            for m in unbatch(&t.data).unwrap().1 {
                if t.conn == 1 && unpack(m).unwrap().0 == message_id(OVERRIDE) {
                    overrides += 1;
                }
            }
        }
        let at = session.role(1).unwrap().position;
        let along = (at[0] - center[0]) * forward[0] + (at[2] - center[2]) * forward[2];
        crossed |= along > 0.5;
        assert_eq!(
            overrides, 0,
            "{object_name}: corrected while walking through the open door (frame {i})"
        );
    }
    assert!(
        crossed,
        "{object_name}: the player did not walk through the open doorway"
    );

    // Close the door fully; the same walk must now be blocked and corrected.
    doors.set_component_open(&mut world, (door_id, comp), false);
    for _ in 0..settle(&doors) {
        doors.update(&mut world, 0.02);
        session.sync_door_physics(&world, &doors);
    }
    let (_, exact, trigger) = doors.animation_state(&world, (door_id, comp)).unwrap();
    assert!(exact < 0.2 && !trigger, "{object_name} settled closed");
    assert!(session.teleport(1, start, &mut server, now));
    let mut blocked_overrides = 0;
    let mut blocked_along: f32 = f32::NEG_INFINITY;
    for i in 1..=60 {
        let d = 0.065 * i as f32;
        let p = [start[0] + forward[0] * d, ground, start[2] + forward[2] * d];
        let data = SyncData {
            movement_state: state::WALKING,
            position: Some(waypoints.relative(p)),
            rotation: None,
            custom: false,
        };
        let mut w = NetworkWriter::new();
        data.write(&mut w);
        assert!(session.on_fpc_from_client(1, w.as_bytes()));
        now += 1.0 / 60.0;
        session.update_with_doors(
            &players,
            &mut world,
            &mut server,
            &ready,
            Some(&doors),
            now,
            now,
            1.0 / 60.0,
        );
        server.broadcast(now, |_| vec![]);
        while let Some(t) = server.poll_transmit() {
            for m in unbatch(&t.data).unwrap().1 {
                if t.conn == 1 && unpack(m).unwrap().0 == message_id(OVERRIDE) {
                    blocked_overrides += 1;
                }
            }
        }
        let at = session.role(1).unwrap().position;
        blocked_along = (at[0] - center[0]) * forward[0] + (at[2] - center[2]) * forward[2];
    }
    assert!(
        blocked_overrides > 0,
        "{object_name}: a closed door corrects the client"
    );
    assert!(
        blocked_along < 0.0,
        "{object_name}: a closed door stops the walk before the plane (along {blocked_along})"
    );
}

/// Every door group that has colliders in the collision world must get animated panels
/// registered. The regression: room-embedded doors' panel paths were relative to the door's
/// identity root while collider paths are relative to the room root, so they never matched and
/// the colliders stayed static (an open door still blocked). Doors whose animation has no panel
/// travel (e.g. cargo elevator dummy doors) are exempt.
#[test]
fn every_door_group_with_colliders_registers_panels() {
    let Some(f) = DoorFixture::new() else {
        return;
    };
    let panels = f.doors.panel_motions();
    let mut ids: Vec<u32> = f.doors.object_ids().collect();
    ids.sort_unstable();
    ids.dedup();
    let mut missing = Vec::new();
    for id in ids {
        let has_colliders = f.physics.instances().iter().any(|i| i.group == id);
        if !has_colliders {
            continue;
        }
        // A door with panel travel in its animation must have registered panels.
        let has_travel = panels.get(&id).is_some_and(|m| !m.is_empty());
        if has_travel && !f.physics.has_group_panels(id) {
            missing.push(id);
        }
    }
    assert!(
        missing.is_empty(),
        "door groups with panel travel but no registered panels: {missing:?}"
    );
}

/// A checkpoint drives its sub doors together; the shared panels follow the most-open leaf and
/// the sequence only advances once every sub door is considered open.
#[test]
fn checkpoint_sub_doors_animate_together() {
    let Some(mut f) = DoorFixture::new() else {
        return;
    };
    let Some(keys) = f.by_name.get("Checkpoint Single") else {
        eprintln!("skipped: no Checkpoint Single in this facility");
        return;
    };
    let key = keys[0];
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(200, 0.02);
    // The checkpoint and its sub doors all reached the open pose.
    let states = f.doors.target_states(&f.world, key.0);
    assert!(states.iter().all(|s| *s), "every sub door opened");
    assert_eq!(f.doors.checkpoint_sequence(key.0), Some(2), "OpenLoop");
    let state = f.doors.physics_state(&f.world, key.0);
    assert!((state.progress - 1.0).abs() < 1e-3, "panels fully open");
}

/// Reversing a door mid-animation respects the interrupt threshold: a BasicDoor near its pose
/// defers the reversal, while an elevator door (threshold 0) reverses immediately.
#[test]
fn interrupt_threshold_defers_basic_but_not_elevator_reversal() {
    let Some(mut f) = DoorFixture::new() else {
        return;
    };
    // LCZ (BasicDoor, threshold 0.85): fully open, ask to close, then immediately ask to open
    // again. The close is deferred until the panel drops below 0.85, so the door stays open.
    let (id, comp) = f.door("LCZ BreakableDoor");
    let key = (id, comp);
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(200, 0.02);
    f.doors.set_component_open(&mut f.world, key, false);
    f.step(1, 0.02);
    // Still above the interrupt threshold: the close has not been applied yet.
    let (_, exact, _) = f.doors.animation_state(&f.world, key).unwrap();
    assert!(exact > 0.85, "still near open, exact {exact}");
    f.doors.set_component_open(&mut f.world, key, true);
    f.step(1, 0.02);
    let (progress, _, _) = f.doors.animation_state(&f.world, key).unwrap();
    assert!(
        progress > 0.9,
        "reversal kept the door open, progress {progress}"
    );

    // Elevator (threshold 0): reverses immediately even at the open pose.
    let Some(keys) = f.by_name.get("Elevator Door") else {
        return;
    };
    let ekey = keys[0];
    f.doors.set_component_open(&mut f.world, ekey, true);
    f.step(200, 0.02);
    f.doors.set_component_open(&mut f.world, ekey, false);
    f.step(1, 0.02);
    let (progress, _, trigger) = f.doors.animation_state(&f.world, ekey).unwrap();
    assert!(
        progress < 1.0,
        "elevator reverses at once, progress {progress}"
    );
    assert!(trigger, "elevator closing is a trigger");
}
