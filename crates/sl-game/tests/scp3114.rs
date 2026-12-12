//! SCP-3114 against a Class-D: the role spawns with its stats and the two starting ragdolls,
//! the disguise is stolen from a ragdoll and synced to everyone (including late joiners),
//! the slap and strangle deal their damage, the bones conversion marks the ragdoll used,
//! and reveal / role change / death clean up. Needs the extracted data (skipped otherwise).

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch, unpack};
use sl_game::damage::Ragdolls;
use sl_game::fpc::{SyncData, write_player_id};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::scp3114::Scp3114Params;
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

fn subroutines(
    messages: &[(ConnectionId, Vec<u8>)],
    conn: ConnectionId,
    index: u8,
) -> Vec<Vec<u8>> {
    messages
        .iter()
        .filter(|(c, m)| *c == conn && unpack(m).unwrap().0 == message_id(SUBROUTINE_MESSAGE))
        .filter_map(|(_, m)| {
            let msg =
                SubroutineMessage::read(&mut NetworkReader::new(unpack(m).unwrap().1)).ok()?;
            (msg.index == index).then_some(msg.payload)
        })
        .collect()
}

/// Moves a player to `z` metres from waypoint 32, looking along `rot_h` (0 is +z).
fn place(session: &mut Session, conn: ConnectionId, z: f32, rot_h: u16) {
    let data = SyncData {
        movement_state: 2,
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

fn command(players: &Players, owner: ConnectionId, index: u8, payload: Vec<u8>) -> Vec<u8> {
    let msg = SubroutineMessage {
        index,
        target: players.get(owner).unwrap().player_id,
        role: role::SCP_3114,
        payload,
    };
    let mut w = NetworkWriter::new();
    msg.write(&mut w);
    w.into_bytes()
}

struct Fixture {
    server: MirrorServer,
    world: World,
    players: Players,
    session: Session,
    params: Scp3114Params,
    ready: Vec<(ConnectionId, String)>,
}

fn fixture() -> Option<Fixture> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/mapgen.json"),
        root.join("world/roles.json"),
        root.join("world/items.json"),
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
    let params = Scp3114Params::from_roles(&roles)?;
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
    session.set_scp3114(params.clone());
    session.set_ragdolls(Ragdolls::new(&roles, &templates));
    session.set_rooms(sl_game::zones::Rooms::new(&facility));
    let item_data =
        sl_game::inventory::ItemData::parse(&std::fs::read_to_string(&paths[4]).unwrap()).unwrap();
    session.set_inventories(sl_game::inventory::Inventories::new(item_data));
    // The drop paths need the pickup templates registered (the reveal drops everything).
    let db = sl_world::ItemDatabase::load(&paths[4], &paths[0]).unwrap();
    for (&id, item) in &db.available(0) {
        if let Some(template) = item
            .pickup
            .as_ref()
            .and_then(|p| p.asset_id)
            .and_then(|id| templates.prefabs.get(&id))
        {
            session.add_pickup_template(id, template.clone(), Some(item.weight.kg()));
        }
    }
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
    }
    session.set_nickname(1, "Bones".into());
    session.set_nickname(2, "Victim".into());
    let ready = vec![
        (1, "ID_Offline_1".to_owned()),
        (2, "ID_Offline_2".to_owned()),
    ];
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    Some(Fixture {
        server,
        world,
        players,
        session,
        params,
        ready,
    })
}

impl Fixture {
    fn spawn_roles(&mut self, now: f64) {
        let mut rng = rand::thread_rng();
        self.session.set_role(
            1,
            role::SCP_3114,
            &self.players,
            &mut self.world,
            &mut self.server,
            now,
            &mut rng,
        );
        self.session.set_role(
            2,
            role::CLASS_D,
            &self.players,
            &mut self.world,
            &mut self.server,
            now,
            &mut rng,
        );
        received(&mut self.server, now);
    }

    fn tick(&mut self, now: f64) -> Vec<(ConnectionId, Vec<u8>)> {
        self.session.update(
            &self.players,
            &mut self.world,
            &mut self.server,
            &self.ready,
            now,
        );
        received(&mut self.server, now)
    }

