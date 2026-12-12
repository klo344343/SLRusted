//! SCP-1576 drop/holster wire regression: the official 14.2.9 client throws
//! `InvalidOperationException: Can not use SendToHubsConditionally because NetworkServer is not
//! active!` from `Scp1576Item.ServerStopTransmitting` when a `TargetRefreshItems` destroys a still
//! transmitting headset instance (`Inventory.set_CurInstance` → `OnHolstered`, which has no
//! `NetworkServer.active` guard). The server must run `OnHolstered`/`ServerStopTransmitting`
//! (broadcast `StatusMessage(Cancel)` + owner `ItemCooldownMessage`) and clear `CurItem` before the
//! refresh that removes the instance goes out, exactly as `ServerRemoveItem`/`ServerSelectItem`
//! do on the original dedicated server.
//!
//! These tests drive the real handlers (`on_drop`, `on_select_item`, admin remove/strip, death,
//! role change) and inspect the outgoing Mirror messages and their order. They cannot execute the
//! Unity client itself; the wire-level ordering they assert is what keeps the client from reaching
//! the throwing path. A manual acceptance checklist accompanies the fix.
use mirror_proto::{Message, NetworkReader, NetworkWriter, function_hash, message_id, unbatch};
use sl_game::{
    damage::{DamageHandler, translation},
    inventory::{Inventories, ItemData, item},
    pickups::SEARCH_REQUEST,
    player::{PlayerConfig, PlayerFactory},
    players::Players,
    roles::role,
    session::{Session, SessionConfig},
    spawnpoints::{HumanRoleData, RoleSpawnpoints},
    waypoints::Waypoints,
};
use sl_mapgen::{MapGenData, MapGenerator};
use sl_net::{ConnectionId, MirrorServer, ServerConfig, world::World};
use std::{path::Path, sync::Arc};

const STATUS: &str = "InventorySystem.Items.Usables.StatusMessage";
const COOLDOWN: &str = "InventorySystem.Items.Usables.ItemCooldownMessage";
const INVENTORY: &str = "InventorySystem.Inventory";
const REFRESH_ITEMS: &str = "System.Void InventorySystem.Inventory::TargetRefreshItems(InventorySystem.Items.Identifiers.ItemIdentifier[])";

const OWNER: ConnectionId = 1;
const LISTENER: ConnectionId = 2;

#[test]
fn ordinary_drop_and_death_spawn_at_owner_position_without_physics() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    for death in [false, true] {
        let Some(mut f) = Fixture::new() else { return };
        let schema = sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap();
        let templates =
            sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
        let items: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join("world/items.json")).unwrap()).unwrap();
        let medkit = items["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["item_type"].as_i64() == Some(i64::from(item::MEDKIT)))
            .unwrap();
        let asset = medkit["pickup"]["asset_id"].as_u64().unwrap() as u32;
        f.session
            .add_pickup_template(item::MEDKIT, templates.prefabs[&asset].clone(), Some(1.0));
        let serial = f
            .session
            .inventories_mut()
            .unwrap()
            .give(
                OWNER,
                item::MEDKIT,
                1,
                &f.players,
                &mut f.world,
                &mut f.server,
                0.0,
            )
            .unwrap();
        let position = [20.0, 100.0, 30.0];
        assert!(f.session.teleport(OWNER, position, &mut f.server, 0.1));
        if death {
            let handler = DamageHandler::universal(sl_game::damage::KILL, translation::UNKNOWN);
            assert!(f.session.kill(
                OWNER,
                &handler,
                &f.players,
                &mut f.world,
                &mut f.server,
                1.0
            ));
        } else {
            assert!(f.drop(serial, false, 1.0));
        }
        let pickup = f
            .session
            .pickup_views(&f.world)
            .into_iter()
            .find(|p| p.serial == serial)
            .unwrap();
        assert_eq!(
            pickup.position, position,
            "InventoryExtensions.ServerCreatePickup uses the owner's position (death={death})"
        );
    }
}

