//! Micro-HID beam against the extracted prefab: the server fires from the backtracked
//! camera pose and moves every listed victim into its claimed position first.

use std::{path::Path, sync::Arc};

use mirror_proto::{NetworkWriter, message_id, unbatch, unpack};
use sl_game::damage::{HITMARKER, Kind, Ragdolls, micro_hid_firing_mode};
use sl_game::fpc::SyncData;
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::{RelativePosition, Waypoints};
use sl_mapgen::Facility;
use sl_net::world::World;
use sl_net::{MirrorServer, ServerConfig};
use sl_physics::{Layers, PhysicsWorld, Shape, math::Affine};

fn received(server: &mut MirrorServer, now: f64) -> Vec<(sl_net::ConnectionId, Vec<u8>)> {
    server.broadcast(now, |_| vec![]);
    let mut out = Vec::new();
    while let Some(t) = server.poll_transmit() {
        out.extend(
            unbatch(&t.data)
                .unwrap()
                .1
                .into_iter()
                .map(|m| (t.conn, m.to_vec())),
        );
    }
    out
}

fn autosync(serial: u16, item_type: i32, data: &[u8]) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    sl_game::firearms::write_autosync(&mut w, serial, item_type, data);
    w.into_bytes()
}

fn step(
    session: &mut Session,
    players: &Players,
    world: &mut World,
    server: &mut MirrorServer,
    now: f64,
) {
    session.update_with_simulation(players, world, server, &[], now, now, 0.05);
}

