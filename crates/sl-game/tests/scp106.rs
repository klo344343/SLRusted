//! SCP-106 against a Class-D: the attack corrodes then captures into the pocket dimension, the
//! stalk submerges and drains vigor, the vigor stat syncs, and the pocket decay kills a captive.
//! Needs the extracted data (skipped otherwise).

mod fixture_guard;
mod scp_fixtures;
use std::collections::HashMap;
use std::sync::Arc;

use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch, unpack};
use sl_game::damage::Ragdolls;
use sl_game::fpc::{SyncData, write_player_id};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::scp106::Scp106Params;
use sl_game::session::{Session, SessionConfig};
use sl_game::slforge_sdk::{Error, Game};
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

fn place_rel(session: &mut Session, conn: ConnectionId, position: RelativePosition, rot_h: u16) {
    let data = SyncData {
        movement_state: 1,
        position: Some(position),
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
    params: Scp106Params,
    ready: Vec<(ConnectionId, String)>,
    rng: rand::rngs::ThreadRng,
}

fn fixture() -> Option<Fixture> {
    fixture_with_config(SessionConfig::default())
}

fn fixture_with_config(config: SessionConfig) -> Option<Fixture> {
    let root = scp_fixtures::root();
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/mapgen.json"),
        root.join("world/roles.json"),
    ];
    if paths.iter().any(|p| !p.exists()) {
        fixture_guard::missing("extracted data missing");
        return None;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    assert_eq!(
        schema.game_version.as_deref(),
        Some("15.0.0"),
        "regenerate schema for Public Beta"
    );
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
    let Some(params) = Scp106Params::from_roles(&roles) else {
        fixture_guard::missing("roles.json predates the SCP-106 stalk speed");
        return None;
    };
    let mut rng = rand::thread_rng();
    let spawnpoints = RoleSpawnpoints::new(&roles, &facility, &mut rng);
    // The pocket room's "All" carries a NetIdWaypoint at y -300; without an anchor there the
    // capture teleport's relative position overflows i16 and clamps to -128 (the void).
    let waypoints = Waypoints::from_net_ids(vec![
        (100, [0.0, 0.0, 0.0]),
        (101, [40.0, 0.0, 0.0]),
        (102, [0.0, -300.0, 0.0]),
    ]);

    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let factory =
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
    let mut players = Players::new(factory, "salt".into());
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    let mut session = Session::new(config, schema, spawnpoints, waypoints, None, 20);
    session.set_scp106(params.clone());
    session.set_ragdolls(Ragdolls::new(&roles, &templates));
    session.set_rooms(sl_game::zones::Rooms::new(&facility));
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
    }
    session.set_nickname(1, "OldMan".into());
    session.set_nickname(2, "Victim".into());
    let ready = vec![
        (1, "ID_Offline_1".to_owned()),
        (2, "ID_Offline_2".to_owned()),
    ];
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    session.set_role(
        1,
        role::SCP_106,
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
    fn sdk_game(&mut self, now: f64) -> Game<'_> {
        Game::new(
            &mut self.session,
            &self.players,
            &mut self.world,
            &mut self.server,
            now,
        )
    }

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
}

#[test]
fn pb1_corroding_outline_is_targeted_replayed_and_removed_on_expiry() {
    let Some(mut f) = fixture() else { return };
    let victim = f.players.get(2).unwrap().net_id;
    let add = message_id("Effects.Outlines.OutlineAddMessage");
    let remove = message_id("Effects.Outlines.OutlineRemoveMessage");
    let pack_id = message_id(sl_game::roles::ROLE_SYNC_INFO_PACK);

    let collect = |f: &mut Fixture, now| {
        f.server.flush(now);
        f.messages(now)
    };
    let contours = |msgs: &[(ConnectionId, Vec<u8>)]| {
        let mut out = Vec::new();
        for (conn, msg) in msgs {
            let (kind, body) = unpack(msg).unwrap();
            let mut reader = NetworkReader::new(body);
            if kind == add {
                if reader.read_i32() != Ok(0x20b3_dbb0) {
                    continue;
                }
                let id = reader.read_i32().unwrap();
                if reader.read_u32() == Ok(victim) {
                    out.push((*conn, kind, id));
                }
            } else if kind == remove && reader.read_u32() == Ok(victim) {
                out.push((*conn, kind, reader.read_i32().unwrap()));
            }
        }
        out.sort_unstable();
        out
    };
    let add_peer = |f: &mut Fixture, conn, role, now| {
        f.server.on_connected(conn, now);
        f.players
            .on_add_player(&mut f.world, &mut f.server, conn, now)
            .unwrap()
            .unwrap();
        f.session.on_player_added(conn);
        f.session.set_role(
            conn,
            role,
            &f.players,
            &mut f.world,
            &mut f.server,
            now,
            &mut f.rng,
        );
        f.session
            .on_ready_client(conn, &f.players, &mut f.world, &mut f.server, now);
        f.ready.push((conn, format!("ID_Offline_{conn}")));
    };
    for conn in [1, 2] {
        f.session
            .on_ready_client(conn, &f.players, &mut f.world, &mut f.server, 0.6);
    }
    add_peer(&mut f, 3, role::SCP_049, 0.6);
    f.update(0.75);
    let no_corrosion = collect(&mut f, 0.75);
    assert!(contours(&no_corrosion).is_empty());

    assert!(
        f.session
            .enable_effect(2, "Corroding", 0.75, &f.players, &mut f.world)
    );
    f.update(1.0);
    let initial = contours(&collect(&mut f, 1.0));
    // The target and even another SCP role never receive this role-based mark.
    assert_eq!(initial.len(), 1, "{initial:?}");
    let (recipient, kind, id) = initial[0];
    assert_eq!((recipient, kind), (1, add));

    add_peer(&mut f, 4, role::SPECTATOR, 1.1);
    let before_pack = collect(&mut f, 1.1);
    assert!(contours(&before_pack).is_empty());
    f.update(1.25);
    let after_pack = collect(&mut f, 1.25);
    assert_eq!(contours(&after_pack), vec![(4, add, id)]);
    let viewer_ids: Vec<_> = after_pack
        .iter()
        .filter(|(conn, _)| *conn == 4)
        .map(|(_, msg)| unpack(msg).unwrap().0)
        .collect();
    assert!(
        viewer_ids.iter().position(|&n| n == pack_id).unwrap()
            < viewer_ids.iter().position(|&n| n == add).unwrap()
    );

    f.update(1.5);
    assert_eq!(f.session.effect_intensity(2, "Corroding"), 0);
    assert_eq!(
        contours(&collect(&mut f, 1.5)),
        vec![(1, remove, id), (4, remove, id)]
    );
    f.update(1.75);
    assert!(contours(&collect(&mut f, 1.75)).is_empty());
}

/// The attack command: target id, claimed target position, owner camera rotation, claimed owner
/// position.
fn attack_payload(target_id: i32, target_z: f32) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    write_player_id(&mut w, target_id);
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: (target_z * 256.0) as i16,
        out_of_range: false,
    }
    .write(&mut w);
    for c in [0.0f32, 0.0, 0.0, 1.0] {
        w.write_f32(c);
    }
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: 0,
        out_of_range: false,
    }
    .write(&mut w);
    w.into_bytes()
}

