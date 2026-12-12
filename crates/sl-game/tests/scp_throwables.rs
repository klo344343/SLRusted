//! Exercise the SCP-018 activation/fuse and the SCP-2176 impact-triggered shatter.

use std::{path::Path, sync::Arc};

use mirror_proto::{
    Message, NetworkReader, NetworkWriter, function_hash, message_id, unbatch, unpack,
};
use sl_game::{
    grenades::{self, scp018},
    inventory::{Inventories, ItemData, item},
    player::{PlayerConfig, PlayerFactory},
    players::Players,
    roles::role,
    session::{Session, SessionConfig},
    spawnpoints::{HumanRoleData, RoleSpawnpoints},
    waypoints::{RelativePosition, Waypoints},
};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::{ConnectionId, MirrorServer, ServerConfig, world::World};
use sl_physics::{Layers, PhysicsWorld, Shape, math::Affine};
use sl_proto::{Schema, Templates};

fn request(serial: u16, action: u8, pose: RelativePosition) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u16(serial).write_u8(action);
    if matches!(action, 1 | 2) {
        w.write_bytes(&[0, 0, 0, 127]);
        pose.write(&mut w);
        for _ in 0..3 {
            w.write_f32(0.0);
        }
    }
    w.into_bytes()
}

fn is_predicted_bounce(call: &mirror_proto::RemoteCall) -> bool {
    call.function_hash == function_hash(scp018::RPC_PHYSICS)
        && NetworkReader::new(&call.payload)
            .read_bytes_and_size()
            .unwrap()
            .unwrap()
            .len()
            == 19
}

struct Rig {
    session: Session,
    world: World,
    server: MirrorServer,
    players: Players,
    templates: Templates,
    waypoints: Waypoints,
}

#[test]
fn extracted_throwable_fixture_is_usable_when_data_exists() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let paths = [
        "schema/schema.json",
        "world/identities.json",
        "world/mapgen.json",
        "world/roles.json",
        "world/items.json",
    ];
    if paths.iter().any(|path| !root.join(path).exists()) {
        eprintln!("skipped: extracted data missing");
        return;
    }
    assert!(
        Rig::new().is_some(),
        "SCP throwable fixture could not load extracted data; regenerate the world files"
    );
}

impl Rig {
    fn new() -> Option<Self> {
        Self::with_wall_distance(5.0)
    }

