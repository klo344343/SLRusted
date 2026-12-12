//! SCP-106 against a Class-D: the attack corrodes then captures into the pocket dimension, the
//! stalk submerges and drains vigor, the vigor stat syncs, and the pocket decay kills a captive.
//! Needs the extracted data (skipped otherwise).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch, unpack};
use sl_game::damage::Ragdolls;
use sl_game::fpc::{SyncData, write_player_id};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::scp106::Scp106Params;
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
    let Some(params) = Scp106Params::from_roles(&roles) else {
        eprintln!("skipped: roles.json predates the SCP-106 stalk speed");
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
    let mut session = Session::new(
        SessionConfig::default(),
        schema,
        spawnpoints,
        waypoints,
        None,
        20,
    );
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
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let items = root.join("world/items.json");
    if !items.exists() {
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
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let items = root.join("world/items.json");
    if !items.exists() {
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

#[test]
fn stalk_submerges_and_drains_vigor() {
    let Some(mut f) = fixture() else { return };
    assert!(f.session.can_interact(1));
    place(&mut f.session, 1, 0.0, 0);
    f.update(1.0);
    // Without vigor the stalk is refused (NotEnoughVigor to the owner).
    f.command(1, f.params.stalk, &[], 1.1);
    let rpcs = f.rpcs(1, f.params.stalk, 1.1);
    assert!(rpcs.iter().any(|p| p == &vec![2]), "NotEnoughVigor");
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
    assert!(rpcs.iter().any(|p| p[0] == 0), "StalkActive");
    assert!(
        !f.session.can_interact(1),
        "stalking blocks general interactions"
    );
    // After 3.1 s the sinkhole is fully submerged.
    let mut t = now + 0.1;
    for _ in 0..40 {
        t += 0.1;
        f.update(t);
    }
    let rpcs = f.rpcs(1, f.params.sinkhole, t);
    assert!(rpcs.iter().any(|p| p[0] == 1), "submerged");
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
        None => return,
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
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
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
        return;
    };
    f.session.set_physics(physics, &f.world);
    f.session.waypoints = match fixture_waypoint_anchors() {
        Some(a) => Waypoints::from_net_ids(a),
        None => return,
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
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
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
        return;
    };
    f.session.set_physics(physics, &f.world);
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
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