    fn send(&mut self, owner: ConnectionId, index: u8, payload: Vec<u8>, now: f64) {
        let bytes = command(&self.players, owner, index, payload);
        self.session
            .on_subroutine(
                owner,
                &bytes,
                &self.players,
                &mut self.world,
                &mut self.server,
                now,
            )
            .unwrap();
    }
}

#[test]
fn role_spawns_with_stats_and_starting_ragdolls() {
    let Some(mut f) = fixture() else { return };
    let objects_before = f.world.objects().count();
    f.spawn_roles(0.5);
    // The dynamic hume shield starts at ShieldOverHealth.Evaluate(1)
    // (DynamicHumeShieldController.SpawnObject): 350 for SCP-3114's stepped curve.
    let health = f.session.health(1).expect("alive");
    assert_eq!(health.max_health, 2300.0);
    assert!((health.hume_shield - 350.0).abs() < 1.0, "{health:?}");
    // The two starting ragdolls (Scientist and ClassD) in SCP-173's chamber.
    assert_eq!(f.world.objects().count(), objects_before + 2);
    let ragdolls: Vec<_> = f
        .session
        .ragdoll_infos()
        .filter(|(_, info)| info.handler.is_starting_ragdoll())
        .collect();
    assert_eq!(ragdolls.len(), 2);
    let mut roles: Vec<i8> = ragdolls.iter().map(|(_, i)| i.role).collect();
    roles.sort();
    assert_eq!(roles, vec![role::CLASS_D, role::SCIENTIST]);
    // A second SCP-3114 does not spawn them again.
    let mut rng = rand::thread_rng();
    f.session.set_role(
        2,
        role::SCP_3114,
        &f.players,
        &mut f.world,
        &mut f.server,
        0.6,
        &mut rng,
    );
    assert_eq!(
        f.session
            .ragdoll_infos()
            .filter(|(_, info)| info.handler.is_starting_ragdoll())
            .count(),
        2
    );
}

#[test]
fn disguise_steals_a_ragdoll_and_syncs_to_everyone() {
    let Some(mut f) = fixture() else { return };
    f.spawn_roles(0.5);
    // Put SCP-3114 next to a starting ragdoll.
    let (ragdoll_id, info) = f
        .session
        .ragdoll_infos()
        .find(|(_, i)| i.role == role::SCIENTIST)
        .map(|(id, i)| (id, i.clone()))
        .expect("scientist ragdoll");
    let pos = info.position;
    // Move the SCP-3114 onto the ragdoll via a position update.
    let rel = f.session.waypoints_relative(pos);
    let data = SyncData {
        movement_state: 2,
        position: Some(rel),
        rotation: Some((0, 32768)),
        custom: false,
    };
    let mut w = NetworkWriter::new();
    data.write(&mut w);
    assert!(f.session.on_fpc_from_client(1, w.as_bytes()));
    f.tick(0.6);

    // Begin the disguise: WriteNetworkBehaviour(ragdoll).
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll_id).write_u8(0);
    f.send(1, f.params.disguise, payload.into_bytes(), 2.7);
    let messages = received(&mut f.server, 2.7);
    // The progress RPC goes to everyone with a completion time 5 s ahead.
    for conn in [1, 2] {
        let rpcs = subroutines(&messages, conn, f.params.disguise);
        assert!(!rpcs.is_empty(), "disguise RPC to {conn}");
        let mut r = NetworkReader::new(&rpcs[0]);
        assert_eq!(r.read_u32().unwrap(), ragdoll_id);
        assert_eq!(r.read_u8().unwrap(), 0);
        let completion = r.read_f64().unwrap();
        assert!((completion - 7.7).abs() < 1e-6, "{completion}");
        assert_eq!(r.read_u8().unwrap(), 0, "no error");
    }

    // Five seconds later the disguise completes: identity Active, ragdoll converted.
    let messages = f.tick(7.8);
    assert!(f.session.scp3114_disguised(1));
    assert_eq!(f.session.scp3114_stolen_role(1), Some(role::SCIENTIST));
    for conn in [1, 2] {
        let rpcs = subroutines(&messages, conn, f.params.identity);
        assert!(!rpcs.is_empty(), "identity RPC to {conn}");
        let mut r = NetworkReader::new(rpcs.last().unwrap());
        let next_use = r.read_f64().unwrap();
        let _initial = r.read_f64().unwrap();
        assert!((next_use - (7.8 + 150.0)).abs() < 0.5, "{next_use}");
        assert_eq!(r.read_u32().unwrap(), ragdoll_id);
        assert_eq!(r.read_u8().unwrap(), 0);
        assert_eq!(r.read_u8().unwrap(), 0, "unit name id");
        assert_eq!(r.read_u8().unwrap(), 2, "Active");
    }
    // The ragdoll's handler is now SkinSteal (converted to bones).
    let info = f.session.ragdoll_info(ragdoll_id).unwrap();
    assert!(info.handler.is_skin_steal());

    // A second disguise attempt on the same ragdoll is refused (PreviouslyUsed).
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll_id).write_u8(0);
    // Reveal first so the AlreadyDisguised check does not fire.
    f.send(1, f.params.reveal, Vec::new(), 8.0);
    assert!(!f.session.scp3114_disguised(1));
    f.send(1, f.params.disguise, payload.into_bytes(), 8.1);
    let messages = received(&mut f.server, 8.1);
    let rpcs = subroutines(&messages, 1, f.params.disguise);
    let mut r = NetworkReader::new(rpcs.last().unwrap());
    let _net = r.read_u32().unwrap();
    let _comp = r.read_u8().unwrap();
    let _completion = r.read_f64().unwrap();
    assert_eq!(r.read_u8().unwrap(), 4, "RagdollErrorPreviouslyUsed");
}

