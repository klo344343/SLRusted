//! Joint regression tests for the three verified fixes merged on
//! `integration/doors-914-mapgeo`: animated door panel colliders (with embedded-door path
//! rebasing), SCP-914 interaction colliders and chamber doors, and the facility geometry fixes
//! (ProBuilder colliders, lossy spawn scales, HCZ wallable connector panels, seasonal clutter
//! filtering). Every test builds one collision world from the merged extractor's data with the
//! doors' panel motions registered, so a fix undoing another fails here. Needs the extracted
//! data (skipped otherwise).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use sl_game::collision::{Extras, build_collisions, detect_connector_walls, wall_panel_group};
use sl_game::doors::Doors;
use sl_game::geometry::add;
use sl_game::inventory::item;
use sl_game::map::{apply_spawn_state, map_objects};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{MirrorServer, ServerConfig};
use sl_physics::data::ColliderFile;
use sl_physics::dynamics::Motion;
use sl_physics::{Filter, PhysicsWorld};
use sl_proto::Templates;

/// A generated facility (seed 12345) with every map object spawned, its doors registered with
/// their object paths, and the collision world built with animated panels and wall detection.
struct Fixture {
    world: World,
    doors: Doors,
    physics: PhysicsWorld,
    facility: sl_mapgen::Facility,
    data: ColliderFile,
    owners: HashMap<(usize, String), u32>,
    /// Wall bitmasks detected against the built world: (door net id, bitmask).
    walls: Vec<(u32, u8)>,
    /// (net id, component) of every door component whose object name matches.
    by_name: HashMap<String, Vec<(u32, usize)>>,
}

impl Fixture {
    fn new() -> Option<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let paths = [
            root.join("schema/schema.json"),
            root.join("world/identities.json"),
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
            doors.set_room(net_id, o.instance);
            doors.set_object_path(net_id, o.path.clone());
            for (i, b) in t.behaviours.iter().enumerate() {
                if b.door.is_some() {
                    by_name
                        .entry(t.object.clone())
                        .or_default()
                        .push((net_id, i));
                }
            }
        }
        doors.initialize_airlocks(&mut world, &owners);
        let data = ColliderFile::load(&paths[3]).unwrap();
        let panels = doors.panel_motions();
        let (mut physics, missing) = build_collisions(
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
        let walls = detect_connector_walls(&data, &facility, &owners, &mut physics);
        Some(Self {
            world,
            doors,
            physics,
            facility,
            data,
            owners,
            walls,
            by_name,
        })
    }

    /// Advance every door's animation and apply its state to the collision world.
    fn step(&mut self, frames: u32, dt: f32) {
        for _ in 0..frames {
            self.doors.update(&mut self.world, dt);
            let mut ids: Vec<u32> = self.doors.object_ids().collect();
            ids.sort_unstable();
            ids.dedup();
            for id in ids {
                let state = self.doors.physics_state(&self.world, id);
                self.physics.set_group_enabled(id, state.enabled);
                self.physics.set_group_trigger(id, state.trigger);
                self.physics.set_group_progress(id, state.progress);
            }
        }
    }

    /// Set every door component's target (sub doors included, so checkpoints settle too) and
    /// move the surface gates' blast doors, which have no `TargetState`.
    fn set_all(&mut self, open: bool) {
        let keys: Vec<(u32, usize)> = self.by_name.values().flatten().copied().collect();
        for key in keys {
            self.doors.set_component_open(&mut self.world, key, open);
        }
        self.doors.set_blast_doors_open(open);
    }

    /// The world-space center of a group's first panel collider at its current pose. Only
    /// valid for box panels (their transform is the box's center); spheres and capsules keep
    /// their coordinates in the shape and an identity transform.
    fn panel_center(&self, group: u32) -> Option<[f32; 3]> {
        let (index, _, _) = self.physics.group_panel_positions(group).first().copied()?;
        let inst = self.physics.instance(index)?;
        match inst.shape {
            sl_physics::Shape::Box => Some(inst.transform.point([0.0; 3])),
            _ => None,
        }
    }
}

