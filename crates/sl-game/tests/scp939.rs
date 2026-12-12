//! SCP-939 against a Class-D: the claw damages, the focus slows and enables the lunge, the lunge
//! kills, the amnestic cloud amnesias a player inside, and the damaged effect fires. Needs the
//! extracted data (skipped otherwise).

use std::path::Path;
use std::sync::Arc;

use mirror_proto::{NetworkReader, NetworkWriter, message_id, unbatch, unpack};
use sl_game::damage::Ragdolls;
use sl_game::fpc::{SyncData, read_player_id, write_player_id};
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::motor::state;
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::scp939::Scp939Params;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};

#[test]
fn extracted_environmental_mimicry_includes_sequence_count() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/roles.json");
    if !path.exists() {
        return;
    }
    let roles: Vec<HumanRoleData> =
        serde_json::from_slice(&std::fs::read(path).expect("read roles.json"))
            .expect("parse roles.json");
    let count = roles
        .iter()
        .flat_map(|role| &role.subroutines)
        .find(|subroutine| subroutine.script.ends_with(".EnvironmentalMimicry"))
        .and_then(|subroutine| subroutine.fields["sequence_count"].as_u64());
    assert!(
        count.is_some_and(|count| count > 0),
        "regenerate roles.json with the current roles extractor"
    );
}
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

