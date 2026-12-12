//! SCP-953 against a Class-D: spawns disguised with the disguise role's loadout, slash is
//! refused while disguised, damage while disguised converts to essence, revealing enables
//! the slash, and the fox-hunt pounce grapples a hexed victim (kill decision). Needs the
//! extracted data (skipped otherwise).

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch, unpack};
use sl_game::damage::{Attacker, DamageHandler, Ragdolls};
use sl_game::fpc::{SyncData, write_player_id};
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::scp953::Scp953Params;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::stats::STAT_MESSAGE;
use sl_game::subroutines::SubroutineMessage;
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

fn slash_payload(z: f32, targets: &[(i32, f32)]) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: (z * 256.0) as i16,
        out_of_range: false,
    }
    .write(&mut w);
    for c in [0i8, 0, 0, 127] {
        w.write_i8(c);
    }
    for (id, tz) in targets {
        write_player_id(&mut w, *id);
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

struct Fixture {
    session: Session,
    players: Players,
    world: World,
    server: MirrorServer,
    params: Scp953Params,
    ready: Vec<(ConnectionId, String)>,
    rng: rand::rngs::ThreadRng,
    roles: Vec<HumanRoleData>,
}

/// Under `SLRUSTED_STRICT_FIXTURES=1` missing/invalid extracted data fails the
/// test instead of silently skipping it.
fn require(f: Option<Fixture>) -> Option<Fixture> {
    if f.is_none() {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing SCP-953 fixtures"
        );
    }
    f
}

fn fixture() -> Option<Fixture> {
    fixture_inner(true, true, true)
}

/// A fixture without the pre-assigned SCP-953/Class-D roles (flag tests assign
/// their own), optionally without registering the SCP-953 params at all.
fn fixture_bare(with_params: bool) -> Option<Fixture> {
    fixture_inner(false, with_params, false)
}

