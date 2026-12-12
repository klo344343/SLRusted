//! SCP-096 against a Class-D: looking at the face adds a target, the rage cycle runs
//! (distressed → enraged → calming → docile), the slap kills a target, the charge damages and
//! the state sync reaches both clients. Needs the extracted data (skipped otherwise).

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch, unpack};
use sl_game::damage::Ragdolls;
use sl_game::fpc::SyncData;
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::scp096::Scp096Params;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::subroutines::{SUBROUTINE_MESSAGE, SubroutineMessage};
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

fn place(session: &mut Session, conn: ConnectionId, z: f32, rot_h: u16) {
    let data = SyncData {
        movement_state: 1,
        position: Some(RelativePosition {
            waypoint: 32,
            x: 0,
            y: 0,
            z: (z * 256.0) as i16,
            out_of_range: false,
        }),
        rotation: Some((rot_h, 32768)),
        custom: false,
    };
    let mut w = NetworkWriter::new();
    data.write(&mut w);
    assert!(session.on_fpc_from_client(conn, w.as_bytes()));
}

struct Fixture {
    session: Session,
    players: Players,
    world: World,
    server: MirrorServer,
    params: Scp096Params,
    ready: Vec<(ConnectionId, String)>,
    rng: rand::rngs::ThreadRng,
}

fn fixture() -> Option<Fixture> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/mapgen.json"),
        root.join("world/roles.json"),
    ];
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data missing");
        return None;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
    let Some(params) = Scp096Params::from_roles(&roles) else {
        eprintln!("skipped: roles.json predates the SCP-096 head point");
        return None;
    };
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
    session.set_scp096(params.clone());
    session.set_ragdolls(Ragdolls::new(&roles, &templates));
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
    }
    session.set_nickname(1, "Shy".into());
    session.set_nickname(2, "Viewer".into());
    let ready = vec![
        (1, "ID_Offline_1".to_owned()),
        (2, "ID_Offline_2".to_owned()),
    ];
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    session.set_role(
        1,
        role::SCP_096,
        &players,
        &mut world,
        &mut server,
        0.5,
        &mut rng,
    );
    session.set_role(
        2,
        role::CLASS_D,
        &players,
        &mut world,
        &mut server,
        0.5,
        &mut rng,
    );
    Some(Fixture {
        session,
        players,
        world,
        server,
        params,
        ready,
        rng,
    })
}

impl Fixture {
    fn command(&mut self, conn: ConnectionId, index: u8, payload: &[u8], now: f64) {
        let msg = SubroutineMessage {
            index,
            target: self.players.get(conn).unwrap().player_id,
            role: self.session.role(conn).unwrap().role,
            payload: payload.to_vec(),
        };
        let mut w = NetworkWriter::new();
        msg.write(&mut w);
        self.session
            .on_subroutine(
                conn,
                w.as_bytes(),
                &self.players,
                &mut self.world,
                &mut self.server,
                now,
            )
            .unwrap();
    }

    fn update(&mut self, now: f64) {
        self.session.update(
            &self.players,
            &mut self.world,
            &mut self.server,
            &self.ready,
            now,
        );
    }

    fn rpcs(&mut self, conn: ConnectionId, index: u8, now: f64) -> Vec<Vec<u8>> {
        received(&mut self.server, now)
            .iter()
            .filter(|(c, m)| *c == conn && unpack(m).unwrap().0 == message_id(SUBROUTINE_MESSAGE))
            .filter_map(|(_, m)| {
                let msg =
                    SubroutineMessage::read(&mut NetworkReader::new(unpack(m).unwrap().1)).ok()?;
                (msg.index == index).then(|| msg.payload.clone())
            })
            .collect()
    }
}

#[test]
fn looking_at_the_face_adds_a_target() {
    let Some(mut f) = fixture() else { return };
    // SCP-096 faces +z; the Class-D stands 5 m ahead looking back at it.
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 5.0, 32768);
    f.update(1.0);
    let messages = received(&mut f.server, 1.0);
    let rpcs: Vec<Vec<u8>> = messages
        .iter()
        .filter(|(c, m)| *c == 2 && unpack(m).unwrap().0 == message_id(SUBROUTINE_MESSAGE))
        .filter_map(|(_, m)| {
            let msg =
                SubroutineMessage::read(&mut NetworkReader::new(unpack(m).unwrap().1)).ok()?;
            (msg.index == f.params.targets).then(|| msg.payload.clone())
        })
        .collect();
    assert!(!rpcs.is_empty(), "the targets rpc reaches the viewer");
    let viewer_id = f.players.get(2).unwrap().player_id;
    let mut r = NetworkReader::new(&rpcs[0]);
    assert_eq!(
        sl_game::fpc::read_player_id(&mut r).unwrap(),
        viewer_id,
        "the viewer is a target"
    );
    // The rage cycle activation went out too.
    assert!(
        messages.iter().any(|(c, m)| {
            *c == 1
                && unpack(m).unwrap().0 == message_id(SUBROUTINE_MESSAGE)
                && SubroutineMessage::read(&mut NetworkReader::new(unpack(m).unwrap().1))
                    .is_ok_and(|msg| msg.index == f.params.rage_cycle)
        }),
        "the rage cycle activation"
    );
}