#[test]
fn death_drop_uses_camera_and_pickup_prefab_rotation() {
    use sl_physics::data::{ColliderFile, WorldBuilder};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let colliders = root.join("world/colliders.json");
    if !colliders.exists() {
        return;
    }
    let Some(mut f) = Fixture::new() else { return };
    let schema = sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap();
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let items: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("world/items.json")).unwrap()).unwrap();
    let medkit = items["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["item_type"].as_i64() == Some(i64::from(item::MEDKIT)))
        .unwrap();
    let asset = medkit["pickup"]["asset_id"].as_u64().unwrap() as u32;
    f.session
        .add_pickup_template(item::MEDKIT, templates.prefabs[&asset].clone(), Some(1.0));
    let data = ColliderFile::load(&colliders).unwrap();
    let physics = WorldBuilder::new(&data).build_with_dynamics().unwrap();
    let prefab_rotation = physics
        .dynamics()
        .unwrap()
        .default_rotation(asset, item::MEDKIT)
        .expect("regenerate colliders.json");
    f.session.set_physics(physics, &f.world);
    let serial = f
        .session
        .inventories_mut()
        .unwrap()
        .give(
            OWNER,
            item::MEDKIT,
            1,
            &f.players,
            &mut f.world,
            &mut f.server,
            0.0,
        )
        .unwrap();
    let mut look = NetworkWriter::new();
    sl_game::fpc::SyncData {
        movement_state: 0,
        position: None,
        rotation: Some((16384, 32768)),
        custom: false,
    }
    .write(&mut look);
    assert!(f.session.on_fpc_from_client(OWNER, look.as_bytes()));
    let camera = f.session.camera_of(OWNER).unwrap();
    let expected = sl_game::geometry::multiply(
        sl_game::geometry::euler(-camera.pitch, camera.yaw, 0.0),
        prefab_rotation,
    );
    let handler = DamageHandler::universal(sl_game::damage::KILL, translation::UNKNOWN);
    assert!(f.session.kill(
        OWNER,
        &handler,
        &f.players,
        &mut f.world,
        &mut f.server,
        1.0
    ));
    let pickup = f
        .session
        .pickup_views(&f.world)
        .into_iter()
        .find(|p| p.serial == serial)
        .unwrap();
    let dot = pickup
        .rotation
        .iter()
        .zip(expected)
        .map(|(a, b)| a * b)
        .sum::<f32>()
        .abs();
    assert!(
        dot > 0.99999,
        "ServerDropEverything must use camera × prefab rotation: actual {:?}, expected {expected:?}",
        pickup.rotation
    );
}

#[test]
fn ordinary_throw_uses_prefab_mass_camera_velocity_and_torque() {
    use sl_physics::data::{ColliderFile, WorldBuilder};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let colliders = root.join("world/colliders.json");
    if !colliders.exists() {
        assert_ne!(
            std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
            Ok("1"),
            "ordinary throw regression requires extracted colliders"
        );
        return;
    }
    let position = [20.0, 100.0, 30.0];
    let waypoints = Waypoints::from_net_ids(vec![(1, position)]);
    let Some(mut f) = Fixture::with_waypoints(waypoints) else {
        return;
    };
    let schema = sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap();
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let database = sl_world::ItemDatabase::load(
        root.join("world/items.json"),
        root.join("schema/schema.json"),
    )
    .unwrap();
    let items = database.available(0);
    let data = ColliderFile::load(&colliders).unwrap();
    assert!(f.session.teleport(OWNER, position, &mut f.server, 0.1));
    let start = f.session.fpc_state(OWNER).unwrap().position;
    assert_ne!(start.waypoint, 0);
    // Give the pose history two distinct sideways samples, then stop at the latter pose.
    // With no collision world during these frames there is no gravity or floor motion.
    let dt = 1.0 / 120.0;
    let mut now = 1.0;
    for x in [start.x + 8, start.x + 16, start.x + 16] {
        let mut w = NetworkWriter::new();
        sl_game::fpc::SyncData {
            movement_state: 0,
            position: Some(sl_game::waypoints::RelativePosition { x, ..start }),
            rotation: None,
            custom: false,
        }
        .write(&mut w);
        assert!(f.session.on_fpc_from_client(OWNER, w.as_bytes()));
        f.session.update_with_simulation(
            &f.players,
            &mut f.world,
            &mut f.server,
            &[],
            now,
            now,
            dt,
        );
        assert_eq!(f.session.fpc_state(OWNER).unwrap().position.x, x);
        now += dt;
    }
    f.session.set_physics(
        WorldBuilder::new(&data).build_with_dynamics().unwrap(),
        &f.world,
    );
    for kind in [
        item::KEYCARD_JANITOR,
        item::GUN_COM15,
        item::MEDKIT,
        item::GRENADE_HE,
    ] {
        let entry = &items[&kind];
        let asset = entry.pickup.as_ref().unwrap().asset_id.unwrap();
        let template_mass = entry.weight.kg();
        f.session
            .add_pickup_template(kind, templates.prefabs[&asset].clone(), Some(template_mass));
        for yaw in [0.0_f32, 90.0, 223.0] {
            for requested_pitch in [-90.0_f32, -80.0, -45.0, -15.0, 0.0, 15.0, 45.0, 80.0, 90.0] {
                // FpcMouseLook.ClampVertical clamps the native client before encoding SyncData.
                let pitch = requested_pitch.clamp(-88.0, 88.0);
                let h = (yaw / 360.0 * 65535.0).round() as u16;
                let v = ((pitch + 88.0) / 176.0 * 65535.0).round() as u16;
                let mut w = NetworkWriter::new();
                sl_game::fpc::SyncData {
                    movement_state: 0,
                    position: None,
                    rotation: Some((h, v)),
                    custom: false,
                }
                .write(&mut w);
                assert!(f.session.on_fpc_from_client(OWNER, w.as_bytes()));
                let serial = f
                    .session
                    .inventories_mut()
                    .unwrap()
                    .give(OWNER, kind, 1, &f.players, &mut f.world, &mut f.server, now)
                    .unwrap();
                let mass = f
                    .session
                    .inventories()
                    .unwrap()
                    .pickup_weight(serial, Some(template_mass))
                    .unwrap()
                    .max(0.001);
                let camera_pos = f.session.camera_of(OWNER).unwrap().position;
                assert!(f.drop(serial, true, now));
                let id = f
                    .session
                    .pickup_views(&f.world)
                    .into_iter()
                    .find(|p| p.serial == serial)
                    .unwrap()
                    .net_id;
                // Flush the spawn without advancing the solver: measure launch, not contact.
                f.session.update_with_simulation(
                    &f.players,
                    &mut f.world,
                    &mut f.server,
                    &[],
                    now,
                    now,
                    0.0,
                );
                let motion = f
                    .session
                    .physics()
                    .unwrap()
                    .dynamics()
                    .unwrap()
                    .motion(id)
                    .unwrap();
                let (sin_pitch, cos_pitch) = pitch.to_radians().sin_cos();
                let (sin_yaw, cos_yaw) = yaw.to_radians().sin_cos();
                let speed = 6.0 * (((7.0 - mass) / (7.0 - 0.1)).clamp(0.0, 1.0) + 0.3);
                let expected = sl_game::geometry::scale(
                    [sin_yaw * cos_pitch, sin_pitch, cos_yaw * cos_pitch],
                    speed,
                );
                assert!(
                    sl_game::geometry::length(sl_game::geometry::sub(motion.position, camera_pos))
                        < 1e-4
                );
                // Includes the unavoidable wire quantization of pitch and yaw.
                assert!(
                    sl_game::geometry::length(sl_game::geometry::sub(motion.velocity, expected))
                        < 0.001,
                    "item {kind}, yaw {yaw}, pitch {requested_pitch}: {motion:?}, expected {expected:?}"
                );
                if kind == item::MEDKIT {
                    assert_eq!(motion.angular_velocity, [0.0; 3]);
                }
                now += 0.01;
            }
        }
    }
}

