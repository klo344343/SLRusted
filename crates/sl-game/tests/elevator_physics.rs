//! Items and grenades inside an elevator chamber of a generated facility: mixed masses through
//! acceleration, travel, the shaft transfer and the stop, and grenade throws before, during and
//! after that transfer. Needs the extracted data (skipped otherwise).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use mirror_proto::{
    Message, NetworkReader, NetworkWriter, function_hash, message_id, unbatch, unpack,
};
use rand::{SeedableRng, rngs::StdRng};
use sl_game::collision::{DuplicateOwners, ELEVATOR_OWNER, Extras, build_collisions};
use sl_game::doors::Doors;
use sl_game::elevators::{ElevatorData, Elevators, Sequence, group};
use sl_game::fpc::SyncData;
use sl_game::geometry::{add, length, rotate, sub, yaw_rotation};
use sl_game::grenades;
use sl_game::inventory::{Inventories, ItemData, item};
use sl_game::map::{apply_spawn_state, map_objects};
use sl_game::motor::state;
use sl_game::objects::instantiate;
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_game::roles::role;
use sl_game::session::{Session, SessionConfig};
use sl_game::spawnpoints::{HumanRoleData, RoleSpawnpoints};
use sl_game::waypoints::{RelativePosition, Waypoints};
use sl_mapgen::pickups::{PickupSource, SpawnedPickup};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, ServerConfig};
use sl_physics::Filter;
use sl_physics::data::ColliderFile;
use sl_physics::dynamics::Motion;
use sl_proto::ObjectTemplate;

const THROWER: ConnectionId = 1;
/// `EffectGrenade._fuseTime` of `HegProjectile` in the extracted 14.2.9 prefabs.
const HE_FUSE: f64 = 3.5;

/// A generated facility with cabin 0, a ready server, one player and the fixture templates.
struct Fixture {
    world: World,
    server: MirrorServer,
    doors: Doors,
    players: Players,
    session: Session,
    chamber_index: usize,
    /// Height of the cabin floor above the chamber origin.
    floor_height: f32,
    /// The `ElevatorWaypoint` id of cabin 0.
    chamber_waypoint: u8,
    /// `HegProjectile`, as the server instantiates it.
    heg_template: ObjectTemplate,
    heg_asset: u32,
    weights: HashMap<i32, f32>,
    /// Effect messages decoded off the wire: `(GrenadeType, position)`.
    blasts: Vec<(u8, RelativePosition)>,
    /// Pickup physics RPCs decoded off the wire: `(net id, position)`.
    physics_rpcs: Vec<(u32, RelativePosition)>,
    squish_rpcs: Vec<mirror_proto::RemoteCall>,
    /// Height of the player above the chamber origin: 1 m in the cabin, 25 m while a fuse runs.
    stand: f32,
    t: f64,
}

impl Fixture {
    fn new(kinds: &[i32]) -> Option<Self> {
        Self::new_for_group(kinds, group::GATE_A01)
    }

    fn new_for_group(kinds: &[i32], group: i32) -> Option<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let paths = [
            root.join("schema/schema.json"),
            root.join("world/identities.json"),
            root.join("world/mapgen.json"),
            root.join("world/elevators.json"),
            root.join("world/colliders.json"),
            root.join("world/items.json"),
            root.join("world/roles.json"),
        ];
        if paths.iter().any(|p| !p.exists()) {
            assert_ne!(
                std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
                Ok("1"),
                "missing elevator fixtures"
            );
            eprintln!("skipped: extracted data missing");
            return None;
        }
        let schema = Arc::new(sl_proto::Schema::load(&paths[0]).unwrap());
        let templates = sl_proto::Templates::load(&schema, &paths[1]).unwrap();
        let facility = MapGenerator::new(&MapGenData::load(&paths[2]).unwrap())
            .unwrap()
            .generate(12345);
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let (mut map, _) = map_objects(&facility, &templates);
        let mut clock = 0;
        apply_spawn_state(&schema, &mut map, &mut clock).unwrap();
        let mut doors = Doors::new(schema.clone());
        let mut elevators = Elevators::new(ElevatorData::load(&paths[3]).unwrap());
        let mut anchors = Vec::new();
        let mut owners = std::collections::HashMap::new();
        let mut duplicate_owners = DuplicateOwners::new();
        let mut custom_door = None;
        for o in map {
            let (t, p, r) = (o.template.clone(), o.world_position, o.world_rotation);
            if custom_door.is_none()
                && t.behaviours
                    .iter()
                    .any(|b| b.elevator.as_ref().is_some_and(|e| e.group == group))
            {
                custom_door = Some((t.clone(), p, r));
            }
            let net_id = world.spawn(&mut server, o.object, None, 0.0);
            duplicate_owners
                .entry((o.instance, o.path.clone()))
                .or_default()
                .push((net_id, p));
            owners.insert((o.instance, o.path.clone()), net_id);
            doors.add(net_id, &t, p, r);
            doors.set_object_path(net_id, o.path);
            elevators.add_door(net_id, &t, p, r);
            if t.net_id_waypoint {
                anchors.push((net_id, p));
            }
        }
        // The reference seed places only one floor door for custom groups, so `next_level()`
        // would return the same stop forever. Give the cabin a second stop, ten metres above the
        // real one, to exercise a full close/travel/open cycle. This is a fixture-only door: it is
        // not part of `owners`, so it adds no facility collider.
        if elevators.group_doors(group).len() < 2
            && matches!(group, group::NUKE_01 | group::NUKE_02 | group::SERVER_ROOM)
        {
            let Some((template, position, rotation)) = custom_door else {
                eprintln!("skipped: no elevator door template for group {group}");
                return None;
            };
            let position = add(position, [0.0, 10.0, 0.0]);
            let net_id = world.spawn(&mut server, instantiate(&template), None, 0.0);
            doors.add(net_id, &template, position, rotation);
            doors.set_object_path(net_id, format!("synthetic elevator door for group {group}"));
            elevators.add_door(net_id, &template, position, rotation);
        }
        let mut waypoints = Waypoints::from_net_ids(anchors);
        let mut rng = StdRng::seed_from_u64(7);
        let warnings =
            elevators.spawn_chambers(&schema, &templates, &mut world, &mut server, &mut rng, 0.0);
        assert!(warnings.is_empty(), "{warnings:?}");
        elevators.update(&mut world, &mut doors, &mut waypoints, 0.0);
        doors.take_changed(&world);
        let chamber_index = elevators
            .chamber_index(group)
            .expect("missing elevator group");

        let collider_data = ColliderFile::load(&paths[4]).unwrap();
        let mut panels = doors.panel_motions();
        panels.extend(elevators.chamber_panel_motions());
        let (physics, missing) = build_collisions(
            &collider_data,
            &facility,
            &owners,
            Extras {
                chambers: &elevators.chamber_prefabs(),
                door_panels: Some(&panels),
                duplicate_owners: Some(&duplicate_owners),
                ..Extras::default()
            },
        )
        .unwrap();
        assert!(missing.is_empty(), "{missing:?}");

        let roles: Vec<HumanRoleData> =
            serde_json::from_reader(std::fs::File::open(&paths[6]).unwrap()).unwrap();
        let items_json = std::fs::read_to_string(&paths[5]).unwrap();
        let item_db = sl_world::ItemDatabase::load(&paths[5], &paths[0]).unwrap();
        let available = item_db.available(0);
        let mut session = Session::new(
            SessionConfig::default(),
            schema.clone(),
            RoleSpawnpoints::new(&roles, &facility, &mut rng),
            waypoints,
            None,
            20,
        );
        session.set_inventories(Inventories::new(ItemData::parse(&items_json).unwrap()));
        assert!(session.set_grenade_templates(&templates) >= 2);
        let mut weights = HashMap::new();
        for &kind in kinds {
            let entry = &available[&kind];
            let asset = entry.pickup.as_ref().and_then(|p| p.asset_id).unwrap();
            let weight = entry.weight.kg();
            weights.insert(kind, weight);
            session.add_pickup_template(kind, templates.prefabs[&asset].clone(), Some(weight));
        }
        session.set_elevators(elevators);
        session.set_physics(physics, &world);
        session.sync_door_physics(&world, &doors);
        let mut players = Players::new(
            PlayerFactory::new(schema, &templates, PlayerConfig::default(), 0).unwrap(),
            "salt".into(),
        );
        players.spawn_host(&mut world, &mut server, 0.0).unwrap();
        server.on_connected(THROWER, 0.0);
        world.on_ready(&mut server, THROWER, 0.0);
        players
            .on_add_player(&mut world, &mut server, THROWER, 0.0)
            .unwrap()
            .unwrap();
        session.on_player_added(THROWER);
        session.set_role(
            THROWER,
            role::CLASS_D,
            &players,
            &mut world,
            &mut server,
            0.0,
            &mut rng,
        );