struct Fixture {
    session: Session,
    players: Players,
    world: World,
    server: MirrorServer,
    params: Scp939Params,
    ready: Vec<(ConnectionId, String)>,
    rng: rand::rngs::ThreadRng,
    templates: sl_proto::Templates,
    roles: Vec<HumanRoleData>,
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
    let Some(params) = Scp939Params::from_roles(&roles) else {
        eprintln!("skipped: roles.json predates the SCP-939 cloud instance");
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
    session.set_scp939(params.clone());
    session.set_ragdolls(Ragdolls::new(&roles, &templates));
    if let Some(t) = templates
        .prefabs
        .values()
        .find(|t| t.object == "Amnestic Cloud Hazard")
    {
        session.set_scp939_cloud_template(t.clone());
    }
    for conn in [1, 2] {
        server.on_connected(conn, 0.0);
        players
            .on_add_player(&mut world, &mut server, conn, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(conn);
    }
    session.set_nickname(1, "Dog".into());
    session.set_nickname(2, "Victim".into());
    let ready = vec![
        (1, "ID_Offline_1".to_owned()),
        (2, "ID_Offline_2".to_owned()),
    ];
    session.update(&players, &mut world, &mut server, &ready, 0.0);
    session.set_role(
        1,
        role::SCP_939,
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
        templates,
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
fn environmental_mimicry_rejects_trailing_command_bytes() {
    let Some(mut f) = fixture() else {
        return;
    };
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/roles.json");
    let roles: Vec<HumanRoleData> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let index = roles
        .iter()
        .find(|r| r.role == i32::from(role::SCP_939))
        .and_then(|r| {
            r.subroutines
                .iter()
                .position(|s| s.script.ends_with(".EnvironmentalMimicry"))
        })
        .expect("regenerate roles.json with EnvironmentalMimicry") as u8
        + 1;
    let msg = SubroutineMessage {
        index,
        target: f.players.get(1).unwrap().player_id,
        role: role::SCP_939,
        payload: vec![0, 0],
    };
    let mut writer = NetworkWriter::new();
    msg.write(&mut writer);
    assert!(
        f.session
            .on_subroutine(
                1,
                writer.as_bytes(),
                &f.players,
                &mut f.world,
                &mut f.server,
                1.0
            )
            .is_err()
    );
}

fn ripple_index(name: &str) -> u8 {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/roles.json");
    let roles: Vec<HumanRoleData> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let role = roles
        .iter()
        .find(|r| r.role == i32::from(role::SCP_939))
        .unwrap();
    (role
        .subroutines
        .iter()
        .position(|s| s.script.ends_with(name))
        .expect("regenerate roles.json with SCP-939 ripple subroutines")
        + 1) as u8
}

#[test]
fn footstep_ripple_carries_source_position_and_distance_only_to_939() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 0);
    f.update(1.0);
    let _ = f.messages(1.0);
    let index = ripple_index(".FootstepRippleTrigger");
    f.session
        .on_player_footstep_sound(2, 0.99, &f.players, &mut f.server, 1.1);
    assert!(f.rpcs(1, index, 1.1).is_empty());
    f.session
        .on_player_footstep_sound(2, 1.0, &f.players, &mut f.server, 1.2);
    let messages = f.messages(1.2);
    let matching: Vec<_> = messages
        .iter()
        .filter_map(|(conn, bytes)| {
            let (id, payload) = unpack(bytes).ok()?;
            if id != message_id(SUBROUTINE_MESSAGE) {
                return None;
            }
            let msg = SubroutineMessage::read(&mut NetworkReader::new(payload)).ok()?;
            (msg.index == index).then_some((*conn, msg.payload))
        })
        .collect();
    assert_eq!(matching.len(), 1);
    assert_eq!(matching[0].0, 1);
    let mut reader = NetworkReader::new(&matching[0].1);
    assert_eq!(
        read_player_id(&mut reader).unwrap(),
        f.players.get(2).unwrap().player_id
    );
    let position = RelativePosition::read(&mut reader).unwrap();
    assert_eq!(position.z, 256);
    assert_eq!(reader.read_u8().unwrap(), 1);
    assert_eq!(reader.remaining(), 0);
}

#[test]
fn flamingo_relocation_emits_a_footstep_ripple() {
    let Some(mut f) = fixture() else { return };
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/colliders.json");
    if !path.exists() {
        return;
    }
    let mut colliders = sl_physics::data::ColliderFile::load(&path).unwrap();
    let layer = colliders
        .layers
        .iter()
        .position(|name| name == "Default")
        .unwrap();
    colliders.prefabs.insert(
        "test:flamingo-floor".into(),
        vec![
            serde_json::from_value(serde_json::json!({
                "layer": layer, "matrix": [1,0,0,0,0,1,0,0,0,0,1,0], "path": "floor",
                "shape": "box", "center": [0.0, -0.5, 0.0], "size": [30.0, 1.0, 30.0],
            }))
            .unwrap(),
        ],
    );
    let mut builder = sl_physics::data::WorldBuilder::new(&colliders);
    assert!(
        builder
            .add_prefab(
                "test:flamingo-floor",
                [0.0; 3],
                sl_game::geometry::yaw_rotation(0.0),
                0,
                |_| 0
            )
            .unwrap()
    );
    f.session
        .set_physics(builder.build_with_dynamics().unwrap(), &f.world);
    f.session.set_role(
        2,
        role::FLAMINGO,
        &f.players,
        &mut f.world,
        &mut f.server,
        0.5,
        &mut f.rng,
    );
    let y = sl_game::spawnpoints::base_role(&f.roles, i32::from(role::FLAMINGO))
        .and_then(|r| r.movement.as_ref())
        .unwrap()
        .height
        * 0.5;
    assert!(f.session.teleport(1, [0.0, 1.0, 0.0], &mut f.server, 0.6));
    assert!(f.session.teleport(2, [0.0, y, 1.0], &mut f.server, 0.6));
    f.update(1.0);
    let index = ripple_index(".FootstepRippleTrigger");
    let _ = f.messages(1.0);
    let mut ripples = Vec::new();
    for frame in 1..=90 {
        let now = 1.0 + f64::from(frame) / 60.0;
        let mut writer = NetworkWriter::new();
        SyncData {
            movement_state: state::WALKING,
            position: Some(f.session.waypoints.relative([
                0.0,
                y,
                1.0 + (frame.min(30) as f32) * 0.06,
            ])),
            rotation: None,
            custom: false,
        }
        .write(&mut writer);
        assert!(f.session.on_fpc_from_client(2, writer.as_bytes()));
        f.update(now);
        ripples.extend(f.rpcs(1, index, now));
    }
    assert!(
        !ripples.is_empty(),
        "regenerate roles.json with the SCP-1507 model settings"
    );
    for payload in ripples {
        let mut reader = NetworkReader::new(&payload);
        assert_eq!(
            read_player_id(&mut reader).unwrap(),
            f.players.get(2).unwrap().player_id
        );
        RelativePosition::read(&mut reader).unwrap();
        assert_eq!(reader.read_u8().unwrap(), 30);
    }
}

#[test]
fn pickup_ripple_checks_velocity_range_and_payload() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    f.update(1.0);
    let _ = f.messages(1.0);
    let index = ripple_index(".PickupRippleTrigger");
    f.session.on_pickup_collision_sound(
        [0.0, 0.0, 1.0],
        8.49,
        1.0,
        0.0,
        &f.players,
        &mut f.server,
        1.1,
    );
    f.session.on_pickup_collision_sound(
        [0.0, 0.0, 4.0],
        8.5,
        1.0,
        0.0,
        &f.players,
        &mut f.server,
        1.1,
    );
    assert!(f.rpcs(1, index, 1.1).is_empty());
    f.session.on_pickup_collision_sound(
        [0.0, 0.0, 3.0],
        8.5,
        1.0,
        0.0,
        &f.players,
        &mut f.server,
        1.2,
    );
    let rpcs = f.rpcs(1, index, 1.2);
    assert_eq!(rpcs.len(), 1);
    let mut reader = NetworkReader::new(&rpcs[0]);
    assert_eq!(RelativePosition::read(&mut reader).unwrap().z, 768);
    assert_eq!(reader.remaining(), 0);
}

#[test]
fn motor_steps_and_pickup_contacts_send_ripples_in_the_gameplay_tick() {
    let Some(mut f) = fixture() else { return };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world");
    let items = root.join("items.json");
    let colliders = root.join("colliders.json");
    if !items.exists() || !colliders.exists() {
        return;
    }
    let items = std::fs::read_to_string(items).unwrap();
    let mut colliders = sl_physics::data::ColliderFile::load(&colliders).unwrap();
    let floor_layer = colliders
        .layers
        .iter()
        .position(|name| name == "Default")
        .unwrap();
    let floor = "test:ripple-floor";
    colliders.prefabs.insert(
        floor.into(),
        vec![
            serde_json::from_value(serde_json::json!({
                "layer": floor_layer, "matrix": [1,0,0,0,0,1,0,0,0,0,1,0], "path": "floor",
                "shape": "box", "center": [0.0, -0.5, 0.0], "size": [30.0, 1.0, 30.0],
            }))
            .unwrap(),
        ],
    );
    let rotation = sl_game::geometry::yaw_rotation(0.0);
    let mut builder = sl_physics::data::WorldBuilder::new(&colliders);
    assert!(
        builder
            .add_prefab(floor, [0.0; 3], rotation, 0, |_| 0)
            .unwrap()
    );
    f.session
        .set_physics(builder.build_with_dynamics().unwrap(), &f.world);
    f.session
        .set_inventories(Inventories::new(ItemData::parse(&items).unwrap()));
    let grounded_y = |role| {
        sl_game::spawnpoints::base_role(&f.roles, i32::from(role))
            .and_then(|r| r.movement.as_ref())
            .map(|m| m.height * 0.5)
            .unwrap()
    };
    let class_d_y = grounded_y(role::CLASS_D);
    assert!(
        f.session
            .teleport(1, [0.0, grounded_y(role::SCP_939), 0.0], &mut f.server, 0.6,)
    );
    assert!(
        f.session
            .teleport(2, [0.0, class_d_y, 1.0], &mut f.server, 0.6)
    );
    f.update(1.0);
    let footsteps = ripple_index(".FootstepRippleTrigger");
    let pickups = ripple_index(".PickupRippleTrigger");
    let _ = f.messages(1.0);

    let mut walking_ripples = Vec::new();
    for frame in 1..=36 {
        let now = 1.0 + f64::from(frame) / 60.0;
        let mut writer = NetworkWriter::new();
        SyncData {
            movement_state: state::WALKING,
            position: Some(f.session.waypoints.relative([
                0.0,
                class_d_y,
                1.0 + frame as f32 * 0.06,
            ])),
            rotation: None,
            custom: false,
        }
        .write(&mut writer);
        assert!(f.session.on_fpc_from_client(2, writer.as_bytes()));
        f.update(now);
        walking_ripples.extend(f.rpcs(1, footsteps, now));
    }
    assert!(
        !walking_ripples.is_empty(),
        "regenerate roles.json and check the walk cycle"
    );
    assert!(walking_ripples.len() < 4, "steps must follow phase markers");
    for payload in walking_ripples {
        let mut reader = NetworkReader::new(&payload);
        assert_eq!(
            read_player_id(&mut reader).unwrap(),
            f.players.get(2).unwrap().player_id
        );
        assert!(RelativePosition::read(&mut reader).unwrap().z > 256);
        // AnimatedCharacterModel.FootstepLoudness.Civilian.
        assert_eq!(reader.read_u8().unwrap(), 8);
    }

    let raw: serde_json::Value = serde_json::from_str(&items).unwrap();
    let ball = raw["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["item_type"].as_i64() == Some(i64::from(item::SCP018)))
        .unwrap();
    let asset = ball["pickup"]["asset_id"].as_u64().unwrap() as u32;
    let weight = ball["fields"]["_weight"].as_f64().map(|value| value as f32);
    f.session
        .add_pickup_template(item::SCP018, f.templates.prefabs[&asset].clone(), weight);
    let net_id = f
        .session
        .place_pickup(
            &sl_mapgen::pickups::SpawnedPickup {
                item_type: item::SCP018,
                position: [6.0, 2.0, 0.0],
                rotation,
                weight,
                locked: false,
                source: sl_mapgen::pickups::PickupSource::Spawnpoint("ripple floor".into()),
                deferred: None,
            },
            &mut f.world,
            &mut f.server,
            1.6,
        )
        .unwrap();
    for frame in 1..=60 {
        let now = 1.6 + f64::from(frame) / 60.0;
        f.update(now);
        let ripples = f.rpcs(1, pickups, now);
        if !ripples.is_empty() {
            assert!(
                f.session
                    .physics_events()
                    .pickup_contacts()
                    .iter()
                    .any(|e| e.contact.net_id == net_id)
            );
            // Six metres exceeds the four-metre default. The impact needs its exported range.
            assert_eq!(ripples.len(), 1);
            return;
        }
    }
    panic!("expected a ripple from the ball hitting the floor; regenerate items.json");
}

#[test]
fn late_spectator_receives_ripples_only_while_watching_scp939() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 0);
    f.update(1.0);
    f.server.on_connected(3, 1.1);
    f.players
        .on_add_player(&mut f.world, &mut f.server, 3, 1.1)
        .unwrap()
        .unwrap();
    f.session.on_player_added(3);
    f.ready.push((3, "ID_Offline_3".into()));
    f.session.set_role(
        3,
        role::SPECTATOR,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.2,
        &mut f.rng,
    );
    f.update(1.3);
    let mut target = NetworkWriter::new();
    target.write_u32(f.players.get(1).unwrap().net_id);
    assert!(
        f.session
            .on_spectated_net_id(3, target.as_bytes(), &f.players, &mut f.server, 1.4)
    );
    let _ = f.messages(1.4);
    let index = ripple_index(".FootstepRippleTrigger");
    f.session
        .on_player_footstep_sound(2, 8.0, &f.players, &mut f.server, 1.5);
    let messages = f.messages(1.5);
    let mut recipients: Vec<_> = messages
        .iter()
        .filter_map(|(conn, bytes)| {
            let (id, payload) = unpack(bytes).ok()?;
            if id != message_id(SUBROUTINE_MESSAGE) {
                return None;
            }
            let msg = SubroutineMessage::read(&mut NetworkReader::new(payload)).ok()?;
            (msg.index == index).then_some(*conn)
        })
        .collect();
    recipients.sort_unstable();
    assert_eq!(recipients, vec![1, 3]);
    f.session.set_role(
        1,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        2.0,
        &mut f.rng,
    );
    let _ = f.messages(2.0);
    f.session
        .on_player_footstep_sound(2, 8.0, &f.players, &mut f.server, 2.1);
    assert!(f.rpcs(3, index, 2.1).is_empty());
}