/// Every door group with panel travel registers animated panels, and no leaf collider exists
/// twice (once as a static obstacle and once as a moving panel): each (owner, path) under a
/// door's group is unique, and no group-0 static collider duplicates a registered panel's path.
#[test]
fn door_panels_register_once_and_never_duplicate_as_static() {
    let Some(f) = Fixture::new() else {
        return;
    };
    let panels = f.doors.panel_motions();
    let mut ids: Vec<u32> = f.doors.object_ids().collect();
    ids.sort_unstable();
    ids.dedup();
    let mut registered = 0;
    let mut missing = Vec::new();
    for id in ids {
        let has_colliders = f.physics.instances().iter().any(|i| i.group == id);
        if !has_colliders {
            continue;
        }
        let has_travel = panels.get(&id).is_some_and(|m| !m.is_empty());
        if has_travel && !f.physics.has_group_panels(id) {
            missing.push(id);
            continue;
        }
        if f.physics.has_group_panels(id) {
            registered += 1;
        }
        // No duplicated leaf: a panel collider must not also sit in the world as an always-on
        // static collider (group 0) at the same pose. Several door instances of one prefab in
        // the same room share (owner, path) but stand at different positions, so compare the
        // world pose too. A GameObject can legitimately carry several colliders (e.g.
        // Door_Left_Col has four boxes); they all ride the panel together.
        for (index, _, path) in f.physics.group_panel_positions(id) {
            let inst = f.physics.instance(index).unwrap();
            let at = inst.transform.point([0.0; 3]);
            let static_copies = f
                .physics
                .instances()
                .iter()
                .filter(|i| {
                    i.group == 0
                        && i.owner == inst.owner
                        && i.path == path
                        && i.transform.point([0.0; 3]) == at
                })
                .count();
            assert_eq!(
                static_copies, 0,
                "door {id}: leaf {path} exists as a static obstacle beside its animated panel"
            );
            // And no other door group may claim the same placed leaf.
            let other_groups = f
                .physics
                .instances()
                .iter()
                .filter(|i| {
                    i.group != 0
                        && i.group != id
                        && i.owner == inst.owner
                        && i.path == path
                        && i.transform.point([0.0; 3]) == at
                })
                .count();
            assert_eq!(
                other_groups, 0,
                "door {id}: leaf {path} also grouped under another door"
            );
        }
        // Every registered panel is a collider of this group.
        let moving = f
            .physics
            .instances()
            .iter()
            .filter(|i| i.group == id)
            .count();
        assert!(
            f.physics.group_panel_count(id) <= moving,
            "door {id}: more registered panels than colliders"
        );
    }
    assert!(
        missing.is_empty(),
        "door groups with panel travel but no registered panels: {missing:?}"
    );
    assert!(registered > 100, "only {registered} animated door groups");
    eprintln!("{registered} door groups with animated panels, no static duplicates");
}