        let heg_asset = templates
            .prefabs
            .values()
            .find(|p| p.object == "HegProjectile")
            .unwrap()
            .asset_id;
        let heg_template = templates.prefabs[&heg_asset].clone();
        let (_, at) = session.elevators().chamber(chamber_index).unwrap();
        let inside = add(at, [0.0, 1.0, 0.0]);
        let chamber_waypoint = session.waypoints.relative(inside).waypoint;
        assert_ne!(chamber_waypoint, 0);
        assert!(session.waypoints.is_movable(chamber_waypoint));
        let physics = session.physics().unwrap();
        let solid = Filter::solid(physics.layers().mask(&["Default"]));
        let floor = *physics
            .raycast_all(inside, [0.0, -1.0, 0.0], 1.5, solid)
            .first()
            .unwrap();
        assert_eq!(floor.owner, ELEVATOR_OWNER);
        let floor_height = floor.point[1] - at[1];
        assert!(session.teleport(THROWER, inside, &mut server, 0.0));
        Some(Self {
            world,
            server,
            doors,
            players,
            session,
            chamber_index,
            floor_height,
            chamber_waypoint,
            heg_template,
            heg_asset,
            weights,
            blasts: Vec::new(),
            physics_rpcs: Vec::new(),
            squish_rpcs: Vec::new(),
            stand: 1.0,
            t: 0.0,
        })
    }

    fn chamber(&self) -> [f32; 3] {
        self.session
            .elevators()
            .chamber(self.chamber_index)
            .unwrap()
            .1
    }

    fn chamber_rotation(&self) -> [f32; 4] {
        self.session
            .elevators()
            .chamber_poses()
            .nth(self.chamber_index)
            .unwrap()
            .2
    }

    fn chamber_point(&self, local: [f32; 3]) -> [f32; 3] {
        add(self.chamber(), rotate(self.chamber_rotation(), local))
    }

    fn door_blocks(&self, door: u32, chamber_position: [f32; 3], rotation: [f32; 4]) -> bool {
        let physics = self.session.physics().unwrap();
        let mask = physics
            .layers()
            .colliding_with(physics.layers().index("Player").unwrap());
        let origin = add(chamber_position, rotate(rotation, [0.0, 1.0, 0.0]));
        let direction = rotate(rotation, [0.0, 0.0, 1.0]);
        physics
            .raycast_all(origin, direction, 4.0, Filter::solid(mask))
            .iter()
            .any(|hit| hit.group == door)
    }

    /// A ray down the cabin's forward axis that belongs to the chamber's animated inner leaves.
    /// The leaves are grouped by the chamber's net id; walls and the floor door keep group 0 or
    /// the floor door's id, so this cannot mistake them for the inner door.
    fn inner_door_blocks(&self) -> bool {
        let net_id = self.chamber_net_id();
        let physics = self.session.physics().unwrap();
        let mask = physics
            .layers()
            .colliding_with(physics.layers().index("Player").unwrap());
        // The leaves sit below the player's eye height: aim at their extracted centre, not at the
        // camera, or the ray passes over the closed door.
        let inverse = sl_game::geometry::conjugate(self.chamber_rotation());
        let center = self.chamber();
        let panels = physics.group_panel_poses(net_id);
        let y = if panels.is_empty() {
            0.45
        } else {
            panels
                .iter()
                .map(|(_, position, _, _)| rotate(inverse, sub(*position, center))[1])
                .sum::<f32>()
                / panels.len() as f32
        };
        let origin = self.chamber_point([0.0, y, 0.0]);
        let direction = rotate(self.chamber_rotation(), [0.0, 0.0, 1.0]);
        physics
            .raycast_all(origin, direction, 4.0, Filter::solid(mask))
            .iter()
            .any(|hit| hit.group == net_id)
    }

    fn chamber_net_id(&self) -> u32 {
        self.session
            .elevators()
            .chamber_net_id(self.chamber_index)
            .unwrap()
    }

    fn inner_door_progress(&self) -> f32 {
        let net_id = self.chamber_net_id();
        self.session
            .elevators()
            .chamber_door_states()
            .into_iter()
            .find_map(|(id, progress)| (id == net_id).then_some(progress))
            .unwrap()
    }

    fn sequence(&self) -> Sequence {
        self.session.elevators().states()[self.chamber_index].1
    }

    fn level(&self) -> usize {
        self.session.elevators().states()[self.chamber_index].2
    }

    /// Advance the real map, animated door physics and player motors without teleporting.
    fn passenger_step(
        &mut self,
        dt: f64,
        inputs: &[(ConnectionId, RelativePosition, bool)],
    ) -> Vec<(ConnectionId, u16)> {
        self.t += dt;
        self.doors.update(&mut self.world, dt as f32);
        self.session.update_map_with_simulation(
            &mut self.world,
            &mut self.doors,
            self.t,
            dt as f32,
        );
        for &(conn, position, jump) in inputs {
            let mut packet = NetworkWriter::new();
            SyncData {
                movement_state: state::WALKING,
                position: Some(position),
                rotation: None,
                custom: jump,
            }
            .write(&mut packet);
            assert!(self.session.on_fpc_from_client(conn, packet.as_bytes()));
        }
        self.session.update_with_doors(
            &self.players,
            &mut self.world,
            &mut self.server,
            &[],
            Some(&self.doors),
            self.t,
            self.t,
            dt,
        );
        self.server.flush(self.t);
        let mut messages = Vec::new();
        while let Some(tx) = self.server.poll_transmit() {
            for packet in unbatch(&tx.data).unwrap().1 {
                if let Ok(Some(Message::Rpc(call))) = Message::decode(packet)
                    && call.function_hash
                        == function_hash(
                            "System.Void Interactables.Interobjects.ElevatorSquish::PlaySquishSound(UnityEngine.Vector3)",
                        )
                {
                    self.squish_rpcs.push(call);
                }
                if let Ok((id, _)) = unpack(packet) {
                    messages.push((tx.conn, id));
                }
            }
        }
        messages
    }

    /// One game update: the map and the doors, the player, then the physics and the replication.
    fn step(&mut self, dt: f64) {
        self.t += dt;
        let now = self.t;
        self.session
            .update_map_with_simulation(&mut self.world, &mut self.doors, now, dt as f32);
        self.session
            .sync_doors(self.doors.take_changed(&self.world));
        // A real client rides with the cabin. Re-teleporting also resets the motor, so a parked
        // player neither falls nor drifts into the blast.
        let at = self.chamber();
        let _ = self.session.teleport(
            THROWER,
            add(at, [0.0, self.stand, 0.0]),
            &mut self.server,
            now,
        );
        self.session.update_with_simulation(
            &self.players,
            &mut self.world,
            &mut self.server,
            &[],
            now,
            now,
            dt,
        );
        self.drain_wire();
    }

    /// Decodes the effect and pickup physics messages this observer received.
    fn drain_wire(&mut self) {
        self.server.flush(self.t);
        while let Some(tx) = self.server.poll_transmit() {
            if tx.conn != THROWER {
                continue;
            }
            for packet in unbatch(&tx.data).unwrap().1 {
                if let Ok(Some(Message::Rpc(call))) = Message::decode(packet)
                    && call.function_hash == function_hash(grenades::PHYSICS_RPC)
                    && let Ok(Some(bytes)) = NetworkReader::new(&call.payload).read_bytes_and_size()
                {
                    let mut reader = NetworkReader::new(bytes);
                    let _ = reader.read_u8().unwrap();
                    let relative = RelativePosition::read(&mut reader).unwrap();
                    self.physics_rpcs.push((call.net_id, relative));
                }
                let Ok((kind, bytes)) = unpack(packet) else {
                    continue;
                };
                if kind == message_id(grenades::EXPLOSION) {
                    let mut reader = NetworkReader::new(bytes);
                    let grenade_type = reader.read_u8().unwrap();
                    let relative = RelativePosition::read(&mut reader).unwrap();
                    assert_eq!(reader.remaining(), 0);
                    self.blasts.push((grenade_type, relative));
                }
            }
        }
    }

    fn state(&self, id: u32) -> Option<(Motion, RelativePosition)> {
        let motion = self.session.physics()?.dynamics()?.motion(id)?;
        Some(self.session.waypoints.project_physics(motion))
    }

    /// World-space motion of a body in the fixed-step frame.
    fn raw_motion(&self, id: u32) -> Option<Motion> {
        self.session.physics()?.dynamics()?.motion(id)
    }

    /// The cabin-local pose of a body.
    fn local(&self, id: u32) -> [f32; 3] {
        let (_, relative) = self
            .state(id)
            .unwrap_or_else(|| panic!("pickup {id} lost its rigid body"));
        local_of(relative)
    }

    /// `TimeGrenade._syncTargetTime` as it goes out in the spawn payload.
    fn target_time(&self, id: u32) -> Option<f64> {
        let object = self.world.get(id)?;
        let index = self
            .heg_template
            .behaviours
            .iter()
            .position(|b| b.sync_var_index("_syncTargetTime").is_some())?;
        let behaviour = &self.heg_template.behaviours[index];
        let variable = behaviour.sync_var_index("_syncTargetTime")?;
        NetworkReader::new(object.components[index].state().sync_vars.get(variable))
            .read_f64()
            .ok()
    }

    /// `Info` of the projectile as it goes out in the spawn payload.
    fn info(&self, id: u32) -> Option<(i8, u16, f32, u8)> {
        let object = self.world.get(id)?;
        let index = self
            .heg_template
            .behaviours
            .iter()
            .position(|b| b.sync_var_index("Info").is_some())?;
        let behaviour = &self.heg_template.behaviours[index];
        let variable = behaviour.sync_var_index("Info")?;
        let mut reader =
            NetworkReader::new(object.components[index].state().sync_vars.get(variable));
        Some((
            reader.read_i8().ok()?,
            reader.read_u16().ok()?,
            reader.read_f32().ok()?,
            reader.read_u8().ok()?,
        ))
    }

    /// Moves the player out of the blast while the cabin keeps working.
    fn park(&mut self) {
        self.stand = 25.0;
        let at = self.chamber();
        assert!(self.session.teleport(
            THROWER,
            add(at, [0.0, self.stand, 0.0]),
            &mut self.server,
            self.t
        ));
    }

    fn resume(&mut self) {
        self.stand = 1.0;
        let at = self.chamber();
        assert!(self.session.teleport(
            THROWER,
            add(at, [0.0, self.stand, 0.0]),
            &mut self.server,
            self.t
        ));
    }

    /// Gives the player a fresh HE and returns its serial.
    fn give_he(&mut self) -> u16 {
        let now = self.t;
        let inv = self.session.inventories_mut().unwrap();
        inv.give(
            THROWER,
            item::GRENADE_HE,
            1,
            &self.players,
            &mut self.world,
            &mut self.server,
            now,
        );
        let serial = inv
            .items(THROWER)
            .into_iter()
            .find(|entry| entry.1 == item::GRENADE_HE)
            .expect("the player is not holding the HE")
            .0;
        assert!(
            inv.select(
                THROWER,
                &serial.to_le_bytes(),
                &self.players,
                &mut self.world
            )
            .is_some()
        );
        serial
    }

    /// `ThrowableItem.ServerProcessInitiation` then a full-force `ServerProcessThrowConfirmation`
    /// looking along `yaw`, with the client's `PlayerVelocity`.
    fn throw_grenade(&mut self, yaw: f32, velocity: [f32; 3], dt: f64) -> u32 {
        let serial = self.give_he();
        assert!(self.session.on_throwable(
            THROWER,
            &throw_begin(serial),
            &self.players,
            &mut self.world,
            &mut self.server,
            self.t
        ));
        // `ThrowableItem.ReadyToThrow` waits out the throwing animation.
        let until = self.t + 0.9;
        while self.t < until {
            self.step(dt);
        }
        let role = self
            .session
            .role(THROWER)
            .expect("the thrower died priming");
        let pose = self
            .session
            .waypoints
            .relative(add(role.position, [0.0, 1.5, 0.0]));
        assert!(self.session.on_throwable(
            THROWER,
            &throw_full(serial, yaw_rotation(yaw), pose, velocity),
            &self.players,
            &mut self.world,
            &mut self.server,
            self.t
        ));
        let id = self
            .world
            .objects()
            .filter(|(_, object)| object.asset_id == self.heg_asset)
            .map(|(id, _)| id)
            .max()
            .expect("the throw did not spawn a projectile");
        // `TimeGrenade.ServerActivate`: `TargetTime = NetworkTime.time + _fuseTime` in the spawn.
        let target = self
            .target_time(id)
            .expect("no `_syncTargetTime` in the spawn payload");
        assert!(
            (target - (self.t + HE_FUSE)).abs() < 1e-3,
            "the client is told to fuse at {target}, thrown at {} with a {HE_FUSE} s fuse",
            self.t
        );
        let (item_id, serial_seen, weight, flags) = self.info(id).expect("no `Info`");
        assert_eq!(item_id, item::GRENADE_HE as i8);
        assert_eq!(serial_seen, serial);
        assert!((weight - 0.5).abs() < 1e-6, "HE weight {weight}");
        assert_eq!(flags & 1, 1, "the thrown projectile is pickupable");
        id
    }

    /// Steps until the projectile detonates; returns the effect message and the sequence it
    /// happened in.
    fn detonate(&mut self, id: u32, dt: f64) -> ((u8, RelativePosition), Sequence) {
        let before = self.blasts.len();
        let mut last = self.raw_motion(id).expect("the projectile has no body");
        for _ in 0..1200 {
            self.step(dt);
            match self.raw_motion(id) {
                Some(motion) => last = motion,
                None => break,
            }
        }
        assert!(
            self.world.get(id).is_none(),
            "the projectile object outlived its rigid body"
        );
        assert_eq!(
            self.blasts.len(),
            before + 1,
            "the fuse ended without a single effect message"
        );
        let blast = self.blasts[before];
        self.assert_effect_at(blast.1, last.position);
        (blast, self.sequence())
    }

    /// `ExplosionUtils.GrenadeExplosionMessage.Pos` carries the projectile's own last pose,
    /// encoded through the same waypoint a pickup at that spot would use.
    fn assert_effect_at(&self, relative: RelativePosition, last: [f32; 3]) {
        assert!(!relative.out_of_range, "{relative:?}");
        let effect = self.session.waypoints.world(&relative);
        assert!(
            length(sub(effect, last)) < 0.5,
            "the effect was sent at {effect:?}, but the grenade was last at {last:?}"
        );
    }
}

