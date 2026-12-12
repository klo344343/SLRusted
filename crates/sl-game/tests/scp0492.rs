//! SCP-049-2 against a Class-D: the claw attack (trigger + damage), the corpse consume (heal,
//! no cancel, already-consumed refusal) and the bloodlust speed. Needs the extracted data
//! (skipped otherwise).

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch, unpack};
use sl_game::damage::{HITMARKER, Ragdolls};
use sl_game::fpc::SyncData;
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::scp0492::Scp0492Params;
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
    params: Scp0492Params,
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
    let Some(params) = Scp0492Params::from_roles(&roles) else {
        eprintln!("skipped: roles.json predates the SCP-049-2 subroutine data");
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
    session.set_scp0492(params.clone());
    session.set_ragdolls(Ragdolls::new(&roles, &templates));
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
    }
    session.set_nickname(1, "Zombie".into());
    session.set_nickname(2, "Victim".into());
    let ready = vec![
        (1, "ID_Offline_1".to_owned()),
        (2, "ID_Offline_2".to_owned()),
    ];
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    session.set_role(
        1,
        role::SCP_049_2,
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

    fn messages(&mut self, now: f64) -> Vec<(ConnectionId, Vec<u8>)> {
        received(&mut self.server, now)
    }

    fn kill_victim(&mut self, now: f64) {
        let attacker = sl_game::damage::Attacker {
            net_id: self.players.get(1).unwrap().net_id,
            player_id: self.players.get(1).unwrap().player_id,
            nickname: "Zombie".into(),
            role: role::SCP_049_2,
            unit_name_id: 0,
        };
        let kill = sl_game::damage::DamageHandler::scp049(
            attacker,
            sl_game::damage::KILL,
            sl_game::damage::scp049_attack::SCP049_2,
        );
        assert!(self.session.kill(
            2,
            &kill,
            &self.players,
            &mut self.world,
            &mut self.server,
            now
        ));
    }
}

/// The attack command as `ScpAttackAbilityBase.ClientWriteCmd` writes it: the claimed position,
/// the camera rotation as a LowPrecisionQuaternion (identity = +z) and the nearby target list.
fn attack_payload(z: f32, targets: &[(i32, f32)]) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: (z * 256.0) as i16,
        out_of_range: false,
    }
    .write(&mut w);
    // ScpAttackAbilityBase.ClientWriteCmd writes a LowPrecisionQuaternion (4 x i8 / 127).
    sl_game::geometry::write_low_precision_quaternion(&mut w, [0.0, 0.0, 0.0, 1.0]);
    for (id, tz) in targets {
        sl_game::fpc::write_player_id(&mut w, *id);
        RelativePosition {
            waypoint: 32,
            x: 0,
            y: 0,
            z: (tz * 256.0) as i16,
            out_of_range: false,
        }
        .write(&mut w);
    }
    w.into_bytes()
}

#[test]
fn claw_attack_triggers_then_damages() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 0);
    f.update(1.0);
    let victim_id = f.players.get(2).unwrap().player_id;
    // The trigger message (waypoint 0): an empty confirmation.
    let mut trigger = NetworkWriter::new();
    RelativePosition::NONE.write(&mut trigger);
    f.command(1, f.params.attack, trigger.as_bytes(), 1.1);
    let rpcs = f.rpcs(1, f.params.attack, 1.1);
    assert_eq!(
        rpcs,
        vec![Vec::<u8>::new()],
        "the trigger confirmation is empty"
    );
    // The attack message: the target a metre ahead.
    f.command(
        1,
        f.params.attack,
        &attack_payload(0.0, &[(victim_id, 1.0)]),
        1.2,
    );
    let messages = f.messages(1.2);
    let rpcs: Vec<Vec<u8>> = messages
        .iter()
        .filter(|(c, m)| *c == 1 && unpack(m).unwrap().0 == message_id(SUBROUTINE_MESSAGE))
        .filter_map(|(_, m)| {
            let msg =
                SubroutineMessage::read(&mut NetworkReader::new(unpack(m).unwrap().1)).ok()?;
            (msg.index == f.params.attack).then(|| msg.payload.clone())
        })
        .collect();
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0], vec![2], "AttackedPlayer");
    let hp = f.session.health(2).unwrap();
    assert!((hp.health - 60.0).abs() < 1e-3, "40 damage: {}", hp.health);
    assert!(
        messages
            .iter()
            .any(|(c, m)| *c == 1 && unpack(m).unwrap().0 == message_id(HITMARKER)),
        "hitmarker for the zombie"
    );
    // The cooldown refuses an immediate second attack.
    f.command(
        1,
        f.params.attack,
        &attack_payload(0.0, &[(victim_id, 1.0)]),
        1.5,
    );
    assert!(f.rpcs(1, f.params.attack, 1.5).is_empty());
    // After the cooldown it lands again (60 - 40 = 20).
    f.command(
        1,
        f.params.attack,
        &attack_payload(0.0, &[(victim_id, 1.0)]),
        2.6,
    );
    let rpcs = f.rpcs(1, f.params.attack, 2.6);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0], vec![2], "AttackedPlayer");
    let hp = f.session.health(2).unwrap();
    assert!((hp.health - 20.0).abs() < 1e-3, "20 left: {}", hp.health);
    // A third claw kills.
    f.command(
        1,
        f.params.attack,
        &attack_payload(0.0, &[(victim_id, 1.0)]),
        4.0,
    );
    let rpcs = f.rpcs(1, f.params.attack, 4.0);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0], vec![2], "AttackedPlayer");
    assert!(f.session.health(2).is_none(), "the victim is dead");
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
}