#[test]
fn attack_corrodes_then_captures_into_the_pocket() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.update(1.0);
    let victim_id = f.players.get(2).unwrap().player_id;
    // The first hit corrodes (40 damage + Corroding).
    f.command(1, f.params.attack, &attack_payload(victim_id, 1.0), 1.1);
    let hp = f.session.health(2).unwrap();
    assert!((hp.health - 60.0).abs() < 1e-3, "40 damage: {}", hp.health);
    assert!(f.session.effect_intensity(2, "Corroding") > 0, "corroding");
    // The attack cooldown RPC reached the owner.
    let rpcs = f.rpcs(1, f.params.attack, 1.1);
    assert!(!rpcs.is_empty());
    let mut r = NetworkReader::new(&rpcs[0]);
    let next_attack = r.read_f64().unwrap();
    assert!((next_attack - 2.35).abs() < 1e-6, "1.25 s cooldown");
    // The second hit (after the cooldown) captures into the pocket dimension.
    f.command(1, f.params.attack, &attack_payload(victim_id, 1.0), 2.4);
    let position = f.session.role(2).unwrap().position;
    // The pocket room is at y -300; the captive is teleported there (+1.5).
    assert!(
        position[1] < -200.0,
        "captured into the pocket: {position:?}"
    );
    assert!(
        f.session.effect_intensity(2, "PocketCorroding") > 0,
        "pocket corroding"
    );
    // The vigor reward synced (+0.3 on top of the movement-regenerated vigor). The exact total
    // depends on how many frames the movement detector regenerated; the reward raised the byte.
    let messages = f.messages(2.4);
    let vigor = messages
        .iter()
        .filter(|(c, m)| *c == 1 && unpack(m).unwrap().0 == message_id(STAT_MESSAGE))
        .map(|(_, m)| unpack(m).unwrap().1.to_vec())
        .find(|m| m[4] == 5 && m[5] == 0)
        .expect("vigor stat");
    assert!(
        vigor[6] >= 77,
        "the +0.3 capture reward raised vigor: {}",
        vigor[6]
    );
}

#[test]
fn pocket_decay_kills_a_captive() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.update(1.0);
    let victim_id = f.players.get(2).unwrap().player_id;
    f.command(1, f.params.attack, &attack_payload(victim_id, 1.0), 1.1);
    f.command(1, f.params.attack, &attack_payload(victim_id, 1.0), 2.4);
    assert!(f.session.effect_intensity(2, "PocketCorroding") > 0);
    // The pocket decay escalates (1.0, 1.15, ...); the Class-D (100 HP) dies within ~14 ticks.
    let mut now = 2.4;
    for _ in 0..30 {
        now += 1.0;
        f.update(now);
        if f.session.role(2).unwrap().role == role::SPECTATOR {
            break;
        }
    }
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
}

#[test]
fn pocket_exit_preserves_carried_item_and_clears_corrosion() {
    let Some(mut f) = fixture() else { return };
    let root = scp_fixtures::root();
    let items = root.join("world/items.json");
    if !items.exists() {
        fixture_guard::missing("items.json");
        return;
    }
    let data =
        sl_game::inventory::ItemData::parse(&std::fs::read_to_string(items).unwrap()).unwrap();
    f.session
        .set_inventories(sl_game::inventory::Inventories::new(data));
    let serial = f
        .session
        .inventories_mut()
        .unwrap()
        .give(
            2,
            sl_game::inventory::item::MEDKIT,
            1,
            &f.players,
            &mut f.world,
            &mut f.server,
            0.6,
        )
        .unwrap();
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.update(1.0);
    let victim = f.players.get(2).unwrap().player_id;
    f.command(1, f.params.attack, &attack_payload(victim, 1.0), 1.1);
    f.command(1, f.params.attack, &attack_payload(victim, 1.0), 2.4);
    assert!(f.session.effect_intensity(2, "PocketCorroding") > 0);
    let schema = sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap();
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let template = templates.prefabs.values().next().unwrap();
    f.session
        .add_pocket_teleport(9999, template, [0.0; 3], [0.0, 0.0, 0.0, 1.0], 1.0);
    assert!(f.session.pocket_dimension_trigger(
        2,
        9999,
        true,
        &f.players,
        &mut f.world,
        &mut f.server,
        2.5,
        None
    ));
    assert_eq!(f.session.effect_intensity(2, "PocketCorroding"), 0);
    assert_eq!(f.session.effect_intensity(2, "Corroding"), 0);
    assert!(
        f.session
            .inventories()
            .unwrap()
            .items(2)
            .iter()
            .any(|(s, _)| *s == serial)
    );
}

#[test]
fn pocket_decay_drops_the_carried_item_and_clears_corrosion() {
    let Some(mut f) = fixture() else { return };
    let root = scp_fixtures::root();
    let items = root.join("world/items.json");
    if !items.exists() {
        fixture_guard::missing("items.json");
        return;
    }
    let schema = sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap();
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let database = sl_world::ItemDatabase::load(&items, root.join("schema/schema.json")).unwrap();
    let (_, medkit) = database
        .available(0)
        .into_iter()
        .find(|(id, _)| *id == sl_game::inventory::item::MEDKIT)
        .unwrap();
    let asset = medkit.pickup.as_ref().and_then(|p| p.asset_id).unwrap();
    let template = templates
        .prefabs
        .get(&asset)
        .expect("regenerate identities.json with medkit pickup");
    f.session.add_pickup_template(
        sl_game::inventory::item::MEDKIT,
        template.clone(),
        Some(medkit.weight.kg()),
    );
    let data =
        sl_game::inventory::ItemData::parse(&std::fs::read_to_string(items).unwrap()).unwrap();
    f.session
        .set_inventories(sl_game::inventory::Inventories::new(data));
    let serial = f
        .session
        .inventories_mut()
        .unwrap()
        .give(
            2,
            sl_game::inventory::item::MEDKIT,
            1,
            &f.players,
            &mut f.world,
            &mut f.server,
            0.6,
        )
        .unwrap();
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.update(1.0);
    let victim = f.players.get(2).unwrap().player_id;
    f.command(1, f.params.attack, &attack_payload(victim, 1.0), 1.1);
    f.command(1, f.params.attack, &attack_payload(victim, 1.0), 2.4);
    for tick in 1..=30 {
        f.update(2.4 + f64::from(tick));
        if f.session.role(2).unwrap().role == role::SPECTATOR {
            break;
        }
    }
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    assert_eq!(f.session.effect_intensity(2, "PocketCorroding"), 0);
    assert!(
        !f.session
            .inventories()
            .unwrap()
            .items(2)
            .iter()
            .any(|(s, _)| *s == serial)
    );
    assert!(
        f.session
            .pickup_views(&f.world)
            .iter()
            .any(|p| p.serial == serial && p.item_type == sl_game::inventory::item::MEDKIT)
    );
}

fn start_stalk(f: &mut Fixture) -> f64 {
    assert!(f.session.can_interact(1));
    place(&mut f.session, 1, 0.0, 0);
    f.update(1.0);
    // Without vigor the stalk is refused (NotEnoughVigor to the owner).
    f.command(1, f.params.stalk, &[], 1.1);
    let rpcs = f.rpcs(1, f.params.stalk, 1.1);
    assert!(
        rpcs.iter()
            .any(|p| p == &vec![sl_game::scp106::stalk_rpc::NOT_ENOUGH_VIGOR]),
        "NotEnoughVigor"
    );
    // Grant vigor by moving: walk past the 5 m movement detector and keep walking so the
    // 2 s moving window stays open (0.03/s regen). The server follows at the role speed.
    let mut now = 1.1;
    let mut z = 0.0;
    for _ in 0..160 {
        now += 0.1;
        z += 0.4;
        place(&mut f.session, 1, z, 0);
        f.update(now);
    }
    // Now the stalk starts and submerges.
    f.command(1, f.params.stalk, &[], now + 0.1);
    let rpcs = f.rpcs(1, f.params.stalk, now + 0.1);
    assert!(
        rpcs.iter()
            .any(|p| p[0] == sl_game::scp106::stalk_rpc::ACTIVE),
        "StalkActive"
    );
    assert!(
        !f.session.can_interact(1),
        "stalking blocks general interactions"
    );
    now
}