fn fixture_inner(assign_roles: bool, with_params: bool, with_rig: bool) -> Option<Fixture> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/mapgen.json"),
        root.join("world/roles.json"),
        root.join("world/disguises.json"),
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
    let disguises =
        serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&paths[4]).unwrap())
            .ok()
            .and_then(|v| serde_json::from_value(v.get("disguises")?.clone()).ok())?;
    let params = Scp953Params::from_roles(&roles, disguises)?;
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
    if with_params {
        session.set_scp953(params.clone());
    }
    if with_rig {
        session
            .load_scp953_rig(&root.join("world/grapple-rig-v2.json"))
            .expect("extract the 15.0 grapple prefab");
    }
    session.set_ragdolls(Ragdolls::new(&roles, &templates));
    let items_json = std::fs::read_to_string(&paths[5]).unwrap();
    session.set_inventories(Inventories::new(ItemData::parse(&items_json).unwrap()));
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
    }
    session.set_nickname(1, "Fox".into());
    session.set_nickname(2, "Victim".into());
    let ready = vec![
        (1, "ID_Offline_1".to_owned()),
        (2, "ID_Offline_2".to_owned()),
    ];
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    if assign_roles {
        session.set_role(
            1,
            role::SCP_953,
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
    }
    Some(Fixture {
        session,
        players,
        world,
        server,
        params,
        ready,
        rng,
        roles,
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

    fn step_frames(&mut self, from: f64, frames: u32) {
        for frame in 1..=frames {
            self.update(from + f64::from(frame) / 60.0);
        }
    }

    fn messages(&mut self, now: f64) -> Vec<(ConnectionId, Vec<u8>)> {
        received(&mut self.server, now)
    }

    fn essence_synced(&mut self, now: f64) -> bool {
        self.messages(now).iter().any(|(_, m)| {
            if unpack(m).map_or(0, |(id, _)| id) != message_id(STAT_MESSAGE) {
                return false;
            }
            let (_, payload) = unpack(m).unwrap();
            NetworkReader::new(payload).read_u32().is_ok_and(|net_id| {
                let mut r = NetworkReader::new(payload);
                r.read_u32().unwrap();
                net_id != 0 && r.read_u8() == Ok(6)
            })
        })
    }

    /// Deal damage to the disguised 953 so essence conversion funds the reveal.
    fn fund_essence(&mut self, now: f64) {
        let attacker = Attacker {
            net_id: self.players.get(2).unwrap().net_id,
            player_id: self.players.get(2).unwrap().player_id,
            nickname: "Victim".into(),
            role: role::CLASS_D,
            unit_name_id: 0,
        };
        let handler = DamageHandler::scp953(
            attacker,
            1000.0,
            sl_game::damage::scp953_damage::SLASH,
            sl_game::waypoints::RelativePosition::NONE,
        );
        self.session.deal_damage(
            1,
            handler,
            Some(2),
            &self.players,
            &mut self.world,
            &mut self.server,
            now,
        );
    }

    /// Funds essence, waits out the spawn disguise cooldown (5 s), reveals and
    /// returns the time after the reveal transition completed.
    fn reveal(&mut self, now: f64) -> f64 {
        self.fund_essence(now);
        self.step_frames(now, 360);
        let cmd_at = now + 6.1;
        let mut payload = NetworkWriter::new();
        payload
            .write_i32(self.params.reveal_index as i32)
            .write_u8(sl_game::scp953::disguise_request::NORMAL);
        self.command(1, self.params.polymorphic, payload.as_bytes(), cmd_at);
        // Reveal transition (0.8 s) at 60 Hz frames.
        self.step_frames(cmd_at, 60);
        cmd_at + 1.0
    }
}

#[test]
fn spawn_disguised_slash_gated_until_reveal() {
    let Some(mut f) = require(fixture()) else {
        return;
    };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.update(1.0);
    let victim_id = f.players.get(2).unwrap().player_id;
    let before = f.session.health(2).unwrap().health;
    // Disguised as a non-attack role: the slash is refused.
    f.command(
        1,
        f.params.slash,
        &slash_payload(0.0, &[(victim_id, 1.0)]),
        1.5,
    );
    f.update(1.6);
    assert_eq!(
        f.session.health(2).unwrap().health,
        before,
        "disguised slash must be refused"
    );
    // Essence stat (sync id 6) was synced on role change.
    assert!(f.essence_synced(1.6), "essence stat sync expected");
    // Fund essence via disguised damage, then reveal.
    let t = f.reveal(2.0);
    // Revealed slash lands for BaseDamage (30) on an unarmored Class-D.
    let before = f.session.health(2).unwrap().health;
    f.command(
        1,
        f.params.slash,
        &slash_payload(0.0, &[(victim_id, 1.0)]),
        t + 0.5,
    );
    f.update(t + 0.6);
    let after = f.session.health(2).unwrap().health;
    assert!(
        (before - after - 30.0).abs() < 0.01,
        "revealed slash damage: {before} -> {after}"
    );
}

#[test]
fn fox_hunt_pounce_grapple_kill_decision() {
    check_grapple_decision(
        sl_game::scp953::grapple_decision::KILL,
        sl_game::scp953::fate::ABANDONED,
    );
}

#[test]
fn fox_hunt_pounce_grapple_disguise_decision() {
    check_grapple_decision(
        sl_game::scp953::grapple_decision::DISGUISE,
        sl_game::scp953::fate::DISGUISED,
    );
}

fn check_grapple_decision(choice: u8, final_fate: u8) {
    let Some(mut f) = require(fixture()) else {
        return;
    };
    // Physics floor so the motor grounds the pounce (pattern from the SCP-939 tests).
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/colliders.json");
    if !path.exists() {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing colliders.json for the SCP-953 motor test"
        );
        return;
    }
    let mut colliders = sl_physics::data::ColliderFile::load(&path).unwrap();
    let layer = colliders
        .layers
        .iter()
        .position(|name| name == "Default")
        .unwrap();
    colliders.prefabs.insert(
        "test:scp953-floor".into(),
        vec![
            serde_json::from_value(serde_json::json!({
                "layer": layer, "matrix": [1,0,0,0,0,1,0,0,0,0,1,0], "path": "floor",
                "shape": "box", "center": [0.0, -0.5, 0.0], "size": [30.0, 1.0, 30.0]
            }))
            .unwrap(),
        ],
    );
    let mut builder = sl_physics::data::WorldBuilder::new(&colliders);
    assert!(
        builder
            .add_prefab(
                "test:scp953-floor",
                [0.0; 3],
                sl_game::geometry::yaw_rotation(0.0),
                0,
                |_| 0
            )
            .unwrap()
    );
    f.session
        .set_physics(builder.build_with_dynamics().unwrap(), &f.world);

    let mut t = f.reveal(1.0);
    // A rotated movable waypoint over the arena: the grapple starts inside its
    // frame, and the yaw check below drags the victim out of it.
    const ROTATED_FRAME: u8 = 7;
    f.session.waypoints.set_movable(
        ROTATED_FRAME,
        [0.0, 0.0, 0.0],
        sl_game::geometry::yaw_rotation(90.0),
        [0.0, 0.0, 0.0],
        [20.0, 20.0, 20.0],
    );
    place(&mut f.session, 1, 0.0, 0);
    assert!(f.session.teleport(2, [0.0, 0.9, 2.0], &mut f.server, t));
    let y = sl_game::spawnpoints::base_role(&f.roles, i32::from(role::SCP_953))
        .unwrap()
        .movement
        .as_ref()
        .unwrap()
        .height
        * 0.5;
    assert!(f.session.teleport(1, [0.0, y, 0.0], &mut f.server, t));
    t += 0.1;
    f.update(t);
    // Fox hunt on: hexes the victim within 15 m on transition end (1 s).
    f.command(1, f.params.fox_hunt, &[], t);
    f.step_frames(t, 90);
    t += 1.5;
    assert!(
        f.session
            .effect_intensity_for_test(2, "CustomPlayerEffects.Hexed")
            > 0,
        "fox hunt must hex the victim in range"
    );
    // Fox hunt off (manual exit cooldown applies, transition 0.5 s).
    f.command(1, f.params.fox_hunt, &[], t);
    f.step_frames(t, 45);
    t += 0.75;
    // Charge the pounce (Zoom held) for the full 1.5 s.
    let mut hold = NetworkWriter::new();
    hold.write_bool(true).write_bool(false);
    f.command(1, f.params.pounce, hold.as_bytes(), t);
    f.step_frames(t, 110);
    t += 110.0 / 60.0;
    // Request the trigger (Shoot) while still holding.
    let mut req = NetworkWriter::new();
    req.write_bool(true).write_bool(true);
    f.command(1, f.params.pounce, req.as_bytes(), t);
    let victim_spawn_yaw = f.session.role(2).unwrap().yaw;
    // Drive forward in 60 Hz frames claiming pounce motion until the grapple lands.
    let mut grappled = false;
    for _ in 0..90 {
        t += 1.0 / 60.0;
        let cur = f.session.role(1).unwrap().position;
        let next = [cur[0], cur[1], cur[2] + 0.25];
        let mut packet = NetworkWriter::new();
        SyncData {
            movement_state: 1,
            position: Some(f.session.waypoints.relative(next)),
            rotation: None,
            custom: false,
        }
        .write(&mut packet);
        assert!(f.session.on_fpc_from_client(1, packet.as_bytes()));
        f.update(t);
        let _ = f.messages(t);
        if f.session
            .effect_intensity_for_test(2, "CustomPlayerEffects.Grappled")
            > 0
        {
            grappled = true;
            break;
        }
    }
    assert!(grappled, "pounce must grapple the hexed victim");
    t += 1.0 / 60.0;
    f.update(t);
    assert_eq!(
        f.session.role(2).unwrap().yaw,
        victim_spawn_yaw,
        "drag must not overwrite look"
    );
    // Live look (`FpcState.rot_h` via `view_yaw`), not the role snapshot above:
    // drag the victim out of the rotated movable waypoint into a static frame
    // and require the same world yaw afterwards.
    assert_eq!(
        f.session
            .waypoints
            .relative(f.session.role(2).unwrap().position)
            .waypoint,
        ROTATED_FRAME,
        "yaw regression must begin inside the rotated waypoint"
    );
    let yaw_before = f.session.view_yaw(2, f32::NAN);
    // Outside the 20 m waypoint but still over the 30 m test floor.
    assert!(f.session.teleport(1, [0.0, y, 12.0], &mut f.server, t));
    for _ in 0..90 {
        t += 1.0 / 60.0;
        f.update(t);
        let _ = f.messages(t);
        if f.session.role(2).unwrap().position == f.session.role(1).unwrap().position {
            break;
        }
    }
    assert_eq!(
        f.session.role(2).unwrap().position,
        f.session.role(1).unwrap().position,
        "drag must follow the attacker out of the rotated waypoint"
    );
    assert_ne!(
        f.session
            .waypoints
            .relative(f.session.role(2).unwrap().position)
            .waypoint,
        ROTATED_FRAME,
        "yaw regression must actually cross into a different waypoint"
    );
    let yaw_after = f.session.view_yaw(2, f32::NAN);
    let diff = (yaw_after - yaw_before).rem_euclid(360.0);
    assert!(
        diff < 0.5 || diff > 359.5,
        "world yaw changed across rotated waypoints: {yaw_before} -> {yaw_after}"
    );
    // Both choices kill the victim after the decision animation.
    let mut decision = NetworkWriter::new();
    decision
        .write_u8(sl_game::scp953::grapple_request::DECISION_MADE)
        .write_u8(choice);
    f.command(1, f.params.grapple, decision.as_bytes(), t + 0.1);
    let mut fates = Vec::new();
    for _ in 0..150 {
        t += 1.0 / 60.0;
        f.update(t);
        for (conn, m) in f.messages(t) {
            let (id, payload) = unpack(&m).unwrap();
            if conn == 2
                && id
                    == message_id(
                        "PlayerRoles.PlayableScps.Scp953.Scp953GrapplePhysicsSynchronizer+FateChangedMessage",
                    )
            {
                let mut r = NetworkReader::new(payload);
                fates.push((
                    r.read_u16().unwrap(),
                    r.read_u8().unwrap(),
                    r.read_u16().unwrap(),
                ));
            }
        }
    }
    assert_eq!(
        f.session.role(2).unwrap().role,
        role::SPECTATOR,
        "the grapple decision must kill the victim"
    );
    let body = f
        .session
        .ragdoll_infos()
        .find(|(_, info)| info.owner_player_id == f.players.get(2).unwrap().player_id)
        .expect("dead grapple victim's body")
        .1
        .serial;
    assert_ne!(body, 0);
    assert_eq!(fates.len(), 2, "one DraggedDead then one final fate");
    let sim = fates[0].0;
    assert_eq!(
        fates,
        [
            (sim, sl_game::scp953::fate::DRAGGED_DEAD, body),
            (sim, final_fate, body),
        ]
    );
}

/// Gives connection 1 a gun and reserve 9mm ammo as a Class-D, parked far away.
fn arm_class_d(f: &mut Fixture) {
    f.session.set_role(
        1,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0,
        &mut f.rng,
    );
    let inv = f.session.inventories_mut().unwrap();
    inv.give(
        1,
        item::GUN_COM15,
        1,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.1,
    )
    .unwrap();
    inv.give(
        1,
        item::AMMO_9,
        17,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.1,
    )
    .unwrap();
    assert!(
        f.session
            .teleport(1, [500.0, 0.0, 500.0], &mut f.server, 1.2)
    );
}

#[test]
fn spawn_without_assign_inventory_preserves_items_and_reserve() {
    let Some(mut f) = require(fixture_bare(true)) else {
        return;
    };
    arm_class_d(&mut f);
    let before_items = f.session.inventories().unwrap().items(1);
    assert!(!before_items.is_empty(), "setup must hold a gun");
    // UseSpawnpoint only: the disguise applies (and teleports), inventory is untouched.
    f.session.set_role_with_flags(
        1,
        role::SCP_953,
        sl_game::roles::spawn_flags::USE_SPAWNPOINT
            | sl_game::roles::spawn_flags::SHOW_INTRO_SCREEN,
        &f.players,
        &mut f.world,
        &mut f.server,
        2.0,
        &mut f.rng,
    );
    assert_eq!(f.session.role(1).unwrap().role, role::SCP_953);
    assert_eq!(
        f.session.role(1).unwrap().spawn_flags,
        sl_game::roles::spawn_flags::USE_SPAWNPOINT
            | sl_game::roles::spawn_flags::SHOW_INTRO_SCREEN
    );
    let position = f.session.role(1).unwrap().position;
    assert_ne!(
        position,
        [500.0, 0.0, 500.0],
        "UseSpawnpoint must move the player to the disguise spawnpoint"
    );
    let inv = f.session.inventories().unwrap();
    assert_eq!(
        inv.items(1),
        before_items,
        "items must survive a spawn without AssignInventory"
    );
    assert_eq!(
        inv.reserve_ammo(1, item::AMMO_9),
        17,
        "reserve ammo must survive a spawn without AssignInventory"
    );
}

#[test]
fn spawn_without_use_spawnpoint_preserves_pose_but_still_assigns_a_disguise() {
    let Some(mut f) = require(fixture_bare(true)) else {
        return;
    };
    arm_class_d(&mut f);
    let yaw_before = f.session.view_yaw(1, f.session.role(1).unwrap().yaw);
    let old_gun = f
        .session
        .inventories()
        .unwrap()
        .items(1)
        .into_iter()
        .find(|(_, kind)| *kind == item::GUN_COM15)
        .unwrap();
    // Clear earlier traffic; check the disguise actually sent for this role change.
    let _ = f.messages(1.3);
    // AssignInventory runs, but the selected disguise must not move this player.
    f.session.set_role_with_flags(
        1,
        role::SCP_953,
        sl_game::roles::spawn_flags::ASSIGN_INVENTORY
            | sl_game::roles::spawn_flags::SHOW_INTRO_SCREEN,
        &f.players,
        &mut f.world,
        &mut f.server,
        2.0,
        &mut f.rng,
    );
    assert_eq!(f.session.role(1).unwrap().role, role::SCP_953);
    assert_eq!(
        f.session.role(1).unwrap().position,
        [500.0, 0.0, 500.0],
        "position must survive a spawn without UseSpawnpoint"
    );
    assert_eq!(
        f.session.role(1).unwrap().yaw,
        yaw_before,
        "view direction must survive a spawn without UseSpawnpoint"
    );
    assert_eq!(
        f.session.role(1).unwrap().spawn_flags,
        sl_game::roles::spawn_flags::ASSIGN_INVENTORY
            | sl_game::roles::spawn_flags::SHOW_INTRO_SCREEN
    );
    let owner = f.players.get(1).unwrap().player_id;
    let disguise_controller = f.params.disguise_controller;
    let active = f
        .messages(2.0)
        .into_iter()
        .find_map(|(conn, m)| {
            let (id, data) = unpack(&m).ok()?;
            if conn != 1 || id != message_id(sl_game::subroutines::SUBROUTINE_MESSAGE) {
                return None;
            }
            let rpc = SubroutineMessage::read(&mut NetworkReader::new(data)).ok()?;
            (rpc.target == owner && rpc.role == role::SCP_953 && rpc.index == disguise_controller)
                .then(|| NetworkReader::new(&rpc.payload).read_i32().unwrap() as usize)
        })
        .expect("disguise RPC to the owner");
    assert!(f.params.default_disguises().contains(&active));
    assert_ne!(active, f.params.reveal_index);
    assert!(!f.session.inventories().unwrap().items(1).contains(&old_gun));
}

#[test]
fn direct_assignment_without_params_is_inert() {
    let Some(mut f) = require(fixture_bare(false)) else {
        return;
    };
    // No disguise registry was registered with the session: a direct assignment
    // still sets the role (admin intent) but must not panic or grant abilities.
    f.session.set_role(
        1,
        role::SCP_953,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0,
        &mut f.rng,
    );
    assert_eq!(f.session.role(1).unwrap().role, role::SCP_953);
    f.update(1.5);
    f.command(1, 1, &[], 1.6);
    f.update(1.7);
    assert_eq!(f.session.role(1).unwrap().role, role::SCP_953);
}

/// Lands a pounce grapple on the hexed Class-D (the setup tail of
/// `check_grapple_decision`, without its decision): physics floor, reveal, fox
/// hunt, charged pounce. Returns the time the grapple landed, or `None` when the
/// collider fixture is absent.
fn grapple_hexed_victim(f: &mut Fixture, start: f64) -> Option<f64> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/colliders.json");
    if !path.exists() {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing colliders.json for the SCP-953 motor test"
        );
        return None;
    }
    let mut colliders = sl_physics::data::ColliderFile::load(&path).unwrap();
    let layer = colliders
        .layers
        .iter()
        .position(|name| name == "Default")
        .unwrap();
    colliders.prefabs.insert(
        "test:scp953-floor".into(),
        vec![
            serde_json::from_value(serde_json::json!({
                "layer": layer, "matrix": [1,0,0,0,0,1,0,0,0,0,1,0], "path": "floor",
                "shape": "box", "center": [0.0, -0.5, 0.0], "size": [30.0, 1.0, 30.0]
            }))
            .unwrap(),
        ],
    );
    let mut builder = sl_physics::data::WorldBuilder::new(&colliders);
    assert!(
        builder
            .add_prefab(
                "test:scp953-floor",
                [0.0; 3],
                sl_game::geometry::yaw_rotation(0.0),
                0,
                |_| 0
            )
            .unwrap()
    );
    f.session
        .set_physics(builder.build_with_dynamics().unwrap(), &f.world);

    let mut t = f.reveal(start);
    place(&mut f.session, 1, 0.0, 0);
    assert!(f.session.teleport(2, [0.0, 0.9, 2.0], &mut f.server, t));
    let y = sl_game::spawnpoints::base_role(&f.roles, i32::from(role::SCP_953))
        .unwrap()
        .movement
        .as_ref()
        .unwrap()
        .height
        * 0.5;
    assert!(f.session.teleport(1, [0.0, y, 0.0], &mut f.server, t));
    t += 0.1;
    f.update(t);
    // Fox hunt on: hexes the victim within 15 m on transition end (1 s).
    f.command(1, f.params.fox_hunt, &[], t);
    f.step_frames(t, 90);
    t += 1.5;
    assert!(
        f.session
            .effect_intensity_for_test(2, "CustomPlayerEffects.Hexed")
            > 0,
        "fox hunt must hex the victim in range"
    );
    // Fox hunt off (manual exit cooldown applies, transition 0.5 s).
    f.command(1, f.params.fox_hunt, &[], t);
    f.step_frames(t, 45);
    t += 0.75;
    // Charge the pounce (Zoom held) for the full 1.5 s.
    let mut hold = NetworkWriter::new();
    hold.write_bool(true).write_bool(false);
    f.command(1, f.params.pounce, hold.as_bytes(), t);
    f.step_frames(t, 110);
    t += 110.0 / 60.0;
    // Request the trigger (Shoot) while still holding.
    let mut req = NetworkWriter::new();
    req.write_bool(true).write_bool(true);
    f.command(1, f.params.pounce, req.as_bytes(), t);
    // Drive forward in 60 Hz frames claiming pounce motion until the grapple lands.
    let mut grappled = false;
    for _ in 0..90 {
        t += 1.0 / 60.0;
        let cur = f.session.role(1).unwrap().position;
        let next = [cur[0], cur[1], cur[2] + 0.25];
        let mut packet = NetworkWriter::new();
        SyncData {
            movement_state: 1,
            position: Some(f.session.waypoints.relative(next)),
            rotation: None,
            custom: false,
        }
        .write(&mut packet);
        assert!(f.session.on_fpc_from_client(1, packet.as_bytes()));
        f.update(t);
        let _ = f.messages(t);
        if f.session
            .effect_intensity_for_test(2, "CustomPlayerEffects.Grappled")
            > 0
        {
            grappled = true;
            break;
        }
    }
    assert!(grappled, "pounce must grapple the hexed victim");
    Some(t)
}