#[test]
fn late_joiner_receives_the_active_identity() {
    let Some(mut f) = fixture() else { return };
    f.spawn_roles(0.5);
    let (ragdoll_id, info) = f
        .session
        .ragdoll_infos()
        .find(|(_, i)| i.role == role::CLASS_D)
        .map(|(id, i)| (id, i.clone()))
        .unwrap();
    let rel = f.session.waypoints_relative(info.position);
    let data = SyncData {
        movement_state: 2,
        position: Some(rel),
        rotation: Some((0, 32768)),
        custom: false,
    };
    let mut w = NetworkWriter::new();
    data.write(&mut w);
    f.session.on_fpc_from_client(1, w.as_bytes());
    f.tick(0.6);
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll_id).write_u8(0);
    f.send(1, f.params.disguise, payload.into_bytes(), 2.7);
    f.tick(7.8);
    assert!(f.session.scp3114_disguised(1));

    // A third player joins late.
    f.server.on_connected(3, 8.0);
    f.players
        .on_add_player(&mut f.world, &mut f.server, 3, 8.0)
        .unwrap()
        .unwrap();
    f.session.on_player_added(3);
    f.session.set_nickname(3, "Late".into());
    f.ready.push((3, "ID_Offline_3".to_owned()));
    f.session
        .on_ready_client(3, &f.players, &mut f.world, &mut f.server, 8.0);
    let messages = received(&mut f.server, 8.0);
    let rpcs = subroutines(&messages, 3, f.params.identity);
    assert!(!rpcs.is_empty(), "identity RPC to the late joiner");
    let mut r = NetworkReader::new(&rpcs[0]);
    let _next = r.read_f64().unwrap();
    let _initial = r.read_f64().unwrap();
    assert_eq!(r.read_u32().unwrap(), ragdoll_id);
    assert_eq!(r.read_u8().unwrap(), 0);
    assert_eq!(r.read_u8().unwrap(), 0);
    assert_eq!(r.read_u8().unwrap(), 2, "Active");
}