#[test]
fn public_sdk_reads_live_scp106_vigor_and_submerge_cooldown() {
    // Keep the lobby from beginning a separate round while tracking one life.
    let mut f = fixture_with_config(SessionConfig {
        lobby_waiting_time: 120,
        ..SessionConfig::default()
    })
    .expect("required PB1 SCP-106 fixtures");
    let [scp_id, human_id] = [1, 2].map(|conn| f.players.get(conn).unwrap().player_id);
    let [scp, human] = {
        let game = f.sdk_game(0.5);
        [scp_id, human_id].map(|id| game.player(id).unwrap())
    };
    let snapshot = |f: &mut Fixture, now| scp.scp106_vigor(&f.sdk_game(now)).unwrap();
    let fresh = snapshot(&mut f, 0.5);
    assert_eq!(fresh.fraction, 0.0);
    assert_eq!(
        human.scp106_vigor(&f.sdk_game(0.5)),
        Err(Error::Unavailable)
    );

    // Walk to build vigor and enter Stalk through the usual role ability.
    let mut now = start_stalk(&mut f) + 0.1;
    let charged = snapshot(&mut f, now);
    assert!((0.35..=1.0).contains(&charged.fraction));
    assert_eq!(charged.submerge_cooldown_seconds, 0.0);

    // Stay still until ordinary drain ends Stalk and the sinkhole automatically
    // starts to emerge. No state was set directly by the test.
    let (emerged, cooldown) = (0..300)
        .find_map(|_| {
            now += 0.1;
            f.update(now);
            let state = snapshot(&mut f, now);
            (state.submerge_cooldown_seconds > 0.0).then_some((now, state))
        })
        .expect("depleted vigor should start emergence and its cooldown");
    assert_eq!(cooldown.fraction, 0.0);
    assert!((cooldown.submerge_cooldown_seconds - 5.0).abs() < 1e-6);
    assert_eq!(fresh.fraction, 0.0, "earlier snapshot was not mutated");
    // Freeze the separate simulation clock. The sinkhole and its SDK snapshot
    // both use the same server time rather than time since level load.
    f.session.update_with_simulation(
        &f.players,
        &mut f.world,
        &mut f.server,
        &f.ready,
        emerged + 2.0,
        emerged,
        0.0,
    );
    assert!((snapshot(&mut f, emerged + 2.0).submerge_cooldown_seconds - 3.0).abs() < 1e-6);
    f.update(emerged + 5.0);
    assert_eq!(
        snapshot(&mut f, emerged + 5.0).submerge_cooldown_seconds,
        0.0
    );

    f.session.set_role(
        1,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        emerged + 5.1,
        &mut f.rng,
    );
    let game = f.sdk_game(emerged + 5.1);
    assert_eq!(scp.scp106_vigor(&game), Err(Error::Stale));
    assert_eq!(
        game.player(scp_id).unwrap().scp106_vigor(&game),
        Err(Error::Unavailable)
    );
}

#[test]
fn stalk_submerges_and_drains_vigor() {
    let Some(mut f) = fixture() else { return };
    let now = start_stalk(&mut f);
    // After 3.1 s the sinkhole is fully submerged.
    let mut t = now + 0.1;
    for _ in 0..40 {
        t += 0.1;
        f.update(t);
    }
    let rpcs = f.rpcs(1, f.params.sinkhole, t);
    assert!(rpcs.iter().any(|p| p[0] == 1), "submerged");
    let positions = |messages: Vec<(ConnectionId, Vec<u8>)>| {
        messages
            .into_iter()
            .filter_map(|(c, m)| {
                let (id, body) = unpack(&m).ok()?;
                if c != 2 || id != message_id(sl_game::fpc::FPC_POSITION) {
                    return None;
                }
                let mut reader = NetworkReader::new(body);
                let count = reader.read_u16().unwrap();
                if count == 0 {
                    return Some(None);
                }
                assert_eq!(count, 1);
                let player = sl_game::fpc::read_player_id(&mut reader).unwrap();
                Some(Some((player, SyncData::read(&mut reader).unwrap())))
            })
            .collect::<Vec<_>>()
    };
    let mut near = f.session.role(1).unwrap().position;
    near[0] += 10.0;
    assert!(f.session.teleport(2, near, &mut f.server, t));
    f.update(t + 0.05);
    assert_eq!(positions(f.messages(t + 0.05)), [None]);
    assert!(
        f.session
            .enable_effect(2, "Traumatized", 10.0, &f.players, &mut f.world)
    );
    f.update(t + 0.14);
    let mut expected = NetworkWriter::new();
    expected.write_u8(1);
    sl_game::fpc::write_player_id(&mut expected, f.players.get(2).unwrap().player_id);
    expected.write_u8(0);
    let visibility = f.params.visibility;
    let packets = |messages: Vec<(ConnectionId, Vec<u8>)>, index| {
        messages
            .into_iter()
            .filter_map(|(c, m)| {
                let (id, body) = unpack(&m).ok()?;
                if id != message_id(SUBROUTINE_MESSAGE) {
                    return None;
                }
                let msg = SubroutineMessage::read(&mut NetworkReader::new(body)).ok()?;
                (msg.role == role::SCP_106 && msg.index == index).then_some((c, msg.payload))
            })
            .collect::<Vec<_>>()
    };
    let messages = f.messages(t + 0.14);
    let restored = positions(messages.clone());
    assert_eq!(packets(messages, visibility), [(1, expected.into_bytes())]);
    let (id, delta) = restored[0].unwrap();
    assert_eq!(id, f.players.get(1).unwrap().player_id);
    assert!(delta.position.is_some());
    f.session.set_role(
        2,
        role::SPECTATOR,
        &f.players,
        &mut f.world,
        &mut f.server,
        t + 0.2,
        &mut f.rng,
    );
    let snapshot = f.messages(t + 0.2);
    let owner = f.players.get(1).unwrap().net_id;
    assert!(
        snapshot.iter().any(|(c, m)| {
            let (id, body) = unpack(m).unwrap();
            *c == 2
                && id == message_id(STAT_MESSAGE)
                && body.len() == 7
                && body[..4] == owner.to_le_bytes()
                && body[4] == sl_game::stats::VIGOR_SYNC_ID
                && body[5] == 0
                && body[6] > 0
                && body[6] < u8::MAX
        }),
        "spectator receives current vigor during Stalk"
    );
    let stalk = f.params.stalk;
    let active = [(2, vec![sl_game::scp106::stalk_rpc::ACTIVE])];
    assert_eq!(packets(snapshot, stalk), active);
    f.session.set_role(
        2,
        role::OVERWATCH,
        &f.players,
        &mut f.world,
        &mut f.server,
        t + 0.3,
        &mut f.rng,
    );
    assert_eq!(packets(f.messages(t + 0.3), stalk), active);
}

#[test]
fn corroding_ticks_damage_from_the_attacker() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.update(1.0);
    let victim_id = f.players.get(2).unwrap().player_id;
    f.command(1, f.params.attack, &attack_payload(victim_id, 1.0), 1.1);
    let hp_after_hit = f.session.health(2).unwrap().health;
    // Corroding ticks 2.1 damage per second.
    f.update(2.2);
    let hp_after_tick = f.session.health(2).unwrap().health;
    assert!(
        (hp_after_hit - hp_after_tick - 2.1).abs() < 1e-3,
        "2.1 corroding damage: {hp_after_hit} -> {hp_after_tick}"
    );
}