#[test]
fn recording_requires_consent_and_revocation_reaches_only_the_recorder() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.update(1.0);
    let _ = f.messages(1.0);
    let recorder = ripple_index(".MimicryRecorder");
    let victim_id = f.players.get(2).unwrap().player_id;
    for now in [1.1, 1.9, 2.7] {
        f.command(
            1,
            f.params.claw,
            &claw_payload(0.0, &[(victim_id, 1.0)]),
            now,
        );
    }
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
    assert!(f.rpcs(1, recorder, 2.7).is_empty());

    f.session.set_role(
        2,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        3.0,
        &mut f.rng,
    );
    place(&mut f.session, 2, 1.0, 32768);
    f.update(3.1);
    assert!(f.session.on_vc_privacy(2, &[7], &f.players));
    let _ = f.messages(3.1);
    for now in [3.6, 4.4, 5.2] {
        f.command(
            1,
            f.params.claw,
            &claw_payload(0.0, &[(victim_id, 1.0)]),
            now,
        );
    }
    let grant = f.rpcs(1, recorder, 5.2);
    assert_eq!(grant.len(), 1);
    let mut reader = NetworkReader::new(&grant[0]);
    assert!(!reader.read_bool().unwrap());
    assert_eq!(read_player_id(&mut reader).unwrap(), victim_id);
    assert_eq!(reader.remaining(), 0);
    let mut payload = NetworkWriter::new();
    write_player_id(&mut payload, victim_id);
    f.command(1, recorder, payload.as_bytes(), 5.3);
    let confirmation = f.rpcs(2, recorder, 5.3);
    assert_eq!(confirmation.len(), 1);
    assert!(f.session.on_vc_privacy(2, &[0], &f.players));
    f.update(5.4);
    let revoked = f.rpcs(1, recorder, 5.4);
    assert_eq!(revoked.len(), 1);
    let mut reader = NetworkReader::new(&revoked[0]);
    assert!(reader.read_bool().unwrap());
    assert_eq!(read_player_id(&mut reader).unwrap(), victim_id);
    assert_eq!(reader.remaining(), 0);
}

