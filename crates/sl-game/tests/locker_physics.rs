//! Locker and SCP pedestal flaps: `LockerChamber._animator` swings the chamber's door, and its
//! colliders must travel with it - solid where the flap is, out of the way where it was. The
//! server used to leave them at the authored closed pose, so an opened locker still blocked the
//! player and the items behind it. Needs the extracted data (skipped otherwise).

mod locker_fixtures;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use sl_game::collision::{Extras, build_collisions};
use sl_game::door_curves::Playback;
use sl_game::doors::Doors;
use sl_game::locker_curves::ChamberCurves;
use sl_game::lockers::{LockerAnimations, LockerPanel, LockerPanelSet};
use sl_game::map::{apply_spawn_state, map_objects};
use sl_mapgen::{DotNetRandom, MapGenData, MapGenerator, SpawnedStructure};
use sl_net::world::World;
use sl_net::{MirrorServer, ServerConfig};
use sl_physics::data::ColliderFile;
use sl_physics::math::Affine;
use sl_physics::{Filter, PhysicsWorld, Shape};
use sl_proto::templates::DoorCompiledCurves;
use sl_proto::{Schema, Templates};

/// A structure placed by hand, for tests that need a fixed number of copies of one prefab.
fn synthetic(mapgen: &MapGenData, prefab: &str, position: [f32; 3]) -> SpawnedStructure {
    let template = mapgen
        .structures
        .templates
        .iter()
        .find(|t| t.prefab == prefab)
        .unwrap_or_else(|| panic!("{prefab} is not a structure template"));
    SpawnedStructure {
        template: mapgen
            .structures
            .templates
            .iter()
            .position(|t| t.prefab == prefab)
            .expect("the template just found"),
        prefab: prefab.to_owned(),
        asset_id: template.asset_id,
        structure_type: template.structure_type,
        position,
        rotation: [0.0, 0.0, 0.0, 1.0],
        spawnpoint: String::new(),
        deferred_until_door: None,
    }
}

struct Fixture {
    physics: PhysicsWorld,
    /// The map's animated panels, as the collision world was built from them.
    panels: Vec<LockerPanel>,
    /// One animated chamber: its collision group and the prefab it belongs to.
    group: u32,
    label: String,
    mask: u32,
}