#[test]
fn atlas_teleports_to_a_room() {
    let Some(mut f) = fixture() else { return };
    // Anchor a waypoint at a generated room so the SCP-106 can stand there with in-range
    // relative positions (the fixture's origin waypoints are far from the real rooms).
    let room_pos = f.session.room_position(0).unwrap();
    f.session.waypoints = Waypoints::from_net_ids(vec![
        (100, room_pos),
        (101, [room_pos[0] + 40.0, room_pos[1], room_pos[2]]),
        (102, [0.0, -300.0, 0.0]),
    ]);
    let start_rel = f.session.waypoints.relative(room_pos);
    place_rel(&mut f.session, 1, start_rel, 0);
    f.update(1.0);
    // Grant vigor by moving: walk out and back so the atlas destination can stay
    // inside the starting room on the 15.0 layout (walking only forward leaves
    // the generated facility).
    // The atlas needs >= 0.25 vigor; 0.03/s regen takes ~9 s of continuous moving.
    let mut now = 1.1;
    for i in 0..320 {
        now += 0.1;
        let offset = if i < 160 {
            (i as f32) * 0.4
        } else {
            ((320 - i) as f32) * 0.4
        };
        let p = [room_pos[0], room_pos[1], room_pos[2] + offset];
        let r = f.session.waypoints.relative(p);
        place_rel(&mut f.session, 1, r, 0);
        f.update(now);
    }
    // The atlas destination: near the starting room's center (close, so the cost
    // is low), expressed as a waypoint-relative position the server resolves to
    // a real room.
    let dest_world = [room_pos[0], room_pos[1], room_pos[2] + 2.0];
    let dest = f.session.waypoints.relative(dest_world);
    let mut payload = NetworkWriter::new();
    dest.write(&mut payload);
    payload.write_i16(0).write_i16(0);
    f.command(1, f.params.atlas, payload.as_bytes(), now + 0.1);
    let rpcs = f.rpcs(1, f.params.atlas, now + 0.1);
    assert!(!rpcs.is_empty(), "the atlas RPC");
    // After 2 s of submerging the atlas emerges (a teleport override goes out).
    let mut t = now + 0.1;
    let mut emerged = false;
    for _ in 0..30 {
        t += 0.1;
        f.update(t);
        let messages = received(&mut f.server, t);
        if messages.iter().any(|(c, m)| {
            *c == 1
                && unpack(m).unwrap().0
                    == message_id(
                        "PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage",
                    )
        }) {
            emerged = true;
        }
    }
    assert!(emerged, "the atlas emergence teleported SCP-106");
}

#[test]
fn changing_the_role_resets_scp106() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    f.update(1.0);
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
    // No SCP-106 RPCs after the role change.
    let rpcs = f.rpcs(1, f.params.sinkhole, 3.0);
    assert!(rpcs.is_empty());
}

#[test]
fn scp106_spawn_position_survives_the_relative_encoding() {
    let Some(mut f) = fixture() else { return };
    // The role sync carries the spawn as a RelativePosition; FpcStandardRoleBase.ReadSpawnData
    // ignores waypoint 0 entirely, and a clamped (out of range) offset lands in the void.
    // Build the waypoints the way the server does, from the map's NetIdWaypoint objects.
    let anchors: Vec<(u32, [f32; 3])> = match fixture_waypoint_anchors() {
        Some(a) => a,
        None => {
            fixture_guard::missing("waypoints");
            return;
        }
    };
    assert!(!anchors.is_empty(), "the map spawns NetIdWaypoint objects");
    f.session.waypoints = Waypoints::from_net_ids(anchors);
    f.session.set_role(
        1,
        role::SCP_106,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0,
        &mut f.rng,
    );
    let position = f.session.role(1).unwrap().position;
    let relative = f.session.waypoints.relative(position);
    assert_ne!(
        relative.waypoint, 0,
        "SCP-106 spawned at {position:?}, which has no waypoint: the client ignores the spawn data"
    );
    assert!(
        !relative.out_of_range,
        "the spawn offset from waypoint {} is out of i16 range: {relative:?}",
        relative.waypoint
    );
    // The client reconstructs the position it was sent, to within the 1/256 m accuracy.
    let back = f.session.waypoints.world(&relative);
    let error = crate::dist(&back, position);
    assert!(
        error < 0.02,
        "the relative encoding moved the spawn by {error} m: {position:?} -> {back:?}"
    );
}

/// The map objects that carry a `NetIdWaypoint`, as `main.rs` collects them.
fn fixture_waypoint_anchors() -> Option<Vec<(u32, [f32; 3])>> {
    use sl_game::map::map_objects;
    let root = scp_fixtures::root();
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).ok()?);
    let templates = sl_proto::Templates::load(&schema, &root.join("world/identities.json")).ok()?;
    let facility = MapGenerator::new(&MapGenData::load(root.join("world/mapgen.json")).ok()?)
        .ok()?
        .generate(12345);
    let (objects, _) = map_objects(&facility, &templates);
    Some(
        objects
            .iter()
            .filter(|o| o.template.net_id_waypoint)
            .enumerate()
            .map(|(i, o)| (i as u32 + 1, o.world_position))
            .collect(),
    )
}