struct Fixture {
    session: Session,
    players: Players,
    world: World,
    server: MirrorServer,
    rng: rand::rngs::ThreadRng,
    inventory_component: usize,
    cur_item_index: usize,
    effects_component: usize,
    headset_effect: usize,
}

impl Fixture {
    fn new() -> Option<Self> {
        Self::with_waypoints(Waypoints::default())
    }

    fn with_waypoints(waypoints: Waypoints) -> Option<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let schema_path = root.join("schema/schema.json");
        let identities = root.join("world/identities.json");
        let items = root.join("world/items.json");
        let roles = root.join("world/roles.json");
        let mapgen = root.join("world/mapgen.json");
        if !schema_path.exists() || !identities.exists() || !items.exists() || !roles.exists() {
            assert_ne!(
                std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
                Ok("1"),
                "SCP-1576 wire regression requires extracted schema, identities, items and roles"
            );
            return None;
        }
        let schema = Arc::new(sl_proto::Schema::load(&schema_path).unwrap());
        let templates = sl_proto::Templates::load(&schema, &identities).unwrap();
        let data = ItemData::parse(&std::fs::read_to_string(items).unwrap()).unwrap();
        assert!(data.scp1576_use_time > 0.0, "regenerate items.json");
        let roles: Vec<HumanRoleData> =
            serde_json::from_str(&std::fs::read_to_string(roles).unwrap()).unwrap();
        let facility = match MapGenData::load(&mapgen) {
            Ok(map_data) => MapGenerator::new(&map_data).unwrap().generate(12345),
            Err(_) => sl_mapgen::Facility::default(),
        };
        let mut rng = rand::thread_rng();
        let mut session = Session::new(
            SessionConfig::default(),
            schema.clone(),
            RoleSpawnpoints::new(&roles, &facility, &mut rng),
            waypoints,
            None,
            20,
        );
        session.set_inventories(Inventories::new(data));
        // The headset's pickup model, so a drop spawns a real `Scp1576Pickup`.
        let pickup = templates
            .prefabs
            .values()
            .find(|t| {
                t.behaviour_index("InventorySystem.Items.Usables.Scp1576.Scp1576Pickup")
                    .is_some()
            })
            .expect("SCP1576Pickup template");
        session.add_pickup_template(item::SCP1576, pickup.clone(), Some(0.5));
        let factory =
            PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
        let inventory_component = factory.component_index(INVENTORY).unwrap() as usize;
        let effects_component =
            factory.component_index("PlayerEffectsController").unwrap() as usize;
        let headset_effect = factory.effect_index("CustomPlayerEffects.Scp1576").unwrap();
        let player_template = templates
            .prefabs
            .values()
            .find(|t| t.behaviour_index(INVENTORY).is_some())
            .expect("player prefab");
        let cur_item_index = player_template.behaviours[inventory_component]
            .sync_var_index("CurItem")
            .unwrap();
        let mut players = Players::new(factory, "salt".into());
        let mut world = World::new();
        let mut server = MirrorServer::new(ServerConfig::default());
        players.spawn_host(&mut world, &mut server, 0.0).unwrap();
        for conn in [OWNER, LISTENER] {
            server.on_connected(conn, 0.0);
            players
                .on_add_player(&mut world, &mut server, conn, 0.0)
                .unwrap()
                .unwrap();
            session.on_player_added(conn);
            session.set_role(
                conn,
                role::CLASS_D,
                &players,
                &mut world,
                &mut server,
                0.0,
                &mut rng,
            );
            server.set_ready(conn);
        }
        session.update(&players, &mut world, &mut server, &[], 0.0);
        Some(Self {
            session,
            players,
            world,
            server,
            rng,
            inventory_component,
            cur_item_index,
            effects_component,
            headset_effect,
        })
    }

    fn give_headset(&mut self, conn: ConnectionId) -> u16 {
        self.session.inventories_mut().unwrap().give(
            conn,
            item::SCP1576,
            1,
            &self.players,
            &mut self.world,
            &mut self.server,
            0.0,
        );
        let serial = self
            .session
            .inventories()
            .unwrap()
            .items(conn)
            .into_iter()
            .find(|(_, t)| *t == item::SCP1576)
            .unwrap()
            .0;
        self.select(conn, serial);
        serial
    }

    fn select(&mut self, conn: ConnectionId, serial: u16) {
        let mut w = NetworkWriter::new();
        w.write_u16(serial);
        self.session.on_select_item(
            conn,
            w.as_bytes(),
            &self.players,
            &mut self.world,
            &mut self.server,
            0.0,
        );
    }

    fn start_use(&mut self, conn: ConnectionId, serial: u16, now: f64) {
        let mut w = NetworkWriter::new();
        w.write_u8(0).write_u16(serial);
        assert!(
            self.session
                .on_usable(conn, w.as_bytes(), &mut self.server, now)
        );
    }

    /// Advance to `now` so the use completes and the effect is on.
    fn transmitting(&mut self, serial: u16, start: f64) {
        self.start_use(OWNER, serial, start);
        let complete = start + self.session.inventories().unwrap().scp1576_use_time() + 0.1;
        self.session.update(
            &self.players,
            &mut self.world,
            &mut self.server,
            &[],
            complete,
        );
        assert!(self.intensity() > 0, "the headset must be transmitting");
    }

    fn intensity(&self) -> u8 {
        self.world
            .get(self.players.get(OWNER).unwrap().net_id)
            .unwrap()
            .components[self.effects_component]
            .state()
            .lists[0]
            .items()[self.headset_effect][0]
    }

    fn drop_payload(serial: u16, throw: bool) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        w.write_u16(serial).write_bool(throw);
        w.into_bytes()
    }

    fn drop(&mut self, serial: u16, throw: bool, now: f64) -> bool {
        self.session.on_drop(
            OWNER,
            &Self::drop_payload(serial, throw),
            &self.players,
            &mut self.world,
            &mut self.server,
            now,
        )
    }

    /// Flush every queued message (including the SyncVar deltas), decoding them in send order.
    fn drain(&mut self, now: f64) -> Vec<(ConnectionId, Wire)> {
        wire_events(self, now)
    }
}

