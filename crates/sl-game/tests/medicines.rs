//! Exercise real item timings through Session, including inventory and health changes.
use mirror_proto::NetworkWriter;
use sl_game::{
    damage::{Attacker, DamageHandler, Kind},
    inventory::{Inventories, ItemData},
    player::{PlayerConfig, PlayerFactory},
    players::Players,
    session::{Session, SessionConfig},
    spawnpoints::{HumanRoleData, RoleSpawnpoints},
    waypoints::Waypoints,
};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::{MirrorServer, ServerConfig, world::World};
use std::{path::Path, sync::Arc};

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

#[test]
fn medicine_timers_cancellation_consumption_and_regeneration() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    if !root.join("world/items.json").exists() {
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let data =
        ItemData::parse(&std::fs::read_to_string(root.join("world/items.json")).unwrap()).unwrap();
    assert!(data.medicines[&34].curve.is_some(), "regenerate items.json");
    assert!(data.medicines[&17].curve.is_some());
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
    hurt(&mut session, &players, &mut world, &mut server, 0.0, 80.0);
    assert_eq!(session.health(1).unwrap().health, 20.0);
    session
        .inventories_mut()
        .unwrap()
        .give(1, 14, 1, &players, &mut world, &mut server, 0.0);
    let med = session.inventories().unwrap().items(1)[0].0;
    assert!(select(&mut session, med, &players, &mut world));
    // Other connections and forged serials cannot start a use.
    assert!(session.on_usable(2, &request(med, true), &mut server, 0.0));
    assert!(session.on_usable(1, &request(med + 100, true), &mut server, 0.0));
    session.update(&players, &mut world, &mut server, &[], 4.1);
    assert_eq!(session.health(1).unwrap().health, 20.0);
    assert!(session.on_usable(1, &request(med, true), &mut server, 5.0));
    assert!(!select(&mut session, 0, &players, &mut world));
    assert!(
        session
            .inventories_mut()
            .unwrap()
            .release_item(1, med, &players, &mut world, &mut server, 5.1)
            .is_none()
    );
    assert!(session.on_usable(1, &request(med, false), &mut server, 6.0));
    session.update(&players, &mut world, &mut server, &[], 10.0);
    assert_eq!(session.health(1).unwrap().health, 20.0);
    assert_eq!(session.inventories().unwrap().items(1).len(), 1);
    assert!(session.on_usable(1, &request(med, true), &mut server, 11.0));
    // A late cancel cannot defeat activation; a delayed update still heals only once.
    assert!(session.on_usable(1, &request(med, false), &mut server, 14.0));
    session.update(&players, &mut world, &mut server, &[], 15.1);
    assert_eq!(session.health(1).unwrap().health, 85.0);
    assert!(session.inventories().unwrap().items(1).is_empty());
    assert!(session.inventories().unwrap().current(1).is_none());
    session.on_usable(1, &request(med, true), &mut server, 16.0);
    session.update(&players, &mut world, &mut server, &[], 21.0);
    assert_eq!(session.health(1).unwrap().health, 85.0);

    session
        .inventories_mut()
        .unwrap()
        .give(1, 34, 1, &players, &mut world, &mut server, 22.0);
    let pill = session.inventories().unwrap().items(1)[0].0;
    assert!(select(&mut session, pill, &players, &mut world));
    hurt(&mut session, &players, &mut world, &mut server, 22.0, 65.0);
    session.on_usable(1, &request(pill, true), &mut server, 22.0);
    session.update(&players, &mut world, &mut server, &[], 22.9);
    assert!(
        select(&mut session, 0, &players, &mut world),
        "can holster after activation"
    );
    session.update(&players, &mut world, &mut server, &[], 23.0);
    assert!(session.inventories().unwrap().items(1).is_empty());
    session.update(&players, &mut world, &mut server, &[], 38.0);
    let healed = session.health(1).unwrap().health;
    assert!(
        (69.0..=71.0).contains(&healed),
        "painkillers restored {healed}"
    );
    // Resetting the role clears regeneration and an in-progress use.
    session
        .inventories_mut()
        .unwrap()
        .give(1, 17, 1, &players, &mut world, &mut server, 39.0);
    assert!(session.inventories().unwrap().can_collect(1, 17));
    let scp500 = session.inventories().unwrap().items(1)[0].0;
    assert!(select(&mut session, scp500, &players, &mut world));
    session.on_usable(1, &request(scp500, true), &mut server, 39.0);
    session.update(&players, &mut world, &mut server, &[], 39.9);
    assert_eq!(
        session.health(1).unwrap().health,
        100.0,
        "instant healing is capped"
    );
    hurt(&mut session, &players, &mut world, &mut server, 40.0, 80.0);
    session.update(&players, &mut world, &mut server, &[], 50.0);
    assert!(
        session.health(1).unwrap().health > 95.0,
        "SCP-500 curve regenerates health"
    );
    session
        .inventories_mut()
        .unwrap()
        .give(1, 34, 1, &players, &mut world, &mut server, 51.0);
    let pill = session.inventories().unwrap().items(1)[0].0;
    assert!(select(&mut session, pill, &players, &mut world));
    session.on_usable(1, &request(pill, true), &mut server, 51.0);
    session.update(&players, &mut world, &mut server, &[], 51.9);
    session.set_role(1, 1, &players, &mut world, &mut server, 52.0, &mut rng);
    hurt(&mut session, &players, &mut world, &mut server, 52.1, 80.0);
    session.update(&players, &mut world, &mut server, &[], 70.0);
    assert_eq!(session.health(1).unwrap().health, 20.0);
    assert!(session.inventories().unwrap().items(1).is_empty());

    // Adrenaline: no healing, 40 AHP that takes 70% of damage and decays 1.2 per second.
    // `Adrenaline.OnEffectsActivated` also disables SCP-939's amnestic vision overlay.
    assert!(session.enable_effect(1, "AmnesiaVision", 30.0, &players, &mut world));
    assert!(session.effect_intensity(1, "AmnesiaVision") > 0);
    session
        .inventories_mut()
        .unwrap()
        .give(1, 33, 1, &players, &mut world, &mut server, 71.0);
    let adrenaline = session.inventories().unwrap().items(1)[0].0;
    assert!(select(&mut session, adrenaline, &players, &mut world));
    session.on_usable(1, &request(adrenaline, true), &mut server, 71.0);
    session.update(&players, &mut world, &mut server, &[], 71.95);
    let effect_component = players
        .factory
        .component_index("PlayerEffectsController")
        .unwrap() as usize;
    let invigorated = players
        .factory
        .effect_index("CustomPlayerEffects.Invigorated")
        .unwrap();
    let effect_intensity = |world: &World| {
        world
            .get(players.get(1).unwrap().net_id)
            .unwrap()
            .components[effect_component]
            .state()
            .lists[0]
            .items()[invigorated][0]
    };
    assert_eq!(effect_intensity(&world), 1);
    assert_eq!(
        session.effect_intensity(1, "AmnesiaVision"),
        0,
        "adrenaline clears the amnestic cloud overlay"
    );
    let h = session.health(1).unwrap();
    assert_eq!(h.health, 20.0);
    assert!((h.ahp.value() - 40.0).abs() < 1e-3, "{}", h.ahp.value());
    // A wall second advances only 0.01 s of Unity-scaled AHP decay while idle.
    session.update_with_simulation(&players, &mut world, &mut server, &[], 72.0, 71.96, 0.01);
    let h = session.health(1).unwrap();
    assert!((h.ahp.value() - 39.988).abs() < 0.002, "{}", h.ahp.value());
    assert_eq!(effect_intensity(&world), 1);
    hurt(&mut session, &players, &mut world, &mut server, 72.0, 10.0);
    let h = session.health(1).unwrap();
    assert!((h.health - 17.0).abs() < 1e-3, "{}", h.health);
    assert!((h.ahp.value() - 33.0).abs() < 0.1, "{}", h.ahp.value());
    session.update(&players, &mut world, &mut server, &[], 75.0);
    assert_eq!(effect_intensity(&world), 1);
    assert!(session.inventories().unwrap().items(1).is_empty());
    session.update(&players, &mut world, &mut server, &[], 80.0);
    assert_eq!(effect_intensity(&world), 0);
    let left = session.health(1).unwrap().ahp.value();
    assert!(left > 20.0 && left < 30.0, "decayed to {left}");
}