impl Fixture {
    fn new() -> Option<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let paths = [
            root.join("schema/schema.json"),
            root.join("world/identities.json"),
            root.join("world/mapgen.json"),
            root.join("world/colliders.json"),
            root.join("world/locker_anim.json"),
        ];
        if !locker_fixtures::available(paths.iter().map(|p| p.as_path())) {
            return None;
        }
        let mapgen = MapGenData::load(&paths[2]).unwrap();
        let facility = MapGenerator::new(&mapgen).unwrap().generate(12345);
        let structures: Vec<SpawnedStructure> =
            sl_mapgen::distribute_structures(&mapgen, &facility, &mut DotNetRandom::new(7))
                .unwrap();
        Self::with(&paths, &mapgen, &facility, structures)
    }

    /// The facility plus exactly these structures, for tests that need known placements of one
    /// prefab rather than whatever the distributor happened to roll.
    fn with_structures(structures: Vec<SpawnedStructure>) -> Option<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let paths = [
            root.join("schema/schema.json"),
            root.join("world/identities.json"),
            root.join("world/mapgen.json"),
            root.join("world/colliders.json"),
            root.join("world/locker_anim.json"),
        ];
        if !locker_fixtures::available(paths.iter().map(|p| p.as_path())) {
            return None;
        }
        let mapgen = MapGenData::load(&paths[2]).unwrap();
        let facility = MapGenerator::new(&mapgen).unwrap().generate(12345);
        Self::with(&paths, &mapgen, &facility, structures)
    }

    fn with(
        paths: &[std::path::PathBuf],
        mapgen: &MapGenData,
        facility: &sl_mapgen::Facility,
        structures: Vec<SpawnedStructure>,
    ) -> Option<Self> {
        let schema = Arc::new(Schema::load(&paths[0]).unwrap());
        let templates = Templates::load(&schema, &paths[1]).unwrap();
        let animations = LockerAnimations::load(&paths[4]).unwrap();
        let panels = LockerPanelSet::build(mapgen, facility, &structures, &animations);
        assert!(
            !panels.panels().is_empty(),
            "no animated locker chamber in the facility"
        );

        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let (mut map, _) = map_objects(facility, &templates);
        let mut clock = 0;
        apply_spawn_state(&schema, &mut map, &mut clock).unwrap();
        let mut doors = Doors::new(schema.clone());
        let mut owners = HashMap::new();
        let mut duplicate_owners: sl_game::collision::DuplicateOwners = HashMap::new();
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
        }
        doors.initialize_airlocks(&mut world, &owners);
        let collider_data = ColliderFile::load(&paths[3]).unwrap();
        let door_panels = doors.panel_motions();
        let (physics, missing) = build_collisions(
            &collider_data,
            facility,
            &owners,
            Extras {
                structures: &structures,
                door_panels: Some(&door_panels),
                duplicate_owners: Some(&duplicate_owners),
                locker_panels: Some(panels.panels()),
                ..Extras::default()
            },
        )
        .unwrap();
        assert!(missing.is_empty(), "{missing:?}");
        let mask = physics.layers().mask(&["Default", "Glass", "Door"]);
        let panels = panels.panels().to_vec();
        // The first animated chamber of the map, with its prefab for the failure messages.
        let first = panels.first().expect("an animated chamber");
        Some(Self {
            physics,
            group: first.group,
            label: first.key.clone(),
            panels,
            mask,
        })
    }

    fn blocks(&self, point: [f32; 3]) -> bool {
        self.blocks_group(self.group, point)
    }

    fn blocks_group(&self, group: u32, point: [f32; 3]) -> bool {
        self.physics
            .overlap_sphere(point, 0.02, Filter::solid(self.mask))
            .iter()
            .any(|o| o.group == group)
    }

    /// A point inside each of the group's colliders right now: the transform origin for boxes
    /// and meshes, the shape's own centre for spheres and capsules (which carry it in world
    /// space, leaving their transform at the origin).
    fn centres(&self) -> Vec<([f32; 3], String)> {
        self.centres_of(self.group)
    }

    fn centres_of(&self, group: u32) -> Vec<([f32; 3], String)> {
        self.physics
            .group_panel_positions(group)
            .into_iter()
            .map(|(index, position, path)| {
                let point = self
                    .physics
                    .instance_interior_point(index)
                    .unwrap_or(position);
                (point, path.to_owned())
            })
            .collect()
    }
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f32>().sqrt()
}

/// Closed: every flap collider is solid at the authored pose. Open: the same colliders are solid
/// where the clip put them and clear the poses they used to occupy - the flap moves, it is never
/// switched off.
#[test]
fn a_closed_flap_blocks_where_the_open_one_does_not() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let closed = f.centres();
    assert!(!closed.is_empty(), "{}: no panel colliders", f.label);
    for (position, path) in &closed {
        assert!(
            f.blocks(*position),
            "{}: {path} is not solid when closed",
            f.label
        );
    }

    f.physics.set_group_progress(f.group, 1.0);
    let open = f.centres();
    for ((closed_position, path), (open_position, _)) in closed.iter().zip(&open) {
        let moved = distance(*closed_position, *open_position);
        assert!(
            moved > 0.1,
            "{}: {path} did not move with the flap ({closed_position:?} -> {open_position:?})",
            f.label
        );
        assert!(
            !f.blocks(*closed_position),
            "{}: {path} still blocks where the closed flap was",
            f.label
        );
        assert!(
            f.blocks(*open_position),
            "{}: {path} is not solid where the open flap is",
            f.label
        );
    }

    // Back to the authored pose: the colliders return with the flap.
    f.physics.set_group_progress(f.group, 0.0);
    for (position, path) in &closed {
        assert!(
            f.blocks(*position),
            "{}: {path} did not return with the closing flap",
            f.label
        );
    }
}

