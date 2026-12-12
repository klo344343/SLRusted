//! The LCZ decontamination over a generated facility: the announcements reach the zone, the
//! evacuation opens its checkpoints, the end locks the zone and its elevators and melts whoever
//! stayed inside; turning it off lifts all of that. Needs the extracted data (skipped otherwise).

use std::path::Path;
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use mirror_proto::{Message, NetworkWriter, message_id, unbatch, unpack};
use serde::Deserialize;
use sl_game::decontamination::{self, Decontamination, Status};
use sl_game::doors::{Doors, lock};
use sl_game::elevators::{ElevatorData, Elevators, group};
use sl_game::map::{apply_spawn_state, map_objects};
use sl_game::objects::instantiate;
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::scp079::{Cameras, Params, switch_state};
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::subroutines::SubroutineMessage;
use sl_game::waypoints::Waypoints;
use sl_game::zones::{Rooms, zone};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::{NetObject, World};
use sl_net::{ConnectionId, MirrorServer, ServerConfig};
use sl_proto::ObjectTemplate;

#[derive(Deserialize)]
struct DecontaminationTrace {
    game_version: String,
    samples: Vec<DecontaminationSample>,
}

#[derive(Deserialize)]
struct DecontaminationSample {
    step: String,
    network_time: f64,
    round_timer: i16,
    round_start: f64,
    time_offset: f32,
    effective_time: Option<f64>,
    is_decontaminating: Option<bool>,
    initial_syncvars_base64: String,
    delta_syncvars_base64: String,
}

#[test]
fn decontamination_syncvars_match_original_toggle_sequence() {
    compare_decontamination_trace("round52-reference/decontamination-v1.json", 8, false);
}

#[test]
fn decontamination_syncvars_match_original_enabled_start() {
    compare_decontamination_trace(
        "round52-reference/decontamination-enabled-v1.json",
        6,
        false,
    );
}

#[test]
fn decontamination_resume_crossed_boundaries_matches_original() {
    compare_decontamination_trace(
        "round53-reference/decontamination-boundaries-v1.json",
        2,
        true,
    );
}