/// Kills the Class-D once so a prior-life corpse stays spawned under its
/// (recyclable) player id, then respawns it; returns the prior corpse serial.
fn seed_prior_corpse(f: &mut Fixture) -> u16 {
    let victim_player_id = f.players.get(2).unwrap().player_id;
    let fox = Attacker {
        net_id: f.players.get(1).unwrap().net_id,
        player_id: f.players.get(1).unwrap().player_id,
        nickname: "Fox".into(),
        role: role::SCP_953,
        unit_name_id: 0,
    };
    let handler = DamageHandler::scp953(
        fox,
        -1.0,
        sl_game::damage::scp953_damage::POUNCE,
        sl_game::waypoints::RelativePosition::NONE,
    );
    f.session.deal_damage(
        2,
        handler,
        Some(1),
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0,
    );
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    let prior = f
        .session
        .ragdoll_infos()
        .find(|(_, info)| info.owner_player_id == victim_player_id)
        .expect("prior corpse")
        .1
        .serial;
    assert_ne!(prior, 0);
    f.session.set_role(
        2,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        2.0,
        &mut f.rng,
    );
    prior
}

fn lethal_hit(f: &mut Fixture, victim: ConnectionId, attacker_conn: ConnectionId, t: f64) {
    let a = f.players.get(attacker_conn).unwrap();
    let role_i8 = f.session.role(attacker_conn).unwrap().role;
    let attacker = Attacker {
        net_id: a.net_id,
        player_id: a.player_id,
        nickname: match attacker_conn {
            1 => "Fox".into(),
            _ => "Victim".into(),
        },
        role: role_i8,
        unit_name_id: 0,
    };
    let handler = DamageHandler::scp953(
        attacker,
        -1.0,
        sl_game::damage::scp953_damage::POUNCE,
        sl_game::waypoints::RelativePosition::NONE,
    );
    f.session.deal_damage(
        victim,
        handler,
        Some(attacker_conn),
        &f.players,
        &mut f.world,
        &mut f.server,
        t,
    );
}