#[test]
fn mimic_point_is_replayed_to_late_join_and_removed_at_max_distance() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    f.update(1.0);
    let _ = f.messages(1.0);
    let index = ripple_index(".MimicPointController");
    f.command(1, index, &[], 1.1);
    let placed = f.rpcs(1, index, 1.1);
    assert_eq!(placed.len(), 1);
    let mut reader = NetworkReader::new(&placed[0]);
    assert_eq!(reader.read_u8().unwrap(), 25);
    let point = RelativePosition::read(&mut reader).unwrap();
    assert_eq!(reader.remaining(), 0);

    f.server.on_connected(3, 1.2);
    f.players
        .on_add_player(&mut f.world, &mut f.server, 3, 1.2)
        .unwrap()
        .unwrap();
    f.session.on_player_added(3);
    f.ready.push((3, "ID_Offline_3".into()));
    f.update(1.3);
    let replay = f.rpcs(3, index, 1.3);
    assert_eq!(replay.len(), 1);
    let mut reader = NetworkReader::new(&replay[0]);
    assert_eq!(reader.read_u8().unwrap(), 25);
    assert_eq!(RelativePosition::read(&mut reader).unwrap(), point);
    assert_eq!(reader.remaining(), 0);

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/roles.json");
    let roles: Vec<HumanRoleData> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let max = roles
        .iter()
        .find(|r| r.role == i32::from(role::SCP_939))
        .unwrap()
        .subroutines
        .iter()
        .find(|s| s.script.ends_with(".MimicPointController"))
        .unwrap()
        .fields["<MaxDistance>k__BackingField"]
        .as_f64()
        .expect("regenerate roles.json with Mimic Point distance") as f32;
    place(&mut f.session, 1, max, 0);
    f.update(2.0);
    let removed = f.rpcs(1, index, 2.0);
    assert_eq!(removed, vec![vec![27]]);
}