fn compare_decontamination_trace(trace_file: &str, expected_commands: usize, boundaries: bool) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("research").join(trace_file),
    ];
    if paths.iter().any(|path| !path.exists()) {
        eprintln!("skipped: decontamination oracle or extracted assets missing");
        return;
    }
    let schema = sl_proto::Schema::load(&paths[0]).unwrap();
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let trace: DecontaminationTrace =
        serde_json::from_slice(&std::fs::read(&paths[2]).unwrap()).unwrap();
    assert_eq!(trace.game_version, "14.2.9");
    let template = templates
        .scene
        .iter()
        .find(|t| t.behaviour_index(decontamination::COMPONENT).is_some())
        .unwrap();
    let component = template
        .behaviour_index(decontamination::COMPONENT)
        .unwrap();
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let net = world.spawn(&mut server, instantiate(template), None, 0.0);
    let mut controller = Decontamination::new(net, template).unwrap();
    let mut clock = None;
    let mut delta_checks = 0;
    let mut joined = false;
    let mut previous_time = None;
    let mut finish_frame = None;
    let connection = 1;
    for sample in trace.samples {
        let initial = STANDARD.decode(sample.initial_syncvars_base64).unwrap();
        let wire_start = f64::from_le_bytes(initial[..8].try_into().unwrap());
        world.get_mut(net).unwrap().components[component]
            .state_mut()
            .sync_vars
            .clear_dirty();
        let command = if sample.step.starts_with("disable") && !sample.step.contains("after_") {
            Some(Status::Disabled)
        } else if sample.step.ends_with("_command") && sample.step.contains("enable")
            || sample.step == "enable_after_force"
            || sample.step == "enabled_command_after_boundaries"
        {
            Some(Status::None)
        } else if sample.step == "force_command" {
            Some(Status::Forced)
        } else {
            None
        };
        if let Some(status) = command {
            controller.set_status(&schema, &mut world, status);
        } else {
            // The capture observes the first frame after the clock write; exercise the Rust
            // guard at the native clock's actual start instant, then preserve it across toggles.
            let now = if matches!(
                sample.step.as_str(),
                "first_enable_after_update" | "round_started_enabled"
            ) {
                assert!(sample.round_start > 0.0 && sample.round_start <= sample.network_time);
                // Use the bits captured on the wire, avoiding decimal JSON rounding.
                clock = Some(wire_start);
                wire_start
            } else {
                sample.network_time
            };
            controller.ensure_started(&schema, &mut world, now, sample.round_timer == -1);
        }
        if boundaries {
            let now = sample.network_time;
            if sample.time_offset != controller.time_offset() {
                controller.set_time_offset(&schema, &mut world, sample.time_offset, now);
            }
            if sample.step.contains("_after_") && sample.step.starts_with("disabled")
                || sample.step.starts_with("enabled_frame_")
            {
                let dt = previous_time.map_or(0.0, |previous: f64| (now - previous) as f32);
                let events = controller.update_with_delta(&schema, &mut world, now, dt);
                assert!(
                    events
                        .iter()
                        .all(|event| !matches!(event, decontamination::Event::Announce { .. }))
                );
                if sample.step.starts_with("disabled") {
                    assert!(
                        events.is_empty(),
                        "{} advanced the disabled controller",
                        sample.step
                    );
                }
                if events.contains(&decontamination::Event::Finish) {
                    assert!(finish_frame.replace(sample.step.clone()).is_none());
                }
            }
            if let Some(elapsed) = controller.elapsed(now) {
                assert!((sample.effective_time.unwrap() - elapsed).abs() < 1e-5);
            }
            assert_eq!(
                controller.is_decontaminating(),
                sample.is_decontaminating.unwrap(),
                "{} server state",
                sample.step
            );
            previous_time = Some(now);
        }
        if let Some(start) = clock {
            assert_eq!(
                wire_start, start,
                "{} changed the native start",
                sample.step
            );
        }
        let state = &world.get(net).unwrap().components[component]
            .state()
            .sync_vars;
        let mut writer = mirror_proto::NetworkWriter::new();
        state.serialize(&mut writer, true);
        assert_eq!(
            writer.as_bytes(),
            initial,
            "{} initial SyncVars",
            sample.step
        );
        if command.is_some() {
            // Native samples on the same thread immediately after each command, so the
            // override is dirty regardless of how the preceding broadcast was scheduled.
            writer.clear();
            state.serialize(&mut writer, false);
            assert_eq!(
                writer.as_bytes(),
                STANDARD.decode(sample.delta_syncvars_base64).unwrap(),
                "{} delta SyncVars",
                sample.step
            );
            delta_checks += 1;
            if sample.step == "enable_1_command" {
                let interval = world.get(net).unwrap().components[component]
                    .state()
                    .sync_interval;
                let messages = world.entity_states(connection, sample.network_time + interval);
                assert!(messages.iter().any(|message| matches!(message,
                    Message::EntityState { net_id, payload } if *net_id == net && payload.ends_with(writer.as_bytes())
                )), "the existing observer should receive the override delta, sent {messages:?}");
            }
        }
        if matches!(
            sample.step.as_str(),
            "disable_1_command" | "enable_1_after_update"
        ) {
            if joined {
                world.on_disconnected(&mut server, connection, sample.network_time);
                server.on_disconnected(connection);
            }
            server.on_connected(connection, sample.network_time);
            world
                .add_player(
                    &mut server,
                    connection,
                    NetObject::new(0, 99, vec![]),
                    sample.network_time,
                )
                .unwrap();
            let payload = sent_controller_spawn(&mut server, sample.network_time, net);
            assert!(payload.ends_with(&initial), "{} join snapshot", sample.step);
            joined = true;
        }
    }
    assert!(clock.is_some());
    if boundaries {
        assert_eq!(finish_frame.as_deref(), Some("enabled_frame_7"));
    } else {
        assert!(joined);
    }
    assert_eq!(delta_checks, expected_commands);
}