/// Drains updates until an Abandoned fate arrives; returns (sim, fate, serial)s
/// seen since the last drain point.
fn drain_until_abandoned(f: &mut Fixture, t: &mut f64) -> Vec<(u16, u8, u16)> {
    let mut by_peer = [Vec::new(), Vec::new(), Vec::new()];
    let peers = if f.players.get(3).is_some() { 3 } else { 2 };
    for _ in 0..90 {
        *t += 1.0 / 60.0;
        f.update(*t);
        for (conn, m) in f.messages(*t) {
            let (id, payload) = unpack(&m).unwrap();
            if id
                == message_id(
                    "PlayerRoles.PlayableScps.Scp953.Scp953GrapplePhysicsSynchronizer+FateChangedMessage",
                )
            {
                let mut r = NetworkReader::new(payload);
                let sim = r.read_u16().unwrap();
                let fate = r.read_u8().unwrap();
                let serial = match fate {
                    sl_game::scp953::fate::DRAGGED_DEAD
                    | sl_game::scp953::fate::DISGUISED
                    | sl_game::scp953::fate::ABANDONED => r.read_u16().unwrap(),
                    _ => 0,
                };
                by_peer[conn as usize - 1].push((sim, fate, serial));
            }
        }
        if by_peer[..peers].iter().all(|fates| {
            fates
                .iter()
                .any(|&(_, fate, _)| fate == sl_game::scp953::fate::ABANDONED)
        }) {
            break;
        }
    }
    for list in &by_peer[1..peers] {
        assert_eq!(
            &by_peer[0], list,
            "each recipient must receive the same ordered transitions"
        );
    }
    std::mem::take(&mut by_peer[0])
}