/// In between the endpoints the collider sits between them (the clip is interpolated, not
/// snapped), and the rigid-body world's collider takes the same pose as the query world's.
#[test]
fn the_flap_moves_between_the_endpoints_and_the_rigid_body_follows() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let closed = f.centres();
    f.physics.set_group_progress(f.group, 1.0);
    let open = f.centres();
    f.physics.set_group_progress(f.group, 0.5);
    let middle = f.centres();
    for (i, (middle_position, path)) in middle.iter().enumerate() {
        let total = distance(closed[i].0, open[i].0);
        let travelled = distance(closed[i].0, *middle_position);
        assert!(
            travelled > total * 0.1 && travelled < total * 0.9,
            "{}: {path} jumped from {:.3} m to {:.3} m of a {total:.3} m sweep",
            f.label,
            distance(closed[i].0, *middle_position),
            travelled
        );
    }

    // Rapier's map colliders are posed exactly like the query world's, so a pickup resting on the
    // flap is carried with it instead of floating where the flap used to be.
    let dynamics = f.physics.dynamics().expect("the rigid-body world");
    let rapier = dynamics.group_panel_positions(f.group);
    assert_eq!(rapier.len(), middle.len(), "{}: panel count", f.label);
    for ((position, path), rigid) in middle.iter().zip(&rapier) {
        assert!(
            distance(*position, *rigid) < 1e-3,
            "{}: {path} query {position:?} vs Rapier {rigid:?}",
            f.label
        );
    }
}

/// A ray that crosses the closed flap - along one of the collider's own axes - hits it; once the
/// flap has swung away, the same ray from the same place passes the spot the flap used to cover.
#[test]
fn an_open_flap_does_not_stop_a_line_through_its_closed_pose() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    // The largest panel collider of the group, so a doorway-sized pane rather than a bolt.
    let (index, centre, axes, path) = f
        .physics
        .group_panel_positions(f.group)
        .into_iter()
        .filter_map(|(index, position, path)| {
            let inst = f.physics.instance(index)?;
            let centre = match inst.shape {
                Shape::Sphere { center, .. } => center,
                Shape::Capsule { a, .. } => a,
                _ => position,
            };
            let rotation = sl_physics::math::q_from_affine(&inst.transform);
            let axes = [
                sl_physics::math::q_rotate(rotation, [1.0, 0.0, 0.0]),
                sl_physics::math::q_rotate(rotation, [0.0, 1.0, 0.0]),
                sl_physics::math::q_rotate(rotation, [0.0, 0.0, 1.0]),
            ];
            let volume = (inst.bounds.max[0] - inst.bounds.min[0])
                * (inst.bounds.max[1] - inst.bounds.min[1])
                * (inst.bounds.max[2] - inst.bounds.min[2]);
            Some((volume, index, centre, axes, path.to_owned()))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, index, centre, axes, path)| (index, centre, axes, path))
        .expect("a panel collider");

    // Cast along the collider's thinnest axis (a pane's normal) through its closed centre, from
    // 1.2 m out: the closed flap is met at the centre, the open one has left that spot.
    let axis = axes
        .iter()
        .enumerate()
        .min_by(|(i, _), (j, _)| {
            let extent = |k: usize| {
                (0..3)
                    .map(|r| {
                        f.physics
                            .instance(index)
                            .map_or(1.0, |inst| inst.transform.0[r][k])
                            .powi(2)
                    })
                    .sum::<f32>()
                    .sqrt()
            };
            extent(*i).total_cmp(&extent(*j))
        })
        .map(|(_, axis)| *axis)
        .expect("an axis");
    let origin = [
        centre[0] + axis[0] * 1.2,
        centre[1] + axis[1] * 1.2,
        centre[2] + axis[2] * 1.2,
    ];
    let dir = [-axis[0], -axis[1], -axis[2]];
    let hits = |f: &Fixture| -> bool {
        f.physics
            .raycast_all(origin, dir, 2.4, Filter::solid(f.mask))
            .iter()
            .any(|hit| hit.instance == index && (hit.distance - 1.2).abs() < 0.25)
    };
    assert!(
        hits(&f),
        "{}: a line through the closed centre of {path} does not hit it",
        f.label
    );
    f.physics.set_group_progress(f.group, 1.0);
    assert!(
        !hits(&f),
        "{}: the open flap still occupies its closed pose at {path}",
        f.label
    );
}