#[test]
fn claw_attack_accepts_the_clients_low_precision_quaternion() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 0);
    f.update(1.0);
    let victim_id = f.players.get(2).unwrap().player_id;
    // A non-identity camera rotation (90 degrees yaw) as LowPrecisionQuaternion bytes:
    // a full f32 quaternion here would overflow the payload and disconnect the zombie.
    let mut w = NetworkWriter::new();
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: 0,
        out_of_range: false,
    }
    .write(&mut w);
    let yaw = std::f32::consts::FRAC_PI_2 / 2.0;
    sl_game::geometry::write_low_precision_quaternion(&mut w, [0.0, yaw.sin(), 0.0, yaw.cos()]);
    sl_game::fpc::write_player_id(&mut w, victim_id);
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: 256,
        out_of_range: false,
    }
    .write(&mut w);
    f.command(1, f.params.attack, w.as_bytes(), 1.2);
    let rpcs = f.rpcs(1, f.params.attack, 1.2);
    assert_eq!(rpcs.len(), 1, "the attack must deserialize");
    // Facing +x after the 90 degree yaw: the target on +z is missed, not an error.
    assert_eq!(rpcs[0], vec![0], "None");
    assert_eq!(f.session.health(2).unwrap().health, 100.0);
    // Aim at the target with the same encoding: yaw 0 puts the detection sphere on +z.
    let mut w = NetworkWriter::new();
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: 0,
        out_of_range: false,
    }
    .write(&mut w);
    sl_game::geometry::write_low_precision_quaternion(&mut w, [0.0, 0.0, 0.0, 1.0]);
    sl_game::fpc::write_player_id(&mut w, victim_id);
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: 256,
        out_of_range: false,
    }
    .write(&mut w);
    f.command(1, f.params.attack, w.as_bytes(), 2.6);
    let rpcs = f.rpcs(1, f.params.attack, 2.6);
    assert_eq!(rpcs, vec![vec![2]], "AttackedPlayer");
    assert!((f.session.health(2).unwrap().health - 60.0).abs() < 1e-3);
}

#[test]
fn claw_attack_misses_a_far_target() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 5.0, 0);
    f.update(1.0);
    let victim_id = f.players.get(2).unwrap().player_id;
    f.command(
        1,
        f.params.attack,
        &attack_payload(0.0, &[(victim_id, 5.0)]),
        1.1,
    );
    let rpcs = f.rpcs(1, f.params.attack, 1.1);
    assert_eq!(rpcs.len(), 1);
    assert_eq!(rpcs[0], vec![0], "None");
    let hp = f.session.health(2).unwrap();
    assert_eq!(hp.health, 100.0);
}

#[test]
fn consume_heals_the_zombie_and_cannot_be_cancelled() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 1.0, 0);
    place(&mut f.session, 2, 0.0, 0);
    f.update(1.0);
    // Damage the zombie so the heal is visible.
    let drain =
        sl_game::damage::DamageHandler::universal(150.0, sl_game::damage::translation::UNKNOWN);
    f.session
        .deal_damage(1, drain, None, &f.players, &mut f.world, &mut f.server, 1.1);
    let hp_before = f.session.health(1).unwrap().health;
    assert!(hp_before < 400.0);
    f.kill_victim(1.5);
    let ragdoll = f.session.ragdoll_ids()[0];
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll).write_u8(0);
    f.command(1, f.params.consume, payload.as_bytes(), 2.0);
    let rpcs = f.rpcs(1, f.params.consume, 2.0);
    assert_eq!(rpcs.len(), 1);
    let mut r = NetworkReader::new(&rpcs[0]);
    assert_eq!(r.read_u32().unwrap(), ragdoll);
    assert_eq!(r.read_u8().unwrap(), 0);
    let completion = r.read_f64().unwrap();
    assert!((completion - 9.0).abs() < 1e-9, "7 s consume");
    assert_eq!(r.read_u8().unwrap(), 0);
    // A cancel attempt is refused.
    let mut cancel = NetworkWriter::new();
    cancel.write_u32(0);
    f.command(1, f.params.consume, cancel.as_bytes(), 2.5);
    let rpcs = f.rpcs(1, f.params.consume, 2.5);
    assert_eq!(rpcs.len(), 1);
    let mut r = NetworkReader::new(&rpcs[0]);
    r.read_u32().unwrap();
    r.read_u8().unwrap();
    assert!(r.read_f64().unwrap() > 0.0, "still in progress");
    assert_eq!(r.read_u8().unwrap(), 1, "CannotCancel");
    // Completion heals 100.
    f.update(9.5);
    let hp_after = f.session.health(1).unwrap().health;
    assert!(
        (hp_after - (hp_before + 100.0)).abs() < 1e-3,
        "healed 100: {hp_before} -> {hp_after}"
    );
    // The corpse is marked consumed: a second consume is refused. The completion RPC from the
    // 9.5 update is still queued, so take the last one.
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll).write_u8(0);
    f.command(1, f.params.consume, payload.as_bytes(), 10.0);
    let rpcs = f.rpcs(1, f.params.consume, 10.0);
    assert!(!rpcs.is_empty());
    let mut r = NetworkReader::new(rpcs.last().unwrap());
    assert_eq!(r.read_u32().unwrap(), 0);
    assert_eq!(r.read_f64().unwrap(), 0.0);
    assert_eq!(r.read_u8().unwrap(), 2, "AlreadyConsumed");
}

