use mirror_proto::{NetworkReader, NetworkWriter, message_id, unpack};
use sl_game::{
    inventory::{Inventories, ItemData, level_permissions},
    item_states::RADIO_STATUS,
    keycards::CardOptions,
    player::{PlayerConfig, PlayerFactory},
    players::Players,
};
use sl_net::{MirrorServer, ServerConfig, world::World};
use std::{path::Path, sync::Arc};

fn select(inv: &mut Inventories, conn: i32, serial: u16, players: &Players, world: &mut World) {
    let mut w = NetworkWriter::new();
    w.write_u16(serial);
    assert!(inv.select(conn, w.as_bytes(), players, world).is_some());
}

#[test]
fn cards_radio_lights_and_coin_keep_serial_state_and_validate_ownership() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    if !root.join("world/items.json").exists() {
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let json = std::fs::read_to_string(root.join("world/items.json")).unwrap();
    let data = ItemData::parse(&json).unwrap();
    assert_eq!(data.radio_idle_costs.len(), 2, "regenerate items.json");
    assert!(data.card_variant_counts[&63].1 > 1);
    assert!(data.card_variant_counts[&64].0 > 1);
    let mut inv = Inventories::new(data);
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let mut players = Players::new(
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap(),
        "salt".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        inv.grant_loadout(conn, 1, &players, &mut world, &mut server, 0.0);
    }
    for item_type in 63..=66 {
        let options = CardOptions {
            name: Some("Engineer".into()),
            holder: Some("Tester".into()),
            label: Some("Security".into()),
            serial_number: Some("123456".into()),
            containment: 3,
            armory: 2,
            admin: 1,
            permission_color: Some([1, 2, 3, 255]),
            tint: Some([10, 20, 30, 255]),
            label_color: Some([200, 201, 202, 255]),
            rank: if item_type == 63 { 2 } else { 0 },
            wear: if item_type == 64 { 3 } else { 0 },
        };
        let serial = inv
            .give_card(
                1,
                item_type,
                &options,
                &players,
                &mut world,
                &mut server,
                0.0,
            )
            .unwrap();
        select(&mut inv, 1, serial, &players, &mut world);
        assert_eq!(inv.held_permissions(1), level_permissions(3, 2, 1));
        let before = inv
            .item_snapshots()
            .into_iter()
            .find(|m| unpack(m).unwrap().1[..2] == serial.to_le_bytes())
            .unwrap();
        let mut r = NetworkReader::new(unpack(&before).unwrap().1);
        assert_eq!(r.read_u16().unwrap(), serial);
        let length = r.read_i32().unwrap() as usize;
        assert_eq!(length, r.remaining());
        assert_eq!(r.read_string().unwrap().as_deref(), Some("Engineer"));
        assert_eq!(r.read_u16().unwrap(), level_permissions(3, 2, 1));
        assert!(r.read_bool().unwrap());
        assert_eq!(r.read_bytes(4).unwrap(), [1, 2, 3, 255]);
        assert_eq!(
            inv.release_item(1, serial, &players, &mut world, &mut server, 1.0),
            Some(item_type)
        );
        assert!(inv.collect(2, serial, item_type, &players, &world, &mut server, 1.0));
        select(&mut inv, 2, serial, &players, &mut world);
        assert_eq!(inv.held_permissions(2), level_permissions(3, 2, 1));
        assert!(
            inv.item_snapshots().contains(&before),
            "late join and transfer preserve details"
        );
        inv.release_item(2, serial, &players, &mut world, &mut server, 1.0);
    }
    let bad = CardOptions {
        rank: 255,
        ..Default::default()
    };
    let len = inv.items(1).len();
    assert!(
        inv.give_card(1, 63, &bad, &players, &mut world, &mut server, 1.0)
            .is_err()
    );
    assert_eq!(
        inv.items(1).len(),
        len,
        "invalid card is rejected before allocation"
    );

    let radio = inv
        .give(1, 12, 1, &players, &mut world, &mut server, 1.0)
        .unwrap();
    assert!(inv.on_radio_command(1, &[2])); // long range wraps to short (15.0: two ranges)
    inv.update(600.0); // SR idle 1.2 percent/minute * ten minutes * 0.5 held factor = 6 percent
    let messages = inv.radio_snapshots(&players);
    let (id, bytes) = unpack(&messages[0]).unwrap();
    assert_eq!(id, message_id(RADIO_STATUS));
    let mut r = NetworkReader::new(bytes);
    assert_eq!(r.read_i8().unwrap(), 0);
    let battery = r.read_u8().unwrap();
    assert!((93..=95).contains(&battery));
    assert_eq!(r.read_u32().unwrap(), players.get(1).unwrap().net_id);
    inv.release_item(1, radio, &players, &mut world, &mut server, 600.0);
    assert!(inv.collect(2, radio, 12, &players, &world, &mut server, 600.0));
    let after = inv.radio_snapshots(&players);
    let mut r = NetworkReader::new(unpack(&after[0]).unwrap().1);
    assert_eq!(r.read_i8().unwrap(), 0);
    assert_eq!(r.read_u8().unwrap(), battery);
    assert_eq!(r.read_u32().unwrap(), players.get(2).unwrap().net_id);
    assert!(inv.on_radio_command(2, &[1]));
    let raw: serde_json::Value = serde_json::from_str(&json).unwrap();
    let radio_asset = raw["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["item_type"] == 12)
        .unwrap()["pickup"]["asset_id"]
        .as_u64()
        .unwrap() as u32;
    let t = &templates.prefabs[&radio_asset];
    let mut object = sl_game::objects::instantiate(t);
    inv.apply_pickup_state(&schema, t, &mut object, radio)
        .unwrap();
    let component = t
        .behaviour_index("InventorySystem.Items.Radio.RadioPickup")
        .unwrap();
    let b = &t.behaviours[component];
    assert_eq!(
        object.components[component]
            .state()
            .sync_vars
            .get(b.sync_var_index("SavedEnabled").unwrap()),
        [0]
    );
    assert_eq!(
        object.components[component]
            .state()
            .sync_vars
            .get(b.sync_var_index("SavedRange").unwrap()),
        [0]
    );
    let disabled = inv.radio_snapshots(&players);
    assert_eq!(unpack(&disabled[0]).unwrap().1[0], 255);
    assert!(!inv.on_radio_command(2, &[3]));
    assert!(!inv.on_radio_command(2, &[0, 0]));

    let light = inv
        .give(1, 15, 1, &players, &mut world, &mut server, 601.0)
        .unwrap();
    select(&mut inv, 1, light, &players, &mut world);
    let mut w = NetworkWriter::new();
    w.write_u16(light).write_bool(false);
    inv.take_item_messages();
    assert!(inv.on_light(2, w.as_bytes()));
    assert!(
        inv.take_item_messages().is_empty(),
        "cannot toggle somebody else's light"
    );
    assert!(inv.on_light(1, w.as_bytes()));
    let snapshot = sl_game::item_states::light_message(light, false);
    assert!(inv.item_snapshots().contains(&snapshot));
    assert!(inv.take_item_messages().contains(&snapshot));

    let coin = inv
        .give(1, 35, 1, &players, &mut world, &mut server, 602.0)
        .unwrap();
    select(&mut inv, 1, coin, &players, &mut world);
    inv.take_outbox();
    let mut w = NetworkWriter::new();
    sl_game::firearms::write_autosync(&mut w, coin, 35, &[]);
    inv.on_autosync(2, w.as_bytes(), 602.0).unwrap();
    assert!(inv.take_outbox().is_empty());
    inv.on_autosync(1, w.as_bytes(), 602.0).unwrap();
    assert_eq!(inv.take_outbox().len(), 1);
    inv.on_autosync(1, w.as_bytes(), 602.1).unwrap();
    assert!(inv.take_outbox().is_empty(), "coin flip cooldown");
}