/// The newest HE projectile object in the world.
fn id_of_last(f: &Fixture) -> u32 {
    f.world
        .objects()
        .filter(|(_, object)| object.asset_id == f.heg_asset)
        .map(|(id, _)| id)
        .max()
        .expect("no projectile")
}

fn local_of(relative: RelativePosition) -> [f32; 3] {
    [
        f32::from(relative.x) / 256.0,
        f32::from(relative.y) / 256.0,
        f32::from(relative.z) / 256.0,
    ]
}

/// The player's server motor, not a test teleport, must follow the Gate A cabin.
#[test]
fn passenger_rides_surface_elevator_without_position_overrides() {
    let Some(mut f) = Fixture::new(&[]) else {
        return;
    };
    let dt = 1.0 / 60.0;
    let initial_client = f
        .session
        .waypoints
        .relative(f.session.role(THROWER).unwrap().position);
    assert_eq!(initial_client.waypoint, f.chamber_waypoint);

    // Let gravity settle the passenger before departure.
    for _ in 0..120 {
        f.passenger_step(dt, &[]);
    }
    let client = f
        .session
        .waypoints
        .relative(f.session.role(THROWER).unwrap().position);
    assert_eq!(client.waypoint, f.chamber_waypoint);
    let (chamber, _) = f.session.elevators().chamber(f.chamber_index).unwrap();
    assert!(
        f.session
            .elevator_interact(THROWER, chamber, &mut f.world, &f.doors)
    );
    let mut departed = false;
    let mut relocated = false;
    for _ in 0..1200 {
        let previous = f.chamber();
        let messages = f.passenger_step(dt, &[(THROWER, client, false)]);
        let passenger = f.session.role(THROWER).unwrap().position;
        let expected = f.session.waypoints.world(&client);
        let error = length(sub(passenger, expected));
        assert!(
            error < 0.15,
            "passenger left the cabin: sequence={:?}, server={passenger:?}, expected={expected:?}, error={error:.3}",
            f.sequence()
        );
        assert!(
            !messages.iter().any(|&(conn, id)| conn == THROWER
                && id
                    == message_id(
                        "PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage"
                    )),
            "the server overrode a passenger during {:?}",
            f.sequence()
        );
        departed |= f.sequence() == Sequence::MovingAway;
        relocated |= length(sub(f.chamber(), previous)) > 100.0;
        if departed && f.sequence() == Sequence::Ready {
            break;
        }
    }
    assert!(
        departed && relocated,
        "the ride did not cross the shaft transfer"
    );
}