fn claw_payload(z: f32, targets: &[(i32, f32)]) -> Vec<u8> {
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

#[test]
fn claw_damages_and_kills() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.update(1.0);
    let victim_id = f.players.get(2).unwrap().player_id;
    f.command(
        1,
        f.params.claw,
        &claw_payload(0.0, &[(victim_id, 1.0)]),
        1.1,
    );
    let hp = f.session.health(2).unwrap();
    assert!(hp.health < 100.0, "the claw landed: {}", hp.health);
    // The claw cooldown is 0.72 s; after it, two more claws kill (40 x3 > 100).
    f.command(
        1,
        f.params.claw,
        &claw_payload(0.0, &[(victim_id, 1.0)]),
        1.9,
    );
    f.command(
        1,
        f.params.claw,
        &claw_payload(0.0, &[(victim_id, 1.0)]),
        2.7,
    );
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
}

#[test]
fn grounded_focus_jump_starts_lunge_before_following_fast_client_positions() {
    let Some(mut f) = fixture() else {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "missing SCP-939 fixtures"
        );
        return;
    };
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/colliders.json");
    assert!(
        path.exists(),
        "SCP-939 motor regression requires colliders.json"
    );
    let mut colliders = sl_physics::data::ColliderFile::load(&path).unwrap();
    let layer = colliders
        .layers
        .iter()
        .position(|name| name == "Default")
        .unwrap();
    colliders.prefabs.insert(
        "test:lunge-floor".into(),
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
                "test:lunge-floor",
                [0.0; 3],
                sl_game::geometry::yaw_rotation(0.0),
                0,
                |_| 0
            )
            .unwrap()
    );
    f.session
        .set_physics(builder.build_with_dynamics().unwrap(), &f.world);
    let y = sl_game::spawnpoints::base_role(&f.roles, i32::from(role::SCP_939))
        .unwrap()
        .movement
        .as_ref()
        .unwrap()
        .height
        * 0.5;
    assert!(f.session.teleport(1, [0.0, y, 0.0], &mut f.server, 0.6));
    f.update(1.0);
    let mut hold = NetworkWriter::new();
    hold.write_bool(true);
    f.command(1, f.params.focus_key, hold.as_bytes(), 1.01);
    for frame in 1..=180 {
        f.update(1.0 + f64::from(frame) / 60.0);
    }
    let _ = f.messages(4.0);
    let mut packet = NetworkWriter::new();
    SyncData {
        movement_state: state::WALKING,
        position: Some(f.session.waypoints.relative([0.0, y, 0.0])),
        rotation: None,
        custom: true,
    }
    .write(&mut packet);
    assert!(f.session.on_fpc_from_client(1, packet.as_bytes()));
    f.update(4.0 + 1.0 / 60.0);
    let actions = f.rpcs(1, f.params.lunge, 4.0 + 1.0 / 60.0);
    assert!(
        !actions.is_empty(),
        "grounded focus jump must announce the lunge"
    );
    let jumped = f.session.role(1).unwrap().position;
    let mut follow = NetworkWriter::new();
    SyncData {
        movement_state: state::WALKING,
        position: Some(f.session.waypoints.relative([
            jumped[0],
            jumped[1] + 0.04,
            jumped[2] + 0.20,
        ])),
        rotation: None,
        custom: false,
    }
    .write(&mut follow);
    assert!(f.session.on_fpc_from_client(1, follow.as_bytes()));
    f.update(4.0 + 2.0 / 60.0);
    let moved = f.session.role(1).unwrap().position;
    assert!(
        moved[2] > jumped[2] + 0.05,
        "lunge must follow the claimed forward move: {jumped:?} -> {moved:?}"
    );
}

