//! SCP-3114 against a Class-D: the role spawns with its stats and the two starting ragdolls,
//! the disguise is stolen from a ragdoll and synced to everyone (including late joiners),
//! the slap and strangle deal their damage, the bones conversion marks the ragdoll used,
//! and reveal / role change / death clean up. Needs the extracted data (skipped otherwise).

mod fixture_guard;

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch, unpack};
use sl_game::damage::Ragdolls;
use sl_game::fpc::{SyncData, write_player_id};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::scp939::Scp939Params;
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
    scp939_footsteps: Option<(Scp939Params, u8)>,
    ready: Vec<(ConnectionId, String)>,
}

fn fixture() -> Option<Fixture> {
    fixture_with_map(false)
}

fn fixture_with_map(collisions: bool) -> Option<Fixture> {
    let root = std::env::var_os("SLRUSTED_TEST_DATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data"));
    fixture_at_with_map(&root, collisions)
}

fn fixture_at(root: &Path) -> Option<Fixture> {
    fixture_at_with_map(root, false)
}

fn fixture_at_with_map(root: &Path, collisions: bool) -> Option<Fixture> {
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/mapgen.json"),
        root.join("world/roles.json"),
        root.join("world/items.json"),
    ];
    if let Some(path) = paths.iter().find(|p| !p.exists()) {
        fixture_guard::missing(path.display());
        return None;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
        .unwrap()
        .generate(12345);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[3]).unwrap()).unwrap();
    let Some(params) = Scp3114Params::from_roles(&roles) else {
        fixture_guard::missing(format_args!(
            "SCP-3114 role parameters in {}",
            paths[3].display()
        ));
        return None;
    };
    let scp939_footsteps = Scp939Params::from_roles(&roles).zip(
        roles
            .iter()
            .find(|r| r.role == i32::from(role::SCP_939))
            .and_then(|r| {
                r.subroutines
                    .iter()
                    .position(|s| s.script.ends_with(".FootstepRippleTrigger"))
            })
            .and_then(|index| u8::try_from(index + 1).ok()),
    );
    let map_physics = if collisions {
        let colliders_path = root.join("world/colliders.json");
        if !colliders_path.exists() {
            fixture_guard::missing(colliders_path.display());
            return None;
        }
        let (objects, _) = sl_game::map::map_objects(&facility, &templates);
        let owners = objects
            .iter()
            .enumerate()
            .map(|(i, o)| ((o.instance, o.path.clone()), 100 + i as u32))
            .collect();
        let (physics, _) = sl_game::collision::build_collisions(
            &sl_physics::data::ColliderFile::load(&colliders_path).unwrap(),
            &facility,
            &owners,
            Default::default(),
        )
        .unwrap();
        let waypoints = Waypoints::from_net_ids(
            objects
                .iter()
                .enumerate()
                .map(|(i, o)| (100 + i as u32, o.world_position))
                .collect(),
        );
        Some((physics, waypoints))
    } else {
        None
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
    session.set_scp3114(params.clone());
    if let Some((physics, waypoints)) = map_physics {
        session.waypoints = waypoints;
        session.set_physics(physics, &world);
    }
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
        scp939_footsteps,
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

fn fresh_skeleton_keeps_a_single_grounded_spawn_stream(previous_role: i8) {
    use sl_game::fpc::{FPC_POSITION, read_player_id};
    use sl_game::motor::state::WALKING;
    use sl_game::roles::ROLE_SYNC_INFO;

    let Some(mut f) = fixture_with_map(true) else {
        return;
    };
    f.world.on_ready(&mut f.server, 1, 0.1);
    f.world.on_ready(&mut f.server, 2, 0.1);
    let mut rng = rand::thread_rng();
    for (conn, role) in [(1, previous_role), (2, role::CLASS_D)] {
        f.session.set_role(
            conn,
            role,
            &f.players,
            &mut f.world,
            &mut f.server,
            0.2,
            &mut rng,
        );
    }
    f.tick(0.3);
    if previous_role == role::CLASS_D {
        let old_position = f.session.role(1).unwrap().position;
        let mut input = NetworkWriter::new();
        SyncData {
            movement_state: WALKING,
            position: Some(f.session.waypoints_relative(old_position)),
            rotation: None,
            custom: false,
        }
        .write(&mut input);
        assert!(f.session.on_fpc_from_client(1, input.as_bytes()));
        f.tick(0.4);
    }
    f.session.set_role(
        1,
        role::SCP_3114,
        &f.players,
        &mut f.world,
        &mut f.server,
        0.5,
        &mut rng,
    );
    // The other player is told of the skeleton only from nearby.
    let mut near = f.session.role(1).unwrap().position;
    near[0] += 2.0;
    assert!(f.session.teleport(2, near, &mut f.server, 0.5));
    let hub = f.players.get(1).unwrap();
    let (net_id, player_id) = (hub.net_id, hub.player_id);
    let is_role_sync = |id, body: &[u8]| {
        if id != message_id(ROLE_SYNC_INFO) {
            return false;
        }
        let mut reader = NetworkReader::new(body);
        reader.read_u32().unwrap() == net_id
    };
    let spawn_packets = received(&mut f.server, 0.5);
    for recipient in [1, 2] {
        let roles: Vec<_> = spawn_packets
            .iter()
            .filter_map(|(conn, packet)| {
                let (id, body) = unpack(packet).unwrap();
                (*conn == recipient && is_role_sync(id, body)).then(|| body[4] as i8)
            })
            .collect();
        assert_eq!(roles, [role::SCP_3114], "spawn role for {recipient}");
        assert!(subroutines(&spawn_packets, recipient, f.params.disguise).is_empty());
    }

    let mut destination = f.session.role(1).unwrap().position;
    let initial_z = destination[2];
    let correction =
        message_id("PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage");
    for frame in 1..=32 {
        // Let the new motor run before any input from its new client-side role arrives.
        if frame > 2 {
            destination[2] -= 0.075;
            let mut input = NetworkWriter::new();
            SyncData {
                movement_state: WALKING,
                position: Some(f.session.waypoints_relative(destination)),
                rotation: None,
                custom: false,
            }
            .write(&mut input);
            assert!(f.session.on_fpc_from_client(1, input.as_bytes()));
        }
        let packets = f.tick(0.5 + f64::from(frame) * 0.06);
        let mut entries = Vec::new();
        for (conn, packet) in &packets {
            let (id, body) = unpack(packet).unwrap();
            assert!(!is_role_sync(id, body), "repeated skeleton model init");
            if *conn == 1 {
                assert_ne!(
                    id, correction,
                    "unexpected owner correction at frame {frame}"
                );
            }
            if id == message_id(FPC_POSITION) {
                let mut reader = NetworkReader::new(body);
                for _ in 0..reader.read_u16().unwrap() {
                    let source = read_player_id(&mut reader).unwrap();
                    let data = SyncData::read(&mut reader).unwrap();
                    if source == player_id {
                        assert_eq!(*conn, 2, "owner received its own movement");
                        entries.push(data);
                    }
                }
            }
        }
        assert_eq!(entries.len(), 1, "frame {frame}");
        assert!(entries[0].custom, "false airborne state at frame {frame}");
        assert_eq!(entries[0].movement_state, WALKING, "frame {frame}");
        for recipient in [1, 2] {
            assert!(subroutines(&packets, recipient, f.params.disguise).is_empty());
            assert!(subroutines(&packets, recipient, f.params.identity).is_empty());
        }
    }
    assert!(f.session.role(1).unwrap().position[2] < initial_z - 1.0);
    assert!(!f.session.scp3114_disguised(1));
}

#[test]
fn fresh_skeleton_from_spectator_starts_once_and_stays_grounded() {
    fresh_skeleton_keeps_a_single_grounded_spawn_stream(role::SPECTATOR);
}

#[test]
fn fresh_skeleton_from_human_starts_once_and_stays_grounded() {
    fresh_skeleton_keeps_a_single_grounded_spawn_stream(role::CLASS_D);
}

#[test]
fn skeleton_and_chaos_disguise_keep_one_movement_stream() {
    use sl_game::fpc::{FPC_POSITION, read_player_id};
    use sl_game::motor::state::{SNEAKING, SPRINTING, WALKING};
    use sl_game::roles::{ROLE_SYNC_INFO, ROLE_SYNC_INFO_PACK};
    use sl_physics::math::Affine;
    use sl_physics::{Layers, PhysicsWorld, Shape};

    let Some(mut f) = fixture() else { return };
    let (scp939, ripple_index) = f.scp939_footsteps.take().expect("PB2 footstep ripple");
    f.world.on_ready(&mut f.server, 1, 0.1);
    f.world.on_ready(&mut f.server, 2, 0.1);
    f.spawn_roles(0.5);
    f.server.on_connected(3, 0.5);
    f.players
        .on_add_player(&mut f.world, &mut f.server, 3, 0.5)
        .unwrap()
        .unwrap();
    f.session.on_player_added(3);
    f.world.on_ready(&mut f.server, 3, 0.5);
    f.ready.push((3, "ID_Offline_3".into()));
    f.session.set_scp939(scp939);
    f.tick(0.5);
    f.session.set_role(
        3,
        role::SCP_939,
        &f.players,
        &mut f.world,
        &mut f.server,
        0.5,
        &mut rand::thread_rng(),
    );
    f.session.set_physics(
        PhysicsWorld::new(
            Layers {
                names: vec!["Player".into()],
                collision_matrix: vec![1],
            },
            vec![],
            [0.0, 12.0, 24.0]
                .into_iter()
                .map(|z| {
                    (
                        Shape::Box,
                        Affine::from_pose([0.0, -0.5, z], [0.0, 0.0, 0.0, 1.0])
                            .then(&Affine::scaling([12.0, 1.0, 12.0])),
                        0,
                        false,
                        0,
                        0,
                    )
                })
                .collect(),
        ),
        &f.world,
    );
    assert!(f.session.teleport(1, [0.0, 1.0, 0.0], &mut f.server, 0.6));
    assert!(f.session.teleport(2, [-2.0, 1.0, 0.0], &mut f.server, 0.6));
    assert!(f.session.teleport(3, [2.0, 1.0, 0.0], &mut f.server, 0.6));
    let mut now = 0.6;
    for _ in 0..50 {
        now += 0.05;
        f.tick(now);
    }

    let player_id = f.players.get(1).unwrap().player_id;
    let footstep_ripple = |packet: &[u8]| {
        let (id, body) = unpack(packet).unwrap();
        if id != message_id(SUBROUTINE_MESSAGE) {
            return None;
        }
        let msg = SubroutineMessage::read(&mut NetworkReader::new(body)).unwrap();
        (msg.role == role::SCP_939 && msg.index == ripple_index)
            .then(|| read_player_id(&mut NetworkReader::new(&msg.payload)).unwrap())
    };
    // The client plays audio when handling this RPC. A nearby human exercises that route.
    assert_eq!(f.session.role(3).unwrap().role, role::SCP_939);
    assert_eq!(f.session.role(2).unwrap().role, role::CLASS_D);
    for (conn, x) in [(2, -2.0), (3, 2.0)] {
        let p = f.session.role(conn).unwrap().position;
        assert!((p[0] - x).abs() < 0.1 && p[1].abs() < 2.0, "{conn}: {p:?}");
    }
    f.session
        .on_player_footstep_sound(2, 16.0, &f.players, &mut f.server, now);
    f.server.flush(now);
    let human_id = f.players.get(2).unwrap().player_id;
    let ripples: Vec<_> = received(&mut f.server, now)
        .iter()
        .filter_map(|(recipient, packet)| {
            footstep_ripple(packet).map(|source| (*recipient, source))
        })
        .collect();
    assert_eq!(ripples, [(3, human_id)]);

    let check_movement = |f: &mut Fixture, form, now: &mut f64, walk_speed, sprint_speed| {
        // Even in a human disguise, SCP-3114 is an ally of SCP-939.
        f.session
            .on_player_footstep_sound(1, 16.0, &f.players, &mut f.server, *now);
        f.server.flush(*now);
        assert!(
            received(&mut f.server, *now)
                .iter()
                .all(|(_, packet)| footstep_ripple(packet).is_none()),
            "{form}: SCP-3114 was treated as a hostile footstep source"
        );
        // Check the replicated effect slots used by AnimatedCharacterModel.ProcessEffects.
        let factory = &f.players.factory;
        let component = factory.component_index("PlayerEffectsController").unwrap();
        let hub = f.players.get(1).unwrap();
        let sync = &f.world.get(hub.net_id).unwrap().components[usize::from(component)]
            .state()
            .lists[0];
        for script in [
            "CustomPlayerEffects.PocketCorroding",
            "CustomPlayerEffects.SilentWalk",
            "CustomPlayerEffects.Sinkhole",
            "CustomPlayerEffects.Stained",
        ] {
            let index = factory.effect_index(script).unwrap();
            assert_eq!(sync.items()[index], [0], "{form}: {script}");
        }
        for script in [
            "CustomPlayerEffects.Metal",
            "InventorySystem.Items.MarshmallowMan.MarshmallowEffect",
        ] {
            assert_eq!(factory.effect_index(script), None, "{form}: {script}");
        }
        let correction =
            message_id("PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage");
        let frame_times = [0.055, 0.060, 0.095];
        let mut frame_index = 0;
        let mut send_frame = |f: &mut Fixture, state, target: Option<[f32; 3]>, jump| {
            let frame_time = frame_times[frame_index % frame_times.len()];
            frame_index += 1;
            *now += frame_time;
            let mut writer = NetworkWriter::new();
            SyncData {
                movement_state: state,
                position: target.map(|p| f.session.waypoints_relative(p)),
                rotation: None,
                custom: jump,
            }
            .write(&mut writer);
            assert!(f.session.on_fpc_from_client(1, writer.as_bytes()));

            let packets = f.tick(*now);
            let mut entries = Vec::new();
            for (recipient, packet) in &packets {
                assert_ne!(
                    footstep_ripple(packet),
                    Some(player_id),
                    "{form}: second audio via SCP-939"
                );
                let (id, body) = unpack(packet).unwrap();
                if *recipient == 1 {
                    assert_ne!(id, correction, "{form}: unexpected owner correction");
                }
                assert_ne!(
                    id,
                    message_id(ROLE_SYNC_INFO),
                    "{form}: repeated role update"
                );
                assert_ne!(
                    id,
                    message_id(ROLE_SYNC_INFO_PACK),
                    "{form}: repeated role pack"
                );
                if id != message_id(FPC_POSITION) {
                    continue;
                }
                let mut reader = NetworkReader::new(body);
                for _ in 0..reader.read_u16().unwrap() {
                    let source = read_player_id(&mut reader).unwrap();
                    let data = SyncData::read(&mut reader).unwrap();
                    if source == player_id {
                        assert_ne!(*recipient, 1, "{form}: owner received its own movement");
                        entries.push((*recipient, data));
                    }
                }
            }
            entries.sort_unstable_by_key(|(recipient, _)| *recipient);
            assert_eq!(entries.len(), 2, "{form}: movement entry count");
            assert_eq!(entries[0].0, 2);
            assert_eq!(entries[1].0, 3);
            assert_eq!(entries[0].1.custom, entries[1].1.custom);
            assert_eq!(entries[0].1.movement_state, entries[1].1.movement_state);
            for recipient in [1, 2] {
                assert!(
                    subroutines(&packets, recipient, f.params.identity).is_empty(),
                    "{form}: movement sent a new disguise identity to {recipient}"
                );
            }
            entries[0].1
        };
        for (state, speed) in [
            (SNEAKING, 1.6),
            (WALKING, walk_speed),
            (SPRINTING, sprint_speed),
        ] {
            let initial = f.session.role(1).unwrap().position;
            let mut target = initial;
            for step in 1..=16 {
                target[2] += speed * 0.055;
                let entry = send_frame(f, state, Some(target), false);
                assert!(
                    entry.custom,
                    "{form}: false airborne state during {state} at step {step}"
                );
                assert_eq!(
                    entry.movement_state, state,
                    "{form}: movement state at step {step}"
                );
            }
            assert!(
                f.session.role(1).unwrap().position[2] > initial[2] + 1.0,
                "{form}"
            );
        }
        let idle = f.session.role(1).unwrap().position;
        for _ in 0..8 {
            let entry = send_frame(f, WALKING, Some(idle), false);
            assert!(entry.custom, "{form}: false airborne state while standing");
        }
        let mut was_grounded = send_frame(f, WALKING, Some(idle), true).custom;
        assert!(!was_grounded, "{form}: a real jump must leave ground");
        let mut landings = 0;
        for _ in 0..16 {
            let grounded = send_frame(f, WALKING, None, false).custom;
            landings += usize::from(!was_grounded && grounded);
            was_grounded = grounded;
        }
        assert!(was_grounded, "{form}: did not return to ground");
        assert_eq!(landings, 1, "{form}: real jump triggered multiple landings");
    };
    check_movement(&mut f, "skeleton", &mut now, 4.6, 5.8);

    f.session.set_role(
        2,
        role::CHAOS_MARAUDER,
        &f.players,
        &mut f.world,
        &mut f.server,
        now,
        &mut rand::thread_rng(),
    );
    let mut beside = f.session.role(1).unwrap().position;
    beside[2] += 0.5;
    assert!(f.session.teleport(2, beside, &mut f.server, now));
    let kill = sl_game::damage::DamageHandler::universal(
        sl_game::damage::KILL,
        sl_game::damage::translation::UNKNOWN,
    );
    assert!(
        f.session
            .kill(2, &kill, &f.players, &mut f.world, &mut f.server, now)
    );
    let corpse = f
        .session
        .ragdoll_infos()
        .find(|(_, info)| info.role == role::CHAOS_MARAUDER)
        .map(|(id, _)| id)
        .unwrap();
    let mut target = NetworkWriter::new();
    target.write_u32(corpse).write_u8(0);
    now += 0.05;
    f.send(1, f.params.disguise, target.into_bytes(), now);
    for _ in 0..110 {
        now += 0.05;
        f.tick(now);
    }
    assert_eq!(f.session.scp3114_stolen_role(1), Some(role::CHAOS_MARAUDER));
    f.session.set_role(
        2,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        now,
        &mut rand::thread_rng(),
    );
    // It spawns somewhere at random, perhaps too far away to be told of the skeleton.
    assert!(f.session.teleport(2, [-2.0, 1.0, 0.0], &mut f.server, now));
    assert!(f.session.teleport(1, [0.0, 1.0, 0.0], &mut f.server, now));
    for _ in 0..40 {
        now += 0.06;
        f.tick(now);
    }
    check_movement(&mut f, "Chaos Marauder", &mut now, 3.9, 5.4);

    f.send(1, f.params.reveal, Vec::new(), now);
    assert!(!f.session.scp3114_disguised(1));
    assert!(f.session.teleport(1, [0.0, 1.0, 0.0], &mut f.server, now));
    for _ in 0..40 {
        now += 0.06;
        f.tick(now);
    }
    check_movement(&mut f, "revealed skeleton", &mut now, 4.6, 5.8);
}

#[test]
fn cancelling_disguise_blocks_another_skin_until_the_cooldown_expires() {
    let Some(mut f) = fixture() else { return };
    f.spawn_roles(0.5);
    let corpse = |f: &Fixture, skin_role| {
        f.session
            .ragdoll_infos()
            .find(|(_, info)| info.role == skin_role)
            .map(|(id, info)| (id, info.position))
            .unwrap()
    };
    let (first, first_position) = corpse(&f, role::CLASS_D);
    let (second, second_position) = corpse(&f, role::SCIENTIST);
    let request = |corpse| {
        let mut writer = NetworkWriter::new();
        writer.write_u32(corpse).write_u8(0);
        writer.into_bytes()
    };
    let disguise = f.params.disguise;
    assert!(f.session.teleport(1, first_position, &mut f.server, 2.6));
    f.send(1, disguise, request(first), 2.7);
    let start = received(&mut f.server, 2.7);
    assert_eq!(subroutines(&start, 1, disguise).len(), 1);
    assert_eq!(subroutines(&start, 2, disguise).len(), 1);

    f.send(1, disguise, 0_u32.to_le_bytes().to_vec(), 3.2);
    let stop = received(&mut f.server, 3.2);
    assert!(f.session.teleport(1, second_position, &mut f.server, 3.25));
    f.send(1, disguise, request(second), 3.3);
    let early = received(&mut f.server, 3.3);
    for recipient in [1, 2] {
        assert!(
            subroutines(&early, recipient, disguise).is_empty(),
            "a second human model would start before the cancelled model has faded"
        );
        let rpc = subroutines(&stop, recipient, disguise);
        let [payload] = rpc.as_slice() else {
            panic!("expected exactly one cancel confirmation for {recipient}");
        };
        let mut reader = NetworkReader::new(payload);
        assert_eq!(reader.read_u32().unwrap(), first);
        assert_eq!(reader.read_u8().unwrap(), 0);
        assert_eq!(reader.read_f64().unwrap(), 0.0);
        assert_eq!(reader.read_u8().unwrap(), 0);
        assert_eq!(reader.read_f64().unwrap(), 8.2);
        assert_eq!(reader.read_f64().unwrap(), 3.2);
        assert_eq!(reader.remaining(), 0);
    }

    f.send(1, disguise, request(second), 8.3);
    let retry = received(&mut f.server, 8.3);
    for recipient in [1, 2] {
        let rpc = subroutines(&retry, recipient, disguise);
        let [payload] = rpc.as_slice() else {
            panic!("expected the new disguise confirmation for {recipient}");
        };
        let mut reader = NetworkReader::new(payload);
        assert_eq!(reader.read_u32().unwrap(), second);
        assert_eq!(reader.read_u8().unwrap(), 0);
        assert_eq!(reader.read_f64().unwrap(), 13.3);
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
fn corpse_indicators_add_after_delay_resync_to_spectator_and_remove_on_disguise() {
    let Some(mut f) = fixture() else { return };
    let (index, delay) = f.params.indicators.expect("PB2 indicator prefab");
    f.world.on_ready(&mut f.server, 1, 0.1);
    f.world.on_ready(&mut f.server, 2, 0.1);
    f.spawn_roles(0.5);
    let (corpse, info) = f
        .session
        .ragdoll_infos()
        .min_by_key(|(id, _)| *id)
        .map(|(id, info)| (id, info.clone()))
        .unwrap();
    assert!(subroutines(&f.tick(0.5 + f64::from(delay) / 2.0), 1, index).is_empty());
    let first = f.tick(0.5 + f64::from(delay) + 0.02);
    let mut add = NetworkWriter::new();
    add.write_u8(1).write_u32(corpse);
    assert_eq!(subroutines(&first, 1, index), [add.into_bytes()]);
    assert!(
        subroutines(&first, 2, index).is_empty(),
        "ordinary players do not see corpse icons"
    );

    f.session.set_role(
        2,
        role::SPECTATOR,
        &f.players,
        &mut f.world,
        &mut f.server,
        0.75,
        &mut rand::thread_rng(),
    );
    let snapshot = f.tick(0.8);
    let mut full = NetworkWriter::new();
    full.write_u8(0).write_u32(corpse);
    assert_eq!(
        subroutines(&snapshot, 2, index).first(),
        Some(&full.into_bytes())
    );

    assert!(f.session.teleport(1, info.position, &mut f.server, 2.6));
    f.tick(2.6);
    let mut target = NetworkWriter::new();
    target.write_u32(corpse).write_u8(0);
    f.send(1, f.params.disguise, target.into_bytes(), 2.7);
    let messages = f.tick(7.8);
    assert!(f.session.scp3114_disguised(1));
    let mut remove = NetworkWriter::new();
    remove.write_u8(2).write_u32(corpse);
    let remove = remove.into_bytes();
    for conn in [1, 2] {
        assert_eq!(subroutines(&messages, conn, index), [remove.clone()]);
    }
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
        let conversion = subroutines(&messages, conn, f.params.ragdoll_converter);
        let mut expected = NetworkWriter::new();
        expected.write_u32(ragdoll_id).write_u8(0);
        assert_eq!(
            conversion,
            vec![expected.into_bytes()],
            "bone conversion to {conn}"
        );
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
    f.world.on_ready(&mut f.server, 3, 8.0);
    f.players
        .on_add_player(&mut f.world, &mut f.server, 3, 8.0)
        .unwrap()
        .unwrap();
    f.session.on_player_added(3);
    f.session.set_nickname(3, "Late".into());
    f.ready.push((3, "ID_Offline_3".to_owned()));
    f.session
        .on_ready_client(3, &f.players, &mut f.world, &mut f.server, 8.0);
    assert!(subroutines(&received(&mut f.server, 8.0), 3, f.params.identity).is_empty());
    let messages = f.tick(8.05);
    let role_pack = messages
        .iter()
        .position(|(conn, packet)| {
            *conn == 3
                && unpack(packet)
                    .is_ok_and(|(id, _)| id == message_id(sl_game::roles::ROLE_SYNC_INFO_PACK))
        })
        .unwrap();
    assert!(subroutines(&messages[..role_pack], 3, f.params.identity).is_empty());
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
fn slap_damages_and_only_kills_reward_hume_shield() {
    let Some(mut f) = fixture() else { return };
    f.spawn_roles(0.5);
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.tick(0.6);
    // Create more than 175 points of shield headroom by ordinary server damage.
    // No motor/regen tick is advanced between the subsequent attacks.
    let full_shield = f.session.health(1).unwrap().hume_shield;
    f.session.deal_damage(
        1,
        sl_game::damage::DamageHandler::universal(200.0, sl_game::damage::translation::UNKNOWN),
        None,
        &f.players,
        &mut f.world,
        &mut f.server,
        2.6,
    );
    let shield_before = f.session.health(1).unwrap().hume_shield;
    assert!(full_shield - shield_before >= 175.0, "test requires shield headroom");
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
    let payload = payload.into_bytes();
    f.send(1, f.params.slap, payload.clone(), 2.7);
    let after = f.session.health(2).unwrap().health;
    assert!((before - after - 20.0).abs() < 0.5, "{before} -> {after}");
    assert_eq!(
        f.session.health(1).unwrap().hume_shield,
        shield_before,
        "an ordinary slap hit does not reward shield"
    );
    let messages = received(&mut f.server, 2.7);
    let rpcs = subroutines(&messages, 2, f.params.slap);
    assert!(!rpcs.is_empty());
    assert_eq!(rpcs.last().unwrap()[0] & 6, 2, "AttackedPlayer only");

    // A fatal slap grants exactly 175 shield, with ample headroom below the cap.
    assert!(f.session.set_health(2, 10.0, &f.players, &mut f.server, 3.3));
    f.send(1, f.params.slap, payload, 3.4);
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    assert_eq!(
        f.session.health(1).unwrap().hume_shield,
        shield_before + 175.0
    );
    let messages = received(&mut f.server, 3.4);
    let rpcs = subroutines(&messages, 2, f.params.slap);
    assert!(!rpcs.is_empty());
    assert_eq!(rpcs.last().unwrap()[0] & 6, 6, "KilledPlayer");
}

#[test]
fn strangle_holds_drains_and_interrupts() {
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
    f.tick(7.8);
    assert!(f.session.scp3114_disguised(1));
    f.send(1, f.params.reveal, Vec::new(), 8.0);
    f.tick(8.1);
    assert!(!f.session.scp3114_disguised(1));
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.tick(8.6);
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
    let request = payload.into_bytes();
    f.send(1, f.params.strangle_index, request.clone(), 10.7);
    let messages = received(&mut f.server, 10.7);
    // TargetResync RPC with the hold.
    let rpcs = subroutines(&messages, 2, f.params.strangle_index);
    assert!(!rpcs.is_empty());
    let mut r = NetworkReader::new(&rpcs[0]);
    assert_eq!(r.read_u8().unwrap(), 0, "TargetResync");
    // The victim's health drains over the next frames.
    assert!(f.session.effect_intensity(2, "Strangled") > 0);
    let before = f.session.health(2).unwrap().health;
    f.tick(11.2);
    f.tick(11.7);
    let after = f.session.health(2).unwrap().health;
    assert!(after < before, "{before} -> {after}");
    // Release: an empty command ends the hold with AttackCancelled.
    f.send(1, f.params.strangle_index, Vec::new(), 11.8);
    let messages = received(&mut f.server, 11.8);
    let rpcs = subroutines(&messages, 2, f.params.strangle_index);
    let mut r = NetworkReader::new(rpcs.last().unwrap());
    assert_eq!(r.read_u8().unwrap(), 3, "AttackCancelled");
    // The victim's health stops draining.
    assert_eq!(f.session.effect_intensity(2, "Strangled"), 0);
    let held = f.session.health(2).unwrap().health;
    f.tick(12.3);
    let later = f.session.health(2).unwrap().health;
    assert!((held - later).abs() < 0.01, "{held} -> {later}");
    f.tick(21.0);
    f.send(1, f.params.strangle_index, request, 21.1);
    let expired = received(&mut f.server, 21.1);
    assert!(
        subroutines(&expired, 2, f.params.strangle_index)
            .iter()
            .all(|msg| msg.first() != Some(&0))
    );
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
    // A voluntary drop must work before the automatic cleanup on reveal.
    let dropped = f
        .session
        .inventories_mut()
        .unwrap()
        .give(
            1,
            sl_game::inventory::item::MEDKIT,
            1,
            &f.players,
            &mut f.world,
            &mut f.server,
            7.81,
        )
        .unwrap();
    let mut drop = NetworkWriter::new();
    drop.write_u16(dropped).write_bool(false);
    assert!(f.session.on_drop(
        1,
        drop.as_bytes(),
        &f.players,
        &mut f.world,
        &mut f.server,
        7.85
    ));
    assert!(f.session.inventories().unwrap().items(1).is_empty());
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

#[test]
#[ignore = "requires the exact PB1 gameplay fixture"]
fn pb1_scp1509_flesh_feedback_respects_the_stolen_role() {
    use sl_game::damage::HITMARKER;
    use sl_game::firearms::{AUTOSYNC_MESSAGE, read_autosync, write_autosync};
    use sl_game::inventory::item;
    use sl_game::scp1509::msg;

    let root = std::env::var_os("SLRUSTED_TEST_DATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data"));
    let mut f = fixture_at(&root).expect("exact PB1 SCP-3114 / SCP-1509 fixture");
    f.spawn_roles(0.5);
    f.session.set_role(
        2,
        role::SCIENTIST,
        &f.players,
        &mut f.world,
        &mut f.server,
        0.55,
        &mut rand::thread_rng(),
    );
    let (corpse, origin) = f
        .session
        .ragdoll_infos()
        .find(|(_, info)| info.role == role::SCIENTIST)
        .map(|(id, info)| (id, info.position))
        .expect("authored scientist ragdoll");
    assert!(f.session.teleport(1, origin, &mut f.server, 0.6));
    let mut disguise = NetworkWriter::new();
    disguise.write_u32(corpse).write_u8(0);
    f.send(1, f.params.disguise, disguise.into_bytes(), 2.7);
    f.tick(7.8);
    assert_eq!(f.session.scp3114_stolen_role(1), Some(role::SCIENTIST));

    let serial = f
        .session
        .inventories_mut()
        .unwrap()
        .give(
            2,
            item::SCP1509,
            1,
            &f.players,
            &mut f.world,
            &mut f.server,
            7.9,
        )
        .expect("stock SCP-1509");
    assert_eq!(
        f.session.on_select_item(
            2,
            &serial.to_le_bytes(),
            &f.players,
            &mut f.world,
            &mut f.server,
            7.95,
        ),
        Some((serial, item::SCP1509))
    );
    assert!(f.session.teleport(1, [0.0, 0.0, 1.25], &mut f.server, 8.0));
    assert!(f.session.teleport(2, [0.0, 0.0, 0.0], &mut f.server, 8.0));
    f.tick(8.05);

    let send = |f: &mut Fixture, payload: &[u8], now| {
        let mut w = NetworkWriter::new();
        write_autosync(&mut w, serial, item::SCP1509, payload);
        assert!(f.session.on_autosync(2, w.as_bytes(), now));
    };
    let feedback = |messages: &[(ConnectionId, Vec<u8>)]| {
        let mut flesh = Vec::new();
        let mut markers = 0usize;
        for (_, bytes) in messages.iter().filter(|(receiver, _)| *receiver == 2) {
            let (id, payload) = unpack(bytes).unwrap();
            if id == message_id(HITMARKER) {
                markers += 1;
            } else if id == message_id(AUTOSYNC_MESSAGE) {
                let (s, item_type, body) = read_autosync(payload).unwrap();
                if s == serial
                    && item_type == item::SCP1509
                    && body.first() == Some(&msg::ATTACK_PERFORMED_HIT_FLESH)
                {
                    flesh.push(body);
                }
            }
        }
        (flesh, markers)
    };
    let vitality = |f: &Fixture| {
        let h = f.session.health(1).expect("living SCP-3114");
        h.health + h.hume_shield + h.ahp.value()
    };

    for (time, audible) in [(8.1, false), (10.4, true)] {
        assert_eq!(f.session.scp3114_disguised(1), !audible);
        let before = vitality(&f);
        send(&mut f, &[msg::ATTACK_TRIGGERED], time);
        assert_eq!(feedback(&f.tick(time)), (Vec::<Vec<u8>>::new(), 0));

        let mut performed = NetworkWriter::new();
        performed.write_u8(msg::ATTACK_PERFORMED);
        f.session
            .waypoints_relative(f.session.role(2).unwrap().position)
            .write(&mut performed);
        for q in [0.0, 0.0, 0.0, 1.0] {
            performed.write_f32(q);
        }
        performed.write_u8(0);
        send(&mut f, performed.as_bytes(), time + 0.4);
        assert_eq!(
            feedback(&f.tick(time + 0.4)),
            (
                vec![vec![msg::ATTACK_PERFORMED_HIT_FLESH, u8::from(audible)]],
                usize::from(u8::from(audible))
            )
        );
        assert!(
            vitality(&f) < before,
            "the permission is not damage immunity"
        );
        assert_eq!(feedback(&f.tick(time + 1.7)), (Vec::<Vec<u8>>::new(), 0));
        if !audible {
            f.send(1, f.params.reveal, Vec::new(), time + 1.8);
            assert!(!f.session.scp3114_disguised(1));
        }
    }
}