#[test]
fn consume_refuses_at_full_health() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 1.0, 0);
    place(&mut f.session, 2, 0.0, 0);
    f.update(1.0);
    f.kill_victim(1.5);
    let ragdoll = f.session.ragdoll_ids()[0];
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll).write_u8(0);
    f.command(1, f.params.consume, payload.as_bytes(), 2.0);
    let rpcs = f.rpcs(1, f.params.consume, 2.0);
    assert_eq!(rpcs.len(), 1);
    let mut r = NetworkReader::new(&rpcs[0]);
    assert_eq!(r.read_u32().unwrap(), 0);
    assert_eq!(r.read_f64().unwrap(), 0.0);
    assert_eq!(r.read_u8().unwrap(), 8, "FullHealth");
}

#[test]
fn bloodlust_speeds_the_zombie_up_while_it_sees_a_human() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 5.0, 32768);
    // Several frames of looking: the bloodlust RPC reports true.
    let mut now = 1.0;
    let mut saw_true = false;
    for _ in 0..6 {
        now += 0.5;
        f.update(now);
        let rpcs = f.rpcs(1, f.params.bloodlust, now);
        if rpcs.iter().any(|p| p == &vec![1]) {
            saw_true = true;
        }
    }
    assert!(saw_true, "the bloodlust RPC reports a target");
    // The zombie's speed has ramped above the normal 4.9.
    let speed = f.session.zombie_speed(1).unwrap();
    assert!(speed > 4.9, "bloodlust speed: {speed}");
}

#[test]
fn zombie_role_sync_carries_the_spawn_data() {
    let Some(mut f) = fixture() else { return };
    // The fixture already set the zombie role; check the role pack a new client would get.
    let messages = f.messages(0.6);
    let zombie_net = f.players.get(1).unwrap().net_id;
    let sync = messages
        .iter()
        .find(|(c, m)| {
            *c == 2
                && unpack(m).unwrap().0 == message_id(sl_game::roles::ROLE_SYNC_INFO)
                && unpack(m).unwrap().1[..4] == zombie_net.to_le_bytes()
        })
        .map(|(_, m)| unpack(m).unwrap().1.to_vec())
        .expect("RoleSyncInfo to the Class-D");
    let mut r = NetworkReader::new(&sync);
    assert_eq!(r.read_u32().unwrap(), zombie_net);
    assert_eq!(r.read_i8().unwrap(), role::SCP_049_2);
    assert_eq!(r.read_u16().unwrap(), 400, "the synced max health");
    assert!(
        r.read_bool().unwrap(),
        "the confirmation box on the first spawn"
    );
    // The zombie's health and shield.
    let h = f.session.health(1).unwrap();
    assert_eq!(h.max_health, 400.0);
    assert_eq!(h.hume_shield, 0.0, "the zombie shield starts empty");
}

#[test]
fn changing_the_zombies_role_cancels_the_consume() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 1.0, 0);
    place(&mut f.session, 2, 0.0, 0);
    f.update(1.0);
    let drain =
        sl_game::damage::DamageHandler::universal(150.0, sl_game::damage::translation::UNKNOWN);
    f.session
        .deal_damage(1, drain, None, &f.players, &mut f.world, &mut f.server, 1.1);
    f.kill_victim(1.5);
    let ragdoll = f.session.ragdoll_ids()[0];
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll).write_u8(0);
    f.command(1, f.params.consume, payload.as_bytes(), 2.0);
    f.session.set_role(
        1,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        2.5,
        &mut f.rng,
    );
    let hp_before = f.session.health(1).unwrap().health;
    f.update(10.0);
    // The consume was cancelled by the role change: no heal.
    assert_eq!(f.session.role(1).unwrap().role, role::CLASS_D);
    assert!(f.session.health(1).unwrap().health <= hp_before);
}