#[test]
fn focus_enables_the_lunge_and_the_lunge_kills() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 0.5, 32768);
    f.update(1.0);
    // Hold the focus key (Ctrl).
    let mut hold = NetworkWriter::new();
    hold.write_bool(true);
    f.command(1, f.params.focus_key, hold.as_bytes(), 1.1);
    // The focus reaches full after 2 s (transition 0.5/s).
    let mut now = 1.1;
    for _ in 0..30 {
        now += 0.1;
        f.update(now);
    }
    // The lunge: the first message triggers it, the second carries the target.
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
    write_player_id(&mut payload, victim_id);
    RelativePosition {
        waypoint: 32,
        x: 0,
        y: 0,
        z: 128,
        out_of_range: false,
    }
    .write(&mut payload);
    f.command(1, f.params.lunge, payload.as_bytes(), now + 0.1);
    // The lunge deals 120 damage: the Class-D (100 HP) dies.
    assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
}

#[test]
fn focus_enables_and_disables_soundtrack_mute() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    f.update(1.0);
    let script = "CustomPlayerEffects.SoundtrackMute";
    assert_eq!(f.session.effect_intensity_for_test(1, script), 0);
    let mut hold = NetworkWriter::new();
    hold.write_bool(true);
    f.command(1, f.params.focus_key, hold.as_bytes(), 1.1);
    f.update(1.2);
    assert_eq!(
        f.session.effect_intensity_for_test(1, script),
        1,
        "an engaged focus mutes the soundtrack"
    );
    let mut release = NetworkWriter::new();
    release.write_bool(false);
    f.command(1, f.params.focus_key, release.as_bytes(), 1.3);
    f.update(1.4);
    assert_eq!(f.session.effect_intensity_for_test(1, script), 0);
}

#[test]
fn cloud_amnesias_a_player_inside() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.update(1.0);
    // Deploy the cloud (hold F).
    let mut hold = NetworkWriter::new();
    hold.write_bool(true);
    f.command(1, f.params.cloud, hold.as_bytes(), 1.1);
    // Hold for 2 s, then release.
    let mut now = 1.1;
    for _ in 0..20 {
        now += 0.1;
        f.update(now);
    }
    let mut release = NetworkWriter::new();
    release.write_bool(false);
    f.command(1, f.params.cloud, release.as_bytes(), now + 0.1);
    // Scp939AmnesticCloudInstance.ServerUpdateSpawning places it on its next frame; the Class-D
    // inside then gets AmnesiaVision.
    f.update(now + 0.2);
    f.update(now + 0.3);
    assert!(
        f.session.effect_intensity(2, "AmnesiaVision") > 0,
        "amnesia"
    );
}

#[test]
fn a_second_failed_cloud_does_not_orphan_the_first_network_identity() {
    use sl_game::scp939::cloud_state;

    let Some(mut f) = fixture() else { return };
    let Some(asset) = f.session.scp939_cloud_asset_for_test() else {
        return;
    };
    let mut held = NetworkWriter::new();
    held.write_bool(true);
    let mut released = NetworkWriter::new();
    released.write_bool(false);
    f.command(1, f.params.cloud, held.as_bytes(), 1.0);
    f.command(1, f.params.cloud, released.as_bytes(), 1.1);
    f.update(1.2);
    assert_eq!(cloud_sync_vars(&f).unwrap().1, cloud_state::DESTROYED);
    let old = f
        .world
        .objects()
        .find(|(_, obj)| obj.asset_id == asset)
        .unwrap()
        .0;

    let next = 1.3 + f.params.cloud_failed_cooldown;
    assert!(next < 1.2 + f64::from(f.params.cloud_destroy_time));
    f.command(1, f.params.cloud, held.as_bytes(), next);
    assert_eq!(
        f.world
            .objects()
            .filter(|(_, obj)| obj.asset_id == asset)
            .count(),
        2
    );
    f.session.set_role(
        1,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        next + 0.1,
        &mut f.rng,
    );
    f.update(next + 0.2);
    assert!(
        f.world.get(old).is_some(),
        "the previous fade was cut short"
    );
    f.update(next + 1.0 + f64::from(f.params.cloud_destroy_time));
    assert_eq!(
        f.world
            .objects()
            .filter(|(_, obj)| obj.asset_id == asset)
            .count(),
        0
    );
}

