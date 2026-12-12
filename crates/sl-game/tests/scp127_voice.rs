//! SCP-127 voice RPCs through a real `Session`: the owner and a second observer receive the
//! same autosync events, a late joiner is re-sent the owner, and a finished CASSIE wave makes the
//! held weapon speak. Needs the extracted data (skipped otherwise).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mirror_proto::{message_id, unbatch, unpack};
use sl_game::announcements;
use sl_game::cassie::{Announcement, Database};
use sl_game::firearms::scp127_voice::faction;
use sl_game::firearms::{AUTOSYNC_MESSAGE, read_autosync};
use sl_game::fpc::write_player_id;
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::respawn::Wave;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::Waypoints;
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};

struct Fixture {
    session: Session,
    server: MirrorServer,
    world: World,
    players: Players,
    ready: Vec<(ConnectionId, String)>,
    root: PathBuf,
}

/// The manager's subcomponent index, read from the extracted prefab.
fn voice_manager_sync_id(root: &Path) -> Option<u8> {
    let text = std::fs::read_to_string(root.join("world/items.json")).ok()?;
    let items: serde_json::Value = serde_json::from_str(&text).ok()?;
    let gun = items["items"]
        .as_array()?
        .iter()
        .find(|item| item["item_type"].as_i64() == Some(i64::from(item::GUN_SCP127)))?;
    let index = gun["firearm"]["subcomponents"]
        .as_array()?
        .iter()
        .position(|subcomponent| {
            subcomponent["script"]
                .as_str()
                .is_some_and(|script| script.ends_with(".Scp127VoiceLineManagerModule"))
        })?;
    u8::try_from(index).ok()
}

fn fixture() -> Option<Fixture> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/mapgen.json"),
        root.join("world/roles.json"),
        root.join("world/items.json"),
        root.join("world/cassie.json"),
    ];
    if paths.iter().any(|path| !path.exists()) {
        eprintln!("skipped: extracted data missing");
        return None;
    }
    voice_manager_sync_id(&root)?;

    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).ok()?);
    let templates = sl_proto::Templates::load(&schema, &paths[1]).ok()?;
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).ok()?)
        .ok()?
        .generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).ok()?).ok()?;
    let items = ItemData::parse(&std::fs::read_to_string(&paths[4]).ok()?).ok()?;
    let mut rng = rand::thread_rng();
    let spawnpoints = RoleSpawnpoints::new(&roles, &facility, &mut rng);
    let waypoints = Waypoints::from_net_ids(vec![(100, [0.0, 0.0, 0.0])]);

    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let factory =
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).ok()?;
    let mut players = Players::new(factory, "salt".into());
    players.spawn_host(&mut world, &mut server, 0.0).ok()?;
    let mut session = Session::new(
        SessionConfig::default(),
        schema,
        spawnpoints,
        waypoints,
        None,
        20,
    );
    session.set_inventories(Inventories::new(items));
    session.set_cassie_database(Database::load(&paths[5]).ok()?);
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .ok()??;
        session.on_player_added(conn);
        let handle = players.get(conn)?;
        session.set_scp079_ids(conn, handle.player_id, handle.net_id);
    }
    let ready = vec![
        (1, "ID_Offline_1".to_owned()),
        (2, "ID_Offline_2".to_owned()),
    ];
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    received(&mut server, 0.0);
    for conn in [1, 2] {
        session.set_role(
            conn,
            role::CLASS_D,
            &players,
            &mut world,
            &mut server,
            0.1,
            &mut rng,
        );
    }
    session.update(&players, &mut world, &mut server, &ready, 0.2);
    received(&mut server, 0.2);
    Some(Fixture {
        session,
        server,
        world,
        players,
        ready,
        root,
    })
}

fn received(server: &mut MirrorServer, now: f64) -> Vec<(ConnectionId, Vec<u8>)> {
    server.flush(now);
    let mut out = Vec::new();
    while let Some(transport) = server.poll_transmit() {
        out.extend(
            unbatch(&transport.data)
                .unwrap()
                .1
                .into_iter()
                .map(|message| (transport.conn, message.to_vec())),
        );
    }
    out
}

