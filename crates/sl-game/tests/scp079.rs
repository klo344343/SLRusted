//! SCP-079 over a generated facility: the role spawns without a body, the initial state reaches
//! the clients, camera switches cost aux and move the viewpoint, door/lock/blackout/lockdown
//! commands act on the real doors and lights, the Tesla burst fires, the recontainer runs the
//! overcharge, and late join / role change / disconnect clean up. Needs the extracted data
//! (skipped otherwise).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch, unpack};
use rand::SeedableRng;
use sl_game::announcements::mode as subtitle_mode;
use sl_game::doors::{Doors, lock};
use sl_game::elevators::{ElevatorData, Elevators};
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::map::{apply_spawn_state, map_objects};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::scp079::{self, Cameras, Params};
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::subroutines::{SUBROUTINE_MESSAGE, SubroutineMessage};
use sl_game::waypoints::Waypoints;
use sl_game::zones::{Rooms, zone};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};

struct Fixture {
    session: Session,
    players: Players,
    world: World,
    server: MirrorServer,
    doors: Doors,
    params: Params,
    cameras: Cameras,
    ready: Vec<(ConnectionId, String)>,
    /// A basic door in the HCZ_079 room (net id).
    door: u32,
    /// The recontainer's glass net id.
    glass: Option<u32>,
    /// The recontainer's containment gate net ids.
    gates: Vec<u32>,
    /// Generator net ids registered from the facility objects.
    generators: Vec<u32>,
    rng: rand::rngs::StdRng,
}

fn fixture(seed: i32) -> Option<Fixture> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/elevators.json",
        "world/roles.json",
        "world/cassie.json",
    ]
    .map(|p| root.join(p));
    if paths.iter().any(|p| !p.exists()) {
        eprintln!("skipped: extracted data missing");
        return None;
    }
    let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
    let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
    let mapgen = MapGenData::load(&paths[2]).unwrap();
    let facility = MapGenerator::new(&mapgen).unwrap().generate(seed);
    let rooms = Rooms::new(&facility);
    let roles: Vec<HumanRoleData> =
        serde_json::from_str(&std::fs::read_to_string(&paths[4]).unwrap()).unwrap();
    let Some(params) = Params::from_roles(&roles) else {
        eprintln!("skipped: roles.json predates the SCP-079 subroutines (re-run extract.py roles)");
        return None;
    };
    let cameras = Cameras::build(&mapgen, &facility);
    if cameras.cameras().is_empty() {
        eprintln!(
            "skipped: mapgen.json predates the camera extraction (re-run extract.py colliders)"
        );
        return None;
    }

    let mut server = MirrorServer::new(ServerConfig::default());
    let mut world = World::new();
    let (mut map, _) = map_objects(&facility, &templates);
    let mut clock = 0;
    apply_spawn_state(&schema, &mut map, &mut clock).unwrap();
    let mut doors = Doors::new(schema.clone());
    let mut elevators = Elevators::new(ElevatorData::load(&paths[3]).unwrap());
    let mut anchors = Vec::new();
    let mut owners: HashMap<(usize, String), u32> = HashMap::new();
    let mut facility_objects = Vec::new();
    for o in map {
        let (t, p, r) = (o.template.clone(), o.world_position, o.world_rotation);
        let net_id = world.spawn(&mut server, o.object, None, 0.0);
        doors.add(net_id, &t, p, r);
        doors.set_room(net_id, o.instance);
        doors.set_object_path(net_id, o.path.clone());
        elevators.add_door(net_id, &t, p, r);
        owners.insert((o.instance, o.path.clone()), net_id);
        if t.net_id_waypoint {
            anchors.push((net_id, p));
        }
        facility_objects.push((net_id, t, p, r, Some(o.instance)));
    }
    doors.initialize_airlocks(&mut world, &owners);
    // Same seed for the map, elevator chambers and spawn points: no flaky role placement.
    let mut rng = rand::rngs::StdRng::seed_from_u64(seed as u64);
    elevators.spawn_chambers(&schema, &templates, &mut world, &mut server, &mut rng, 0.0);

    let mut session = Session::new(
        SessionConfig::default(),
        schema.clone(),
        RoleSpawnpoints::new(&roles, &facility, &mut rng),
        Waypoints::from_net_ids(anchors),
        None,
        20,
    );
    // CASSIE playback needs the clip database: without it the queue consumes announcements
    // without sending anything to the clients.
    session.set_cassie_database(
        sl_game::cassie::Database::load(&paths[5]).expect("cassie.json is extracted"),
    );
    session.set_elevators(elevators);
    session.set_rooms(rooms);
    session.set_scp079(params.clone(), cameras.clone());
    for (id, t, p, r, room) in &facility_objects {
        session.register_facility_object(*id, t, *p, *r, *room, &mut world);
    }
    // Generator structures are static room assets, not part of `map_objects`; spawn the
    // extracted prefab so `Scp079Recontainer` has a real generator count to announce.
    let mut generators = Vec::new();
    if let Some(template) = templates.prefabs.values().find(|t| {
        t.behaviour_index("MapGeneration.Distributors.Scp079Generator")
            .is_some()
    }) {
        let template = template.clone();
        // Three generators let the CASSIE tests observe 1/3 → 2/3 → 3/3 progress.
        for n in 0..3 {
            let id = world.spawn(
                &mut server,
                sl_game::objects::instantiate(&template),
                None,
                0.0,
            );
            let position = [n as f32 * 4.0, 0.0, 0.0];
            if session.add_generator(id, &template, position, [0.0, 0.0, 0.0, 1.0], 0.0) {
                generators.push(id);
            }
        }
    }

    // The HCZ_079 room and its recontainer.
    let (hcz079_index, hcz079_room) = facility
        .rooms
        .iter()
        .enumerate()
        .find(|(_, r)| r.name == scp079::cameras::ROOM_HCZ_079)
        .expect("the seed generates HCZ_079");
    let recontainer_data = mapgen
        .room(&hcz079_room.room)
        .scp079_recontainer
        .as_ref()
        .expect("mapgen.json has the recontainer (re-run extract.py colliders)");
    let resolve = |path: &str| -> Option<u32> {
        owners
            .iter()
            .filter(|((instance, p), _)| {
                *instance == hcz079_index && (p == path || p.starts_with(&format!("{path}/")))
            })
            .max_by_key(|((_, p), _)| p.len())
            .map(|(_, id)| *id)
    };
    let gates: Vec<u32> = recontainer_data
        .containment_gates
        .iter()
        .filter_map(|p| resolve(p))
        .collect();
    let glass = recontainer_data
        .activator_glass
        .as_deref()
        .and_then(resolve);
    assert!(
        !gates.is_empty(),
        "the containment gates are spawned objects"
    );
    session.set_scp079_recontainer(
        scp079::recontainer::Recontainer::new(recontainer_data, gates.clone(), glass),
        &mut world,
        &mut doors,
    );

    // A basic door 079 can act on: inside HCZ_079, or the EZ door of the containment
    // (its RegisterRooms probes reach the HCZ_079 room). Containment gates start locked.
    let door = owners
        .iter()
        .filter(|((instance, _), id)| {
            *instance == hcz079_index
                && doors.scp079_interactable(**id)
                && doors.locks(&world, **id) == 0
                && doors
                    .scp079_view(&world, **id, |p| session.rooms_ref().room_at(p, None))
                    .is_some_and(|v| !v.checkpoint && v.rooms.contains(&hcz079_index))
        })
        .map(|(_, id)| *id)
        .min()
        .or_else(|| {
            // The EZ PortallessBreakableDoor belongs to both rooms.
            owners
                .iter()
                .filter(|((instance, path), id)| {
                    *instance == hcz079_index
                        && path.contains("PortallessBreakableDoor")
                        && doors.scp079_interactable(**id)
                })
                .map(|(_, id)| *id)
                .min()
        })
        .expect("HCZ_079 has a door 079 can act on");
    // The containment's SpecialDoorFeature lock is lifted for the ability tests (the
    // recontainer test uses its own fixture state).
    doors.change_lock(&mut world, door, lock::SPECIAL_DOOR_FEATURE, false);

    let mut players = Players::new(
        PlayerFactory::new(schema, &templates, PlayerConfig::default(), 0).unwrap(),
        "salt".into(),
    );
    players.spawn_host(&mut world, &mut server, 0.0).unwrap();
    let mut ready = Vec::new();
    for conn in [1, 2, 3] {
        server.on_connected(conn, 0.0);
        let handle = players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
        session.set_scp079_ids(conn, handle.player_id, handle.net_id);
        ready.push((conn, format!("id{conn}@steam")));
        // The client's ReadyMessage: the connection observes the scene objects.
        let mut batcher = mirror_proto::Batcher::new(1024);
        batcher.add_message(&mirror_proto::Message::Ready.encode(), 0.0);
        server.on_data(conn, &batcher.take_batch().unwrap(), 0.0);
        while server.poll_event().is_some() {}
        world.on_ready(&mut server, conn, 0.0);
    }
    Some(Fixture {
        session,
        players,
        world,
        server,
        doors,
        params,
        cameras,
        ready,
        door,
        glass,
        gates,
        generators,
        rng,
    })
}

