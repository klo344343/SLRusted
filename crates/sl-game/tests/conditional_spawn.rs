//! Authored PB2 Surface conditional spawn integration.
use rand::{SeedableRng, rngs::StdRng};
use sl_game::{
    collision::{Extras, build_collisions},
    doors::Doors,
    elevators::{ElevatorData, Elevators, Sequence},
    geometry::{length, sub},
    map::{apply_spawn_state, map_objects},
    player::{PlayerConfig, PlayerFactory},
    players::Players,
    respawn::Wave,
    roles::role,
    session::{Session, SessionConfig},
    spawnpoints::{HumanRoleData, RoleSpawnpoints},
    waypoints::Waypoints,
    zones::Rooms,
};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::{MirrorServer, ServerConfig, world::World};
use sl_physics::data::ColliderFile;
use sl_proto::{Schema, Templates};
use std::{path::PathBuf, sync::Arc};

struct Fixture {
    session: Session,
    world: World,
    server: MirrorServer,
    doors: Doors,
    players: Players,
    rng: StdRng,
}

impl Fixture {
    fn new(with_conditions: bool) -> Option<Self> {
        let Some(base) = std::env::var_os("SLRUSTED_CONDITIONAL_BASE").map(PathBuf::from) else {
            eprintln!("SKIP: conditional fixture base not pinned");
            return None;
        };
        let overlay = PathBuf::from(
            std::env::var_os("SLRUSTED_CONDITIONAL_OVERLAY")
                .expect("pin exact additive Surface overlay"),
        );
        let schema = Arc::new(Schema::load(&base.join("schema/schema.json")).unwrap());
        let templates = Templates::load(&schema, &base.join("world/identities.json")).unwrap();
        let facility =
            MapGenerator::new(&MapGenData::load(base.join("world/mapgen.json")).unwrap())
                .unwrap()
                .generate(12345);
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let (mut map, _) = map_objects(&facility, &templates);
        let mut clock = 0;
        apply_spawn_state(&schema, &mut map, &mut clock).unwrap();
        let mut doors = Doors::new(schema.clone());
        let mut elevators =
            Elevators::new(ElevatorData::load(&overlay.join("world/elevators.json")).unwrap());
        let mut anchors = Vec::new();
        let mut owners = std::collections::HashMap::new();
        for o in map {
            let (t, p, r) = (o.template.clone(), o.world_position, o.world_rotation);
            let id = world.spawn(&mut server, o.object, None, 0.0);
            owners.insert((o.instance, o.path), id);
            doors.add(id, &t, p, r);
            elevators.add_door(id, &t, p, r);
            if t.net_id_waypoint {
                anchors.push((id, p));
            }
        }
        let mut waypoints = Waypoints::from_net_ids(anchors);
        let mut rng = StdRng::seed_from_u64(7);
        let warnings =
            elevators.spawn_chambers(&schema, &templates, &mut world, &mut server, &mut rng, 0.0);
        assert!(warnings.is_empty(), "{warnings:?}");
        elevators.update(&mut world, &mut doors, &mut waypoints, 0.0);
        for group in 14..=18 {
            assert_eq!(elevators.destination(group), Some(0));
        }
        let collider_data = ColliderFile::load(&base.join("world/colliders.json")).unwrap();
        let (physics, missing) = build_collisions(
            &collider_data,
            &facility,
            &owners,
            Extras {
                chambers: &elevators.chamber_prefabs(),
                ..Extras::default()
            },
        )
        .unwrap();
        assert!(missing.is_empty(), "{missing:?}");
        let mut roles: Vec<HumanRoleData> =
            serde_json::from_slice(&std::fs::read(overlay.join("world/roles.json")).unwrap())
                .unwrap();
        if !with_conditions {
            for r in &mut roles {
                if let Some(handler) = &mut r.spawnpoint_handler {
                    handler.conditional_spawnpoints.clear();
                }
            }
        }
        let mut session = Session::new(
            SessionConfig::default(),
            schema.clone(),
            RoleSpawnpoints::new(&roles, &facility, &mut rng),
            waypoints,
            None,
            20,
        );
        session.set_rooms(Rooms::new(&facility));
        session.set_elevators(elevators);
        session.set_physics(physics, &world);
        session.sync_doors(doors.open_states(&world));
        let mut players = Players::new(
            PlayerFactory::new(schema, &templates, PlayerConfig::default(), 0).unwrap(),
            "conditional-test".into(),
        );
        players.spawn_host(&mut world, &mut server, 0.0).unwrap();
        for conn in [1, 2] {
            server.on_connected(conn, 0.0);
            world.on_ready(&mut server, conn, 0.0);
            players
                .on_add_player(&mut world, &mut server, conn, 0.0)
                .unwrap()
                .unwrap();
            session.on_player_added(conn);
            session.set_role(
                conn,
                role::SPECTATOR,
                &players,
                &mut world,
                &mut server,
                0.0,
                &mut rng,
            );
        }
        Some(Self {
            session,
            world,
            server,
            doors,
            players,
            rng,
        })
    }

