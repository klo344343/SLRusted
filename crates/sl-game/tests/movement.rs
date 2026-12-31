//! Two offline players in a round: roles and stats on round start, then one player's movement
//! reaches the other as `FpcPositionMessage` deltas. Needs the extracted data (skipped otherwise).

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch, unpack};
use sl_game::fpc::{FPC_POSITION, SyncData};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::stats::STAT_MESSAGE;
use sl_game::waypoints::{RelativePosition, Waypoints};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};

fn received(server: &mut MirrorServer, now: f64) -> Vec<(ConnectionId, Vec<u8>)> {
    server.broadcast(now, |_| vec![]);
    let mut out = Vec::new();
    while let Some(t) = server.poll_transmit() {
        out.extend(
            unbatch(&t.data)
                .unwrap()
                .1
                .into_iter()
                .map(|m| (t.conn, m.to_vec())),
        );
    }
    out
}

#[test]
fn movement_reaches_the_other_player() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/mapgen.json"),
        root.join("world/roles.json"),
    ];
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
    let mut rng = rand::thread_rng();
    let spawnpoints = RoleSpawnpoints::new(&roles, &facility, &mut rng);
    let waypoints = Waypoints::from_net_ids(vec![(100, [0.0, 0.0, 0.0]), (101, [40.0, 0.0, 0.0])]);

    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let factory =
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
    let mut players = Players::new(factory, "salt".into());
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    let mut session = Session::new(
        SessionConfig::default(),
        schema,
        spawnpoints,
        waypoints,
        None,
        20,
    );
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
    }
    let ready = vec![
        (1, "ID_Offline_1".to_owned()),
        (2, "ID_Offline_2".to_owned()),
    ];
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    session.force_start(&mut world, 0.0);
    let logs = session.update(&players, &mut world, &mut server, &ready, 1.0);
    assert!(
        logs.iter().any(|l| l.contains("round has started")),
        "{logs:?}"
    );
    assert!(session.role(1).unwrap().is_alive() && session.role(2).unwrap().is_alive());
    // Stats go out on the next update, once every role is set.
    session.update(&players, &mut world, &mut server, &ready, 1.02);
    let stats: Vec<(ConnectionId, Vec<u8>)> = received(&mut server, 1.0)
        .into_iter()
        .filter(|(_, m)| unpack(m).unwrap().0 == message_id(STAT_MESSAGE))
        .collect();
    // The queue 4,0 gives a Class-D (100 HP) and an SCP (thousands): each player gets its own
    // health (current value, sync id 0); a living player does not see the other's.
    let health = |conn: ConnectionId| {
        let net_id = players.get(conn).unwrap().net_id;
        stats.iter().find_map(|(c, m)| {
            let p = unpack(m).unwrap().1;
            (*c == conn && p[..4] == net_id.to_le_bytes() && p[4..6] == [0, 0])
                .then(|| u16::from_le_bytes([p[6], p[7]]))
        })
    };
    let mut hp = [health(1).unwrap(), health(2).unwrap()];
    hp.sort();
    assert_eq!(hp[0], 100, "Class-D");
    assert!(hp[1] >= 2000, "SCP health {}", hp[1]);
    let others: Vec<_> = stats
        .iter()
        .filter(|(c, m)| players.get(*c).unwrap().net_id.to_le_bytes() != unpack(m).unwrap().1[..4])
        .collect();
    // PlayerStats.DefinedModules. Scp939BreathController.SpawnObject makes
    // only the wolf's stamina public, regardless of which player drew that role.
    const STAMINA_SYNC_ID: u8 = 2;
    const ADMIN_FLAGS_SYNC_ID: u8 = 3;
    for (receiver, owner) in [(1, 2), (2, 1)] {
        let owner_role = session.role(owner).unwrap().role;
        let mut public = others
            .iter()
            .filter(|(conn, _)| *conn == receiver)
            .map(|(_, m)| {
                let payload = unpack(m).unwrap().1;
                assert_eq!(
                    payload[..4],
                    players.get(owner).unwrap().net_id.to_le_bytes()
                );
                payload[4]
            })
            .collect::<Vec<_>>();
        public.sort_unstable();
        public.dedup();
        let expected = if owner_role == sl_game::roles::role::SCP_939 {
            vec![STAMINA_SYNC_ID, ADMIN_FLAGS_SYNC_ID]
        } else {
            vec![ADMIN_FLAGS_SYNC_ID]
        };
        assert_eq!(public, expected, "public stats for role {owner_role}");
    }

    // Player 1 moves, near enough to player 2 to be seen.
    assert!(session.teleport(2, [45.0, 0.0, 0.0], &mut server, 1.05));
    let moved = RelativePosition {
        waypoint: 33,
        x: 512,
        y: 0,
        z: -256,
        out_of_range: false,
    };
    let data = SyncData {
        // Walking: every role has a walking speed (sneaking would be validated away for SCPs).
        movement_state: 2,
        position: Some(moved),
        rotation: Some((1000, 30000)),
        custom: false,
    };
    let mut w = NetworkWriter::new();
    data.write(&mut w);
    assert!(session.on_fpc_from_client(1, w.as_bytes()));
    // The server's motor takes the position on the next update (no collision world here, so
    // nothing limits it).
    session.update(&players, &mut world, &mut server, &ready, 1.1);
    assert_eq!(session.role(1).unwrap().position, [42.0, 0.0, -1.0]);
    let to_2: Vec<Vec<u8>> = received(&mut server, 1.1)
        .into_iter()
        .filter(|(c, m)| *c == 2 && unpack(m).unwrap().0 == message_id(FPC_POSITION))
        .map(|(_, m)| m)
        .collect();
    let last = to_2.last().expect("FpcPositionMessage to player 2");
    let mut r = NetworkReader::new(unpack(last).unwrap().1);
    assert_eq!(r.read_u16().unwrap(), 1, "only the other player");
    assert_eq!(
        r.read_u8().unwrap() as i32,
        players.get(1).unwrap().player_id
    );
    let got = SyncData::read(&mut r).unwrap();
    assert_eq!(
        (got.movement_state, got.position, got.rotation),
        (2, Some(moved), Some((1000, 30000)))
    );

    // Nothing changed since: the next message carries no position or rotation.
    session.update(&players, &mut world, &mut server, &ready, 1.2);
    let to_2: Vec<Vec<u8>> = received(&mut server, 1.2)
        .into_iter()
        .filter(|(c, m)| *c == 2 && unpack(m).unwrap().0 == message_id(FPC_POSITION))
        .map(|(_, m)| m)
        .collect();
    let mut r = NetworkReader::new(unpack(to_2.last().unwrap()).unwrap().1);
    r.read_u16().unwrap();
    r.read_u8().unwrap();
    let again = SyncData::read(&mut r).unwrap();
    assert_eq!((again.position, again.rotation), (None, None));

    // Out of range player 2 is told nothing. Back in range it gets everything again.
    let mut told = |x: f32, now: f64| {
        assert!(session.teleport(1, [x, 0.0, 0.0], &mut server, now));
        received(&mut server, now);
        session.update(&players, &mut world, &mut server, &ready, now + 0.1);
        let sent = received(&mut server, now + 0.1);
        let (_, last) = sent
            .iter()
            .rfind(|(c, m)| *c == 2 && unpack(m).unwrap().0 == message_id(FPC_POSITION))
            .expect("FpcPositionMessage to player 2");
        let mut r = NetworkReader::new(unpack(last).unwrap().1);
        (r.read_u16().unwrap() > 0).then(|| {
            r.read_u8().unwrap();
            SyncData::read(&mut r).unwrap()
        })
    };
    assert_eq!(told(-20.0, 1.3), None);
    let back = told(42.0, 1.5).expect("in range again");
    assert!(back.position.is_some() && back.rotation.is_some());
}