/// Check the real Gate A geometry and the two independently animated floor doors.
#[test]
fn surface_elevator_door_and_cabin_colliders_follow_the_trip() {
    let Some(mut f) = Fixture::new(&[]) else {
        return;
    };
    let dt = 1.0 / 60.0;
    for _ in 0..180 {
        f.passenger_step(dt, &[]);
    }
    let (starting_door, start) = f.session.elevators().chamber(f.chamber_index).unwrap();
    let rotation = f.chamber_rotation();
    let physics = f.session.physics().unwrap();
    assert!(
        physics.group_panel_count(starting_door) > 0,
        "regenerate identities.json with elevator door animation metadata"
    );
    // The 15.0 Gate A cabin's inner double doors (`Internal_EvelDoorDouble`) carry box
    // colliders animated by the chamber's inner-door progress (extracted through the
    // AnimatorOverrideController). Standing open at the floor door, the slid-apart
    // leaves must not block the cabin center.
    assert_eq!(
        physics.group_panel_count(f.chamber_net_id()),
        2,
        "the Gate A cabin inner leaves must be animated body panels"
    );
    assert!(
        !f.inner_door_blocks(),
        "the open Gate A inner leaves obstruct the cabin center"
    );
    let mask = physics
        .layers()
        .colliding_with(physics.layers().index("Player").unwrap());
    for direction in [
        [-1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 0.0, -1.0],
        [0.0, -1.0, 0.0],
    ] {
        let hit = physics
            .raycast(
                f.chamber_point([0.0, 1.0, 0.0]),
                rotate(rotation, direction),
                4.0,
                Filter::solid(mask),
            )
            .expect("missing cabin wall or floor");
        assert_eq!(
            hit.owner, ELEVATOR_OWNER,
            "wrong collider for {direction:?}: {hit:?}"
        );
    }
    assert!(
        !f.door_blocks(starting_door, start, rotation),
        "the open floor door obstructs the cabin"
    );
    // Ask the motor for a reachable point just beyond its current position. Without the cabin
    // wall this would advance on every frame; a distant rejected target would prove nothing.
    for _ in 0..100 {
        let position = f.session.role(THROWER).unwrap().position;
        let mut local = rotate(sl_game::geometry::conjugate(rotation), sub(position, start));
        local[0] += 0.4;
        let target = f
            .session
            .waypoints
            .relative(add(start, rotate(rotation, local)));
        f.passenger_step(dt, &[(THROWER, target, false)]);
    }
    let position = f.session.role(THROWER).unwrap().position;
    let local = rotate(sl_game::geometry::conjugate(rotation), sub(position, start));
    assert!(
        (0.5..1.9).contains(&local[0]),
        "the cabin wall did not stop the motor: {local:?}"
    );
    let center = f.chamber_point([0.0, 1.0, 0.0]);
    assert!(f.session.teleport(THROWER, center, &mut f.server, f.t));
    assert!(
        f.session
            .elevator_interact(THROWER, starting_door, &mut f.world, &f.doors)
    );
    let mut closed = false;
    let mut arrived = false;
    for _ in 0..1200 {
        f.passenger_step(dt, &[]);
        if f.sequence() == Sequence::MovingAway && !closed {
            assert!(
                f.door_blocks(starting_door, start, rotation),
                "the departure floor door is not solid"
            );
            closed = true;
        }
        if closed && f.sequence() == Sequence::Ready {
            let (destination_door, destination) =
                f.session.elevators().chamber(f.chamber_index).unwrap();
            assert_ne!(starting_door, destination_door);
            assert!(
                !f.door_blocks(destination_door, destination, f.chamber_rotation()),
                "the arrival floor door is not open"
            );
            arrived = true;
            break;
        }
    }
    assert!(closed && arrived, "the full door sequence did not finish");
}

/// Two passengers, movement and jumping; a disconnect must not disturb the remaining rider.
#[test]
fn multiple_passengers_make_repeated_trips_and_one_disconnects() {
    const OTHER: ConnectionId = 2;
    let Some(mut f) = Fixture::new(&[]) else {
        return;
    };
    f.server.on_connected(OTHER, f.t);
    f.world.on_ready(&mut f.server, OTHER, f.t);
    f.players
        .on_add_player(&mut f.world, &mut f.server, OTHER, f.t)
        .unwrap()
        .unwrap();
    f.session.on_player_added(OTHER);
    let mut rng = StdRng::seed_from_u64(11);
    f.session.set_role(
        OTHER,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        f.t,
        &mut rng,
    );
    let near_door = f.chamber_point([0.4, 1.0, 1.0]);
    assert!(f.session.teleport(OTHER, near_door, &mut f.server, f.t));
    for _ in 0..180 {
        f.passenger_step(1.0 / 60.0, &[]);
    }
    let fixed = f
        .session
        .waypoints
        .relative(f.session.role(THROWER).unwrap().position);
    let start_other = f
        .session
        .waypoints
        .relative(f.session.role(OTHER).unwrap().position);
    assert_eq!(fixed.waypoint, f.chamber_waypoint);
    assert_eq!(start_other.waypoint, f.chamber_waypoint);
    let mut jumped = false;
    let mut highest = 0.0f32;
    let mut disconnected = false;
    for (ride, dt) in [1.0 / 24.0, 1.0 / 60.0, 1.0 / 120.0]
        .into_iter()
        .enumerate()
    {
        let start_level = f.level();
        let start_height = f.chamber()[1];
        let door = f.session.elevators().chamber(f.chamber_index).unwrap().0;
        assert!(
            f.session
                .elevator_interact(THROWER, door, &mut f.world, &f.doors)
        );
        let mut departed = false;
        let mut relocated = false;
        let mut finished = false;
        for _ in 0..3000 {
            let previous = f.chamber();
            let mut inputs = vec![(THROWER, fixed, false)];
            if !disconnected {
                let mut other = f
                    .session
                    .waypoints
                    .relative(f.session.role(OTHER).unwrap().position);
                assert_eq!(
                    other.waypoint, f.chamber_waypoint,
                    "second passenger left the cabin"
                );
                let jump = f.sequence() == Sequence::MovingAway && !jumped;
                jumped |= jump;
                if f.sequence() == Sequence::MovingAway && other.x < start_other.x + 60 {
                    other.x += 2;
                }
                inputs.push((OTHER, other, jump));
            }
            let messages = f.passenger_step(dt, &inputs);
            let expected = f.session.waypoints.world(&fixed);
            let actual = f.session.role(THROWER).unwrap().position;
            assert!(
                length(sub(actual, expected)) < 0.15,
                "ride {ride}: {actual:?} vs {expected:?}"
            );
            assert!(!messages.iter().any(|&(conn, id)| conn == THROWER
                && id
                    == message_id(
                        "PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage"
                    )));
            if !disconnected {
                let other = f
                    .session
                    .waypoints
                    .relative(f.session.role(OTHER).unwrap().position);
                highest = highest.max(f32::from(other.y - start_other.y) / 256.0);
            }
            departed |= f.sequence() == Sequence::MovingAway;
            relocated |= length(sub(f.chamber(), previous)) > 100.0;
            if relocated && !disconnected {
                let id = f.players.get(OTHER).unwrap().net_id;
                f.session.on_disconnected(OTHER, Some(id));
                f.players
                    .on_disconnected(&mut f.world, &mut f.server, OTHER, f.t);
                assert!(f.session.role(OTHER).is_none());
                disconnected = true;
            }
            if departed && f.sequence() == Sequence::Ready {
                finished = true;
                break;
            }
        }
        assert!(
            departed && relocated && finished,
            "ride {ride} did not finish"
        );
        assert_ne!(f.level(), start_level);
        assert_eq!(f.chamber()[1] > start_height, ride % 2 == 0);
    }
    assert!(
        jumped && highest > 0.2,
        "second passenger did not jump: {highest}"
    );
    assert!(disconnected);
}

#[test]
fn passenger_also_rides_lcz_elevator_in_both_directions() {
    let Some(mut f) = Fixture::new_for_group(&[], group::LCZ_A01) else {
        return;
    };
    let dt = 1.0 / 60.0;
    for _ in 0..120 {
        f.passenger_step(dt, &[]);
    }
    let client = f
        .session
        .waypoints
        .relative(f.session.role(THROWER).unwrap().position);
    assert_eq!(client.waypoint, f.chamber_waypoint);
    for ride in 0..2 {
        let start = f.level();
        let door = f.session.elevators().chamber(f.chamber_index).unwrap().0;
        assert!(
            f.session
                .elevator_interact(THROWER, door, &mut f.world, &f.doors)
        );
        let mut moving = false;
        let mut finished = false;
        for _ in 0..1200 {
            f.passenger_step(dt, &[(THROWER, client, false)]);
            let actual = f.session.role(THROWER).unwrap().position;
            let expected = f.session.waypoints.world(&client);
            assert!(
                length(sub(actual, expected)) < 0.15,
                "LCZ ride {ride}: {actual:?} vs {expected:?}"
            );
            moving |= f.sequence() == Sequence::MovingAway;
            if moving && f.sequence() == Sequence::Ready {
                finished = true;
                break;
            }
        }
        assert!(
            finished && f.level() != start,
            "LCZ ride {ride} did not finish"
        );
    }
}

