//! SCP-049 against a Class-D: the cardiac-arrest attack and its ticks, the sense, Doctor's
//! Call, and the full resurrection chain (death → ragdoll → resurrect → SCP-049-2 with its
//! synced max health, shield and role spawn data). Needs the extracted data (skipped otherwise).

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch, unpack};
use sl_game::damage::{HITMARKER, Ragdolls};
use sl_game::fpc::{SyncData, write_player_id};
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::{ROLE_SYNC_INFO, role};
use sl_game::scp049::Scp049Params;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::stats::STAT_MESSAGE;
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

/// Moves a player to `z` metres from waypoint 32, looking along `rot_h` (0 is +z).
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
    params: Scp049Params,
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
    let Some(params) = Scp049Params::from_roles(&roles) else {
        eprintln!("skipped: roles.json predates the SCP-049 subroutine data");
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
    session.set_scp049(params.clone());
    session.set_ragdolls(Ragdolls::new(&roles, &templates));
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
    }
    session.set_nickname(1, "Doctor".into());
    session.set_nickname(2, "Victim".into());
    let ready = vec![
        (1, "ID_Offline_1".to_owned()),
        (2, "ID_Offline_2".to_owned()),
    ];
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    session.set_role(
        1,
        role::SCP_049,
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

    /// The subroutine RPC payloads of `index` sent to `conn`.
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

    /// Kills the Class-D with SCP-173's snap handler (an attacker kill with a ragdoll).
    fn kill_victim(&mut self, now: f64) {
        let attacker = sl_game::damage::Attacker {
            net_id: self.players.get(1).unwrap().net_id,
            player_id: self.players.get(1).unwrap().player_id,
            nickname: "Doctor".into(),
            role: role::SCP_049,
            unit_name_id: 0,
        };
        let kill = sl_game::damage::DamageHandler::scp049(
            attacker,
            sl_game::damage::KILL,
            sl_game::damage::scp049_attack::INSTAKILL,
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

#[test]
fn attack_applies_cardiac_arrest_and_ticks_to_death() {
    let Some(mut f) = fixture() else { return };
    // Both stand a metre apart, the Class-D facing the doctor.
    place(&mut f.session, 1, 1.0, 0);
    place(&mut f.session, 2, 0.0, 0);
    f.update(1.0);
    let victim_id = f.players.get(2).unwrap().player_id;
    let mut payload = NetworkWriter::new();
    write_player_id(&mut payload, victim_id);
    f.command(1, f.params.attack, payload.as_bytes(), 1.1);
    let messages = f.messages(1.1);
    // The attack RPC goes to everyone; the hitmarker to the doctor only, without audio.
    let attack_rpcs: Vec<_> = messages
        .iter()
        .filter(|(_, m)| unpack(m).unwrap().0 == message_id(SUBROUTINE_MESSAGE))
        .filter_map(|(_, m)| {
            let msg =
                SubroutineMessage::read(&mut NetworkReader::new(unpack(m).unwrap().1)).ok()?;
            (msg.index == f.params.attack).then_some(msg)
        })
        .collect();
    assert_eq!(
        attack_rpcs.len(),
        2,
        "both clients get the attack confirmation"
    );
    let mut r = NetworkReader::new(&attack_rpcs[0].payload);
    let next_use = r.read_f64().unwrap();
    let initial = r.read_f64().unwrap();
    assert!((next_use - initial - 1.5).abs() < 1e-9);
    assert!(!r.read_bool().unwrap(), "not an instakill");
    assert!(!r.read_bool().unwrap(), "not a sense target");
    let hitmarker = messages
        .iter()
        .find(|(c, m)| *c == 1 && unpack(m).unwrap().0 == message_id(HITMARKER))
        .map(|(_, m)| unpack(m).unwrap().1.to_vec())
        .expect("hitmarker");
    assert_eq!(hitmarker, &[100, 0, 1, 0, 0, 0]);
    // The victim's cardiac arrest ticks 8 damage per second; after 13 ticks the Class-D dies.
    let mut now = 1.1;
    for _ in 0..14 {
        now += 1.0;
        f.update(now);
        if f.session.role(2).unwrap().role == role::SPECTATOR {
            break;
        }
    }
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    let hp = f.session.health(2);
    assert!(hp.is_none(), "the dead have no health");
}

#[test]
fn cardiac_arrest_adds_scp1853_danger() {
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
    assert_eq!(f.session.effect_intensity(2, "Scp1853"), 4);
    assert!(
        !f.session
            .danger_info(2, "Victim", 3.7)
            .unwrap()
            .contains("CardiacArrestDanger")
    );
    // SCP-049's attack applies `CardiacArrest`, which `CardiacArrestDanger` follows.
    place(&mut f.session, 1, 1.0, 0);
    place(&mut f.session, 2, 0.0, 0);
    f.update(3.8);
    let victim_id = f.players.get(2).unwrap().player_id;
    let mut payload = NetworkWriter::new();
    write_player_id(&mut payload, victim_id);
    f.command(1, f.params.attack, payload.as_bytes(), 3.9);
    f.update(4.0);
    let info = f.session.danger_info(2, "Victim", 4.1).unwrap();
    assert!(
        info.contains("CardiacArrestDanger:</color> 2 danger stacks"),
        "{info}"
    );
    assert!(
        f.session.effect_intensity(2, "Scp1853") >= 12,
        "the two cardiac stacks raise the intensity"
    );
}

#[test]
fn sense_marks_the_target_and_speeds_the_doctor_up() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 5.0, 32768);
    f.update(1.0);
    let victim_id = f.players.get(2).unwrap().player_id;
    let mut payload = NetworkWriter::new();
    write_player_id(&mut payload, victim_id);
    f.command(1, f.params.sense, payload.as_bytes(), 1.1);
    let rpcs = f.rpcs(1, f.params.sense, 1.1);
    assert_eq!(rpcs.len(), 1);
    let mut r = NetworkReader::new(&rpcs[0]);
    assert_eq!(
        sl_game::fpc::read_player_id(&mut r).unwrap(),
        victim_id,
        "the sense target"
    );
    let cooldown_next = r.read_f64().unwrap();
    let _cooldown_initial = r.read_f64().unwrap();
    let duration_next = r.read_f64().unwrap();
    let duration_initial = r.read_f64().unwrap();
    assert!((duration_next - duration_initial - 20.0).abs() < 1e-9);
    assert!(cooldown_next <= 1.0, "no cooldown while the sense holds");
    // The sense expires after 20 s and the 25 s cooldown starts.
    f.update(21.2);
    let rpcs = f.rpcs(1, f.params.sense, 21.2);
    assert_eq!(rpcs.len(), 1);
    let mut r = NetworkReader::new(&rpcs[0]);
    assert_eq!(
        sl_game::fpc::read_player_id(&mut r).unwrap(),
        0,
        "target lost"
    );
}

#[test]
fn doctors_call_runs_and_regenerates_a_nearby_zombie() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 0);
    f.update(1.0);
    f.command(1, f.params.call, &[], 1.1);
    let rpcs = f.rpcs(1, f.params.call, 1.1);
    assert_eq!(rpcs.len(), 1);
    let mut r = NetworkReader::new(&rpcs[0]);
    let _cd_next = r.read_f64().unwrap();
    let _cd_initial = r.read_f64().unwrap();
    let dur_next = r.read_f64().unwrap();
    let dur_initial = r.read_f64().unwrap();
    assert!((dur_next - dur_initial - 20.0).abs() < 1e-9);
    // Turn the Class-D into a zombie next to the doctor; its shield starts empty.
    f.session.set_role(
        2,
        role::SCP_049_2,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.2,
        &mut f.rng,
    );
    place(&mut f.session, 2, 1.0, 0);
    f.update(1.3);
    let hs = f.session.health(2).unwrap().hume_shield;
    assert!(hs < 100.0, "the zombie shield regenerates, not starts full");
    // After a second of regeneration near the call it has grown.
    f.update(2.3);
    let hs2 = f.session.health(2).unwrap().hume_shield;
    assert!(hs2 > hs, "Doctor's Call regenerates the zombie's shield");
}