/// With the ProBuilder walls restored, every animated door still physically clears its doorway
/// when fully open and blocks it when closed: the swept broad-phase bounds of the panels are
/// never a solid wall, and the reconstructed room walls do not block the door plane.
#[test]
fn open_doors_clear_their_doorway_against_probuilder_walls() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    // Close everything first (SCP-914's doors spawn open) and let the animations settle.
    f.set_all(false);
    f.step(400, 0.02);
    let mut ids: Vec<u32> = f.doors.object_ids().collect();
    ids.sort_unstable();
    ids.dedup();
    let animated: Vec<u32> = ids
        .into_iter()
        .filter(|&id| f.physics.has_group_panels(id))
        .collect();
    assert!(!animated.is_empty());
    // Probe each door's first box leaf at its closed center: a point inside the leaf overlaps
    // it while closed and must not overlap it once the leaf slid to the open pose. The swept
    // broad-phase bounds still cover the closed pose, so an overlap at the open pose would
    // mean the swept box became a solid wall (the original invisible-barrier regression).
    // Wide segmented leaves (the SZ exterior doors) slide less than a segment width, so a
    // leaf-center point can stay inside a neighboring segment after opening although the
    // doorway itself is clear. The open check therefore samples across the doorway width
    // (the closed leaf span along its widest horizontal axis, extended by the largest
    // slide) for any point where a player capsule (r = 0.36) fits clear of its own group:
    // exactly the passability a player experiences.
    let motions = f.doors.panel_motions();
    struct DoorwayProbe {
        id: u32,
        closed_center: [f32; 3],
        base: [f32; 3],
        axis: usize,
        lo: f32,
        hi: f32,
    }
    let mut probes = Vec::new();
    for &id in &animated {
        let Some(center) = f.panel_center(id) else {
            continue; // sphere/capsule leaves keep their coordinates in the shape
        };
        let mut min = [f32::MAX; 3];
        let mut max = [f32::MIN; 3];
        for (index, _, _) in f.physics.group_panel_positions(id) {
            let Some(inst) = f.physics.instance(index) else {
                continue;
            };
            if !matches!(inst.shape, sl_physics::Shape::Box) {
                continue;
            }
            let p = inst.transform.point([0.0; 3]);
            for k in 0..3 {
                min[k] = min[k].min(p[k]);
                max[k] = max[k].max(p[k]);
            }
        }
        let axis = if max[0] - min[0] >= max[2] - min[2] {
            0
        } else {
            2
        };
        let max_slide = motions.get(&id).map_or(0.0, |ms| {
            ms.iter().map(|m| m.1[axis].abs()).fold(0.0, f32::max)
        });
        let base = std::array::from_fn(|k| (min[k] + max[k]) * 0.5);
        probes.push(DoorwayProbe {
            id,
            closed_center: center,
            base,
            axis,
            lo: min[axis] - max_slide,
            hi: max[axis] + max_slide,
        });
    }
    let mask = f.physics.layers().mask(&["Door", "Glass", "Default"]);
    let overlaps = |physics: &PhysicsWorld, id: u32, center: [f32; 3]| {
        physics
            .overlap_sphere(center, 0.02, Filter::solid(mask))
            .iter()
            .any(|h| h.group == id)
    };
    // Closed: every probe sits inside its own door's leaf.
    let mut inside = 0;
    for probe in &probes {
        if overlaps(&f.physics, probe.id, probe.closed_center) {
            inside += 1;
        }
    }
    assert!(
        inside * 10 >= probes.len() * 9,
        "closed doors contain {inside}/{} leaf-center probes",
        probes.len()
    );
    // Open everything: somewhere across the doorway a player capsule must fit
    // clear of its own group.
    f.set_all(true);
    f.step(400, 0.02);
    let mut stuck = Vec::new();
    for &DoorwayProbe {
        id,
        base,
        axis,
        lo,
        hi,
        ..
    } in &probes
    {
        let mut clear = false;
        let mut along = lo;
        while along <= hi {
            let mut point = base;
            point[axis] = along;
            if !f
                .physics
                .overlap_sphere(point, 0.36, Filter::solid(mask))
                .iter()
                .any(|h| h.group == id)
            {
                clear = true;
                break;
            }
            along += 0.09;
        }
        if !clear {
            stuck.push(id);
        }
    }
    let stuck_names: Vec<String> = stuck
        .iter()
        .map(|id| {
            f.by_name
                .iter()
                .find_map(|(name, entries)| {
                    entries
                        .iter()
                        .find(|(net_id, _)| net_id == id)
                        .map(|_| name.clone())
                })
                .unwrap_or_else(|| "?".into())
        })
        .collect();
    assert!(
        stuck.is_empty(),
        "open doors still block their doorway (groups {stuck:?} {stuck_names:?})"
    );
    eprintln!(
        "{} animated doors clear their doorway when open",
        probes.len()
    );
}