    fn with_wall_distance(wall_distance: f32) -> Option<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let paths = [
            "schema/schema.json",
            "world/identities.json",
            "world/mapgen.json",
            "world/roles.json",
            "world/items.json",
        ]
        .map(|p| root.join(p));
        if paths.iter().any(|p| !p.exists()) {
            return None;
        }
        let items_json = std::fs::read_to_string(&paths[4]).ok()?;
        if !items_json.contains("\"throwable\"") {
            return None;
        }
        let schema = Arc::new(Schema::load(&paths[0]).ok()?);
        let templates = Templates::load(&schema, &paths[1]).ok()?;
        let facility = MapGenerator::new(&MapGenData::load(&paths[2]).ok()?)
            .ok()?
            .generate(12345);
        let roles: Vec<HumanRoleData> =
            serde_json::from_str(&std::fs::read_to_string(&paths[3]).ok()?).ok()?;
        let items = ItemData::parse(&items_json).ok()?;
        let mut rng = rand::thread_rng();
        let waypoints = Waypoints::from_net_ids(vec![(100, [0.0; 3])]);
        let mut session = Session::new(
            SessionConfig::default(),
            schema.clone(),
            RoleSpawnpoints::new(&roles, &facility, &mut rng),
            waypoints.clone(),
            None,
            20,
        );
        session.set_inventories(Inventories::new(items));
        assert!(session.set_grenade_templates(&templates) >= 2);
        let layers = Layers {
            names: vec!["Default".into(), "Grenade".into()],
            collision_matrix: vec![3, 3],
        };
        let floor = Affine([
            [100.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, -0.5],
            [0.0, 0.0, 100.0, 0.0],
        ]);
        // A five metre box keeps the superball within the waypoint range for its eighty second
        // fuse (the real facility contains it just as well).
        let walls = [
            Affine([
                [0.5, 0.0, 0.0, wall_distance],
                [0.0, 3.0, 0.0, 1.5],
                [0.0, 0.0, 10.0, 0.0],
            ]),
            Affine([
                [0.5, 0.0, 0.0, -wall_distance],
                [0.0, 3.0, 0.0, 1.5],
                [0.0, 0.0, 10.0, 0.0],
            ]),
            Affine([
                [10.0, 0.0, 0.0, 0.0],
                [0.0, 3.0, 0.0, 1.5],
                [0.0, 0.0, 0.5, wall_distance],
            ]),
            Affine([
                [10.0, 0.0, 0.0, 0.0],
                [0.0, 3.0, 0.0, 1.5],
                [0.0, 0.0, 0.5, -wall_distance],
            ]),
        ];
        let mut colliders = vec![(Shape::Box, floor, 0, false, 0, 0)];
        colliders.extend(walls.map(|wall| (Shape::Box, wall, 0, false, 0, 0)));
        session.set_physics(PhysicsWorld::new(layers, vec![], colliders), &World::new());
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let mut players = Players::new(
            PlayerFactory::new(schema, &templates, PlayerConfig::default(), 0).ok()?,
            "salt".into(),
        );
        players.spawn_host(&mut world, &mut server, 0.0).ok()?;
        server.on_connected(1, 0.0);
        world.on_ready(&mut server, 1, 0.0);
        players
            .on_add_player(&mut world, &mut server, 1, 0.0)
            .ok()??;
        session.on_player_added(1);
        session.set_role(
            1,
            role::CLASS_D,
            &players,
            &mut world,
            &mut server,
            0.0,
            &mut rng,
        );
        assert!(session.teleport(1, [0.0, 1.0, 0.0], &mut server, 0.0));
        Some(Self {
            session,
            world,
            server,
            players,
            templates,
            waypoints,
        })
    }

    fn give_and_select(&mut self, item: i32, now: f64) -> u16 {
        let inv = self.session.inventories_mut().unwrap();
        inv.give(
            1,
            item,
            1,
            &self.players,
            &mut self.world,
            &mut self.server,
            now,
        );
        let serial = inv
            .items(1)
            .into_iter()
            .find(|&(_, kind)| kind == item)
            .unwrap()
            .0;
        assert!(
            inv.select(1, &serial.to_le_bytes(), &self.players, &mut self.world)
                .is_some()
        );
        serial
    }

    fn throw(&mut self, serial: u16, action: u8, now: f64) {
        let pose = self.waypoints.relative([0.0, 1.6, 0.0]);
        assert!(self.session.on_throwable(
            1,
            &request(serial, action, pose),
            &self.players,
            &mut self.world,
            &mut self.server,
            now
        ));
    }

    fn update(&mut self, now: f64) {
        self.session
            .update(&self.players, &mut self.world, &mut self.server, &[], now);
    }

    fn projectile(&self, prefab: &str) -> Option<u32> {
        let asset = self
            .templates
            .prefabs
            .values()
            .find(|template| template.object == prefab)?
            .asset_id;
        self.world
            .objects()
            .find(|(_, object)| object.asset_id == asset)
            .map(|(id, _)| id)
    }

    fn sync_f64(&self, id: u32, name: &str) -> Option<f64> {
        let object = self.world.get(id)?;
        let template = self.templates.prefabs.get(&object.asset_id)?;
        let component = template
            .behaviours
            .iter()
            .position(|behaviour| behaviour.sync_var_index(name).is_some())?;
        let index = template.behaviours[component].sync_var_index(name)?;
        let bytes = object.components[component].state().sync_vars.get(index);
        NetworkReader::new(bytes).read_f64().ok()
    }

    fn rpcs(&mut self, now: f64) -> Vec<mirror_proto::RemoteCall> {
        self.rpcs_by_conn(now)
            .into_iter()
            .map(|(_, call)| call)
            .collect()
    }

    fn rpcs_by_conn(&mut self, now: f64) -> Vec<(ConnectionId, mirror_proto::RemoteCall)> {
        self.server.broadcast(now, |_| Vec::new());
        let mut calls = Vec::new();
        while let Some(tx) = self.server.poll_transmit() {
            for message in unbatch(&tx.data).unwrap().1 {
                if let Ok(Some(Message::Rpc(call))) = Message::decode(message) {
                    calls.push((tx.conn, call));
                }
            }
        }
        calls
    }

    fn add_player(&mut self, conn: ConnectionId, position: [f32; 3], now: f64) {
        self.server.on_connected(conn, now);
        self.world.on_ready(&mut self.server, conn, now);
        self.players
            .on_add_player(&mut self.world, &mut self.server, conn, now)
            .unwrap();
        self.session.on_player_added(conn);
        let mut rng = rand::thread_rng();
        self.session.set_role(
            conn,
            role::CLASS_D,
            &self.players,
            &mut self.world,
            &mut self.server,
            now,
            &mut rng,
        );
        assert!(self.session.teleport(conn, position, &mut self.server, now));
    }

    /// The initial `PickupPhysicsModuleSyncData` item, as decoded by a client on spawn.
    fn initial_motion(&self, id: u32) -> Option<(RelativePosition, [f32; 3])> {
        let object = self.world.get(id)?;
        let template = self.templates.prefabs.get(&object.asset_id)?;
        let component = template
            .behaviours
            .iter()
            .position(|behaviour| behaviour.sync_var_index("_syncTargetTime").is_some())?;
        let bytes: Vec<u8> = object.components[component]
            .state()
            .lists
            .first()?
            .items()
            .iter()
            .map(|item| item[0])
            .collect();
        let mut reader = NetworkReader::new(&bytes);
        let _sequence = reader.read_u8().ok()?;
        let relative = RelativePosition::read(&mut reader).ok()?;
        for _ in 0..4 {
            let _ = reader.read_i8().ok()?;
        }
        Some((relative, reader.read_vector3().ok()?))
    }

    fn explosion_types(&mut self, now: f64) -> Vec<u8> {
        self.server.broadcast(now, |_| Vec::new());
        let mut types = Vec::new();
        while let Some(tx) = self.server.poll_transmit() {
            for message in unbatch(&tx.data).unwrap().1 {
                let (id, payload) = unpack(message).unwrap();
                if id == message_id(grenades::EXPLOSION) {
                    types.push(NetworkReader::new(payload).read_u8().unwrap());
                }
            }
        }
        types
    }
}