/// A decoded outgoing message tagged with its kind, for order assertions.
#[derive(Clone, Debug, PartialEq)]
enum Wire {
    /// `StatusMessage(Cancel)` for the serial.
    Cancel(u16),
    /// `StatusMessage(Start)` for the serial.
    Start(u16),
    /// `ItemCooldownMessage` for the serial.
    Cooldown(u16),
    /// `TargetRefreshItems` carrying these `(TypeId, serial)` identifiers.
    Refresh(Vec<(i32, u16)>),
    /// `CurItem` SyncVar delta to this `(TypeId, serial)`.
    CurItem(i32, u16),
    /// A pickup spawned with this asset id.
    Spawn(u32),
    Other,
}

/// Decode the raw packed messages into `Wire` events in send order, per connection.
fn wire_events(fixture: &mut Fixture, now: f64) -> Vec<(ConnectionId, Wire)> {
    fixture
        .server
        .flush_with_states(now, |conn| fixture.world.entity_states(conn, now));
    let status_id = message_id(STATUS);
    let cooldown_id = message_id(COOLDOWN);
    let refresh_hash = function_hash(REFRESH_ITEMS);
    let mut out = Vec::new();
    while let Some(tx) = fixture.server.poll_transmit() {
        for m in unbatch(&tx.data).unwrap().1 {
            let Ok((id, payload)) = mirror_proto::unpack(m) else {
                continue;
            };
            if id == status_id && payload.len() == 3 {
                let serial = u16::from_le_bytes([payload[1], payload[2]]);
                out.push((
                    tx.conn,
                    if payload[0] == 0 {
                        Wire::Start(serial)
                    } else {
                        Wire::Cancel(serial)
                    },
                ));
                continue;
            }
            if id == cooldown_id && payload.len() == 6 {
                let serial = u16::from_le_bytes([payload[0], payload[1]]);
                out.push((tx.conn, Wire::Cooldown(serial)));
                continue;
            }
            if let Ok(Some(message)) = Message::decode(m) {
                match message {
                    Message::Rpc(call) if call.function_hash == refresh_hash => {
                        let mut r = NetworkReader::new(&call.payload);
                        let count = r.read_array_len().unwrap().unwrap_or(0);
                        let mut ids = Vec::new();
                        for _ in 0..count {
                            let ty = r.read_i32().unwrap();
                            let serial = r.read_u16().unwrap();
                            ids.push((ty, serial));
                        }
                        out.push((tx.conn, Wire::Refresh(ids)));
                    }
                    Message::EntityState { net_id, payload } => {
                        if net_id == fixture.players.get(OWNER).unwrap().net_id
                            && let Some(cur) = decode_cur_item(
                                &payload,
                                fixture.inventory_component,
                                fixture.cur_item_index,
                            )
                        {
                            out.push((tx.conn, Wire::CurItem(cur.0, cur.1)));
                        }
                    }
                    Message::Spawn(spawn) => out.push((tx.conn, Wire::Spawn(spawn.asset_id))),
                    _ => out.push((tx.conn, Wire::Other)),
                }
            }
        }
    }
    out
}