/// The HCZ wallable connector wall panels keep their own groups: they are not registered as
/// animated door panels, start disabled, and are enabled exactly per the detected bitmask,
/// while the door's moving panels animate independently in the same world.
#[test]
fn hcz_wall_panels_stay_static_beside_animated_doors() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    assert!(!f.walls.is_empty(), "no wallable connectors detected");
    let walls = f.walls.clone();
    let mut with_panels = 0;
    for (net_id, bitmask) in walls {
        for (forward, bit) in [(true, 1u8), (false, 2u8)] {
            let group = wall_panel_group(net_id, forward);
            let colliders: Vec<_> = f
                .physics
                .instances()
                .iter()
                .filter(|i| i.group == group)
                .collect();
            assert!(
                !colliders.is_empty(),
                "door {net_id}: no {forward:?} wall panel colliders; regenerate colliders.json"
            );
            assert!(
                !f.physics.has_group_panels(group),
                "wall panel group {group} must not ride the door animation"
            );
            // Enabled exactly when the detection activated the panel: probe the box center
            // (wall panels are MeshColliders/boxes; a point inside overlaps only when enabled).
            let mask = f.physics.layers().mask(&["Default"]);
            let center = colliders[0].bounds.center();
            let hits = f.physics.overlap_sphere(center, 0.3, Filter::solid(mask));
            let enabled = hits.iter().any(|h| h.group == group);
            assert_eq!(
                enabled,
                bitmask & bit != 0,
                "door {net_id} {forward:?} panel: enabled={enabled}, bitmask={bitmask}"
            );
            if bitmask & bit != 0 {
                with_panels += 1;
            }
        }
        // The door itself keeps its animated panels (the moving leaves, a different group).
        // Opening it must not move or disable the wall panels.
        let wall_before: Vec<[f32; 3]> = [true, false]
            .iter()
            .map(|&forward| {
                let group = wall_panel_group(net_id, forward);
                f.physics
                    .instances()
                    .iter()
                    .find(|i| i.group == group)
                    .map(|i| i.transform.point([0.0; 3]))
                    .unwrap()
            })
            .collect();
        let keys = f
            .by_name
            .get("HCZ BreakableDoor")
            .cloned()
            .unwrap_or_default();
        for key in keys.iter().filter(|k| k.0 == net_id) {
            f.doors.set_component_open(&mut f.world, *key, true);
        }
        f.step(200, 0.02);
        for (k, &forward) in [true, false].iter().enumerate() {
            let group = wall_panel_group(net_id, forward);
            let center = f
                .physics
                .instances()
                .iter()
                .find(|i| i.group == group)
                .map(|i| i.transform.point([0.0; 3]))
                .unwrap();
            assert_eq!(
                center, wall_before[k],
                "door {net_id}: opening moved the {forward:?} wall panel"
            );
        }
    }
    assert!(with_panels > 0, "no wall panel activated on seed 12345");
    eprintln!(
        "{} wallable HCZ doors, {with_panels} wall panels enabled, all static",
        f.walls.len()
    );
}