fn dist(a: &[f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

#[test]
fn scp106_spawn_waypoint_table_is_not_saturated() {
    let Some(anchors) = fixture_waypoint_anchors() else {
        fixture_guard::missing("fixture_waypoint_anchors");
        return;
    };
    // NetIdWaypoint ids start at 32 and the table holds 255 entries, so at most 223 anchors
    // survive. Extra ones are dropped silently, and a spawn far from the survivors can clamp.
    eprintln!(
        "waypoint anchors: {} (table holds {})",
        anchors.len(),
        255 - 32
    );
    assert!(
        anchors.len() <= 255 - 32,
        "the map has {} NetIdWaypoint objects, more than the {} the id table holds; \
         later net ids are dropped (`NetIdWaypoint.Update` orders by net id and increments \
         a byte from 32)",
        anchors.len(),
        255 - 32
    );
}

#[test]
fn scp106_spawn_keeps_him_on_the_floor_over_the_first_ticks() {
    let Some(mut f) = fixture() else { return };
    // Real collision world, built the way the server builds it from colliders.json.
    let Some(physics) = fixture_physics() else {
        fixture_guard::missing("fixture_physics");
        return;
    };
    f.session.set_physics(physics, &f.world);
    f.session.waypoints = match fixture_waypoint_anchors() {
        Some(a) => Waypoints::from_net_ids(a),
        None => {
            fixture_guard::missing("waypoints");
            return;
        }
    };
    f.session.set_role(
        1,
        role::SCP_106,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0,
        &mut f.rng,
    );
    let spawn = f.session.role(1).unwrap().position;
    // HCZ rooms sit at y = -100 (oracle map_12345); the Hcz106 spawnpoint is (21, 0.9, -7)
    // local, i.e. near that height. Compare against the room, not an absolute guess.
    let room = f.session.rooms_named(20);
    assert!(!room.is_empty(), "the map has an Hcz106 room");
    let room_y = f.session.room_position(room[0]).unwrap()[1];
    assert!(
        (spawn[1] - (room_y + 0.9)).abs() < 0.05,
        "SCP-106 spawned at {spawn:?}, not at the Hcz106 spawnpoint height ({} + 0.9)",
        room_y
    );
    // The role is set mid-frame, so this update simulates a dt near a second. The spawn point
    // rests on the floor (a few millimetres inside it), and a motor that starts ungrounded
    // free-falls 0.5 * g * dt^2 in that first frame, straight through the floor.
    f.update(1.0);
    let after = f.session.role(1).unwrap().position;
    assert!(
        (after[1] - spawn[1]).abs() < 0.2,
        "SCP-106 moved {:.2} m vertically in the role-change frame ({} -> {})",
        after[1] - spawn[1],
        spawn[1],
        after[1]
    );
    // Feed the client's own position back for a second of ticks: he must stay on the floor.
    let rel = f.session.waypoints.relative(spawn);
    let mut now = 1.1;
    let mut lowest = after[1];
    for _ in 0..60 {
        now += 1.0 / 30.0;
        place_rel(&mut f.session, 1, rel, 0);
        f.update(now);
        lowest = lowest.min(f.session.role(1).unwrap().position[1]);
    }
    assert!(
        lowest > spawn[1] - 1.0,
        "SCP-106 fell {:.2} m from the spawn ({spawn:?} -> {lowest:.2}) over the first ticks",
        spawn[1] - lowest
    );
}

/// The facility's collision world with every map collider, as `main.rs` builds it.
fn fixture_physics() -> Option<sl_physics::PhysicsWorld> {
    use sl_game::collision::{Extras, build_collisions};
    use sl_game::map::map_objects;
    let root = scp_fixtures::root();
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).ok()?);
    let templates = sl_proto::Templates::load(&schema, &root.join("world/identities.json")).ok()?;
    let facility = MapGenerator::new(&MapGenData::load(root.join("world/mapgen.json")).ok()?)
        .ok()?
        .generate(12345);
    let data = sl_physics::data::ColliderFile::load(&root.join("world/colliders.json")).ok()?;
    // main.rs: (prefab instance, identity path) -> net id, handed to the world builder so the
    // room objects' colliders attach to their owners.
    let (objects, _) = map_objects(&facility, &templates);
    let owners: HashMap<(usize, String), u32> = objects
        .iter()
        .enumerate()
        .map(|(i, o)| ((o.instance, o.path.clone()), i as u32 + 1))
        .collect();
    let (physics, _) = build_collisions(&data, &facility, &owners, Extras::default()).ok()?;
    Some(physics)
}

#[test]
fn scp106_spawns_at_the_hcz106_spawnpoint_not_the_void() {
    let Some(mut f) = fixture() else { return };
    // The fixture set SCP-106 at 0.5 s. Its spawnpoint is the Hcz106 room (RoomName 20),
    // local point (21, 0.9, -7) rotated by the room's yaw. The spawn must land there, not at
    // the origin / in the void.
    let position = f.session.role(1).unwrap().position;
    let rooms = f.session.rooms_named(20);
    assert!(!rooms.is_empty(), "the map has an Hcz106 room");
    let near = rooms.iter().any(|&r| {
        let rp = f.session.room_position(r).unwrap();
        // The spawn is within the room's footprint (the local point is ~22 m from the root).
        let dx = position[0] - rp[0];
        let dz = position[2] - rp[2];
        (dx * dx + dz * dz).sqrt() < 40.0 && (position[1] - rp[1]).abs() < 5.0
    });
    assert!(
        near,
        "SCP-106 spawned at {position:?}, not near any Hcz106 room {:?}",
        rooms
            .iter()
            .map(|&r| f.session.room_position(r).unwrap())
            .collect::<Vec<_>>()
    );
    // The role sync the owner receives carries that position (FpcStandardRoleBase spawn data).
    let net_id = f.players.get(1).unwrap().net_id;
    let sync = f
        .messages(0.6)
        .iter()
        .find(|(c, m)| {
            *c == 1
                && unpack(m).unwrap().0 == message_id(sl_game::roles::ROLE_SYNC_INFO)
                && unpack(m).unwrap().1[..4] == net_id.to_le_bytes()
        })
        .map(|(_, m)| unpack(m).unwrap().1.to_vec())
        .expect("RoleSyncInfo to the SCP-106 owner");
    let mut r = NetworkReader::new(&sync);
    assert_eq!(r.read_u32().unwrap(), net_id);
    assert_eq!(r.read_i8().unwrap(), role::SCP_106);
    let rel = RelativePosition::read(&mut r).unwrap();
    assert_ne!(rel.waypoint, 0, "the spawn position has a waypoint");
    let _ = r.read_u16().unwrap(); // horizontal rotation
}

#[test]
fn pocket_exit_lands_next_to_a_connector_of_the_capture_zone() {
    let Some(mut f) = fixture() else { return };
    let Some(physics) = fixture_physics() else {
        fixture_guard::missing("fixture_physics");
        return;
    };
    f.session.set_physics(physics, &f.world);
    let root = scp_fixtures::root();
    let facility = MapGenerator::new(&MapGenData::load(root.join("world/mapgen.json")).unwrap())
        .unwrap()
        .generate(12345);
    f.session.set_connectors(&facility);
    let hcz = sl_game::zones::zone::HEAVY_CONTAINMENT;
    let poses = f.session.pocket_exit_poses(None, hcz);
    assert!(
        !poses.is_empty(),
        "the oracle map has HCZ connectors that link two rooms"
    );
    let room = f.session.rooms_named(20)[0]; // Hcz106
    let capture = f.session.room_position(room).unwrap();
    for _ in 0..8 {
        let exit = f.session.pocket_exit_position(1, capture, None);
        assert_ne!(exit, capture, "the exit did not move the victim");
        // The safe position stays within the cast range of the pose it started from, and the
        // pose is a connector of the capture room's zone.
        let nearest = poses
            .iter()
            .map(|pose| {
                let d = [exit[0] - pose.position[0], exit[2] - pose.position[2]];
                (d[0] * d[0] + d[1] * d[1]).sqrt()
            })
            .fold(f32::MAX, f32::min);
        assert!(
            nearest <= 12.1,
            "the exit {exit:?} is {nearest:.2} m from the nearest HCZ connector pose"
        );
    }
}

#[test]
fn refused_hit_has_no_corrosion_or_cooldown_and_can_retry() {
    use sl_game::session::admin::admin_flag;
    let Some(mut f) = fixture() else {
        return;
    };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.update(1.0);
    let payload = attack_payload(f.players.get(2).unwrap().player_id, 1.0);
    f.session.set_admin_flag(
        2,
        admin_flag::GOD_MODE,
        true,
        &f.players,
        &mut f.server,
        1.05,
    );
    f.command(1, f.params.attack, &payload, 1.1);
    assert_eq!(f.session.effect_intensity(2, "Corroding"), 0);
    assert!(f.rpcs(1, f.params.attack, 1.1).is_empty());
    f.session.set_admin_flag(
        2,
        admin_flag::GOD_MODE,
        false,
        &f.players,
        &mut f.server,
        1.15,
    );
    f.command(1, f.params.attack, &payload, 1.2);
    assert_eq!(f.session.health(2).unwrap().health, 60.0);
    let indices: Vec<_> = f
        .messages(1.2)
        .into_iter()
        .filter_map(|(c, m)| {
            let (id, body) = unpack(&m).ok()?;
            if c != 1 || id != message_id(SUBROUTINE_MESSAGE) {
                return None;
            }
            Some(
                SubroutineMessage::read(&mut NetworkReader::new(body))
                    .unwrap()
                    .index,
            )
        })
        .collect();
    assert_eq!(indices, [f.params.attack, f.params.sinkhole]);
}