fn sent_controller_spawn(server: &mut MirrorServer, now: f64, net_id: u32) -> Vec<u8> {
    server.broadcast(now, |_| Vec::new());
    while let Some(tx) = server.poll_transmit() {
        for packet in unbatch(&tx.data).unwrap().1 {
            if let Some(Message::Spawn(spawn)) = Message::decode(packet).unwrap()
                && spawn.net_id == net_id
            {
                return spawn.payload.unwrap();
            }
        }
    }
    panic!("the joining player never received the controller's spawn");
}

/// The connections that got a `SubtitleMessage` since the last call.
fn subtitled(server: &mut MirrorServer, now: f64) -> Vec<ConnectionId> {
    server.broadcast(now, |_| Vec::new());
    let mut got = Vec::new();
    while let Some(tx) = server.poll_transmit() {
        for message in unbatch(&tx.data).unwrap().1 {
            let (id, _) = unpack(message).unwrap();
            if id == message_id(decontamination::SUBTITLE) && !got.contains(&tx.conn) {
                got.push(tx.conn);
            }
        }
    }
    got
}

/// `_decontaminationOverride`, the SyncVar (dirty bit 4) that also stops the client countdown.
fn decontamination_override(world: &World, template: &ObjectTemplate, net_id: u32) -> u8 {
    let component = template
        .behaviour_index(decontamination::COMPONENT)
        .expect("DecontaminationController");
    let variable = template.behaviours[component]
        .sync_var_index("_decontaminationOverride")
        .expect("DecontaminationController._decontaminationOverride");
    let object = world.get(net_id).expect("the controller object");
    object.components[component].state().sync_vars.get(variable)[0]
}