#[test]
fn slap_damages_and_hit_rewards_hume_shield() {
    let Some(mut f) = fixture() else { return };
    f.spawn_roles(0.5);
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.tick(0.6);
    let before = f.session.health(2).unwrap().health;
    // The attack command: owner position, camera quaternion, the target pair.
    let mut payload = NetworkWriter::new();
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: 0,
        out_of_range: false,
    }
    .write(&mut payload);
    payload.write_bytes(&[0, 0, 0, 127]);
    write_player_id(&mut payload, f.players.get(2).unwrap().player_id);
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: 256,
        out_of_range: false,
    }
    .write(&mut payload);
    f.send(1, f.params.slap, payload.into_bytes(), 2.7);
    let after = f.session.health(2).unwrap().health;
    assert!((before - after - 15.0).abs() < 0.5, "{before} -> {after}");
    let messages = received(&mut f.server, 2.7);
    let rpcs = subroutines(&messages, 2, f.params.slap);
    assert!(!rpcs.is_empty());
    assert_eq!(rpcs.last().unwrap()[0] & 2, 2, "AttackedPlayer");
}

#[test]
fn strangle_holds_drains_and_interrupts() {
    let Some(mut f) = fixture() else { return };
    f.spawn_roles(0.5);
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.tick(0.6);
    // Strangle request: target id, target position, attacker position.
    let mut payload = NetworkWriter::new();
    write_player_id(&mut payload, f.players.get(2).unwrap().player_id);
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: 256,
        out_of_range: false,
    }
    .write(&mut payload);
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: 0,
        out_of_range: false,
    }
    .write(&mut payload);
    f.send(1, f.params.strangle_index, payload.into_bytes(), 2.7);
    let messages = received(&mut f.server, 2.7);
    // TargetResync RPC with the hold.
    let rpcs = subroutines(&messages, 2, f.params.strangle_index);
    assert!(!rpcs.is_empty());
    let mut r = NetworkReader::new(&rpcs[0]);
    assert_eq!(r.read_u8().unwrap(), 0, "TargetResync");
    // The victim's health drains over the next frames.
    let before = f.session.health(2).unwrap().health;
    f.tick(3.2);
    f.tick(3.7);
    let after = f.session.health(2).unwrap().health;
    assert!(after < before, "{before} -> {after}");
    // Release: an empty command ends the hold with AttackCancelled.
    f.send(1, f.params.strangle_index, Vec::new(), 3.8);
    let messages = received(&mut f.server, 3.8);
    let rpcs = subroutines(&messages, 2, f.params.strangle_index);
    let mut r = NetworkReader::new(rpcs.last().unwrap());
    assert_eq!(r.read_u8().unwrap(), 3, "AttackCancelled");
    // The victim's health stops draining.
    let held = f.session.health(2).unwrap().health;
    f.tick(4.3);
    let later = f.session.health(2).unwrap().health;
    assert!((held - later).abs() < 0.01, "{held} -> {later}");
}

#[test]
fn dance_starts_only_for_the_skeleton_and_stops_on_movement() {
    let Some(mut f) = fixture() else { return };
    f.spawn_roles(0.5);
    place(&mut f.session, 1, 0.0, 0);
    f.tick(0.6);
    f.send(1, f.params.dance, vec![1], 2.7);
    let messages = received(&mut f.server, 2.7);
    let rpcs = subroutines(&messages, 2, f.params.dance);
    assert!(!rpcs.is_empty());
    assert_eq!(rpcs[0][0], 1, "dancing");
    // Moving more than sqrt(2.5) stops it.
    place(&mut f.session, 1, 3.0, 0);
    let messages = f.tick(2.8);
    let rpcs = subroutines(&messages, 2, f.params.dance);
    assert!(rpcs.iter().any(|p| p[0] == 0), "stopped: {rpcs:?}");
}

#[test]
fn wrong_role_and_bad_target_are_refused_without_disconnect() {
    let Some(mut f) = fixture() else { return };
    f.spawn_roles(0.5);
    // The Class-D cannot use SCP-3114's subroutines (role mismatch in the message).
    let msg = SubroutineMessage {
        index: f.params.dance,
        target: f.players.get(2).unwrap().player_id,
        role: role::CLASS_D,
        payload: vec![1],
    };
    let mut w = NetworkWriter::new();
    msg.write(&mut w);
    let logs = f
        .session
        .on_subroutine(
            2,
            w.as_bytes(),
            &f.players,
            &mut f.world,
            &mut f.server,
            2.7,
        )
        .unwrap();
    assert!(logs.is_empty());
    // A strangle at a target beyond the acquisition distance is refused.
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 10.0, 32768);
    f.tick(0.6);
    let mut payload = NetworkWriter::new();
    write_player_id(&mut payload, f.players.get(2).unwrap().player_id);
    RelativePosition::NONE.write(&mut payload);
    RelativePosition::NONE.write(&mut payload);
    f.send(1, f.params.strangle_index, payload.into_bytes(), 2.7);
    assert!(f.session.health(2).unwrap().health == 100.0);
}