#[test]
fn damaging_the_cloud_owner_clears_the_attackers_amnesia() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.update(1.0);
    let mut hold = NetworkWriter::new();
    hold.write_bool(true);
    f.command(1, f.params.cloud, hold.as_bytes(), 1.1);
    let mut now = 1.1;
    for _ in 0..20 {
        now += 0.1;
        f.update(now);
    }
    let mut release = NetworkWriter::new();
    release.write_bool(false);
    f.command(1, f.params.cloud, release.as_bytes(), now + 0.1);
    f.update(now + 0.2);
    f.update(now + 0.3);
    assert!(
        f.session.effect_intensity(2, "AmnesiaVision") > 0,
        "the cloud amnesiaed the attacker before the hit"
    );

    // `Scp939AmnesticCloudInstance.OnAnyPlayerDamaged`: the attacker is inside the cloud and
    // damages the cloud's owner, so only that attacker's AmnesiaVision is disabled.
    let attacker = sl_game::damage::Attacker {
        net_id: f.players.get(2).unwrap().net_id,
        player_id: f.players.get(2).unwrap().player_id,
        nickname: "Victim".into(),
        role: role::CLASS_D,
        unit_name_id: 0,
    };
    let handler = sl_game::damage::DamageHandler::scp049(
        attacker,
        10.0,
        sl_game::damage::scp049_attack::CARDIAC_ARREST,
    );
    f.session.deal_damage(
        1,
        handler,
        Some(2),
        &f.players,
        &mut f.world,
        &mut f.server,
        now + 0.4,
    );
    assert_eq!(
        f.session.effect_intensity(2, "AmnesiaVision"),
        0,
        "the attacker's amnesia was cleared by the hit"
    );
}

#[test]
fn cloud_places_itself_at_the_max_hold_and_syncs_the_normalized_hold_byte() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    f.update(1.0);
    let mut hold = NetworkWriter::new();
    hold.write_bool(true);
    f.command(1, f.params.cloud, hold.as_bytes(), 1.1);
    // Hold past _maxHoldTime (3.2 s) without releasing.
    let mut now = 1.1;
    for _ in 0..40 {
        now += 0.1;
        f.update(now);
    }
    // The hazard object exists and its first SyncVar is the normalized hold byte the instance
    // writes: RoundToInt(Clamp01(hold / 3.2) * 255) = 255 at the max hold.
    let sync = cloud_sync_vars(&f);
    let (hold_byte, state) = sync.expect("the cloud hazard was spawned");
    assert_eq!(hold_byte, 255, "held to the max: 255/255");
    assert_eq!(state, sl_game::scp939::cloud_state::CREATED, "placed");
}

/// The first two SyncVars (_syncHoldTime, _syncState) of the spawned cloud hazard object.
fn cloud_sync_vars(f: &Fixture) -> Option<(u8, u8)> {
    // The hazard prefab's asset id; the world object carries it without its template.
    let asset = f.session.scp939_cloud_asset_for_test()?;
    for (_, object) in f.world.objects() {
        if object.asset_id != asset {
            continue;
        }
        let state = object.components.first()?.state();
        let hold = *state.sync_vars.get(0).first()?;
        let cloud_state = *state.sync_vars.get(1).first()?;
        return Some((hold, cloud_state));
    }
    None
}

#[test]
fn cloud_refused_while_focused() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    f.update(1.0);
    let mut hold = NetworkWriter::new();
    hold.write_bool(true);
    f.command(1, f.params.focus_key, hold.as_bytes(), 1.1);
    let mut now = 1.1;
    for _ in 0..10 {
        now += 0.1;
        f.update(now);
    }
    // The cloud is refused while the focus is active.
    let mut cloud = NetworkWriter::new();
    cloud.write_bool(true);
    f.command(1, f.params.cloud, cloud.as_bytes(), now + 0.1);
    let rpcs = f.rpcs(1, f.params.cloud, now + 0.1);
    assert!(rpcs.is_empty(), "the cloud is refused while focused");
}

#[test]
fn changing_the_role_resets_scp939() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    f.update(1.0);
    // Drain the queued SCP-939 RPCs so only post-change traffic is checked.
    let _ = f.messages(1.5);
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
    let rpcs = f.rpcs(1, f.params.focus, 3.0);
    assert!(rpcs.is_empty());
}