#[test]
fn resurrection_revives_the_victim_as_scp0492() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 1.0, 0);
    place(&mut f.session, 2, 0.0, 0);
    f.update(1.0);
    let objects_before = f.world.objects().count();
    f.kill_victim(1.5);
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    assert_eq!(f.world.objects().count(), objects_before + 1, "a ragdoll");
    let ragdoll = f.session.ragdoll_ids()[0];
    // The doctor starts the resurrection on the corpse.
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll).write_u8(0);
    f.command(1, f.params.resurrect, payload.as_bytes(), 2.0);
    let rpcs = f.rpcs(1, f.params.resurrect, 2.0);
    assert_eq!(rpcs.len(), 1);
    let mut r = NetworkReader::new(&rpcs[0]);
    assert_eq!(r.read_u32().unwrap(), ragdoll);
    assert_eq!(r.read_u8().unwrap(), 0, "the ragdoll's component index");
    let completion = r.read_f64().unwrap();
    assert!((completion - 9.0).abs() < 1e-9, "7 s procedure");
    assert_eq!(r.read_u8().unwrap(), 0, "no error");
    // The procedure completes: the victim becomes SCP-049-2 at the doctor's position.
    f.update(9.5);
    assert_eq!(f.session.role(2).unwrap().role, role::SCP_049_2);
    let position = f.session.role(2).unwrap().position;
    let doctor = f.session.role(1).unwrap().position;
    assert!(
        (0..3).all(|i| (position[i] - doctor[i]).abs() < 0.01),
        "revived at the doctor's position"
    );
    assert!(f.world.get(ragdoll).is_none(), "the corpse is destroyed");
    // The zombie's health: 400 (not a sense target), shield 0.
    let h = f.session.health(2).unwrap();
    assert_eq!(h.max_health, 400.0);
    assert_eq!(h.health, 400.0);
    assert_eq!(h.hume_shield, 0.0);
    // The role sync carries the zombie's public spawn data: max health and confirmation box.
    let messages = f.messages(9.5);
    let victim_net = f.players.get(2).unwrap().net_id;
    let sync = messages
        .iter()
        .find(|(c, m)| {
            *c == 1
                && unpack(m).unwrap().0 == message_id(ROLE_SYNC_INFO)
                && unpack(m).unwrap().1[..4] == victim_net.to_le_bytes()
        })
        .map(|(_, m)| unpack(m).unwrap().1.to_vec())
        .expect("RoleSyncInfo to the doctor");
    let mut r = NetworkReader::new(&sync);
    assert_eq!(r.read_u32().unwrap(), victim_net);
    assert_eq!(r.read_i8().unwrap(), role::SCP_049_2);
    assert_eq!(r.read_u16().unwrap(), 400);
    assert!(
        r.read_bool().unwrap(),
        "first revival shows the confirmation box"
    );
    // The stats message carries the same max health. The role change queues the stats for the
    // next update (PlayerStats.ClassChanged), so run one more frame.
    f.update(9.6);
    let messages = f.messages(9.6);
    let stat = messages
        .iter()
        .filter(|(c, m)| *c == 2 && unpack(m).unwrap().0 == message_id(STAT_MESSAGE))
        .map(|(_, m)| unpack(m).unwrap().1.to_vec())
        .rfind(|m| m[4] == 0 && m[5] == 1)
        .expect("health max stat");
    assert_eq!(u16::from_le_bytes([stat[6], stat[7]]), 400);
}