/// Exercise the player motor against the real floor door instead of only raycasting it.
#[test]
fn passenger_enters_after_the_door_opens_and_exits_at_surface() {
    let Some(mut f) = Fixture::new(&[]) else {
        return;
    };
    let dt = 1.0 / 60.0;
    for _ in 0..180 {
        f.passenger_step(dt, &[]);
    }
    let door = f.session.elevators().chamber(f.chamber_index).unwrap().0;
    f.doors.set_open(&mut f.world, door, false);
    for _ in 0..180 {
        f.passenger_step(dt, &[]);
    }
    assert!(f.door_blocks(door, f.chamber(), f.chamber_rotation()));
    let outside = f.chamber_point([0.0, 1.0, 2.7]);
    assert!(f.session.teleport(THROWER, outside, &mut f.server, f.t));
    for _ in 0..30 {
        f.passenger_step(dt, &[]);
    }
    let inside = f
        .session
        .waypoints
        .relative(f.chamber_point([0.0, 1.0, 0.0]));
    for _ in 0..90 {
        f.passenger_step(dt, &[(THROWER, inside, false)]);
    }
    let blocked = f.session.role(THROWER).unwrap().position;
    let local = rotate(
        sl_game::geometry::conjugate(f.chamber_rotation()),
        sub(blocked, f.chamber()),
    );
    assert!(
        local[2] > 1.95,
        "the closed floor door let the passenger through: {local:?}"
    );
    // The same closed door from inside, with the inner door open: the passenger must
    // travel from the cabin centre to the floor panel and stop there. A follow/waypoint
    // rejection would leave him at the start and override him instead; getting through
    // would leave the cabin waypoint.
    assert!(
        !f.inner_door_blocks(),
        "the inner door must be open so only the floor door can block"
    );
    assert!(f.session.teleport(
        THROWER,
        f.chamber_point([0.0, 1.0, 0.0]),
        &mut f.server,
        f.t
    ));
    for _ in 0..30 {
        f.passenger_step(dt, &[]);
    }
    let start = f.session.role(THROWER).unwrap().position;
    let start_local = rotate(
        sl_game::geometry::conjugate(f.chamber_rotation()),
        sub(start, f.chamber()),
    );
    assert!(
        start_local[2].abs() < 0.35
            && f.session.waypoints.relative(start).waypoint == f.chamber_waypoint,
        "passenger did not start at the cabin centre: {start_local:?} at {start:?}"
    );
    let outside_target = f
        .session
        .waypoints
        .relative(f.chamber_point([0.0, 1.0, 2.7]));
    let mut overrides = 0;
    for _ in 0..90 {
        let messages = f.passenger_step(dt, &[(THROWER, outside_target, false)]);
        overrides += messages
            .iter()
            .filter(|&&(conn, id)| {
                conn == THROWER
                    && id == message_id(
                        "PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage",
                    )
            })
            .count();
    }
    let pressed = f.session.role(THROWER).unwrap().position;
    let local = rotate(
        sl_game::geometry::conjugate(f.chamber_rotation()),
        sub(pressed, f.chamber()),
    );
    assert!(
        (1.0..2.2).contains(&local[2])
            && f.session.waypoints.relative(pressed).waypoint == f.chamber_waypoint
            && overrides == 0,
        "not blocked at the closed floor door from inside: start={start_local:?} local={local:?} overrides={overrides}"
    );
    // Same input from the same pressed pose, only the door state changes.
    f.doors.set_open(&mut f.world, door, true);
    for _ in 0..180 {
        f.passenger_step(dt, &[(THROWER, outside_target, false)]);
    }
    let exited = f.session.role(THROWER).unwrap().position;
    let local = rotate(
        sl_game::geometry::conjugate(f.chamber_rotation()),
        sub(exited, f.chamber()),
    );
    assert!(
        local[2] > 2.2 && f.session.waypoints.relative(exited).waypoint != f.chamber_waypoint,
        "the same input did not exit once the floor door opened: {local:?} at {exited:?}"
    );
    for _ in 0..90 {
        f.passenger_step(dt, &[(THROWER, inside, false)]);
    }
    let passenger = f.session.role(THROWER).unwrap().position;
    assert_eq!(
        f.session.waypoints.relative(passenger).waypoint,
        f.chamber_waypoint,
        "failed to enter: {passenger:?}"
    );
    let client = f.session.waypoints.relative(passenger);
    assert!(
        f.session
            .elevator_interact(THROWER, door, &mut f.world, &f.doors)
    );
    let mut moving = false;
    let mut arrived = false;
    for _ in 0..1200 {
        f.passenger_step(dt, &[(THROWER, client, false)]);
        moving |= f.sequence() == Sequence::MovingAway;
        if moving && f.sequence() == Sequence::Ready {
            arrived = true;
            break;
        }
    }
    assert!(arrived, "the cabin never arrived");
    let outside = f
        .session
        .waypoints
        .relative(f.chamber_point([0.0, 1.0, 2.7]));
    for _ in 0..100 {
        f.passenger_step(dt, &[(THROWER, outside, false)]);
    }
    let passenger = f.session.role(THROWER).unwrap().position;
    let local = rotate(
        sl_game::geometry::conjugate(f.chamber_rotation()),
        sub(passenger, f.chamber()),
    );
    assert!(
        local[2] > 2.2,
        "failed to exit at the destination: {local:?}"
    );
    assert_ne!(
        f.session.waypoints.relative(passenger).waypoint,
        f.chamber_waypoint
    );

    // The last update leaving the rotated chamber can still name the old frame.
    // Send it once, stop sending positions, and call the lift back to the other
    // floor. Do not teleport the passenger or feed corrective updates afterwards.
    let cabin_angle = f.session.waypoints.world_yaw(f.chamber_waypoint, 0.0);
    let backwards = cabin_angle.to_radians().cos();
    assert!(
        backwards < 0.99,
        "test requires a rotated destination: {cabin_angle}"
    );
    let out_local = rotate(
        sl_game::geometry::conjugate(f.chamber_rotation()),
        sub(passenger, f.chamber()),
    );
    let old_frame = RelativePosition {
        waypoint: f.chamber_waypoint,
        x: (out_local[0] * 256.0).round() as i16,
        y: (out_local[1] * 256.0).round() as i16,
        z: (out_local[2] * 256.0).round() as i16,
        out_of_range: false,
    };
    let mut packet = NetworkWriter::new();
    SyncData {
        movement_state: state::WALKING,
        position: Some(old_frame),
        rotation: Some((8192, 32768)),
        custom: false,
    }
    .write(&mut packet);
    let expected_yaw = f
        .session
        .waypoints
        .world_yaw(f.chamber_waypoint, 8192.0 / 65535.0 * 360.0);
    assert!(f.session.on_fpc_from_client(THROWER, packet.as_bytes()));
    for _ in 0..15 {
        f.passenger_step(dt, &[]);
    }
    let stopped = f.session.role(THROWER).unwrap().position;
    let target_level = 1 - f.level();
    let at_surface = f.chamber();
    f.session
        .set_elevator_destination(group::GATE_A01, target_level, false, &mut f.world);
    let mut changed_shaft = false;
    let mut returned = false;
    for _ in 0..1200 {
        f.passenger_step(dt, &[]);
        let pos = f.session.role(THROWER).unwrap().position;
        let delta = length(sub(pos, stopped));
        assert!(
            delta < 0.06,
            "stationary passenger moved with the departing cabin: drift={delta} stopped={stopped:?} now={pos:?}"
        );
        let yaw = f.session.view_yaw(THROWER, f32::NAN);
        let turn = (yaw - expected_yaw + 180.0).rem_euclid(360.0) - 180.0;
        assert!(
            turn.abs() < 0.02,
            "stationary passenger's world yaw changed: {expected_yaw} -> {yaw}"
        );
        changed_shaft |= length(sub(f.chamber(), at_surface)) > 20.0;
        if changed_shaft && f.sequence() == Sequence::Ready && f.level() == target_level {
            returned = true;
            break;
        }
    }
    assert!(
        returned,
        "the cabin must actually leave and finish the return trip"
    );
}

/// A client cannot make itself a passenger by sending the chamber's waypoint id.
#[test]
fn untrusted_waypoint_does_not_attach_a_remote_player_to_the_cabin() {
    const OTHER: ConnectionId = 2;
    let Some(mut f) = Fixture::new(&[]) else {
        return;
    };
    f.server.on_connected(OTHER, f.t);
    f.world.on_ready(&mut f.server, OTHER, f.t);
    f.players
        .on_add_player(&mut f.world, &mut f.server, OTHER, f.t)
        .unwrap()
        .unwrap();
    f.session.on_player_added(OTHER);
    let mut rng = StdRng::seed_from_u64(23);
    f.session.set_role(
        OTHER,
        role::CLASS_D,
        &f.players,
        &mut f.world,
        &mut f.server,
        f.t,
        &mut rng,
    );
    let dt = 1.0 / 60.0;
    for _ in 0..120 {
        f.passenger_step(dt, &[]);
    }
    let start = f.session.role(OTHER).unwrap().position;
    assert_ne!(
        f.session.waypoints.relative(start).waypoint,
        f.chamber_waypoint
    );
    let forged = f
        .session
        .waypoints
        .relative(f.chamber_point([0.0, 1.0, 0.0]));
    let door = f.session.elevators().chamber(f.chamber_index).unwrap().0;
    assert!(
        f.session
            .elevator_interact(THROWER, door, &mut f.world, &f.doors)
    );
    let mut overrides = 0;
    let mut relocated = false;
    for _ in 0..1200 {
        let before = f.chamber();
        let messages = f.passenger_step(dt, &[(OTHER, forged, false)]);
        overrides += messages.iter().filter(|&&(conn, id)| conn == OTHER && id == message_id("PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage")).count();
        let current = f.session.role(OTHER).unwrap().position;
        assert!(
            (current[0] - start[0]).hypot(current[2] - start[2]) < 5.0,
            "remote player was carried: {start:?} -> {current:?}"
        );
        if length(sub(f.chamber(), before)) > 100.0 {
            relocated = true;
            break;
        }
    }
    assert!(
        relocated && overrides > 0,
        "forged position was not rejected during the trip"
    );
}