#[test]
fn scp018_activates_on_a_hard_bounce_and_detonates_after_its_fuse() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    let serial = rig.give_and_select(item::SCP018, 0.1);
    rig.throw(serial, 0, 0.2);
    rig.throw(serial, 1, 1.0);
    let id = rig
        .projectile("Scp018Projectile")
        .expect("the superball was spawned");
    let launch_deadline = rig.sync_f64(id, "_syncTargetTime").unwrap();
    assert_eq!(launch_deadline, 81.0, "ServerThrow starts the fuse");

    let mut now = 1.0;
    let mut target = None;
    while now < 10.0 {
        now += 0.5;
        rig.update(now);
        if let Some(value) = rig.sync_f64(id, "_syncTargetTime")
            && value > launch_deadline
        {
            target = Some(value);
            break;
        }
    }
    let target = target.expect("the ball started its fuse after a hard bounce");
    assert!(target > now, "the fuse runs for eighty seconds: {target}");
    assert!(
        rig.world.get(id).is_some(),
        "an activated ball keeps bouncing"
    );

    rig.update(target + 0.05);
    assert!(rig.world.get(id).is_none(), "the fuse destroys the ball");
    assert!(
        rig.explosion_types(target + 0.1)
            .contains(&(item::GRENADE_HE as u8)),
        "`ExplosionUtils.ServerSpawnEffect` uses the HE item id"
    );
}

#[test]
fn scp018_sends_the_bounce_sound_and_the_predicted_physics_rpcs() {
    // The nearby walls produce future bounce RPCs on the activation frame itself.
    let Some(mut rig) = Rig::with_wall_distance(0.65) else {
        return;
    };
    let serial = rig.give_and_select(item::SCP018, 0.1);
    rig.throw(serial, 0, 0.2);
    rig.throw(serial, 1, 1.0);
    let id = rig
        .projectile("Scp018Projectile")
        .expect("the superball was spawned");

    let bounce_hash = function_hash(scp018::RPC_BOUNCE);
    let standard_hash = function_hash(scp018::RPC_PHYSICS);
    let mut heard_bounce = false;
    let mut predicted = false;
    let mut standard_after_custom = false;
    let mut bounce_sound_after_custom = false;
    for step in 1..=360 {
        let now = 1.0 + step as f64 * 0.25;
        rig.update(now);
        for call in rig.rpcs(now) {
            if call.net_id != id {
                continue;
            }
            match call.function_hash {
                hash if hash == bounce_hash => {
                    assert_eq!(call.payload.len(), 4, "RpcPlayBounce(float)");
                    if predicted {
                        bounce_sound_after_custom = true;
                    }
                    heard_bounce = true;
                }
                _ if is_predicted_bounce(&call) => {
                    let mut reader = NetworkReader::new(&call.payload);
                    assert_eq!(reader.read_u32().unwrap(), 20, "RpcSize = 19 + size prefix");
                    assert_eq!(reader.remaining(), 19);
                    predicted = true;
                }
                hash if hash == standard_hash && predicted => standard_after_custom = true,
                _ => {}
            }
        }
        if predicted && heard_bounce {
            break;
        }
    }
    assert!(
        heard_bounce,
        "the pre-activation collision plays a bounce sound"
    );
    assert!(
        predicted,
        "the custom module sends Scp018Physics bounce data"
    );
    assert!(
        !standard_after_custom,
        "PickupStandardPhysics RPCs stop once SetupModule replaces the module"
    );
    assert!(
        !bounce_sound_after_custom,
        "ProcessCollision sends RpcPlayBounce before the first custom physics packet"
    );
}

