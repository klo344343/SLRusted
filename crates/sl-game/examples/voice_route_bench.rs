//! Deterministic owner-side voice routing fixture with synthetic ready Mirror connections.
//! No UDP, client simulation, codec or network delivery is measured.
use mirror_proto::{NetworkWriter, message_id, unbatch, unpack};
use sl_game::{
    fpc::write_player_id,
    player::{PlayerConfig, PlayerFactory},
    players::Players,
    roles::role,
    session::{Session, SessionConfig},
    spawnpoints::{HumanRoleData, RoleSpawnpoints},
    voice::{self, Channel, Frame},
    waypoints::Waypoints,
    zones::Rooms,
};
use sl_net::{MirrorServer, ServerConfig, world::World};
use std::{path::PathBuf, sync::Arc, time::Instant};

fn percentile(values: &mut [u128], p: usize) -> u128 {
    values.sort_unstable();
    values[(values.len() * p).div_ceil(100) - 1]
}
fn report(label: &str, values: &mut [u128]) {
    println!(
        "{label}_ns p50={} p95={} p99={}",
        percentile(values, 50),
        percentile(values, 95),
        percentile(values, 99)
    );
}
fn main() {
    #[cfg(feature = "profiling")]
    let _profile = sl_profiling::ReportGuard::new(
        std::env::var_os("SLRUSTED_PROFILE_OUT").map(PathBuf::from),
        "voice-route",
    );
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert!(
        (3..=4).contains(&args.len()),
        "voice_route_bench <data> <recipients> <speakers> [lobby|human]"
    );
    let root = PathBuf::from(&args[0]);
    let n: i32 = args[1].parse().unwrap();
    let speakers: i32 = args[2].parse().unwrap();
    let mode = args.get(3).map_or("lobby", String::as_str);
    assert!((2..=200).contains(&n) && (1..=n).contains(&speakers));
    assert!(matches!(mode, "lobby" | "human"));
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let facility = sl_mapgen::MapGenerator::new(
        &sl_mapgen::MapGenData::load(root.join("world/mapgen.json")).unwrap(),
    )
    .unwrap()
    .generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_slice(&std::fs::read(root.join("world/roles.json")).unwrap()).unwrap();
    let mut rng = rand::thread_rng();
    let mut server = MirrorServer::new(ServerConfig {
        max_connections: n as usize,
        ..Default::default()
    });
    let mut world = World::new();
    let mut session = Session::new(
        SessionConfig::default(),
        schema.clone(),
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        Waypoints::default(),
        None,
        20,
    );
    session.set_rooms(Rooms::new(&facility));
    let mut players = Players::new(
        PlayerFactory::new(schema, &templates, PlayerConfig::default(), 0).unwrap(),
        "fixture".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    for id in 1..=n {
        server.on_connected(id, 0.0);
        world.on_ready(&mut server, id, 0.0);
        players
            .on_add_player(&mut world, &mut server, id, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(id);
    }
    if mode == "human" {
        assert!(session.force_start(&mut world, 0.0));
        for id in 1..=n {
            server.set_ready(id);
            session.set_role(
                id,
                role::CLASS_D,
                &players,
                &mut world,
                &mut server,
                1.0,
                &mut rng,
            );
        }
    }
    server.flush(2.0);
    while server.poll_transmit().is_some() {}
    while server.poll_event().is_some() {}
    let channel = if mode == "human" {
        Channel::Proximity
    } else {
        Channel::PreGameLobby
    };
    let frames: Vec<_> = (1..=speakers)
        .map(|id| {
            let mut w = NetworkWriter::new();
            write_player_id(&mut w, players.get(id).unwrap().player_id);
            w.write_u8(channel as u8)
                .write_u16(64)
                .write_bytes(&[0x5a; 64]);
            w.as_bytes().to_vec()
        })
        .collect();
    let mut route = Vec::new();
    let mut flush = Vec::new();
    let mut packed = Vec::new();
    let mut messages = 0u64;
    let mut fingerprint = 0xcbf29ce484222325u64;
    for tick in 0..120 {
        let now = 3.0 + tick as f64 * 0.02;
        let start = Instant::now();
        for (idx, frame) in frames.iter().enumerate() {
            assert!(session.on_voice(idx as i32 + 1, frame, &players, &mut server, now, |_| true));
        }
        let cost = start.elapsed().as_nanos();
        let start = Instant::now();
        server.flush(now);
        let flush_cost = start.elapsed().as_nanos();
        let mut seen = vec![Vec::<i32>::new(); n as usize];
        while let Some(t) = server.poll_transmit() {
            for m in unbatch(&t.data).unwrap().1 {
                let (id, body) = unpack(m).unwrap();
                if id != message_id(voice::MESSAGE) {
                    continue;
                }
                let frame = Frame::read(body).unwrap();
                assert_eq!(frame.channel, Some(channel));
                assert_eq!(frame.opus, &[0x5a; 64]);
                seen[(t.conn - 1) as usize].push(frame.speaker);
                for b in t.conn.to_le_bytes().iter().chain(m.iter()) {
                    fingerprint = (fingerprint ^ u64::from(*b)).wrapping_mul(0x100000001b3);
                }
                messages += 1;
            }
        }
        for id in 1..=n {
            let want: Vec<_> = (1..=speakers)
                .filter(|speaker| *speaker != id)
                .map(|speaker| players.get(speaker).unwrap().player_id)
                .collect();
            assert_eq!(seen[(id - 1) as usize], want, "recipient {id} tick {tick}");
        }
        let start = Instant::now();
        let f = Frame::read(&frames[0]).unwrap();
        for _ in 0..speakers {
            std::hint::black_box(f.pack(channel));
        }
        let packing = start.elapsed().as_nanos();
        if tick >= 20 {
            route.push(cost);
            flush.push(flush_cost);
            packed.push(packing);
        }
    }
    println!(
        "mode={mode} recipients={n} speakers={speakers} iterations=120 voice_deliveries={messages} hash={fingerprint:016x} synthetic_mirror=true"
    );
    report("voice_on_voice_group", &mut route);
    report("mirror_flush", &mut flush);
    report("pack_isolated_group", &mut packed);
}