/// A fresh round builds a new Session after discarding the previous moving chamber.
#[test]
fn fresh_session_after_a_moving_round_has_no_stale_passenger_state() {
    let Some(mut old) = Fixture::new(&[]) else {
        return;
    };
    let dt = 1.0 / 60.0;
    for _ in 0..120 {
        old.passenger_step(dt, &[]);
    }
    let door = old
        .session
        .elevators()
        .chamber(old.chamber_index)
        .unwrap()
        .0;
    assert!(
        old.session
            .elevator_interact(THROWER, door, &mut old.world, &old.doors)
    );
    for _ in 0..600 {
        old.passenger_step(dt, &[]);
        if old.sequence() == Sequence::MovingAway {
            break;
        }
    }
    assert_eq!(old.sequence(), Sequence::MovingAway);
    drop(old);
    let Some(mut fresh) = Fixture::new(&[]) else {
        return;
    };
    assert_eq!(fresh.sequence(), Sequence::Ready);
    let initial = fresh.chamber();
    for _ in 0..120 {
        fresh.passenger_step(dt, &[]);
    }
    assert_eq!(fresh.sequence(), Sequence::Ready);
    assert!(length(sub(fresh.chamber(), initial)) < 0.001);
    let passenger = fresh.session.role(THROWER).unwrap().position;
    assert_eq!(
        fresh.session.waypoints.relative(passenger).waypoint,
        fresh.chamber_waypoint
    );
}

/// Nine items of nine different masses share a cabin for two rides (up and back down).
#[test]
fn nine_items_of_mixed_mass_ride_the_cabin_twice() {
    let kinds = [
        item::PAINKILLERS,  // 0.25 kg
        item::ADRENALINE,   // 0.50 kg
        item::MEDKIT,       // 0.70 kg
        item::ANTI_SCP207,  // 1.00 kg
        item::ARMOR_LIGHT,  // 1.40 kg
        item::ARMOR_COMBAT, // 2.20 kg
        item::SCP244A,      // 3.90 kg
        item::SCP1576,      // 6.00 kg
        item::ARMOR_HEAVY,  // 15.0 kg
    ];
    let Some(mut f) = Fixture::new(&kinds) else {
        return;
    };
    // Three rows across the cabin, away from the walls and the door. The largest prefabs are
    // over a metre long, so the cells have to be wider than that to start without overlaps.
    let cells = [
        [-1.5, -1.8],
        [0.0, -1.8],
        [1.5, -1.8],
        [-1.5, -0.5],
        [0.0, -0.5],
        [1.5, -0.5],
        [-1.5, 0.8],
        [0.0, 0.8],
        [1.5, 0.8],
    ];
    let at = f.chamber();
    // The waypoint bounds are in the chamber's own frame, so the cells are too.
    let (_, _, rotation) = f.session.elevators().chamber_poses().next().unwrap();
    let mut ids = Vec::new();
    for (i, (&kind, cell)) in kinds.iter().zip(cells).enumerate() {
        let cell = rotate(rotation, [cell[0], 0.0, cell[1]]);
        let pickup = SpawnedPickup {
            item_type: kind,
            position: add(at, [cell[0], f.floor_height + 0.25, cell[2]]),
            rotation: yaw_rotation((i as f32 * 47.0) % 360.0),
            weight: Some(f.weights[&kind]),
            locked: false,
            source: PickupSource::Spawnpoint(String::new()),
            deferred: None,
        };
        ids.push(
            f.session
                .place_pickup(&pickup, &mut f.world, &mut f.server, f.t)
                .unwrap(),
        );
    }

    let dt = 1.0 / 60.0;
    for _ in 0..90 {
        f.step(dt);
    }
    for (i, &id) in ids.iter().enumerate() {
        let local = f.local(id);
        let speed = length(f.raw_motion(id).unwrap().velocity);
        // The centre of mass of a vest sits above the floor; the pose has to be at rest and low.
        assert!(
            local[1] < f.floor_height + 0.5 && speed < 0.05,
            "item {i} ({}) settled at {local:?} moving {speed} m/s, floor is {}",
            kinds[i],
            f.floor_height
        );
    }

    let mut peak_speed = 0.0f32;
    let mut peak_local_step = 0.0f32;
    for ride in 0..2 {
        let start_local: Vec<[f32; 3]> = ids.iter().map(|&id| f.local(id)).collect();
        let before_ride = f.chamber();
        let (door, _) = f.session.elevators().chamber(0).unwrap();
        assert!(
            f.session
                .elevator_interact(THROWER, door, &mut f.world, &f.doors)
        );
        let mut previous: HashMap<u32, [f32; 3]> =
            ids.iter().map(|&id| (id, f.local(id))).collect();
        let mut departed = false;
        let mut max_shaft_jump = 0.0f32;
        let mut frames = 0;
        loop {
            frames += 1;
            assert!(frames < 4000, "ride {ride} never finished");
            let before = f.chamber();
            f.step(dt);
            let after = f.chamber();
            max_shaft_jump = max_shaft_jump.max(length(sub(after, before)));
            let sequence = f.sequence();
            departed |= sequence == Sequence::MovingAway;
            for &id in &ids {
                let (motion, relative) = f
                    .state(id)
                    .unwrap_or_else(|| panic!("ride {ride}: item {id} lost its body"));
                assert_eq!(
                    relative.waypoint, f.chamber_waypoint,
                    "ride {ride}: item {id} left the cabin: {motion:?}"
                );
                assert!(
                    !relative.out_of_range,
                    "ride {ride}: item {id} is out of range"
                );
                let local = local_of(relative);
                assert!(
                    local[1] >= f.floor_height - 0.06 && local[1] <= f.floor_height + 1.0,
                    "ride {ride}: item {id} at {local:?} inside a {} m floor",
                    f.floor_height
                );
                assert!(
                    local[0].abs() <= 2.45 && (-2.95..=1.95).contains(&local[2]),
                    "ride {ride}: item {id} left the cabin interior: {local:?}"
                );
                let step = length(sub(local, previous[&id]));
                peak_local_step = peak_local_step.max(step);
                assert!(step < 0.27, "ride {ride}: item {id} jumped {step} m");
                let speed = length(motion.velocity);
                peak_speed = peak_speed.max(speed);
                assert!(
                    speed < 6.0,
                    "ride {ride}: item {id} got an unjustified {speed} m/s: {motion:?}"
                );
                previous.insert(id, local);
            }
            if departed && sequence == Sequence::Ready {
                break;
            }
        }
        assert!(
            max_shaft_jump > 400.0,
            "ride {ride} relocated only {max_shaft_jump} m"
        );
        for _ in 0..45 {
            f.step(dt);
        }
        let mut drift = 0.0f32;
        for (i, &id) in ids.iter().enumerate() {
            let local = f.local(id);
            let speed = length(f.raw_motion(id).unwrap().velocity);
            // The cabin floor sweeps up under the pile, so the items bounce and shuffle. They
            // must still come to rest on the floor, inside the chamber and apart from each other.
            assert!(
                speed < 0.1,
                "ride {ride}: item {i} ({}) still moves at {speed} m/s after the stop",
                kinds[i]
            );
            assert!(
                local[1] >= f.floor_height - 0.1 && local[1] <= f.floor_height + 0.6,
                "ride {ride}: item {i} ({}) rested at {local:?}, floor is {}",
                kinds[i],
                f.floor_height
            );
            assert!(
                local[0].abs() <= 2.45 && (-2.95..=1.95).contains(&local[2]),
                "ride {ride}: item {i} ({}) ended outside the cabin: {local:?}",
                kinds[i]
            );
            for (j, &other_id) in ids[..i].iter().enumerate() {
                let other = f.local(other_id);
                assert!(
                    length(sub(local, other)) > 0.05,
                    "ride {ride}: items {j} and {i} ended up in the same place: {other:?} {local:?}"
                );
            }
            drift = drift.max(length([
                local[0] - start_local[i][0],
                0.0,
                local[2] - start_local[i][2],
            ]));
        }
        eprintln!("ride {ride}: largest horizontal drift {drift:.3} m");
        let went_up = f.chamber()[1] > before_ride[1];
        assert_eq!(went_up, ride % 2 == 0, "ride {ride} went the wrong way");
    }

    // Replication: the pickup poses travel inside the cabin waypoint, in the chamber's frame.
    assert!(f.physics_rpcs.len() > 100, "{} RPCs", f.physics_rpcs.len());
    for (id, relative) in &f.physics_rpcs {
        assert_eq!(
            relative.waypoint, f.chamber_waypoint,
            "pickup {id} replicated outside the cabin: {relative:?}"
        );
        assert!(!relative.out_of_range);
        let local = local_of(*relative);
        assert!(
            local[1] >= f.floor_height - 0.1 && local[1] <= f.floor_height + 1.2,
            "pickup {id} replicated at {local:?}"
        );
    }
    eprintln!(
        "nine items: peak speed {peak_speed:.3} m/s, largest local step {peak_local_step:.4} m, \
         {} pickup RPCs",
        f.physics_rpcs.len()
    );
}