/// The payloads of one voice RPC in autosync envelopes addressed to `conn`.
fn voice_rpcs(
    messages: &[(ConnectionId, Vec<u8>)],
    conn: ConnectionId,
    serial: Option<u16>,
    item_type: i32,
    manager: u8,
    rpc_type: u8,
) -> Vec<Vec<u8>> {
    messages
        .iter()
        .filter(|(receiver, _)| *receiver == conn)
        .filter_map(|(_, message)| {
            let (id, body) = unpack(message).ok()?;
            if id != message_id(AUTOSYNC_MESSAGE) {
                return None;
            }
            let (s, kind, payload) = read_autosync(body).ok()?;
            (serial.is_none_or(|serial| serial == s)
                && kind == item_type
                && payload.first() == Some(&manager)
                && payload.get(1) == Some(&rpc_type))
            .then(|| payload[2..].to_vec())
        })
        .collect()
}

/// `(trigger, translation, priority, extra data)` from `PlayLine` RPCs.
fn voice_lines(
    messages: &[(ConnectionId, Vec<u8>)],
    conn: ConnectionId,
    serial: u16,
    manager: u8,
) -> Vec<(u8, u8, u8, Vec<u8>)> {
    voice_rpcs(messages, conn, Some(serial), item::GUN_SCP127, manager, 1)
        .into_iter()
        .filter_map(|payload| {
            Some((
                *payload.first()?,
                *payload.get(1)?,
                *payload.get(2)?,
                payload.get(3..)?.to_vec(),
            ))
        })
        .collect()
}

fn encoded_player_id(id: i32) -> Vec<u8> {
    let mut writer = mirror_proto::NetworkWriter::new();
    write_player_id(&mut writer, id);
    writer.into_bytes()
}

#[test]
fn locker_pickup_registers_the_same_owner_for_each_observer() {
    let Some(mut f) = fixture() else {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing or invalid SCP-127 voice fixtures"
        );
        return;
    };
    let manager = voice_manager_sync_id(&f.root).expect("missing voice manager");
    let serial = 50000;
    let expected_owner = encoded_player_id(f.players.get(1).unwrap().player_id);
    let inv = f.session.inventories_mut().unwrap();
    inv.distribute_pickup(serial, item::GUN_SCP127);
    assert!(inv.collect_from_locker(
        1,
        serial,
        item::GUN_SCP127,
        &f.players,
        &mut f.world,
        &mut f.server,
        0.3
    ));
    assert_eq!(
        f.session.inventories().unwrap().current(1),
        Some((serial, item::GUN_SCP127))
    );
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &f.ready, 0.3);
    let messages = received(&mut f.server, 0.3);
    for conn in [1, 2] {
        let order: Vec<_> = messages
            .iter()
            .filter(|(receiver, _)| *receiver == conn)
            .filter_map(|(_, message)| {
                let (id, body) = unpack(message).ok()?;
                if id != message_id(AUTOSYNC_MESSAGE) {
                    return None;
                }
                let (s, kind, payload) = read_autosync(body).ok()?;
                (s == serial && kind == item::GUN_SCP127 && payload.first() == Some(&manager))
                    .then(|| payload.get(1).copied())
                    .flatten()
            })
            .collect();
        assert_eq!(
            order,
            [1, 0],
            "locker greeting must precede owner registration"
        );
        assert_eq!(
            voice_rpcs(&messages, conn, Some(serial), item::GUN_SCP127, manager, 0),
            vec![expected_owner.clone()]
        );
    }
    for conn in [1, 2] {
        assert!(
            voice_lines(&messages, conn, serial, manager)
                .iter()
                .any(|line| line.0 == 2),
            "no greeting RPC for observer {conn}"
        );
    }
}