#[test]
fn abandoned_ragdoll_serial_never_falls_back_to_a_prior_corpse() {
    let Some(mut f) = require(fixture()) else {
        return;
    };
    let prior = seed_prior_corpse(&mut f);
    let Some(mut t) = grapple_hexed_victim(&mut f, 3.0) else {
        return;
    };
    // God-mode victim: the finish damage creates no new corpse for this grapple,
    // so the native serial is the default 0 — never the prior life's corpse.
    f.session.set_admin_flag(
        2,
        sl_game::session::admin::admin_flag::GOD_MODE,
        true,
        &f.players,
        &mut f.server,
        t,
    );
    let _ = f.messages(t);
    lethal_hit(&mut f, 1, 2, t);
    assert_eq!(f.session.role(1).unwrap().role, role::SPECTATOR);
    let _ = f.messages(t);
    let fates = drain_until_abandoned(&mut f, &mut t);
    assert!(
        fates
            .iter()
            .any(|&(_, fate, serial)| { fate == sl_game::scp953::fate::ABANDONED && serial == 0 }),
        "Abandoned must carry 0 when this grapple created no corpse, got {fates:?} (prior corpse serial {prior})"
    );
    assert!(
        fates.iter().all(|&(_, _, serial)| serial != prior),
        "no fate may carry the prior corpse serial {prior}, got {fates:?}"
    );
}

#[test]
fn abandoned_keeps_the_linked_serial_after_the_corpse_is_removed() {
    let Some(mut f) = require(fixture()) else {
        return;
    };
    let prior = seed_prior_corpse(&mut f);
    let Some(mut t) = grapple_hexed_victim(&mut f, 3.0) else {
        return;
    };
    let _ = f.messages(t);
    // External lethal hit on the dragged victim: the creation event links S_new
    // and the fate becomes DraggedDead before the attacker ever goes away.
    lethal_hit(&mut f, 2, 1, t);
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    // A prior same-timestamp drain consumed this send tick; flush the synchronous death event.
    f.server.flush(t);
    let linked = f
        .messages(t)
        .iter()
        .find_map(|(_, m)| {
            let (id, payload) = unpack(m).ok()?;
            if id
                != message_id(
                    "PlayerRoles.PlayableScps.Scp953.Scp953GrapplePhysicsSynchronizer+FateChangedMessage",
                )
            {
                return None;
            }
            let mut r = NetworkReader::new(payload);
            let _sim = r.read_u16().ok()?;
            let fate = r.read_u8().ok()?;
            (fate == sl_game::scp953::fate::DRAGGED_DEAD)
                .then(|| r.read_u16().unwrap_or(0))
        })
        .expect("DraggedDead fate linked at the victim's death");
    assert_ne!(linked, 0);
    assert_ne!(linked, prior);
    // Remove the linked corpse: a scan-based finish can no longer find S_new and
    // would fall back to the prior corpse; the stored serial must survive.
    assert_eq!(
        f.session
            .cleanup_ragdolls(1, &mut f.world, &mut f.server, t),
        1
    );
    assert!(
        f.session
            .ragdoll_infos()
            .all(|(_, info)| info.serial != linked),
        "linked corpse must be gone before the Abandoned drain"
    );
    // Kill the attacker: already-DraggedDead takes no finish damage and keeps S_new.
    lethal_hit(&mut f, 1, 2, t);
    assert_eq!(f.session.role(1).unwrap().role, role::SPECTATOR);
    let _ = f.messages(t);
    let fates = drain_until_abandoned(&mut f, &mut t);
    assert!(
        fates.iter().any(|&(_, fate, serial)| {
            fate == sl_game::scp953::fate::ABANDONED && serial == linked
        }),
        "Abandoned must keep the serial linked at creation ({linked}), got {fates:?} (prior corpse serial {prior})"
    );
    assert!(
        fates.iter().all(|&(_, _, serial)| serial != prior),
        "no fate may carry the prior corpse serial {prior}, got {fates:?}"
    );
}