/// The wall bitmasks detected with animated door panels registered still match the official
/// server's `_syncBitmask` for every wallable HCZ door (oracle dump `data/oracle-12345`).
/// Skipped without the oracle dump.
#[test]
fn hcz_bitmasks_match_the_oracle_with_animated_doors() {
    let Some(f) = Fixture::new() else {
        return;
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/oracle-12345");
    let map_path = root.join("map_12345.json");
    let spawns_path = root.join("spawns.json");
    if !map_path.exists() || !spawns_path.exists() {
        eprintln!("skipped: oracle-12345 dump missing");
        return;
    }
    let map: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&map_path).unwrap()).unwrap();
    let spawns: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&spawns_path).unwrap()).unwrap();
    let hex_to_bytes = |s: &str| -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .filter_map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
            .collect()
    };
    let bitmask_of: HashMap<u64, u8> = spawns["spawned"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| {
            let net_id = o["net_id"].as_u64()?;
            let behaviour = o["behaviours"].as_array()?.iter().find(|b| {
                b["script"]
                    .as_str()
                    .is_some_and(|s| s.contains("WallableSmallNodeRoomConnector"))
            })?;
            let bytes = hex_to_bytes(behaviour["initial"].as_str()?);
            Some((net_id, *bytes.get(1)?))
        })
        .collect();
    // HCZ BreakableDoor connector prefab asset id (as in connector_walls.rs).
    const HCZ_DOOR_ASSET: u64 = 2295511789;
    let mut expected: Vec<([f32; 3], u8)> = Vec::new();
    for identity in map["identities"].as_array().unwrap() {
        if identity["asset_id"].as_u64() != Some(HCZ_DOOR_ASSET) {
            continue;
        }
        let Some(&bitmask) = bitmask_of.get(&identity["net_id"].as_u64().unwrap()) else {
            continue;
        };
        let p: Vec<f32> = identity["position"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap() as f32)
            .collect();
        expected.push(([p[0], p[1], p[2]], bitmask));
    }
    assert!(!expected.is_empty(), "oracle has no wallable HCZ doors");
    let connector_positions: HashMap<u32, [f32; 3]> = f
        .facility
        .connectors
        .iter()
        .enumerate()
        .filter_map(|(index, c)| {
            let instance = f.facility.rooms.len() + index;
            let net_id = f.owners.get(&(instance, c.prefab.clone())).copied()?;
            Some((net_id, c.position))
        })
        .collect();
    let mut matched = 0;
    let mut problems = Vec::new();
    for (net_id, bitmask) in &f.walls {
        let Some(&position) = connector_positions.get(net_id) else {
            continue;
        };
        let found = expected
            .iter()
            .find(|(p, _)| (0..3).all(|k| (p[k] - position[k]).abs() < 0.05));
        match found {
            Some((_, want)) => {
                matched += 1;
                if want != bitmask {
                    problems.push(format!(
                        "door at {position:?}: bitmask {bitmask}, official {want}"
                    ));
                }
            }
            None => problems.push(format!("door at {position:?} not in the oracle")),
        }
    }
    assert_eq!(
        matched,
        expected.len(),
        "matched {matched}/{}",
        expected.len()
    );
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    eprintln!("{matched} wallable HCZ bitmasks match the oracle with animated doors");
}

/// SCP-914's chamber doors spawn open, close and open with their physical colliders sliding
/// (the embedded-door path rebasing), and the controller template carries both the knob and
/// the start button interaction colliders from the merged identities extractor.
#[test]
fn scp914_doors_animate_and_the_controller_has_both_colliders() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let keys = f
        .by_name
        .get("914 Door")
        .cloned()
        .expect("no 914 Door in the facility; regenerate data");
    assert!(!keys.is_empty());
    for &(id, comp) in &keys {
        assert!(
            f.physics.has_group_panels(id),
            "914 door {id} has no registered panels (embedded path rebasing broken)"
        );
        let mask = f.physics.layers().mask(&["Door", "Glass", "Default"]);
        let overlaps = |physics: &PhysicsWorld, center: [f32; 3]| {
            physics
                .overlap_sphere(center, 0.02, Filter::solid(mask))
                .iter()
                .any(|h| h.group == id)
        };
        // Spawns open: the authored pose is open, progress 1 places the colliders there.
        f.step(1, 0.02);
        let (progress, exact, _) = f.doors.animation_state(&f.world, (id, comp)).unwrap();
        assert!(progress > 0.99 && exact > 0.99, "914 door spawns open");
        // The closed pose sits at the authored (open) pose plus `panel_base` (which is -delta
        // for doors that spawn open): probe there.
        let open_center = f.panel_center(id).expect("914 panel collider");
        let closed_center = {
            let panels = f.doors.panel_motions();
            let (_, _, base) = panels[&id][0];
            add(open_center, base)
        };
        assert!(
            !overlaps(&f.physics, closed_center),
            "open 914 door blocks its chamber (closed pose still solid)"
        );
        // Close: the colliders slide to the closed pose and block.
        f.doors.set_component_open(&mut f.world, (id, comp), false);
        f.step(300, 0.02);
        let (progress, exact, trigger) = f.doors.animation_state(&f.world, (id, comp)).unwrap();
        assert!(
            progress < 0.01 && exact < 0.2 && !trigger,
            "914 door closed"
        );
        assert!(
            overlaps(&f.physics, closed_center),
            "closed 914 door does not block its chamber"
        );
        // Open again: the closed pose is clear.
        f.doors.set_component_open(&mut f.world, (id, comp), true);
        f.step(300, 0.02);
        assert!(
            !overlaps(&f.physics, closed_center),
            "reopened 914 door still blocks"
        );
    }
}