#[test]
fn owner_and_second_observer_receive_owner_registration_and_greeting() {
    let Some(mut f) = fixture() else {
        return;
    };
    let Some(manager) = voice_manager_sync_id(&f.root) else {
        return;
    };
    let owner_id = f.players.get(1).unwrap().player_id;
    let expected_owner = encoded_player_id(owner_id);

    let serial = f
        .session
        .inventories_mut()
        .unwrap()
        .give(
            1,
            item::GUN_SCP127,
            0,
            &f.players,
            &mut f.world,
            &mut f.server,
            0.3,
        )
        .unwrap();
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &f.ready, 0.3);
    let messages = received(&mut f.server, 0.3);
    for conn in [1, 2] {
        assert_eq!(
            voice_rpcs(&messages, conn, Some(serial), item::GUN_SCP127, manager, 0),
            vec![expected_owner.clone()],
            "connection {conn} received OwnerRegistered"
        );
    }

    f.session
        .inventories_mut()
        .unwrap()
        .select(1, &serial.to_le_bytes(), &f.players, &mut f.world)
        .unwrap();
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &f.ready, 0.31);
    let messages = received(&mut f.server, 0.31);
    for conn in [1, 2] {
        let lines = voice_lines(&messages, conn, serial, manager);
        let greetings: Vec<_> = lines.iter().filter(|line| line.0 == 2).collect();
        assert_eq!(greetings.len(), 1, "connection {conn}: {lines:?}");
        assert_eq!(greetings[0].2, 1);
        assert!(greetings[0].3.is_empty());
    }
}

#[test]
fn late_join_receives_the_registered_owner() {
    let Some(mut f) = fixture() else {
        return;
    };
    let Some(manager) = voice_manager_sync_id(&f.root) else {
        return;
    };
    let owner_id = f.players.get(1).unwrap().player_id;
    let expected_owner = encoded_player_id(owner_id);
    let serial = f
        .session
        .inventories_mut()
        .unwrap()
        .give(
            1,
            item::GUN_SCP127,
            0,
            &f.players,
            &mut f.world,
            &mut f.server,
            0.3,
        )
        .unwrap();
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &f.ready, 0.3);
    received(&mut f.server, 0.3);

    f.server.on_connected(3, 0.4);
    f.players
        .on_add_player(&mut f.world, &mut f.server, 3, 0.4)
        .unwrap()
        .unwrap();
    f.session.on_player_added(3);
    let handle = f.players.get(3).unwrap();
    f.session.set_scp079_ids(3, handle.player_id, handle.net_id);
    f.ready.push((3, "ID_Offline_3".to_owned()));
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &f.ready, 0.4);
    let messages = received(&mut f.server, 0.4);

    assert_eq!(
        voice_rpcs(&messages, 3, Some(serial), item::GUN_SCP127, manager, 0),
        vec![expected_owner],
        "only the new player's firearm sync re-announces the owner"
    );
    for conn in [1, 2] {
        assert!(
            voice_rpcs(&messages, conn, None, item::GUN_SCP127, manager, 0).is_empty(),
            "connection {conn} was already told about the owner"
        );
    }
}

#[test]
fn finished_wave_announcement_makes_the_held_scp127_speak_to_everyone() {
    let Some(mut f) = fixture() else {
        return;
    };
    let Some(manager) = voice_manager_sync_id(&f.root) else {
        return;
    };
    let serial = f
        .session
        .inventories_mut()
        .unwrap()
        .give(
            1,
            item::GUN_SCP127,
            0,
            &f.players,
            &mut f.world,
            &mut f.server,
            0.3,
        )
        .unwrap();
    f.session
        .inventories_mut()
        .unwrap()
        .select(1, &serial.to_le_bytes(), &f.players, &mut f.world)
        .unwrap();
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &f.ready, 0.3);
    received(&mut f.server, 0.3);

    let payload = announcements::wave_payload(Wave::Ntf, Some("ALPHA-03"), 0, 1);
    f.session.cassie_enqueue(
        Announcement::new(payload, 0.0, 1.0).with_wave_faction(faction::FOUNDATION_STAFF),
    );
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &f.ready, 1.0);
    received(&mut f.server, 1.0);
    // Well past `AnnouncementFinishTime`, including the glitchified payload's real duration.
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &f.ready, 1000.0);
    received(&mut f.server, 1000.0);
    // `update_cassie` runs after `process_firearms`, so the reaction leaves on the next frame.
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &f.ready, 1000.1);
    let messages = received(&mut f.server, 1000.1);
    for conn in [1, 2] {
        let lines = voice_lines(&messages, conn, serial, manager);
        assert!(
            lines.iter().any(|line| line.0 == 7 && line.2 == 1),
            "connection {conn} received the spawn-wave line: {lines:?}"
        );
    }
}