#[test]
fn damaged_effect_is_absent_on_a_shield_only_hit() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 5.0, 0);
    f.update(1.0);
    // The SCP-939 starts with a full hume shield. A 40-damage hit is absorbed entirely by the
    // shield; in 14.2.9 this fired Scp939DamagedEffect, which 15.0 removed from the role.
    let before = f.session.health(1).unwrap();
    assert!(before.hume_shield > 0.0, "the shield starts full");
    let attacker = sl_game::damage::Attacker {
        net_id: f.players.get(2).unwrap().net_id,
        player_id: f.players.get(2).unwrap().player_id,
        nickname: "Victim".into(),
        role: role::CLASS_D,
        unit_name_id: 0,
    };
    let handler = sl_game::damage::DamageHandler::scp939(
        attacker,
        40.0,
        sl_game::damage::scp939_damage::CLAW,
        sl_game::waypoints::RelativePosition::NONE,
    );
    f.session.deal_damage(
        1,
        handler,
        Some(2),
        &f.players,
        &mut f.world,
        &mut f.server,
        4.0,
    );
    let after = f.session.health(1).unwrap();
    assert!(
        (after.health - before.health).abs() < 1e-3,
        "the shield absorbed the hit"
    );
    assert!(after.hume_shield < before.hume_shield);
    // 15.0 removed `Scp939DamagedEffect` from the role (no such subroutine in
    // roles.json), so no damaged-effect RPC exists anymore.
    assert_eq!(
        f.params.damaged, 0,
        "15.0 has no Scp939DamagedEffect subroutine"
    );
    let rpcs = f.rpcs(1, f.params.damaged, 4.0);
    assert!(rpcs.is_empty(), "no damaged RPC in 15.0: {rpcs:?}");
}

#[test]
fn forced_scp939_role_sends_a_positive_hume_shield_max() {
    let Some(mut f) = fixture() else { return };
    // forceclass path: set_role with a fresh SCP-939, then the deferred stat sync. With the real
    // extracted curve the role must report its actual HsMax.
    f.session.set_role(
        1,
        role::SCP_939,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0,
        &mut f.rng,
    );
    f.update(1.5);
    let max = hume_max_bytes(&mut f, 1, 1.5);
    assert!(
        f32::from_le_bytes(max.unwrap()) > 0.0,
        "the forced SCP-939 hume shield max must be the real curve value"
    );
}

#[test]
fn forced_scp939_role_never_sends_the_hume_shield_sentinel() {
    let Some(mut f) = fixture() else { return };
    // Agent #13's data state: the SCP-939 shield curve unavailable (the old raw-m_Curve
    // roles.json), so the role reports no computed shield. A role with a hume shield controller
    // must still never send f32::MIN, which the client renders as a broken bar.
    f.session.break_hume_curve_for_test(role::SCP_939);
    f.session.set_role(
        1,
        role::SCP_939,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0,
        &mut f.rng,
    );
    f.update(1.5);
    let max = hume_max_bytes(&mut f, 1, 1.5).expect("the role change sent the HumeShieldStat max");
    assert_ne!(
        max,
        f32::MIN.to_le_bytes(),
        "the forced SCP-939 hume shield max leaked the f32::MIN sentinel"
    );
    assert!(f32::from_le_bytes(max) >= 0.0);
}

/// The HumeShieldStat max (sync id 4, max = true) the server sent for `conn`.
fn hume_max_bytes(f: &mut Fixture, conn: ConnectionId, now: f64) -> Option<[u8; 4]> {
    let net_id = f.players.get(conn).unwrap().net_id;
    for (_, m) in f.messages(now) {
        let (id, payload) = unpack(&m).unwrap();
        if id != message_id(STAT_MESSAGE) || payload.len() < 10 {
            continue;
        }
        let mut r = NetworkReader::new(payload);
        if r.read_u32().unwrap() != net_id {
            continue;
        }
        if r.read_u8().unwrap() != 4 || r.read_u8().unwrap() != 1 {
            continue;
        }
        return Some(payload[6..10].try_into().unwrap());
    }
    None
}

#[test]
fn focus_rpc_carries_the_owners_waypoint() {
    let Some(mut f) = fixture() else { return };
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 5.0, 0);
    f.update(1.0);
    // Hold the focus key so the focus RPC reports a target.
    let mut hold = NetworkWriter::new();
    hold.write_bool(true);
    f.command(1, f.params.focus_key, hold.as_bytes(), 1.1);
    let mut now = 1.1;
    let mut saw_focus = false;
    for _ in 0..30 {
        now += 0.1;
        f.update(now);
        for payload in f.rpcs(1, f.params.focus, now) {
            let mut r = NetworkReader::new(&payload);
            let num = r.read_i16().unwrap();
            let waypoint = r.read_u8().unwrap();
            if num > 0 {
                // The waypoint must be the owner's real one (32 for the first net-id waypoint),
                // not the placeholder 0 that would desync the client's frozen rotation.
                assert_eq!(waypoint, 32, "the focus RPC carries the owner's waypoint");
                saw_focus = true;
            }
        }
    }
    assert!(saw_focus, "the focus reached a target state");
}