/// Two pedestals of one prefab, two places: each copy's glass door swings with its own chamber, so
/// opening one leaves the other's collider solid and where it was. The old `(prefab, chamber)` key
/// gave both copies the first placement's group.
#[test]
fn two_pedestals_of_one_prefab_keep_their_own_flaps() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    if !locker_fixtures::available([root.join("world/mapgen.json").as_path()]) {
        return;
    }
    let mapgen = MapGenData::load(root.join("world/mapgen.json")).unwrap();
    let a = synthetic(
        &mapgen,
        "Scp268PedestalStructure Variant",
        [1000.0, 100.0, 1000.0],
    );
    let b = synthetic(
        &mapgen,
        "Scp268PedestalStructure Variant",
        [1004.0, 100.0, 1000.0],
    );
    let Some(mut f) = Fixture::with_structures(vec![a, b]) else {
        return;
    };
    let key = "structure:Scp268PedestalStructure Variant";
    let mut groups: Vec<(usize, u32)> = Vec::new();
    for panel in &f.panels {
        if panel.key == key {
            let entry = (panel.placement, panel.group);
            if !groups.contains(&entry) {
                groups.push(entry);
            }
        }
    }
    assert_eq!(groups.len(), 2, "{key}: {groups:?}");
    assert_ne!(groups[0].1, groups[1].1, "both pedestals share a group");
    for (_, group) in &groups {
        let centres = f.centres_of(*group);
        assert!(!centres.is_empty(), "{key}: group {group} has no colliders");
        for (point, path) in &centres {
            assert!(
                f.blocks_group(*group, *point),
                "{key}: {path} is not solid when closed"
            );
            assert!(
                distance(*point, [1000.0, 100.0, 1000.0]) < 2.0
                    || distance(*point, [1004.0, 100.0, 1000.0]) < 2.0,
                "{key}: {path} sits at {point:?}, away from both pedestals"
            );
        }
    }
    let (opened, other) = (groups[0].1, groups[1].1);
    let closed = f.centres_of(opened);
    let other_before = f.centres_of(other);
    f.physics.set_group_progress(opened, 1.0);
    for (before, after) in other_before.iter().zip(f.centres_of(other)) {
        assert!(
            distance(before.0, after.0) < 1e-5,
            "opening one pedestal moved the other's {after:?}"
        );
        assert!(
            f.blocks_group(other, after.0),
            "opening one pedestal cleared the other's collider"
        );
    }
    let open = f.centres_of(opened);
    assert!(
        open.iter()
            .zip(&closed)
            .any(|(open, closed)| distance(open.0, closed.0) > 0.1),
        "SCP-268's flap did not move"
    );
    for (point, path) in &closed {
        assert!(
            !f.blocks_group(opened, *point),
            "SCP-268's open glass still blocks its closed pose at {path}"
        );
    }
    // Rapier's copy of the map takes the same pose, so a pickup resting on the flap is carried.
    f.physics.set_group_progress(opened, 0.5);
    let query = f.centres_of(opened);
    let dynamics = f.physics.dynamics().expect("the rigid-body world");
    let rapier = dynamics.group_panel_positions(opened);
    assert_eq!(query.len(), rapier.len(), "panel count");
    for ((point, path), rigid) in query.iter().zip(&rapier) {
        assert!(
            distance(*point, *rigid) < 1e-3,
            "{path}: query {point:?} vs Rapier {rigid:?}"
        );
    }
}