#[test]
fn resurrection_refuses_a_second_use_of_the_same_corpse_and_a_walking_doctor() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 1.0, 0);
    place(&mut f.session, 2, 0.0, 0);
    f.update(1.0);
    f.kill_victim(1.5);
    let ragdoll = f.session.ragdoll_ids()[0];
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll).write_u8(0);
    f.command(1, f.params.resurrect, payload.as_bytes(), 2.0);
    // A second command while in progress is ignored.
    f.command(1, f.params.resurrect, payload.as_bytes(), 2.5);
    // The doctor walks away: the procedure interrupts.
    place(&mut f.session, 1, 10.0, 0);
    f.update(3.0);
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    let rpcs = f.rpcs(1, f.params.resurrect, 3.0);
    assert!(!rpcs.is_empty());
    let mut r = NetworkReader::new(rpcs.last().unwrap());
    assert_eq!(r.read_u32().unwrap(), ragdoll);
    assert_eq!(r.read_f64().unwrap(), 0.0, "cancelled");
}

#[test]
fn sense_target_revives_as_a_600_hp_zombie_and_rewards_the_doctor() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 5.0, 32768);
    f.update(1.0);
    let victim_id = f.players.get(2).unwrap().player_id;
    let mut sense = NetworkWriter::new();
    write_player_id(&mut sense, victim_id);
    f.command(1, f.params.sense, sense.as_bytes(), 1.1);
    // The marked victim dies to the doctor's attack.
    place(&mut f.session, 2, 1.0, 0);
    f.update(1.3);
    let mut attack = NetworkWriter::new();
    write_player_id(&mut attack, victim_id);
    f.command(1, f.params.attack, attack.as_bytes(), 1.4);
    // Cardiac arrest ticks until death (the sense target dies to the arrest, not the instakill).
    let mut now = 1.4;
    for _ in 0..30 {
        now += 1.0;
        f.update(now);
        if f.session.role(2).unwrap().role == role::SPECTATOR {
            break;
        }
    }
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    // The marked corpse keeps its 18 s window; start the resurrection right away.
    let ragdoll = f.session.ragdoll_ids()[0];
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll).write_u8(0);
    f.command(1, f.params.resurrect, payload.as_bytes(), now + 0.5);
    // Lower the doctor's shield cap by damaging its health (the curve is health-based). The
    // shield regenerates toward the lowered cap during the procedure; the +200 reward at
    // completion must lift it above that cap.
    let drain =
        sl_game::damage::DamageHandler::universal(1500.0, sl_game::damage::translation::UNKNOWN);
    f.session.deal_damage(
        1,
        drain,
        None,
        &f.players,
        &mut f.world,
        &mut f.server,
        now + 1.0,
    );
    // Step to just before completion so the shield has regenerated toward the lowered cap.
    let mut t = now + 1.0;
    while t < now + 7.0 {
        t += 0.5;
        f.update(t);
    }
    let hs_before = f.session.health(1).unwrap().hume_shield;
    let cap_before = 300.0; // ShieldOverHealth(1000/2500) = 300
    assert!(
        hs_before <= cap_before,
        "the shield sits at the lowered cap"
    );
    // Complete the procedure in one frame: the reward lands before any regeneration.
    f.update(now + 8.0);
    assert_eq!(f.session.role(2).unwrap().role, role::SCP_049_2);
    let h = f.session.health(2).unwrap();
    assert_eq!(
        h.max_health, 600.0,
        "a sense target becomes a special zombie"
    );
    let hs_after = f.session.health(1).unwrap().hume_shield;
    // The reward is +200 clamped to the cap; the shield must have gained at least the reward
    // minus whatever the percentage regeneration already restored toward the cap.
    assert!(
        hs_after > hs_before,
        "the doctor gains hume shield for the marked corpse (before={hs_before}, after={hs_after})"
    );
}

