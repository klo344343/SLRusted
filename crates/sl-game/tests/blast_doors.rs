//! The surface gates' blast doors (`BlastDoor`): the shutdown used to only flip the networked
//! `IsOpen` bool, so the client's animator shut the leaves while the server kept the authored
//! colliders in place. Two seconds before the detonation the warhead has to move the
//! server-side leaves shut; between rounds they spawn open and their pockets must not leave an
//! invisible wall. Needs the extracted data (skipped otherwise).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use sl_game::collision::{Extras, build_collisions};
use sl_game::doors::Doors;
use sl_game::map::{apply_spawn_state, map_objects};
use sl_game::objects::instantiate;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::warhead::{self, Config};
use sl_game::waypoints::Waypoints;
use sl_mapgen::{Facility, MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{MirrorServer, ServerConfig};
use sl_physics::data::ColliderFile;
use sl_physics::{Filter, PhysicsWorld};
use sl_proto::{ObjectTemplate, Templates};

/// A leaf's authored (closed) box center and its travel to the open pose.
type Leaf = ([f32; 3], [f32; 3]);

/// A spawned blast door: its net id, the template and the `BlastDoor` component's `_isOpen`.
struct Blast {
    net_id: u32,
    template: ObjectTemplate,
    component: usize,
    sync_var: usize,
    position: [f32; 3],
    rotation: [f32; 4],
}

struct Fixture {
    schema: Arc<sl_proto::Schema>,
    templates: Templates,
    facility: Facility,
    server: MirrorServer,
    world: World,
    doors: Doors,
    physics: PhysicsWorld,
    blast: Vec<Blast>,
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
        // 15.0: blast gates live in the Christmas surface variant (the normal
        // surface is the ArtPass room without them).
        let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
            .unwrap()
            .with_holiday(sl_mapgen::Holiday::Christmas)
            .generate(12345);
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let (mut map, _) = map_objects(&facility, &templates);
        let mut clock = 0;
        apply_spawn_state(&schema, &mut map, &mut clock).unwrap();
        let mut doors = Doors::new(schema.clone());
        let mut owners = HashMap::new();
        let mut duplicate_owners: sl_game::collision::DuplicateOwners = HashMap::new();
        let mut source_owners = sl_game::collision::SourceOwners::new();
        let mut blast = Vec::new();
        for o in map {
            let (t, p, r) = (o.template.clone(), o.world_position, o.world_rotation);
            let net_id = world.spawn(&mut server, o.object, None, 0.0);
            if let Some(source) = o.source_key {
                source_owners.insert((o.instance, source), net_id);
            }
            duplicate_owners
                .entry((o.instance, o.path.clone()))
                .or_default()
                .push((net_id, p));
            owners.insert((o.instance, o.path.clone()), net_id);
            doors.add(net_id, &t, p, r);
            doors.set_object_path(net_id, o.path.clone());
            for (i, b) in t.behaviours.iter().enumerate() {
                // Only the identity that owns the component (an ancestor identity lists it
                // below its own root too, under a path with a slash).
                if b.blast.is_some() && !b.path.contains('/') {
                    let sync_var = b.sync_var_index("_isOpen").expect("BlastDoor._isOpen");
                    blast.push(Blast {
                        net_id,
                        template: t.clone(),
                        component: i,
                        sync_var,
                        position: p,
                        rotation: r,
                    });
                }
            }
        }
        doors.initialize_airlocks(&mut world, &owners);
        let collider_data = ColliderFile::load(&paths[3]).unwrap();
        // With the corresponding extracts, remove nearest-position candidates so the two
        // same-name blast doors can be grouped correctly only by their source IDs.
        let exact = !source_owners.is_empty()
            && collider_data
                .prefabs
                .values()
                .flatten()
                .any(|c| c.identity_source.is_some());
        let panels = doors.panel_motions();
        let (physics, missing) = build_collisions(
            &collider_data,
            &facility,
            &owners,
            Extras {
                door_panels: Some(&panels),
                duplicate_owners: (!exact).then_some(&duplicate_owners),
                source_owners: exact.then_some(&source_owners),
                ..Extras::default()
            },
        )
        .unwrap();
        assert!(missing.is_empty(), "{missing:?}");
        let mut fixture = Self {
            schema,
            templates,
            facility,
            server,
            world,
            doors,
            physics,
            blast,
        };
        // `main.rs` applies the doors' states right after the collision world loads: the blast
        // doors spawn open, so their leaves start in their pockets.
        fixture.apply();
        Some(fixture)
    }

    /// Apply every blast door's physics state to the collision world.
    fn apply(&mut self) {
        for id in self.ids() {
            let state = self.doors.physics_state(&self.world, id);
            self.physics.set_group_enabled(id, state.enabled);
            self.physics.set_group_trigger(id, state.trigger);
            self.physics.set_group_progress(id, state.progress);
        }
    }

    fn ids(&self) -> Vec<u32> {
        self.doors.blast_doors().into_iter().map(|b| b.0).collect()
    }

    /// Advance the blast doors and apply their state to the collision world.
    fn step(&mut self, frames: u32, dt: f32) {
        for _ in 0..frames {
            self.doors.update(&mut self.world, dt);
            self.apply();
        }
    }

    fn progress(&self, id: u32) -> f32 {
        self.doors
            .blast_doors()
            .into_iter()
            .find(|b| b.0 == id)
            .map(|b| b.2)
            .expect("blast door")
    }

    fn sync_var_open(&self, blast: &Blast) -> bool {
        let object = self.world.get(blast.net_id).expect("blast door object");
        let raw = object.components[blast.component]
            .state()
            .sync_vars
            .get(blast.sync_var);
        raw.first().copied().is_some_and(|v| v != 0)
    }

    /// Each animated leaf's authored (closed) box center and its travel to the open pose.
    /// Only meaningful while the leaves sit at the open pose (progress 1).
    fn closed_centers(&self, id: u32) -> Vec<Leaf> {
        let panels = self.doors.panel_motions();
        let panels = panels.get(&id).cloned().unwrap_or_default();
        self.physics
            .group_panel_positions(id)
            .into_iter()
            .map(|(_, pos, path)| {
                let delta = panels
                    .iter()
                    .find(|(p, _, _)| p == path)
                    .map(|(_, d, _)| *d)
                    .unwrap_or_else(|| panic!("no extracted travel for {path}"));
                (
                    [pos[0] - delta[0], pos[1] - delta[1], pos[2] - delta[2]],
                    delta,
                )
            })
            .collect()
    }
}

