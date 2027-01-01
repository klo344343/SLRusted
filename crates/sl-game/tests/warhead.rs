//! Alpha Warhead scenarios and controls use the selected version's extracted scene/prefab data.

use std::path::PathBuf;
use std::sync::Arc;

use mirror_proto::NetworkReader;
use sl_game::decontamination::Status;
use sl_game::doors::Doors;
use sl_game::doors::{Interactor, permission};
use sl_game::objects::instantiate;
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::warhead::{self, Config, Event, PanelAction, Panels, Warhead};
use sl_game::waypoints::Waypoints;
use sl_game::zones::{Rooms, zone};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{MirrorServer, ServerConfig};
use sl_proto::{ObjectTemplate, Schema, Templates};

fn fixture() -> Option<(Arc<Schema>, Templates)> {
    let root = data_root();
    let schema_path = root.join("schema/schema.json");
    let identities_path = root.join("world/identities.json");
    if !schema_path.exists() || !identities_path.exists() {
        assert!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref() != Ok("1"),
            "warhead schema and identities are required in strict mode: {}",
            root.display()
        );
        eprintln!("skipped: extracted schema/identity data missing");
        return None;
    }
    let schema = Arc::new(Schema::load(&schema_path).unwrap());
    let templates = Templates::load(&schema, &identities_path).unwrap();
    Some((schema, templates))
}

fn data_root() -> PathBuf {
    std::env::var_os("SLRUSTED_TEST_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data"))
}

fn warhead_template(templates: &Templates) -> &ObjectTemplate {
    templates
        .scene
        .iter()
        .find(|t| t.behaviour_index(warhead::COMPONENT).is_some())
        .expect("regenerate identities.json with the AlphaWarheadController scene object")
}

fn settings(template: &ObjectTemplate, key: &str) -> Vec<(i32, f64)> {
    let b = &template.behaviours[template.behaviour_index(warhead::COMPONENT).unwrap()];
    serde_json::from_value::<Vec<ScenarioValue>>(b.settings[key].clone())
        .expect("warhead scenario data in identities.json")
        .into_iter()
        .map(|s| (s.time, s.additional))
        .collect()
}

#[derive(serde::Deserialize)]
struct ScenarioValue {
    time: i32,
    additional: f64,
}

#[test]
fn countdown_cancel_resume_and_syncvar_wire_match_native_scenarios() {
    let Some((schema, templates)) = fixture() else {
        return;
    };
    let template = warhead_template(&templates);
    let starts = settings(template, "StartScenarios");
    let resumes = settings(template, "ResumeScenarios");
    let behaviour = &template.behaviours[template.behaviour_index(warhead::COMPONENT).unwrap()];
    let default_scenario_id = behaviour.settings["DefaultScenarioId"].as_u64().unwrap() as u8;
    let selected_scenario_id = starts
        .iter()
        .position(|(time, _)| *time <= Config::default().start_duration.abs())
        .map_or(default_scenario_id, |index| index as u8);
    let start_kind = schema.enum_value("WarheadScenarioType", "Start").unwrap() as u8;
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let id = world.spawn(&mut server, instantiate(template), None, 0.0);
    let mut bomb = Warhead::new(id, template, Config::default())
        .expect("regenerate identities.json warhead scenario settings");
    bomb.sync(&schema, &mut world);

    assert!(bomb.start(&schema, &mut world, 100.0, false));
    let total = starts
        .iter()
        .find(|(time, _)| *time <= Config::default().start_duration.abs())
        .map_or_else(
            || {
                starts[usize::from(default_scenario_id)].1
                    + f64::from(starts[usize::from(default_scenario_id)].0)
            },
            |s| s.1 + f64::from(s.0),
        );
    assert!((bomb.remaining(100.0) - total).abs() < 0.01);

    let component = template.behaviour_index(warhead::COMPONENT).unwrap();
    let behaviour = &template.behaviours[component];
    let info_index = behaviour.sync_var_index("Info").unwrap();
    let info = &world.get(id).unwrap().components[component]
        .state()
        .sync_vars
        .get(info_index);
    let mut reader = NetworkReader::new(info);
    assert_eq!(reader.read_f64().unwrap(), 100.0);
    assert_eq!(reader.read_u8().unwrap(), selected_scenario_id);
    assert_eq!(reader.read_u8().unwrap(), start_kind);
    assert_eq!(reader.remaining(), 0);

    const INEVITABLE_TIME: f64 = 10.0;
    assert!(!bomb.cancel(&schema, &mut world, 100.0 + total - INEVITABLE_TIME));
    assert!(bomb.cancel(&schema, &mut world, 110.0));
    assert!(!bomb.start(&schema, &mut world, 149.9, false));
    assert!(bomb.start(&schema, &mut world, 150.0, false));
    let native_resume_floor =
        (total - INEVITABLE_TIME).min(f64::from(Config::default().start_duration)) as i32;
    let resume = resumes
        .iter()
        .filter(|(seconds, _)| *seconds >= native_resume_floor)
        .min_by_key(|(seconds, _)| *seconds)
        .unwrap();
    assert!((bomb.remaining(150.0) - (f64::from(resume.0) + resume.1)).abs() < 0.01);
}