/// The merged identities.json carries the SCP-914 controller with both interaction colliders
/// (knob id 0, start id 1) targeting the controller script — the activation fix — while the
/// door animation data is present on the same file's door behaviours.
#[test]
fn scp914_interaction_colliders_survive_the_door_animation_merge() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let schema_path = root.join("schema/schema.json");
    let identities_path = root.join("world/identities.json");
    if !schema_path.exists() || !identities_path.exists() {
        eprintln!("skipped: extracted data missing");
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&schema_path).unwrap());
    let templates = Templates::load(&schema, &identities_path).unwrap();
    let controller = templates
        .scene
        .iter()
        .chain(templates.prefabs.values())
        .chain(templates.nested.values())
        .find(|t| t.behaviour_index("Scp914.Scp914Controller").is_some())
        .expect("regenerate identities.json with SCP-914");
    for id in [0u8, 1u8] {
        assert!(
            controller.colliders.iter().any(|c| c.collider_id == id
                && c.target
                    .as_ref()
                    .is_some_and(|t| t.script == "Scp914.Scp914Controller")),
            "SCP-914 interaction collider {id} missing after the merge"
        );
    }
    // The same file still animates doors: the 914 chamber doors carry panel travel.
    let doors_with_anim = templates
        .nested
        .values()
        .filter(|t| {
            t.behaviours
                .iter()
                .any(|b| b.door.as_ref().is_some_and(|d| d.animation.is_some()))
        })
        .count();
    assert!(
        doors_with_anim > 100,
        "only {doors_with_anim} nested doors with animation; door_anim extraction lost"
    );
}

/// Extracted breakable windows spawn with their accumulated (lossy) scale, not their own
/// prefab scale, and their collider group exists in the merged collision world.
#[test]
fn breakable_windows_keep_their_lossy_scale_and_colliders() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/mapgen.json"),
        root.join("world/colliders.json"),
    ];
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data missing");
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = Templates::load(&schema, &paths[1]).unwrap();
    let mapgen = MapGenData::load(&paths[2]).unwrap();
    let facility = MapGenerator::new(&mapgen).unwrap().generate(12345);
    let (objects, _) = map_objects(&facility, &templates);
    let data = ColliderFile::load(&paths[3]).unwrap();
    // Verified lossy scales from the oracle (docs/map-geometry-findings.md): the glass panes
    // whose own prefab scale differs from the accumulated one. 15.0 renamed the panes
    // (B272sa (2)/VTGLASS -> LCZ Breakable Glass); the scales are unchanged.
    let cases: &[(&str, &str, [f32; 3])] = &[
        ("LCZ_372", "LCZ Breakable Glass", [2.1314, 2.0732, 0.1764]),
        ("LCZ_330", "LCZ Breakable Glass", [3.299, 2.3049, 0.0448]),
        (
            "LCZ_Plants",
            "LCZ Breakable Glass",
            [4.8461, 4.7775, 0.0773],
        ),
    ];
    let mut checked = 0;
    for &(prefab, object, want) in cases {
        let Some(o) = objects
            .iter()
            .find(|o| o.source.starts_with(&format!("{prefab}/")) && o.template.object == object)
        else {
            continue; // the room did not spawn on this seed
        };
        for k in 0..3 {
            assert!(
                (o.object.scale[k] - want[k]).abs() < 2e-3,
                "{prefab}/{object}: spawn scale {:?}, want {want:?}",
                o.object.scale
            );
        }
        // The window's colliders are grouped by its net id in the collision world.
        let room = &facility.rooms[o.instance];
        let key = format!("room:{}", room.room);
        let colliders = data.prefabs.get(&key).expect("room colliders");
        assert!(
            colliders
                .iter()
                .any(|c| c.path == o.path && c.identity.as_deref() == Some(o.path.as_str())),
            "{prefab}/{object}: no collider under its identity in the merged data"
        );
        checked += 1;
    }
    assert!(checked > 0, "none of the verified glass rooms spawned");
    eprintln!("{checked} breakable windows keep their lossy scale and colliders");
}