#[test]
fn a_rage_target_adds_scp1853_danger() {
    let Some(mut f) = fixture() else { return };
    let items = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    if !items.exists() {
        eprintln!("skipped: extracted items.json missing");
        return;
    }
    f.session.set_inventories(Inventories::new(
        ItemData::parse(&std::fs::read_to_string(items).unwrap()).unwrap(),
    ));
    // The Class-D drinks SCP-1853 (2.88 s use, 2.35 s activation).
    let serial = {
        let inv = f.session.inventories_mut().unwrap();
        let serial = inv
            .give(
                2,
                item::SCP1853,
                1,
                &f.players,
                &mut f.world,
                &mut f.server,
                0.6,
            )
            .expect("SCP-1853 is given");
        assert!(
            inv.select(2, &serial.to_le_bytes(), &f.players, &mut f.world)
                .is_some()
        );
        serial
    };
    let mut w = NetworkWriter::new();
    w.write_u8(0).write_u16(serial);
    assert!(f.session.on_usable(2, w.as_bytes(), &mut f.server, 0.7));
    f.update(3.6);
    // Just the effect's own baseline: 1 danger at intensity 4.
    assert_eq!(f.session.effect_intensity(2, "Scp1853"), 4);
    assert!(
        !f.session
            .danger_info(2, "Viewer", 4.8)
            .unwrap()
            .contains("RageTargetDanger")
    );
    // The Class-D looks at the SCP-096's face: `RageTargetDanger` adds its two stacks.
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 5.0, 32768);
    f.update(5.0);
    // The 1853 update runs before the 096 target tracker in the tick, so one more frame.
    f.update(5.1);
    // The baseline plus `RageTargetDanger`'s two stacks and the SCP the Class-D now sees
    // in front (`ScpEncounterDanger`): 4 danger -> intensity 16.
    assert_eq!(
        f.session.effect_intensity(2, "Scp1853"),
        16,
        "1 + 2 + 1 danger -> intensity 16"
    );
    let info = f.session.danger_info(2, "Viewer", 5.2).unwrap();
    assert!(
        info.contains("RageTargetDanger:</color> 2 danger stacks"),
        "{info}"
    );
}

#[test]
fn looking_away_does_not_add_a_target() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    // The Class-D looks away (+z, same direction as SCP-096).
    place(&mut f.session, 2, 5.0, 0);
    f.update(1.0);
    let rpcs = f.rpcs(2, f.params.targets, 1.0);
    // No target list with the viewer in it.
    let viewer_id = f.players.get(2).unwrap().player_id;
    for payload in &rpcs {
        let mut r = NetworkReader::new(payload);
        while r.remaining() > 0 {
            assert_ne!(sl_game::fpc::read_player_id(&mut r).unwrap(), viewer_id);
        }
    }
}

#[test]
fn the_rage_cycle_and_the_slap_kill() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 5.0, 32768);
    f.update(1.0);
    // The owner presses R: the rage cycle starts (distressed).
    f.command(1, f.params.rage_cycle, &[], 1.5);
    let rpcs = f.rpcs(1, f.params.state, 1.5);
    assert!(rpcs.iter().any(|p| p[0] == 1), "distressed");
    // 6.1 s later: enraged. The state rpc may have been sent on an earlier frame, so drain
    // every frame and collect the state bytes.
    let mut now = 1.5;
    let mut saw_enraged = false;
    for _ in 0..70 {
        now += 0.1;
        f.update(now);
        if f.rpcs(1, f.params.state, now).iter().any(|p| p[0] == 2) {
            saw_enraged = true;
        }
    }
    assert!(saw_enraged, "enraged");
    // The Class-D walks up to SCP-096; the slap kills it (60 damage x2 for 100 HP).
    place(&mut f.session, 2, 1.0, 32768);
    f.update(now + 0.1);
    let victim_id = f.players.get(2).unwrap().player_id;
    let mut payload = NetworkWriter::new();
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: 0,
        out_of_range: false,
    }
    .write(&mut payload);
    for c in [0.0f32, 0.0, 0.0, 1.0] {
        payload.write_f32(c);
    }
    sl_game::fpc::write_player_id(&mut payload, victim_id);
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: 256,
        out_of_range: false,
    }
    .write(&mut payload);
    f.command(1, f.params.attack, payload.as_bytes(), now + 0.2);
    let hp = f.session.health(2).unwrap();
    assert!(hp.health < 100.0, "the slap landed: {}", hp.health);
    // The attacking state ends with the cooldown; a second slap after it kills.
    f.update(now + 0.7);
    f.command(1, f.params.attack, payload.as_bytes(), now + 0.8);
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
}