#[test]
fn pb1_start_duration_uses_first_eligible_scenario_and_reload_keeps_it() {
    let Some((schema, templates)) = fixture() else {
        return;
    };
    let mut template = warhead_template(&templates).clone();
    let index = template.behaviour_index(warhead::COMPONENT).unwrap();
    template.behaviours[index].settings.insert(
        "StartScenarios".into(),
        serde_json::json!([
            {"time": 120, "additional": 1.0},
            {"time": 90, "additional": 2.0},
            {"time": 70, "additional": 3.0}
        ]),
    );
    template.behaviours[index]
        .settings
        .insert("DefaultScenarioId".into(), serde_json::json!(0));
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let id = world.spawn(&mut server, instantiate(&template), None, 0.0);
    let config = Config {
        start_duration: -95,
        ..Config::default()
    };
    let mut bomb = Warhead::new(id, &template, config.clone()).unwrap();
    bomb.reload_config(Config {
        start_duration: 120,
        ..config.clone()
    });
    assert!(bomb.start(&schema, &mut world, 100.0, false));
    assert_eq!(bomb.remaining(100.0), 92.0);
    let info_index = template.behaviours[index].sync_var_index("Info").unwrap();
    let info = &world.get(id).unwrap().components[index]
        .state()
        .sync_vars
        .get(info_index);
    let mut reader = NetworkReader::new(info);
    assert_eq!(reader.read_f64().unwrap(), 100.0);
    assert_eq!(reader.read_u8().unwrap(), 1);
    assert_eq!(reader.read_u8().unwrap(), 0);
    assert_eq!(reader.remaining(), 0);

    assert!(bomb.cancel(&schema, &mut world, 110.0));
    let resume_duration = bomb.remaining(0.0);
    bomb.reload_config(Config {
        start_duration: 70,
        ..config.clone()
    });
    assert_eq!(bomb.remaining(0.0), resume_duration);
    assert!(bomb.start(&schema, &mut world, 150.0, false));
    assert_eq!(bomb.remaining(150.0), resume_duration);

    let fallback = Warhead::new(
        id,
        &template,
        Config {
            start_duration: 60,
            ..config
        },
    )
    .unwrap();
    assert_eq!(fallback.remaining(0.0), 121.0);
}

#[test]
fn deadman_switch_uses_extracted_scenario_duration_and_locks_controller() {
    let Some((schema, templates)) = fixture() else {
        return;
    };
    let template = warhead_template(&templates);
    let behaviour = &template.behaviours[template.behaviour_index(warhead::COMPONENT).unwrap()];
    let scenario_value = behaviour
        .settings
        .get("DeadmanSwitchScenario")
        .expect("regenerate identities.json with DeadmanSwitchScenario");
    let scenario: ScenarioValue = serde_json::from_value(scenario_value.clone()).unwrap();
    let duration = f64::from(scenario.time) + scenario.additional;
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let id = world.spawn(&mut server, instantiate(template), None, 0.0);
    let mut bomb = Warhead::new(id, template, Config::default()).unwrap();
    assert!(bomb.start_deadman(&schema, &mut world, 100.0));
    assert!(bomb.update(&schema, &mut world, 100.0, None).iter().any(|event| {
        matches!(event, Event::Subtitle(message) if mirror_proto::unpack(message).unwrap().1.last() == Some(&warhead::DEADMAN_ANNOUNCEMENT))
    }), "DMS uses its own announcer subtitle");
    assert!(bomb.locked);
    assert!((bomb.remaining(100.0) - duration).abs() < 0.01);

    let component = template.behaviour_index(warhead::COMPONENT).unwrap();
    let info_index = template.behaviours[component]
        .sync_var_index("Info")
        .unwrap();
    let mut reader = NetworkReader::new(
        world.get(id).unwrap().components[component]
            .state()
            .sync_vars
            .get(info_index),
    );
    assert_eq!(reader.read_f64().unwrap(), 100.0);
    assert_eq!(reader.read_u8().unwrap(), 0);
    assert_eq!(
        reader.read_u8().unwrap(),
        schema
            .enum_value("WarheadScenarioType", "DeadmanSwitch")
            .unwrap() as u8
    );
}