#[test]
fn death_of_scp3114_leaves_a_ragdoll_with_the_disguise_role() {
    let Some(mut f) = fixture() else { return };
    f.spawn_roles(0.5);
    let (ragdoll_id, info) = f
        .session
        .ragdoll_infos()
        .find(|(_, i)| i.role == role::SCIENTIST)
        .map(|(id, i)| (id, i.clone()))
        .unwrap();
    let rel = f.session.waypoints_relative(info.position);
    let data = SyncData {
        movement_state: 2,
        position: Some(rel),
        rotation: Some((0, 32768)),
        custom: false,
    };
    let mut w = NetworkWriter::new();
    data.write(&mut w);
    f.session.on_fpc_from_client(1, w.as_bytes());
    f.tick(0.6);
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll_id).write_u8(0);
    f.send(1, f.params.disguise, payload.into_bytes(), 2.7);
    f.tick(7.8);
    assert!(f.session.scp3114_disguised(1));
    // Kill the SCP-3114.
    let kill = sl_game::damage::DamageHandler::universal(
        sl_game::damage::KILL,
        sl_game::damage::translation::UNKNOWN,
    );
    assert!(
        f.session
            .kill(1, &kill, &f.players, &mut f.world, &mut f.server, 8.0,)
    );
    assert_eq!(f.session.role(1).unwrap().role, role::SPECTATOR);
    // Its ragdoll carries the stolen role in _disguiseRole.
    let own = f
        .session
        .ragdoll_infos()
        .find(|(_, i)| i.role == role::SCP_3114)
        .map(|(_, i)| i.clone())
        .expect("SCP-3114 ragdoll");
    assert_eq!(own.disguise_role, Some(role::SCIENTIST));
}

#[test]
fn reveal_and_role_change_drop_the_inventory_and_clear_the_disguise() {
    let Some(mut f) = fixture() else { return };
    f.spawn_roles(0.5);
    let (ragdoll_id, info) = f
        .session
        .ragdoll_infos()
        .find(|(_, i)| i.role == role::CLASS_D)
        .map(|(id, i)| (id, i.clone()))
        .unwrap();
    let rel = f.session.waypoints_relative(info.position);
    let data = SyncData {
        movement_state: 2,
        position: Some(rel),
        rotation: Some((0, 32768)),
        custom: false,
    };
    let mut w = NetworkWriter::new();
    data.write(&mut w);
    f.session.on_fpc_from_client(1, w.as_bytes());
    f.tick(0.6);
    let mut payload = NetworkWriter::new();
    payload.write_u32(ragdoll_id).write_u8(0);
    f.send(1, f.params.disguise, payload.into_bytes(), 2.7);
    f.tick(7.8);
    assert!(f.session.scp3114_disguised(1));
    // Give the disguised SCP-3114 an item, then reveal: it is dropped.
    let serial = {
        let world = &mut f.world;
        let server = &mut f.server;
        let players = &f.players;
        let added = f.session.inventories_mut().and_then(|inv| {
            inv.give(
                1,
                sl_game::inventory::item::MEDKIT,
                1,
                players,
                world,
                server,
                7.9,
            )
        });
        added.expect("medkit added")
    };
    assert_eq!(
        f.session.inventories().map(|inv| inv.items(1).len()),
        Some(1),
        "the disguised SCP-3114 holds the medkit"
    );
    let payload = serial.to_le_bytes();
    assert_eq!(
        f.session
            .on_select_item(1, &payload, &f.players, &mut f.world, &mut f.server, 7.95),
        Some((serial, sl_game::inventory::item::MEDKIT))
    );
    assert!(
        f.session
            .on_select_item(1, &payload, &f.players, &mut f.world, &mut f.server, 7.96)
            .is_none()
    );
    assert_eq!(
        f.session.inventories().and_then(|i| i.current(1)),
        Some((serial, sl_game::inventory::item::MEDKIT))
    );
    f.send(1, f.params.reveal, Vec::new(), 8.0);
    assert!(!f.session.scp3114_disguised(1));
    let items = f
        .session
        .inventories()
        .map(|inv| inv.items(1).len())
        .unwrap_or(0);
    assert_eq!(items, 0, "the reveal drops everything");
    assert!(
        f.session
            .on_select_item(1, &payload, &f.players, &mut f.world, &mut f.server, 8.1)
            .is_none()
    );
    // Changing role clears the state entirely.
    let mut rng = rand::thread_rng();
    f.session.set_role(
        1,
        role::SPECTATOR,
        &f.players,
        &mut f.world,
        &mut f.server,
        8.5,
        &mut rng,
    );
    assert!(!f.session.scp3114_disguised(1));
}

