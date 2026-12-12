//! SCP-1853 through `Session`: the item raises the effect intensity over its danger stacks,
//! damage feeds `PlayerDamagedDanger`, a cola together with it forces `Poisoned`, and the poison
//! ticks its doubling curve. Needs the extracted data (skipped otherwise).

use std::path::Path;
use std::sync::Arc;

use mirror_proto::NetworkWriter;
use sl_game::damage::{Attacker, DamageHandler, Kind};
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::Waypoints;
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{MirrorServer, ServerConfig};

fn request(serial: u16, start: bool) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u8(if start { 0 } else { 1 }).write_u16(serial);
    w.into_bytes()
}

fn select(session: &mut Session, serial: u16, players: &Players, world: &mut World) -> bool {
    let mut w = NetworkWriter::new();
    w.write_u16(serial);
    session
        .inventories_mut()
        .unwrap()
        .select(1, w.as_bytes(), players, world)
        .is_some()
}

fn hurt(
    session: &mut Session,
    players: &Players,
    world: &mut World,
    server: &mut MirrorServer,
    now: f64,
    damage: f32,
) {
    let handler = DamageHandler {
        attacker: Some(Attacker {
            net_id: 0,
            player_id: 0,
            nickname: "test".into(),
            role: 0,
            unit_name_id: 0,
        }),
        damage,
        kind: Kind::Scp { translation: 16 },
    };
    session.deal_damage(1, handler, None, players, world, server, now);
}

/// Gives `item_type`, selects it and starts its use.
fn use_item(
    session: &mut Session,
    players: &Players,
    world: &mut World,
    server: &mut MirrorServer,
    item_type: i32,
    now: f64,
) {
    session
        .inventories_mut()
        .unwrap()
        .give(1, item_type, 1, players, world, server, now);
    let serial = session
        .inventories()
        .unwrap()
        .items(1)
        .iter()
        .rev()
        .find(|(_, held)| *held == item_type)
        .unwrap()
        .0;
    assert!(select(session, serial, players, world));
    assert!(session.on_usable(1, &request(serial, true), server, now + 0.1));
}

#[test]
fn scp1853_raises_the_effect_and_the_danger_stacks() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    if !root.join("world/items.json").exists() {
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let data =
        ItemData::parse(&std::fs::read_to_string(root.join("world/items.json")).unwrap()).unwrap();
    let map_data = MapGenData::load(root.join("world/mapgen.json")).unwrap();
    let facility = MapGenerator::new(&map_data).unwrap().generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(root.join("world/roles.json")).unwrap())
            .unwrap();
    let mut rng = rand::thread_rng();
    let mut session = Session::new(
        SessionConfig::default(),
        schema.clone(),
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        Waypoints::from_net_ids(vec![]),
        None,
        20,
    );
    session.set_inventories(Inventories::new(data));
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let mut players = Players::new(
        PlayerFactory::new(schema, &templates, PlayerConfig::default(), 0).unwrap(),
        "salt".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    server.on_connected(1, 0.0);
    players
        .on_add_player(&mut world, &mut server, 1, 0.0)
        .unwrap()
        .unwrap();
    session.on_player_added(1);
    session.set_role(1, 1, &players, &mut world, &mut server, 0.0, &mut rng);
    session.update(&players, &mut world, &mut server, &[], 0.0);
    hurt(&mut session, &players, &mut world, &mut server, 0.0, 20.0);
    assert_eq!(session.health(1).unwrap().health, 80.0);

    let effect_component = players
        .factory
        .component_index("PlayerEffectsController")
        .unwrap() as usize;
    let intensity = |world: &World, name: &str| {
        let index = players.factory.effect_index(name).unwrap();
        world
            .get(players.get(1).unwrap().net_id)
            .unwrap()
            .components[effect_component]
            .state()
            .lists[0]
            .items()[index][0]
    };
    let health = |session: &Session| session.health(1).unwrap().health;

    // `Scp1853Item`: a 2.88 s use with a 2.35 s activation time. `OnEffectsActivated` enables
    // the effect at intensity 1 and `Scp1853.Update` raises it to 4 (`1` danger).
    use_item(
        &mut session,
        &players,
        &mut world,
        &mut server,
        item::SCP1853,
        1.0,
    );
    session.update(&players, &mut world, &mut server, &[], 3.6);
    assert_eq!(intensity(&world, "CustomPlayerEffects.Scp1853"), 4);
    let info = session.danger_info(1, "unit", 3.8).unwrap();
    assert!(
        info.contains("has <color=#65dbeb>1</color> danger stacks. <color=#80eb65>x1</color>"),
        "{info}"
    );

    // 25 health damage is two full steps: `PlayerDamagedDanger` adds 0.5 danger, so the effect
    // climbs to intensity 6 (1.5 danger, still no stat boost).
    hurt(&mut session, &players, &mut world, &mut server, 3.7, 25.0);
    session.update(&players, &mut world, &mut server, &[], 3.8);
    assert_eq!(intensity(&world, "CustomPlayerEffects.Scp1853"), 6);
    let info = session.danger_info(1, "unit", 3.6).unwrap();
    assert!(info.contains("x1</color> stat boost"), "{info}");
    assert!(
        info.contains("PlayerDamagedDanger:</color> 0.5 danger stacks"),
        "{info}"
    );

    // The booster's own use finishes at 3.98, which must be processed before the next one.
    session.update(&players, &mut world, &mut server, &[], 4.0);
    // SCP-207 activates at 4.2 + 2.9; `CokeBase.CheckConflicts` then forces `Poisoned` to 1.
    use_item(
        &mut session,
        &players,
        &mut world,
        &mut server,
        item::SCP207,
        4.1,
    );
    session.update(&players, &mut world, &mut server, &[], 7.2);
    assert_eq!(intensity(&world, "CustomPlayerEffects.Poisoned"), 1);

    // Both effects tick: SCP-207 every second, `Poisoned` every 5 s from 7.2. The cola's small
    // damage is the baseline; the poison adds 2 and then 4 on top of it.
    let mut last = health(&session);
    let mut plain = 0.0;
    let mut now = 8.2;
    for _ in 0..4 {
        session.update(&players, &mut world, &mut server, &[], now);
        let current = health(&session);
        plain = last - current;
        last = current;
        now += 1.0;
    }
    assert!(plain > 0.0, "the cola ticks damage as well");
    session.update(&players, &mut world, &mut server, &[], 12.2);
    let first = health(&session);
    assert!(
        ((last - first) - plain - 2.0).abs() < 1e-3,
        "{} -> {first}, plain {plain}",
        last
    );
    last = first;
    now = 13.2;
    for _ in 0..4 {
        session.update(&players, &mut world, &mut server, &[], now);
        last = health(&session);
        now += 1.0;
    }
    session.update(&players, &mut world, &mut server, &[], 17.2);
    let second = health(&session);
    assert!(
        ((last - second) - plain - 4.0).abs() < 1e-3,
        "{last} -> {second}, plain {plain}"
    );
}

