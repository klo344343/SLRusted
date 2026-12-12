//! The server's movement module on a generated facility: stamina drains while sprinting, walls
//! and speed limit how far the server follows the client (which gets its position overridden),
//! and a long fall deals fall damage. Needs the extracted data (skipped otherwise).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkWriter, message_id, unbatch, unpack};
use rand::{SeedableRng, rngs::StdRng};
use sl_game::collision::build_collisions;
use sl_game::firearms::write_autosync;
use sl_game::fpc::SyncData;
use sl_game::fpc::write_player_id;
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::map::map_objects;
use sl_game::motor::state;
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::stats::STAT_MESSAGE;
use sl_game::waypoints::Waypoints;
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};
use sl_physics::data::ColliderFile;

const OVERRIDE: &str = "PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage";
const FALL: &str = "PlayerRoles.FirstPersonControl.NetworkMessages.FpcFallDamageMessage";

fn received(server: &mut MirrorServer, now: f64) -> Vec<(ConnectionId, Vec<u8>)> {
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

fn ids(messages: &[(ConnectionId, Vec<u8>)], name: &str) -> Vec<Vec<u8>> {
    messages
        .iter()
        .filter(|(c, m)| *c == 1 && unpack(m).unwrap().0 == message_id(name))
        .map(|(_, m)| unpack(m).unwrap().1.to_vec())
        .collect()
}

#[test]
fn server_motor_on_the_facility() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/roles.json",
        "world/colliders.json",
        "world/items.json",
    ]
    .map(|p| root.join(p));
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data missing");
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
    let items = ItemData::parse(&std::fs::read_to_string(&paths[5]).unwrap()).unwrap();
    let fsp9 = items
        .firearms
        .get(item::GUN_FSP9)
        .expect("regenerate items.json: FSP-9 template missing")
        .clone();
    assert!(
        roles
            .iter()
            .any(|r| r.movement.as_ref().is_some_and(|m| m.fall_damage.is_some())),
        "roles.json has no fall damage settings: regenerate it (extract.py ... identities)"
    );
    let (objects, _) = map_objects(&facility, &templates);
    let owners: HashMap<(usize, String), u32> = objects
        .iter()
        .enumerate()
        .map(|(i, o)| ((o.instance, o.path.clone()), 100 + i as u32))
        .collect();
    let (physics, _) = build_collisions(
        &ColliderFile::load(&paths[4]).unwrap(),
        &facility,
        &owners,
        Default::default(),
    )
    .unwrap();
    let mask = physics
        .layers()
        .colliding_with(physics.layers().index("Player").unwrap());
    let waypoints = Waypoints::from_net_ids(
        objects
            .iter()
            .enumerate()
            .map(|(i, o)| (100 + i as u32, o.world_position))
            .collect(),
    );

    let mut rng = StdRng::seed_from_u64(12345);
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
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
    session.set_physics(physics.clone(), &world);
    session.set_inventories(Inventories::new(items));
    server.on_connected(1, 0.0);
    players
        .on_add_player(&mut world, &mut server, 1, 0.0)
        .unwrap()
        .unwrap();
    session.on_player_added(1);
    let ready = vec![(1, "ID_Offline_1".to_owned())];
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    session.set_role(
        1,
        role::CLASS_D,
        &players,
        &mut world,
        &mut server,
        1.0,
        &mut rng,
    );
    let spawn = session.role(1).unwrap().position;

    let mut now = 1.0;
    let send = |session: &mut Session, s: u8, at: Option<[f32; 3]>| {
        let data = SyncData {
            movement_state: s,
            position: at.map(|p| waypoints.relative(p)),
            rotation: None,
            custom: false,
        };
        let mut w = NetworkWriter::new();
        data.write(&mut w);
        assert!(session.on_fpc_from_client(1, w.as_bytes()));
    };
    let step = |session: &mut Session,
                server: &mut MirrorServer,
                world: &mut World,
                now: &mut f64,
                dt: f64| {
        *now += dt;
        session.update(&players, world, server, &ready, *now);
        received(server, *now)
    };

    // Stamina: sprinting in place drains 0.05/s once the 3 s spawn immunity is over.
    let net_id = players.get(1).unwrap().net_id;
    let stamina_updates = |messages: &[(ConnectionId, Vec<u8>)]| {
        ids(messages, STAT_MESSAGE)
            .into_iter()
            .filter_map(|p| (p[..4] == net_id.to_le_bytes() && p[4..6] == [2, 0]).then_some(p[6]))
    };
    send(&mut session, state::SPRINTING, None);
    let mut stamina = Vec::new();
    while now < 14.0 {
        let out = step(&mut session, &mut server, &mut world, &mut now, 0.1);
        stamina.extend(stamina_updates(&out));
    }
    // About 10 s of drain: 0.5 left (Mathf.RoundToInt(0.5 * 255) = 128).
    let last = *stamina.last().expect("stamina updates");
    assert!((124..=133).contains(&last), "stamina byte {last}");

    let micro = session
        .inventories_mut()
        .unwrap()
        .give(
            1,
            item::MICRO_HID,
            1,
            &players,
            &mut world,
            &mut server,
            now,
        )
        .unwrap();
    session.select_inventory_item(1, micro, &players, &mut world, &mut server, now);
    let mobility = |session: &Session| {
        session
            .inventories()
            .unwrap()
            .equipped_mobility(1, [0.0, 0.0, 1.0])
    };
    assert_eq!(mobility(&session).movement_speed_limit, 5.4);
    let out = step(&mut session, &mut server, &mut world, &mut now, 1.0);
    let equipped = stamina_updates(&out)
        .next_back()
        .expect("Micro-HID stamina update");
    assert!((16..=17).contains(&(last - equipped)));

    // The normal capture path applies PocketCorroding. Its sprint restriction takes effect
    // even with the Micro-HID still equipped. Clearing the effect and holstering restore the
    // usual sprint drain.
    let position = session.role(1).unwrap().position;
    assert!(session.capture_in_pocket_dimension(
        1,
        position,
        &players,
        &mut world,
        &mut server,
        now
    ));
    send(&mut session, state::SPRINTING, None);
    let out = step(&mut session, &mut server, &mut world, &mut now, 0.2);
    assert!(stamina_updates(&out).all(|value| value >= equipped));
    session.clear_effects(1, &players, &mut world);
    session.select_inventory_item(1, 0, &players, &mut world, &mut server, now);
    assert_eq!(mobility(&session), Default::default());
    let out = step(&mut session, &mut server, &mut world, &mut now, 1.0);
    let holstered = stamina_updates(&out)
        .next_back()
        .expect("unmodified stamina update");
    assert!((12..=13).contains(&(equipped - holstered)));

    send(&mut session, state::WALKING, None);
    step(&mut session, &mut server, &mut world, &mut now, 0.1);

    // A wall within 3 m of the spawnpoint, at the capsule's center.
    let (dir, wall) = (0..16)
        .find_map(|k| {
            let a = k as f32 * std::f32::consts::PI / 8.0;
            let dir = [a.cos(), 0.0, a.sin()];
            physics
                .raycast(spawn, dir, 3.0, mask)
                .map(|h| (dir, h.distance))
        })
        .expect("a wall near the spawnpoint");
    let along = |p: [f32; 3]| (p[0] - spawn[0]) * dir[0] + (p[2] - spawn[2]) * dir[2];
    // Walk through it at walking speed: the server stops at the wall and, once the client is
    // too far ahead, overrides its position.
    let mut overrides = 0;
    for i in 1..=60 {
        let d = 0.13 * i as f32;
        let p = [spawn[0] + dir[0] * d, spawn[1], spawn[2] + dir[2] * d];
        send(&mut session, state::WALKING, Some(p));
        let out = step(&mut session, &mut server, &mut world, &mut now, 1.0 / 30.0);
        overrides += ids(&out, OVERRIDE).len();
        assert!(
            along(session.role(1).unwrap().position) < wall,
            "went through the wall at {d} m"
        );
    }
    assert!(overrides > 0, "no position override");

    // Back at the spawnpoint the server's copy settles on the floor.
    assert!(session.teleport(1, spawn, &mut server, now));
    for _ in 0..90 {
        step(&mut session, &mut server, &mut world, &mut now, 1.0 / 60.0);
    }
    let ground = session.role(1).unwrap().position[1];
    assert!(
        (ground - spawn[1]).abs() < 1.5,
        "stands at {ground}, spawnpoint {}",
        spawn[1]
    );
    // Walking 1 m where nothing is in the way: no corrections, the server keeps up.
    let radius = roles
        .iter()
        .find(|r| r.role == i32::from(role::CLASS_D))
        .and_then(|r| r.movement.as_ref())
        .expect("Class-D movement settings")
        .radius;
    let open = (0..16)
        .map(|k| {
            let a = k as f32 * std::f32::consts::PI / 8.0;
            [a.cos(), 0.0, a.sin()]
        })
        .find(|d| {
            [-0.5f32, 0.0, 0.5].iter().all(|h| {
                physics
                    .sphere_cast([spawn[0], ground + h, spawn[2]], radius, *d, 2.0, mask)
                    .is_none()
            })
        });
    {
        let d = open.expect("a capsule-width open path near the spawnpoint");
        let start = session.role(1).unwrap().position;
        let mut corrections = 0;
        for i in 1..=8 {
            let k = 0.125 * i as f32;
            send(
                &mut session,
                state::WALKING,
                Some([start[0] + d[0] * k, start[1], start[2] + d[2] * k]),
            );
            let out = step(&mut session, &mut server, &mut world, &mut now, 1.0 / 30.0);
            corrections += ids(&out, OVERRIDE).len();
        }
        for _ in 0..10 {
            step(&mut session, &mut server, &mut world, &mut now, 1.0 / 30.0);
        }
        let end = session.role(1).unwrap().position;
        let walked = ((end[0] - start[0]).powi(2) + (end[2] - start[2]).powi(2)).sqrt();
        assert_eq!(corrections, 0, "walking in the open was corrected");
        assert!((walked - 1.0).abs() < 0.1, "walked {walked}");
        assert!(session.teleport(1, spawn, &mut server, now));
        for _ in 0..90 {
            step(&mut session, &mut server, &mut world, &mut now, 1.0 / 60.0);
        }

        // Move through the same open space while firing. Firearm hit registration uses a
        // backtracked origin but must not itself issue an FPC position correction.
        const CMD_SHOOT: u8 = 0; // AutomaticActionModule.MessageHeader.CmdShoot
        let serial = session
            .inventories_mut()
            .unwrap()
            .give(1, item::GUN_FSP9, 1, &players, &mut world, &mut server, now)
            .unwrap();
        session.select_inventory_item(1, serial, &players, &mut world, &mut server, now);
        for _ in 0..100 {
            step(&mut session, &mut server, &mut world, &mut now, 1.0 / 30.0);
        }
        let start = session.role(1).unwrap().position;
        let ammo_before = session
            .inventories()
            .unwrap()
            .firearms
            .get(serial)
            .unwrap()
            .magazine_ammo();
        let mut corrections = 0;
        for i in 1..=18 {
            let distance = 0.075 * i as f32;
            let position = [
                start[0] + d[0] * distance,
                start[1],
                start[2] + d[2] * distance,
            ];
            send(&mut session, state::WALKING, Some(position));
            if i % 6 == 1 {
                let mut command = NetworkWriter::new();
                command
                    .write_u8(fsp9.action_sync_id())
                    .write_u8(CMD_SHOOT)
                    .write_u8(ammo_before as u8)
                    .write_u8(0);
                waypoints.relative(position).write(&mut command);
                for component in [0.0f32, 0.0, 0.0, 1.0] {
                    command.write_f32(component);
                }
                write_player_id(&mut command, 0);
                waypoints.relative(position).write(&mut command);
                let mut payload = NetworkWriter::new();
                write_autosync(&mut payload, serial, item::GUN_FSP9, command.as_bytes());
                assert!(session.on_autosync(1, payload.as_bytes(), now));
            }
            let out = step(&mut session, &mut server, &mut world, &mut now, 1.0 / 30.0);
            corrections += ids(&out, OVERRIDE).len();
        }
        assert_eq!(
            corrections, 0,
            "open-space shooting triggered an FPC correction"
        );
        assert_eq!(
            session
                .inventories()
                .unwrap()
                .firearms
                .get(serial)
                .unwrap()
                .magazine_ammo(),
            ammo_before - 3
        );
        session.select_inventory_item(1, 0, &players, &mut world, &mut server, now);
        assert!(session.teleport(1, spawn, &mut server, now));
        for _ in 0..90 {
            step(&mut session, &mut server, &mut world, &mut now, 1.0 / 60.0);
        }
    }

    // The jump bit: up about 0.6 m (4.9 m/s), then back on the floor.
    let jump = SyncData {
        movement_state: state::WALKING,
        position: None,
        rotation: None,
        custom: true,
    };
    let mut w = NetworkWriter::new();
    jump.write(&mut w);
    assert!(session.on_fpc_from_client(1, w.as_bytes()));
    let mut peak = ground;
    for _ in 0..90 {
        step(&mut session, &mut server, &mut world, &mut now, 1.0 / 60.0);
        peak = peak.max(session.role(1).unwrap().position[1]);
    }
    assert!(
        (peak - ground - 0.61).abs() < 0.15,
        "jump peak {}",
        peak - ground
    );
    assert!((session.role(1).unwrap().position[1] - ground).abs() < 0.05);
    // FpcMotor.DesiredMove returns before its vertical check inside MinMoveDiff.
    let up = session.role(1).unwrap().position;
    send(
        &mut session,
        state::WALKING,
        Some([up[0], ground + 6.0, up[2]]),
    );
    let out = step(&mut session, &mut server, &mut world, &mut now, 1.0 / 30.0);
    assert!(ids(&out, OVERRIDE).is_empty());
    assert!((session.role(1).unwrap().position[1] - ground).abs() < 0.05);

    // A flying client with horizontal input is overridden, and the server stays on the floor.
    let mut overrides = 0;
    for _ in 0..30 {
        let up = session.role(1).unwrap().position;
        send(
            &mut session,
            state::WALKING,
            Some([up[0] + 0.2, ground + 6.0, up[2]]),
        );
        let out = step(&mut session, &mut server, &mut world, &mut now, 1.0 / 30.0);
        overrides += ids(&out, OVERRIDE).len();
    }
    assert!(overrides > 0, "no override for a flying client");
    assert!((session.role(1).unwrap().position[1] - ground).abs() < 0.05);

    // A long fall: from 8 m above the spawnpoint. The motor integrates the fall explicitly in
    // 0.02 s steps (`FpcMotor.UpdateFloating` adds gravity, then moves by the velocity), so it
    // lands at 18.03 m/s instead of the analytic 17.71. That is 3.53 m/s over the human
    // minimum: (3.53^0.8) * 31.4 + 10 = 96 damage, about 4 HP left.
    let top = [spawn[0], spawn[1] + 8.0, spawn[2]];
    assert!(session.teleport(1, top, &mut server, now));
    step(&mut session, &mut server, &mut world, &mut now, 0.02);
    let mut t = 0.0f32;
    let mut fell = Vec::new();
    loop {
        t += 0.02;
        let y = (top[1] - 0.5 * 19.6 * t * t).max(spawn[1]);
        send(&mut session, state::WALKING, Some([spawn[0], y, spawn[2]]));
        let out = step(&mut session, &mut server, &mut world, &mut now, 0.02);
        fell.extend(ids(&out, FALL));
        if y == spawn[1] && t > 2.0 {
            break;
        }
    }
    let health = session.health(1).expect("still alive").health;
    assert!(
        (0.5..10.0).contains(&health),
        "health after the fall {health}"
    );
    assert_eq!(
        fell,
        vec![vec![players.get(1).unwrap().player_id as u8]],
        "FpcFallDamageMessage names the player"
    );
}