#[test]
fn disguise_loss_cancels_an_active_pickup_search() {
    for change_role in [false, true] {
        let Some(mut f) = fixture() else { return };
        f.spawn_roles(0.5);
        let (ragdoll, info) = f
            .session
            .ragdoll_infos()
            .find(|(_, info)| info.role == role::CLASS_D)
            .map(|(id, info)| (id, info.clone()))
            .unwrap();
        let position = f.session.waypoints_relative(info.position);
        let mut movement = NetworkWriter::new();
        SyncData {
            movement_state: 2,
            position: Some(position),
            rotation: Some((0, 32768)),
            custom: false,
        }
        .write(&mut movement);
        assert!(f.session.on_fpc_from_client(1, movement.as_bytes()));
        f.tick(0.6);
        let mut disguise = NetworkWriter::new();
        disguise.write_u32(ragdoll).write_u8(0);
        f.send(1, f.params.disguise, disguise.into_bytes(), 2.7);
        f.tick(7.8);
        assert!(f.session.scp3114_disguised(1));
        let item_type = sl_game::inventory::item::MEDKIT;
        let pickup = f
            .session
            .place_pickup(
                &sl_mapgen::pickups::SpawnedPickup {
                    item_type,
                    position: f.session.role(1).unwrap().position,
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    weight: Some(1.0),
                    locked: false,
                    source: sl_mapgen::pickups::PickupSource::Spawnpoint("test".into()),
                    deferred: None,
                },
                &mut f.world,
                &mut f.server,
                7.9,
            )
            .unwrap();
        let mut search = NetworkWriter::new();
        search
            .write_u8(9)
            .write_u32(pickup)
            .write_f64(7.9)
            .write_f64(8.9);
        assert!(f.session.on_search(
            1,
            message_id(sl_game::pickups::SEARCH_REQUEST),
            search.as_bytes(),
            &mut f.world,
            &mut f.server,
            7.9
        ));
        assert!(
            received(&mut f.server, 7.9).iter().any(|(conn, bytes)| {
                *conn == 1
                    && unpack(bytes)
                        .is_ok_and(|(id, _)| id == message_id(sl_game::pickups::SEARCH_SESSION))
            }),
            "the server accepted the search"
        );
        if change_role {
            f.session.set_role(
                1,
                role::CLASS_D,
                &f.players,
                &mut f.world,
                &mut f.server,
                8.0,
                &mut rand::thread_rng(),
            );
        } else {
            f.send(1, f.params.reveal, Vec::new(), 8.0);
        }
        let messages = f.tick(8.1);
        assert!(
            messages.iter().any(|(conn, bytes)| {
                *conn == 1
                    && unpack(bytes).is_ok_and(|(id, payload)| {
                        id == message_id(sl_game::pickups::SEARCH_INVALIDATION) && payload == [9]
                    })
            }),
            "the active search was invalidated"
        );
        f.tick(9.0);
        assert!(
            f.session
                .pickup_views(&f.world)
                .iter()
                .any(|p| p.net_id == pickup)
        );
        assert!(
            !f.session
                .inventories()
                .unwrap()
                .items(1)
                .iter()
                .any(|(_, item)| *item == item_type)
        );
    }
}
