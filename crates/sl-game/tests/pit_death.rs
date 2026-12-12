use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use sl_game::collision::build_collisions;
use sl_game::damage::{DamageHandler, KILL, Outcome, Ragdolls, translation};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::admin::admin_flag;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawn_protect::SpawnProtection;
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::Waypoints;
use sl_mapgen::{Facility, MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};
use sl_physics::PhysicsWorld;
use sl_physics::data::{ColliderFile, WorldBuilder};

const PLAYER: ConnectionId = 1;
const PIT: [f32; 3] = [0.0, 4.0, 0.0];
const DECOY: [f32; 3] = [8.0, 4.0, 0.0];
const CLEAR: [f32; 3] = [-8.0, 4.0, 0.0];
const PIT_DEATH: &str = "PitDeath";
const ROTATION: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

fn data_dir() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../data"))
}

fn test_physics() -> PhysicsWorld {
    let collider = |path, center, size, trigger, pit_killer| {
        json!({
            "path": path, "layer": 0, "trigger": trigger, "pit_killer": pit_killer,
            "matrix": [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            "shape": "box", "center": center, "size": size
        })
    };
    let data: ColliderFile = serde_json::from_value(json!({
        "layers": ["Default", "Player"],
        "collision_matrix": [3, 3],
        "meshes": [], "terrains": [],
        "prefabs": { "room:fixture": [
            collider("Trigger", PIT, [3.0, 2.0, 3.0], true, true),
            collider("Pit Killer", DECOY, [3.0, 2.0, 3.0], true, false),
            collider("Floor", [0.0, -0.5, 0.0], [12.0, 1.0, 12.0], false, false),
        ]}
    }))
    .unwrap();
    let mut builder = WorldBuilder::new(&data);
    assert!(
        builder
            .add_prefab("room:fixture", [0.0; 3], ROTATION, 1, |_| 0)
            .unwrap()
    );
    builder.build()
}

#[test]
fn old_collider_exports_are_readable_and_report_missing_pit_metadata() {
    let old = json!({
        "layers": [], "collision_matrix": [], "meshes": [], "terrains": [],
        "prefabs": { "room:old": [{
            "path": "Old trigger", "layer": 0, "trigger": true,
            "matrix": [1.0,0.0,0.0,0.0,0.0,1.0,0.0,0.0,0.0,0.0,1.0,0.0],
            "shape": "box", "center": [0.0,0.0,0.0], "size": [1.0,1.0,1.0]
        }]}
    });
    let data: ColliderFile = serde_json::from_value(old).unwrap();
    assert!(!data.has_pit_killer_metadata());
}

struct TestData {
    schema: Arc<sl_proto::Schema>,
    templates: sl_proto::Templates,
    roles: Vec<HumanRoleData>,
}

impl TestData {
    fn load() -> Option<Self> {
        let paths = [
            "schema/schema.json",
            "world/identities.json",
            "world/roles.json",
        ]
        .map(|path| data_dir().join(path));
        if paths.iter().any(|path| !path.exists()) {
            eprintln!("skipped: extracted player data missing");
            return None;
        }
        let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
        Some(Self {
            templates: sl_proto::Templates::load(&schema, &paths[1]).unwrap(),
            roles: serde_json::from_slice(&std::fs::read(&paths[2]).unwrap()).unwrap(),
            schema,
        })
    }

    fn round(&self, physics: PhysicsWorld) -> (Session, Players) {
        let factory = PlayerFactory::new(
            self.schema.clone(),
            &self.templates,
            PlayerConfig::default(),
            0,
        )
        .unwrap();
        let mut session = Session::new(
            SessionConfig {
                spawn_protect: SpawnProtection {
                    enabled: true,
                    prevent_all: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            self.schema.clone(),
            RoleSpawnpoints::new(&self.roles, &Facility::default(), &mut rand::thread_rng()),
            Waypoints::default(),
            None,
            20,
        );
        session.set_physics(physics, &World::new());
        session.set_ragdolls(Ragdolls::new(&self.roles, &self.templates));
        (session, Players::new(factory, "pit-test".into()))
    }
}

struct Fixture {
    session: Session,
    players: Players,
    world: World,
    server: MirrorServer,
    now: f64,
    simulation: f64,
}

impl Fixture {
    fn new(data: &TestData, physics: PhysicsWorld) -> Self {
        let (session, players) = data.round(physics);
        let mut fixture = Self {
            session,
            players,
            world: World::new(),
            server: MirrorServer::new(ServerConfig::default()),
            now: 0.0,
            simulation: 0.0,
        };
        fixture.server.on_connected(PLAYER, 0.0);
        fixture.spawn();
        fixture
    }

    fn spawn(&mut self) {
        self.players
            .spawn_host(&mut self.world, &mut self.server, self.now)
            .unwrap();
        self.add_player();
    }

    fn add_player(&mut self) {
        self.players
            .on_add_player(&mut self.world, &mut self.server, PLAYER, self.now)
            .unwrap()
            .unwrap();
        self.session.on_player_added(PLAYER);
        self.role(role::CLASS_D);
        self.teleport(CLEAR);
    }

    fn role(&mut self, role: i8) {
        self.session.set_role(
            PLAYER,
            role,
            &self.players,
            &mut self.world,
            &mut self.server,
            self.now,
            &mut rand::thread_rng(),
        );
    }

    fn teleport(&mut self, position: [f32; 3]) {
        assert!(
            self.session
                .teleport(PLAYER, position, &mut self.server, self.now)
        );
    }

    fn step(&mut self, wall_dt: f64, simulation_dt: f64) {
        self.now += wall_dt;
        self.simulation += simulation_dt;
        self.session.update_with_simulation(
            &self.players,
            &mut self.world,
            &mut self.server,
            &[],
            self.now,
            self.simulation,
            simulation_dt,
        );
    }

    fn freeze(&mut self) {
        self.session
            .set_gravity(PLAYER, [0.0; 3], &self.players, &mut self.server, self.now);
    }

    fn flag(&mut self, flag: u8, value: bool) {
        self.session.set_admin_flag(
            PLAYER,
            flag,
            value,
            &self.players,
            &mut self.server,
            self.now,
        );
    }

    fn pending(&self) -> bool {
        self.session.effect_intensity(PLAYER, PIT_DEATH) != 0
    }

    fn alive(&self) -> bool {
        self.session.health(PLAYER).is_some()
    }
}

#[test]
fn falling_into_a_pit_enables_the_effect_and_crushes_on_landing() {
    let Some(data) = TestData::load() else { return };
    let mut f = Fixture::new(&data, test_physics());
    f.step(1.0, 0.0);
    f.teleport([0.0, 8.0, 0.0]);
    let dt = 1.0 / 60.0;
    for _ in 0..60 {
        f.step(dt, dt);
        if f.pending() {
            break;
        }
    }
    assert!(
        f.pending() && f.alive(),
        "the falling motor entered the trigger before landing"
    );
    let activated = f.simulation;
    let (outcome, _) = f.session.deal_damage(
        PLAYER,
        DamageHandler::universal(10.0, translation::FALLDOWN),
        None,
        &f.players,
        &mut f.world,
        &mut f.server,
        f.now,
    );
    assert!(matches!(outcome, Outcome::Nothing));
    f.session
        .enable_effect(PLAYER, "SpawnProtected", 5.0, &f.players, &mut f.world);
    assert_ne!(f.session.effect_intensity(PLAYER, "SpawnProtected"), 0);
    for _ in 0..60 {
        f.step(dt, dt);
        if !f.alive() {
            break;
        }
    }
    assert!(!f.alive() && !f.pending());
    assert!(
        f.simulation - activated < 1.2,
        "landing killed before the fallback"
    );
    assert_eq!(f.session.role(PLAYER).unwrap().role, role::SPECTATOR);
    assert_eq!(f.session.ragdoll_ids().len(), 1);
    let body = f.world.get(f.session.ragdoll_ids()[0]).unwrap();
    let bytes = body.components[0].state().sync_vars.get(0);
    let mut reader = mirror_proto::NetworkReader::new(bytes);
    assert_eq!(reader.read_u8().unwrap(), role::CLASS_D as u8);
    reader.read_string().unwrap();
    let mut expected = mirror_proto::NetworkWriter::new();
    DamageHandler::universal(KILL, translation::CRUSHED).write_handler(&mut expected, [0.0; 3]);
    assert_eq!(
        reader.read_bytes(expected.as_bytes().len()).unwrap(),
        expected.as_bytes()
    );
    f.step(2.0, 2.0);
    assert_eq!(f.session.ragdoll_ids().len(), 1);
}

#[test]
fn teleports_use_the_destination_and_pending_death_uses_simulation_time() {
    let Some(data) = TestData::load() else { return };
    let mut f = Fixture::new(&data, test_physics());
    f.freeze();
    f.step(1.0, 0.0);
    f.teleport(DECOY);
    f.step(2.0, 2.0);
    assert!(
        f.alive() && !f.pending(),
        "a teleport across a pit and into an ordinary trigger is safe"
    );
    f.teleport(PIT);
    f.step(0.0, 0.0);
    assert!(f.pending());
    f.step(1.0, 1.0);
    assert!(f.alive());
    f.teleport(CLEAR);
    f.step(9.0, 0.125);
    assert!(
        f.pending() && f.alive(),
        "leaving the pit keeps the effect and wall time cannot kill"
    );
    f.step(0.125, 0.125);
    assert!(
        !f.alive(),
        "crossing the simulated fallback delay kills in midair"
    );
}

#[test]
fn ignored_entries_and_role_changes_do_not_arm_a_new_death() {
    let Some(data) = TestData::load() else { return };
    let mut f = Fixture::new(&data, test_physics());
    f.freeze();
    f.teleport(PIT);
    f.step(0.5, 0.5);
    f.step(1.0, 1.0);
    assert!(
        f.alive() && !f.pending(),
        "an entry before the role reaches one second stays ignored"
    );
    for flag in [admin_flag::GOD_MODE, admin_flag::NOCLIP] {
        f.teleport(CLEAR);
        f.step(0.125, 0.125);
        f.flag(flag, true);
        f.teleport(PIT);
        f.step(0.125, 0.125);
        f.flag(flag, false);
        f.step(0.125, 0.125);
        assert!(
            f.alive() && !f.pending(),
            "a privileged entry stays ignored until re-entry"
        );
    }
    f.teleport(CLEAR);
    f.step(0.125, 0.125);
    f.teleport(PIT);
    f.step(0.125, 0.125);
    assert!(f.pending());
    f.flag(admin_flag::GOD_MODE, true);
    f.step(0.125, 0.125);
    assert!(
        f.alive() && !f.pending(),
        "god mode also cancels a pending PitDeath"
    );
    f.flag(admin_flag::GOD_MODE, false);
    f.teleport(CLEAR);
    f.step(0.125, 0.125);
    f.teleport(PIT);
    f.step(0.125, 0.125);
    assert!(f.pending());
    f.role(role::SCIENTIST);
    f.teleport(CLEAR);
    f.step(2.0, 2.0);
    assert!(f.alive() && !f.pending());
    assert_eq!(f.session.role(PLAYER).unwrap().role, role::SCIENTIST);
}

#[test]
fn disconnect_and_scene_reload_discard_pending_death() {
    let Some(data) = TestData::load() else { return };
    let mut f = Fixture::new(&data, test_physics());
    f.freeze();
    f.step(1.0, 0.0);
    f.teleport(PIT);
    f.step(0.125, 0.125);
    assert!(f.pending());
    let old = f.players.get(PLAYER).unwrap();
    f.session.on_disconnected(PLAYER, Some(old.net_id));
    f.players
        .on_disconnected(&mut f.world, &mut f.server, PLAYER, f.now);
    f.server.on_disconnected(PLAYER);
    f.server.on_connected(PLAYER, f.now);
    f.add_player();
    f.freeze();
    f.step(2.0, 2.0);
    assert!(f.alive() && !f.pending());
    f.teleport(PIT);
    f.step(0.125, 0.125);
    assert!(f.pending(), "reused connection detects a fresh entry");

    f.server.begin_scene_reload(f.now);
    f.world.clear_scene();
    (f.session, f.players) = data.round(test_physics());
    f.session.note_round_restarted();
    f.server.finish_scene_reload(f.now);
    f.spawn();
    f.freeze();
    f.step(2.0, 2.0);
    assert!(f.alive() && !f.pending());
    f.teleport(PIT);
    f.step(0.125, 0.125);
    assert!(
        f.pending(),
        "the freshly built world still has its pit zones"
    );
}

#[test]
fn extracted_facility_places_pit_killers_and_the_motor_activates_one() {
    let paths = ["world/mapgen.json", "world/colliders.json"].map(|file| data_dir().join(file));
    if paths.iter().any(|path| !path.exists()) {
        eprintln!("skipped: extracted map data missing");
        return;
    }
    let Some(test_data) = TestData::load() else {
        return;
    };
    let data = ColliderFile::load(&paths[1]).unwrap();
    let expected = data
        .prefabs
        .values()
        .flatten()
        .filter(|c| c.pit_killer)
        .count();
    assert_eq!(
        expected, 177,
        "regenerate data/world/colliders.json for 15.0"
    );
    let map = MapGenData::load(&paths[0]).unwrap();
    let facility = MapGenerator::new(&map).unwrap().generate(12345);
    let (physics, _) =
        build_collisions(&data, &facility, &Default::default(), Default::default()).unwrap();
    let mask = physics
        .layers()
        .colliding_with(physics.layers().index("Player").unwrap());
    let mut positions = Vec::new();
    for (index, inst) in physics.instances().iter().enumerate() {
        if let Some(id) = inst.pit_killer {
            assert!(inst.trigger);
            let point = physics.instance_interior_point(index).unwrap();
            assert!(
                physics
                    .pit_killer_contacts(point, 0.25, 1.0, mask)
                    .contains(&id),
                "{}",
                inst.path
            );
            if inst.path.contains("Pit Killer") {
                positions.push(point);
            }
        }
    }
    // 15.0 moved the elevator-shaft pit killers (no GateA_Elevator hierarchy
    // anymore); any placed pit killer works for the motor activation below.
    assert!(!positions.is_empty(), "no pit killer positions placed");
    let mut f = Fixture::new(&test_data, physics);
    f.freeze();
    f.step(2.0, 0.0);
    f.teleport(positions[0]);
    f.step(0.125, 0.125);
    assert!(f.pending() || !f.alive());
    f.step(2.0, 2.0);
    assert!(!f.alive());
}