/// `ThrowableItemRequestMessage.CameraRotation` is an absolute world rotation. Every throw from
/// the cabin has to leave along that rotation, and inherit the client's velocity.
#[test]
fn grenade_throws_from_a_cabin_follow_the_camera() {
    let Some(mut f) = Fixture::new(&[item::GRENADE_HE, item::GRENADE_FLASH]) else {
        return;
    };
    let dt = 1.0 / 60.0;
    for yaw in [0.0f32, 90.0, 180.0, 270.0] {
        f.resume();
        let id = f.throw_grenade(yaw, [0.0; 3], dt);
        let motion = f.raw_motion(id).expect("the HE has no body");
        let speed = motion.velocity[0].hypot(motion.velocity[2]);
        let expected = [yaw.to_radians().sin(), yaw.to_radians().cos()];
        let dot = (motion.velocity[0] * expected[0] + motion.velocity[2] * expected[1]) / speed;
        assert!(
            speed > 8.0,
            "the throw at {yaw} is too slow ({speed} m/s): {motion:?}"
        );
        assert!(
            dot > 0.98,
            "a throw looking at {yaw} left along {:?} (dot {dot})",
            [motion.velocity[0], motion.velocity[2]]
        );
        f.park();
        let (blast, _) = f.detonate(id, dt);
        assert_eq!(blast.0, item::GRENADE_HE as u8);
        assert!(f.state(id).is_none(), "the body outlived the fuse");
        assert!(f.world.get(id).is_none(), "the object outlived the fuse");
    }

    // `ThrowableItem.ServerThrow`: `vector = GetCameraVector(...) * forceAmount + startVel`.
    f.resume();
    let still = f.throw_grenade(37.0, [0.0; 3], dt);
    let still = f.raw_motion(still).unwrap().velocity;
    f.park();
    let id = id_of_last(&f);
    let _ = f.detonate(id, dt);
    f.resume();
    let moving = f.throw_grenade(37.0, [2.5, 1.0, -0.5], dt);
    let moving = f.raw_motion(moving).unwrap().velocity;
    f.park();
    let id = id_of_last(&f);
    let _ = f.detonate(id, dt);
    let difference = sub(moving, add(still, [2.5, 1.0, -0.5]));
    assert!(
        length(difference) < 1e-3,
        "the client's velocity is not inherited: {still:?} -> {moving:?} (off by {difference:?})"
    );
}

/// The fuse ends in a standing cabin, then while the cabin travels and changes shaft, then in
/// the destination cabin. The projectile must stay in the chamber through the transfer and the
/// effect must arrive at the chamber waypoint with the grenade's own coordinates.
#[test]
fn grenade_detonates_before_during_and_after_the_shaft_change() {
    let Some(mut f) = Fixture::new(&[item::GRENADE_HE, item::GRENADE_FLASH]) else {
        return;
    };
    let dt = 1.0 / 60.0;

    // 1. Standing at the starting floor.
    f.resume();
    let start = f.chamber();
    let id = f.throw_grenade(0.0, [0.0; 3], dt);
    f.park();
    let (blast, sequence) = f.detonate(id, dt);
    assert_eq!(sequence, Sequence::Ready, "the first fuse ended in motion");
    assert_eq!(blast.0, item::GRENADE_HE as u8);
    assert!(
        length(sub(f.chamber(), start)) < 0.5,
        "the cabin moved before the first fuse ended"
    );

    // 2. Thrown during travel, so the 3.5 s fuse outlives the two second trip and the shaft jump.
    let from = f.level();
    f.resume();
    let (door, _) = f.session.elevators().chamber(0).unwrap();
    assert!(
        f.session
            .elevator_interact(THROWER, door, &mut f.world, &f.doors)
    );
    let mut frames = 0;
    while f.sequence() != Sequence::MovingAway {
        f.step(dt);
        frames += 1;
        assert!(frames < 600, "the cabin never started moving");
    }
    let until = f.t + 1.0;
    while f.t < until {
        f.step(dt);
    }
    assert_eq!(f.sequence(), Sequence::MovingAway);
    let id = f.throw_grenade(0.0, [0.0; 3], dt);
    f.park();
    let before = f.blasts.len();
    let mut max_shaft_jump = 0.0f32;
    let mut carried = None;
    let mut detonated_in = None;
    let mut last = f.raw_motion(id).expect("the projectile has no body");
    for _ in 0..1200 {
        let old = f.chamber();
        let had_body = f.state(id).is_some();
        f.step(dt);
        let jump = length(sub(f.chamber(), old));
        max_shaft_jump = max_shaft_jump.max(jump);
        if had_body && f.state(id).is_some() && jump > 100.0 {
            carried = Some(jump);
        }
        match f.raw_motion(id) {
            Some(motion) => last = motion,
            None => {
                detonated_in = Some(f.sequence());
                break;
            }
        }
    }
    assert!(
        max_shaft_jump > 400.0,
        "the shaft jump was {max_shaft_jump} m"
    );
    assert!(
        carried.is_some(),
        "the projectile was not carried across the shaft change"
    );
    assert_eq!(f.blasts.len(), before + 1, "no effect message");
    assert_eq!(f.blasts[before].0, item::GRENADE_HE as u8);
    f.assert_effect_at(f.blasts[before].1, last.position);
    let detonated_in = detonated_in.expect("the fuse never ended");
    assert!(
        matches!(
            detonated_in,
            Sequence::Arriving | Sequence::DoorOpening | Sequence::Ready
        ),
        "the fuse ended in {detonated_in:?}, before the shaft change"
    );
    assert_ne!(f.level(), from, "the cabin did not change floor");
    assert!(
        f.world.get(id).is_none(),
        "the projectile object outlived its fuse"
    );

    // 3. After the transfer, from the destination cabin.
    while f.sequence() != Sequence::Ready {
        f.step(dt);
    }
    let at = f.chamber();
    f.resume();
    let id = f.throw_grenade(180.0, [0.0; 3], dt);
    f.park();
    let (blast, sequence) = f.detonate(id, dt);
    assert_eq!(sequence, Sequence::Ready, "the last fuse ended in motion");
    assert_eq!(blast.0, item::GRENADE_HE as u8);
    assert!(
        length(sub(f.chamber(), at)) < 0.5,
        "the cabin moved after it arrived"
    );
}

/// Panel centers in chamber-local space, from the Unity-style query world and from Rapier. The
/// chamber's own pose is removed so a ride's travel does not mask the leaf animation.
fn panel_samples(f: &Fixture) -> (Vec<[f32; 3]>, Vec<[f32; 3]>) {
    let net_id = f.chamber_net_id();
    let physics = f.session.physics().unwrap();
    let inverse = sl_game::geometry::conjugate(f.chamber_rotation());
    let center = f.chamber();
    let query = physics
        .group_panel_poses(net_id)
        .into_iter()
        .map(|(_, position, _, _)| rotate(inverse, sub(position, center)))
        .collect();
    let dynamics = physics.dynamics().expect("dynamic world missing");
    let chamber = dynamics
        .chamber_motion(net_id)
        .expect("missing Rapier chamber");
    let inverse = sl_game::geometry::conjugate(chamber.rotation);
    let rapier = dynamics
        .group_panel_positions(net_id)
        .into_iter()
        .map(|position| rotate(inverse, sub(position, chamber.position)))
        .collect();
    (query, rapier)
}

