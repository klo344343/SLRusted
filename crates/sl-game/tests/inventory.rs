//! Loadouts on round start and the held keycard's permissions (skipped without extracted data).

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{Message, NetworkReader, NetworkWriter, function_hash, unbatch};
use sl_game::inventory::{Inventories, ItemData, item, level_permissions};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::respawn::Wave;
use sl_game::respawn::{UNIT_NAME, WAVE_UPDATE};
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::Waypoints;
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{MirrorServer, ServerConfig};

const WAVE_TRIGGER_FLAG: u8 = 1 << 2;
const WAVE_SPAWN_FLAG: u8 = 1 << 4;

#[test]
fn guard_gets_a_loadout_and_its_keycard_opens_doors() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let names = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/roles.json",
        "world/items.json",
    ];
    let paths: Vec<_> = names.iter().map(|n| root.join(n)).collect();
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
    let items = ItemData::parse(&std::fs::read_to_string(&paths[4]).unwrap()).unwrap();
    assert_eq!(
        items.keycard_permissions[&item::KEYCARD_GUARD],
        level_permissions(1, 1, 1)
    );
    assert_eq!(items.keycard_permissions[&item::KEYCARD_SCIENTIST], 16 | 32);

    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let factory =
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
    let mut players = Players::new(factory, "salt".into());
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    let spawnpoints = RoleSpawnpoints::new(&roles, &facility, &mut rand::thread_rng());
    let mut session = Session::new(
        SessionConfig::default(),
        schema,
        spawnpoints,
        Waypoints::default(),
        None,
        20,
    );
    session.set_inventories(Inventories::new(items));
    let mut ready = Vec::new();
    for conn in [1, 2, 3] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
        ready.push((conn, format!("ID_Offline_{conn}")));
    }
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    session.force_start(&mut world, 0.0);
    session.update(&players, &mut world, &mut server, &ready, 1.0);

    // The queue 4,0,1 gives an SCP, a Class-D and a guard.
    let guard = [1, 2, 3]
        .into_iter()
        .find(|c| session.role(*c).unwrap().role == role::FACILITY_GUARD)
        .expect("a guard");
    let inventory = session.inventories().unwrap().items(guard);
    let types: Vec<i32> = inventory.iter().map(|(_, t)| *t).collect();
    assert_eq!(
        types,
        vec![
            item::KEYCARD_GUARD,
            item::GUN_FSP9,
            item::MEDKIT,
            item::GRENADE_FLASH,
            item::RADIO,
            item::ARMOR_LIGHT
        ]
    );

    // TargetRefreshItems reached the guard with the six items.
    server.broadcast(1.0, |_| vec![]);
    let refresh = function_hash(
        "System.Void InventorySystem.Inventory::TargetRefreshItems(InventorySystem.Items.Identifiers.ItemIdentifier[])",
    );
    let mut listed = None;
    while let Some(t) = server.poll_transmit() {
        for m in unbatch(&t.data).unwrap().1 {
            if let Ok(Some(Message::Rpc(call))) = Message::decode(m)
                && call.function_hash == refresh
                && t.conn == guard
            {
                listed = Some(NetworkReader::new(&call.payload).read_array_len().unwrap());
            }
        }
    }
    assert_eq!(listed, Some(Some(6)));

    // Nothing in hand: no permissions. The keycard in hand: the guard's.
    assert_eq!(session.inventories().unwrap().held_permissions(guard), 0);
    let mut w = NetworkWriter::new();
    w.write_u16(inventory[0].0);
    let selected =
        session
            .inventories_mut()
            .unwrap()
            .select(guard, w.as_bytes(), &players, &mut world);
    assert_eq!(selected, Some((inventory[0].0, item::KEYCARD_GUARD)));
    assert_eq!(
        session.inventories().unwrap().held_permissions(guard),
        level_permissions(1, 1, 1)
    );

    // The first wave is NTF at 330 seconds of round time. A dead guard can be picked.
    session.set_role(
        guard,
        role::SPECTATOR,
        &players,
        &mut world,
        &mut server,
        2.0,
        &mut rand::thread_rng(),
    );
    session.update(&players, &mut world, &mut server, &ready, 330.9);
    assert_eq!(session.role(guard).unwrap().role, role::SPECTATOR);
    session.update(&players, &mut world, &mut server, &ready, 331.0);
    session.update(&players, &mut world, &mut server, &ready, 348.94);
    assert_eq!(session.role(guard).unwrap().role, role::SPECTATOR);
    session.update(&players, &mut world, &mut server, &ready, 349.0);
    let spawned = session.role(guard).unwrap();
    assert_eq!(spawned.role, role::NTF_PRIVATE);
    assert_eq!(spawned.unit_name_id, 1);
    assert!(
        session
            .inventories()
            .unwrap()
            .items(guard)
            .iter()
            .any(|(_, t)| *t == item::GUN_CROSSVEC)
    );

    server.broadcast(349.0, |_| vec![]);
    let mut wave_flags = Vec::new();
    let mut unit_names = Vec::new();
    while let Some(t) = server.poll_transmit() {
        if t.conn != guard {
            continue;
        }
        for m in unbatch(&t.data).unwrap().1 {
            let (id, payload) = mirror_proto::unpack(m).unwrap();
            if id == mirror_proto::message_id(WAVE_UPDATE) {
                let mut r = NetworkReader::new(payload);
                if r.read_i32().unwrap() == 0 {
                    // NtfSpawnWave index
                    wave_flags.push(r.read_u8().unwrap());
                }
            } else if id == mirror_proto::message_id(UNIT_NAME) {
                unit_names.push(payload.to_vec());
            }
        }
    }
    let triggered = wave_flags.iter().position(|f| f & 4 != 0).unwrap();
    let spawned = wave_flags.iter().position(|f| f & 16 != 0).unwrap();
    assert!(triggered < spawned);
    assert_eq!(unit_names.len(), 1, "new callsign for the reinforcement");
    assert_eq!(unit_names[0][0], sl_game::roles::team::FOUNDATION_FORCES);

    // The NTF main wave starts a mini-wave objective. With no NTF mini-wave
    // influence, its 150-second window expires and unlocks the Chaos mini-wave.
    // Keep the guard spectating so the ordinary Session update path can select it.
    session.set_role(
        guard,
        role::SPECTATOR,
        &players,
        &mut world,
        &mut server,
        350.0,
        &mut rand::thread_rng(),
    );
    session.update(&players, &mut world, &mut server, &ready, 499.0);
    session.update(&players, &mut world, &mut server, &ready, 529.0);
    server.broadcast(529.0, |_| vec![]);
    let mut mini_triggered = false;
    let mut wave_indices = [false; 4];
    while let Some(t) = server.poll_transmit() {
        if t.conn != guard {
            continue;
        }
        for m in unbatch(&t.data).unwrap().1 {
            let (id, payload) = mirror_proto::unpack(m).unwrap();
            if id == mirror_proto::message_id(WAVE_UPDATE) {
                let mut r = NetworkReader::new(payload);
                let wave_index = r.read_i32().unwrap();
                if let Ok(index) = usize::try_from(wave_index)
                    && let Some(seen) = wave_indices.get_mut(index)
                {
                    *seen = true;
                }
                if wave_index == Wave::ChaosMini as i32 {
                    mini_triggered |= r.read_u8().unwrap() & WAVE_TRIGGER_FLAG != 0;
                }
            }
        }
    }
    assert_eq!(wave_indices, [true; 4], "all four WaveUpdate indices");
    assert!(mini_triggered, "Chaos mini-wave trigger packet (index 3)");
    assert_eq!(
        session.role(guard).unwrap().role,
        role::SPECTATOR,
        "the incoming mini-wave animation has not spawned the spectator yet"
    );

    session.update(&players, &mut world, &mut server, &ready, 542.49);
    let spawned = session.role(guard).unwrap();
    assert_eq!(spawned.role, role::CHAOS_MARAUDER);
    assert!(
        !session.inventories().unwrap().items(guard).is_empty(),
        "mini-wave role receives the normal Chaos loadout"
    );
    assert!(server.is_ready(guard), "mini-wave player remains ready");
    assert!(server.broadcast(542.49, |_| vec![]), "flush spawn update");
    let mut mini_spawn_flags = Vec::new();
    while let Some(t) = server.poll_transmit() {
        for m in unbatch(&t.data).unwrap().1 {
            let (id, payload) = mirror_proto::unpack(m).unwrap();
            if id == mirror_proto::message_id(WAVE_UPDATE) {
                let mut r = NetworkReader::new(payload);
                if r.read_i32().unwrap() == Wave::ChaosMini as i32 {
                    mini_spawn_flags.push(r.read_u8().unwrap());
                }
            }
        }
    }
    assert!(
        mini_spawn_flags
            .iter()
            .any(|flags| flags & WAVE_SPAWN_FLAG != 0),
        "Chaos mini-wave spawn packet (index 3), flags from all clients: {mini_spawn_flags:?}"
    );
}