/// Read the `CurItem` SyncVar out of an owner `EntityState` delta payload.
/// `NetworkIdentity.SerializeServer`: a varint component mask, then each present component as a
/// length-prefixed body. The Inventory body is the SyncList dirty mask (u64), then per class level
/// a u64 SyncVar dirty mask and the dirty values; `CurItem` is the first SyncVar (bit 1) of the
/// first level, encoded as `ItemType` (i32) + serial (u16).
fn decode_cur_item(payload: &[u8], component: usize, cur_index: usize) -> Option<(i32, u16)> {
    let mut r = NetworkReader::new(payload);
    let mask = r.read_var_u64().ok()?;
    if mask & (1u64 << (component & 31)) == 0 {
        return None;
    }
    for i in 0..=component {
        if mask & (1u64 << (i & 31)) == 0 {
            continue;
        }
        let len = r.read_u8().ok()? as usize;
        let body = r.read_bytes(len).ok()?;
        if i != component {
            continue;
        }
        let mut b = NetworkReader::new(body);
        // SyncList dirty mask (Inventory declares none, but the mask is still written).
        let _lists = b.read_u64().ok()?;
        // First class level's SyncVar dirty mask.
        let dirty = b.read_u64().ok()?;
        if dirty & (1u64 << cur_index) == 0 {
            return None;
        }
        // Values are written in dirty-bit order; CurItem is the lowest set bit of level 0.
        let ty = b.read_i32().ok()?;
        let serial = b.read_u16().ok()?;
        return Some((ty, serial));
    }
    None
}

fn cancels(events: &[(ConnectionId, Wire)], serial: u16) -> Vec<ConnectionId> {
    events
        .iter()
        .filter(|(_, w)| *w == Wire::Cancel(serial))
        .map(|(c, _)| *c)
        .collect()
}

fn position_of(
    events: &[(ConnectionId, Wire)],
    conn: ConnectionId,
    pred: impl Fn(&Wire) -> bool,
) -> Option<usize> {
    events.iter().position(|(c, w)| *c == conn && pred(w))
}

/// Dropping an activated, transmitting headset must send the cancel (and cooldown) to the owner
/// before the refresh that removes the instance, and clear `CurItem`. This is the exact sequence
/// whose absence crashed the client.
#[test]
fn dropping_a_transmitting_headset_cancels_before_the_refresh() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let serial = f.give_headset(OWNER);
    f.transmitting(serial, 0.0);
    let _ = f.drain(9.0);
    assert!(f.drop(serial, false, 10.0));
    let events = wire_events(&mut f, 10.0);
    // The owner gets the cancel, the cooldown and the refresh; the listener only the cancel.
    assert!(cancels(&events, serial).contains(&OWNER));
    assert!(cancels(&events, serial).contains(&LISTENER));
    assert!(
        events
            .iter()
            .any(|(c, w)| *c == OWNER && *w == Wire::Cooldown(serial))
    );
    let cancel = position_of(&events, OWNER, |w| *w == Wire::Cancel(serial)).expect("owner cancel");
    let refresh = position_of(&events, OWNER, |w| matches!(w, Wire::Refresh(_))).expect("refresh");
    assert!(
        cancel < refresh,
        "the cancel must precede the refresh that destroys the instance: {events:?}"
    );
    // The refresh no longer lists the headset, and CurItem is cleared.
    let listed = events.iter().find_map(|(c, w)| match w {
        Wire::Refresh(ids) if *c == OWNER => Some(ids.clone()),
        _ => None,
    });
    assert!(listed.unwrap().iter().all(|(_, s)| *s != serial));
    assert!(
        events
            .iter()
            .any(|(c, w)| *c == OWNER && *w == Wire::CurItem(-1, 0)),
        "CurItem must be cleared: {events:?}"
    );
    // The effect is off and the item left the inventory.
    assert_eq!(f.intensity(), 0);
    assert!(
        f.session
            .inventories()
            .unwrap()
            .items(OWNER)
            .iter()
            .all(|(_, t)| *t != item::SCP1576)
    );
}