#[test]
fn scp018_predicted_points_are_bounces_not_gravity_steps() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    let serial = rig.give_and_select(item::SCP018, 0.1);
    rig.throw(serial, 0, 0.2);
    rig.throw(serial, 1, 1.0);
    let id = rig
        .projectile("Scp018Projectile")
        .expect("the superball was spawned");
    let bounce_hash = function_hash(scp018::RPC_BOUNCE);
    let mut activated = false;
    let mut sound_rpcs = 0;
    let mut point_rpcs = 0;
    for step in 1..=400 {
        let now = 1.0 + step as f64 * 0.05;
        rig.update(now);
        for call in rig.rpcs(now) {
            if call.net_id != id {
                continue;
            }
            if call.function_hash == bounce_hash {
                sound_rpcs += 1;
            } else if is_predicted_bounce(&call) {
                point_rpcs += 1;
                activated = true;
            }
        }
        if activated && now > 12.0 {
            break;
        }
    }
    assert!(
        activated,
        "the custom module must start sending predicted bounce points"
    );
    assert_eq!(
        sound_rpcs, 1,
        "only the activation collision sends RpcPlayBounce; the client plays later bounces locally"
    );
    assert!(
        point_rpcs < 40,
        "0.1 s gravity steps must not be sent as bounce points: {point_rpcs} RPCs"
    );
}

#[test]
fn scp018_sends_rest_spawn_and_extracted_throw_velocity_on_first_update() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    let serial = rig.give_and_select(item::SCP018, 0.1);
    rig.throw(serial, 0, 0.2);
    rig.throw(serial, 2, 1.0);
    let id = rig
        .projectile("Scp018Projectile")
        .expect("the superball was spawned");
    assert_eq!(rig.sync_f64(id, "_syncTargetTime"), Some(81.0));

    let (relative, velocity) = rig.initial_motion(id).expect("the spawn SyncList snapshot");
    assert!(!relative.out_of_range);
    assert_eq!(
        velocity, [0.0; 3],
        "native sequence zero precedes PropelBody"
    );
    assert!(
        !rig.rpcs(1.0)
            .iter()
            .any(|call| call.net_id == id && is_predicted_bounce(call)),
        "the custom module only appears after the activation bounce"
    );
    rig.update(1.0);
    let call = rig
        .rpcs(1.02)
        .into_iter()
        .find(|call| call.net_id == id && call.function_hash == function_hash(scp018::RPC_PHYSICS))
        .expect("the first active update uses the overriding RPC even before activation");
    assert!(!is_predicted_bounce(&call));
    let mut envelope = NetworkReader::new(&call.payload);
    let mut motion = NetworkReader::new(envelope.read_bytes_and_size().unwrap().unwrap());
    assert_eq!(motion.read_u8().unwrap(), 1);
    RelativePosition::read(&mut motion).unwrap();
    motion.read_bytes(4).unwrap();
    let velocity = motion.read_vector3().unwrap();
    assert_eq!(velocity, [0.0, 3.0, 15.0], "full throw after PropelBody");
}

