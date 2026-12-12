//! A seasonal template is not enough: Coal (ItemType 57, holiday-gated and
//! absent from the oracle runtime sample) must be *created* through the
//! standard gift path — `Scp2536GiftController` grants via
//! `ServerAddItem(item, Scp2536)`, here `Inventories::add_gift_item`, the
//! entry `Session::give_gift_item` uses for reward items. Strict under
//! `SLRUSTED_STRICT_FIXTURES=1`: missing extracted data fails instead of
//! skipping. Needs the extracted data.

use std::path::Path;
use std::sync::Arc;

use sl_game::{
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
fn coal_is_created_through_the_gift_grant_path() {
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
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing seasonal gift fixtures"
        );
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
    let mut rng = rand::thread_rng();
    let mut session = Session::new(
        SessionConfig::default(),
        schema.clone(),
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        Waypoints::default(),
        None,
        20,
    );
    session.set_inventories(Inventories::new(items));
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let mut players = Players::new(
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap(),
        "salt".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    server.on_connected(1, 0.0);
    world.on_ready(&mut server, 1, 0.0);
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

    // Creation, not catalog presence: a fresh serial enters the inventory.
    let inv = session.inventories_mut().unwrap();
    let serial = inv
        .add_gift_item(1, item::COAL, &players, &mut world, &mut server, 1.0)
        .expect("coal created through the gift grant path");
    assert_ne!(serial, 0);
    assert!(inv.has_item(1, item::COAL));
    assert!(inv.items(1).contains(&(serial, item::COAL)));

    let second = inv
        .add_gift_item(1, item::COAL, &players, &mut world, &mut server, 2.0)
        .expect("second coal created through the gift grant path");
    assert_ne!(serial, second, "each grant creates a new item instance");
}