/// A G-throw of a transmitting headset follows the same safe ordering.
#[test]
fn throwing_a_transmitting_headset_cancels_before_the_refresh() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let serial = f.give_headset(OWNER);
    f.transmitting(serial, 0.0);
    let _ = f.drain(9.0);
    assert!(f.drop(serial, true, 10.0));
    let events = wire_events(&mut f, 10.0);
    let cancel = position_of(&events, OWNER, |w| *w == Wire::Cancel(serial)).expect("owner cancel");
    let refresh = position_of(&events, OWNER, |w| matches!(w, Wire::Refresh(_))).expect("refresh");
    assert!(
        cancel < refresh,
        "G-throw must cancel before refresh: {events:?}"
    );
    assert_eq!(f.intensity(), 0);
}

/// Dropping a held but never activated headset sends no cancel/cooldown (the stopwatch never ran),
/// yet still removes the item and clears CurItem without crashing.
#[test]
fn dropping_an_inactive_headset_sends_no_cancel() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let serial = f.give_headset(OWNER);
    let _ = f.drain(0.0);
    assert!(f.drop(serial, false, 1.0));
    let events = wire_events(&mut f, 1.0);
    assert!(
        cancels(&events, serial).is_empty(),
        "no use started: {events:?}"
    );
    assert!(!events.iter().any(|(_, w)| *w == Wire::Cooldown(serial)));
    assert!(
        events
            .iter()
            .any(|(c, w)| *c == OWNER && matches!(w, Wire::Refresh(_)))
    );
    assert!(
        f.session
            .inventories()
            .unwrap()
            .items(OWNER)
            .iter()
            .all(|(_, t)| *t != item::SCP1576)
    );
}

/// Switching away from a transmitting headset runs the server holster synchronously: the cancel
/// goes out with the selection change, and no later update re-broadcasts a stale cancel.
#[test]
fn switching_away_from_a_transmitting_headset_cancels_once() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let serial = f.give_headset(OWNER);
    f.transmitting(serial, 0.0);
    let _ = f.drain(9.0);
    f.select(OWNER, 0);
    let events = wire_events(&mut f, 10.0);
    assert!(cancels(&events, serial).contains(&OWNER));
    assert!(
        events
            .iter()
            .any(|(c, w)| *c == OWNER && *w == Wire::CurItem(-1, 0))
    );
    assert_eq!(f.intensity(), 0);
    // A subsequent update must not emit another cancel for the already holstered headset.
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 10.1);
    let later = wire_events(&mut f, 10.1);
    assert!(
        cancels(&later, serial).is_empty(),
        "no stale cancel: {later:?}"
    );
}

/// The dropped headset becomes a pickup with its serial preserved and can be picked up again.
#[test]
fn a_dropped_headset_spawns_a_pickup_and_can_be_repicked() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let serial = f.give_headset(OWNER);
    let _ = f.drain(0.0);
    assert!(f.drop(serial, false, 1.0));
    let events = wire_events(&mut f, 1.0);
    // A pickup object spawned (the headset's pickup model).
    let spawned = events
        .iter()
        .filter(|(_, w)| matches!(w, Wire::Spawn(_)))
        .count();
    assert!(spawned >= 1, "a pickup must spawn: {events:?}");
    assert!(
        f.session.inventories().unwrap().items(OWNER).is_empty(),
        "the headset left the inventory"
    );
    let pickup_id = f
        .session
        .pickup_views(&f.world)
        .into_iter()
        .find(|v| v.item_type == item::SCP1576 && v.serial == serial)
        .expect("the headset pickup is tracked with its serial")
        .net_id;
    let mut request = NetworkWriter::new();
    request
        .write_u8(1)
        .write_u32(pickup_id)
        .write_f64(-100.0)
        .write_f64(-99.0);
    assert!(f.session.on_search(
        OWNER,
        message_id(SEARCH_REQUEST),
        request.as_bytes(),
        &mut f.world,
        &mut f.server,
        2.0,
    ));
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 5.0);
    let back = f
        .session
        .inventories()
        .unwrap()
        .items(OWNER)
        .into_iter()
        .find(|(_, t)| *t == item::SCP1576);
    assert_eq!(
        back.map(|(s, _)| s),
        Some(serial),
        "the serial is preserved on re-pickup"
    );
}

/// Death with a transmitting headset stops the transmission before the inventory is dropped.
#[test]
fn death_with_a_transmitting_headset_cancels_before_the_drop() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let serial = f.give_headset(OWNER);
    f.transmitting(serial, 0.0);
    let _ = f.drain(9.0);
    let handler = DamageHandler::universal(sl_game::damage::KILL, translation::UNKNOWN);
    assert!(f.session.kill(
        OWNER,
        &handler,
        &f.players,
        &mut f.world,
        &mut f.server,
        10.0
    ));
    let events = wire_events(&mut f, 10.0);
    let cancel = position_of(&events, OWNER, |w| *w == Wire::Cancel(serial)).expect("owner cancel");
    let refresh = position_of(&events, OWNER, |w| matches!(w, Wire::Refresh(_))).expect("refresh");
    assert!(
        cancel < refresh,
        "death must cancel before the drop refresh: {events:?}"
    );
    assert_eq!(f.intensity(), 0);
}