/// The Nuke cabin's two inner leaves are part of the chamber prefab on the Default layer. They
/// follow `ElevatorChamber.SetInnerDoor`, so a closed leaf blocks the player and an open one does
/// not. `elevators.json` must be regenerated with the panel metadata for this to be true.
#[test]
fn nuke_chamber_inner_door_closes_for_travel_and_opens_at_the_stop() {
    let Some(mut f) = Fixture::new_for_group(&[], group::NUKE_01) else {
        return;
    };
    let dt = 1.0 / 60.0;
    for _ in 0..180 {
        f.passenger_step(dt, &[]);
    }
    let net_id = f.chamber_net_id();
    let physics = f.session.physics().unwrap();
    assert_eq!(
        physics.group_panel_count(net_id),
        2,
        "regenerate elevators.json with the Nuke chamber's inner-door panels"
    );
    assert!(
        !f.inner_door_blocks(),
        "the ready Nuke cabin starts with its inner door open"
    );
    assert!((f.inner_door_progress() - 1.0).abs() < 1e-4);

    let (door, _) = f.session.elevators().chamber(f.chamber_index).unwrap();
    assert!(
        f.session
            .elevator_interact(THROWER, door, &mut f.world, &f.doors)
    );
    let mut saw_closed = false;
    let mut saw_opening = false;
    let mut ready_again = false;
    for _tick in 0..2400 {
        f.passenger_step(dt, &[]);
        match f.sequence() {
            Sequence::MovingAway | Sequence::Arriving => {
                assert!(
                    f.inner_door_blocks(),
                    "the Nuke inner door is passable while the cabin travels"
                );
                assert!(
                    f.inner_door_progress() < 0.01,
                    "the Nuke inner door did not finish closing"
                );
                saw_closed = true;
            }
            Sequence::DoorOpening => saw_opening = true,
            Sequence::Ready if saw_closed => {
                ready_again = true;
                break;
            }
            _ => {}
        }
    }
    assert!(
        saw_closed && saw_opening && ready_again,
        "the Nuke inner door did not run a full open/close/open cycle"
    );
    assert!(
        !f.inner_door_blocks(),
        "the Nuke inner door still blocks after the cabin stopped"
    );
    assert!((f.inner_door_progress() - 1.0).abs() < 1e-4);
}

#[test]
fn nuke_chamber_squishes_only_while_arriving_at_level_zero() {
    let Some(mut f) = Fixture::new_for_group(&[], group::NUKE_01) else {
        return;
    };
    let dt = 1.0 / 60.0;
    for _ in 0..180 {
        f.passenger_step(dt, &[]);
    }
    let physics = f.session.physics().unwrap();
    let mask = physics
        .layers()
        .colliding_with(physics.layers().index("Player").unwrap());
    let center = f.chamber();
    let (index, id, point) = (physics.instances().len()
        ..physics.instances().len() + physics.dynamic_count())
        .filter_map(|index| {
            Some((
                index,
                physics.instance(index)?.pit_killer?,
                physics.instance_interior_point(index)?,
            ))
        })
        .min_by(|a, b| {
            sl_game::geometry::length(sub(a.2, center))
                .total_cmp(&sl_game::geometry::length(sub(b.2, center)))
        })
        .expect("regenerate colliders.json with the elevator's PitKiller");
    let starts_on = f.level();
    let mut activated = false;
    let mut moved = false;
    for destination in [1 - starts_on, starts_on] {
        f.session
            .set_elevator_destination(group::NUKE_01, destination, false, &mut f.world);
        let mut started = false;
        for _ in 0..2400 {
            f.passenger_step(dt, &[]);
            let physics = f.session.physics().unwrap();
            let current = physics.instance_interior_point(index).unwrap();
            moved |= sl_game::geometry::length(sub(point, current)) > 1.0;
            let active = f.sequence() == Sequence::Arriving && f.level() == 0;
            assert_eq!(
                physics
                    .pit_killer_contacts(current, 0.25, 1.0, mask)
                    .contains(&id),
                active
            );
            if active && !activated {
                assert!(f.session.teleport(THROWER, current, &mut f.server, f.t));
                f.passenger_step(dt, &[]);
                activated = true;
                assert!(
                    f.session.effect_intensity(THROWER, "PitDeath") > 0
                        || f.session.role(THROWER).unwrap().role == role::SPECTATOR
                );
            }
            started |= f.sequence() != Sequence::Ready;
            if started && f.sequence() == Sequence::Ready {
                break;
            }
        }
        assert!(started && f.sequence() == Sequence::Ready);
    }
    assert!(moved && activated);
    assert_eq!(f.session.role(THROWER).unwrap().role, role::SPECTATOR);
    assert_eq!(f.squish_rpcs.len(), 1);
    assert_eq!(f.squish_rpcs[0].net_id, f.chamber_net_id());
    assert_eq!(f.squish_rpcs[0].payload.len(), 12);
}

/// Repeated rides must not bake a leaf's open pose twice or leave a collider behind at the old
/// stop. Covers both custom cabin prefabs, separately from the unchanged Gates cabin.
#[test]
fn custom_chamber_door_cycles_do_not_leave_phantom_colliders() {
    for group in [group::NUKE_01, group::NUKE_02, group::SERVER_ROOM] {
        let Some(mut f) = Fixture::new_for_group(&[], group) else {
            continue;
        };
        let dt = 1.0 / 60.0;
        for _ in 0..180 {
            f.passenger_step(dt, &[]);
        }
        let net_id = f.chamber_net_id();
        assert_eq!(
            f.session.physics().unwrap().group_panel_count(net_id),
            2,
            "regenerate elevators.json with the custom chamber's panels"
        );
        for ride in 0..2 {
            assert!(
                !f.inner_door_blocks(),
                "group {group} ride {ride} started with a blocked inner door"
            );
            let start_level = f.level();
            // A passenger uses the cabin panel, whose target is the chamber. The floor-door
            // panel can be out of reach from inside some custom cabins.
            let chamber = f.chamber_net_id();
            assert!(
                f.session
                    .elevator_interact(THROWER, chamber, &mut f.world, &f.doors)
            );
            let mut saw_closed = false;
            let mut finished = false;
            for _ in 0..2400 {
                f.passenger_step(dt, &[]);
                if matches!(f.sequence(), Sequence::MovingAway | Sequence::Arriving) {
                    assert!(
                        f.inner_door_blocks(),
                        "group {group} ride {ride} travelled with an open inner door"
                    );
                    saw_closed = true;
                }
                if saw_closed && f.sequence() == Sequence::Ready && f.level() != start_level {
                    finished = true;
                    break;
                }
            }
            assert!(
                finished,
                "group {group} ride {ride} never reopened its inner door"
            );
            assert!(
                !f.inner_door_blocks(),
                "group {group} ride {ride} left a phantom obstacle"
            );
            assert_eq!(
                f.session.physics().unwrap().group_panel_count(net_id),
                2,
                "group {group} ride {ride} lost a panel"
            );
        }
    }
}

/// The leaf motion must reach both collision worlds: the player's sweeps use the query world,
/// while pickups use Rapier colliders parented to the chamber body. Both must move by the
/// extracted per-leaf delta, in the chamber's own space.
#[test]
fn nuke_chamber_panels_move_in_query_and_rapier_worlds() {
    let Some(mut f) = Fixture::new_for_group(&[], group::NUKE_01) else {
        return;
    };
    let dt = 1.0 / 60.0;
    for _ in 0..180 {
        f.passenger_step(dt, &[]);
    }
    let (open_query, open_rapier) = panel_samples(&f);
    assert_eq!(open_query.len(), 2);
    assert_eq!(open_rapier.len(), 2);

    let (door, _) = f.session.elevators().chamber(f.chamber_index).unwrap();
    assert!(
        f.session
            .elevator_interact(THROWER, door, &mut f.world, &f.doors)
    );
    let mut closed = None;
    for _ in 0..1200 {
        f.passenger_step(dt, &[]);
        if f.sequence() == Sequence::MovingAway {
            closed = Some(panel_samples(&f));
            break;
        }
    }
    let (closed_query, closed_rapier) = closed.expect("the inner door never closed");
    for i in 0..2 {
        assert!(
            length(sub(open_query[i], closed_query[i])) > 0.5,
            "query-world leaf {i} did not slide: {open_query:?} -> {closed_query:?}"
        );
        assert!(
            length(sub(open_rapier[i], closed_rapier[i])) > 0.5,
            "Rapier leaf {i} did not slide: {open_rapier:?} -> {closed_rapier:?}"
        );
        assert!(
            length(sub(open_query[i], open_rapier[i])) < 0.05,
            "open leaf {i} disagrees between query and Rapier worlds: {:?} vs {:?}",
            open_query[i],
            open_rapier[i]
        );
        assert!(
            length(sub(closed_query[i], closed_rapier[i])) < 0.05,
            "closed leaf {i} disagrees between query and Rapier worlds: {:?} vs {:?}",
            closed_query[i],
            closed_rapier[i]
        );
    }
}

fn throw_begin(serial: u16) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u16(serial).write_u8(0);
    w.into_bytes()
}

fn throw_full(
    serial: u16,
    rotation: [f32; 4],
    position: RelativePosition,
    velocity: [f32; 3],
) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u16(serial).write_u8(2);
    for value in rotation {
        w.write_i8((value * 127.0) as i8);
    }
    position.write(&mut w);
    w.write_vector3(velocity);
    w.into_bytes()
}