#[test]
fn session_deadman_activation_heals_scps_and_updates_active_state() {
    let root = data_root();
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/roles.json",
    ]
    .map(|p| root.join(p));
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted DMS/session data missing");
        return;
    }
    let schema = Arc::new(Schema::load(&paths[0]).unwrap());
    let templates = Templates::load(&schema, &paths[1]).unwrap();
    let warhead_template = warhead_template(&templates);
    assert!(
        warhead_template.behaviours[warhead_template
            .behaviour_index(warhead::COMPONENT)
            .unwrap()]
        .settings
        .contains_key("DeadmanSwitchScenario"),
        "regenerate identities.json with DeadmanSwitchScenario"
    );
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
    let mut rng = rand::thread_rng();
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let id = world.spawn(&mut server, instantiate(warhead_template), None, 0.0);
    let waypoints = Waypoints::from_net_ids(vec![(1, facility.rooms[0].position)]);
    let config = SessionConfig {
        dms_activation_time: 0.0,
        ..SessionConfig::default()
    };
    let mut session = Session::new(
        config,
        schema.clone(),
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        waypoints,
        None,
        4,
    );
    assert!(session.set_warhead(id, warhead_template, Config::default(), &mut world));
    let mut players = Players::new(
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap(),
        "dms-session-test".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    assert!(session.force_start(&mut world, 0.0));
    session.set_role(
        sl_net::world::HOST_CONNECTION,
        role::SCP_173,
        &players,
        &mut world,
        &mut server,
        1.0,
        &mut rng,
    );
    let before = session.health(sl_net::world::HOST_CONNECTION).unwrap();
    session.set_deadman_force_countdown(true);
    assert_eq!(
        session
            .update_deadman(&players, &mut world, &mut server, 100.0, 0.1)
            .len(),
        1
    );
    let after = session.health(sl_net::world::HOST_CONNECTION).unwrap();
    assert!(session.deadman_sequence_active());
    assert!(session.warhead().unwrap().locked);
    assert_eq!(after.health, before.health);
    // A player joining after activation receives the current sequence state.
    server.on_connected(1, 100.0);
    players
        .on_add_player(&mut world, &mut server, 1, 100.0)
        .unwrap()
        .unwrap();
    session.on_player_added(1);
    session.sync_deadman_to(1, &mut server, 100.1);
    server.broadcast(100.1, |_| vec![]);
    let mut received = false;
    while let Some(tx) = server.poll_transmit() {
        if tx.conn != 1 {
            continue;
        }
        for msg in mirror_proto::unbatch(&tx.data).unwrap().1 {
            let (id, bytes) = mirror_proto::unpack(msg).unwrap();
            if id == mirror_proto::message_id("DeadmanSwitch+DeadMansSequenceActiveMessage") {
                assert_eq!(bytes, [1]);
                received = true;
            }
        }
    }
    assert!(received, "late join must receive active DMS state");
}

#[test]
fn countdown_opens_doors_then_shuts_blast_doors_and_detonates_once() {
    let Some((schema, templates)) = fixture() else {
        return;
    };
    let template = warhead_template(&templates);
    let starts = settings(template, "StartScenarios");
    let scenario = starts
        .iter()
        .find(|(time, _)| *time == Config::default().start_duration)
        .unwrap();
    let duration = f64::from(scenario.0) + scenario.1;
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let id = world.spawn(&mut server, instantiate(template), None, 0.0);
    let mut bomb = Warhead::new(id, template, Config::default()).unwrap();
    assert!(bomb.start(&schema, &mut world, 100.0, false));
    assert!(
        !bomb
            .update(&schema, &mut world, 100.1, None)
            .contains(&Event::OpenDoors)
    );
    assert!(
        !bomb
            .update(&schema, &mut world, 100.0 + scenario.1, None)
            .contains(&Event::OpenDoors)
    );
    assert!(
        bomb.update(&schema, &mut world, 100.0 + scenario.1 + 0.01, None)
            .contains(&Event::OpenDoors)
    );
    assert!(
        bomb.update(&schema, &mut world, 100.0 + duration - 1.9, None)
            .contains(&Event::CloseBlastDoors)
    );
    let final_events = bomb.update(&schema, &mut world, 100.0 + duration, None);
    assert!(final_events.contains(&Event::Detonate));
    assert!(bomb.detonated());
    assert!(
        !bomb
            .update(&schema, &mut world, 101.0 + duration, None)
            .contains(&Event::Detonate)
    );
}