/// A role change that keeps escaped items drops the headset safely too.
#[test]
fn role_change_with_a_transmitting_headset_cancels_before_the_drop() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let serial = f.give_headset(OWNER);
    f.transmitting(serial, 0.0);
    let _ = f.drain(9.0);
    f.session.set_role(
        OWNER,
        role::FACILITY_GUARD,
        &f.players,
        &mut f.world,
        &mut f.server,
        10.0,
        &mut f.rng,
    );
    let events = wire_events(&mut f, 10.0);
    let cancel = position_of(&events, OWNER, |w| *w == Wire::Cancel(serial)).expect("owner cancel");
    let refresh = position_of(&events, OWNER, |w| matches!(w, Wire::Refresh(_))).expect("refresh");
    assert!(
        cancel < refresh,
        "role change must cancel before refresh: {events:?}"
    );
    assert_eq!(f.intensity(), 0);
}

/// Admin `removeitem` of a held transmitting headset stops the transmission first.
#[test]
fn admin_remove_of_a_transmitting_headset_cancels_before_the_refresh() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let serial = f.give_headset(OWNER);
    f.transmitting(serial, 0.0);
    let _ = f.drain(9.0);
    assert!(f.session.remove_inventory_item(
        OWNER,
        item::SCP1576,
        &f.players,
        &mut f.world,
        &mut f.server,
        10.0,
    ));
    let events = wire_events(&mut f, 10.0);
    // `RemoveItemCommand` defers the refresh (`SendItemsNextFrame`), but the cancel and the
    // CurItem clearing go out immediately, ahead of any later refresh.
    let cancel = position_of(&events, OWNER, |w| *w == Wire::Cancel(serial)).expect("owner cancel");
    assert!(
        events
            .iter()
            .any(|(c, w)| *c == OWNER && *w == Wire::CurItem(-1, 0)),
        "CurItem must be cleared: {events:?}"
    );
    assert_eq!(f.intensity(), 0);
    // The refresh must actually arrive; treating its absence as success leaves a phantom item.
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], 11.0);
    let later = wire_events(&mut f, 11.0);
    let combined: Vec<_> = events.iter().chain(&later).collect();
    let refresh = combined
        .iter()
        .position(|(c, w)| *c == OWNER && matches!(w, Wire::Refresh(_)))
        .expect("owner inventory refresh");
    assert!(cancel < refresh, "cancel precedes the refresh");
    let Wire::Refresh(ids) = &combined[refresh].1 else {
        unreachable!()
    };
    assert!(ids.iter().all(|(_, s)| *s != serial));
}

#[test]
fn admin_remove_one_of_two_items_refreshes_the_owner_with_the_remaining_serial() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    f.session.inventories_mut().unwrap().give(
        OWNER,
        item::COIN,
        1,
        &f.players,
        &mut f.world,
        &mut f.server,
        0.0,
    );
    f.session.inventories_mut().unwrap().give(
        OWNER,
        item::COIN,
        1,
        &f.players,
        &mut f.world,
        &mut f.server,
        0.0,
    );
    let coins: Vec<_> = f
        .session
        .inventories()
        .unwrap()
        .items(OWNER)
        .into_iter()
        .filter(|(_, ty)| *ty == item::COIN)
        .map(|(serial, _)| serial)
        .collect();
    assert_eq!(coins.len(), 2);
    assert_ne!(coins[0], coins[1]);
    f.select(OWNER, coins[1]);
    let _ = f.drain(9.0);
    assert!(f.session.remove_inventory_item(
        OWNER,
        item::COIN,
        &f.players,
        &mut f.world,
        &mut f.server,
        10.0,
    ));
    let events = f.drain(10.0);
    let ids = events
        .iter()
        .find_map(|(conn, wire)| match wire {
            Wire::Refresh(ids) if *conn == OWNER => Some(ids),
            _ => None,
        })
        .expect("owner inventory refresh");
    assert!(!ids.iter().any(|(_, serial)| *serial == coins[0]));
    assert_eq!(
        ids.iter().filter(|(_, serial)| *serial == coins[1]).count(),
        1
    );
    assert_eq!(
        f.session.inventories().unwrap().current(OWNER),
        Some((coins[1], item::COIN))
    );
}

/// Admin `strip` of a transmitting headset stops the transmission before clearing the inventory.
#[test]
fn admin_strip_of_a_transmitting_headset_cancels_before_the_refresh() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let serial = f.give_headset(OWNER);
    f.transmitting(serial, 0.0);
    let _ = f.drain(9.0);
    assert!(
        f.session
            .strip(OWNER, &f.players, &mut f.world, &mut f.server, 10.0)
    );
    let events = wire_events(&mut f, 10.0);
    let cancel = position_of(&events, OWNER, |w| *w == Wire::Cancel(serial)).expect("owner cancel");
    let refresh = position_of(&events, OWNER, |w| matches!(w, Wire::Refresh(_))).expect("refresh");
    assert!(
        cancel < refresh,
        "strip must cancel before refresh: {events:?}"
    );
    assert_eq!(f.intensity(), 0);
}

