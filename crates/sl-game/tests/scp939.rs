//! SCP-939 against a Class-D: the claw damages, the focus slows and enables the lunge, the lunge
//! kills, the amnestic cloud amnesias a player inside, and the damaged effect fires. Needs the
//! extracted data (skipped otherwise).

mod fixture_guard;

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
    let root = std::env::var_os("SLRUSTED_TEST_DATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data"));
    let paths = [
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
        root.join("world/mapgen.json"),
        root.join("world/roles.json"),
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
    let Some(params) = Scp939Params::from_roles(&roles) else {
        fixture_guard::missing("roles.json predates the SCP-939 cloud instance");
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

#[test]
fn normal_mimic_point_removal_replays_only_to_the_fresh_ready_hub() {
    let Some(mut f) = fixture() else {
        return;
    };
    let data = sl_game::spawnpoints::base_role(&f.roles, i32::from(role::SCP_939)).unwrap();
    let index = (data
        .subroutines
        .iter()
        .position(|s| s.script.ends_with(".MimicPointController"))
        .unwrap()
        + 1) as u8;
    let add_ready = |f: &mut Fixture, conn, now| {
        f.server.on_connected(conn, now);
        let handle = f
            .players
            .on_add_player(&mut f.world, &mut f.server, conn, now)
            .unwrap()
            .unwrap();
        assert!(f.server.is_ready(conn));
        f.session.on_player_added(conn);
        let _ = f
            .session
            .on_ready_client(conn, &f.players, &mut f.world, &mut f.server, now);
        f.ready.push((conn, format!("ID_Offline_{conn}")));
        handle
    };
    let deliveries = |f: &mut Fixture, now| {
        f.messages(now)
            .into_iter()
            .filter_map(|(conn, packet)| {
                let (id, body) = unpack(&packet).unwrap();
                if id != message_id(SUBROUTINE_MESSAGE) {
                    return None;
                }
                let msg = SubroutineMessage::read(&mut NetworkReader::new(body)).unwrap();
                (msg.index == index).then_some((conn, msg.target, msg.role, msg.payload))
            })
            .collect::<Vec<_>>()
    };

    let original = f.players.get(1).unwrap();
    assert!(f.server.is_ready(1) && f.server.is_ready(2));
    place(&mut f.session, 1, 0.0, 0);
    f.update(1.0);
    let _ = deliveries(&mut f, 1.0);
    f.command(1, index, &[], 1.1);
    let placed = f.rpcs(1, index, 1.1);
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0][0], 25);
    f.command(1, index, &[], 1.4);
    assert_eq!(f.rpcs(1, index, 1.4), [vec![26]]);

    // Exactly one replay of the one-byte inactive state, with no position.
    let _ = add_ready(&mut f, 3, 1.5);
    f.update(1.6);
    assert_eq!(
        deliveries(&mut f, 1.6),
        [(3, original.player_id, role::SCP_939, vec![26])]
    );

    // A replacement owner reusing a connection id must not inherit removal history.
    f.session.on_disconnected(1, Some(original.net_id));
    f.players
        .on_disconnected(&mut f.world, &mut f.server, 1, 1.7);
    f.server.on_disconnected(1);
    f.ready.retain(|(conn, _)| *conn != 1);
    let replacement = add_ready(&mut f, 1, 1.8);
    assert_ne!(replacement.net_id, original.net_id);
    f.session.set_role(
        1,
        role::SCP_939,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.8,
        &mut f.rng,
    );
    let _ = add_ready(&mut f, 4, 1.9);
    f.update(2.0);
    assert!(deliveries(&mut f, 2.0).is_empty());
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

/// A living dummy is a gameplay target exactly like a connected Class-D,
/// not a transport recipient. Move the normal human out of the way in the
/// dummy variant and use the same actual extracted role data in both cases.
fn melee_target(f: &mut Fixture, dummy: bool, now: f64) -> ConnectionId {
    if !dummy {
        return 2;
    }
    f.session.set_role(
        2,
        role::SPECTATOR,
        &f.players,
        &mut f.world,
        &mut f.server,
        now,
        &mut f.rng,
    );
    let (conn, _) = f
        .players
        .spawn_dummy(&mut f.world, &mut f.server, "Dummy", now)
        .unwrap();
    f.session.on_player_added(conn);
    f.session.set_role(
        conn,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        now,
        &mut f.rng,
    );
    assert!(f.players.is_dummy(conn) && !f.players.is_dummy(1));
    conn
}

#[test]
fn claw_contacts_normal_and_dummy_after_entering_hearing_range() {
    for dummy in [false, true] {
        let Some(mut f) = fixture() else { return };
        f.world.on_ready(&mut f.server, 1, 0.6);
        f.world.on_ready(&mut f.server, 2, 0.6);
        let target = melee_target(&mut f, dummy, 0.7);
        assert!(f.session.teleport(1, [0.0, 0.0, 0.0], &mut f.server, 0.8));
        assert!(
            f.session
                .teleport(target, [0.0, 0.0, 12.0], &mut f.server, 0.8)
        );
        let target_id = f.players.get(target).unwrap().player_id;
        let has_position = |f: &mut Fixture, now| {
            f.messages(now)
                .into_iter()
                .filter(|(conn, _)| *conn == 1)
                .any(|(_, bytes)| {
                    let (id, payload) = unpack(&bytes).unwrap();
                    if id != message_id(sl_game::fpc::FPC_POSITION) {
                        return false;
                    }
                    let mut reader = NetworkReader::new(payload);
                    let count = reader.read_u16().unwrap();
                    let mut found = false;
                    for _ in 0..count {
                        let id = read_player_id(&mut reader).unwrap();
                        let data = SyncData::read(&mut reader).unwrap();
                        found |= id == target_id && data.position.is_some();
                    }
                    found
                })
        };
        // Flush initial role setup. After approach the position must be refreshed
        // normally, and the same target must accept an ordinary claw.
        f.update(1.0);
        let _ = has_position(&mut f, 1.0);
        assert!(
            f.session
                .teleport(target, [0.0, 0.0, 1.0], &mut f.server, 1.1)
        );
        f.update(1.2);
        assert!(
            has_position(&mut f, 1.2),
            "near target position: dummy={dummy}"
        );
        let before = f.session.health(target).unwrap().health;
        f.command(
            1,
            f.params.claw,
            &claw_payload(0.0, &[(target_id, 1.0)]),
            1.4,
        );
        assert_eq!(
            f.session.health(target).unwrap().health,
            before - 40.0,
            "ordinary claw: dummy={dummy}"
        );
    }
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

fn lunge_floor(f: &mut Fixture) -> f32 {
    lunge_floor_with_secondary_wall(f, false)
}

fn lunge_floor_with_secondary_wall(f: &mut Fixture, secondary_wall: bool) -> f32 {
    let path = std::env::var_os("SLRUSTED_TEST_DATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data"))
        .join("world/colliders.json");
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
    if secondary_wall {
        colliders.prefabs.get_mut("test:lunge-floor").unwrap().push(
            serde_json::from_value(serde_json::json!({
                "layer": layer, "matrix": [1,0,0,0,0,1,0,0,0,0,1,0], "path": "secondary_wall",
                "shape": "box", "center": [0.8, 1.5, 0.6], "size": [0.1, 3.0, 2.0]
            }))
            .unwrap(),
        );
    }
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
    y
}

fn focus_jump(f: &mut Fixture, y: f32) -> f64 {
    focus_jump_at_cadence(f, y, &[1.0 / 60.0], 3.0)
}

fn focus_jump_at_cadence(f: &mut Fixture, y: f32, cadence: &[f64], hold_seconds: f64) -> f64 {
    assert!(f.session.teleport(1, [0.0, y, 0.0], &mut f.server, 0.9));
    f.update(1.0);
    // Spawn yaw is map-authored, not necessarily the direction of the test lane.
    // Aim down +Z before locking focus, exactly as a stock player would.
    let mut look = NetworkWriter::new();
    SyncData {
        movement_state: state::WALKING,
        position: None,
        rotation: Some((0, 32768)),
        custom: false,
    }
    .write(&mut look);
    assert!(f.session.on_fpc_from_client(1, look.as_bytes()));
    let yaw = f.session.view_yaw(1, 0.0);
    assert!(
        yaw.abs() < 0.01 || (yaw - 360.0).abs() < 0.01,
        "look down the lunge lane: {yaw}"
    );
    let mut hold = NetworkWriter::new();
    hold.write_bool(true);
    f.command(1, f.params.focus_key, hold.as_bytes(), 1.0);
    let mut now = 1.0;
    let mut frame = 0;
    let end = now + hold_seconds;
    while now < end {
        now = (now + cadence[frame % cadence.len()]).min(end);
        f.update(now);
        frame += 1;
    }
    let _ = f.messages(now);
    let mut packet = NetworkWriter::new();
    SyncData {
        movement_state: state::WALKING,
        position: Some(f.session.waypoints.relative([0.0, y, 0.0])),
        rotation: None,
        custom: true,
    }
    .write(&mut packet);
    assert!(f.session.on_fpc_from_client(1, packet.as_bytes()));
    now += cadence[frame % cadence.len()];
    frame += 1;
    f.update(now);
    assert!(
        !f.session.fpc_state(1).unwrap().grounded,
        "focus jump must take off on the first owner frame: {cadence:?}"
    );
    // Mirror batches state RPCs separately from owner simulation. At 120 Hz
    // the already-triggered jump can precede the next network batch.
    let mut actions = f.rpcs(1, f.params.lunge, now);
    let deadline = now + 0.1;
    while !actions
        .iter()
        .any(|a| a.as_slice() == [sl_game::scp939::lunge_state::TRIGGERED])
        && now < deadline
    {
        now += cadence[frame % cadence.len()];
        frame += 1;
        f.update(now);
        actions.extend(f.rpcs(1, f.params.lunge, now));
    }
    assert!(
        actions
            .iter()
            .any(|a| a.as_slice() == [sl_game::scp939::lunge_state::TRIGGERED]),
        "grounded focus jump must announce the lunge: {cadence:?}, {actions:?}"
    );
    now
}

#[test]
fn focus_reaches_lunge_readiness_on_every_owner_frame_cadence() {
    for cadence in [
        vec![1.0 / 60.0],
        vec![1.0 / 120.0],
        vec![0.004, 0.012, 0.007, 0.021],
    ] {
        let Some(mut f) = fixture() else { return };
        let y = lunge_floor(&mut f);
        let now = focus_jump_at_cadence(&mut f, y, &cadence, 2.2);
        assert!(
            now < 3.35,
            "two-second focus plus bounded network batch should not stretch with network cadence: {cadence:?}"
        );
        assert!(
            !f.session.fpc_state(1).unwrap().grounded,
            "actual lunge takes off at {cadence:?}"
        );
    }
}

/// Repeated ordinary jumps on one uninterrupted role generation. The local
/// client model uses the authored pitch curves and stock flat-floor gravity;
/// it never reads the authoritative pose to steer itself during a flight.
#[test]
fn same_scp939_repeats_focus_takeoff_landing_and_release_at_three_cadences() {
    use sl_game::scp939::lunge_state::{LAND_REGULAR, NONE, TRIGGERED};

    let mut f = fixture().expect("admitted SCP-939 gameplay fixture");
    let y = lunge_floor(&mut f);
    assert!(f.session.teleport(1, [0.0, y, 0.0], &mut f.server, 0.8));
    let target_y = sl_game::spawnpoints::base_role(&f.roles, i32::from(role::CLASS_D))
        .unwrap()
        .movement
        .as_ref()
        .unwrap()
        .height
        * 0.5;
    assert!(
        f.session
            .teleport(2, [10.0, target_y, 0.0], &mut f.server, 0.9)
    );
    let mut now = 1.0;
    f.update(now);
    let _ = f.messages(now);
    let life = f.players.get(1).unwrap().player_id;
    let jump_speed = sl_mapgen::curve::AnimationCurve::new(&f.params.jump_speed_over_pitch)
        .unwrap()
        .evaluate(0.0);
    let forward_speed = sl_mapgen::curve::AnimationCurve::new(&f.params.forward_speed_over_pitch)
        .unwrap()
        .evaluate(0.0);
    let gravity = sl_game::motor::GRAVITY;
    let override_id =
        message_id("PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage");

    // Drain both game-state and ordinary movement-correction messages, instead
    // of discarding all but the lunge RPC (which would hide a rollback).
    fn collect(
        f: &mut Fixture,
        now: f64,
        override_id: u16,
        states: &mut Vec<u8>,
        overrides: &mut usize,
    ) {
        let lunge_index = f.params.lunge;
        let owner_id = f.players.get(1).unwrap().player_id;
        for (conn, bytes) in f.messages(now) {
            if conn != 1 {
                continue;
            }
            let (id, body) = unpack(&bytes).unwrap();
            if id == override_id {
                *overrides += 1;
            }
            if id == message_id(SUBROUTINE_MESSAGE) {
                let m = SubroutineMessage::read(&mut NetworkReader::new(body)).unwrap();
                if m.target == owner_id && m.role == role::SCP_939 && m.index == lunge_index {
                    assert_eq!(m.payload.len(), 1);
                    states.push(m.payload[0]);
                }
            }
        }
    }

    for (attempt, cadence) in [
        vec![1.0 / 60.0],
        vec![1.0 / 120.0],
        vec![0.004, 0.012, 0.007, 0.021],
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(f.players.get(1).unwrap().player_id, life);
        assert_eq!(f.session.role(1).unwrap().role, role::SCP_939);
        assert!(f.session.fpc_state(1).unwrap().grounded);
        let start = f.session.role(1).unwrap().position;
        let direction = if attempt % 2 == 0 { 1.0 } else { -1.0 };
        let yaw = if direction > 0.0 { 0.0 } else { 180.0 };
        let mut look = NetworkWriter::new();
        SyncData {
            movement_state: state::WALKING,
            position: Some(f.session.waypoints.relative(start)),
            rotation: Some((
                ((yaw / 360.0_f32) * 65535.0).round_ties_even() as u16,
                32768,
            )),
            custom: false,
        }
        .write(&mut look);
        assert!(f.session.on_fpc_from_client(1, look.as_bytes()));
        let mut hold = NetworkWriter::new();
        hold.write_bool(true);
        f.command(1, f.params.focus_key, hold.as_bytes(), now);
        let focus_end = now + 2.2;
        let mut frame = 0;
        let mut states = Vec::new();
        let mut overrides = 0;
        while now < focus_end {
            now = (now + cadence[frame % cadence.len()]).min(focus_end);
            frame += 1;
            f.update(now);
            collect(&mut f, now, override_id, &mut states, &mut overrides);
        }
        assert!(
            states.is_empty(),
            "attempt {attempt}: focus must not spontaneously start a lunge: {states:?}"
        );
        assert!(f.session.fpc_state(1).unwrap().grounded);
        let launch_pos = f.session.role(1).unwrap().position;
        let launch_time = now;
        let mut client = launch_pos;
        let mut vertical_velocity = jump_speed;
        let mut client_grounded = false;
        let mut server_landed_at = None;
        let mut client_landed_at = None;
        let mut peak = launch_pos[1];
        let mut last_z = launch_pos[2];
        let mut max_horizontal_error = 0.0_f32;
        let mut max_vertical_error = 0.0_f32;
        for flight_frame in 0..256 {
            let dt = cadence[frame % cadence.len()];
            frame += 1;
            now += dt;
            if !client_grounded {
                client[2] += direction * forward_speed * dt as f32;
                let half_g = 0.5 * gravity * dt as f32;
                vertical_velocity -= half_g;
                client[1] += vertical_velocity * dt as f32;
                vertical_velocity -= half_g;
                if client[1] <= launch_pos[1] && vertical_velocity < 0.0 {
                    client[1] = launch_pos[1];
                    client_grounded = true;
                    client_landed_at = Some(now);
                }
            }
            let mut input = NetworkWriter::new();
            SyncData {
                movement_state: state::WALKING,
                position: Some(f.session.waypoints.relative(client)),
                rotation: None,
                custom: flight_frame == 0,
            }
            .write(&mut input);
            assert!(f.session.on_fpc_from_client(1, input.as_bytes()));
            f.update(now);
            collect(&mut f, now, override_id, &mut states, &mut overrides);
            let actual = f.session.role(1).unwrap().position;
            let grounded = f.session.fpc_state(1).unwrap().grounded;
            if flight_frame == 0 {
                assert!(
                    !grounded,
                    "attempt {attempt}: grounded Space must launch immediately at {cadence:?}"
                );
            }
            if grounded && server_landed_at.is_none() {
                server_landed_at = Some(now);
            }
            peak = peak.max(actual[1]);
            assert!(
                (actual[2] - last_z) * direction >= -0.01,
                "attempt {attempt}: forward motion rolled back {last_z} -> {}",
                actual[2]
            );
            last_z = actual[2];
            max_horizontal_error = max_horizontal_error.max((actual[2] - client[2]).abs());
            max_vertical_error = max_vertical_error.max((actual[1] - client[1]).abs());
            if grounded && client_grounded {
                break;
            }
        }
        let actual_land = server_landed_at.expect("server must physically land");
        let client_land = client_landed_at.expect("local client flight must physically land");
        assert!(
            (actual_land - client_land).abs() <= 0.05,
            "attempt {attempt}: landing phase server={actual_land:.4}, client={client_land:.4}"
        );
        assert!((actual_land - launch_time - 2.0 * f64::from(jump_speed / gravity)).abs() <= 0.05);
        assert!(
            peak > launch_pos[1] + 0.5,
            "attempt {attempt}: actual airborne arc has no apex: {peak}"
        );
        assert!(
            max_horizontal_error <= 0.05 && max_vertical_error <= 0.05,
            "attempt {attempt}: flat flight deviation xz={max_horizontal_error:.4} y={max_vertical_error:.4}"
        );
        let landed_pos = f.session.role(1).unwrap().position;
        assert!(
            (landed_pos[2] - launch_pos[2]) * direction > 5.0,
            "attempt {attempt}: lunge must move forward, not stand still"
        );
        assert!(f.session.fpc_state(1).unwrap().grounded);
        let mut release = NetworkWriter::new();
        release.write_bool(false);
        f.command(1, f.params.focus_key, release.as_bytes(), now);
        let normal_end = now + 2.3;
        while now < normal_end {
            now = (now + cadence[frame % cadence.len()]).min(normal_end);
            frame += 1;
            f.update(now);
            collect(&mut f, now, override_id, &mut states, &mut overrides);
            assert!(
                f.session.fpc_state(1).unwrap().grounded,
                "attempt {attempt}: unsolicited new takeoff"
            );
        }
        assert_eq!(
            states,
            vec![TRIGGERED, LAND_REGULAR, NONE],
            "attempt {attempt}: lunge lifecycle at {cadence:?}"
        );
        assert_eq!(
            overrides, 0,
            "attempt {attempt}: ordinary movement correction occurred"
        );
        let ended = f.session.role(1).unwrap().position;
        assert!(
            (ended[2] - landed_pos[2]).abs() <= 0.05,
            "attempt {attempt}: rollback after landing"
        );
        eprintln!(
            "repeat SCP939 attempt={attempt} cadence={cadence:?} flight={:.4}s peak={peak:.4} horizontal={max_horizontal_error:.4} vertical={max_vertical_error:.4} events={states:?} corrections={overrides}",
            actual_land - launch_time
        );
    }
    assert!(
        f.session.role(1).unwrap().position[2] > 5.0,
        "three alternating jumps should finish on the positive half of the same lane"
    );
}

#[test]
fn grounded_focus_jump_starts_lunge_before_following_fast_client_positions() {
    let Some(mut f) = fixture() else { return };
    let y = lunge_floor(&mut f);
    let now = focus_jump(&mut f, y);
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
    f.update(now + 1.0 / 60.0);
    let moved = f.session.role(1).unwrap().position;
    assert!(
        moved[2] > jumped[2] + 0.05,
        "lunge must follow the claimed forward move: {jumped:?} -> {moved:?}"
    );
}

#[test]
fn focus_enables_the_lunge_against_normal_and_dummy() {
    for dummy in [false, true] {
        let Some(mut f) = fixture() else { return };
        let target = melee_target(&mut f, dummy, 0.7);
        let y = lunge_floor(&mut f);
        let target_y = sl_game::spawnpoints::base_role(&f.roles, i32::from(role::CLASS_D))
            .unwrap()
            .movement
            .as_ref()
            .unwrap()
            .height
            * 0.5;
        assert!(
            f.session
                .teleport(target, [0.0, target_y, 2.0], &mut f.server, 0.8)
        );
        let mut now = focus_jump(&mut f, y);
        // Normal forward position updates of an already-triggered jump. The client
        // chooses a target when its moving capsule reaches the nearby human.
        for _ in 0..8 {
            let pos = f.session.role(1).unwrap().position;
            if pos[2] >= 1.1 {
                break;
            }
            let mut follow = NetworkWriter::new();
            SyncData {
                movement_state: state::WALKING,
                position: Some(f.session.waypoints.relative([
                    pos[0],
                    pos[1] + 0.04,
                    pos[2] + 0.20,
                ])),
                rotation: None,
                custom: false,
            }
            .write(&mut follow);
            assert!(f.session.on_fpc_from_client(1, follow.as_bytes()));
            now += 1.0 / 60.0;
            f.update(now);
            let motion = f.session.fpc_state(1).unwrap();
            let states = f.rpcs(1, f.params.lunge, now);
            assert!(
                states
                    .iter()
                    .all(|a| a.as_slice() == [sl_game::scp939::lunge_state::TRIGGERED]),
                "lunge changed before contact: states={states:?}, grounded={}, pos={:?}",
                motion.grounded,
                f.session.role(1).unwrap().position
            );
        }
        let pos = f.session.role(1).unwrap().position;
        assert!(pos[2] >= 1.1, "actual lunge travel: {pos:?}");
        let target_position = f.session.role(target).unwrap().position;
        let before = f.session.health(target).unwrap().health;
        assert_eq!(before, 100.0);
        let mut payload = NetworkWriter::new();
        f.session.waypoints.relative(pos).write(&mut payload);
        write_player_id(&mut payload, f.players.get(target).unwrap().player_id);
        f.session
            .waypoints
            .relative(target_position)
            .write(&mut payload);
        let owner_state = f.session.fpc_state(1).unwrap();
        let target_state = f.session.fpc_state(target).unwrap();
        let owner_rel = f.session.waypoints.relative(pos);
        let target_rel = f.session.waypoints.relative(target_position);
        f.command(1, f.params.lunge, payload.as_bytes(), now + 0.001);
        let states = f.rpcs(1, f.params.lunge, now + 0.001);
        assert_eq!(
            f.session.role(target).unwrap().role,
            role::SPECTATOR,
            "lunge: dummy={dummy}, owner={pos:?}, target={target_position:?}, owner_grounded={}, target_grounded={}, owner_rel={owner_rel:?}, target_rel={target_rel:?}, tolerance={}, bottom={}, states={states:?}",
            owner_state.grounded,
            target_state.grounded,
            f.params.overall_tolerance,
            f.params.bottom_tolerance
        );
        assert!(
            states
                .iter()
                .any(|a| a.as_slice() == [sl_game::scp939::lunge_state::LAND_HIT])
        );
    }
}

#[test]
#[ignore = "requires exact extracted role/world/schema fixture"]
fn lunge_obstructed_secondary_ends_sweep_after_primary_without_final_hitmarker() {
    use sl_game::scp939::lunge_state::LAND_HIT;
    for secondary_wall in [false, true] {
        let mut f = fixture().expect("strict SCP-939 fixture");
        for conn in [3, 4] {
            f.server.on_connected(conn, 0.6);
            f.players
                .on_add_player(&mut f.world, &mut f.server, conn, 0.6)
                .unwrap()
                .unwrap();
            f.session.on_player_added(conn);
            f.ready.push((conn, format!("ID_Offline_{conn}")));
            f.session.set_role(
                conn,
                role::CLASS_D,
                &f.players,
                &mut f.world,
                &mut f.server,
                0.7,
                &mut f.rng,
            );
        }
        let y = lunge_floor_with_secondary_wall(&mut f, secondary_wall);
        let target_y = sl_game::spawnpoints::base_role(&f.roles, i32::from(role::CLASS_D))
            .unwrap()
            .movement
            .as_ref()
            .unwrap()
            .height
            * 0.5;
        // Primary in the open approach lane. A side player is occluded by the
        // thin wall; the next player in stable session order is unobstructed.
        for (conn, position) in [
            (2, [0.0, target_y, 0.5]),
            (3, [1.5, target_y, 0.6]),
            (4, [0.0, target_y, 1.5]),
        ] {
            assert!(f.session.teleport(conn, position, &mut f.server, 0.8));
            assert!(
                f.session
                    .set_max_health(conn, 300.0, &f.players, &mut f.server, 0.8)
            );
            assert!(
                f.session
                    .set_health(conn, 300.0, &f.players, &mut f.server, 0.8)
            );
        }
        let now = focus_jump(&mut f, y);
        assert!(!f.session.fpc_state(1).unwrap().grounded);
        let _ = f.messages(now);
        let mut payload = NetworkWriter::new();
        f.session
            .waypoints
            .relative(f.session.role(1).unwrap().position)
            .write(&mut payload);
        write_player_id(&mut payload, f.players.get(2).unwrap().player_id);
        f.session
            .waypoints
            .relative(f.session.role(2).unwrap().position)
            .write(&mut payload);
        f.command(1, f.params.lunge, payload.as_bytes(), now + 0.001);
        // Both profiles must retain the ordinary primary damage.
        assert_eq!(f.session.health(2).unwrap().health, 180.0);
        // The obstructed variant returns before later secondary and final RPC.
        let secondary_health = if secondary_wall { 300.0 } else { 270.0 };
        assert_eq!(f.session.health(3).unwrap().health, secondary_health);
        assert_eq!(f.session.health(4).unwrap().health, secondary_health);
        let mut marker = Vec::new();
        let mut land_hit = 0;
        // Drain the independent network batch without fabricating a gameplay state.
        for frame in 1..=4 {
            let t = now + f64::from(frame) * 0.05;
            for (conn, bytes) in f.messages(t) {
                if conn != 1 {
                    continue;
                }
                let (id, body) = unpack(&bytes).unwrap();
                if id == message_id(sl_game::damage::HITMARKER) {
                    marker.push(body[0]);
                }
                if id == message_id(SUBROUTINE_MESSAGE) {
                    let m = SubroutineMessage::read(&mut NetworkReader::new(body)).unwrap();
                    if m.index == f.params.lunge
                        && m.role == role::SCP_939
                        && m.payload == [LAND_HIT]
                    {
                        land_hit += 1;
                    }
                }
            }
        }
        assert_eq!(marker, if secondary_wall { vec![] } else { vec![100] });
        assert_eq!(land_hit, if secondary_wall { 0 } else { 1 });
    }
}

#[test]
#[ignore = "requires exact extracted role/world/schema fixture"]
fn lunge_acknowledges_only_accepted_damage() {
    use sl_plugin_api::{BeforeDamage, Cancellable};

    let profiles = [
        (false, false, false, Some(100u8)),
        (false, true, false, Some(100)),
        (true, false, false, None),
        (true, false, true, Some(60)),
    ];
    for (reject, nonlethal, mixed, expected_size) in profiles {
        let mut f = fixture().expect("strict SCP-939 fixture");
        if nonlethal {
            assert!(
                f.session
                    .set_max_health(2, 300.0, &f.players, &mut f.server, 0.6)
            );
            assert!(
                f.session
                    .set_health(2, 300.0, &f.players, &mut f.server, 0.6)
            );
        }
        if mixed {
            f.server.on_connected(3, 0.6);
            f.players
                .on_add_player(&mut f.world, &mut f.server, 3, 0.6)
                .unwrap()
                .unwrap();
            f.session.on_player_added(3);
            f.ready.push((3, "ID_Offline_3".into()));
            f.session.set_role(
                3,
                role::CLASS_D,
                &f.players,
                &mut f.world,
                &mut f.server,
                0.7,
                &mut f.rng,
            );
            place(&mut f.session, 3, 1.0, 32768);
        }
        if reject {
            f.server
                .plugin_events()
                .subscribe::<BeforeDamage>(|event| {
                    if event.victim() == 2 {
                        event.cancel();
                    }
                })
                .unwrap();
        }
        let y = lunge_floor(&mut f);
        let target_y = sl_game::spawnpoints::base_role(&f.roles, i32::from(role::CLASS_D))
            .unwrap()
            .movement
            .as_ref()
            .unwrap()
            .height
            * 0.5;
        assert!(
            f.session
                .teleport(2, [0.0, target_y, 0.5], &mut f.server, 0.8)
        );
        if mixed {
            assert!(
                f.session
                    .teleport(3, [0.0, target_y, 1.0], &mut f.server, 0.8)
            );
        }
        let now = focus_jump(&mut f, y);

        let before = f.session.health(2).unwrap().health;
        let secondary_before = mixed.then(|| f.session.health(3).unwrap().health);
        assert!(f.server.is_ready(1));
        f.messages(now);
        let victim_id = f.players.get(2).unwrap().player_id;
        let mut payload = NetworkWriter::new();
        f.session
            .waypoints
            .relative(f.session.role(1).unwrap().position)
            .write(&mut payload);
        write_player_id(&mut payload, victim_id);
        f.session
            .waypoints
            .relative(f.session.role(2).unwrap().position)
            .write(&mut payload);
        f.command(1, f.params.lunge, payload.as_bytes(), now + 0.1);

        let sizes = |messages: &[(ConnectionId, Vec<u8>)]| {
            messages
                .iter()
                .filter_map(|(conn, message)| {
                    let (id, body) = unpack(message).unwrap();
                    (*conn == 1 && id == message_id(sl_game::damage::HITMARKER))
                        .then(|| *body.first().expect("hitmarker size"))
                })
                .collect::<Vec<u8>>()
        };
        assert_eq!(
            sizes(&f.messages(now + 0.1)),
            expected_size.into_iter().collect::<Vec<_>>()
        );
        assert!(sizes(&f.messages(now + 0.2)).is_empty());
        if let Some(before) = secondary_before {
            assert!(f.session.health(3).unwrap().health < before);
            assert_eq!(f.session.role(3).unwrap().role, role::CLASS_D);
        }
        if reject {
            assert_eq!(f.session.health(2).unwrap().health, before);
            assert_eq!(f.session.role(2).unwrap().role, role::CLASS_D);
        } else if nonlethal {
            assert!(f.session.health(2).unwrap().health < before);
            assert_eq!(f.session.role(2).unwrap().role, role::CLASS_D);
        } else {
            assert_eq!(f.session.role(2).unwrap().role, role::SPECTATOR);
        }
    }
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
#[ignore = "requires extracted PB1 roles, schema and hazard prefab via SLRUSTED_TEST_DATA"]
fn cloud_placement_cue_is_a_single_hazard_rpc_to_ready_observers() {
    use sl_game::scp939::cloud_state;

    // From the PB1 Mirror schema; do not generate the expected value from the
    // implementation's method literal.
    const PB1_CREATE_HASH: u16 = 18800;
    let cue = |f: &mut Fixture, now: f64| {
        let mut calls = Vec::new();
        f.server.broadcast(now, |_| Vec::new());
        while let Some(t) = f.server.poll_transmit() {
            for packet in unbatch(&t.data).unwrap().1 {
                if let Ok(Some(mirror_proto::Message::Rpc(call))) =
                    mirror_proto::Message::decode(packet)
                    && call.function_hash == PB1_CREATE_HASH
                {
                    assert_eq!(t.channel, sl_net::server::RELIABLE);
                    assert!(call.payload.is_empty());
                    calls.push((t.conn, call.net_id, call.component_index));
                }
            }
        }
        calls.sort_unstable();
        calls
    };
    let mut f = fixture().expect("strict PB1 SCP-939 fixture");
    let asset = f
        .session
        .scp939_cloud_asset_for_test()
        .expect("PB1 hazard prefab");
    assert!(f.server.is_ready(1) && f.server.is_ready(2));
    place(&mut f.session, 1, 0.0, 0);
    place(&mut f.session, 2, 1.0, 32768);
    f.update(1.0);
    assert!(cue(&mut f, 1.0).is_empty());

    // A tap creates a transient hazard but does not deploy it or play the create cue.
    let index = f.params.cloud;
    f.command(1, index, &[1], 1.1);
    f.command(1, index, &[0], 1.11);
    f.update(1.2);
    assert_eq!(cloud_sync_vars(&f).unwrap().1, cloud_state::DESTROYED);
    assert!(cue(&mut f, 1.2).is_empty());

    let start = 1.3 + f.params.cloud_failed_cooldown;
    f.command(1, index, &[1], start);
    let (net_id, cloud) = f
        .world
        .objects()
        .find(|(_, object)| {
            object.asset_id == asset
                && object.components[0].state().sync_vars.get(1) == [cloud_state::SPAWNING]
        })
        .expect("fresh cloud hazard");
    let owner = f.players.get(1).unwrap().net_id;
    assert_eq!(
        cloud.components[0].state().sync_vars.get(2),
        owner.to_le_bytes()
    );
    assert!(cue(&mut f, start).is_empty());

    // A connection made ready after this spawn, with no hazard observer, must not
    // get the effect just because it is ready.
    f.server.on_connected(3, start + 0.01);
    f.server.set_ready(3);
    let min = f64::from(f.params.cloud_min_hold);
    let max = f64::from(f.params.cloud_max_hold);
    assert!(0.0 < min && min < max);
    let charged = start + (min + max) / 2.0;
    f.update(charged);
    let hold_byte = f.world.get(net_id).unwrap().components[0]
        .state()
        .sync_vars
        .get(0)[0];
    assert!((1..255).contains(&hold_byte));
    assert!(cue(&mut f, charged).is_empty());
    f.command(1, index, &[0], charged + 0.01);
    assert!(cue(&mut f, charged + 0.01).is_empty());

    f.update(charged + 0.02);
    assert_eq!(
        f.world.get(net_id).unwrap().components[0]
            .state()
            .sync_vars
            .get(1),
        [cloud_state::CREATED],
    );
    assert_eq!(
        cue(&mut f, charged + 0.02),
        vec![(1, net_id, 0), (2, net_id, 0)],
        "one empty placement RPC on the hazard to the owner and existing observer",
    );
    f.update(charged + 0.03);
    assert!(
        cue(&mut f, charged + 0.03).is_empty(),
        "no replay on later ticks"
    );
    println!("PB1_SCP939_CLOUD_PLACEMENT_CUE_VERIFIED=1");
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
#[ignore = "requires extracted PB1 roles, schema and hazard prefab via SLRUSTED_TEST_DATA"]
fn cloud_scope_exempts_all_flamingo_forms_while_attached_and_detached() {
    use sl_game::scp939::cloud_state;

    const INSIDE: [f32; 3] = [0.0, 0.0, 1.0];
    const FORMS: [(ConnectionId, i8); 5] = [
        (3, role::FLAMINGO),
        (4, role::ALPHA_FLAMINGO),
        (5, role::ZOMBIE_FLAMINGO),
        (6, role::NTF_FLAMINGO),
        (7, role::CHAOS_FLAMINGO),
    ];

    fn place_peer(f: &mut Fixture, conn: ConnectionId, position: [f32; 3], now: f64) {
        f.session
            .set_gravity(conn, [0.0; 3], &f.players, &mut f.server, now);
        assert!(f.session.teleport(conn, position, &mut f.server, now));
        assert_eq!(f.session.role(conn).unwrap().position, position);
    }

    fn add_peer(f: &mut Fixture, conn: ConnectionId, new_role: i8, now: f64) {
        f.server.on_connected(conn, now);
        f.server.set_ready(conn);
        f.players
            .on_add_player(&mut f.world, &mut f.server, conn, now)
            .unwrap()
            .unwrap();
        f.session.on_player_added(conn);
        f.ready.push((conn, format!("ID_Offline_{conn}")));
        f.session.set_role(
            conn,
            new_role,
            &f.players,
            &mut f.world,
            &mut f.server,
            now,
            &mut f.rng,
        );
        assert_eq!(f.session.role(conn).unwrap().role, new_role);
        place_peer(f, conn, INSIDE, now);
    }

    let mut f = fixture().expect("PB1 roles, mapgen, schema and identities required");
    let asset = f
        .session
        .scp939_cloud_asset_for_test()
        .expect("cloud prefab");
    place_peer(&mut f, 1, [0.0; 3], 0.6);
    place_peer(&mut f, 2, INSIDE, 0.6);
    for (conn, flamingo) in FORMS {
        add_peer(&mut f, conn, flamingo, 0.6);
    }
    f.update(1.0);
    f.command(1, f.params.cloud, &[1], 1.1);
    for tick in 1..=20 {
        f.update(1.1 + f64::from(tick) * 0.1);
    }
    f.command(1, f.params.cloud, &[0], 3.2);
    f.update(3.3);
    f.update(3.4);
    let hazard = f
        .world
        .objects()
        .find(|(_, object)| object.asset_id == asset)
        .expect("placed cloud still present")
        .0;
    assert_eq!(cloud_sync_vars(&f).unwrap().1, cloud_state::CREATED);
    assert!(f.session.effect_intensity(2, "AmnesiaVision") > 0);
    for (conn, flamingo) in FORMS {
        assert_eq!(f.session.role(conn).unwrap().position, INSIDE);
        assert_eq!(
            f.session.effect_intensity(conn, "AmnesiaVision"),
            0,
            "flamingo form {flamingo} inside the active cloud"
        );
    }

    // The existing successful cloud lives through the owner's role change. A fresh ordinary
    // body inside it shows the detached hazard is still active, not inadvertently disabled.
    f.session.set_role(
        1,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        3.5,
        &mut f.rng,
    );
    place_peer(&mut f, 1, [0.0, 0.0, 10.0], 3.5);
    add_peer(&mut f, 8, role::CLASS_D, 3.5);
    f.update(3.6);
    f.update(3.7);
    assert!(f.world.get(hazard).is_some());
    assert_eq!(cloud_sync_vars(&f).unwrap().1, cloud_state::CREATED);
    assert!(f.session.effect_intensity(8, "AmnesiaVision") > 0);
    for (conn, flamingo) in FORMS {
        assert_eq!(f.session.role(conn).unwrap().position, INSIDE);
        assert_eq!(
            f.session.effect_intensity(conn, "AmnesiaVision"),
            0,
            "flamingo form {flamingo} inside the detached cloud"
        );
    }
    println!("PB1_SCP939_CLOUD_FLAMINGO_SCOPE_VERIFIED=1");
}

#[test]
fn a_second_failed_cloud_does_not_orphan_the_first_network_identity() {
    use sl_game::scp939::cloud_state;

    let Some(mut f) = fixture() else { return };
    let Some(asset) = f.session.scp939_cloud_asset_for_test() else {
        fixture_guard::missing("SCP-939 cloud asset");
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
        0.0,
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