#[test]
fn actual_nukesite_and_activation_panels_enforce_range_and_permission() {
    let Some((schema, templates)) = fixture() else {
        return;
    };
    let internal = templates
        .nested
        .values()
        .find(|t| t.behaviour_index(warhead::INTERNAL_PANEL).is_some())
        .expect("regenerate identities.json with the Nuke Panel prefab");
    let activation = templates
        .nested
        .values()
        .find(|t| t.behaviour_index(warhead::ACTIVATION_PANEL).is_some())
        .expect("regenerate identities.json with the surface activation panel prefab");
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let internal_id = world.spawn(&mut server, instantiate(internal), None, 0.0);
    let activation_id = world.spawn(&mut server, instantiate(activation), None, 0.0);
    let mut panels = Panels::default();
    let rotation = [0.0, 0.0, 0.0, 1.0];
    assert!(panels.add(internal_id, internal, [0.0; 3], rotation, 0.0));
    assert!(panels.add(activation_id, activation, [0.0; 3], rotation, 0.0));

    let collider_point = |template: &ObjectTemplate, script: &str, collider: u8| {
        template
            .colliders
            .iter()
            .find(|c| {
                c.collider_id == collider && c.target.as_ref().is_some_and(|t| t.script == script)
            })
            .expect("actual panel collider in extracted identities")
            .point
    };
    const LEVER_COLLIDER: u8 = 2;
    let lever = collider_point(internal, warhead::INTERNAL_PANEL, LEVER_COLLIDER);
    let player = |position, permissions| Interactor {
        position,
        alive: true,
        permissions,
        bypass: false,
    };
    assert_eq!(
        panels.interact(
            internal_id,
            LEVER_COLLIDER,
            player(lever, permission::ALPHA_WARHEAD),
            &schema,
            &mut world,
            &mut server,
            1.5,
        ),
        PanelAction::LeverToggled {
            panel: internal_id,
            enabled: true
        }
    );
    let settings = &activation.behaviours[activation
        .behaviour_index(warhead::ACTIVATION_PANEL)
        .unwrap()]
    .settings;
    let scanner = settings["_keycardColliderId"].as_u64().unwrap() as u8;
    let activator = settings["_activatorColliderId"].as_u64().unwrap() as u8;
    let scan_point = collider_point(activation, warhead::ACTIVATION_PANEL, scanner);
    let activate_point = collider_point(activation, warhead::ACTIVATION_PANEL, activator);

    let (action, feedback) = panels.interact_with_feedback(
        activation_id,
        scanner,
        player(scan_point, 0),
        &schema,
        &mut world,
        &mut server,
        2.0,
    );
    assert_eq!(action, PanelAction::None);
    assert!(feedback.is_some_and(
        |feedback| !feedback.success && feedback.required == permission::ALPHA_WARHEAD
    ));
    let (_, feedback) = panels.interact_with_feedback(
        activation_id,
        scanner,
        player(scan_point, 0),
        &schema,
        &mut world,
        &mut server,
        2.1,
    );
    assert!(
        feedback.is_none(),
        "the denial cooldown suppresses repeated feedback"
    );
    let (action, feedback) = panels.interact_with_feedback(
        activation_id,
        scanner,
        player(scan_point, permission::ALPHA_WARHEAD),
        &schema,
        &mut world,
        &mut server,
        4.0,
    );
    assert_eq!(
        action,
        PanelAction::Unlocked {
            panel: activation_id
        }
    );
    assert!(
        feedback.is_some_and(
            |feedback| feedback.success && feedback.required == permission::ALPHA_WARHEAD
        )
    );
    let (second_action, _) = panels.interact_with_feedback(
        activation_id,
        scanner,
        player(scan_point, permission::ALPHA_WARHEAD),
        &schema,
        &mut world,
        &mut server,
        4.5,
    );
    assert_eq!(
        second_action,
        PanelAction::None,
        "an already-unlocked panel does not unlock twice"
    );
    assert_eq!(
        panels.interact(
            activation_id,
            activator,
            player([1000.0; 3], permission::ALPHA_WARHEAD),
            &schema,
            &mut world,
            &mut server,
            5.0,
        ),
        PanelAction::None
    );
    assert_eq!(
        panels.interact(
            activation_id,
            activator,
            player(activate_point, permission::ALPHA_WARHEAD),
            &schema,
            &mut world,
            &mut server,
            6.0,
        ),
        PanelAction::Start
    );
}