/// Exact RagdollId ownership in the pending normal-death path: the kill the
/// drain itself causes links one corpse, and both fates of this grapple must
/// carry that corpse's serial — DraggedDead first, then exactly one Abandoned
/// (the attacker death queues the grapple twice: death + role change).
#[test]
fn abandoned_carries_the_serial_from_its_own_death_event() {
    let Some(mut f) = require(fixture()) else {
        return;
    };
    let prior = seed_prior_corpse(&mut f);
    let victim_player_id = f.players.get(2).unwrap().player_id;
    let Some(mut t) = grapple_hexed_victim(&mut f, 3.0) else {
        return;
    };
    let _ = f.messages(t);
    // Third client joins during the live grapple. Only this recipient gets the
    // initial simulator snapshot; all three then get the ordered terminal events.
    f.server.on_connected(3, t);
    f.world.on_ready(&mut f.server, 3, t);
    f.players
        .on_add_player(&mut f.world, &mut f.server, 3, t)
        .unwrap()
        .unwrap();
    f.session.on_player_added(3);
    f.session
        .on_ready_client(3, &f.players, &mut f.world, &mut f.server, t);
    let id = message_id(
        "PlayerRoles.PlayableScps.Scp953.Scp953GrapplePhysicsSynchronizer+NewConnectionSpawnMessage",
    );
    f.server.flush(t);
    let snapshots: Vec<_> = f
        .messages(t)
        .into_iter()
        .filter_map(|(receiver, m)| {
            let (kind, bytes) = unpack(&m).unwrap();
            (kind == id).then(|| (receiver, bytes.to_vec()))
        })
        .collect();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].0, 3);
    let mut snapshot = NetworkReader::new(&snapshots[0].1);
    assert_eq!(snapshot.read_u16().unwrap(), 1);
    let late_sim = snapshot.read_u16().unwrap();
    assert_eq!(
        snapshot.read_u8().unwrap(),
        sl_game::scp953::fate::DRAGGED_ALIVE
    );
    assert_eq!(
        snapshot.read_u32().unwrap(),
        f.players.get(1).unwrap().net_id
    );
    assert_eq!(
        snapshot.read_u32().unwrap(),
        f.players.get(2).unwrap().net_id
    );
    assert_eq!(snapshot.remaining(), 0);
    lethal_hit(&mut f, 1, 2, t);
    assert_eq!(f.session.role(1).unwrap().role, role::SPECTATOR);
    let _ = f.messages(t);
    let fates = drain_until_abandoned(&mut f, &mut t);
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    let body = f
        .session
        .ragdoll_infos()
        .filter(|(_, info)| info.owner_player_id == victim_player_id)
        .max_by(|a, b| a.1.creation_time.total_cmp(&b.1.creation_time))
        .expect("corpse created by the finish damage")
        .1
        .serial;
    assert_ne!(body, 0);
    assert_ne!(body, prior);
    assert_eq!(
        fates,
        [
            (late_sim, sl_game::scp953::fate::DRAGGED_DEAD, body),
            (late_sim, sl_game::scp953::fate::ABANDONED, body),
        ],
        "one death event, one linked RagdollId, DraggedDead before Abandoned"
    );
}

/// Native 15.0's simulator is not owned by the attacker's connection once Abandoned.
/// This is a second, *later* Ready, not the existing observer-during-grapple case.
/// The measured native packet is a separate baseline; this test deliberately fails
/// first if the simulator disappears rather than assigning a fictitious root.
#[test]
fn abandoned_after_attacker_disconnect_new_ready_retains_the_terminal_simulator() {
    let mut f = fixture().expect("required extracted 15.0 server fixture");
    let mut t = grapple_hexed_victim(&mut f, 3.0).expect("actual gameplay capture required");
    let _ = f.messages(t);
    lethal_hit(&mut f, 1, 2, t);
    let transitions = drain_until_abandoned(&mut f, &mut t);
    let &(sim, _, corpse) = transitions
        .iter()
        .find(|(_, fate, _)| *fate == sl_game::scp953::fate::ABANDONED)
        .expect("actual Abandoned event");
    assert_ne!(corpse, 0, "victim must have created a real ragdoll");
    let departed = f.players.get(1).unwrap().net_id;
    f.session.on_disconnected(1, Some(departed));
    f.players.on_disconnected(&mut f.world, &mut f.server, 1, t);
    f.ready.retain(|(conn, _)| *conn != 1);
    assert!(f.players.get(1).is_none());
    f.step_frames(t, 90);
    t += 1.5;
    let _ = f.messages(t);
    let newcomer = 3;
    f.server.on_connected(newcomer, t);
    f.world.on_ready(&mut f.server, newcomer, t);
    f.players
        .on_add_player(&mut f.world, &mut f.server, newcomer, t)
        .unwrap()
        .unwrap();
    f.session.on_player_added(newcomer);
    f.session
        .on_ready_client(newcomer, &f.players, &mut f.world, &mut f.server, t);
    f.server.flush(t);
    let id = message_id(
        "PlayerRoles.PlayableScps.Scp953.Scp953GrapplePhysicsSynchronizer+NewConnectionSpawnMessage",
    );
    let snapshots: Vec<_> = f
        .messages(t)
        .into_iter()
        .filter_map(|(receiver, m)| {
            let (kind, body) = unpack(&m).unwrap();
            (kind == id).then(|| (receiver, body.to_owned()))
        })
        .collect();
    assert_eq!(
        snapshots.len(),
        1,
        "newcomer gets exactly one native collection, even after attacker disconnect"
    );
    let (to, bytes) = &snapshots[0];
    assert_eq!(*to, newcomer, "old observers should not get a duplicate");
    let mut r = NetworkReader::new(bytes);
    assert_eq!(
        r.read_u16().unwrap(),
        1,
        "the terminal simulator must outlive its owner"
    );
    assert_eq!(r.read_u16().unwrap(), sim);
    assert_eq!(r.read_u8().unwrap(), sl_game::scp953::fate::ABANDONED);
    assert_eq!(
        r.read_u16().unwrap(),
        sim,
        "newcomer stores sim serial; live fate stores corpse serial"
    );
    let pos = RelativePosition::read(&mut r).unwrap();
    assert_ne!(
        pos.waypoint, 0,
        "the controlled floor is near a real registered waypoint"
    );
    let _rot = sl_game::geometry::read_low_precision_quaternion(&mut r).unwrap();
    assert_eq!(r.remaining(), 0);
    let (root, rotation) = f
        .session
        .scp953_simulator_root(sim)
        .expect("live solver root");
    assert_eq!(pos, f.session.waypoints.relative(root));
    assert!(
        root[1].is_finite() && root[1] >= 0.,
        "root below floor {root:?}"
    );
    let world_rotation = f.session.waypoints.world_rotation(pos.waypoint, _rot);
    let dot: f32 = rotation
        .iter()
        .zip(world_rotation)
        .map(|(a, b)| a * b)
        .sum();
    assert!(
        dot.abs() > 0.999,
        "snapshot must carry full solver rotation"
    );
    f.session
        .on_ready_client(newcomer, &f.players, &mut f.world, &mut f.server, t);
    f.server.flush(t);
    assert!(
        !f.messages(t)
            .iter()
            .any(|(_, m)| unpack(m).is_ok_and(|(kind, _)| kind == id))
    );
}

