//! Proximity voice between two players: the listener's visibility controller decides the relay
//! and the listener's own zone picks its range (`FpcVisibilityController`). Needs the extracted
//! data (skipped otherwise).

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkWriter, message_id, unbatch, unpack};
use sl_game::fpc::write_player_id;
use sl_game::map::{apply_spawn_state, map_objects};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::admin::mute_flag;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::voice::{self, Channel, Frame};
use sl_game::waypoints::Waypoints;
use sl_game::zones::{Rooms, zone};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};

/// The body of `VoiceChat.Networking.VoiceMessage`: the speaker id, the channel and an Opus
/// frame, which the server treats as opaque bytes.
fn voice_payload(speaker: i32, channel: Channel) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    write_player_id(&mut w, speaker);
    w.write_u8(channel as u8)
        .write_u16(3)
        .write_bytes(&[1, 2, 3]);
    w.as_bytes().to_vec()
}

/// The voice channels `conn` received since the previous flush.
fn relayed(server: &mut MirrorServer, conn: ConnectionId, now: f64) -> Vec<Channel> {
    server.broadcast(now, |_| vec![]);
    let mut out = Vec::new();
    while let Some(t) = server.poll_transmit() {
        if t.conn != conn {
            continue;
        }
        for m in unbatch(&t.data).unwrap().1 {
            let Ok((id, body)) = unpack(m) else {
                continue;
            };
            if id == message_id(voice::MESSAGE)
                && let Some(frame) = Frame::read(body)
                && let Some(channel) = frame.channel
            {
                out.push(channel);
            }
        }
    }
    out
}

/// Teleports the speaker (2) and the listener (1) 50 m apart: inside the surface range
/// (4900 square units) but outside the indoor one (1300).
fn place(session: &mut Session, server: &mut MirrorServer, listener: [f32; 3], now: f64) {
    let speaker = [listener[0] + 50.0, listener[1], listener[2]];
    assert!(session.teleport(1, listener, server, now));
    assert!(session.teleport(2, speaker, server, now));
    // Waypoint compression keeps the requested positions to a fraction of a metre.
    for (conn, want) in [(1, listener), (2, speaker)] {
        let got = session.role(conn).unwrap().position;
        for i in 0..3 {
            assert!(
                (got[i] - want[i]).abs() < 1.0,
                "connection {conn} at {got:?}, wanted {want:?}"
            );
        }
    }
}

#[test]
fn proximity_voice_follows_the_listeners_visibility() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/roles.json",
    ]
    .map(|p| root.join(p));
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data missing");
        return;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let facility = sl_mapgen::MapGenerator::new(&sl_mapgen::MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();

    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let (mut map, _) = map_objects(&facility, &templates);
    let mut clock = 0;
    apply_spawn_state(&schema, &mut map, &mut clock).unwrap();
    let mut anchors = Vec::new();
    for o in map {
        let net_id = world.spawn(&mut server, o.object, None, 0.0);
        if o.template.net_id_waypoint {
            anchors.push((net_id, o.world_position));
        }
    }
    let mut rng = rand::thread_rng();
    let mut session = Session::new(
        SessionConfig::default(),
        schema.clone(),
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        Waypoints::from_net_ids(anchors),
        None,
        20,
    );
    session.set_rooms(Rooms::new(&facility));
    let mut players = Players::new(
        PlayerFactory::new(schema, &templates, PlayerConfig::default(), 0).unwrap(),
        "salt".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        world.on_ready(&mut server, conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
    }
    assert!(session.force_start(&mut world, 0.0));
    // The scene reload of a starting round leaves clients unready until they report back.
    for conn in [1, 2] {
        server.set_ready(conn);
    }
    let mut now = 1.0;
    session.set_role(
        1,
        role::SCIENTIST,
        &players,
        &mut world,
        &mut server,
        now,
        &mut rng,
    );
    session.set_role(
        2,
        role::CLASS_D,
        &players,
        &mut world,
        &mut server,
        now,
        &mut rng,
    );

    let indoor = facility
        .rooms
        .iter()
        .find(|r| r.zone != zone::SURFACE && r.zone != zone::NONE)
        .expect("an indoor room")
        .position;
    let surface = facility
        .rooms
        .iter()
        .find(|r| r.zone == zone::SURFACE)
        .expect("a surface room")
        .position;

    let payload = voice_payload(players.get(2).unwrap().player_id, Channel::Proximity);
    // The listener stands indoors: the speaker's 50 m exceed its 1300 square units.
    now += 0.1;
    place(&mut session, &mut server, indoor, now);
    now += 0.1;
    assert!(session.on_voice(2, &payload, &players, &mut server, now, |_| true));
    now += 0.1;
    assert!(
        relayed(&mut server, 1, now).is_empty(),
        "heard through the facility"
    );
    // The same two players on the surface: 50 m is inside the 4900 square units.
    now += 0.1;
    place(&mut session, &mut server, surface, now);
    now += 0.1;
    assert!(session.on_voice(2, &payload, &players, &mut server, now, |_| true));
    now += 0.1;
    assert_eq!(relayed(&mut server, 1, now), [Channel::Proximity]);
    // A muted speaker is not relayed at all.
    now += 0.1;
    session.set_mute_flags(2, mute_flag::LOCAL_REGULAR, &mut server, now);
    now += 0.1;
    assert!(session.on_voice(2, &payload, &players, &mut server, now, |_| true));
    now += 0.1;
    assert!(
        relayed(&mut server, 1, now).is_empty(),
        "a muted speaker was relayed"
    );
}
