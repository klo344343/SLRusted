//! Player objects against the official server's spawns.json (skipped when the data is absent).

use std::path::Path;
use std::sync::Arc;

use mirror_proto::component::serialize_component;
use mirror_proto::{NetworkReader, NetworkWriter};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_net::world::NetObject;
use sl_proto::{Schema, Templates};

fn data() -> Option<(PlayerFactory, serde_json::Value)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("oracle-spawns/spawns.json"),
    ];
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data or oracle spawns.json missing");
        return None;
    }
    let schema = Arc::new(Schema::load(&paths[0]).unwrap());
    let templates = Templates::load(&schema, &paths[1]).unwrap();
    let factory = PlayerFactory::new(schema, &templates, PlayerConfig::default(), 0).unwrap();
    let oracle = serde_json::from_str(&std::fs::read_to_string(&paths[2]).unwrap()).unwrap();
    Some((factory, oracle))
}

fn assert_matches(object: &NetObject, oracle: &serde_json::Value) {
    let theirs = oracle["behaviours"].as_array().unwrap();
    assert_eq!(object.components.len(), theirs.len());
    for (c, o) in object.components.iter().zip(theirs) {
        let mut w = NetworkWriter::new();
        serialize_component(&**c, &mut w, true);
        let ours: String = w.as_bytes().iter().map(|b| format!("{b:02X}")).collect();
        assert_eq!(ours, o["initial"].as_str().unwrap(), "{}", o["script"]);
    }
}

#[test]
fn fresh_player_matches() {
    let Some((factory, oracle)) = data() else {
        return;
    };
    assert_eq!(factory.effect_count(), 56);
    // The oracle instantiated its player after the host (player id 1).
    let player = factory.instantiate(2).unwrap();
    assert_matches(&player, &oracle["player_prefab"]);
}

#[test]
fn host_player_matches() {
    let Some((mut factory, oracle)) = data() else {
        return;
    };
    let host = oracle["spawned"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["object"].as_str().unwrap().starts_with("Player"))
        .unwrap();
    let payload = |script: &str| -> Vec<u8> {
        let component = host["behaviours"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["script"] == script)
            .unwrap();
        let hex = component["initial"].as_str().unwrap();
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    };
    // The leading byte is Mirror's component safety byte. Use the reference server's
    // configuration and clock as inputs before comparing all replicated component bytes.
    let settings = payload("CharacterClassManager");
    let mut settings = NetworkReader::new(&settings[1..]);
    factory.config.pastebin = settings.read_string().unwrap().unwrap_or_default();
    factory.config.slots = settings.read_u16().unwrap();
    let encryption = payload("EncryptedChannelManager");
    let salt = NetworkReader::new(&encryption[1..])
        .read_string()
        .unwrap()
        .unwrap();
    let time = payload("ServerTime");
    let startup_seconds = NetworkReader::new(&time[1..]).read_i32().unwrap();

    let mut player = factory.instantiate(1).unwrap();
    // The oracle server has no override password (`OverridePasswordEnabled` false).
    factory.start(&mut player, true, &salt, false).unwrap();
    factory
        .set_server_time(&mut player, startup_seconds)
        .unwrap();
    assert_matches(&player, host);
}

#[test]
fn join_flow_spawns_host_and_player() {
    use mirror_proto::{Message, unbatch};
    use sl_game::players::Players;
    use sl_net::world::World;
    use sl_net::{MirrorServer, ServerConfig};

    let Some((factory, _)) = data() else { return };
    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let mut players = Players::new(factory, "salt".into());
    let host = players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    assert_eq!((host.net_id, host.player_id), (1, 1));
    players.update(&mut world, 0.02).unwrap();

    server.on_connected(1, 1.0);
    let joined = players
        .on_add_player(&mut world, &mut server, 1, 1.0)
        .unwrap()
        .unwrap();
    assert_eq!(joined.player_id, 2);
    players.update(&mut world, 1.03).unwrap();

    // Deltas wait for syncInterval (0.1 s) after the first observer cleared the dirty state.
    server.broadcast(1.2, |conn| world.entity_states(conn, 1.2));
    let mut messages = Vec::new();
    while let Some(t) = server.poll_transmit() {
        for m in unbatch(&t.data).unwrap().1 {
            messages.push(Message::decode(m).unwrap().unwrap());
        }
    }
    let spawns: Vec<(u32, bool)> = messages
        .iter()
        .filter_map(|m| match m {
            Message::Spawn(s) => Some((s.net_id, s.is_local_player)),
            _ => None,
        })
        .collect();
    assert_eq!(spawns, vec![(host.net_id, false), (joined.net_id, true)]);
    // Start ran on the next frame: the joined player's inventory modifiers and the host's time
    // reach the client as entity states.
    let states: Vec<u32> = messages
        .iter()
        .filter_map(|m| match m {
            Message::EntityState { net_id, .. } => Some(*net_id),
            _ => None,
        })
        .collect();
    assert_eq!(states, vec![host.net_id, joined.net_id]);

    players.on_disconnected(&mut world, &mut server, 1, 2.0);
    assert!(world.get(joined.net_id).is_none());
}