/// Removal after a standard event: death takes the `Scp1853` effect and its
/// danger state with it (`set_role` resets effects and the tracker), and later
/// updates must not resurrect either.
#[test]
fn death_removes_the_scp1853_effect_and_its_danger_state() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    if !root.join("world/items.json").exists() {
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let data =
        ItemData::parse(&std::fs::read_to_string(root.join("world/items.json")).unwrap()).unwrap();
    let map_data = MapGenData::load(root.join("world/mapgen.json")).unwrap();
    let facility = MapGenerator::new(&map_data).unwrap().generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(root.join("world/roles.json")).unwrap())
            .unwrap();
    let mut rng = rand::thread_rng();
    let mut session = Session::new(
        SessionConfig::default(),
        schema.clone(),
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        Waypoints::from_net_ids(vec![]),
        None,
        20,
    );
    session.set_inventories(Inventories::new(data));
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let mut players = Players::new(
        PlayerFactory::new(schema, &templates, PlayerConfig::default(), 0).unwrap(),
        "salt".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    server.on_connected(1, 0.0);
    players
        .on_add_player(&mut world, &mut server, 1, 0.0)
        .unwrap()
        .unwrap();
    session.on_player_added(1);
    session.set_role(
        1,
        role::CLASS_D,
        &players,
        &mut world,
        &mut server,
        0.0,
        &mut rng,
    );
    session.update(&players, &mut world, &mut server, &[], 0.0);

    let effect_component = players
        .factory
        .component_index("PlayerEffectsController")
        .unwrap() as usize;
    let intensity = |world: &World| {
        let index = players
            .factory
            .effect_index("CustomPlayerEffects.Scp1853")
            .unwrap();
        world
            .get(players.get(1).unwrap().net_id)
            .unwrap()
            .components[effect_component]
            .state()
            .lists[0]
            .items()[index][0]
    };

    use_item(
        &mut session,
        &players,
        &mut world,
        &mut server,
        item::SCP1853,
        1.0,
    );
    session.update(&players, &mut world, &mut server, &[], 3.6);
    assert_eq!(intensity(&world), 4);
    hurt(&mut session, &players, &mut world, &mut server, 3.7, 25.0);
    session.update(&players, &mut world, &mut server, &[], 3.8);
    assert_eq!(intensity(&world), 6);
    assert!(session.danger_info(1, "unit", 3.8).is_some());

    // Lethal damage: the standard death path (kill -> spectator role change).
    hurt(&mut session, &players, &mut world, &mut server, 4.0, 1000.0);
    assert_eq!(session.role(1).unwrap().role, role::SPECTATOR);
    assert_eq!(intensity(&world), 0, "death must remove the Scp1853 effect");
    assert!(
        session.danger_info(1, "unit", 4.0).is_none(),
        "no danger report for a dead ex-user"
    );

    // Later ticks must not resurrect the effect or the danger state.
    session.update(&players, &mut world, &mut server, &[], 4.2);
    session.update(&players, &mut world, &mut server, &[], 5.0);
    assert_eq!(intensity(&world), 0);
    assert!(session.danger_info(1, "unit", 5.0).is_none());
}