#[test]
fn scp018_flyby_damages_a_player_in_the_predicted_path() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    // The ball leaves [0, 1.6, 0] at [0, 3, 15] and bounces off the z=5 wall near y=2.05.
    // Put the second player on the outgoing segment, after the handoff to prediction.
    rig.add_player(2, [0.0, 2.05, 3.8], 0.5);
    let before = rig.session.health(2).expect("the victim is alive").health;
    let serial = rig.give_and_select(item::SCP018, 0.1);
    rig.throw(serial, 0, 0.2);
    rig.throw(serial, 2, 1.0);

    // The fixture is a fresh spawn, so the vanilla spawn protection would swallow every hit;
    // friendly fire is enabled to exercise the SCP-018 detector path.
    rig.session.config.spawn_protect.enabled = false;
    rig.session.config.friendly_fire = true;

    let mut now = 1.0;
    let mut after = before;
    for _step in 1..=160 {
        now += 0.05;
        rig.update(now);
        after = rig.session.health(2).map_or(0.0, |hp| hp.health);
        if after < before {
            break;
        }
    }
    assert!(
        after < before,
        "the activated ball swept through the player"
    );
}

#[test]
fn scp018_custom_rpcs_reach_a_late_joining_client() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    let serial = rig.give_and_select(item::SCP018, 0.1);
    rig.throw(serial, 0, 0.2);
    rig.throw(serial, 1, 1.0);
    let id = rig
        .projectile("Scp018Projectile")
        .expect("the superball was spawned");
    let mut now = 1.0;
    let mut activated = false;
    for _step in 1..=160 {
        now += 0.05;
        rig.update(now);
        if rig
            .rpcs(now)
            .iter()
            .any(|call| call.net_id == id && is_predicted_bounce(call))
        {
            activated = true;
            break;
        }
    }
    assert!(activated, "the ball activated before the late join");

    rig.add_player(2, [8.0, 1.0, 0.0], now);
    let mut seen_by_late = false;
    for _step in 1..=40 {
        now += 0.05;
        rig.update(now);
        if rig
            .rpcs_by_conn(now)
            .iter()
            .any(|(conn, call)| *conn == 2 && call.net_id == id && is_predicted_bounce(call))
        {
            seen_by_late = true;
            break;
        }
    }
    assert!(
        seen_by_late,
        "new bounce points are sent to an observer that joined mid-flight"
    );
}

#[test]
fn scp018_despawn_stops_the_predicted_module_and_keeps_the_explosion() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    let serial = rig.give_and_select(item::SCP018, 0.1);
    rig.throw(serial, 0, 0.2);
    rig.throw(serial, 1, 1.0);
    let id = rig
        .projectile("Scp018Projectile")
        .expect("the superball was spawned");
    let launch_deadline = rig.sync_f64(id, "_syncTargetTime").unwrap();
    let mut now = 1.0;
    let mut target = None;
    while now < 10.0 {
        now += 0.5;
        rig.update(now);
        if let Some(value) = rig.sync_f64(id, "_syncTargetTime")
            && value > launch_deadline
        {
            target = Some(value);
            break;
        }
    }
    let target = target.expect("the first bounce reset the fuse");
    rig.update(target + 0.05);
    assert!(rig.world.get(id).is_none());

    // Drain the despawn frame first; the next frame must not carry stale physics RPCs.
    let _ = rig.rpcs(target + 0.05);
    rig.update(target + 0.15);
    let calls = rig.rpcs(target + 0.15);
    assert!(
        !calls.iter().any(|call| call.net_id == id),
        "no physics RPC is emitted after the despawn"
    );
}

#[test]
fn scp2176_shatters_on_a_full_throw_and_destroys_itself() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    let serial = rig.give_and_select(item::SCP2176, 0.1);
    rig.throw(serial, 0, 0.2);
    rig.throw(serial, 2, 1.0);
    let id = rig
        .projectile("Scp2176Projectile")
        .expect("the Ghostlight was spawned");
    assert_eq!(rig.sync_f64(id, "_syncTargetTime"), Some(11.0));
    let object = rig.world.get(id).unwrap();
    let template = &rig.templates.prefabs[&object.asset_id];
    let (component, info) = template
        .behaviours
        .iter()
        .enumerate()
        .find_map(|(index, b)| b.sync_var_index("Info").map(|var| (index, var)))
        .unwrap();
    assert_eq!(
        object.components[component].state().sync_vars.get(info)[7] & 1,
        1
    );

    let mut now = 1.0;
    while rig.world.get(id).is_some() {
        now += 0.05;
        rig.update(now);
        assert!(
            now < 11.0,
            "the full throw shatters before the fuse expires"
        );
    }
    assert!(
        rig.explosion_types(now + 0.1)
            .contains(&(item::SCP2176 as u8)),
        "`EffectGrenade.ServerFuseEnd` spawns the item's effect"
    );
}