/// The normal map has no seasonal clutter colliders, and the ProBuilder wall colliders are
/// present in the built world (HCZ_939's Architecture walls were the dominant missing set).
#[test]
fn probuilder_walls_present_and_seasonal_colliders_absent() {
    let Some(f) = Fixture::new() else {
        return;
    };
    // Seasonal holders destroyed by ClutterSpawner on a no-holiday map.
    let markers = [
        "SeasonalStaticLit",
        "SeasonalStaticUnlit",
        "Class D Cells Halloween",
        "Class D Cells Christmas",
    ];
    let seasonal = f
        .physics
        .instances()
        .iter()
        .filter(|i| markers.iter().any(|m| i.path.contains(m)))
        .count();
    assert_eq!(seasonal, 0, "{seasonal} seasonal colliders in the world");
    // ProBuilder walls: HCZ_939's Architecture/Wall* colliders exist and are solid.
    let Some(room) = f.facility.rooms.iter().find(|r| r.prefab == "HCZ_939") else {
        eprintln!("skipped: HCZ_939 not on this seed");
        return;
    };
    let walls: Vec<_> = f
        .physics
        .instances()
        .iter()
        .filter(|i| i.path.contains("HCZ_939/Architecture/Wall"))
        .collect();
    assert!(
        walls.len() >= 5,
        "HCZ_939 has {} Architecture wall colliders; ProBuilder reconstruction lost",
        walls.len()
    );
    // A horizontal ray from the room's center hits one of those walls (they are solid).
    let center = add(room.position, [0.0, 1.5, 0.0]);
    let mask = f.physics.layers().mask(&["Default"]);
    let mut hit_walls = 0;
    for k in 0..8 {
        let a = k as f32 * std::f32::consts::FRAC_PI_4;
        let dir = [a.sin(), 0.0, a.cos()];
        if f.physics
            .raycast_all(center, dir, 40.0, Filter::solid(mask))
            .iter()
            .any(|h| {
                f.physics
                    .instance(h.instance)
                    .is_some_and(|i| i.path.contains("HCZ_939/Architecture/Wall"))
            })
        {
            hit_walls += 1;
        }
    }
    assert!(hit_walls > 0, "no ProBuilder wall blocks a ray in HCZ_939");
    eprintln!(
        "{} ProBuilder wall colliders in HCZ_939, {hit_walls}/8 rays hit them; no seasonal colliders",
        walls.len()
    );
}