fn mask(physics: &PhysicsWorld) -> u32 {
    physics.layers().mask(&["Door", "Glass", "Default"])
}

fn blocks_point(physics: &PhysicsWorld, id: u32, point: [f32; 3]) -> bool {
    physics
        .overlap_sphere(point, 0.05, Filter::solid(mask(physics)))
        .iter()
        .any(|o| o.group == id)
}

fn blocks_ray(physics: &PhysicsWorld, id: u32, from: [f32; 3], dir: [f32; 3], max: f32) -> bool {
    physics
        .raycast_all(from, dir, max, Filter::solid(mask(physics)))
        .iter()
        .any(|h| h.group == id)
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalized(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    [v[0] / len, v[1] / len, v[2] / len]
}

/// The point between the two closed leaves: the middle of the gate's opening.
fn doorway(gate: &[Leaf]) -> Option<[f32; 3]> {
    if gate.is_empty() {
        return None;
    }
    let n = gate.len() as f32;
    Some([
        gate.iter().map(|(c, _)| c[0]).sum::<f32>() / n,
        gate.iter().map(|(c, _)| c[1]).sum::<f32>() / n,
        gate.iter().map(|(c, _)| c[2]).sum::<f32>() / n,
    ])
}

/// The surface gates spawn with `_isOpen = true`: the leaves are in their pockets, and neither
/// the doorway nor either leaf's authored closed pose may be covered by the door's own
/// colliders (the "open door leaves an invisible wall" regression).
#[test]
fn blast_doors_spawn_open_and_leave_the_gate_clear() {
    let Some(f) = Fixture::new() else {
        return;
    };
    let states = f.doors.blast_doors();
    assert!(
        !states.is_empty(),
        "no blast doors in the facility; regenerate identities.json with the `blast` animation"
    );
    for &(id, open, progress) in &states {
        assert!(open, "blast door {id} spawns open");
        assert!(
            (progress - 1.0).abs() < 1e-4,
            "blast door {id} starts in its pocket"
        );
        assert!(
            f.physics.has_group_panels(id),
            "blast door {id} panels registered"
        );
        assert!(
            !f.physics.group_trigger(id),
            "blast door {id} is never a trigger (BlastDoor has no collider phase)"
        );
        assert!((f.physics.group_progress(id) - 1.0).abs() < 1e-4);
        let gate = f.closed_centers(id);
        // Each leaf carries two box colliders, so four entries: the two leaves.
        assert!(gate.len() >= 2, "blast door {id} has no leaves registered");
        let middle = doorway(&gate).unwrap();
        assert!(
            !blocks_point(&f.physics, id, middle),
            "blast door {id}: the open leaves still cover the closed doorway"
        );
        for (closed, _) in &gate {
            assert!(
                !blocks_point(&f.physics, id, *closed),
                "blast door {id}: an open leaf still covers its closed pose at {closed:?}"
            );
        }
        // Walk through the gate: a ray across the doorway (perpendicular to the leaves' travel)
        // must pass while the gate is open.
        let travel = normalized(gate[0].1);
        let through = normalized(cross([0.0, 1.0, 0.0], travel));
        let from = [
            middle[0] - through[0] * 2.0,
            middle[1] - through[1] * 2.0,
            middle[2] - through[2] * 2.0,
        ];
        assert!(
            !blocks_ray(&f.physics, id, from, through, 4.0),
            "blast door {id}: an open gate still blocks passage"
        );
    }
}

/// The warhead's shutdown reaches the map: two seconds before the detonation the session shuts
/// every blast door (the `_isOpen` SyncVar drives the clients) and the server's leaves slide
/// shut over the clip's length, ending solid across the whole gate.
#[test]
fn session_shuts_blast_doors_before_detonation_and_they_block() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    if f.blast.is_empty() {
        eprintln!("skipped: no blast doors extracted");
        return;
    }
    let warhead_template = f
        .templates
        .scene
        .iter()
        .find(|t| t.behaviour_index(warhead::COMPONENT).is_some())
        .expect("regenerate identities.json with the AlphaWarheadController scene object")
        .clone();
    let roles: Vec<HumanRoleData> = serde_json::from_str(
        &std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/roles.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let mut rng = rand::thread_rng();
    let mut session = Session::new(
        SessionConfig::default(),
        f.schema.clone(),
        RoleSpawnpoints::new(&roles, &f.facility, &mut rng),
        Waypoints::from_net_ids(vec![(1, f.facility.rooms[0].position)]),
        None,
        4,
    );
    let warhead_id = f
        .world
        .spawn(&mut f.server, instantiate(&warhead_template), None, 0.0);
    assert!(session.set_warhead(
        warhead_id,
        &warhead_template,
        Config::default(),
        &mut f.world
    ));
    for blast in &f.blast {
        session.add_warhead_object(
            blast.net_id,
            &blast.template,
            blast.position,
            blast.rotation,
            0.0,
        );
    }
    assert!(session.force_start(&mut f.world, 0.0));

    // The gate is open and passable before the countdown.
    let gates: Vec<(u32, Vec<Leaf>)> = f
        .ids()
        .into_iter()
        .map(|id| (id, f.closed_centers(id)))
        .collect();
    for (id, gate) in &gates {
        assert!(!blocks_point(&f.physics, *id, doorway(gate).unwrap()));
    }
    for blast in &f.blast {
        assert!(
            f.sync_var_open(blast),
            "blast door {} starts open",
            blast.net_id
        );
    }

    assert!(session.start_warhead(&mut f.world, 100.0));
    assert!(session.force_warhead_time(&mut f.world, 100.1, 1.9));
    // `AlphaWarheadController.ServerUpdateDetonationTime`: remaining < 2 s shuts the doors once.
    session.update_map(&mut f.world, &mut f.doors, 100.2);

    for blast in &f.blast {
        assert!(
            !f.sync_var_open(blast),
            "blast door {}: the client-facing _isOpen SyncVar stays true",
            blast.net_id
        );
    }
    for &(id, open, _) in &f.doors.blast_doors() {
        assert!(!open, "blast door {id} was not told to shut");
    }

    // The leaves start moving; they stay solid the whole way (no trigger phase).
    f.step(1, 0.02);
    for (id, _) in &gates {
        let progress = f.progress(*id);
        assert!(
            progress > 0.98 && progress < 1.0,
            "blast door {id}: one frame after the shutdown, progress {progress}"
        );
        assert!(
            !f.physics.group_trigger(*id),
            "shutting blast door {id} stays solid"
        );
    }
    f.step(54, 0.02);
    for (id, _) in &gates {
        assert!(
            (f.physics.group_progress(*id) - f.progress(*id)).abs() < 1e-4,
            "blast door {id}: physics progress follows the animation"
        );
    }

    // Fully shut (the closing clip is ~2.18 s): both leaves cover the doorway and block it.
    f.step(200, 0.02);
    for (id, gate) in &gates {
        assert!(
            f.progress(*id) < 1e-4,
            "blast door {id} did not finish closing"
        );
        assert_eq!(f.physics.group_progress(*id), 0.0);
        let middle = doorway(gate).unwrap();
        assert!(
            blocks_point(&f.physics, *id, middle),
            "closed blast door {id} does not block its doorway"
        );
        let travel = normalized(gate[0].1);
        let through = normalized(cross([0.0, 1.0, 0.0], travel));
        let from = [
            middle[0] - through[0] * 2.0,
            middle[1] - through[1] * 2.0,
            middle[2] - through[2] * 2.0,
        ];
        assert!(
            blocks_ray(&f.physics, *id, from, through, 4.0),
            "closed blast door {id} lets a player walk through the gate"
        );
    }
}

/// The animator's bool is a target: flipping it mid-travel reverses the leaves, and the pose
/// only depends on elapsed time, not tick rate.
#[test]
fn blast_door_travel_reverses_and_is_tick_rate_independent() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let Some(&(id, _, _)) = f.doors.blast_doors().first() else {
        return;
    };
    // Close for about half the closing clip, then open again: the leaves go back to the pockets.
    f.doors.close_blast_doors();
    f.step(55, 0.02);
    let half = f.progress(id);
    assert!(
        (0.4..0.6).contains(&half),
        "halfway through the close, progress {half}"
    );
    assert!(
        !f.physics.group_trigger(id),
        "a closing blast door is solid"
    );

    f.doors.set_blast_doors_open(true);
    f.step(5, 0.02);
    assert!(
        f.progress(id) > half,
        "opening must reverse the leaves, not keep closing"
    );
    f.step(20, 0.02);
    assert!(
        (f.progress(id) - 1.0).abs() < 1e-4,
        "fully open after the opening clip"
    );
    let gate = f.closed_centers(id);
    assert!(!blocks_point(&f.physics, id, doorway(&gate).unwrap()));

    // Same elapsed time at any tick rate reaches the same pose.
    let mut poses = Vec::new();
    for &hz in &[24.0f32, 60.0, 120.0] {
        f.doors.set_blast_doors_open(true);
        f.step((hz * 3.0) as u32, 1.0 / hz);
        f.doors.close_blast_doors();
        f.step(hz as u32, 1.0 / hz);
        poses.push(f.progress(id));
    }
    let spread = poses.iter().fold(f32::MIN, |a, &b| a.max(b))
        - poses.iter().fold(f32::MAX, |a, &b| a.min(b));
    assert!(spread < 0.02, "tick rates reach different poses: {poses:?}");
}

