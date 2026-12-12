//! Civilians leave the surface exit, keep eligible gear and drop it if killed later.

use std::{path::Path, sync::Arc};

use mirror_proto::{NetworkReader, message_id, unbatch, unpack};
use sl_game::{
    damage::{Attacker, DamageHandler, translation},
    escape,
    inventory::{Inventories, ItemData, item},
    player::{PlayerConfig, PlayerFactory},
    players::Players,
    roles::role,
    session::{Session, SessionConfig},
    spawnpoints::{HumanRoleData, RoleSpawnpoints},
    waypoints::Waypoints,
};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::{MirrorServer, ServerConfig, world::World};

#[test]
fn escape_changes_teams_and_death_drops_the_same_items() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/roles.json",
        "world/items.json",
    ]
    .map(|p| root.join(p));
    if paths.iter().any(|p| !p.exists()) {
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
    let db = sl_world::ItemDatabase::load(&paths[4], &paths[0]).unwrap();
    let mut rng = rand::thread_rng();
    let exit = [124.0, 289.0, 31.0];
    let mut session = Session::new(
        SessionConfig::default(),
        schema.clone(),
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        Waypoints::from_net_ids(vec![(100, exit)]),
        None,
        20,
    );
    session.set_inventories(Inventories::new(items));
    let mut pickup_templates = std::collections::HashMap::new();
    for (&id, item) in &db.available(0) {
        if let Some(template) = item
            .pickup
            .as_ref()
            .and_then(|p| p.asset_id)
            .and_then(|id| templates.prefabs.get(&id))
        {
            session.add_pickup_template(id, template.clone(), Some(item.weight.kg()));
            pickup_templates.insert(id, template);
        }
    }

    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let mut players = Players::new(
        PlayerFactory::new(schema, &templates, PlayerConfig::default(), 0).unwrap(),
        "salt".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    let ready = [(1, "Class-D".into()), (2, "Scientist".into())];
    for (conn, role) in [(1, role::CLASS_D), (2, role::SCIENTIST)] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
        session.set_role(conn, role, &players, &mut world, &mut server, 1.0, &mut rng);
        assert!(session.teleport(conn, exit, &mut server, 1.1));
    }
    let inv = session.inventories_mut().unwrap();
    inv.give(1, item::COIN, 1, &players, &mut world, &mut server, 1.2);
    inv.give(
        1,
        item::ARMOR_LIGHT,
        1,
        &players,
        &mut world,
        &mut server,
        1.2,
    );
    inv.give(1, item::AMMO_9, 15, &players, &mut world, &mut server, 1.2);
    let carried = inv.items(1);
    let coin = carried.iter().find(|(_, t)| *t == item::COIN).unwrap().0;
    let light_armor = carried
        .iter()
        .find(|(_, t)| *t == item::ARMOR_LIGHT)
        .unwrap()
        .0;

    server.set_ready(1);
    server.set_ready(2);
    session.update(&players, &mut world, &mut server, &ready, 10.0);
    session.update(&players, &mut world, &mut server, &ready, 10.99);
    assert_eq!(session.role(1).unwrap().role, role::CLASS_D);
    assert_eq!(session.role(2).unwrap().role, role::SCIENTIST);
    session.update(&players, &mut world, &mut server, &ready, 11.05);
    assert_eq!(session.role(1).unwrap().role, role::CHAOS_CONSCRIPT);
    assert_eq!(session.role(2).unwrap().role, role::NTF_SPECIALIST);
    let inv = session.inventories().unwrap();
    assert!(inv.items(1).contains(&(coin, item::COIN)));
    assert_eq!(inv.reserve_ammo(1, item::AMMO_9), 15);
    let ak = inv
        .items(1)
        .into_iter()
        .find(|(_, t)| *t == item::GUN_AK)
        .unwrap()
        .0;
    let original_magazine = inv.firearms.get(ak).unwrap().magazine_ammo();
    assert!(!inv.contains_serial(light_armor));

    let mut notices = Vec::new();
    let mut objective_completions = Vec::new();
    server.broadcast(11.05, |_| Vec::new());
    while let Some(transmission) = server.poll_transmit() {
        for message in unbatch(&transmission.data).unwrap().1 {
            let (id, payload) = unpack(message).unwrap();
            if id == message_id(escape::MESSAGE) {
                let mut reader = NetworkReader::new(payload);
                notices.push((
                    transmission.conn,
                    reader.read_u8().unwrap(),
                    reader.read_u16().unwrap(),
                ));
                assert_eq!(reader.remaining(), 0);
            } else if id == message_id(sl_game::objectives::COMPLETION_MESSAGE) {
                let mut reader = NetworkReader::new(payload);
                objective_completions.push((
                    reader.read_i32().unwrap(),
                    reader.read_f32().unwrap(),
                    reader.read_f32().unwrap(),
                ));
            }
        }
    }
    assert_eq!(
        notices,
        vec![
            (1, escape::Scenario::ClassD as u8, 11),
            (2, escape::Scenario::Scientist as u8, 11)
        ]
    );
    assert_eq!(
        objective_completions,
        [
            (1, 5.0, -20.0),
            (1, 5.0, -30.0),
            (1, 5.0, -20.0),
            (1, 5.0, -30.0)
        ]
    );

    let handler = DamageHandler::scp_kill(
        Attacker {
            net_id: 0,
            player_id: 0,
            nickname: "SCP".into(),
            role: sl_game::scp173::ROLE,
            unit_name_id: 0,
        },
        translation::SCP173,
    );
    assert!(session.kill(1, &handler, &players, &mut world, &mut server, 12.0));
    assert_eq!(session.role(1).unwrap().role, role::SPECTATOR);
    let inv = session.inventories().unwrap();
    assert!(inv.items(1).is_empty());
    assert_eq!(inv.reserve_ammo(1, item::AMMO_9), 0);
    assert_eq!(
        inv.firearms.get(ak).unwrap().magazine_ammo(),
        original_magazine
    );

    let spawned = |item: i32| {
        let template = pickup_templates[&item];
        let (index, info) = template
            .behaviours
            .iter()
            .enumerate()
            .find_map(|(i, b)| b.sync_var_index("Info").map(|v| (i, v)))
            .unwrap();
        world
            .objects()
            .filter(move |(_, o)| o.asset_id == template.asset_id)
            .map(move |(_, o)| {
                let vars = &o.components[index].state().sync_vars;
                let mut r = NetworkReader::new(vars.get(info));
                assert_eq!(r.read_i8().unwrap() as i32, item);
                let ammo = template.behaviours[index]
                    .sync_var_index("SavedAmmo")
                    .map(|v| NetworkReader::new(vars.get(v)).read_u16().unwrap());
                (r.read_u16().unwrap(), ammo)
            })
    };
    assert_eq!(
        spawned(item::ARMOR_LIGHT).collect::<Vec<_>>(),
        [(light_armor, None)]
    );
    assert_eq!(spawned(item::COIN).collect::<Vec<_>>(), [(coin, None)]);
    assert_eq!(spawned(item::GUN_AK).collect::<Vec<_>>(), [(ak, None)]);
    assert_eq!(
        spawned(item::AMMO_9)
            .map(|(_, amount)| amount)
            .collect::<Vec<_>>(),
        [Some(15)]
    );
    // The normal DisarmMessage path must feed restrained escapes.
    let disarm = |target: u32, cuff: bool| {
        let mut w = mirror_proto::NetworkWriter::new();
        w.write_u32(target).write_bool(cuff);
        w.into_bytes()
    };
    server.set_ready(1);
    server.set_ready(2);
    session.set_role(
        1,
        role::CLASS_D,
        &players,
        &mut world,
        &mut server,
        20.0,
        &mut rng,
    );
    session.set_role(
        2,
        role::FACILITY_GUARD,
        &players,
        &mut world,
        &mut server,
        20.0,
        &mut rng,
    );
    let gun = session
        .inventories()
        .unwrap()
        .items(2)
        .into_iter()
        .find(|(_, t)| *t == item::GUN_FSP9)
        .unwrap()
        .0;
    session
        .inventories_mut()
        .unwrap()
        .select(2, &gun.to_le_bytes(), &players, &mut world)
        .unwrap();
    session.teleport(1, exit, &mut server, 20.0);
    session.teleport(2, exit, &mut server, 20.0);
    let target = players.get(1).unwrap().net_id;
    assert!(!session.on_disarm(2, &[1, 2], &players, &mut server, 21.0));
    assert!(session.on_disarm(2, &disarm(target, true), &players, &mut server, 21.0));
    assert!(session.is_disarmed(1));
    assert!(!session.can_interact(1));
    session.config.allow_disarmed_interaction = true;
    assert!(session.can_interact(1));
    session.config.allow_disarmed_interaction = false;
    let inventory_before_search = session.inventories().unwrap().items(1);
    let mut search = mirror_proto::NetworkWriter::new();
    search
        .write_u8(7)
        .write_u32(0)
        .write_f64(21.0)
        .write_f64(22.0);
    assert!(session.on_search(
        1,
        message_id(sl_game::pickups::SEARCH_REQUEST),
        search.as_bytes(),
        &mut world,
        &mut server,
        21.0,
    ));
    assert!(!session.on_search(
        1,
        message_id(sl_game::pickups::SEARCH_REQUEST),
        &[7, 0],
        &mut world,
        &mut server,
        21.1,
    ));
    session.update(&players, &mut world, &mut server, &ready, 22.0);
    assert_eq!(
        session.inventories().unwrap().items(1),
        inventory_before_search
    );
    session.update(&players, &mut world, &mut server, &ready, 22.1);
    session.config.cuffed_escape_changes_team = false;
    session.update(&players, &mut world, &mut server, &ready, 30.1);
    assert_eq!(session.role(1).unwrap().role, role::CLASS_D);
    session.config.cuffed_escape_changes_team = true;
    session.update(&players, &mut world, &mut server, &ready, 30.2);
    assert_eq!(session.role(1).unwrap().role, role::NTF_PRIVATE);
    assert!(!session.is_disarmed(1));
    assert!(session.can_interact(1));

    session.set_role(
        1,
        role::SCIENTIST,
        &players,
        &mut world,
        &mut server,
        40.0,
        &mut rng,
    );
    session.set_role(
        2,
        role::CHAOS_RIFLEMAN,
        &players,
        &mut world,
        &mut server,
        40.0,
        &mut rng,
    );
    let gun = session
        .inventories()
        .unwrap()
        .items(2)
        .into_iter()
        .find(|(_, t)| *t == item::GUN_AK)
        .unwrap()
        .0;
    session
        .inventories_mut()
        .unwrap()
        .select(2, &gun.to_le_bytes(), &players, &mut world)
        .unwrap();
    session.teleport(1, exit, &mut server, 40.0);
    session.teleport(2, exit, &mut server, 40.0);
    assert!(session.on_disarm(2, &disarm(target, true), &players, &mut server, 41.0));
    assert!(session.is_disarmed(1));
    session.update(&players, &mut world, &mut server, &ready, 41.1);
    assert!(session.inventories().unwrap().items(1).is_empty());
    session.update(&players, &mut world, &mut server, &ready, 50.1);
    assert_eq!(session.role(1).unwrap().role, role::CHAOS_CONSCRIPT);
    assert!(!session.is_disarmed(1));

    let mut cuffed_notices = Vec::new();
    server.broadcast(50.2, |_| Vec::new());
    while let Some(tx) = server.poll_transmit() {
        for message in unbatch(&tx.data).unwrap().1 {
            let (id, payload) = unpack(message).unwrap();
            if id == message_id(escape::MESSAGE) {
                cuffed_notices.push(payload[0]);
            }
        }
    }
    assert_eq!(
        cuffed_notices,
        [
            escape::Scenario::CuffedClassD as u8,
            escape::Scenario::CuffedScientist as u8
        ]
    );

    // Losing contact with the escort or its inventory releases custody.
    session.set_role(
        1,
        role::SCIENTIST,
        &players,
        &mut world,
        &mut server,
        60.0,
        &mut rng,
    );
    session.teleport(1, exit, &mut server, 60.0);
    session.teleport(2, exit, &mut server, 60.0);
    session.on_disarm(2, &disarm(target, true), &players, &mut server, 61.0);
    assert!(session.is_disarmed(1));
    session.on_disarm(2, &disarm(target, false), &players, &mut server, 62.0);
    assert!(!session.is_disarmed(1));
    session.on_disarm(2, &disarm(target, true), &players, &mut server, 63.0);
    session.teleport(2, [exit[0] + 100.0, exit[1], exit[2]], &mut server, 63.1);
    session.update(&players, &mut world, &mut server, &ready, 63.2);
    assert!(!session.is_disarmed(1));
    session.teleport(2, exit, &mut server, 64.0);
    session.on_disarm(2, &disarm(target, true), &players, &mut server, 64.0);
    assert!(session.is_disarmed(1));
    session.set_role(
        2,
        role::SPECTATOR,
        &players,
        &mut world,
        &mut server,
        64.1,
        &mut rng,
    );
    session.update(&players, &mut world, &mut server, &ready, 64.2);
    assert!(!session.is_disarmed(1));
    session.set_role(
        2,
        role::CHAOS_RIFLEMAN,
        &players,
        &mut world,
        &mut server,
        65.0,
        &mut rng,
    );
    session.teleport(2, exit, &mut server, 65.0);
    // A weapon must be in hand to initiate custody.
    session.on_disarm(2, &disarm(target, true), &players, &mut server, 66.0);
    assert!(!session.is_disarmed(1));
    let gun = session
        .inventories()
        .unwrap()
        .items(2)
        .into_iter()
        .find(|(_, t)| *t == item::GUN_AK)
        .unwrap()
        .0;
    session
        .inventories_mut()
        .unwrap()
        .select(2, &gun.to_le_bytes(), &players, &mut world)
        .unwrap();
    session.on_disarm(2, &disarm(target, true), &players, &mut server, 67.0);
    assert!(session.is_disarmed(1));
    session
        .inventories_mut()
        .unwrap()
        .select(2, &[0, 0], &players, &mut world)
        .unwrap();
    session.update(&players, &mut world, &mut server, &ready, 67.1);
    assert!(
        session.is_disarmed(1),
        "holstering retains custody while a weapon is carried"
    );
    session
        .inventories_mut()
        .unwrap()
        .release_item(2, gun, &players, &mut world, &mut server, 67.2)
        .unwrap();
    session.update(&players, &mut world, &mut server, &ready, 67.3);
    assert!(
        !session.is_disarmed(1),
        "losing the last carried weapon releases custody"
    );
}