    fn spawn(&mut self, conn: i32, wave: Wave, now: f64) {
        let ready = [(conn, format!("test-{conn}"))];
        assert_eq!(
            self.session.force_spawn_wave_with_doors(
                wave,
                &self.players,
                &mut self.world,
                &mut self.server,
                &ready,
                now,
                Some(&mut self.doors)
            ),
            1
        );
    }

    fn selected(&self) -> Vec<i32> {
        (14..=18)
            .filter(|&g| self.session.elevators().destination(g) == Some(1))
            .collect()
    }
    fn near_chamber(&self, group: i32, conn: i32) -> bool {
        let idx = self.session.elevators().chamber_index(group).unwrap();
        let (_, pos) = self.session.elevators().chamber(idx).unwrap();
        length(sub(self.session.role(conn).unwrap().position, pos)) < 5.0
    }

    fn step(&mut self, now: f64, dt: f64) {
        self.session
            .update_map_with_simulation(&mut self.world, &mut self.doors, now, dt as f32);
        self.session.update_owner_with_doors_and_los(
            &self.players,
            &mut self.world,
            &mut self.server,
            &[(1, "a".into()), (2, "b".into())],
            &mut self.doors,
            None,
            now,
            now,
            dt,
        );
    }
}

#[test]
fn pb2_miniwave_reuses_owned_elevator_and_shared_grid() {
    let Some(mut f) = Fixture::new(true) else {
        return;
    };
    f.spawn(1, Wave::NtfMini, 1.0);
    let groups = f.selected();
    assert_eq!(groups.len(), 1, "one sequence launch");
    assert!(
        f.near_chamber(groups[0], 1),
        "role spawned at the staging chamber"
    );
    f.spawn(2, Wave::NtfMini, 1.1);
    assert_eq!(f.selected(), groups, "same faction reuses owned chamber");
    assert!(f.near_chamber(groups[0], 2));
    assert_ne!(
        f.session.role(1).unwrap().position,
        f.session.role(2).unwrap().position,
        "shared cursor"
    );
    let group = groups[0];
    let mut now = 1.1;
    // Map movement and owner lifecycle run in the same order as production.
    for _ in 0..300 {
        now += 0.1;
        f.step(now, 0.0);
        if f.session
            .elevators()
            .states()
            .contains(&(group, Sequence::Ready, 1))
        {
            break;
        }
    }
    assert!(
        f.session
            .elevators()
            .states()
            .contains(&(group, Sequence::Ready, 1))
    );
    assert!(f.near_chamber(group, 1));
    assert!(f.near_chamber(group, 2));
    // Both occupants leave the arrival chamber through a normal server move.
    for conn in [1, 2] {
        let p = f.session.role(conn).unwrap().position;
        assert!(
            f.session
                .teleport(conn, [p[0] + 15.0, p[1], p[2]], &mut f.server, now)
        );
    }
    f.step(now + 0.1, 0.0);
    assert_eq!(
        f.session.elevators().destination(group),
        Some(0),
        "empty arrival returns to staging"
    );
}

#[test]
fn pb2_conditional_no_data_keeps_standard_wave_route() {
    let Some(mut f) = Fixture::new(false) else {
        return;
    };
    f.spawn(1, Wave::NtfMini, 1.0);
    assert!(
        f.selected().is_empty(),
        "old pack must not launch synthesized elevator"
    );
}

#[test]
fn pb2_all_busy_hold_does_not_mutate_existing_elevator_route() {
    let Some(mut f) = Fixture::new(true) else {
        return;
    };
    // Ordinary operator sends all five staging chambers toward arrival.
    for group in 14..=18 {
        f.session
            .set_elevator_destination(group, 1, false, &mut f.world);
    }
    f.spawn(1, Wave::NtfMini, 1.0);
    assert_eq!(
        f.selected(),
        [14, 15, 16, 17, 18],
        "HOLD: don't force-reset any chamber before stock ordering is witnessed"
    );
}

#[test]
fn pb2_escape_uses_same_conditional_elevator_route() {
    let Some(mut f) = Fixture::new(true) else {
        return;
    };
    // Establish wall-clock/send clocks before the escape tick.
    f.step(0.0, 0.0);
    // Establish a real civilian life, then move to the ordinary escape zone.
    f.session.set_role(
        1,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        0.0,
        &mut f.rng,
    );
    assert!(
        f.session
            .teleport(1, [-22.08, 296.0, -71.8], &mut f.server, 11.0)
    );
    f.step(11.0, 0.0);
    assert_eq!(f.session.role(1).unwrap().role, role::CHAOS_CONSCRIPT);
    let groups = f.selected();
    assert_eq!(groups.len(), 1);
    assert!(f.near_chamber(groups[0], 1));
}