/// A round restart reopens the gates through the same API: `set_blast_doors_open(true)` slides
/// the leaves back into their pockets (0.22 s) and the doorway is clear again, so the next round
/// does not inherit a shut gate from the last detonation.
#[test]
fn blast_doors_reopen_after_a_round_restart() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let states = f.doors.blast_doors();
    assert!(!states.is_empty(), "no blast doors in the facility");
    for &(id, open, _) in &states {
        assert!(open);
        let gate = f.closed_centers(id);
        let middle = doorway(&gate).unwrap();
        let travel = normalized(gate[0].1);
        let through = normalized(cross([0.0, 1.0, 0.0], travel));
        let from = [
            middle[0] - through[0] * 2.0,
            middle[1] - through[1] * 2.0,
            middle[2] - through[2] * 2.0,
        ];

        f.doors.close_blast_doors();
        f.step(130, 0.02);
        assert!(f.progress(id) < 1e-4, "blast door {id} shut");
        assert!(
            blocks_point(&f.physics, id, middle),
            "blast door {id}: the shut leaves leave the doorway clear"
        );
        assert!(
            blocks_ray(&f.physics, id, from, through, 4.0),
            "blast door {id}: the shut leaves do not block passage"
        );

        f.doors.set_blast_doors_open(true);
        f.step(20, 0.02);
        assert!(
            (f.progress(id) - 1.0).abs() < 1e-4,
            "blast door {id} reopened"
        );
        assert!(
            !blocks_point(&f.physics, id, middle),
            "blast door {id}: the reopened leaves still cover the doorway"
        );
        assert!(
            !blocks_ray(&f.physics, id, from, through, 4.0),
            "blast door {id}: the reopened gate still blocks passage"
        );
    }
}