#[test]
fn a_second_revival_has_less_health_and_no_confirmation_box() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 1.0, 0);
    place(&mut f.session, 2, 0.0, 0);
    f.update(1.0);
    f.kill_victim(1.5);
    let ragdoll = f.session.ragdoll_ids()[0];
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll).write_u8(0);
    f.command(1, f.params.resurrect, payload.as_bytes(), 2.0);
    f.update(9.5);
    assert_eq!(f.session.health(2).unwrap().max_health, 400.0);
    // The zombie dies again; its corpse is a dead zombie the doctor may revive once more.
    place(&mut f.session, 2, 1.0, 0);
    f.update(10.0);
    f.kill_victim(10.5);
    let ragdoll2 = *f.session.ragdoll_ids().last().unwrap();
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll2).write_u8(0);
    f.command(1, f.params.resurrect, payload.as_bytes(), 11.0);
    f.update(18.5);
    assert_eq!(f.session.role(2).unwrap().role, role::SCP_049_2);
    assert_eq!(f.session.health(2).unwrap().max_health, 360.0, "400 * 0.9");
    // A third revival is refused (MaxResurrections = 2).
    place(&mut f.session, 2, 1.0, 0);
    f.update(19.0);
    f.kill_victim(19.5);
    let ragdoll3 = *f.session.ragdoll_ids().last().unwrap();
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll3).write_u8(0);
    f.command(1, f.params.resurrect, payload.as_bytes(), 20.0);
    let rpcs = f.rpcs(1, f.params.resurrect, 20.0);
    assert!(!rpcs.is_empty());
    let mut r = NetworkReader::new(rpcs.last().unwrap());
    assert_eq!(r.read_u32().unwrap(), 0);
    assert_eq!(r.read_f64().unwrap(), 0.0);
    assert_eq!(r.read_u8().unwrap(), 3, "MaxReached");
    f.update(28.0);
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
}

#[test]
fn a_disconnected_owner_cannot_be_revived() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 1.0, 0);
    place(&mut f.session, 2, 0.0, 0);
    f.update(1.0);
    f.kill_victim(1.5);
    let ragdoll = f.session.ragdoll_ids()[0];
    let net_id = f.players.get(2).unwrap().net_id;
    f.session.on_disconnected(2, Some(net_id));
    f.players
        .on_disconnected(&mut f.world, &mut f.server, 2, 2.0);
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll).write_u8(0);
    f.command(1, f.params.resurrect, payload.as_bytes(), 2.5);
    let rpcs = f.rpcs(1, f.params.resurrect, 2.5);
    assert!(!rpcs.is_empty());
    let mut r = NetworkReader::new(rpcs.last().unwrap());
    assert_eq!(r.read_u32().unwrap(), 0);
    assert_eq!(r.read_f64().unwrap(), 0.0);
    assert_eq!(r.read_u8().unwrap(), 1, "TargetNull");
}

#[test]
fn changing_the_doctors_role_cancels_the_resurrection() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 1.0, 0);
    place(&mut f.session, 2, 0.0, 0);
    f.update(1.0);
    f.kill_victim(1.5);
    let ragdoll = f.session.ragdoll_ids()[0];
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll).write_u8(0);
    f.command(1, f.params.resurrect, payload.as_bytes(), 2.0);
    f.session.set_role(
        1,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        2.5,
        &mut f.rng,
    );
    f.update(10.0);
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    assert!(f.world.get(ragdoll).is_some(), "the corpse stays");
}
