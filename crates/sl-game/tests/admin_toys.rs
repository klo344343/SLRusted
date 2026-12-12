//! Admin toys: prefab lookup by `CommandName`, `spawntoy`'s poses and SyncVars, toy searches and
//! a shooting target's buttons and damage report (skipped without the extracted data).

use std::{collections::HashMap, path::Path, sync::Arc};

use mirror_proto::{Message, NetworkReader, message_id, pack, unbatch, unpack};
use sl_game::admin_toys::{AdminToys, Interact, Pose, ToyKind};
use sl_game::damage::Attacker;
use sl_game::geometry::euler;
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::PlayerRole;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::RoleSpawnpoints;
use sl_game::waypoints::Waypoints;
use sl_net::world::{NetObject, World};
use sl_net::{ConnectionId, MirrorServer, ServerConfig};

/// The `CommandName`s in `spawnPrefabs` order.
const COMMANDS: [&str; 15] = [
    "TargetSport",
    "TargetDBoy",
    "TargetBinary",
    "PrimitiveObject",
    "LightSource",
    "Speaker",
    "Capybara",
    "Interactable",
    "CameraEzArm",
    "CameraEz",
    "CameraHcz",
    "CameraLcz",
    "CameraSz",
    "Text",
    "Waypoint",
];

fn pose() -> Pose {
    Pose {
        camera: [1.0, 2.0, 3.0],
        camera_rotation: euler(0.0, 90.0, 0.0),
        feet: [1.0, 0.0, 3.0],
        yaw: 90.0,
        fpc: true,
        room: [1, 2, 3],
    }
}

/// Flush the tick and collect only the messages produced by toy interactions.
fn packets(server: &mut MirrorServer, now: f64) -> Vec<(ConnectionId, u16, Vec<u8>)> {
    server.flush(now);
    let mut out = Vec::new();
    while let Some(t) = server.poll_transmit() {
        for m in unbatch(&t.data).unwrap().1 {
            let (id, payload) = unpack(m).unwrap();
            if [
                mirror_proto::messages::names::RPC,
                sl_game::pickups::SEARCH_SESSION,
                sl_game::pickups::SEARCH_INVALIDATION,
            ]
            .into_iter()
            .any(|name| id == message_id(name))
            {
                out.push((t.conn, id, payload.to_vec()));
            }
        }
    }
    out
}

fn rpc(packet: &(ConnectionId, u16, Vec<u8>)) -> mirror_proto::RemoteCall {
    let Some(Message::Rpc(call)) = Message::decode(&pack(packet.1, &packet.2)).unwrap() else {
        panic!("expected a Mirror RPC");
    };
    call
}

fn sync_var<'a>(
    object: &'a NetObject,
    component: usize,
    template: &sl_proto::ObjectTemplate,
    name: &str,
) -> &'a [u8] {
    let index = template.behaviours[component].sync_var_index(name).unwrap();
    object.components[component].state().sync_vars.get(index)
}