#[test]
fn last_human_dies_instead_of_entering_pocket_during_round() {
    let Some(mut f) = fixture() else {
        return;
    };
    assert!(f.session.force_start(&mut f.world, 0.6));
    f.update(1.0);
    assert!(f.session.round_started());
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.update(1.1);
    let payload = attack_payload(f.players.get(2).unwrap().player_id, 1.0);
    f.command(1, f.params.attack, &payload, 1.2);
    assert!(f.session.effect_intensity(2, "Corroding") > 0);
    f.messages(1.2);
    f.command(1, f.params.attack, &payload, 2.5);
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    assert_eq!(f.session.effect_intensity(2, "PocketCorroding"), 0);
    assert!(f.rpcs(1, f.params.attack, 2.5).is_empty());
}

/// `LastHumanTracker` SyncVars mirror the capture snapshot byte for byte: null
/// pos + net 0 when there is no sole human target, the human's position and
/// net id while it is the last one, cleared again when it dies.
#[test]
fn last_human_tracker_publishes_orb_syncvars() {
    use sl_game::damage::{DamageHandler, KILL, translation};

    let Some(mut f) = fixture() else { return };
    let root = scp_fixtures::root();
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let template = templates
        .scene
        .iter()
        .find(|t| t.object == "Last Human Tracker")
        .expect("the tracker scene object")
        .clone();
    let comp = template
        .behaviour_index("PlayerRoles.PlayableScps.Trackers.LastHumanTracker")
        .unwrap();
    let pos_idx = template.behaviours[comp]
        .sync_var_index("_lastTargetPos")
        .unwrap();
    let net_idx = template.behaviours[comp]
        .sync_var_index("_lastTargetNetId")
        .unwrap();
    let tracker_id = f.world.spawn(
        &mut f.server,
        sl_game::objects::instantiate(&template),
        None,
        0.0,
    );
    assert!(
        f.session
            .set_last_human_tracker(tracker_id, &template, &mut f.world)
    );

    let bytes = |f: &Fixture| {
        let object = f.world.get(tracker_id).unwrap();
        (
            object.components[comp]
                .state()
                .sync_vars
                .get(pos_idx)
                .to_vec(),
            object.components[comp]
                .state()
                .sync_vars
                .get(net_idx)
                .to_vec(),
        )
    };
    assert_eq!(bytes(&f), (vec![0], vec![0, 0, 0, 0]), "initial state");

    // A second human joins the fixture round: with two humans there is no target.
    f.server.on_connected(3, 0.0);
    f.players
        .on_add_player(&mut f.world, &mut f.server, 3, 0.0)
        .unwrap()
        .unwrap();
    f.session.on_player_added(3);
    f.ready.push((3, "ID_Offline_3".to_owned()));
    f.session.set_role(
        3,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        0.5,
        &mut f.rng,
    );

    assert!(f.session.force_start(&mut f.world, 0.6));
    f.update(1.0);
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.update(1.1);
    assert_eq!(
        bytes(&f),
        (vec![0], vec![0, 0, 0, 0]),
        "two humans: no sole target is published"
    );

    // One human dies: the survivor becomes the published last target.
    f.session.deal_damage(
        3,
        DamageHandler::universal(KILL, translation::UNKNOWN),
        Some(1),
        &f.players,
        &mut f.world,
        &mut f.server,
        1.2,
    );
    f.update(1.3);
    let human_net = f.players.get(2).unwrap().net_id;
    let (pos, net) = bytes(&f);
    assert_eq!(pos.len(), 13, "present nullable vector: bool + 3 floats");
    assert_eq!(pos[0], 1, "position present");
    assert_eq!(net, human_net.to_le_bytes(), "sole human net id published");

    // The last human dies while the round is still started: the tracker clears
    // to null pos / net 0 (it only stops updating once the round has ended).
    f.session.deal_damage(
        2,
        DamageHandler::universal(KILL, translation::UNKNOWN),
        Some(1),
        &f.players,
        &mut f.world,
        &mut f.server,
        1.4,
    );
    f.update(1.5);
    assert_eq!(
        bytes(&f),
        (vec![0], vec![0, 0, 0, 0]),
        "cleared when the last human dies during the round"
    );
    let _ = (pos, net);
}

#[test]
fn active_ability_does_not_survive_death_reconnect_role_change_or_fast_restart() {
    use sl_game::damage::{DamageHandler, KILL, translation};
    for event in ["death", "reconnect", "role", "restart"] {
        let Some(mut f) = fixture() else {
            return;
        };
        let now = start_stalk(&mut f) + 0.5;
        f.update(now);
        assert!(!f.session.can_interact(1));
        match event {
            "death" => assert!(f.session.kill(
                1,
                &DamageHandler::universal(KILL, translation::UNKNOWN),
                &f.players,
                &mut f.world,
                &mut f.server,
                now
            )),
            "role" => f.session.set_role(
                1,
                role::CLASS_D,
                &f.players,
                &mut f.world,
                &mut f.server,
                now,
                &mut f.rng,
            ),
            "reconnect" => scp_fixtures::reconnect(
                &mut f.session,
                &mut f.players,
                &mut f.world,
                &mut f.server,
                now,
            ),
            _ => {
                let mut next = fixture().unwrap();
                scp_fixtures::restart(&mut f.session, &mut next.session);
                f = next;
            }
        }
        f.session.set_role(
            1,
            role::SCP_106,
            &f.players,
            &mut f.world,
            &mut f.server,
            now + 0.1,
            &mut f.rng,
        );
        received(&mut f.server, now + 0.1);
        assert!(f.session.can_interact(1), "{event}");
        f.command(1, f.params.stalk, &[], now + 0.2);
        assert_eq!(
            f.rpcs(1, f.params.stalk, now + 0.2),
            [vec![sl_game::scp106::stalk_rpc::NOT_ENOUGH_VIGOR]],
            "{event}"
        );
    }
}