#[test]
fn lcz_is_evacuated_locked_and_decontaminated() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/elevators.json",
        "world/roles.json",
    ]
    .map(|p| root.join(p));
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data missing");
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let Some(controller) = templates
        .scene
        .iter()
        .find(|t| t.behaviour_index(decontamination::COMPONENT).is_some())
    else {
        panic!("no DecontaminationController in identities.json");
    };
    assert!(
        controller.behaviours[controller
            .behaviour_index(decontamination::COMPONENT)
            .unwrap()]
        .decontamination
        .len()
            > 1,
        "regenerate identities.json (extract.py ... identities)"
    );
    let map_data = MapGenData::load(&paths[2]).unwrap();
    let facility = MapGenerator::new(&map_data).unwrap().generate(12345);
    let rooms = Rooms::new(&facility);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[4]).unwrap()).unwrap();
    let cameras = Cameras::build(&map_data, &facility);
    let camera = cameras
        .cameras()
        .iter()
        .find(|camera| rooms.room_zone(camera.room) == zone::LIGHT_CONTAINMENT)
        .expect("an extracted LCZ camera")
        .id;
    let scp079 = Params::from_roles(&roles).expect("extracted SCP-079 subroutines");
    let camera_module = scp079.camera;

    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let controller_id = world.spawn(&mut server, instantiate(controller), None, 0.0);
    let (mut map, _) = map_objects(&facility, &templates);
    let mut clock = 0;
    apply_spawn_state(&schema, &mut map, &mut clock).unwrap();
    let mut doors = Doors::new(schema.clone());
    let mut elevators = Elevators::new(ElevatorData::load(&paths[3]).unwrap());
    let mut anchors = Vec::new();
    // LCZ checkpoint doors with a DoorEventOpenerExtension, and a plain LCZ opener door.
    let mut checkpoints = Vec::new();
    let mut plain = Vec::new();
    for o in map {
        let (t, p, r) = (o.template.clone(), o.world_position, o.world_rotation);
        let net_id = world.spawn(&mut server, o.object, None, 0.0);
        doors.add(net_id, &t, p, r);
        elevators.add_door(net_id, &t, p, r);
        if t.net_id_waypoint {
            anchors.push((net_id, p));
        }
        let opener = t
            .behaviours
            .iter()
            .find(|b| b.door.as_ref().is_some_and(|d| d.event_opener));
        if let Some(b) = opener
            && rooms.zone_at(p, None) == zone::LIGHT_CONTAINMENT
        {
            if b.script.ends_with("CheckpointDoor") {
                checkpoints.push(net_id);
            } else {
                plain.push(net_id);
            }
        }
    }
    assert!(!checkpoints.is_empty() && !plain.is_empty());
    elevators.spawn_chambers(
        &schema,
        &templates,
        &mut world,
        &mut server,
        &mut rand::thread_rng(),
        0.0,
    );

    let mut rng = rand::thread_rng();
    let mut session = Session::new(
        SessionConfig::default(),
        schema.clone(),
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        Waypoints::from_net_ids(anchors),
        None,
        20,
    );
    session.set_elevators(elevators);
    session.set_rooms(rooms);
    session.set_scp079(scp079, cameras);
    assert!(session.set_decontamination(controller_id, controller));

    let mut players = Players::new(
        PlayerFactory::new(schema, &templates, PlayerConfig::default(), 0).unwrap(),
        "salt".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    let ready = [
        (1, "lcz".into()),
        (2, "hcz".into()),
        (3, "camera".into()),
        (4, "spectator".into()),
    ];
    for (conn, _) in ready.iter().cloned() {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
    }

    // A controller disabled in the lobby must still start its clock when it is enabled after
    // the round has begun: the original's `ServersideSetup()` runs every frame.
    assert!(session.set_decontamination_status(Status::Disabled, &mut world, &mut doors));
    session.force_start(&mut world, 0.0);
    let mut now = 1.0;
    session.update_map(&mut world, &mut doors, now);
    session.update(&players, &mut world, &mut server, &ready, now);
    assert!(session.round_started());
    assert!(session.decontamination().unwrap().elapsed(now).is_none());
    assert!(session.set_decontamination_status(Status::None, &mut world, &mut doors));
    session.update_map(&mut world, &mut doors, now);
    assert!(
        session.decontamination().unwrap().elapsed(now).is_some(),
        "RoundStartTime must be set by the next frame after the late enable"
    );

    // The round starts: RoundStartTime is set.
    while session.decontamination().unwrap().elapsed(now).is_none() {
        now += 0.1;
        session.update_map(&mut world, &mut doors, now);
        session.update(&players, &mut world, &mut server, &ready, now);
        assert!(now < 60.0, "the round did not start");
    }
    assert_eq!(
        decontamination_override(&world, controller, controller_id),
        0,
        "Idle: the override SyncVar starts at None"
    );
    let start = now;
    let lcz = facility
        .rooms
        .iter()
        .find(|r| r.zone == zone::LIGHT_CONTAINMENT)
        .unwrap()
        .position;
    let hcz = facility
        .rooms
        .iter()
        .find(|r| r.zone == zone::HEAVY_CONTAINMENT)
        .unwrap()
        .position;
    for (conn, role, at) in [(1, role::CLASS_D, lcz), (2, role::SCIENTIST, hcz)] {
        session.set_role(conn, role, &players, &mut world, &mut server, now, &mut rng);
        assert!(session.teleport(conn, [at[0], at[1] + 1.0, at[2]], &mut server, now));
    }
    let step = |session: &mut Session,
                world: &mut World,
                doors: &mut Doors,
                server: &mut MirrorServer,
                t: f64| {
        session.update_map(world, doors, t);
        session.update(&players, world, server, &ready, t);
    };
    session.set_role(
        4,
        role::SPECTATOR,
        &players,
        &mut world,
        &mut server,
        now,
        &mut rng,
    );
    session.set_role(
        3,
        role::SCP_079,
        &players,
        &mut world,
        &mut server,
        now,
        &mut rng,
    );
    let handle = players.get(3).unwrap();
    let mut payload = NetworkWriter::new();
    payload.write_u8(switch_state::NONE).write_u16(camera);
    let mut request = NetworkWriter::new();
    SubroutineMessage {
        index: camera_module,
        target: handle.player_id,
        role: role::SCP_079,
        payload: payload.into_bytes(),
    }
    .write(&mut request);
    session
        .on_subroutine(
            3,
            request.as_bytes(),
            &players,
            &mut world,
            &mut server,
            now,
        )
        .unwrap();
    assert_eq!(session.scp079_camera(3), Some(camera));
    assert!(session.on_spectated_net_id(
        4,
        &handle.net_id.to_le_bytes(),
        &players,
        &mut server,
        now
    ));
    step(
        &mut session,
        &mut world,
        &mut doors,
        &mut server,
        start + 1.0,
    );
    subtitled(&mut server, start + 1.0);

    // 0.7 minutes in: the first announcement, heard in the zone only.
    let t = start + 0.7 * 60.0 + 0.1;
    step(&mut session, &mut world, &mut doors, &mut server, t);
    let mut heard = subtitled(&mut server, t);
    heard.sort_unstable();
    assert_eq!(heard, [1, 3, 4]);

    // 11.25 minutes in (one phase per frame): the zone's checkpoints open for the evacuation.
    let t = start + 11.25 * 60.0 + 0.1;
    for _ in 0..5 {
        step(&mut session, &mut world, &mut doors, &mut server, t);
    }
    for &d in &checkpoints {
        assert!(doors.target_states(&world, d).contains(&true));
        assert_ne!(doors.locks(&world, d) & lock::DECONT_EVACUATE, 0);
    }
    assert!(
        plain
            .iter()
            .all(|&d| doors.locks(&world, d) & lock::DECONT_EVACUATE == 0)
    );
    assert!(!session.decontamination().unwrap().is_decontaminating());

    // 11.75 minutes in: the lockdown, announced everywhere.
    let t = start + 11.75 * 60.0 + 0.1;
    step(&mut session, &mut world, &mut doors, &mut server, t);
    assert!(session.decontamination().unwrap().killing());
    assert!(session.decontamination().unwrap().gas_enabled());
    assert_eq!(
        decontamination_override(&world, controller, controller_id),
        2,
        "the final phase sends the Forced override (SyncVar dirty bit 4)"
    );
    let heard = subtitled(&mut server, t);
    assert!(heard.contains(&1) && heard.contains(&2), "{heard:?}");
    for &d in checkpoints.iter().chain(&plain) {
        assert!(!doors.target_states(&world, d).contains(&true));
        let locks = doors.locks(&world, d);
        assert_ne!(locks & lock::DECONT_LOCKDOWN, 0);
        assert_eq!(locks & lock::DECONT_EVACUATE, 0);
    }
    assert_eq!(session.elevators().destination(group::LCZ_A01), Some(1));

    let before_effect = t + 1.01;
    session.update_with_simulation(
        &players,
        &mut world,
        &mut server,
        &ready,
        before_effect,
        t + 0.1,
        0.1,
    );
    assert_eq!(
        session.effect_intensity_for_test(1, "CustomPlayerEffects.Decontaminating"),
        0,
        "passing a wall-clock second does not elapse the native zone check"
    );

    // A second later the zone check gives the effect; it ticks every second from then:
    // 100 / 10 = 10 damage, then 5 more each tick.
    let enabled = t + 1.05;
    step(&mut session, &mut world, &mut doors, &mut server, enabled);
    assert_eq!(session.health(1).unwrap().health, 100.0);
    step(
        &mut session,
        &mut world,
        &mut doors,
        &mut server,
        enabled + 1.0,
    );
    assert_eq!(session.health(1).unwrap().health, 90.0);
    step(
        &mut session,
        &mut world,
        &mut doors,
        &mut server,
        enabled + 2.0,
    );
    assert_eq!(session.health(1).unwrap().health, 75.0);
    assert_eq!(session.health(2).unwrap().health, 100.0);

    // Enabling it again (the override back to None) lifts the locks and the effect.
    assert!(session.set_decontamination_status(Status::None, &mut world, &mut doors));
    assert_eq!(
        decontamination_override(&world, controller, controller_id),
        0,
        "Cancelled: the same SyncVar cancels the client countdown; there is no RPC"
    );
    assert!(!session.decontamination().unwrap().killing());
    assert!(!session.decontamination().unwrap().gas_enabled());
    step(
        &mut session,
        &mut world,
        &mut doors,
        &mut server,
        enabled + 2.5,
    );
    for &d in checkpoints.iter().chain(&plain) {
        assert_eq!(
            doors.locks(&world, d) & (lock::DECONT_LOCKDOWN | lock::DECONT_EVACUATE),
            0
        );
    }
    step(
        &mut session,
        &mut world,
        &mut doors,
        &mut server,
        enabled + 4.0,
    );
    assert_eq!(session.health(1).unwrap().health, 75.0);
    assert_eq!(
        session.effect_intensity_for_test(1, "CustomPlayerEffects.Decontaminating"),
        0,
        "the gas effect is lifted by the cancel"
    );

    // A force after the cancel is a clean restart: the same one-second warm-up starts again,
    // without the stale effect or a doubled damage tick.
    assert!(session.set_decontamination_status(Status::Forced, &mut world, &mut doors));
    assert_eq!(
        decontamination_override(&world, controller, controller_id),
        2,
        "a restart sets the same override SyncVar again"
    );
    assert!(session.decontamination().unwrap().killing());
    assert!(session.decontamination().unwrap().gas_enabled());
    step(
        &mut session,
        &mut world,
        &mut doors,
        &mut server,
        enabled + 5.0,
    );
    step(
        &mut session,
        &mut world,
        &mut doors,
        &mut server,
        enabled + 6.05,
    );
    assert!(
        session.effect_intensity_for_test(1, "CustomPlayerEffects.Decontaminating") > 0,
        "the gas effect is applied again after the warm-up"
    );
    assert_eq!(
        session.health(1).unwrap().health,
        75.0,
        "no damage before the first tick after the restart"
    );
    step(
        &mut session,
        &mut world,
        &mut doors,
        &mut server,
        enabled + 7.05,
    );
    assert_eq!(
        session.health(1).unwrap().health,
        65.0,
        "first tick after restart"
    );
    step(
        &mut session,
        &mut world,
        &mut doors,
        &mut server,
        enabled + 8.05,
    );
    assert_eq!(
        session.health(1).unwrap().health,
        50.0,
        "second tick after restart"
    );
    assert_eq!(session.health(2).unwrap().health, 100.0);

    // `Disabled` is the other cancellation value; both are written to the same SyncVar.
    assert!(session.set_decontamination_status(Status::Disabled, &mut world, &mut doors));
    assert_eq!(
        decontamination_override(&world, controller, controller_id),
        1
    );
    assert!(!session.decontamination().unwrap().killing());
    assert!(!session.decontamination().unwrap().gas_enabled());
    step(
        &mut session,
        &mut world,
        &mut doors,
        &mut server,
        enabled + 9.05,
    );
    assert_eq!(
        session.effect_intensity_for_test(1, "CustomPlayerEffects.Decontaminating"),
        0
    );
    assert_eq!(session.health(1).unwrap().health, 50.0);
}