#[test]
fn the_charge_damages_a_target_in_its_path() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 5.0, 32768);
    f.update(1.0);
    f.command(1, f.params.rage_cycle, &[], 1.5);
    let mut now = 1.5;
    for _ in 0..70 {
        now += 0.1;
        f.update(now);
    }
    // The Class-D stands right in front; the charge box reaches it.
    place(&mut f.session, 2, 1.0, 32768);
    f.update(now + 0.1);
    f.command(1, f.params.charge, &[], now + 0.2);
    let rpcs = f.rpcs(1, f.params.charge, now + 0.2);
    assert!(!rpcs.is_empty());
    // The charge runs for 1 s; the box damage lands on the next frames.
    for _ in 0..12 {
        now += 0.1;
        f.update(now);
    }
    let hp = f.session.health(2);
    // The target took the charge damage (90) or died.
    assert!(
        hp.is_none() || hp.unwrap().health < 100.0,
        "the charge landed"
    );
}

#[test]
fn damaging_scp096_makes_the_attacker_a_target() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 5.0, 0);
    f.update(1.0);
    // The Class-D shoots SCP-096 (a universal handler with an attacker).
    let attacker = sl_game::damage::Attacker {
        net_id: f.players.get(2).unwrap().net_id,
        player_id: f.players.get(2).unwrap().player_id,
        nickname: "Viewer".into(),
        role: role::CLASS_D,
        unit_name_id: 0,
    };
    let handler = sl_game::damage::DamageHandler {
        attacker: Some(attacker),
        damage: 10.0,
        kind: sl_game::damage::Kind::Universal {
            translation: 3,
            cassie: None,
        },
    };
    f.session.deal_damage(
        1,
        handler,
        Some(2),
        &f.players,
        &mut f.world,
        &mut f.server,
        1.5,
    );
    let rpcs = f.rpcs(1, f.params.targets, 1.5);
    let viewer_id = f.players.get(2).unwrap().player_id;
    assert!(
        rpcs.iter().any(|p| {
            let mut r = NetworkReader::new(p);
            (0..).any(|_| {
                r.remaining() > 0 && sl_game::fpc::read_player_id(&mut r).unwrap() == viewer_id
            })
        }),
        "the attacker became a target"
    );
}

#[test]
fn the_rage_ends_and_the_targets_clear() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 5.0, 32768);
    f.update(1.0);
    f.command(1, f.params.rage_cycle, &[], 1.5);
    // Run through the whole rage: 6.1 distressed + 20 enraged + 5 calming.
    let mut now = 1.5;
    for _ in 0..330 {
        now += 0.1;
        f.update(now);
    }
    let rpcs = f.rpcs(1, f.params.state, now);
    assert!(rpcs.iter().any(|p| p[0] == 0), "back to docile");
    // The target list is empty.
    let rpcs = f.rpcs(1, f.params.targets, now);
    assert!(
        rpcs.iter().all(|p| p.is_empty()),
        "no targets after calming"
    );
}

#[test]
fn changing_the_role_resets_the_rage() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 5.0, 32768);
    f.update(1.0);
    f.command(1, f.params.rage_cycle, &[], 1.5);
    // Drain the rage-cycle rpcs before the role change.
    let _ = f.rpcs(1, f.params.state, 1.6);
    f.session.set_role(
        1,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        2.0,
        &mut f.rng,
    );
    f.update(3.0);
    assert_eq!(f.session.role(1).unwrap().role, role::CLASS_D);
    // No rage state rpcs after the role change.
    let rpcs = f.rpcs(1, f.params.state, 3.0);
    assert!(rpcs.is_empty());
}