/// A second Ready from the same Mirror hub is not PlayerAdded. A fresh hub reusing
/// its transport connection id *is* PlayerAdded and must receive its own baseline.
#[test]
fn active_ready_is_once_per_hub_but_reused_connection_gets_a_snapshot() {
    let mut f = fixture().expect("required extracted 15.0 server fixture");
    let t = grapple_hexed_victim(&mut f, 3.0).expect("actual gameplay capture");
    let _ = f.messages(t);
    let id = message_id(
        "PlayerRoles.PlayableScps.Scp953.Scp953GrapplePhysicsSynchronizer+NewConnectionSpawnMessage",
    );
    let ready = |f: &mut Fixture| {
        f.session
            .on_ready_client(3, &f.players, &mut f.world, &mut f.server, t);
        f.server.flush(t);
        f.messages(t)
            .into_iter()
            .filter_map(|(to, p)| {
                let (kind, body) = unpack(&p).ok()?;
                (kind == id).then(|| (to, body.to_owned()))
            })
            .collect::<Vec<_>>()
    };
    let connect = |f: &mut Fixture| {
        f.server.on_connected(3, t);
        f.world.on_ready(&mut f.server, 3, t);
        let hub = f
            .players
            .on_add_player(&mut f.world, &mut f.server, 3, t)
            .unwrap()
            .unwrap();
        f.session.on_player_added(3);
        hub.net_id
    };
    let first = connect(&mut f);
    let packets = ready(&mut f);
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].0, 3);
    let mut rd = NetworkReader::new(&packets[0].1);
    assert_eq!(rd.read_u16().unwrap(), 1);
    let sim = rd.read_u16().unwrap();
    assert_ne!(sim, 0);
    assert_eq!(rd.read_u8().unwrap(), sl_game::scp953::fate::DRAGGED_ALIVE);
    assert_eq!(rd.read_u32().unwrap(), f.players.get(1).unwrap().net_id);
    assert_eq!(rd.read_u32().unwrap(), f.players.get(2).unwrap().net_id);
    assert_eq!(rd.remaining(), 0);
    assert!(
        ready(&mut f).is_empty(),
        "repeated Ready is not PlayerAdded"
    );
    f.session.on_disconnected(3, Some(first));
    f.players.on_disconnected(&mut f.world, &mut f.server, 3, t);
    let next = connect(&mut f);
    assert_ne!(first, next);
    assert_eq!(
        ready(&mut f),
        packets,
        "connection id reuse is a different hub"
    );
}

/// Second-attacker variant of `grapple_hexed_victim` (connections 3 -> 4 at
/// x=10, physics floor already installed by the first grapple): funds essence,
/// reveals, fox-hunt hexes, charged pounce. Returns (landing time, sim serial
/// from the grapple's own SimulatorSpawnMessage).
fn grapple_hexed_victim_second(f: &mut Fixture, start: f64) -> (f64, u16) {
    let attacker4 = Attacker {
        net_id: f.players.get(4).unwrap().net_id,
        player_id: f.players.get(4).unwrap().player_id,
        nickname: "Victim".into(),
        role: role::CLASS_D,
        unit_name_id: 0,
    };
    let handler = DamageHandler::scp953(
        attacker4,
        1000.0,
        sl_game::damage::scp953_damage::SLASH,
        RelativePosition::NONE,
    );
    f.session.deal_damage(
        3,
        handler,
        Some(4),
        &f.players,
        &mut f.world,
        &mut f.server,
        start,
    );
    f.step_frames(start, 360);
    let cmd_at = start + 6.1;
    let mut payload = NetworkWriter::new();
    payload
        .write_i32(f.params.reveal_index as i32)
        .write_u8(sl_game::scp953::disguise_request::NORMAL);
    f.command(3, f.params.polymorphic, payload.as_bytes(), cmd_at);
    f.step_frames(cmd_at, 60);
    let mut t = cmd_at + 1.0;

    assert!(f.session.teleport(4, [10.0, 0.9, 2.0], &mut f.server, t));
    let y = sl_game::spawnpoints::base_role(&f.roles, i32::from(role::SCP_953))
        .unwrap()
        .movement
        .as_ref()
        .unwrap()
        .height
        * 0.5;
    assert!(f.session.teleport(3, [10.0, y, 0.0], &mut f.server, t));
    t += 0.1;
    f.update(t);
    f.command(3, f.params.fox_hunt, &[], t);
    f.step_frames(t, 90);
    t += 1.5;
    assert!(
        f.session
            .effect_intensity_for_test(4, "CustomPlayerEffects.Hexed")
            > 0,
        "fox hunt must hex the victim in range"
    );
    f.command(3, f.params.fox_hunt, &[], t);
    f.step_frames(t, 45);
    t += 0.75;
    let mut hold = NetworkWriter::new();
    hold.write_bool(true).write_bool(false);
    f.command(3, f.params.pounce, hold.as_bytes(), t);
    f.step_frames(t, 110);
    t += 110.0 / 60.0;
    let mut req = NetworkWriter::new();
    req.write_bool(true).write_bool(true);
    f.command(3, f.params.pounce, req.as_bytes(), t);
    let spawn_id = message_id(
        "PlayerRoles.PlayableScps.Scp953.Scp953GrapplePhysicsSynchronizer+SimulatorSpawnMessage",
    );
    let mut grappled = false;
    let mut sim = 0u16;
    for _ in 0..90 {
        t += 1.0 / 60.0;
        let cur = f.session.role(3).unwrap().position;
        let next = [cur[0], cur[1], cur[2] + 0.25];
        let mut packet = NetworkWriter::new();
        SyncData {
            movement_state: 1,
            position: Some(f.session.waypoints.relative(next)),
            rotation: None,
            custom: false,
        }
        .write(&mut packet);
        assert!(f.session.on_fpc_from_client(3, packet.as_bytes()));
        f.update(t);
        for (_, m) in f.messages(t) {
            let (kind, body) = unpack(&m).unwrap();
            if kind == spawn_id {
                let mut r = NetworkReader::new(body);
                let _attacker = r.read_u32().unwrap();
                let _victim = r.read_u32().unwrap();
                sim = r.read_u16().unwrap();
            }
        }
        if f.session
            .effect_intensity_for_test(4, "CustomPlayerEffects.Grappled")
            > 0
        {
            grappled = true;
            break;
        }
    }
    assert!(grappled, "second pounce must grapple the hexed victim");
    assert_ne!(sim, 0, "SimulatorSpawnMessage must carry the sim serial");
    (t, sim)
}