/// `Scp106MovementModule.ProcessColliders`: passable door colliders the capsule touches
/// are disabled for the move, so SCP-106 walks through a closed breakable door while a
/// Class-D is stopped by the same panel.
#[test]
fn scp106_passes_through_a_closed_passable_door() {
    use sl_game::doors::Doors;
    use sl_physics::math::Affine;
    use sl_physics::{Layers, PhysicsWorld, Shape};

    let Some(mut f) = fixture() else { return };
    let root = scp_fixtures::root();
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let door_template = templates
        .nested
        .values()
        .filter(|t| {
            t.behaviours.iter().any(|b| {
                b.door
                    .as_ref()
                    .is_some_and(|d| d.damageable && d.scp106_passable)
            })
        })
        .min_by_key(|t| t.object.clone())
        .expect("a passable breakable door template")
        .clone();
    let door_id = f.world.spawn(
        &mut f.server,
        sl_game::objects::instantiate(&door_template),
        None,
        0.0,
    );
    let mut doors = Doors::new(schema);
    doors.add(
        door_id,
        &door_template,
        [2.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    );
    let mut names = vec![String::new(); 32];
    names[0] = "Default".into();
    names[8] = "Player".into();
    names[14] = "Glass".into();
    names[27] = "Door".into();
    let floor = Affine([
        [30.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, -0.5],
        [0.0, 0.0, 30.0, 0.0],
    ]);
    let panel = Affine([
        [0.2, 0.0, 0.0, 2.0],
        [0.0, 2.0, 0.0, 1.0],
        [0.0, 0.0, 1.2, 0.0],
    ]);
    f.session.set_physics(
        PhysicsWorld::new(
            Layers {
                names,
                collision_matrix: vec![u32::MAX; 32],
            },
            vec![],
            vec![
                (Shape::Box, floor, 0, false, 0, 0),
                (Shape::Box, panel, 27, false, door_id, 0),
            ],
        ),
        &f.world,
    );

    let walk = |f: &mut Fixture, conn: ConnectionId| {
        assert!(
            f.session
                .teleport(conn, [0.0, 0.0, 0.0], &mut f.server, 1.0)
        );
        let mut now = 1.0;
        for step in 0..90 {
            let x = step as f32 * 0.1;
            let data = SyncData {
                movement_state: 1,
                position: Some(RelativePosition {
                    waypoint: 32,
                    x: (x * 256.0) as i16,
                    y: 0,
                    z: 0,
                    out_of_range: false,
                }),
                rotation: Some((16384, 32768)),
                custom: false,
            };
            let mut w = NetworkWriter::new();
            data.write(&mut w);
            assert!(f.session.on_fpc_from_client(conn, w.as_bytes()));
            now += 1.0 / 60.0;
            f.session.update_with_doors(
                &f.players,
                &mut f.world,
                &mut f.server,
                &f.ready,
                Some(&doors),
                now,
                now,
                1.0 / 60.0,
            );
        }
        f.session.role(conn).unwrap().position[0]
    };

    let x106 = walk(&mut f, 1);
    assert!(
        x106 > 2.5,
        "SCP-106 crossed the closed door panel: x={x106}"
    );
    // Passing the closed door at exact state 0 also queues `ServerSpawnForAllDoor`.
    assert!(
        f.session.take_scp106_spawn_doors().contains(&door_id),
        "passing the closed passable door queues its spawn"
    );
    let xd = walk(&mut f, 2);
    assert!(xd < 2.0, "Class-D is stopped by the same panel: x={xd}");

    let layers = || {
        let mut names = vec![String::new(); 32];
        names[0] = "Default".into();
        names[8] = "Player".into();
        names[14] = "Glass".into();
        names[27] = "Door".into();
        Layers {
            names,
            collision_matrix: vec![u32::MAX; 32],
        }
    };

    // Box glass without a group (the checkpoint panes) is passable the same way:
    // per-instance exclusion does not skip group 0 the way groups did.
    f.session.set_physics(
        PhysicsWorld::new(
            layers(),
            vec![],
            vec![
                (Shape::Box, floor, 0, false, 0, 0),
                (Shape::Box, panel, 14, false, 0, 0),
            ],
        ),
        &f.world,
    );
    let xg = walk(&mut f, 1);
    assert!(xg > 2.5, "SCP-106 crosses group-0 box glass: x={xg}");

    // Mesh glass is not a BoxCollider: it blocks SCP-106 like any wall.
    // The pane extends far below the floor line the falling capsule crosses it at.
    let pane = sl_physics::TriangleMesh::new(
        vec![
            [2.0, -30.0, -1.2],
            [2.0, 2.0, -1.2],
            [2.0, 2.0, 1.2],
            [2.0, -30.0, 1.2],
        ],
        // The character approaches from -X. Face the one-sided triangles toward it.
        vec![[0, 2, 1], [0, 3, 2]],
    );
    f.session.set_physics(
        PhysicsWorld::new(
            layers(),
            vec![pane],
            vec![
                (Shape::Box, floor, 0, false, 0, 0),
                (Shape::Mesh(0), Affine::IDENTITY, 14, false, 0, 0),
            ],
        ),
        &f.world,
    );
    let xm = walk(&mut f, 1);
    assert!(xm < 2.0, "mesh glass blocks SCP-106: x={xm}");

    // A Door-layer panel whose door was never registered as passable blocks too.
    let other_door = f.world.spawn(
        &mut f.server,
        sl_game::objects::instantiate(&door_template),
        None,
        0.0,
    );
    // Tall like the mesh pane: the falling capsule must meet the panel face-on.
    let tall_panel = Affine([
        [0.2, 0.0, 0.0, 2.0],
        [0.0, 32.0, 0.0, -14.0],
        [0.0, 0.0, 1.2, 0.0],
    ]);
    f.session.set_physics(
        PhysicsWorld::new(
            layers(),
            vec![],
            vec![
                (Shape::Box, floor, 0, false, 0, 0),
                (Shape::Box, tall_panel, 27, false, other_door, 0),
            ],
        ),
        &f.world,
    );
    let xb = walk(&mut f, 1);
    assert!(xb < 2.0, "non-passable door blocks SCP-106: x={xb}");
}

/// `Scp106Role.ProcessDamageHandler`: while hidden in the sinkhole, firearm,
/// explosion, MicroHID and Tesla damage (and SCP-018 while stalking) is replaced
/// by a zero-damage handler; other damage still lands, and so does damage during
/// the submerge animation itself (the gate is `IsHidden`, not `Submerged`).
#[test]
fn submerged_scp106_takes_no_firearm_or_blast_damage() {
    use sl_game::damage::{DamageHandler, Hitbox, Kind, translation};

    let Some(mut f) = fixture() else { return };
    f.session.config.spawn_protect.enabled = false;
    let now = start_stalk(&mut f);
    let toggle = now + 0.1;

    let deal = |f: &mut Fixture, handler: DamageHandler, t: f64| {
        f.session
            .deal_damage(
                1,
                handler,
                Some(2),
                &f.players,
                &mut f.world,
                &mut f.server,
                t,
            )
            .1
    };

    // Mid-submerge the sinkhole is not hidden yet: Tesla damage lands.
    let mut t = toggle;
    for _ in 0..10 {
        t += 0.1;
        f.update(t);
    }
    let dealt = deal(
        &mut f,
        DamageHandler::universal(10.0, translation::TESLA),
        t,
    );
    assert!(
        dealt > 0.0,
        "damage during the submerge animation lands: {dealt}"
    );

    // Fully submerged (3.1 s stalk transition): the banned kinds deal nothing.
    for _ in 0..22 {
        t += 0.1;
        f.update(t);
    }
    for (label, handler) in [
        (
            "firearm",
            DamageHandler {
                attacker: None,
                damage: 50.0,
                kind: Kind::Firearm {
                    weapon: 0,
                    ammo: 0,
                    hitbox: Hitbox::Body,
                    direction: [0, 0],
                    penetration: 0.0,
                    use_hitbox_multipliers: true,
                },
            },
        ),
        (
            "explosion",
            DamageHandler {
                attacker: None,
                damage: 50.0,
                kind: Kind::Explosion {
                    force: [0.0; 3],
                    explosion_type: 0,
                },
            },
        ),
        (
            "microhid",
            DamageHandler {
                attacker: None,
                damage: 50.0,
                kind: Kind::MicroHid {
                    firing_mode: 0,
                    disintegrate: false,
                },
            },
        ),
        ("tesla", DamageHandler::universal(50.0, translation::TESLA)),
        (
            "scp018",
            DamageHandler {
                attacker: None,
                damage: 50.0,
                kind: Kind::Scp018 {
                    impact_velocity: [0.0; 3],
                    ignore_ff: false,
                },
            },
        ),
    ] {
        let dealt = deal(&mut f, handler, t);
        assert_eq!(dealt, 0.0, "{label} damage is absorbed while submerged");
    }
    // Control: an ordinary universal handler still lands.
    let dealt = deal(
        &mut f,
        DamageHandler::universal(10.0, translation::UNKNOWN),
        t,
    );
    assert!(
        dealt > 0.0,
        "non-banned damage lands while submerged: {dealt}"
    );
}

/// `Doors::atlas_candidate_doors`: only passable doors whose registered-room
/// probes (1 m either side of the portal) reach the destination room qualify.
#[test]
fn atlas_candidates_are_passable_doors_registered_to_the_room() {
    use sl_game::doors::Doors;

    let Some(mut f) = fixture() else { return };
    let root = scp_fixtures::root();
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let template = templates
        .nested
        .values()
        .filter(|t| {
            t.behaviours.iter().any(|b| {
                b.door
                    .as_ref()
                    .is_some_and(|d| d.damageable && d.scp106_passable)
            })
        })
        .min_by_key(|t| t.object.clone())
        .expect("a passable breakable door template")
        .clone();
    let mut doors = Doors::new(schema);
    let mut ids = Vec::new();
    for x in [10.0f32, 20.0] {
        let id = f.world.spawn(
            &mut f.server,
            sl_game::objects::instantiate(&template),
            None,
            0.0,
        );
        doors.add(id, &template, [x, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]);
        ids.push(id);
    }
    // Room 7 around the first door's probes, room 9 around the second's.
    let room_at = |pos: [f32; 3]| {
        if pos[0] > 15.0 { Some(9) } else { Some(7) }
    };
    let found = doors.atlas_candidate_doors(&f.world, 7, room_at);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, ids[0]);
    let found9 = doors.atlas_candidate_doors(&f.world, 9, room_at);
    assert_eq!(found9.len(), 1, "{found9:?}");
    assert_eq!(found9[0].0, ids[1]);
}