/// The Experimental Weapon Locker's colliders must take exactly the pose the streamed curves give
/// them: the physics world applies one world-space motion per animated path, including the
/// hinged leaves and the glass pane carried by the moving centre door.
#[test]
fn the_experimental_weapon_locker_colliders_follow_the_streamed_curves() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let animation_path = root.join("world/locker_anim.json");
    if !locker_fixtures::available([
        root.join("world/mapgen.json").as_path(),
        animation_path.as_path(),
    ]) {
        return;
    }
    let mapgen = MapGenData::load(root.join("world/mapgen.json")).unwrap();
    let prefab = "Experimental Weapon Locker";
    let structure = synthetic(&mapgen, prefab, [1000.0, 100.0, 1000.0]);
    let Some(mut f) = Fixture::with_structures(vec![structure]) else {
        return;
    };
    let key = format!("structure:{prefab}");
    let group = f
        .panels
        .iter()
        .find(|panel| panel.key == key)
        .map(|panel| panel.group)
        .expect("the EWL chamber has no collision group");
    let doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&animation_path).unwrap()).unwrap();
    let chamber = doc["prefabs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|prefab| prefab["object"] == "Experimental Weapon Locker")
        .unwrap()["chambers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|chamber| chamber["path"] == "GFX")
        .expect("the EWL chamber is missing from locker_anim.json");
    let compiled: DoorCompiledCurves = serde_json::from_value(chamber["compiled_curves"].clone())
        .expect("regenerate locker_anim.json with compiled curves");
    let paths: Vec<String> = chamber["panels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|panel| panel["path"].as_str().unwrap().to_owned())
        .collect();
    let linear: Vec<&str> = paths.iter().map(String::as_str).collect();
    let curves = ChamberCurves::new(&compiled, &linear)
        .expect("the EWL clips must be supported by the native evaluator");
    let world_root = Affine::from_pose([1000.0, 100.0, 1000.0], [0.0, 0.0, 0.0, 1.0]);
    let closed = f.centres_of(group);
    assert!(
        !closed.is_empty(),
        "{key}: no colliders in the chamber group"
    );
    let mut clock = Playback::settled(false);
    for opening in [true, false, true] {
        clock.begin(opening);
        let mut moved_child = false;
        for tick in 1..=384 {
            clock.advance(&compiled, 1.0 / 120.0);
            if ![1, 15, 45, 120, 384].contains(&tick) {
                continue;
            }
            let motions: Vec<_> = curves
                .motions(&clock, world_root)
                .unwrap()
                .into_iter()
                .map(|(path, motion)| (format!("{prefab}/{path}"), motion))
                .collect();
            assert_eq!(motions.len(), paths.len());
            assert!(f.physics.set_group_panel_affines(group, &motions));
            let current = f.centres_of(group);
            assert_eq!(current.len(), closed.len());
            for ((closed_point, path), (point, actual_path)) in closed.iter().zip(&current) {
                assert_eq!(path, actual_path);
                let (_, motion) = motions
                    .iter()
                    .filter(|(animated, _)| {
                        path == animated || path.starts_with(&format!("{animated}/"))
                    })
                    .max_by_key(|(animated, _)| animated.len())
                    .unwrap_or_else(|| panic!("{path}: no motion covers the collider"));
                let expected = motion.point(*closed_point);
                assert!(
                    distance(expected, *point) < 1e-3,
                    "{path}: expected {expected:?}, got {point:?}"
                );
                if !opening && tick == 384 {
                    assert!(
                        distance(*closed_point, *point) < 1e-3,
                        "{path}: did not close"
                    );
                }
                if opening
                    && path.ends_with("/EWL_Innter_Glass_Door")
                    && distance(*closed_point, *point) > 0.01
                {
                    moved_child = true;
                }
            }
        }
        assert!(clock.settled_at_target());
        assert!(
            !opening || moved_child,
            "{key}: no child collider followed a moving parent"
        );
    }
}

/// A gun locker has several animated chambers; opening one must not move the others or put them
/// into one shared group.
#[test]
fn chambers_of_one_locker_have_separate_flaps() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    if !locker_fixtures::available([root.join("world/mapgen.json").as_path()]) {
        return;
    }
    let mapgen = MapGenData::load(root.join("world/mapgen.json")).unwrap();
    let locker = synthetic(&mapgen, "LargeGunLockerStructure", [1000.0, 100.0, 1000.0]);
    let Some(mut f) = Fixture::with_structures(vec![locker]) else {
        return;
    };
    let key = "structure:LargeGunLockerStructure";
    let mut groups: Vec<u32> = f
        .panels
        .iter()
        .filter(|p| p.key == key)
        .map(|p| p.group)
        .collect();
    groups.sort_unstable();
    groups.dedup();
    assert!(groups.len() >= 2, "{key}: chambers share one group");
    for group in &groups {
        assert!(
            !f.centres_of(*group).is_empty(),
            "{key}: group {group} has no colliders"
        );
        for (point, path) in f.centres_of(*group) {
            assert!(
                distance(point, [1000.0, 100.0, 1000.0]) < 4.0,
                "{key}: {path} at {point:?}"
            );
        }
    }
    let opened = groups[0];
    let closed = f.centres_of(opened);
    // Points of the other chambers that are solid before; they must stay solid afterwards.
    let others_solid: Vec<(u32, [f32; 3], String)> = groups[1..]
        .iter()
        .flat_map(|other| {
            f.centres_of(*other)
                .into_iter()
                .filter(|(point, _)| f.blocks_group(*other, *point))
                .map(|(point, path)| (*other, point, path))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        !others_solid.is_empty(),
        "{key}: no other chamber has a solid point to check"
    );
    f.physics.set_group_progress(opened, 1.0);
    for (other, point, path) in &others_solid {
        assert!(
            f.blocks_group(*other, *point),
            "{key}: opening group {opened} cleared {path} of group {other}"
        );
    }
    for (point, path) in &closed {
        assert!(
            !f.blocks_group(opened, *point),
            "{key}: group {opened} still blocks its closed pose at {path}"
        );
    }
}

/// Lockers built into a room are separate placements too: two wall medkits or two medkits in one
/// room must not share a chamber group, and opening one must leave the other solid.
#[test]
fn room_lockers_in_one_room_have_separate_flaps() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let mut by_key: std::collections::HashMap<String, Vec<u32>> = std::collections::HashMap::new();
    for panel in &f.panels {
        if panel.key.starts_with("room:") {
            let groups = by_key.entry(panel.key.clone()).or_default();
            if !groups.contains(&panel.group) {
                groups.push(panel.group);
            }
        }
    }
    let (key, groups) = by_key
        .iter()
        .find(|(_, groups)| groups.len() >= 2)
        .expect("no room in the facility has two animated lockers");
    let groups = groups.clone();
    for group in &groups {
        let centres = f.centres_of(*group);
        assert!(!centres.is_empty(), "{key}: group {group} has no colliders");
    }
    let opened = groups[0];
    let other = groups[1];
    let solid_before: Vec<([f32; 3], String)> = f
        .centres_of(other)
        .into_iter()
        .filter(|(point, _)| f.blocks_group(other, *point))
        .collect();
    f.physics.set_group_progress(opened, 1.0);
    for (point, path) in &solid_before {
        assert!(
            f.blocks_group(other, *point),
            "{key}: opening group {opened} cleared {path} of group {other}"
        );
    }
}