#[test]
fn toys_spawn_search_and_report_damage() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    if !root.join("world/identities.json").exists() || !root.join("schema/schema.json").exists() {
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let mut toys = AdminToys::with_schema(schema.clone());
    let map_interactables = 420u16;
    toys.set_camera_map_count(Some(map_interactables));
    let (loaded, missing) = toys.load(&templates);
    assert_eq!(loaded, COMMANDS.len());
    assert!(missing.is_empty(), "missing prefabs: {missing:?}");
    assert_eq!(toys.commands(), COMMANDS);

    let mut world = World::new();
    let mut server = MirrorServer::new(ServerConfig::default());
    server.on_connected(1, 0.0);
    world.add_player(&mut server, 1, NetObject::new(0, 1, vec![]), 0.0);
    let mut waypoints = Waypoints::default();
    let mut roles: HashMap<ConnectionId, PlayerRole> = HashMap::new();

    // `PrimitiveObjectToy.OnSpawned`: camera pose, the arguments, and `AdminToyBase.OnStartServer`
    // syncing the transform.
    let primitive = toys
        .spawn(
            ToyKind::PrimitiveObject,
            1,
            &[
                "PrimitiveObject",
                "Cube",
                "#ff0000",
                "2",
                "Collidable, Visible",
            ],
            pose(),
            None,
            &mut world,
            &mut waypoints,
            &mut server,
            0.0,
        )
        .unwrap();
    assert_eq!(toys.command_of(primitive), Some("PrimitiveObject"));
    let object = world.get(primitive).unwrap();
    assert_eq!(object.position, [1.0, 2.0, 3.0]);
    assert_eq!(object.scale, [2.0; 3]);
    assert!((object.rotation[1] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
    let template = templates
        .prefabs
        .values()
        .find(|t| t.object == "PrimitiveObjectToy")
        .unwrap();
    let component = template
        .behaviour_index("AdminToys.PrimitiveObjectToy")
        .unwrap();
    let mut r = NetworkReader::new(sync_var(object, component, template, "MaterialColor"));
    assert_eq!(
        [
            r.read_f32().unwrap(),
            r.read_f32().unwrap(),
            r.read_f32().unwrap()
        ],
        [1.0, 0.0, 0.0]
    );
    assert_eq!(r.read_f32().unwrap(), 1.0, "alpha");
    assert_eq!(
        sync_var(object, component, template, "PrimitiveFlags"),
        vec![3],
        "Collidable | Visible"
    );
    assert_eq!(
        object.components[component].state().initial_tail,
        vec![0, 0, 0, 0],
        "no parent"
    );

    // `WaypointToy`: the clamped bounds, the priority and the assigned waypoint id.
    let waypoint = toys
        .spawn(
            ToyKind::Waypoint,
            1,
            &["Waypoint", "10", "20", "30", "5", "true"],
            pose(),
            None,
            &mut world,
            &mut waypoints,
            &mut server,
            1.0,
        )
        .unwrap();
    let object = world.get(waypoint).unwrap();
    let template = templates
        .prefabs
        .values()
        .find(|t| t.object == "WaypointToy")
        .unwrap();
    let component = template.behaviour_index("AdminToys.WaypointToy").unwrap();
    let state = object.components[component].state();
    let mut r = NetworkReader::new(sync_var(object, component, template, "BoundsSize"));
    assert_eq!(
        [
            r.read_f32().unwrap(),
            r.read_f32().unwrap(),
            r.read_f32().unwrap()
        ],
        [10.0, 20.0, 30.0]
    );
    assert_eq!(state.initial_tail[0..4], [0, 0, 0, 0], "parent id");
    let waypoint_id = state.initial_tail[4];
    assert_eq!(waypoint_id, 1);
    assert_eq!(waypoints.claim_id(), Some(2), "the id is taken");
    assert_eq!(
        toys.destroy(waypoint, &mut world, &mut waypoints, &mut server, 2.0),
        Some("Waypoint".to_owned())
    );
    assert!(world.get(waypoint).is_none());
    assert_eq!(waypoints.claim_id(), Some(1), "the id is free again");

    // `TextToy`: the player's feet, their yaw, and the text with the toy's name stripped.
    let text = toys
        .spawn(
            ToyKind::Text,
            1,
            &["Text", "Hello", "world"],
            pose(),
            None,
            &mut world,
            &mut waypoints,
            &mut server,
            2.0,
        )
        .unwrap();
    let object = world.get(text).unwrap();
    assert_eq!(object.position, [1.0, 0.0, 3.0]);
    let template = templates
        .prefabs
        .values()
        .find(|t| t.object == "TextToy")
        .unwrap();
    let component = template.behaviour_index("AdminToys.TextToy").unwrap();
    let mut r = NetworkReader::new(sync_var(object, component, template, "_textFormat"));
    assert_eq!(r.read_string().unwrap().as_deref(), Some("Hello world"));

    // `Scp079CameraToy`: the prefab's settings and the initial-state sync id.
    let camera = toys
        .spawn(
            ToyKind::HczCamera,
            1,
            &["CameraHcz", "1.5"],
            pose(),
            None,
            &mut world,
            &mut waypoints,
            &mut server,
            3.0,
        )
        .unwrap();
    let object = world.get(camera).unwrap();
    assert_eq!(object.scale, [1.5; 3]);
    let template = templates
        .prefabs
        .values()
        .find(|t| t.object == "HczCameraToy")
        .unwrap();
    let component = template
        .behaviour_index("AdminToys.Scp079CameraToy")
        .unwrap();
    let mut r = NetworkReader::new(sync_var(object, component, template, "Label"));
    assert_eq!(r.read_string().unwrap().as_deref(), Some("HczCameraToy"));
    let room = sync_var(object, component, template, "Room");
    assert_eq!(room, &[1u8, 2, 3], "the spawner's room");
    let mut r = NetworkReader::new(sync_var(object, component, template, "VerticalConstraint"));
    assert_eq!(
        [r.read_f32().unwrap(), r.read_f32().unwrap()],
        [-21.0, 60.0]
    );
    assert_eq!(
        object.components[component].state().initial_tail[4..6],
        (map_interactables + 1).to_le_bytes(),
        "the first toy camera follows the map's interactables"
    );

    // A search of an `InvisibleInteractableToy`: a session, then the console events.
    let interactive = toys
        .spawn(
            ToyKind::InvisibleInteractable,
            1,
            &["Interactable", "Box", "1.5", "1"],
            pose(),
            None,
            &mut world,
            &mut waypoints,
            &mut server,
            4.0,
        )
        .unwrap();
    assert!(toys.can_search(interactive));
    assert!(toys.is_searchable_toy(interactive));
    roles.insert(
        1,
        PlayerRole {
            role: role::CLASS_D,
            position: [1.0, 0.0, 3.0],
            ..PlayerRole::default()
        },
    );
    assert!(packets(&mut server, 4.0).is_empty());
    assert!(toys.start_search(1, 7, interactive, &roles, &world, &mut server, 10.0));
    assert_eq!(toys.active_id(1), Some(7));
    let sent = packets(&mut server, 10.0);
    assert_eq!(sent.len(), 1);
    let mut r = NetworkReader::new(&sent[0].2);
    assert_eq!(sent[0].1, message_id(sl_game::pickups::SEARCH_SESSION));
    assert_eq!(r.read_u32().unwrap(), interactive);
    assert_eq!(r.read_f64().unwrap(), 10.0);
    assert!((r.read_f64().unwrap() - 11.5).abs() < 1e-9);
    let events = toys.take_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].suffix, "OnSearching");
    toys.update(&roles, &mut world, &mut server, 11.0);
    assert!(toys.take_events().is_empty(), "not finished yet");
    toys.update(&roles, &mut world, &mut server, 11.5);
    assert_eq!(toys.active_id(1), None);
    let events = toys.take_events();
    assert_eq!(events.last().unwrap().suffix, "OnSearched");

    // Out of `rayDistance * serverRayDistanceThreshold` the search never starts, but `ValidateStart`
    // still fired `OnSearching` before the distance check and `Invalidate` aborted it.
    roles.insert(
        1,
        PlayerRole {
            role: role::CLASS_D,
            position: [20.0, 0.0, 3.0],
            ..PlayerRole::default()
        },
    );
    assert!(packets(&mut server, 11.5).is_empty());
    assert!(!toys.start_search(1, 8, interactive, &roles, &world, &mut server, 12.0));
    assert_eq!(toys.active_id(1), None);
    let sent = packets(&mut server, 12.0);
    assert_eq!(sent[0].1, message_id(sl_game::pickups::SEARCH_INVALIDATION));
    let events = toys.take_events();
    let suffixes: Vec<_> = events.iter().map(|e| e.suffix).collect();
    assert_eq!(suffixes, ["OnSearching", "OnSearchAborted"]);

    // `ShootingTarget`: the buttons need the permission and `_syncMode`; `RpcSendInfo` follows the
    // default branch only.
    let target = toys
        .spawn(
            ToyKind::SportTarget,
            1,
            &["TargetSport"],
            pose(),
            None,
            &mut world,
            &mut waypoints,
            &mut server,
            20.0,
        )
        .unwrap();
    assert!(packets(&mut server, 20.0).is_empty());
    let template = templates
        .prefabs
        .values()
        .find(|t| t.object == "sportTargetPrefab")
        .unwrap();
    let component = template
        .behaviour_index("AdminToys.ShootingTarget")
        .unwrap();
    assert_eq!(
        toys.interact(
            1,
            target,
            6,
            false,
            &mut world,
            &mut waypoints,
            None,
            &mut server,
            21.0
        ),
        Interact::Handled
    );
    let object = world.get(target).unwrap();
    assert_eq!(
        sync_var(object, component, template, "_syncMode"),
        vec![0],
        "without the permission nothing changes"
    );
    toys.interact(
        1,
        target,
        6,
        true,
        &mut world,
        &mut waypoints,
        None,
        &mut server,
        21.0,
    );
    let object = world.get(target).unwrap();
    assert_eq!(sync_var(object, component, template, "_syncMode"), vec![1]);
    assert!(
        packets(&mut server, 21.0).is_empty(),
        "no RpcSendInfo for this button"
    );
    assert_eq!(
        toys.interact(
            1,
            target,
            0,
            true,
            &mut world,
            &mut waypoints,
            None,
            &mut server,
            22.0
        ),
        Interact::Handled
    );
    let sent = packets(&mut server, 22.0);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, 1, "an observer");
    let call = rpc(&sent[0]);
    assert_eq!(call.net_id, target);
    let mut r = NetworkReader::new(&call.payload);
    assert_eq!(r.read_i32().unwrap(), 20, "doubled health");
    assert_eq!(r.read_i32().unwrap(), 0, "reset time");
    assert_eq!(
        toys.interact(
            1,
            target,
            5,
            true,
            &mut world,
            &mut waypoints,
            None,
            &mut server,
            23.0
        ),
        Interact::Destroyed
    );
    assert!(!toys.contains(target));

    // `Damage`: the ray against the root `BoxCollider` and the bullseye report.
    let target = toys
        .spawn(
            ToyKind::SportTarget,
            1,
            &["TargetSport"],
            pose(),
            None,
            &mut world,
            &mut waypoints,
            &mut server,
            24.0,
        )
        .unwrap();
    let (hit, distance, point) = toys
        .raycast_target([-5.0, 1.6, 0.0], [1.0, 0.0, 0.0], 20.0, &world)
        .expect("the target is along the ray");
    assert_eq!(hit, target);
    assert!((distance - (5.0 - 0.0593)).abs() < 0.001, "{distance}");
    assert!((point[0] - -0.0593).abs() < 0.001, "{point:?}");

    let factory =
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
    let mut players = Players::new(factory, "salt".into());
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    server.on_connected(2, 0.0);
    players
        .on_add_player(&mut world, &mut server, 2, 0.0)
        .unwrap();
    assert!(packets(&mut server, 24.0).is_empty());
    let handler = sl_game::admin_toys::firearm_handler(
        Attacker {
            net_id: 1,
            player_id: 1,
            nickname: "tester".into(),
            role: role::CLASS_D,
            unit_name_id: 0,
        },
        25.0,
        1,
        1,
        [0, 0],
        1.0,
        true,
        None,
    );
    assert!(toys.damage_target(
        target,
        25.0,
        point,
        [0.0, 0.0, 0.0],
        2,
        &handler,
        &players,
        &mut world,
        &mut server,
        25.0,
    ));
    let sent = packets(&mut server, 25.0);
    let receivers: Vec<_> = sent.iter().map(|s| s.0).collect();
    assert_eq!(receivers, [2], "only the attacker without _syncMode");
    let call = rpc(&sent[0]);
    assert_eq!(call.net_id, target);
    let mut r = NetworkReader::new(&call.payload);
    assert_eq!(r.read_f32().unwrap(), 25.0);
    let reported = r.read_f32().unwrap();
    assert!((reported - 1.6408).abs() < 0.001, "{reported}");
    assert_eq!(
        [
            r.read_f32().unwrap(),
            r.read_f32().unwrap(),
            r.read_f32().unwrap()
        ],
        point
    );
    assert_ne!(r.read_u8().unwrap(), 0, "a damage handler");

    for (kind, command) in ToyKind::ALL.into_iter().zip(COMMANDS) {
        assert_eq!(
            toys.kind_for_command(&command.to_ascii_lowercase()),
            Some(kind)
        );
        let toy = toys
            .spawn(
                kind,
                1,
                &[command],
                pose(),
                None,
                &mut world,
                &mut waypoints,
                &mut server,
                26.0,
            )
            .unwrap();
        assert_eq!(toys.command_of(toy), Some(command));
        assert_eq!(
            toys.destroy(toy, &mut world, &mut waypoints, &mut server, 26.1)
                .as_deref(),
            Some(command)
        );
        assert!(world.get(toy).is_none());
    }
}