/// Two clients: a listener near the owner receives the Start broadcast (its own stopwatch arms),
/// and on the owner's drop both receive the Cancel so neither is left transmitting.
#[test]
fn two_clients_both_receive_the_cancel_on_drop() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    // Put the listener next to the owner so it is a validated receiver.
    let owner_pos = f.session.role(OWNER).unwrap().position;
    f.session.teleport(LISTENER, owner_pos, &mut f.server, 0.0);
    let serial = f.give_headset(OWNER);
    f.start_use(OWNER, serial, 0.0);
    let start_events = wire_events(&mut f, 0.0);
    assert!(
        start_events
            .iter()
            .any(|(c, w)| *c == LISTENER && *w == Wire::Start(serial)),
        "the listener receives the Start broadcast: {start_events:?}"
    );
    let complete = f.session.inventories().unwrap().scp1576_use_time() + 0.1;
    f.session
        .update(&f.players, &mut f.world, &mut f.server, &[], complete);
    let _ = f.drain(complete - 1.0);
    assert!(f.drop(serial, false, complete));
    let events = wire_events(&mut f, complete);
    assert!(cancels(&events, serial).contains(&OWNER));
    assert!(cancels(&events, serial).contains(&LISTENER));
    // The listener gets no inventory refresh (it does not own the item) and no cooldown.
    assert!(
        !events
            .iter()
            .any(|(c, w)| *c == LISTENER && matches!(w, Wire::Refresh(_)))
    );
    assert!(
        !events
            .iter()
            .any(|(c, w)| *c == LISTENER && *w == Wire::Cooldown(serial))
    );
}

/// Repeated drop/re-pickup cycles do not accumulate a stale use or cooldown state.
#[test]
fn repeated_drop_and_repickup_do_not_accumulate_state() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    let serial = f.give_headset(OWNER);
    for cycle in 0..3 {
        let start = 200.0 * cycle as f64;
        f.transmitting(serial, start);
        let now = start + 10.0;
        let _ = f.drain(now - 1.0);
        assert!(f.drop(serial, false, now));
        let events = wire_events(&mut f, now);
        let cancel = position_of(&events, OWNER, |w| *w == Wire::Cancel(serial)).expect("cancel");
        let refresh =
            position_of(&events, OWNER, |w| matches!(w, Wire::Refresh(_))).expect("refresh");
        assert!(cancel < refresh, "cycle {cycle}: {events:?}");
        assert_eq!(f.intensity(), 0);
        // Re-pickup the spawned headset.
        let pickup_id = f
            .session
            .pickup_views(&f.world)
            .into_iter()
            .find(|v| v.item_type == item::SCP1576 && v.serial == serial)
            .expect("pickup")
            .net_id;
        let mut request = NetworkWriter::new();
        request
            .write_u8(1)
            .write_u32(pickup_id)
            .write_f64(-100.0)
            .write_f64(-99.0);
        assert!(f.session.on_search(
            OWNER,
            message_id(SEARCH_REQUEST),
            request.as_bytes(),
            &mut f.world,
            &mut f.server,
            now + 1.0,
        ));
        f.session
            .update(&f.players, &mut f.world, &mut f.server, &[], now + 5.0);
        f.select(OWNER, serial);
        let _ = f.drain(now + 5.0);
    }
}

/// Ordinary items keep their drop behaviour: a firearm drops with no headset cancel/cooldown.
#[test]
fn dropping_an_ordinary_item_is_unchanged() {
    let Some(mut f) = Fixture::new() else {
        return;
    };
    // The firearm's pickup model, so the drop spawns a pickup like the headset's does.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
    let templates =
        sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
    let firearm_pickup = templates
        .prefabs
        .values()
        .find(|t| t.object == "FirearmPickup")
        .expect("FirearmPickup template");
    f.session
        .add_pickup_template(item::GUN_FSP9, firearm_pickup.clone(), Some(2.0));
    f.session.inventories_mut().unwrap().give(
        OWNER,
        item::GUN_FSP9,
        1,
        &f.players,
        &mut f.world,
        &mut f.server,
        0.0,
    );
    let serial = f
        .session
        .inventories()
        .unwrap()
        .items(OWNER)
        .into_iter()
        .find(|(_, t)| *t == item::GUN_FSP9)
        .unwrap()
        .0;
    f.select(OWNER, serial);
    let _ = f.drain(0.0);
    assert!(f.drop(serial, false, 1.0));
    let events = wire_events(&mut f, 1.0);
    assert!(
        events
            .iter()
            .all(|(_, w)| !matches!(w, Wire::Cancel(_) | Wire::Cooldown(_)))
    );
    assert!(
        events
            .iter()
            .any(|(c, w)| *c == OWNER && matches!(w, Wire::Refresh(_)))
    );
    assert!(
        f.session
            .inventories()
            .unwrap()
            .items(OWNER)
            .iter()
            .all(|(_, t)| *t != item::GUN_FSP9)
    );
    assert!(
        f.session
            .inventories()
            .unwrap()
            .firearms
            .get(serial)
            .is_some()
    );
    assert!(
        f.session
            .pickup_views(&f.world)
            .iter()
            .any(|pickup| pickup.serial == serial)
    );
    assert_eq!(
        f.session
            .cleanup_items(usize::MAX, &mut f.world, &mut f.server, 2.0),
        1
    );
    assert!(
        f.session
            .inventories()
            .unwrap()
            .firearms
            .get(serial)
            .is_none()
    );
}