/// Without a rig the missing terminal record must never suppress active delivery.
#[test]
fn ready_after_an_abandoned_terminal_still_snapshots_the_active_grapple() {
    mixed_grapples(false);
}

#[test]
fn ready_with_physics_includes_active_and_abandoned_once() {
    mixed_grapples(true);
}

fn mixed_grapples(with_rig: bool) {
    let mut f =
        fixture_inner(true, true, with_rig).expect("required extracted 15.0 server fixture");
    if with_rig {
        // Force different simulator and corpse serials before this grapple.
        seed_prior_corpse(&mut f);
    }
    let mut t = grapple_hexed_victim(&mut f, 3.0).expect("actual gameplay capture");
    let _ = f.messages(t);
    lethal_hit(&mut f, 1, 2, t);
    let fates = drain_until_abandoned(&mut f, &mut t);
    let terminal_sim = fates[0].0;
    assert!(
        fates
            .iter()
            .any(|&(_, fate, _)| fate == sl_game::scp953::fate::ABANDONED),
        "first grapple must reach Abandoned: {fates:?}"
    );
    if with_rig {
        let corpse = fates
            .iter()
            .find(|(_, fate, _)| *fate == sl_game::scp953::fate::ABANDONED)
            .unwrap()
            .2;
        assert_ne!(corpse, 0);
        assert_ne!(
            terminal_sim, corpse,
            "fixture must distinguish the two serials"
        );
    }
    let departed = f.players.get(1).unwrap().net_id;
    f.session.on_disconnected(1, Some(departed));
    f.players.on_disconnected(&mut f.world, &mut f.server, 1, t);
    f.ready.retain(|(conn, _)| *conn != 1);
    assert!(f.players.get(1).is_none());

    for conn in [3, 4] {
        f.server.on_connected(conn, t);
        f.players
            .on_add_player(&mut f.world, &mut f.server, conn, t)
            .unwrap()
            .unwrap();
        f.session.on_player_added(conn);
    }
    f.session.set_role(
        3,
        role::SCP_953,
        &f.players,
        &mut f.world,
        &mut f.server,
        t,
        &mut f.rng,
    );
    f.session.set_role(
        4,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        t,
        &mut f.rng,
    );
    let (t, active_sim) = grapple_hexed_victim_second(&mut f, t + 1.0);
    assert_ne!(active_sim, terminal_sim);
    let _ = f.messages(t);

    f.server.on_connected(5, t);
    f.world.on_ready(&mut f.server, 5, t);
    f.players
        .on_add_player(&mut f.world, &mut f.server, 5, t)
        .unwrap()
        .unwrap();
    f.session.on_player_added(5);
    let id = message_id(
        "PlayerRoles.PlayableScps.Scp953.Scp953GrapplePhysicsSynchronizer+NewConnectionSpawnMessage",
    );
    let ready = |f: &mut Fixture| {
        f.session
            .on_ready_client(5, &f.players, &mut f.world, &mut f.server, t);
        f.server.flush(t);
        f.messages(t)
            .into_iter()
            .filter_map(|(to, p)| {
                let (kind, body) = unpack(&p).ok()?;
                (kind == id).then(|| (to, body.to_owned()))
            })
            .collect::<Vec<_>>()
    };
    let packets = ready(&mut f);
    assert_eq!(
        packets.len(),
        1,
        "new Ready gets exactly one collection (the active grapple)"
    );
    assert_eq!(packets[0].0, 5);
    let mut rd = NetworkReader::new(&packets[0].1);
    assert_eq!(rd.read_u16().unwrap(), if with_rig { 2 } else { 1 });
    assert_eq!(rd.read_u16().unwrap(), active_sim);
    assert_eq!(rd.read_u8().unwrap(), sl_game::scp953::fate::DRAGGED_ALIVE);
    assert_eq!(rd.read_u32().unwrap(), f.players.get(3).unwrap().net_id);
    assert_eq!(rd.read_u32().unwrap(), f.players.get(4).unwrap().net_id);
    if with_rig {
        assert_eq!(rd.read_u16().unwrap(), terminal_sim);
        assert_eq!(rd.read_u8().unwrap(), sl_game::scp953::fate::ABANDONED);
        assert_eq!(rd.read_u16().unwrap(), terminal_sim);
        let pos = RelativePosition::read(&mut rd).unwrap();
        assert_ne!(pos.waypoint, 0);
        sl_game::geometry::read_low_precision_quaternion(&mut rd).unwrap();
    }
    assert_eq!(rd.remaining(), 0);
    assert!(
        ready(&mut f).is_empty(),
        "repeated Ready is not PlayerAdded"
    );
}