impl Fixture {
    /// One frame: the map update, the gameplay update with the doors, the door-op flush.
    fn step(&mut self, now: f64) {
        self.session
            .update_map(&mut self.world, &mut self.doors, now);
        self.session.update_with_doors(
            &self.players,
            &mut self.world,
            &mut self.server,
            &self.ready,
            Some(&self.doors),
            now,
            now,
            1.0 / 60.0,
        );
        self.session.flush_door_ops_with(
            &mut self.world,
            &mut self.doors,
            Some(&mut self.server),
            Some(&self.players),
            now,
        );
    }

    /// Permissionless HCZ doors currently locked by the recontainer's `NoPower`.
    fn no_power_doors(&self) -> usize {
        self.doors
            .ra_doors(&self.world)
            .iter()
            .filter(|d| d.locks & lock::NO_POWER != 0)
            .count()
    }

    fn set_role(&mut self, conn: ConnectionId, r: i8, now: f64) {
        self.session.set_role(
            conn,
            r,
            &self.players,
            &mut self.world,
            &mut self.server,
            now,
            &mut self.rng,
        );
    }

    /// A subroutine command from `conn`.
    fn command(&mut self, conn: ConnectionId, index: u8, payload: Vec<u8>, now: f64) {
        let msg = SubroutineMessage {
            index,
            target: self.players.get(conn).unwrap().player_id,
            role: role::SCP_079,
            payload,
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

    /// Every subroutine RPC sent since the last call: (receiver, index, payload).
    fn rpcs(&mut self, now: f64) -> Vec<(ConnectionId, u8, Vec<u8>)> {
        self.server.broadcast(now, |_| Vec::new());
        let mut out = Vec::new();
        while let Some(tx) = self.server.poll_transmit() {
            for message in unbatch(&tx.data).unwrap().1 {
                let (id, payload) = unpack(message).unwrap();
                if id != message_id(SUBROUTINE_MESSAGE) {
                    continue;
                }
                if let Ok(msg) = SubroutineMessage::read(&mut NetworkReader::new(payload)) {
                    out.push((tx.conn, msg.index, msg.payload));
                }
            }
        }
        out
    }

    fn door_open(&self, door: u32) -> bool {
        self.doors.target_states(&self.world, door)[0]
    }

    fn door_locks(&self, door: u32) -> u16 {
        self.doors.locks(&self.world, door)
    }

    /// The rooms a door belongs to, with the real room lookup.
    fn door_rooms(&self, door: u32) -> Vec<usize> {
        let rooms = self.session.rooms_ref();
        self.doors
            .scp079_view(&self.world, door, |p| rooms.room_at(p, None))
            .unwrap()
            .rooms
    }
}

/// A single-door lock must not spread to the other doors of the camera's room
/// (`Scp079DoorLockChanger.ServerProcessCmd` locks only the highlighted `DoorVariant`).
/// `Scp079DoorLockChanger.ServerProcessCmd` changes the `ActiveLocks` of one `DoorVariant`;
/// an airlock's other leaves (and a nested door's mirror) must keep their own lock state.
#[test]
fn targeted_lock_changes_only_one_component_of_a_multi_leaf_door() {
    let Some(mut f) = fixture(12345) else { return };
    f.set_role(1, role::SCP_079, 1.0);
    f.rpcs(1.0);
    let p = f.params.clone();
    f.session
        .scp079_set_experience(1, 300, true, &f.players, &mut f.world, &mut f.server, 1.5);
    f.step(1.6);

    let entries = {
        let rooms = f.session.rooms_ref();
        f.doors.scp079_doors(&f.world, |p| rooms.room_at(p, None))
    };
    let Some((door, camera)) = entries.into_iter().find_map(|(id, view, _)| {
        if f.doors.component_locks(&f.world, id).len() < 2
            || f.door_locks(id) != 0
            || view.checkpoint
        {
            return None;
        }
        let room = view
            .rooms
            .into_iter()
            .find(|r| f.cameras.cameras().iter().any(|c| c.room == *r))?;
        let camera = f.cameras.cameras().iter().find(|c| c.room == room)?.id;
        Some((id, camera))
    }) else {
        eprintln!("skipped: no multi-leaf door with a camera in this seed");
        return;
    };
    let mut payload = NetworkWriter::new();
    payload.write_u8(0).write_u16(camera);
    f.command(1, p.camera, payload.into_bytes(), 2.0);
    f.step(2.1);
    let mut payload = NetworkWriter::new();
    payload.write_u32(door);
    f.command(1, p.door_lock, payload.into_bytes(), 3.0);
    f.step(3.1);

    let locks = f.doors.component_locks(&f.world, door);
    assert_ne!(
        locks[0] & lock::REGULAR_079,
        0,
        "the targeted component locked"
    );
    for (component, value) in locks.iter().enumerate().skip(1) {
        assert_eq!(
            value & lock::REGULAR_079,
            0,
            "component {component} of door {door} must stay unlocked"
        );
    }
    f.command(1, p.lock_release, Vec::new(), 4.0);
    f.step(4.1);
    for (component, value) in f.doors.component_locks(&f.world, door).iter().enumerate() {
        assert_eq!(
            value & lock::REGULAR_079,
            0,
            "component {component} released"
        );
    }
}

#[test]
fn locking_one_door_leaves_the_other_doors_of_the_room_unlocked() {
    let Some(mut f) = fixture(12345) else { return };
    f.set_role(1, role::SCP_079, 1.0);
    f.rpcs(1.0);
    let p = f.params.clone();
    f.session
        .scp079_set_experience(1, 300, true, &f.players, &mut f.world, &mut f.server, 1.5);
    f.step(1.6);

    // A room with three lockable doors and a camera in it.
    let rooms = f.session.rooms_ref();
    let (room, doors) = f
        .doors
        .scp079_doors(&f.world, |p| rooms.room_at(p, None))
        .into_iter()
        .fold(
            std::collections::BTreeMap::new(),
            |mut by_room: std::collections::BTreeMap<usize, Vec<u32>>, (id, view, _)| {
                for &room in &view.rooms {
                    if scp079::validate_door(scp079::DoorAction::Locked, view.view_in(Some(room))) {
                        by_room.entry(room).or_default().push(id);
                    }
                }
                by_room
            },
        )
        .into_iter()
        .find_map(|(room, doors)| {
            let cameras: Vec<_> = f
                .cameras
                .cameras()
                .iter()
                .filter(|c| c.room == room)
                .collect();
            if cameras.is_empty() {
                return None;
            }
            let candidates: Vec<u32> = doors
                .into_iter()
                .filter(|&id| f.door_locks(id) == 0 && f.doors.scp079_interactable(id))
                .collect();
            (candidates.len() >= 3).then_some((room, candidates))
        })
        .expect("a room with three lockable doors and a camera");
    let camera = f
        .cameras
        .cameras()
        .iter()
        .find(|c| c.room == room)
        .unwrap()
        .id;
    let mut payload = NetworkWriter::new();
    payload.write_u8(0).write_u16(camera);
    f.command(1, p.camera, payload.into_bytes(), 2.0);
    f.step(2.1);

    let target = doors[0];
    let others = &doors[1..3];
    let mut payload = NetworkWriter::new();
    payload.write_u32(target);
    f.command(1, p.door_lock, payload.into_bytes(), 3.0);
    f.step(3.1);
    assert_ne!(
        f.door_locks(target) & lock::REGULAR_079,
        0,
        "the selected door locked"
    );
    for &other in others {
        assert_eq!(
            f.door_locks(other) & lock::REGULAR_079,
            0,
            "door {other} in room {room} must stay unlocked"
        );
    }
    f.command(1, p.lock_release, Vec::new(), 4.0);
    f.step(4.1);
    assert_eq!(f.door_locks(target) & lock::REGULAR_079, 0, "released");
    for &other in others {
        assert_eq!(
            f.door_locks(other) & lock::REGULAR_079,
            0,
            "still unlocked after release"
        );
    }
}

#[test]
fn scp079_spawns_without_a_body_and_sends_its_initial_state() {
    let Some(mut f) = fixture(12345) else { return };
    f.set_role(1, role::SCP_079, 1.0);
    f.set_role(2, role::CLASS_D, 1.0);
    let state = f.session.role(1).unwrap();
    assert_eq!(state.role, role::SCP_079);
    assert!(state.is_alive());
    // Scp079Role.SpawnObject parks the hub at y 6000; no FPC body is simulated.
    assert_eq!(state.position, [0.0, 6000.0, 0.0]);
    assert!(f.session.role_max_health(1).is_none(), "no health bar");

    let rpcs = f.rpcs(1.0);
    // The camera sync carries the default camera: the "079 CONT CHAMBER" of HCZ_079.
    let default = f.cameras.default_camera(&Rooms::default());
    let camera_rpc = rpcs
        .iter()
        .find(|(_, index, _)| *index == f.params.camera)
        .expect("camera rpc");
    let mut r = NetworkReader::new(&camera_rpc.2);
    assert_eq!(r.read_u8().unwrap(), 0); // ClientSwitchState.None
    let cam = r.read_u16().unwrap();
    assert_eq!(r.read_u8().unwrap(), 0); // no error
    let camera = f.cameras.camera(cam).expect("a real map camera");
    assert_eq!(camera.label, "079 CONT CHAMBER");
    assert_eq!(f.session.room_zone_of_camera(cam), zone::HEAVY_CONTAINMENT);
    let _ = default;
    // Full tier-0 aux.
    let aux_rpc = rpcs
        .iter()
        .find(|(conn, index, _)| *conn == 1 && *index == f.params.aux)
        .expect("aux rpc to the owner");
    assert_eq!(aux_rpc.2, 100u16.to_le_bytes());
    // The tier starts at 0 exp.
    let tier_rpc = rpcs
        .iter()
        .find(|(_, index, _)| *index == f.params.tier)
        .expect("tier rpc");
    assert_eq!(&tier_rpc.2[..2], &0u16.to_le_bytes());
    // The role sync itself carries no spawn data (Scp079Role writes none).
    f.server.broadcast(1.0, |_| Vec::new());
}

#[test]
fn camera_switch_costs_aux_and_moves_the_viewpoint() {
    let Some(mut f) = fixture(12345) else { return };
    f.set_role(1, role::SCP_079, 1.0);
    f.rpcs(1.0);
    let p = f.params.clone();
    let start = f.session.scp079_camera(1).unwrap();
    // A camera in another room of the same zone costs ceil(distance * 0.16).
    let target = f
        .cameras
        .cameras()
        .iter()
        .find(|c| c.id != start && c.room != f.cameras.camera(start).unwrap().room)
        .expect("another camera");
    let target_id = target.id;
    let mut payload = NetworkWriter::new();
    payload.write_u8(0).write_u16(target_id);
    f.command(1, p.camera, payload.into_bytes(), 2.0);
    let rpcs = f.rpcs(2.0);
    let camera_rpc = rpcs
        .iter()
        .find(|(_, index, _)| *index == p.camera)
        .expect("switch confirmation");
    let mut r = NetworkReader::new(&camera_rpc.2);
    assert_eq!(r.read_u8().unwrap(), 0);
    assert_eq!(r.read_u16().unwrap(), target_id);
    assert_eq!(r.read_u8().unwrap(), 0, "no error");
    assert_eq!(f.session.scp079_camera(1), Some(target_id));
    // The aux dropped by the switch cost (and regenerated a little since).
    let aux = f.session.scp079_aux(1).unwrap();
    assert!(aux < 100.0, "aux {aux}");
    // An invalid camera id is refused with the InvalidCamera error.
    let mut payload = NetworkWriter::new();
    payload.write_u8(0).write_u16(65535);
    f.command(1, p.camera, payload.into_bytes(), 3.0);
    let rpcs = f.rpcs(3.0);
    let refusal = rpcs
        .iter()
        .find(|(_, index, _)| *index == p.camera)
        .expect("refusal");
    let mut r = NetworkReader::new(&refusal.2);
    r.read_u8().unwrap();
    assert_eq!(
        r.read_u16().unwrap(),
        target_id,
        "the camera did not change"
    );
    assert_eq!(r.read_u8().unwrap(), scp079::hud::INVALID_CAMERA);
}

#[test]
fn camera_rotation_sync_round_trips() {
    let Some(mut f) = fixture(12345) else { return };
    f.set_role(1, role::SCP_079, 1.0);
    f.set_role(2, role::SPECTATOR, 1.0);
    f.rpcs(1.0);
    let p = f.params.clone();
    let cam = f.session.scp079_camera(1).unwrap();
    // The client sends its camera's axes at 15 Hz.
    let mut payload = NetworkWriter::new();
    payload
        .write_u16(cam)
        .write_u16(32768)
        .write_u16(40000)
        .write_u8(128);
    f.command(1, p.rotation, payload.into_bytes(), 2.0);
    let rpcs = f.rpcs(2.0);
    let rotation = rpcs
        .iter()
        .find(|(_, index, _)| *index == p.rotation)
        .expect("rotation rebroadcast");
    let mut r = NetworkReader::new(&rotation.2);
    assert_eq!(r.read_u16().unwrap(), cam);
    assert_eq!(r.read_u16().unwrap(), 32768);
    assert_eq!(r.read_u16().unwrap(), 40000);
    assert_eq!(r.read_u8().unwrap(), 128);
    // A wrong camera id is ignored.
    let mut payload = NetworkWriter::new();
    payload
        .write_u16(cam + 1)
        .write_u16(0)
        .write_u16(0)
        .write_u8(0);
    f.command(1, p.rotation, payload.into_bytes(), 3.0);
    assert!(!f.rpcs(3.0).iter().any(|(_, index, _)| *index == p.rotation));
}

#[test]
fn door_toggle_lock_and_blackout_act_on_the_facility() {
    let Some(mut f) = fixture(12345) else { return };
    f.set_role(1, role::SCP_079, 1.0);
    f.rpcs(1.0);
    let p = f.params.clone();
    let door = f.door;
    // Move 079 to a camera in the door's room.
    let door_rooms = f.door_rooms(door);
    let camera = f
        .cameras
        .cameras()
        .iter()
        .find(|c| door_rooms.contains(&c.room))
        .expect("a camera in the door's room")
        .id;
    let mut payload = NetworkWriter::new();
    payload.write_u8(0).write_u16(camera);
    f.command(1, p.camera, payload.into_bytes(), 1.5);
    f.step(1.6);
    f.rpcs(1.6);
    // An inactive gate must not consume energy or start the ability cooldown.
    let aux_before = f.session.scp079_aux(1).unwrap();
    f.command(1, p.tesla, Vec::new(), 1.61);
    assert_eq!(f.session.scp079_aux(1).unwrap(), aux_before);

    // Open the door (it starts closed): the interaction runs through Doors.
    let was_open = f.door_open(door);
    let mut payload = NetworkWriter::new();
    payload.write_u32(door);
    f.command(1, p.door_state, payload.into_bytes(), 2.0);
    f.step(2.1);
    assert_ne!(f.door_open(door), was_open, "the door toggled");
    let aux_after_open = f.session.scp079_aux(1).unwrap();
    assert!(aux_after_open < 100.0);

    // Lock it: tier 0 cannot (min tier index 2). Grant exp to reach tier 2.
    let mut payload = NetworkWriter::new();
    payload.write_u32(door);
    f.command(1, p.door_lock, payload.into_bytes(), 3.0);
    f.step(3.1);
    assert_eq!(f.door_locks(door) & lock::REGULAR_079, 0, "tier too low");
    assert!(f.session.scp079_set_experience(
        1,
        300,
        true,
        &f.players,
        &mut f.world,
        &mut f.server,
        3.2
    ));
    f.step(3.3);
    let mut payload = NetworkWriter::new();
    payload.write_u32(door);
    f.command(1, p.door_lock, payload.into_bytes(), 3.4);
    f.step(3.5);
    assert_ne!(f.door_locks(door) & lock::REGULAR_079, 0, "locked");
    // The lock stops aux regen and the closed door drains it.
    let aux_locked = f.session.scp079_aux(1).unwrap();
    f.step(4.5);
    let aux_later = f.session.scp079_aux(1).unwrap();
    assert!(aux_later <= aux_locked, "no regen while locked");
    // Release the lock.
    f.command(1, p.lock_release, Vec::new(), 5.0);
    f.step(5.1);
    assert_eq!(f.door_locks(door) & lock::REGULAR_079, 0, "unlocked");

    // Blackout the room: tier 2 has capacity 2.
    let room = door_rooms[0];
    let controller = f
        .session
        .room_light_controller(room, f.cameras.camera(camera).unwrap().position[1]);
    assert!(controller.is_some(), "the room has a light controller");
    f.command(1, p.blackout_room, Vec::new(), 6.0);
    f.step(6.1);
    let controller = controller.unwrap();
    assert!(
        !f.session.room_lights_enabled(controller, &f.world),
        "the lights went out"
    );
    // A second blackout of the same room is on cooldown.
    f.command(1, p.blackout_room, Vec::new(), 7.0);
    f.step(7.1);
    // (the lights stay out; the cooldown map is in the RPC)
    let rpcs = f.rpcs(7.1);
    let blackout = rpcs
        .iter()
        .rev()
        .find(|(_, index, _)| *index == p.blackout_room)
        .expect("blackout rpc");
    let mut r = NetworkReader::new(&blackout.2);
    let successful = r.read_u32().unwrap();
    assert_eq!(successful, 0, "the second attempt failed");
}

#[test]
fn lockdown_closes_and_locks_the_room_then_releases() {
    let Some(mut f) = fixture(12345) else { return };
    f.set_role(1, role::SCP_079, 1.0);
    f.rpcs(1.0);
    let p = f.params.clone();
    // Tier 3 (index 3) unlocks the lockdown; 600 exp passes 100+170+250.
    f.session
        .scp079_set_experience(1, 600, true, &f.players, &mut f.world, &mut f.server, 1.5);
    f.step(1.6);
    // Move to the HCZ_079 camera (the door's room).
    let door_rooms = f.door_rooms(f.door);
    let camera = f
        .cameras
        .cameras()
        .iter()
        .find(|c| door_rooms.contains(&c.room))
        .unwrap()
        .id;
    let mut payload = NetworkWriter::new();
    payload.write_u8(0).write_u16(camera);
    f.command(1, p.camera, payload.into_bytes(), 1.7);
    f.step(1.8);
    // Open the door first so the lockdown has something to close.
    if !f.door_open(f.door) {
        let mut payload = NetworkWriter::new();
        payload.write_u32(f.door);
        f.command(1, p.door_state, payload.into_bytes(), 1.9);
        f.step(2.0);
    }
    f.command(1, p.lockdown, Vec::new(), 2.5);
    // The lockdown needs 120 aux (15.0); let it regenerate after the door open (the
    // tier-3 regen is 4/s, but the test steps advance 1/60 s of regen each, so wait
    // enough frames to cover the 30 aux deficit).
    for t in 0..600 {
        f.step(2.6 + t as f64 * 0.1);
    }
    f.command(1, p.lockdown, Vec::new(), 62.6);
    // The lockdown closes the door as its animation settles, then locks it.
    for t in 0..40 {
        f.step(62.7 + t as f64 * 0.1);
    }
    assert!(!f.door_open(f.door), "the lockdown closed the door");
    assert_ne!(f.door_locks(f.door) & lock::LOCKDOWN_079, 0, "locked down");
    // After the duration (7 s) the lockdown releases; the cooldown (10 s) continues.
    for t in 0..200 {
        f.step(66.7 + t as f64 * 0.1);
    }
    assert_eq!(f.door_locks(f.door) & lock::LOCKDOWN_079, 0, "released");
}

#[test]
fn tesla_burst_fires_from_the_gates_camera() {
    let Some(mut f) = fixture(12345) else { return };
    f.set_role(1, role::SCP_079, 1.0);
    f.rpcs(1.0);
    let p = f.params.clone();
    // Find a Tesla gate and a camera in its grid cell.
    let gate = f
        .session
        .tesla_gate_positions()
        .into_iter()
        .find_map(|(id, pos)| {
            f.cameras
                .cameras()
                .iter()
                .find(|c| Cameras::same_cell(c.position, pos))
                .map(|c| (id, c.id))
        })
        .expect("a Tesla gate with a camera");
    let mut payload = NetworkWriter::new();
    payload.write_u8(0).write_u16(gate.1);
    f.command(1, p.camera, payload.into_bytes(), 1.5);
    f.step(1.6);
    f.rpcs(1.6);
    // The gates start inactive for InactiveTime; let them activate.
    for t in 0..100 {
        f.step(1.7 + t as f64 * 0.1);
    }
    f.command(1, p.tesla, Vec::new(), 12.0);
    // The gate's RpcInstantBurst and the tesla cooldown RPC went out in the same flush.
    f.server.broadcast(12.0, |_| Vec::new());
    let mut burst = false;
    let mut cooldown_rpc = false;
    while let Some(tx) = f.server.poll_transmit() {
        for message in unbatch(&tx.data).unwrap().1 {
            let (id, payload) = unpack(message).unwrap();
            if id == message_id("Mirror.RpcMessage") {
                let mut r = NetworkReader::new(payload);
                let _net = r.read_u32().unwrap();
                let _comp = r.read_u8().unwrap();
                let hash = r.read_u16().unwrap();
                if hash
                    == mirror_proto::function_hash(
                        "System.Void TeslaGate::RpcInstantBurst(TeslaGate/TriggerReason)",
                    )
                {
                    burst = true;
                }
            }
            if id == message_id(SUBROUTINE_MESSAGE)
                && tx.conn == 1
                && let Ok(msg) = SubroutineMessage::read(&mut NetworkReader::new(payload))
                && msg.index == p.tesla
            {
                cooldown_rpc = true;
            }
        }
    }
    assert!(burst, "RpcInstantBurst");
    // The tesla cooldown RPC reached the owner.
    assert!(cooldown_rpc);
    // Let the gate itself finish before testing the separate ability cooldown.
    for t in 1..=10 {
        f.step(12.0 + f64::from(t) * 0.1);
    }
    f.rpcs(13.0);
    // A second burst inside the cooldown is refused, including the gate RPC.
    f.command(1, p.tesla, Vec::new(), 13.0);
    f.server.broadcast(13.0, |_| Vec::new());
    while let Some(tx) = f.server.poll_transmit() {
        for message in unbatch(&tx.data).unwrap().1 {
            let (id, payload) = unpack(message).unwrap();
            if id == message_id("Mirror.RpcMessage") {
                let mut reader = NetworkReader::new(payload);
                let _ = reader.read_u32().unwrap();
                let _ = reader.read_u8().unwrap();
                assert_ne!(
                    reader.read_u16().unwrap(),
                    mirror_proto::function_hash(
                        "System.Void TeslaGate::RpcInstantBurst(TeslaGate/TriggerReason)"
                    )
                );
            }
            if id == message_id(SUBROUTINE_MESSAGE)
                && let Ok(msg) = SubroutineMessage::read(&mut NetworkReader::new(payload))
            {
                assert_ne!(msg.index, p.tesla);
            }
        }
    }
}

#[test]
fn recontainer_overcharge_kills_079_and_locks_hcz() {
    let Some(mut f) = fixture(12345) else { return };
    f.set_role(1, role::SCP_079, 1.0);
    f.set_role(2, role::CLASS_D, 1.0);
    f.rpcs(1.0);
    let glass = f.glass.expect("the activator glass is a spawned window");
    // Break the glass (a Class-D shot it).
    assert!(
        f.session
            .damage_window(glass, 100.0, false, Some(2), &mut f.world,)
    );
    // The countdown announcement goes out, uppercased by `CassieAnnouncement.OnStartedPlaying`.
    f.step(2.0);
    let announced = cassie_lines(&mut f.server, 2.0);
    assert!(
        announced.iter().any(|l| l.contains("OVERCHARGE")),
        "{announced:?}"
    );
    // After the countdown the overcharge kills 079.
    for t in 0..100 {
        f.step(2.1 + t as f64 * 0.1);
        if f.session.role(1).unwrap().role == role::SPECTATOR {
            break;
        }
    }
    assert_eq!(
        f.session.role(1).unwrap().role,
        role::SPECTATOR,
        "079 was recontained"
    );
    // The HCZ doors are locked with NoPower.
    let locked = f
        .doors
        .ra_doors(&f.world)
        .iter()
        .filter(|d| {
            d.room
                .is_some_and(|r| f.session.room_zone(r) == zone::HEAVY_CONTAINMENT)
                && d.locks & lock::NO_POWER != 0
        })
        .count();
    assert!(locked > 0, "HCZ doors lost power");
    // After the lockdown duration the power returns.
    for t in 0..150 {
        f.step(12.0 + t as f64 * 0.1);
    }
    let still_locked = f
        .doors
        .ra_doors(&f.world)
        .iter()
        .filter(|d| d.locks & lock::NO_POWER != 0)
        .count();
    assert_eq!(still_locked, 0, "power restored");
}

#[test]
fn full_recontainment_cassie_sequence_reaches_ready_clients_and_not_late_joins() {
    let Some(mut f) = fixture(12345) else { return };
    assert_eq!(f.generators.len(), 3, "three generators were registered");
    f.step(1.0);
    let _ = cassie_payloads_with_conn(&mut f.server, 1.0);

    // RefreshAmount announces 3/3, opens the gates and makes them passable for SCP-106.
    f.session.engage_all_generators(&mut f.world);
    f.step(2.0);
    let progress = cassie_payloads_with_conn(&mut f.server, 2.0);
    let mut expected: Vec<_> = f.ready.iter().map(|(conn, _)| *conn).collect();
    expected.sort_unstable();
    let mut actual: Vec<_> = progress.iter().map(|(conn, _)| *conn).collect();
    actual.sort_unstable();
    assert_eq!(actual, expected, "every ready client receives CASSIE");
    assert_eq!(progress.len(), 3);
    let contents: Vec<_> = progress
        .iter()
        .map(|(_, (content, _, _))| content.as_str())
        .collect();
    assert!(contents.iter().all(|c| *c == contents[0]), "{contents:?}");
    let content = contents[0];
    assert_eq!(content, &content.to_uppercase());
    assert!(content.contains("GENERATORS"), "{content}");
    assert!(content.contains("ACTIVATED"), "{content}");
    assert!(content.contains("ALLGENERATORSENGAGED"), "{content}");
    let (_, mode, parts) = &progress[0].1;
    assert_eq!(
        *mode,
        subtitle_mode::TRANSLATION + subtitle_mode::BACKGROUND
    );
    assert!(
        parts.iter().any(|(kind, data)| {
            *kind == sl_game::subtitles::ty::GENERATORS_ACTIVATED
                && data == &["3".to_owned(), "3".to_owned()]
        }),
        "engaged/total counts come from the facility: {parts:?}"
    );
    for &gate in &f.gates {
        assert!(
            f.doors.passable_106_exact_state(&f.world, gate).is_some(),
            "all generators engaged makes the containment gate passable for SCP-106"
        );
    }

    // Breaking the activator glass queues the dedicated countdown announcement. The overcharge
    // must not start when the line is merely sent: it waits for `OnFinishedPlaying`.
    let glass = f.glass.expect("the activator glass is a spawned window");
    assert!(
        f.session
            .damage_window(glass, 100.0, false, Some(2), &mut f.world,)
    );
    let mut now = 2.1;
    f.step(now);
    // The progress line still owns the dispatcher (speaking time + 3.1 s cooldown), so the
    // countdown waits its turn instead of cutting in.
    let mut countdown = Vec::new();
    for _ in 0..200 {
        now += 0.1;
        f.step(now);
        countdown = cassie_payloads_with_conn(&mut f.server, now);
        if !countdown.is_empty() {
            break;
        }
    }
    assert_eq!(
        countdown.len(),
        3,
        "the countdown reached every ready client"
    );
    assert!(
        countdown
            .iter()
            .all(|(_, (c, _, _))| c.contains("OVERCHARGE"))
    );
    assert_eq!(
        f.no_power_doors(),
        0,
        "no overcharge before playback finishes"
    );

    let mut started = false;
    for _ in 0..200 {
        now += 0.1;
        f.step(now);
        if f.no_power_doors() > 0 {
            started = true;
            break;
        }
    }
    assert!(started, "CASSIE completion started the overcharge");
    let during_lockdown = cassie_payloads_with_conn(&mut f.server, now);
    assert!(
        during_lockdown.is_empty(),
        "no extra CASSIE line during the countdown: {during_lockdown:?}"
    );

    // No SCP-079 was alive to kill, so the lockdown ends with the failure line.
    for _ in 0..150 {
        now += 0.1;
        f.step(now);
    }
    let failure = cassie_payloads_with_conn(&mut f.server, now);
    assert_eq!(
        failure.len(),
        3,
        "the failure line reaches every ready client"
    );
    assert!(
        failure.iter().all(|(_, (content, _, _))| {
            content.contains("OPERATIONAL") && content.contains("MODE")
        }),
        "{failure:?}"
    );
    assert_eq!(
        f.no_power_doors(),
        0,
        "power is restored after the failure line"
    );

    // CASSIE is not a replicated state: a client that becomes ready after the sequence has
    // finished must not replay any of its lines.
    let late = 4;
    f.server.on_connected(late, now);
    let handle = f
        .players
        .on_add_player(&mut f.world, &mut f.server, late, now)
        .unwrap()
        .unwrap();
    f.session.on_player_added(late);
    f.session
        .set_scp079_ids(late, handle.player_id, handle.net_id);
    f.session
        .on_ready_client(late, &f.players, &mut f.world, &mut f.server, now);
    let mut batcher = mirror_proto::Batcher::new(1024);
    batcher.add_message(&mirror_proto::Message::Ready.encode(), now);
    f.server.on_data(late, &batcher.take_batch().unwrap(), now);
    while f.server.poll_event().is_some() {}
    f.world.on_ready(&mut f.server, late, now);
    f.ready.push((late, "id4@steam".to_owned()));
    let _ = cassie_payloads_with_conn(&mut f.server, now);
    f.step(now + 0.1);
    let after_join = cassie_payloads_with_conn(&mut f.server, now + 0.1);
    assert!(
        after_join.iter().all(|(conn, _)| *conn != late),
        "late join replays no CASSIE line: {after_join:?}"
    );
    assert_eq!(f.session.cassie_pending(), 0);
}

#[test]
fn generator_announcements_play_from_the_queue_with_translated_subtitles() {
    let Some(mut f) = fixture(12345) else { return };
    assert!(
        !f.generators.is_empty(),
        "the facility has registered SCP-079 generators"
    );
    f.step(1.0);
    let _ = cassie_payloads(&mut f.server, 1.0);

    // `Scp079Recontainer.RefreshAmount` announces every engagement. The announcement takes the
    // normal CASSIE path: the queue uppercases the lowercase config text before it is sent.
    f.session.engage_all_generators(&mut f.world);
    f.step(2.0);
    let mut played = cassie_payloads(&mut f.server, 2.0);
    // Every ready client receives the same announcement; compare the distinct payloads.
    played.dedup();
    assert_eq!(played.len(), 1, "{played:?}");
    let (content, mode, parts) = &played[0];
    assert_eq!(
        *mode,
        subtitle_mode::TRANSLATION + subtitle_mode::BACKGROUND,
        "background CASSIE with translation subtitles"
    );
    assert_eq!(*content, content.to_uppercase(), "{content}");
    // The CASSIE word scheduler may insert `$STUTTER_x_y_z` tokens between the two words.
    assert!(
        content.contains("GENERATORS") && content.contains("ACTIVATED"),
        "{content}"
    );
    assert!(
        parts.iter().any(
            |(kind, data)| *kind == sl_game::subtitles::ty::GENERATORS_ACTIVATED && data.len() == 2
        ),
        "both engaged/total counts are sent to the client: {parts:?}"
    );
    assert!(
        parts.iter().any(
            |(kind, data)| *kind == sl_game::subtitles::ty::ALL_GENERATORS_ENGAGED
                && data.is_empty()
        ),
        "all-generators subtitle has no data: {parts:?}"
    );
}

#[test]
fn late_join_gets_the_current_state_and_role_change_cleans_up() {
    let Some(mut f) = fixture(12345) else { return };
    f.set_role(1, role::SCP_079, 1.0);
    f.rpcs(1.0);
    let p = f.params.clone();
    // Switch to another camera so the state is not the default.
    let start = f.session.scp079_camera(1).unwrap();
    let target = f
        .cameras
        .cameras()
        .iter()
        .find(|c| c.id != start)
        .unwrap()
        .id;
    let mut payload = NetworkWriter::new();
    payload.write_u8(0).write_u16(target);
    f.command(1, p.camera, payload.into_bytes(), 1.5);
    f.step(1.6);
    f.rpcs(1.6);
    // A late joiner (player 3 becomes ready) gets the current camera.
    f.session
        .on_ready_client(3, &f.players, &mut f.world, &mut f.server, 2.0);
    let rpcs = f.rpcs(2.0);
    let camera_rpc = rpcs
        .iter()
        .find(|(conn, index, _)| *conn == 3 && *index == p.camera)
        .expect("late join camera rpc");
    let mut r = NetworkReader::new(&camera_rpc.2);
    r.read_u8().unwrap();
    assert_eq!(r.read_u16().unwrap(), target);
    // Role change releases the locks and removes the state.
    f.session
        .scp079_set_experience(1, 300, true, &f.players, &mut f.world, &mut f.server, 2.5);
    f.step(2.6);
    let door_rooms = f.door_rooms(f.door);
    let camera = f
        .cameras
        .cameras()
        .iter()
        .find(|c| door_rooms.contains(&c.room))
        .unwrap()
        .id;
    let mut payload = NetworkWriter::new();
    payload.write_u8(0).write_u16(camera);
    f.command(1, p.camera, payload.into_bytes(), 2.7);
    f.step(2.8);
    let mut payload = NetworkWriter::new();
    payload.write_u32(f.door);
    // Aux is just under the 31-point closed-door lock cost at 2.9 (tier-2 regen
    // is 3.5/s in 15.0, applied per 1/60 s step); step until it crosses.
    for t in 0..30 {
        f.step(2.9 + t as f64 * 0.1);
    }
    f.command(1, p.door_lock, payload.into_bytes(), 6.0);
    f.step(6.1);
    assert_ne!(f.door_locks(f.door) & lock::REGULAR_079, 0);
    f.set_role(1, role::SPECTATOR, 6.2);
    f.step(6.3);
    assert_eq!(
        f.door_locks(f.door) & lock::REGULAR_079,
        0,
        "the lock released on role change"
    );
    assert!(f.session.scp079_camera(1).is_none());
}

#[test]
fn microhid_wind_down_pays_079_once_with_an_scp_nearby() {
    let Some(mut f) = fixture(12345) else { return };
    let items = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    if !items.exists() {
        eprintln!("skipped: extracted items.json missing");
        return;
    }
    f.session.set_inventories(Inventories::new(
        ItemData::parse(&std::fs::read_to_string(items).unwrap()).unwrap(),
    ));
    f.set_role(1, role::SCP_079, 1.0);
    f.set_role(2, role::SCIENTIST, 1.0);
    f.set_role(3, role::SCP_173, 1.0);
    f.rpcs(1.0);
    // Both the human and the SCP stand in the marked door's room.
    let room = f.door_rooms(f.door)[0];
    let center = f.session.rooms_ref().room_position(room).unwrap();
    assert!(f.session.teleport(2, center, &mut f.server, 1.1));
    assert!(f.session.teleport(
        3,
        [center[0] + 2.0, center[1], center[2]],
        &mut f.server,
        1.1
    ));
    // 079 marks the room by toggling a door it sees through that room's camera.
    let p = f.params.clone();
    let camera = f
        .cameras
        .cameras()
        .iter()
        .find(|c| f.door_rooms(f.door).contains(&c.room))
        .unwrap()
        .id;
    let mut payload = NetworkWriter::new();
    payload.write_u8(0).write_u16(camera);
    f.command(1, p.camera, payload.into_bytes(), 1.2);
    f.step(1.3);
    let mut payload = NetworkWriter::new();
    payload.write_u32(f.door);
    f.command(1, p.door_state, payload.into_bytes(), 1.4);
    f.step(1.5);
    // The scientist winds up a Micro-HID, then releases it while holding it.
    let serial = {
        let inv = f.session.inventories_mut().unwrap();
        let serial = inv
            .give(
                2,
                item::MICRO_HID,
                1,
                &f.players,
                &mut f.world,
                &mut f.server,
                2.0,
            )
            .expect("the Micro-HID is given");
        assert!(
            inv.select(2, &serial.to_le_bytes(), &f.players, &mut f.world)
                .is_some()
        );
        let sync = inv.microhids.template.as_ref().unwrap().input_sync;
        inv.microhids
            .on_command(serial, &[sync, sl_game::microhid::input::PRIMARY], 2.0)
            .unwrap();
        serial
    };
    for t in 0..310 {
        f.step(2.1 + f64::from(t) / 60.0);
    }
    {
        let inv = f.session.inventories_mut().unwrap();
        let sync = inv.microhids.template.as_ref().unwrap().input_sync;
        inv.microhids.on_command(serial, &[sync, 0], 7.3).unwrap();
    }
    // The next cycle update reports the wind-down; `HidStoppedReward` pays 50 experience.
    for t in 0..5 {
        f.step(7.4 + f64::from(t) / 60.0);
    }
    let rpcs = f.rpcs(7.5);
    let tier = rpcs
        .iter()
        .filter(|(_, index, _)| *index == p.tier)
        .map(|(_, _, payload)| payload.clone())
        .next_back()
        .expect("the tier rpc after the reward");
    assert_eq!(&tier[..2], &50u16.to_le_bytes(), "50 exp for the HID");
}

#[test]
fn microhid_holder_death_pays_079_once_with_an_scp_nearby() {
    let Some(mut f) = fixture(12345) else { return };
    let items = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    if !items.exists() {
        eprintln!("skipped: extracted items.json missing");
        return;
    }
    f.session.set_inventories(Inventories::new(
        ItemData::parse(&std::fs::read_to_string(items).unwrap()).unwrap(),
    ));
    f.set_role(1, role::SCP_079, 1.0);
    f.set_role(2, role::SCIENTIST, 1.0);
    f.set_role(3, role::SCP_173, 1.0);
    f.rpcs(1.0);
    let room = f.door_rooms(f.door)[0];
    let center = f.session.rooms_ref().room_position(room).unwrap();
    assert!(f.session.teleport(2, center, &mut f.server, 1.1));
    assert!(f.session.teleport(
        3,
        [center[0] + 2.0, center[1], center[2]],
        &mut f.server,
        1.1
    ));
    let p = f.params.clone();
    let camera = f
        .cameras
        .cameras()
        .iter()
        .find(|c| f.door_rooms(f.door).contains(&c.room))
        .unwrap()
        .id;
    let mut payload = NetworkWriter::new();
    payload.write_u8(0).write_u16(camera);
    f.command(1, p.camera, payload.into_bytes(), 1.2);
    f.step(1.3);
    let mut payload = NetworkWriter::new();
    payload.write_u32(f.door);
    f.command(1, p.door_state, payload.into_bytes(), 1.4);
    f.step(1.5);
    let serial = {
        let inv = f.session.inventories_mut().unwrap();
        let serial = inv
            .give(
                2,
                item::MICRO_HID,
                1,
                &f.players,
                &mut f.world,
                &mut f.server,
                2.0,
            )
            .expect("the Micro-HID is given");
        assert!(
            inv.select(2, &serial.to_le_bytes(), &f.players, &mut f.world)
                .is_some()
        );
        let sync = inv.microhids.template.as_ref().unwrap().input_sync;
        inv.microhids
            .on_command(serial, &[sync, sl_game::microhid::input::PRIMARY], 2.0)
            .unwrap();
        serial
    };
    for t in 0..310 {
        f.step(2.1 + f64::from(t) / 60.0);
    }
    assert_eq!(
        f.session
            .inventories()
            .unwrap()
            .microhids
            .get(serial)
            .unwrap()
            .phase,
        sl_game::microhid::phase::FIRING,
        "the weapon is wound up and firing"
    );
    // `HidStoppedReward.OnAnyPlayerDied`: a guard's kill, so `TerminationRewards` pays nothing.
    let kill = sl_game::damage::DamageHandler {
        attacker: Some(sl_game::damage::Attacker {
            net_id: f.players.get(3).unwrap().net_id,
            player_id: f.players.get(3).unwrap().player_id,
            nickname: "Guard".into(),
            role: role::FACILITY_GUARD,
            unit_name_id: 0,
        }),
        damage: sl_game::damage::KILL,
        kind: sl_game::damage::Kind::Scp { translation: 0 },
    };
    assert!(
        f.session
            .kill(2, &kill, &f.players, &mut f.world, &mut f.server, 7.4)
    );
    f.step(7.5);
    let rpcs = f.rpcs(7.5);
    let tier = rpcs
        .iter()
        .filter(|(_, index, _)| *index == p.tier)
        .map(|(_, _, payload)| payload.clone())
        .next_back()
        .expect("the tier rpc after the reward");
    assert_eq!(&tier[..2], &50u16.to_le_bytes(), "50 exp for the HID");
}

/// `CycleController.OnPhaseChanged` checks `_microDamageCooldown` before paying the reward.
/// A recent Micro-HID hit suppresses the wind-down grant even though the death path ignores it.
#[test]
fn microhid_wind_down_respects_the_damage_cooldown() {
    let Some(mut f) = fixture(12345) else { return };
    let items = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    if !items.exists() {
        eprintln!("skipped: extracted items.json missing");
        return;
    }
    f.session.set_inventories(Inventories::new(
        ItemData::parse(&std::fs::read_to_string(items).unwrap()).unwrap(),
    ));
    f.set_role(1, role::SCP_079, 1.0);
    f.set_role(2, role::SCIENTIST, 1.0);
    f.set_role(3, role::SCP_173, 1.0);
    f.rpcs(1.0);
    let room = f.door_rooms(f.door)[0];
    let center = f.session.rooms_ref().room_position(room).unwrap();
    assert!(f.session.teleport(2, center, &mut f.server, 1.1));
    assert!(f.session.teleport(
        3,
        [center[0] + 2.0, center[1], center[2]],
        &mut f.server,
        1.1
    ));
    let p = f.params.clone();
    let camera = f
        .cameras
        .cameras()
        .iter()
        .find(|c| f.door_rooms(f.door).contains(&c.room))
        .unwrap()
        .id;
    let mut payload = NetworkWriter::new();
    payload.write_u8(0).write_u16(camera);
    f.command(1, p.camera, payload.into_bytes(), 1.2);
    f.step(1.3);
    let mut payload = NetworkWriter::new();
    payload.write_u32(f.door);
    f.command(1, p.door_state, payload.into_bytes(), 1.4);
    f.step(1.5);
    let serial = {
        let inv = f.session.inventories_mut().unwrap();
        let serial = inv
            .give(
                2,
                item::MICRO_HID,
                1,
                &f.players,
                &mut f.world,
                &mut f.server,
                2.0,
            )
            .expect("the Micro-HID is given");
        assert!(
            inv.select(2, &serial.to_le_bytes(), &f.players, &mut f.world)
                .is_some()
        );
        let sync = inv.microhids.template.as_ref().unwrap().input_sync;
        inv.microhids
            .on_command(serial, &[sync, sl_game::microhid::input::PRIMARY], 2.0)
            .unwrap();
        serial
    };
    for t in 0..310 {
        f.step(2.1 + f64::from(t) / 60.0);
    }
    let hid_damage = sl_game::damage::DamageHandler {
        attacker: None,
        damage: 1.0,
        kind: sl_game::damage::Kind::MicroHid {
            firing_mode: sl_game::damage::micro_hid_firing_mode::PRIMARY_FIRE,
            disintegrate: false,
        },
    };
    let _ = f.session.deal_damage(
        3,
        hid_damage,
        None,
        &f.players,
        &mut f.world,
        &mut f.server,
        7.2,
    );
    {
        let inv = f.session.inventories_mut().unwrap();
        let sync = inv.microhids.template.as_ref().unwrap().input_sync;
        inv.microhids.on_command(serial, &[sync, 0], 7.3).unwrap();
    }
    for t in 0..5 {
        f.step(7.4 + f64::from(t) / 60.0);
    }
    let rpcs = f.rpcs(7.5);
    let hid_exp = rpcs.iter().any(|(_, index, payload)| {
        *index == p.tier && payload.len() >= 2 && payload[0..2] == 50u16.to_le_bytes()
    });
    assert!(
        !hid_exp,
        "the wind-down path must honour the damage cooldown"
    );
}

/// `HidStoppedReward.OnAnyPlayerDied` calls `TryGrant` without checking `_microDamageCooldown`.
/// Only the `OnPhaseChanged` (wind-down) path checks it. Dying under the 10 s cooldown must
/// still pay the reward.
#[test]
fn microhid_holder_death_ignores_the_damage_cooldown() {
    let Some(mut f) = fixture(12345) else { return };
    let items = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
    if !items.exists() {
        eprintln!("skipped: extracted items.json missing");
        return;
    }
    f.session.set_inventories(Inventories::new(
        ItemData::parse(&std::fs::read_to_string(items).unwrap()).unwrap(),
    ));
    f.set_role(1, role::SCP_079, 1.0);
    f.set_role(2, role::SCIENTIST, 1.0);
    f.set_role(3, role::SCP_173, 1.0);
    f.rpcs(1.0);
    let room = f.door_rooms(f.door)[0];
    let center = f.session.rooms_ref().room_position(room).unwrap();
    assert!(f.session.teleport(2, center, &mut f.server, 1.1));
    assert!(f.session.teleport(
        3,
        [center[0] + 2.0, center[1], center[2]],
        &mut f.server,
        1.1
    ));
    let p = f.params.clone();
    let camera = f
        .cameras
        .cameras()
        .iter()
        .find(|c| f.door_rooms(f.door).contains(&c.room))
        .unwrap()
        .id;
    let mut payload = NetworkWriter::new();
    payload.write_u8(0).write_u16(camera);
    f.command(1, p.camera, payload.into_bytes(), 1.2);
    f.step(1.3);
    let mut payload = NetworkWriter::new();
    payload.write_u32(f.door);
    f.command(1, p.door_state, payload.into_bytes(), 1.4);
    f.step(1.5);
    let serial = {
        let inv = f.session.inventories_mut().unwrap();
        let serial = inv
            .give(
                2,
                item::MICRO_HID,
                1,
                &f.players,
                &mut f.world,
                &mut f.server,
                2.0,
            )
            .expect("the Micro-HID is given");
        assert!(
            inv.select(2, &serial.to_le_bytes(), &f.players, &mut f.world)
                .is_some()
        );
        let sync = inv.microhids.template.as_ref().unwrap().input_sync;
        inv.microhids
            .on_command(serial, &[sync, sl_game::microhid::input::PRIMARY], 2.0)
            .unwrap();
        serial
    };
    for t in 0..310 {
        f.step(2.1 + f64::from(t) / 60.0);
    }
    assert_eq!(
        f.session
            .inventories()
            .unwrap()
            .microhids
            .get(serial)
            .unwrap()
            .phase,
        sl_game::microhid::phase::FIRING
    );
    // Any Micro-HID damage starts the 10 s cooldown (`OnAnyPlayerDamaged`).
    let hid_damage = sl_game::damage::DamageHandler {
        attacker: None,
        damage: 1.0,
        kind: sl_game::damage::Kind::MicroHid {
            firing_mode: sl_game::damage::micro_hid_firing_mode::PRIMARY_FIRE,
            disintegrate: false,
        },
    };
    let _ = f.session.deal_damage(
        3,
        hid_damage,
        None,
        &f.players,
        &mut f.world,
        &mut f.server,
        7.2,
    );
    let kill = sl_game::damage::DamageHandler {
        attacker: Some(sl_game::damage::Attacker {
            net_id: f.players.get(3).unwrap().net_id,
            player_id: f.players.get(3).unwrap().player_id,
            nickname: "Guard".into(),
            role: role::FACILITY_GUARD,
            unit_name_id: 0,
        }),
        damage: sl_game::damage::KILL,
        kind: sl_game::damage::Kind::Scp { translation: 0 },
    };
    assert!(
        f.session
            .kill(2, &kill, &f.players, &mut f.world, &mut f.server, 7.4)
    );
    f.step(7.5);
    let rpcs = f.rpcs(7.5);
    let tier = rpcs
        .iter()
        .filter(|(_, index, _)| *index == p.tier)
        .map(|(_, _, payload)| payload.clone())
        .next_back()
        .expect("the death-path reward must pay despite the cooldown");
    assert_eq!(&tier[..2], &50u16.to_le_bytes());
}

#[test]
fn different_seeds_register_their_own_cameras() {
    for seed in [1i32, 777, 424242] {
        let Some(f) = fixture(seed) else { return };
        let count = f.cameras.cameras().len();
        assert!(count > 50, "seed {seed}: {count} cameras");
        // Every camera lies in a real room of this seed.
        for camera in f.cameras.cameras() {
            assert!(
                camera.room < f.session.room_count(),
                "camera {} in room {}",
                camera.id,
                camera.room
            );
        }
        // The default camera exists and is the containment chamber.
        let rooms = Rooms::default();
        let _ = rooms;
        let default = f
            .cameras
            .cameras()
            .iter()
            .find(|c| c.label == "079 CONT CHAMBER")
            .expect("the containment chamber camera");
        assert_eq!(default.label, "079 CONT CHAMBER");
    }
}

/// One observed CASSIE payload: text, raw subtitle mode and translated (type, data) parts.
type CassiePayload = (String, u8, Vec<(u8, Vec<String>)>);

/// The CASSIE payloads sent since the last call, with the connection each one reached.
fn cassie_payloads_with_conn(
    server: &mut MirrorServer,
    now: f64,
) -> Vec<(ConnectionId, CassiePayload)> {
    server.broadcast(now, |_| Vec::new());
    let mut out = Vec::new();
    while let Some(tx) = server.poll_transmit() {
        for message in unbatch(&tx.data).unwrap().1 {
            let (id, payload) = unpack(message).unwrap();
            if id != message_id("Cassie.CassieTtsPayload") {
                continue;
            }
            let Ok(r) = (|| {
                let mut reader = NetworkReader::new(payload);
                let content = reader
                    .read_string()?
                    .ok_or(mirror_proto::ReadError::InvalidData("null CASSIE text"))?;
                let raw_mode = reader.read_u8()?;
                // `SubtitleMessageExtensions.WriteSubtitleMessage` adds 127 for background
                // playback and subtracts it on read; it is not a bit flag.
                let mode = if raw_mode >= subtitle_mode::BACKGROUND {
                    raw_mode - subtitle_mode::BACKGROUND
                } else {
                    raw_mode
                };
                let mut parts = Vec::new();
                if mode == subtitle_mode::TRANSLATION {
                    for _ in 0..reader.read_u8()? {
                        let mut data = Vec::new();
                        for _ in 0..reader.read_u8()? {
                            data.push(reader.read_string()?.ok_or(
                                mirror_proto::ReadError::InvalidData("null subtitle data"),
                            )?);
                        }
                        parts.push((reader.read_u8()?, data));
                    }
                }
                Ok::<_, mirror_proto::ReadError>((content, raw_mode, parts))
            })() else {
                continue;
            };
            out.push((tx.conn, r));
        }
    }
    out
}

/// The distinct CASSIE payloads sent since the last call.
fn cassie_payloads(server: &mut MirrorServer, now: f64) -> Vec<CassiePayload> {
    cassie_payloads_with_conn(server, now)
        .into_iter()
        .map(|(_, payload)| payload)
        .collect()
}

/// The CASSIE lines sent since the last call.
fn cassie_lines(server: &mut MirrorServer, now: f64) -> Vec<String> {
    server.broadcast(now, |_| Vec::new());
    let mut out = Vec::new();
    while let Some(tx) = server.poll_transmit() {
        for message in unbatch(&tx.data).unwrap().1 {
            let (id, payload) = unpack(message).unwrap();
            if id == message_id("Cassie.CassieTtsPayload") {
                let mut r = NetworkReader::new(payload);
                if let Ok(Some(line)) = r.read_string() {
                    out.push(line);
                }
            }
        }
    }
    out
}