/// Pins every extracted SCP-106 parameter against independently documented 15.0
/// prefab values (see the SCP-096 counterpart).
#[test]
fn extracted_scp106_params_match_the_15_prefab() {
    let Some(f) = fixture() else { return };
    let p = &f.params;
    assert_eq!(
        (p.sinkhole, p.attack, p.stalk, p.visibility, p.atlas),
        (1, 2, 3, 4, 5)
    );
    assert!((p.max_range_sqr - 2.1).abs() < 1e-6);
    assert!((p.hit_cooldown - 1.25).abs() < 1e-9);
    assert!((p.miss_cooldown).abs() < 1e-9);
    assert!((p.damage - 40.0).abs() < 1e-6);
    assert!((p.normal_speed - 4.6).abs() < 1e-6);
    assert!((p.slowdown_speed - 2.0).abs() < 1e-6);
    assert!((p.stalk_speed - 7.0).abs() < 1e-6);
    assert!((p.radius - 0.36).abs() < 1e-6);
    assert!((p.height - 1.875).abs() < 1e-4);
    assert_eq!(p.dot_over_distance.keys.len(), 6);
}

/// PB1 FlashbangGrenade.ServerFuseEnd tests Scp106Role.FlashbangImmunity (= StalkActive)
/// before all effects and hit counting. Exercise the normal throw and stalk commands.
#[test]
#[ignore = "requires extracted PB1 datapack via SLRUSTED_TEST_DATA"]
fn pb1_scp106_stalk_prevents_flash_before_the_sinkhole_animation() {
    use sl_game::damage::HITMARKER;
    use sl_game::inventory::{Inventories, ItemData, item};

    let root = scp_fixtures::root();
    let schema = sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap();
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let flash = templates
        .prefabs
        .values()
        .find(|template| template.object == "FlashbangProjectile")
        .unwrap();
    let fuse_component = flash
        .behaviours
        .iter()
        .position(|component| component.sync_var_index("_syncTargetTime").is_some())
        .unwrap();
    let fuse_var = flash.behaviours[fuse_component]
        .sync_var_index("_syncTargetTime")
        .unwrap();
    let items =
        ItemData::parse(&std::fs::read_to_string(root.join("world/items.json")).unwrap()).unwrap();
    let waypoints = Waypoints::from_net_ids(vec![
        (100, [0.0, 0.0, 0.0]),
        (101, [40.0, 0.0, 0.0]),
        (102, [0.0, -300.0, 0.0]),
    ]);

    for stalking in [false, true] {
        let mut f = fixture_with_config(SessionConfig {
            lobby_waiting_time: 120,
            ..Default::default()
        })
        .expect("required PB1 SCP-106 fixtures");
        f.session.set_inventories(Inventories::new(items.clone()));
        assert!(f.session.set_grenade_templates(&templates) >= 2);
        for (conn, position) in [(1, [0.0, 1.0, 0.0]), (2, [0.0, 1.0, 1.0])] {
            f.world.on_ready(&mut f.server, conn, 0.6);
            assert!(f.session.teleport(conn, position, &mut f.server, 0.7));
            place_rel(&mut f.session, conn, waypoints.relative(position), 0);
        }
        f.update(0.8);
        let inv = f.session.inventories_mut().unwrap();
        inv.give(
            2,
            item::GRENADE_FLASH,
            1,
            &f.players,
            &mut f.world,
            &mut f.server,
            0.9,
        );
        let serial = inv
            .items(2)
            .into_iter()
            .find(|&(_, kind)| kind == item::GRENADE_FLASH)
            .unwrap()
            .0;
        assert!(
            inv.select(2, &serial.to_le_bytes(), &f.players, &mut f.world)
                .is_some()
        );
        for (action, now) in [(0, 1.0), (1, 2.0)] {
            let mut request = NetworkWriter::new();
            request.write_u16(serial).write_u8(action);
            if action == 1 {
                request.write_bytes(&[0, 0, 0, 127]);
                waypoints.relative([0.0, 1.6, 1.0]).write(&mut request);
                for _ in 0..3 {
                    request.write_f32(0.0);
                }
            }
            assert!(f.session.on_throwable(
                2,
                request.as_bytes(),
                &f.players,
                &mut f.world,
                &mut f.server,
                now
            ));
        }
        let (projectile_id, projectile) = f
            .world
            .objects()
            .find(|(_, object)| object.asset_id == flash.asset_id)
            .expect("flash projectile from real throw");
        let deadline = NetworkReader::new(
            projectile.components[fuse_component]
                .state()
                .sync_vars
                .get(fuse_var),
        )
        .read_f64()
        .unwrap();
        assert!(deadline > 2.1, "activated grenade fuse");
        if stalking {
            let before_fuse = deadline - 0.05;
            assert!(f.session.scp106_boost_vigor(
                1,
                &f.players,
                &mut f.world,
                &mut f.server,
                before_fuse
            ));
            f.command(1, f.params.stalk, &[], before_fuse);
            assert!(
                f.rpcs(1, f.params.stalk, before_fuse)
                    .iter()
                    .any(|payload| payload.first() == Some(&sl_game::scp106::stalk_rpc::ACTIVE))
            );
        }
        let now = deadline + 0.01;
        // Hold the exposed projectile pose still in both cases: this test is
        // about fuse/application and not about flight physics or line of sight.
        f.session.update_with_simulation(
            &f.players,
            &mut f.world,
            &mut f.server,
            &f.ready,
            now,
            now,
            0.0,
        );
        assert!(f.world.get(projectile_id).is_none());
        for name in ["Flashed", "Deafened", "Blurred"] {
            assert_eq!(
                f.session.effect_intensity(1, name),
                u8::from(!stalking),
                "{name}"
            );
        }
        let hits = f
            .messages(now)
            .into_iter()
            .filter(|(conn, bytes)| *conn == 2 && unpack(bytes).unwrap().0 == message_id(HITMARKER))
            .count();
        assert_eq!(hits, usize::from(!stalking));
    }
    println!("PB1_SCP106_STALK_FLASH_IMMUNITY_VERIFIED=1");
}