#[test]
fn search_notifications_go_to_the_spawner_and_name_the_actor() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let schema_path = root.join("schema/schema.json");
    let identities_path = root.join("world/identities.json");
    if !schema_path.exists() || !identities_path.exists() {
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&schema_path).unwrap());
    let templates = sl_proto::Templates::load(&schema, &identities_path).unwrap();
    let factory =
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
    let mut players = Players::new(factory, "salt".into());
    let mut world = World::new();
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut rng = rand::thread_rng();
    let spawnpoints = RoleSpawnpoints::new(&[], &sl_mapgen::Facility::default(), &mut rng);
    let mut session = Session::new(
        SessionConfig::default(),
        schema,
        spawnpoints,
        Waypoints::default(),
        None,
        20,
    );
    session.set_admin_toy_templates(&templates, Some(0));
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    let spawner = 1;
    let actor = 2;
    for conn in [spawner, actor] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap();
        session.on_player_added(conn);
    }
    session.set_role(
        actor,
        role::CLASS_D,
        &players,
        &mut world,
        &mut server,
        0.0,
        &mut rng,
    );
    let toy = session
        .spawn_admin_toy(
            spawner,
            ToyKind::InvisibleInteractable,
            &["Interactable", "Box", "1"],
            &mut world,
            &mut server,
            1.0,
        )
        .unwrap();
    let request_id = 7;
    let mut request = mirror_proto::NetworkWriter::new();
    request
        .write_u8(request_id)
        .write_u32(toy)
        .write_f64(1.0)
        .write_f64(2.0);
    assert!(session.on_search(
        actor,
        message_id(sl_game::pickups::SEARCH_REQUEST),
        request.as_bytes(),
        &mut world,
        &mut server,
        1.0,
    ));
    let handle = players.get(actor).unwrap();
    let event_line = |event| {
        format!(
            "ReferenceHub (Name='Player(Clone)', NetID='{}', PlayerID='{}') triggered {event}",
            handle.net_id, handle.player_id,
        )
    };
    assert_eq!(
        session.take_admin_toy_console(&players),
        [(spawner, event_line("OnSearching"))]
    );
    session.set_role(
        actor,
        role::SPECTATOR,
        &players,
        &mut world,
        &mut server,
        1.5,
        &mut rng,
    );
    assert_eq!(
        session.take_admin_toy_console(&players),
        [(spawner, event_line("OnSearchAborted"))]
    );
    assert!(
        packets(&mut server, 1.5)
            .iter()
            .any(|(conn, kind, payload)| {
                *conn == actor
                    && *kind == message_id(sl_game::pickups::SEARCH_INVALIDATION)
                    && payload == &[request_id]
            })
    );
}