/// Pickups rest on the restored ProBuilder floors instead of falling through missing geometry:
/// a flashlight dropped above HCZ_939's floor settles on it, and distributed floor pickups all
/// find support within a short fall.
#[test]
fn pickups_rest_on_probuilder_floors() {
    let Some(f) = Fixture::new() else {
        return;
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let items_path = root.join("world/items.json");
    let schema_path = root.join("schema/schema.json");
    if !items_path.exists() {
        eprintln!("skipped: items.json missing");
        return;
    }
    let db = sl_world::ItemDatabase::load(&items_path, &schema_path).unwrap();
    let available = db.available(0);
    let flashlight = available.get(&item::FLASHLIGHT).expect("flashlight item");
    let asset = flashlight
        .pickup
        .as_ref()
        .and_then(|p| p.asset_id)
        .expect("flashlight pickup asset");
    let mut physics = f.physics;
    if physics.dynamics().is_none() {
        eprintln!("skipped: no rigid-body data; regenerate colliders.json");
        return;
    }
    let mask = physics.layers().mask(&["Default"]);
    // Drop above the floor of every spawned room that has ProBuilder architecture (HCZ_939
    // first), plus a few ordinary rooms: the pickup must come to rest on the floor, not fall
    // through the world.
    let mut rooms: Vec<&sl_mapgen::SpawnedRoom> = f
        .facility
        .rooms
        .iter()
        .filter(|r| r.prefab == "HCZ_939")
        .collect();
    rooms.extend(
        f.facility
            .rooms
            .iter()
            .filter(|r| r.prefab != "HCZ_939")
            .take(8),
    );
    let mut rested = 0;
    let mut tried = 0;
    let mut updated = Vec::new();
    for (k, room) in rooms.iter().enumerate() {
        let probe = add(room.position, [0.0, 2.0, 0.0]);
        let Some(floor) = physics.raycast(probe, [0.0, -1.0, 0.0], 6.0, Filter::solid(mask)) else {
            continue;
        };
        let id = 50_000 + k as u32;
        let spawn = add(floor.point, [0.0, 0.5, 0.0]);
        let sim = physics.dynamics_mut().unwrap();
        assert!(sim.spawn(
            id,
            asset,
            Motion::at(spawn, [0.0, 0.0, 0.0, 1.0]),
            Some(flashlight.weight.kg()),
            false,
        ));
        tried += 1;
        // Two seconds of fixed steps: enough to settle half a meter above the floor.
        for _ in 0..120 {
            sim.advance(1.0 / 60.0, &mut updated);
        }
        let motion = sim.motion(id).expect("pickup body");
        assert!(
            motion.position[1] > floor.point[1] - 0.15,
            "{}: pickup fell through the floor to {:?} (floor {:?})",
            room.prefab,
            motion.position,
            floor.point
        );
        if motion.sleeping || motion.velocity[1].abs() < 0.05 {
            rested += 1;
        }
        sim.remove(id);
    }
    assert!(tried > 0, "no room floor found");
    assert!(
        rested * 2 >= tried,
        "only {rested}/{tried} pickups rested on the floor"
    );
    eprintln!("{rested}/{tried} pickups rest on the restored floors");
}

/// The wall panel raycast origins and the door animation data coexist in the merged data:
/// every wallable connector prefab has both its wall panel colliders and (for its door) the
/// animation entry, and the seasonal filtering did not remove any door panel collider.
#[test]
fn merged_data_keeps_every_fixs_extraction() {
    let Some(f) = Fixture::new() else {
        return;
    };
    // 1. Wallable connector: wall_panel colliders + raycast origins.
    assert!(
        !f.data.connector_walls.is_empty(),
        "connector_walls missing; regenerate colliders.json"
    );
    let wall_panels = f
        .data
        .prefabs
        .values()
        .flatten()
        .filter(|c| c.wall_panel.is_some())
        .count();
    assert!(wall_panels >= 2, "wall panel colliders missing");
    // 2. Door animation data on the templates (checked via the registered panels).
    let animated = f
        .doors
        .object_ids()
        .filter(|&id| f.physics.has_group_panels(id))
        .count();
    assert!(animated > 100, "door animation data lost");
    // 3. ProBuilder meshes reconstructed (HCZ_939 walls present in the raw data).
    let probuilder = f
        .data
        .prefabs
        .iter()
        .filter(|(k, _)| k.starts_with("room:"))
        .flat_map(|(_, cs)| cs.iter())
        .filter(|c| c.path.contains("HCZ_939/Architecture/Wall"))
        .count();
    assert!(probuilder >= 5, "ProBuilder wall colliders lost");
    // 4. No seasonal holder colliders remain in the raw data.
    let seasonal = f
        .data
        .prefabs
        .iter()
        .filter(|(k, _)| k.starts_with("room:"))
        .flat_map(|(_, cs)| cs.iter())
        .filter(|c| {
            [
                "SeasonalStaticLit",
                "SeasonalStaticUnlit",
                "Class D Cells Halloween",
                "Class D Cells Christmas",
            ]
            .iter()
            .any(|m| c.path.contains(m))
        })
        .count();
    assert_eq!(seasonal, 0, "{seasonal} seasonal colliders in the data");
    eprintln!(
        "merged data: {animated} animated door groups, {wall_panels} wall panels, \
         {probuilder} HCZ_939 ProBuilder walls, no seasonal colliders"
    );
}