#[test]
fn detonation_kills_underground_and_surface_elevator_players_but_not_surface_player() {
    let root = data_root();
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/roles.json",
    ]
    .map(|p| root.join(p));
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted warhead/map data missing");
        return;
    }
    let schema = Arc::new(Schema::load(&paths[0]).unwrap());
    let templates = Templates::load(&schema, &paths[1]).unwrap();
    let warhead_template = warhead_template(&templates);
    let decon_template = templates
        .scene
        .iter()
        .find(|t| {
            t.behaviour_index("LightContainmentZoneDecontamination.DecontaminationController")
                .is_some()
        })
        .expect("regenerate identities.json with the decontamination controller");
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
    let underground = facility
        .rooms
        .iter()
        .find(|r| r.zone == zone::HEAVY_CONTAINMENT)
        .expect("generated facility needs HCZ");
    let surface_rooms: Vec<_> = facility
        .rooms
        .iter()
        .filter(|r| r.zone == zone::SURFACE)
        .collect();
    let elevator_room = surface_rooms
        .first()
        .expect("generated facility needs surface");
    // Extend the extracted one-room Surface grid with a second valid cell for the survivor.
    let mut rooms_facility = facility.clone();
    let mut survivor_room = (*elevator_room).clone();
    survivor_room.position[0] += 30.0;
    let surface_position = survivor_room.position;
    rooms_facility.rooms.push(survivor_room);
    let rooms = Rooms::new(&rooms_facility);
    assert_eq!(rooms.zone_at(surface_position, None), zone::SURFACE);

    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let warhead_id = world.spawn(&mut server, instantiate(warhead_template), None, 0.0);
    let decon_id = world.spawn(&mut server, instantiate(decon_template), None, 0.0);
    let waypoints = {
        let mut waypoints = Waypoints::from_net_ids(vec![
            (1, underground.position),
            (2, surface_position),
            (3, elevator_room.position),
        ]);
        waypoints.set_movable(
            4,
            elevator_room.position,
            [0.0, 0.0, 0.0, 1.0],
            [0.0; 3],
            [8.0; 3],
        );
        assert!(!waypoints.inside_elevator(surface_position));
        waypoints
    };
    let mut rng = rand::thread_rng();
    let mut session = Session::new(
        SessionConfig::default(),
        schema.clone(),
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        waypoints,
        None,
        20,
    );
    session.set_rooms(rooms);
    assert!(session.set_warhead(warhead_id, warhead_template, Config::default(), &mut world));
    assert!(session.set_decontamination(decon_id, decon_template));

    let mut players = Players::new(
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap(),
        "warhead-test-salt".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    for conn in [1, 2, 3] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
    }
    session.force_start(&mut world, 0.0);
    for (conn, r, point) in [
        (1, role::CLASS_D, underground.position),
        (2, role::SCIENTIST, surface_position),
        (3, role::CLASS_D, elevator_room.position),
    ] {
        session.set_role(conn, r, &players, &mut world, &mut server, 1.0, &mut rng);
        assert!(session.teleport(conn, point, &mut server, 1.0,));
    }
    assert!(session.role(2).unwrap().is_alive());
    let mut doors = Doors::new(schema);
    assert!(session.start_warhead(&mut world, 100.0));
    let duration = settings(warhead_template, "StartScenarios")
        .iter()
        .find(|(time, _)| *time == Config::default().start_duration)
        .map(|(time, additional)| f64::from(*time) + additional)
        .unwrap();
    let detonation_time = 100.0 + duration;
    session.update_map(&mut world, &mut doors, detonation_time);
    session.update(&players, &mut world, &mut server, &[], detonation_time);

    assert!(!session.role(1).unwrap().is_alive());
    assert!(session.role(2).unwrap().is_alive());
    assert!(!session.role(3).unwrap().is_alive());
    assert_eq!(session.warhead().unwrap().kills(), Some(2));
    assert_eq!(
        session.decontamination().unwrap().status(),
        Status::Disabled
    );
    session.update_map(&mut world, &mut doors, detonation_time + 1.0);
    session.update(
        &players,
        &mut world,
        &mut server,
        &[],
        detonation_time + 1.0,
    );
    assert_eq!(session.warhead().unwrap().kills(), Some(2));
}
