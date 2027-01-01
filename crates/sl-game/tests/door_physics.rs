//! Door animation physics: panels slide with the Animator instead of snapping to `TargetState`,
//! closing keeps the colliders triggers until `AnticheatPassageApproved` stops approving passage,
//! and a player walking through a closing door is not corrected while the leaves are still apart.
//! Needs the extracted data (skipped otherwise).

mod fixture_guard;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch, unpack};
use rand::{SeedableRng, rngs::StdRng};
use sl_game::collision::{Extras, build_collisions};
use sl_game::doors::Doors;
use sl_game::fpc::SyncData;
use sl_game::inventory::{Inventories, ItemData};
use sl_game::map::{apply_spawn_state, map_objects};
use sl_game::motor::{Capsule, Vertical, state};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::scp096::{Scp096Params, ability_state, rage_state};
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::subroutines::{SUBROUTINE_MESSAGE, SubroutineMessage};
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
        if let Some(path) = paths.iter().find(|p| !p.exists()) {
            fixture_guard::missing(path.display());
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

/// PB2 regular Surface Gate A exterior passage. Unlike the old `Outside` room, the authored
/// `SurfaceZone_ArtPass` has a sliding exterior door here, not the old unsecured pryable gate.
#[test]
fn walking_through_the_open_surface_gate_a_exterior_door_is_not_corrected() {
    walk_door_scenario_in(
        Some("SurfaceZone_ArtPass"),
        "SurfaceZone_ArtPass/SZ_Offset/SZ_GATE_A/Gameplay/Doors/SZ Exterior Single door (1)",
        true,
    );
}

/// The authored numbered Gate A gate in the regular PB2 entrance-zone room.
#[test]
fn walking_through_the_open_ez_gate_is_not_corrected() {
    walk_door_scenario_in(
        Some("EZ_GateA"),
        "EZ_GateA/Keycard Pryable GateDoor (2)",
        true,
    );
}

fn owner_scp096_rpcs(server: &mut MirrorServer, player: i32, now: f64) -> Vec<SubroutineMessage> {
    server.flush(now);
    let mut result = Vec::new();
    while let Some(t) = server.poll_transmit() {
        if t.conn != 1 {
            continue;
        }
        for m in unbatch(&t.data).unwrap().1 {
            let (id, body) = unpack(m).unwrap();
            if id == message_id(SUBROUTINE_MESSAGE) {
                let rpc = SubroutineMessage::read(&mut NetworkReader::new(body)).unwrap();
                if rpc.role == role::SCP_096 && rpc.target == player {
                    result.push(rpc);
                }
            }
        }
    }
    result
}

/// Cry has no separate pose/animation RPC. The stock state controller writes
/// precisely two bytes and sends that confirmation to every ready player.
fn assert_cry_replies(server: &mut MirrorServer, player: i32, index: u8, state: u8, now: f64) {
    server.flush(now);
    let mut recipients = Vec::new();
    while let Some(t) = server.poll_transmit() {
        for m in unbatch(&t.data).unwrap().1 {
            let (id, body) = unpack(m).unwrap();
            assert!(
                t.conn != 1 || id != message_id(OVERRIDE),
                "a valid Cry confirmation is not a position override"
            );
            if id != message_id(SUBROUTINE_MESSAGE) {
                continue;
            }
            let mut reader = NetworkReader::new(body);
            let rpc = SubroutineMessage::read(&mut reader).unwrap();
            assert_eq!(reader.remaining(), 0);
            if rpc.target != player || rpc.role != role::SCP_096 {
                continue;
            }
            assert_eq!(t.channel, sl_net::server::RELIABLE);
            assert_eq!(
                rpc.index, index,
                "stock Cry has only a state-controller response"
            );
            assert_eq!(rpc.payload, [rage_state::DOCILE, state]);
            recipients.push(t.conn);
        }
    }
    recipients.sort_unstable();
    assert_eq!(
        recipients,
        [1, 2],
        "owner and observer receive the same complete state"
    );
}

fn assert_owner_charge(rpcs: &[SubroutineMessage], params: &Scp096Params, started: f64) -> f64 {
    let state = rpcs
        .iter()
        .position(|rpc| {
            rpc.index == params.state
                && rpc.payload == [rage_state::ENRAGED, ability_state::CHARGING]
        })
        .expect("owner receives the Enraged/Charging state");
    let (index, charge) = rpcs
        .iter()
        .enumerate()
        .find(|(_, rpc)| rpc.index == params.charge)
        .expect("owner receives the charge cooldown and duration");
    assert!(state < index, "the owner sees Charging before its timers");
    let mut read = NetworkReader::new(&charge.payload);
    let cooldown = read.read_f64().unwrap();
    let _cooldown_started = read.read_f64().unwrap();
    assert_eq!(
        read.read_f64().unwrap(),
        started + 1.0,
        "client duration deadline"
    );
    assert_eq!(read.read_f64().unwrap(), started, "client duration origin");
    assert_eq!(read.remaining(), 0);
    assert!(cooldown <= started, "charge not cooling down at the press");
    cooldown
}

/// Runs the accepted pry against actual PB2 gate geometry and the owner-thread FPC motor.
/// The gate remains logically closed, but the leaves must physically move out of the way.
#[test]
#[ignore = "requires locally enriched PB2 identities with authored PryGate curves"]
fn scp096_crosses_a_temporarily_pried_pb2_gate_without_position_override() {
    assert!(
        std::env::var_os("SLRUSTED_DOOR_IDENTITIES").is_some(),
        "set SLRUSTED_DOOR_IDENTITIES to the locally enriched PB2 identities"
    );
    walk_door_scenario_inner(
        Some("EZ_GateB"),
        "Keycard Pryable GateDoor",
        true,
        true,
        false,
    );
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
    walk_door_scenario_inner(room, object_name, room_embedded, false, false);
}

#[test]
#[ignore = "requires locally enriched PB2 geometry"]
fn scp096_docile_wall_cry_retains_a_normal_in_flight_fpc_approach() {
    walk_door_scenario_inner(
        Some("EZ_GateB"),
        "Keycard Pryable GateDoor",
        true,
        false,
        true,
    );
}

fn walk_door_scenario_inner(
    room: Option<&str>,
    object_name: &str,
    room_embedded: bool,
    pry: bool,
    cry: bool,
) {
    let root = std::env::var_os("SLRUSTED_TEST_DATA").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data"),
        std::path::PathBuf::from,
    );
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/roles.json",
        "world/colliders.json",
        "world/items.json",
    ]
    .map(|p| root.join(p));
    let mut paths = paths;
    if let Some(identities) = std::env::var_os("SLRUSTED_DOOR_IDENTITIES") {
        paths[1] = identities.into();
    }
    if let Some(path) = paths.iter().find(|p| !p.exists()) {
        fixture_guard::missing(path.display());
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = Templates::load(&schema, &paths[1]).unwrap();
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(if pry || cry { 414356902 } else { 12345 });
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
        // An explicit identity path pins the authored room door even when similar names
        // occur several times in a prefab (e.g. Surface Gate A and the Garage).
        let identity_matches = if object_name.contains('/') {
            o.path == object_name
        } else {
            t.object == object_name
        };
        if identity_matches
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
        assert!(
            !object_name.contains('/'),
            "required authored door identity {object_name} missing from the generated facility"
        );
        fixture_guard::missing(format!(
            "{object_name} (room_embedded={room_embedded}) in the generated facility"
        ));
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
    let scp096 =
        (pry || cry).then(|| Scp096Params::from_roles(&roles).expect("SCP-096 role fixture"));
    if let Some(params) = &scp096 {
        session.set_scp096(params.clone());
    }
    server.on_connected(1, 0.0);
    players
        .on_add_player(&mut world, &mut server, 1, 0.0)
        .unwrap()
        .unwrap();
    session.on_player_added(1);
    let mut ready = vec![(1, "ID_Offline_1".to_owned())];
    if cry {
        server.on_connected(2, 0.0);
        players
            .on_add_player(&mut world, &mut server, 2, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(2);
        ready.push((2, "ID_Offline_2".to_owned()));
    }
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    session.set_role(
        1,
        if pry || cry {
            role::SCP_096
        } else {
            role::CLASS_D
        },
        &players,
        &mut world,
        &mut server,
        1.0,
        &mut rng,
    );

    if cry {
        session.set_role(
            2,
            role::SPECTATOR,
            &players,
            &mut world,
            &mut server,
            1.0,
            &mut rng,
        );
    }

    // Open the door fully or start from its closed pose before testing the pry. The gate doors
    // take over three seconds, so the settle time comes from the door's own animation.
    let settle = |doors: &Doors| {
        let time = doors
            .animation((door_id, comp))
            .map_or(2.0, |a| a.open_time.max(a.close_time));
        ((time / 0.02).ceil() as u32) + 10
    };
    if !pry && !cry {
        doors.set_component_open(&mut world, (door_id, comp), true);
        for _ in 0..settle(&doors) {
            doors.update(&mut world, 0.02);
            session.sync_door_physics(&world, &doors);
        }
        let (_, exact, _) = doors.animation_state(&world, (door_id, comp)).unwrap();
        assert!(exact > 0.99, "{object_name} fully open exact {exact}");
    }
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
    if pry || cry {
        let yaw = forward[0].atan2(forward[2]).to_degrees().rem_euclid(360.0);
        let mut writer = NetworkWriter::new();
        SyncData {
            movement_state: state::WALKING,
            position: None,
            rotation: Some(((yaw / 360.0 * 65535.0).round() as u16, 32768)),
            custom: false,
        }
        .write(&mut writer);
        assert!(session.on_fpc_from_client(1, writer.as_bytes()));
    }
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

    let gate = (door_id, comp);
    let player_id = players.get(1).unwrap().player_id;
    let command = |index, payload| {
        let mut writer = NetworkWriter::new();
        SubroutineMessage {
            index,
            target: player_id,
            role: role::SCP_096,
            payload,
        }
        .write(&mut writer);
        writer.into_bytes()
    };
    if cry {
        let params = scp096.as_ref().unwrap();
        assert_eq!(params.try_not_to_cry, 9);
        let settled = session.role(1).unwrap().position;
        assert!(session.fpc_state(1).unwrap().grounded);
        let hit = session
            .physics()
            .unwrap()
            .raycast(
                settled,
                forward,
                2.0,
                Filter::solid(
                    session
                        .physics()
                        .unwrap()
                        .layers()
                        .mask(&["Door", "Default"]),
                ),
            )
            .unwrap();
        assert_eq!(
            hit.group, door_id,
            "fixture is facing the closed PB2 wall surface"
        );
        let at_distance = |distance: f32| {
            [
                hit.point[0] - forward[0] * distance,
                settled[1],
                hit.point[2] - forward[2] * distance,
            ]
        };
        let yaw = forward[0].atan2(forward[2]).to_degrees().rem_euclid(360.0);
        let rot = sl_game::geometry::yaw_rotation(yaw);
        let claim = at_distance(0.47);
        let mut writer = NetworkWriter::new();
        waypoints.relative(claim).write(&mut writer);
        for coord in rot {
            writer.write_f32(coord);
        }
        let payload = writer.into_bytes();
        let send = |session: &mut Session, pos| {
            let mut writer = NetworkWriter::new();
            SyncData {
                movement_state: state::WALKING,
                position: Some(waypoints.relative(pos)),
                rotation: Some(((yaw / 360.0 * 65535.0).round() as u16, 32768)),
                custom: false,
            }
            .write(&mut writer);
            assert!(session.on_fpc_from_client(1, writer.as_bytes()));
        };
        // Walk normally toward the wall. The client can already be at a valid
        // close wall point while the owner's last FPC frame is still in flight.
        let steps = ((hit.distance - 0.79) / 0.07).ceil() as u32;
        assert!(steps > 1);
        for i in 1..=steps {
            let distance = hit.distance - ((hit.distance - 0.79) * i as f32 / steps as f32);
            send(&mut session, at_distance(distance));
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
            owner_scp096_rpcs(&mut server, player_id, now);
        }
        let before = session.role(1).unwrap().position;
        eprintln!(
            "cry geometry: wall={}, authority distance={}, claim distance=.47",
            hit.distance,
            (hit.point[0] - before[0]) * forward[0] + (hit.point[2] - before[2]) * forward[2]
        );
        session
            .on_subroutine_with_doors(
                1,
                &command(params.try_not_to_cry, payload.clone()),
                &players,
                &mut world,
                &mut server,
                now,
                Some(&mut doors),
            )
            .unwrap();
        assert_eq!(
            session.scp096_state(1),
            Some(("Docile", "TryingNotToCry")),
            "valid wall claim accepted at command time"
        );
        assert_cry_replies(
            &mut server,
            player_id,
            params.state,
            ability_state::TRYING_NOT_TO_CRY,
            now,
        );
        // Deliver the normal FPC approach that preceded the input freeze. The
        // stock Backtracker keeps using the same short forecast at revalidation
        // until the authority catches up with the close wall position.
        for _ in 0..15 {
            send(&mut session, claim);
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
            assert_eq!(
                session.scp096_state(1),
                Some(("Docile", "TryingNotToCry")),
                "valid cry must survive each normal FPC approach frame"
            );
            server.flush(now);
            while let Some(t) = server.poll_transmit() {
                if t.conn == 1 {
                    assert!(
                        unbatch(&t.data)
                            .unwrap()
                            .1
                            .iter()
                            .all(|m| unpack(m).unwrap().0 != message_id(OVERRIDE)),
                        "ordinary in-flight movement cannot be corrected during valid Cry approach"
                    );
                }
            }
        }
        let stopped = session.role(1).unwrap().position;
        let distance =
            (hit.point[0] - stopped[0]) * forward[0] + (hit.point[2] - stopped[2]) * forward[2];
        eprintln!("cry settled wall distance={distance}");
        assert!(
            (distance - 0.47).abs() < 0.05,
            "normal in-flight FPC catches up before movement lock"
        );
        // Cancellation releases both motor and client animation state normally.
        session
            .on_subroutine_with_doors(
                1,
                &command(params.try_not_to_cry, vec![]),
                &players,
                &mut world,
                &mut server,
                now,
                Some(&mut doors),
            )
            .unwrap();
        assert_eq!(session.scp096_state(1), Some(("Docile", "None")));
        assert_cry_replies(
            &mut server,
            player_id,
            params.state,
            ability_state::NONE,
            now,
        );
        // The real wall must still be present on every revalidation. A second
        // normal press at the now settled pose works, but opening the physical
        // gate removes the wall and ends the animation without a cancel input.
        session
            .on_subroutine_with_doors(
                1,
                &command(params.try_not_to_cry, payload.clone()),
                &players,
                &mut world,
                &mut server,
                now,
                Some(&mut doors),
            )
            .unwrap();
        assert_eq!(session.scp096_state(1), Some(("Docile", "TryingNotToCry")));
        assert_cry_replies(
            &mut server,
            player_id,
            params.state,
            ability_state::TRYING_NOT_TO_CRY,
            now,
        );
        // All relevant PB2 animators have applyRootMotion disabled. A stationary
        // valid Cry is an animation/movement lock, not a forward translation.
        for _ in 0..18 {
            send(&mut session, claim);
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
            assert_eq!(session.scp096_state(1), Some(("Docile", "TryingNotToCry")));
            assert!(owner_scp096_rpcs(&mut server, player_id, now).is_empty());
        }
        assert!(
            sl_game::geometry::sqr_distance(stopped, session.role(1).unwrap().position) < 0.0025,
            "stationary Cry does not translate the physical player"
        );
        doors.set_component_open(&mut world, gate, true);
        let mut automatic_release = false;
        for _ in 0..settle(&doors) {
            send(&mut session, claim);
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
            let rpcs = owner_scp096_rpcs(&mut server, player_id, now);
            automatic_release |= rpcs.iter().any(|rpc| {
                rpc.index == params.state
                    && rpc.payload == [rage_state::DOCILE, ability_state::NONE]
            });
        }
        assert!(
            automatic_release,
            "opening the real wall invalidates an otherwise active Cry"
        );
        assert_eq!(session.scp096_state(1), Some(("Docile", "None")));
        session
            .on_subroutine_with_doors(
                1,
                &command(params.try_not_to_cry, payload),
                &players,
                &mut world,
                &mut server,
                now,
                Some(&mut doors),
            )
            .unwrap();
        assert_eq!(
            session.scp096_state(1),
            Some(("Docile", "None")),
            "a removed wall cannot accept a new Cry"
        );
        return;
    }
    let mut initial_zoom = None;
    if let Some(params) = &scp096 {
        assert_eq!((params.state, params.charge, params.prygate), (1, 5, 7));
        // Use the ordinary stare-command hook to permit R, then send the role's real
        // rage-cycle and pry commands. FPC receives the confirmed PryingGate state.
        assert!(session.scp096_try_enable_input(1, 10.0, &players, &mut world, &mut server, now));
        session
            .on_subroutine_with_doors(
                1,
                &command(params.rage_cycle, vec![]),
                &players,
                &mut world,
                &mut server,
                now,
                Some(&mut doors),
            )
            .unwrap();
        for _ in 0..420 {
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
            if session
                .scp096_state(1)
                .is_some_and(|(rage, _)| rage == "Enraged")
            {
                break;
            }
        }
        assert_eq!(session.scp096_state(1).unwrap().0, "Enraged");
        let before = doors.pryable_gate_at(&world, gate).unwrap();
        assert!(!before.target_state && before.can_pry);
        // Zoom enters Charging. A closed gate in the owner's charge overlap
        // produces the next command (slot 7), not another Zoom.
        session
            .on_subroutine_with_doors(
                1,
                &command(params.charge, vec![]),
                &players,
                &mut world,
                &mut server,
                now,
                Some(&mut doors),
            )
            .unwrap();
        assert_eq!(session.scp096_state(1), Some(("Enraged", "Charging")));
        let rpcs = owner_scp096_rpcs(&mut server, player_id, now);
        initial_zoom = Some((now, assert_owner_charge(&rpcs, params, now)));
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
        let owner = session.role(1).unwrap();
        let yaw = session.view_yaw(1, owner.yaw);
        let rotation = sl_game::geometry::yaw_rotation(yaw);
        let collision = session.physics().unwrap();
        let box_center = sl_game::geometry::add(
            owner.position,
            sl_game::geometry::rotate(rotation, params.charge_offset),
        );
        assert!(
            collision
                .overlap_box(
                    box_center,
                    params.charge_extents,
                    rotation,
                    collision.layers().mask(&["Door"]),
                )
                .iter()
                .any(|hit| hit.group == door_id || hit.owner == door_id),
            "the PB2 owner's authored stock charge volume overlaps the gate before it requests Pry"
        );
        let mut payload = NetworkWriter::new();
        payload.write_u32(gate.0).write_u8(gate.1 as u8);
        let payload = payload.into_bytes();
        let logs = session
            .on_subroutine_with_doors(
                1,
                &command(params.prygate, payload.clone()),
                &players,
                &mut world,
                &mut server,
                now,
                Some(&mut doors),
            )
            .unwrap();
        assert!(!logs.is_empty(), "the server accepted the live pry command");
        assert_eq!(session.scp096_state(1).unwrap().1, "PryingGate");
        let rpcs = owner_scp096_rpcs(&mut server, player_id, now);
        let pry = rpcs
            .iter()
            .position(|rpc| rpc.index == params.prygate && rpc.payload == payload)
            .expect("owner receives the real gate reference to start its movement curve");
        let state = rpcs
            .iter()
            .position(|rpc| {
                rpc.index == params.state
                    && rpc.payload == [rage_state::ENRAGED, ability_state::PRYING_GATE]
            })
            .expect("owner receives Enraged/PryingGate");
        assert!(
            pry < state,
            "the owner starts the pry curve before the state update"
        );
        assert!(!doors.pryable_gate_at(&world, gate).unwrap().target_state);
    }

    // Replay the stock two-second gate traversal with the three authoring keyframe times.
    // The Gate's two PryPositions are roughly 1.091 m either side of the door plane;
    // the constant tangent endpoints interpolate with smoothstep.
    let mut overrides = 0;
    let mut crossed = false;
    let mut owner_released_pry = false;
    for i in 1..=if pry { 120 } else { 90 } {
        let d = if pry {
            let phase = i as f32 / 120.0;
            let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
            let near = 1.2 - 1.091;
            if phase <= 0.35 {
                near * smooth(phase / 0.35)
            } else {
                near + 2.182 * smooth((phase - 0.35) / 0.65)
            }
        } else {
            0.065 * i as f32
        };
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
                if t.conn != 1 {
                    continue;
                }
                let (id, body) = unpack(m).unwrap();
                if id == message_id(OVERRIDE) {
                    overrides += 1;
                } else if let Some(params) = &scp096
                    && id == message_id(SUBROUTINE_MESSAGE)
                {
                    let rpc = SubroutineMessage::read(&mut NetworkReader::new(body)).unwrap();
                    owner_released_pry |= rpc.role == role::SCP_096
                        && rpc.target == player_id
                        && rpc.index == params.state
                        && rpc.payload == [rage_state::ENRAGED, ability_state::NONE];
                }
            }
        }
        if let Some(params) = &scp096 {
            if i == 90 {
                // Both client timers are ready by now, but this press must
                // not cancel active PryingGate or consume charge cooldown.
                let (started, cooldown) = initial_zoom.unwrap();
                assert!(now >= started + 1.0 && now >= cooldown);
                session
                    .on_subroutine_with_doors(
                        1,
                        &command(params.charge, vec![]),
                        &players,
                        &mut world,
                        &mut server,
                        now,
                        Some(&mut doors),
                    )
                    .unwrap();
                assert_eq!(session.scp096_state(1), Some(("Enraged", "PryingGate")));
                let rpcs = owner_scp096_rpcs(&mut server, player_id, now);
                assert!(rpcs.iter().all(|rpc| rpc.index != params.charge));
            }
            let leaf = doors.physics_state(&world, door_id);
            assert!(leaf.enabled && !leaf.trigger, "the pry moves solid leaves");
            assert!(!doors.pryable_gate_at(&world, gate).unwrap().target_state);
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

    if let Some(params) = &scp096 {
        for _ in 0..4 {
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
            let rpcs = owner_scp096_rpcs(&mut server, player_id, now);
            owner_released_pry |= rpcs.iter().any(|rpc| {
                rpc.index == params.state
                    && rpc.payload == [rage_state::ENRAGED, ability_state::NONE]
            });
            assert!(
                rpcs.iter().all(|rpc| rpc.index != params.charge),
                "Pry does not start charge cooldown"
            );
            if owner_released_pry {
                break;
            }
        }
        assert!(
            owner_released_pry,
            "owner receives the release of PryingGate after 2 seconds"
        );
        assert_eq!(session.scp096_state(1), Some(("Enraged", "None")));
        session
            .on_subroutine_with_doors(
                1,
                &command(params.charge, vec![]),
                &players,
                &mut world,
                &mut server,
                now,
                Some(&mut doors),
            )
            .unwrap();
        assert_eq!(session.scp096_state(1), Some(("Enraged", "Charging")));
        let rpcs = owner_scp096_rpcs(&mut server, player_id, now);
        assert_eq!(
            assert_owner_charge(&rpcs, params, now),
            initial_zoom.unwrap().1
        );

        // No teleport or role reassignment between inputs. Replay normal FPC
        // reports in the pry exit direction, faster than ordinary rage allows.
        let charge_start = session.role(1).unwrap().position;
        for i in 1..=4 {
            let d = 0.18 * i as f32;
            let position = [
                charge_start[0] + forward[0] * d,
                charge_start[1],
                charge_start[2] + forward[2] * d,
            ];
            let mut writer = NetworkWriter::new();
            SyncData {
                movement_state: state::WALKING,
                position: Some(waypoints.relative(position)),
                rotation: None,
                custom: false,
            }
            .write(&mut writer);
            assert!(session.on_fpc_from_client(1, writer.as_bytes()));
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
            server.flush(now);
            while let Some(t) = server.poll_transmit() {
                if t.conn == 1 {
                    assert!(
                        unbatch(&t.data)
                            .unwrap()
                            .1
                            .iter()
                            .all(|m| { unpack(m).unwrap().0 != message_id(OVERRIDE) }),
                        "the recovered Charge must not correct its own client"
                    );
                }
            }
        }
        let at = session.role(1).unwrap().position;
        let clean_charge =
            (at[0] - charge_start[0]) * forward[0] + (at[2] - charge_start[2]) * forward[2];
        assert!(
            clean_charge > 0.60,
            "the recovered Charge traverses the actual PB2 map: {clean_charge}"
        );

        // Inspect the ordinary cooldown at the end of the recovered charge.
        let mut cooldown_end = None;
        for _ in 0..65 {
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
            let rpcs = owner_scp096_rpcs(&mut server, player_id, now);
            if let Some(rpc) = rpcs.iter().find(|rpc| rpc.index == params.charge) {
                let mut read = NetworkReader::new(&rpc.payload);
                assert_eq!(read.read_f64().unwrap(), now + 5.0);
                assert_eq!(read.read_f64().unwrap(), now);
                assert!(rpcs.iter().any(|rpc| {
                    rpc.index == params.state
                        && rpc.payload == [rage_state::ENRAGED, ability_state::NONE]
                }));
                cooldown_end = Some(now + 5.0);
                break;
            }
        }
        let cooldown_end = cooldown_end.expect("owner receives the ordinary charge cooldown");
        // Negative server test: the vanilla client would suppress this press.
        session
            .on_subroutine_with_doors(
                1,
                &command(params.charge, vec![]),
                &players,
                &mut world,
                &mut server,
                now,
                Some(&mut doors),
            )
            .unwrap();
        assert_eq!(session.scp096_state(1), Some(("Enraged", "None")));
        assert!(
            owner_scp096_rpcs(&mut server, player_id, now)
                .iter()
                .all(|rpc| rpc.index != params.charge)
        );
        while now < cooldown_end {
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
            owner_scp096_rpcs(&mut server, player_id, now);
        }
    }

    // Close the door fully (or let the transient expire); the same walk must now be blocked.
    if !pry {
        doors.set_component_open(&mut world, gate, false);
    }
    for _ in 0..settle(&doors) {
        doors.update(&mut world, 0.02);
        session.sync_door_physics(&world, &doors);
    }
    let (_, exact, trigger) = doors.animation_state(&world, (door_id, comp)).unwrap();
    assert!(exact < 0.2 && !trigger, "{object_name} settled closed");
    assert!(session.teleport(1, start, &mut server, now));
    server.broadcast(now, |_| vec![]);
    while server.poll_transmit().is_some() {}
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

    if let Some(params) = &scp096 {
        assert_eq!(session.scp096_state(1), Some(("Enraged", "None")));
        session
            .on_subroutine_with_doors(
                1,
                &command(params.charge, vec![]),
                &players,
                &mut world,
                &mut server,
                now,
                Some(&mut doors),
            )
            .unwrap();
        assert_eq!(session.scp096_state(1), Some(("Enraged", "Charging")));

        // A subsequent ordinary open/close of that very same PB2 gate must still
        // drive the normal panel poses after the transient affine has settled.
        for open in [true, false] {
            doors.set_component_open(&mut world, gate, open);
            for _ in 0..settle(&doors) {
                doors.update(&mut world, 0.02);
                session.sync_door_physics(&world, &doors);
            }
            let physics = session.physics().unwrap();
            let mask = physics.layers().mask(&["Door", "Glass", "Default"]);
            let hits = physics.raycast_all(
                [start[0], ground, start[2]],
                forward,
                2.4,
                Filter::solid(mask),
            );
            assert_eq!(
                hits.iter().any(|hit| hit.group == door_id),
                !open,
                "{object_name}: ordinary open/close after pry, open={open}"
            );
        }
    }
}

/// A door that shut on a player is no ladder. `CharacterController.Move` raises the capsule by the
/// step offset first, and only as far as there is room above it; a client in the middle of a jump
/// raises that offset almost to its own height.
#[test]
fn a_player_in_a_shut_door_is_not_lifted_onto_it() {
    let Some(f) = DoorFixture::new() else {
        return;
    };
    let physics = &f.physics;
    let mask = physics
        .layers()
        .colliding_with(physics.layers().index("Player").unwrap());
    let solid = Filter::solid(mask);
    let capsule = Capsule {
        radius: 0.36,
        height: 1.8,
        step_offset: 0.22,
        skin_width: 0.06,
    };
    // The door at the top of the stairs outside Gate A, with the player on its threshold.
    let start = [-43.52605, 305.70697, 12.162882];
    let step = capsule.step_offset(1.0, 4.9);
    let cast = |origin, dir: f32, max| {
        physics
            .sphere_cast(origin, capsule.radius, [0.0, dir, 0.0], max, solid)
            .map(|hit| hit.distance)
    };
    let raised = [start[0], start[1] + step, start[2]];
    assert!(
        cast(raised, -1.0, step).is_some_and(|down| down < step),
        "the door is no longer in the way"
    );
    let mut vertical = Vertical::default();
    vertical.grounded = true;
    let moved = vertical.step(
        start,
        &capsule,
        step,
        4.9,
        [0.0, -19.6, 0.0],
        1.0 / 60.0,
        cast,
    );
    assert!(moved.y - start[1] < 0.05, "lifted to {}", moved.y);
    assert!(vertical.grounded);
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
        fixture_guard::missing("Checkpoint Single in this facility");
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
        fixture_guard::missing("Elevator Door in this facility");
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