/// A weapon holder facing away from the victim, whose claimed pose faces them. Without the
/// `BacktrackerModule` pairs the beam follows the current camera and misses.
#[test]
fn microhid_beam_uses_backtracked_camera_and_all_victims() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let [schema, identities, items, roles] = [
        "schema/schema.json",
        "world/identities.json",
        "world/items.json",
        "world/roles.json",
    ]
    .map(|p| root.join(p));
    if [&schema, &identities, &items, &roles]
        .iter()
        .any(|p| !p.exists())
    {
        eprintln!("skipped: extracted data missing");
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&schema).unwrap());
    let templates = sl_proto::Templates::load(&schema, &identities).unwrap();
    let items = ItemData::parse(&std::fs::read_to_string(items).unwrap()).unwrap();
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(roles).unwrap()).unwrap();
    let height = RoleSpawnpoints::new(&roles, &Facility::default(), &mut rand::thread_rng())
        .stats(i32::from(role::CLASS_D))
        .unwrap()
        .camera_height();
    let factory =
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
    let mut session = Session::new(
        SessionConfig::default(),
        schema,
        RoleSpawnpoints::new(&roles, &Facility::default(), &mut rand::thread_rng()),
        Waypoints::from_net_ids(vec![(100, [0.0; 3]), (101, [10.0, 0.0, 0.0])]),
        None,
        20,
    );
    session.set_ragdolls(Ragdolls::new(&roles, &templates));
    session.set_inventories(Inventories::new(items));
    let mut players = Players::new(factory, "salt".into());
    let mut world = World::new();
    let mut server = MirrorServer::new(ServerConfig::default());
    // A breakable window behind the victim, within the primary beam's 6 m range. The C#
    // `HitregUtils.DetectionMask` includes `Glass`, so a non-player destructible on the beam
    // must take the frame damage too.
    // Pick a pane the two 20-damage frames can actually break; `nested` is a HashMap, so an
    // arbitrary window would make the hitmarker count depend on extraction order and HP.
    let window_template = templates
        .nested
        .values()
        .find(|t| {
            t.behaviour_index("MapGeneration.Spawnables.BreakableGlass")
                .is_some_and(|component| {
                    let settings = &t.behaviours[component].settings;
                    let hp = settings
                        .get("Health")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(30.0);
                    let prevent = settings
                        .get("_preventScpDamage")
                        .and_then(serde_json::Value::as_i64)
                        .unwrap_or(0)
                        != 0;
                    hp <= 30.0 && !prevent
                })
        })
        .unwrap()
        .clone();
    let window_id = world.spawn(
        &mut server,
        sl_game::objects::instantiate(&window_template),
        None,
        0.1,
    );
    session.register_facility_object(
        window_id,
        &window_template,
        [0.0, height, 4.5],
        [0.0, 0.0, 0.0, 1.0],
        None,
        &mut world,
    );
    let glass_layer = 1;
    session.set_physics(
        PhysicsWorld::new(
            Layers {
                names: vec!["Default".into(), "Glass".into(), "Door".into()],
                collision_matrix: vec![7, 7, 7],
            },
            vec![],
            vec![(
                Shape::Box,
                Affine([
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, height],
                    [0.0, 0.0, 0.1, 4.5],
                ]),
                glass_layer,
                false,
                window_id,
                0,
            )],
        ),
        &world,
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    for conn in [1, 2, 3] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap();
        session.on_player_added(conn);
    }
    session.force_start(&mut world, 0.0);
    let mut rng = rand::thread_rng();
    for conn in [1, 2, 3] {
        session.set_role(
            conn,
            if conn == 1 {
                role::CLASS_D
            } else {
                role::SCIENTIST
            },
            &players,
            &mut world,
            &mut server,
            0.1,
            &mut rng,
        );
    }
    assert!(session.teleport(3, [100.0, 0.0, 100.0], &mut server, 0.15));
    step(&mut session, &players, &mut world, &mut server, 0.2);

    let serial = session
        .inventories_mut()
        .unwrap()
        .give(
            1,
            item::MICRO_HID,
            1,
            &players,
            &mut world,
            &mut server,
            0.3,
        )
        .unwrap();
    assert!(
        session
            .inventories_mut()
            .unwrap()
            .select_serial(1, serial, &players, &mut world)
            .is_some()
    );
    let (input_sync, backtracker_sync) = {
        let inv = session.inventories().unwrap();
        let template = inv.microhids.template.as_ref().unwrap();
        let backtracker = template
            .raw
            .get("subcomponents")
            .and_then(|v| v.as_array())
            .and_then(|components| {
                components.iter().position(|c| {
                    c.get("script")
                        .and_then(|s| s.as_str())
                        .is_some_and(|s| s.ends_with(".BacktrackerModule"))
                })
            })
            .expect("the extracted prefab has a BacktrackerModule") as u8;
        (template.input_sync, backtracker)
    };
    let mut cmd = NetworkWriter::new();
    cmd.write_u8(input_sync)
        .write_u8(sl_game::microhid::input::PRIMARY);
    assert!(session.on_autosync(1, &autosync(serial, item::MICRO_HID, cmd.as_bytes()), 0.4));

    // The owner stays at the origin; the victim first stands in the claimed pose, then
    // moves aside. The owner's real look direction remains 180° (away from the victim).
    assert!(session.teleport(1, [0.0, 0.0, 0.0], &mut server, 0.5));
    assert!(session.teleport(2, [0.0, height, 3.0], &mut server, 0.5));
    let mut look = NetworkWriter::new();
    SyncData {
        movement_state: 0,
        position: None,
        rotation: Some((32767, 32768)),
        custom: true,
    }
    .write(&mut look);
    assert!(session.on_fpc_from_client(1, look.as_bytes()));

    for frame in 0..90 {
        step(
            &mut session,
            &players,
            &mut world,
            &mut server,
            0.5 + f64::from(frame) * 0.05,
        );
    }
    let now = 5.0;
    assert!(session.teleport(2, [0.0, height, 3.0], &mut server, now));
    step(&mut session, &players, &mut world, &mut server, now);
    // Waypoint 33 is at x=10, so -2560 is the origin: an unknown waypoint with the same
    // relative offset would resolve to x=-10, and must therefore be rejected instead.
    let claimed_owner = RelativePosition {
        waypoint: 33,
        x: -2560,
        y: 0,
        z: 0,
        out_of_range: false,
    };
    let claimed_victim = session.waypoints.relative([0.0, height, 3.0]);
    let mut backtrack = NetworkWriter::new();
    backtrack.write_u8(backtracker_sync);
    claimed_owner.write(&mut backtrack);
    for value in [0.0f32, 0.0, 0.0, 1.0] {
        backtrack.write_f32(value);
    }
    let victim_id = players.get(2).unwrap().player_id;
    sl_game::fpc::write_player_id(&mut backtrack, victim_id);
    claimed_victim.write(&mut backtrack);
    let mut movement = NetworkWriter::new();
    SyncData {
        movement_state: sl_game::motor::state::WALKING,
        position: Some(session.waypoints.relative([1.5, height, 3.0])),
        rotation: None,
        custom: false,
    }
    .write(&mut movement);
    assert!(session.on_fpc_from_client(2, movement.as_bytes()));
    // Commit a regular movement sample. A server teleport would clear the old history.
    // The winding-up phase ends on this frame, before the next two damage frames.
    step(&mut session, &players, &mut world, &mut server, now + 0.05);
    assert!(session.role(2).unwrap().position[0] > 1.0);
    assert!(session.on_autosync(
        1,
        &autosync(serial, item::MICRO_HID, backtrack.as_bytes()),
        now + 0.05
    ));
    let before = session.health(2).unwrap().health;
    // Two 0.05 s frames deal 40 damage, enough to break this prefab window and wound the victim.
    let mut after = before;
    for frame in 2..=3 {
        step(
            &mut session,
            &players,
            &mut world,
            &mut server,
            now + 0.05 * f64::from(frame),
        );
        after = session.health(2).unwrap().health;
    }
    assert!(
        after < before,
        "the beam must use the claimed camera and victim pose ({before} -> {after})"
    );
    let component = window_template
        .behaviour_index("MapGeneration.Spawnables.BreakableGlass")
        .unwrap();
    let is_broken = window_template.behaviours[component]
        .sync_var_index("_isBroken")
        .unwrap();
    assert_eq!(
        world.get(window_id).unwrap().components[component]
            .state()
            .sync_vars
            .get(is_broken),
        &[1],
        "the primary beam must damage non-player destructibles on its path"
    );
    let messages = received(&mut server, 5.4);
    let hitmarkers = messages
        .iter()
        .filter(|(conn, m)| *conn == 1 && unpack(m).unwrap().0 == message_id(HITMARKER))
        .count();
    // The beam deals 20 per 0.05 s frame here. The window breaks on the frame its prefab HP
    // runs out, so a 10 HP pane takes one window hitmarker; larger panes take both frames.
    let hp = window_template.behaviours[component]
        .settings
        .get("Health")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(30.0) as f32;
    let window_hits = ((hp / 20.0).ceil() as usize).clamp(1, 2);
    assert_eq!(
        hitmarkers,
        window_hits + 2,
        "window hits and two player hits must each send a hitmarker"
    );

    // `BacktrackerModule.BacktrackAll` calls `TryGetWaypoint` first: a message whose owner
    // waypoint does not exist cannot move the camera, even when its offset resolves to the
    // same place as a real waypoint would.
    let mut invalid = NetworkWriter::new();
    invalid.write_u8(backtracker_sync);
    RelativePosition {
        waypoint: 254,
        x: 0,
        y: 0,
        z: 0,
        out_of_range: false,
    }
    .write(&mut invalid);
    for value in [0.0f32, 0.0, 0.0, 1.0] {
        invalid.write_f32(value);
    }
    sl_game::fpc::write_player_id(&mut invalid, victim_id);
    claimed_victim.write(&mut invalid);
    assert!(session.on_autosync(
        1,
        &autosync(serial, item::MICRO_HID, invalid.as_bytes()),
        now + 0.30
    ));
    for frame in 6..=8 {
        step(
            &mut session,
            &players,
            &mut world,
            &mut server,
            now + 0.05 * f64::from(frame),
        );
    }
    assert_eq!(
        session.health(2).unwrap().health,
        after,
        "a backtrack with an unknown waypoint must be ignored"
    );

    // `ChargeFireModeModule.ServerFire` damages every detected destructible, unlike primary
    // fire which only hurts the nearest hit. Put a second scientist further down the beam.
    let mut release = NetworkWriter::new();
    release.write_u8(input_sync).write_u8(0);
    assert!(session.on_autosync(
        1,
        &autosync(serial, item::MICRO_HID, release.as_bytes()),
        5.45
    ));
    for frame in 9..=70 {
        step(
            &mut session,
            &players,
            &mut world,
            &mut server,
            now + 0.05 * f64::from(frame),
        );
    }
    let mut secondary = NetworkWriter::new();
    secondary
        .write_u8(input_sync)
        .write_u8(sl_game::microhid::input::SECONDARY);
    assert!(session.on_autosync(
        1,
        &autosync(serial, item::MICRO_HID, secondary.as_bytes()),
        8.55
    ));
    for frame in 71..=215 {
        step(
            &mut session,
            &players,
            &mut world,
            &mut server,
            now + 0.05 * f64::from(frame),
        );
    }
    let mut charge_fire = NetworkWriter::new();
    charge_fire
        .write_u8(input_sync)
        .write_u8(sl_game::microhid::input::PRIMARY | sl_game::microhid::input::SECONDARY);
    assert!(session.on_autosync(
        1,
        &autosync(serial, item::MICRO_HID, charge_fire.as_bytes()),
        15.70
    ));
    assert!(session.teleport(2, [0.0, height, 3.0], &mut server, 15.75));
    assert!(session.teleport(3, [0.0, height, 5.0], &mut server, 15.75));
    step(&mut session, &players, &mut world, &mut server, 15.75);
    let claimed_far = session.waypoints.relative([0.0, height, 5.0]);
    let mut charge_backtrack = NetworkWriter::new();
    charge_backtrack.write_u8(backtracker_sync);
    claimed_owner.write(&mut charge_backtrack);
    for value in [0.0f32, 0.0, 0.0, 1.0] {
        charge_backtrack.write_f32(value);
    }
    let far_id = players.get(3).unwrap().player_id;
    sl_game::fpc::write_player_id(&mut charge_backtrack, victim_id);
    claimed_victim.write(&mut charge_backtrack);
    sl_game::fpc::write_player_id(&mut charge_backtrack, far_id);
    claimed_far.write(&mut charge_backtrack);
    assert!(session.on_autosync(
        1,
        &autosync(serial, item::MICRO_HID, charge_backtrack.as_bytes()),
        15.80
    ));
    let before_far = session.health(3).unwrap().health;
    step(&mut session, &players, &mut world, &mut server, 15.85);
    assert!(
        session.health(3).unwrap().health < before_far,
        "the charge beam must damage every victim on its path"
    );
    // One 0.05 s tick deals 50 damage; the second frame kills a full-health victim.
    step(&mut session, &players, &mut world, &mut server, 15.90);
    // `MicroHidDamageHandler(FiringModeControllerModule, damage)` never assigns
    // `Disintegrate`: only the overcharge constructor sets it. The charge beam's kills must
    // therefore carry a normal ragdoll handler with the charge firing-mode byte.
    let handler = session
        .ragdoll_infos()
        .find(|(_, info)| info.owner_player_id == victim_id)
        .map(|(_, info)| info.handler.kind.clone())
        .expect("the charge beam killed the first victim");
    assert_eq!(
        handler,
        Kind::MicroHid {
            firing_mode: micro_hid_firing_mode::CHARGE_FIRE,
            disintegrate: false,
        }
    );
}
