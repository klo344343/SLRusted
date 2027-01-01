//! Network objects for floor pickups selected by the map distributor.

use serde_json::json;
use sl_mapgen::pickups::SpawnedPickup;
use sl_net::world::NetObject;
use sl_proto::{ObjectTemplate, Schema};

use crate::objects::{ObjectError, instantiate, set_sync_var};

use crate::inventory::{Inventories, item};
use crate::players::Players;
use crate::roles::PlayerRole;
use crate::scp330::Candy;
use crate::waypoints::Waypoints;
use mirror_proto::component::ListChange;
use mirror_proto::{NetworkReader, NetworkWriter, RemoteCall, function_hash, message_id, pack};
use sl_net::server::RELIABLE;
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer};
use sl_physics::PhysicsWorld;
use sl_physics::dynamics::{Dynamics, Motion};
use std::collections::{BTreeSet, HashMap};

mod scp244;

pub const SEARCH_REQUEST: &str = "InventorySystem.Searching.SearchRequest";
pub const SEARCH_SESSION: &str = "InventorySystem.Searching.SearchSession";

pub(crate) enum SearchMessage {
    Abort(u8),
    Request { id: u8, target: u32 },
}

impl SearchMessage {
    pub(crate) fn read(kind: u16, payload: &[u8]) -> Option<Self> {
        let mut reader = NetworkReader::new(payload);
        let id = reader.read_u8().ok()?;
        let message = if kind == message_id(SEARCH_INVALIDATION) {
            Self::Abort(id)
        } else if kind == message_id(SEARCH_REQUEST) {
            let target = reader.read_u32().ok()?;
            let initial = reader.read_f64().ok()?;
            let finish = reader.read_f64().ok()?;
            if !initial.is_finite() || !finish.is_finite() {
                return None;
            }
            Self::Request { id, target }
        } else {
            return None;
        };
        (reader.remaining() == 0).then_some(message)
    }

    pub(crate) fn invalidate(server: &mut MirrorServer, conn: ConnectionId, id: u8, now: f64) {
        server.send_packed(
            conn,
            &pack(message_id(SEARCH_INVALIDATION), &[id]),
            RELIABLE,
            now,
        );
    }

    pub(crate) fn promise(
        server: &mut MirrorServer,
        conn: ConnectionId,
        target: u32,
        now: f64,
        finish: f64,
    ) {
        let mut writer = NetworkWriter::new();
        writer.write_u32(target).write_f64(now).write_f64(finish);
        server.send_packed(
            conn,
            &pack(message_id(SEARCH_SESSION), writer.as_bytes()),
            RELIABLE,
            now,
        );
    }
}
pub const SEARCH_INVALIDATION: &str = "InventorySystem.Searching.SearchInvalidation";
pub const PHYSICS_RPC: &str = "System.Void InventorySystem.Items.Pickups.ItemPickupBase::SendPhysicsModuleRpc(System.ArraySegment`1<System.Byte>)";
/// `PickupStandardPhysics.UpdateCooldown`.
pub(crate) const PHYSICS_SYNC_INTERVAL: f64 = 0.25;
/// `PickupStandardPhysics.MinWeight`.
pub(crate) const MIN_PHYSICS_WEIGHT: f32 = 0.001;

#[derive(Clone, Default)]
pub(crate) struct MotionSync {
    next_update: f64,
    sequence: u8,
    previous_speed_squared: f32,
    ever_decelerated: bool,
    sleeping: bool,
}

pub(crate) struct MotionDelivery {
    pub(crate) snapshot_only: bool,
    pub(crate) frozen: bool,
}

impl MotionSync {
    /// The spawn carries sequence zero. The first active update is due immediately;
    /// the periodic deadline starts when that update is sent.
    pub(crate) fn after_spawn() -> Self {
        Self {
            sequence: 1,
            ..Default::default()
        }
    }

    pub(crate) fn observe(&mut self, motion: Motion, now: f64) -> Option<MotionDelivery> {
        self.observe_with_freeze_policy(motion, now, false)
    }

    pub(crate) fn observe_with_freeze_policy(
        &mut self,
        motion: Motion,
        now: f64,
        freeze_only_when_sleeping: bool,
    ) -> Option<MotionDelivery> {
        let speed_squared = crate::geometry::dot(motion.velocity, motion.velocity);
        self.ever_decelerated |= motion.sleeping || speed_squared < self.previous_speed_squared;
        self.previous_speed_squared = speed_squared;
        let running_update = !motion.sleeping && (self.sleeping || now >= self.next_update);
        let stopped = motion.sleeping && !self.sleeping;
        self.sleeping = motion.sleeping;
        if running_update {
            self.next_update = now + PHYSICS_SYNC_INTERVAL;
        }
        (running_update || stopped).then_some(MotionDelivery {
            snapshot_only: stopped,
            // `PickupStandardPhysics.UnfreezeVelocitySqr`.
            frozen: motion.sleeping
                || (!freeze_only_when_sleeping && self.ever_decelerated && speed_squared < 6.25),
        })
    }

    pub(crate) fn next_sequence(&mut self) -> u8 {
        let sequence = self.sequence;
        self.sequence = sequence.wrapping_add(1);
        sequence
    }
}

struct Pickup {
    item: i32,
    serial: u16,
    weight: f32,
    component: usize,
    info_index: usize,
    flags: u8,
    from_locker: bool,
    radio_fields: Option<(usize, usize)>,
    ammo_index: Option<usize>,
    scp1576_horn_index: Option<usize>,
    initial_motion: Option<Motion>,
    ordinary_inventory_drop: bool,
    motion_sync: Option<MotionSync>,
    attachment_code: u32,
}

/// A `TimedGrenadePickup` that `TimedGrenadePickup.OnExplosionDetected` accepted: the caller
/// replaces it with the item's activated projectile (`ExplosionGrenade` chain reactions).
#[derive(Clone, Copy, Debug)]
pub(crate) struct TriggeredGrenade {
    pub(crate) net_id: u32,
    pub(crate) item: i32,
    pub(crate) serial: u16,
    pub(crate) position: [f32; 3],
    pub(crate) rotation: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
pub struct PickupView {
    pub net_id: u32,
    pub item_type: i32,
    pub serial: u16,
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub locked: bool,
    pub saved_ammo: Option<u16>,
}

#[derive(Clone, Copy)]
struct Search {
    id: u8,
    target: u32,
    finish: f64,
}

#[derive(Default)]
pub struct Searches {
    schema: Option<std::sync::Arc<Schema>>,
    catalog: HashMap<i32, (ObjectTemplate, Option<f32>)>,
    pickups: HashMap<u32, Pickup>,
    /// Pickup transform parent, retained across waypoint deactivation.
    locker_parents: HashMap<u32, u8>,
    new_pickups: BTreeSet<u32>,
    active: HashMap<ConnectionId, Search>,
    last_request: HashMap<ConnectionId, f64>,
    objective_blacklisted_serials: std::collections::HashSet<u16>,
    objective_pickups: Vec<(ConnectionId, i32)>,
    collected_pickups: Vec<u32>,
    candy_pickups: HashMap<u32, Vec<Candy>>,
    jar_settings: HashMap<i32, std::sync::Arc<crate::scp244::Settings>>,
    jars: HashMap<u32, scp244::Jar>,
    pending_bodies: BTreeSet<u32>,
    removed_bodies: Vec<u32>,
    /// `ItemPickupBase.PreviousOwner` of dropped items.
    previous_owners: HashMap<u32, (ConnectionId, crate::damage::Attacker)>,
}

impl Searches {
    pub fn with_schema(schema: std::sync::Arc<Schema>) -> Self {
        Self {
            schema: Some(schema),
            ..Default::default()
        }
    }

    /// The id of the player's active search, if any (`SearchSessionPipe.Session`).
    pub fn active_id(&self, conn: ConnectionId) -> Option<u8> {
        self.active.get(&conn).map(|s| s.id)
    }

    /// Every running search and its pickup, for the events that destroy pickups mid-search.
    pub(crate) fn active_searches(&self) -> impl Iterator<Item = (ConnectionId, u32)> + '_ {
        self.active
            .iter()
            .map(|(&conn, search)| (conn, search.target))
    }

    /// Completed ordinary pickups eligible for `ScpItemPickupObjective`.
    pub fn take_objective_pickups(&mut self) -> Vec<(ConnectionId, i32)> {
        std::mem::take(&mut self.objective_pickups)
    }

    /// Pickup `net_id`s removed from the world by collection since the last call (used to notify
    /// `Lockers` / `MicroHIDPedestal`).
    pub fn take_collected_pickups(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.collected_pickups)
    }

    pub fn reset_objectives(&mut self) {
        self.objective_blacklisted_serials.clear();
        self.objective_pickups.clear();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn drop_item(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        position: [f32; 3],
        inventories: &mut Inventories,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        waypoints: &Waypoints,
        drop_reason: i32,
    ) -> Option<u32> {
        self.drop_item_with_motion(
            conn,
            serial,
            position,
            None,
            inventories,
            players,
            world,
            server,
            now,
            waypoints,
            drop_reason,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn drop_item_with_motion(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        position: [f32; 3],
        motion: Option<Motion>,
        inventories: &mut Inventories,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        waypoints: &Waypoints,
        drop_reason: i32,
    ) -> Option<u32> {
        self.drop_item_with_state(
            conn,
            serial,
            position,
            motion,
            false,
            inventories,
            players,
            world,
            server,
            now,
            waypoints,
            drop_reason,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn drop_item_with_state(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        position: [f32; 3],
        motion: Option<Motion>,
        deploy_jar: bool,
        inventories: &mut Inventories,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        waypoints: &Waypoints,
        drop_reason: i32,
    ) -> Option<u32> {
        let schema = self.schema.as_ref()?;
        let item_type = inventories.item_by_serial(conn, serial)?;
        if inventories.on_before_drop(serial, item_type) == crate::firearms::DropAction::Destroy {
            if !inventories.allow_holster(serial) {
                return None;
            }
            // `ParticleDisruptor.ServerDestroyItem`: the broken marker goes out before the
            // item leaves the inventory.
            if item_type == item::PARTICLE_DISRUPTOR {
                inventories.push_effects(
                    conn,
                    serial,
                    item_type,
                    vec![crate::firearms::disruptor::State::broken_rpc(serial)],
                );
            }
            inventories.consume(conn, serial, players, world, server, now);
            return None;
        }
        let (template, default_weight) = self.catalog.get(&item_type)?.clone();
        let weight = inventories.pickup_weight(serial, default_weight);
        let pickup = SpawnedPickup {
            item_type,
            position,
            rotation: motion.map_or([0.0, 0.0, 0.0, 1.0], |motion| motion.rotation),
            weight,
            locked: false,
            source: sl_mapgen::pickups::PickupSource::Spawnpoint("dropped".into()),
            deferred: None,
        };
        let mut object = instantiate_pickup(schema, &template, &pickup, serial, waypoints).ok()?;
        inventories
            .apply_pickup_state(schema, &template, &mut object, serial)
            .ok()?;
        if deploy_jar {
            set_sync_var(
                schema,
                &template,
                &mut object,
                crate::scp244::PICKUP,
                "_syncState",
                json!(crate::scp244::State::Active as u8),
            )
            .ok()?;
        }
        // The dropped item is about to become a live floor pickup; keep its serial reserved
        // across allocator wrap until it is collected or destroyed. Reserve before releasing
        // from the inventory so a failed reservation leaves the item carried.
        if !inventories.reserve_pickup_serial(serial) {
            return None;
        }
        if inventories
            .release_item(conn, serial, players, world, server, now, drop_reason)
            .is_none()
        {
            inventories.release_pickup_serial(serial);
            return None;
        }
        let id = world.spawn(server, object, None, now);
        inventories.patch_drop_net_id(conn, serial, id);
        // `Inventory.CmdDropItem` performs the throw after spawning the pickup at the owner's
        // position. Keep the SyncList at its initial pose until standard physics sends an update.
        if let Some(motion) = motion
            && let Some(object) = world.get_mut(id)
        {
            object.position = motion.position;
        }
        self.register(world, id, &template);
        if inventories.firearms.disruptor_pickup_locked(serial) {
            self.set_locked(world, id, true);
        }
        if item_type == item::SCP330 {
            self.set_pickup_candies(id, inventories.take_candies(serial));
        }
        if let Some(pickup) = self.pickups.get_mut(&id) {
            pickup.initial_motion = motion;
            pickup.ordinary_inventory_drop = !deploy_jar
                && motion.is_some_and(|motion| {
                    motion.velocity == [0.0; 3] && motion.angular_velocity == [0.0; 3]
                });
            pickup.attachment_code = inventories
                .firearms
                .attachment_code(serial)
                .unwrap_or_default();
        }
        Some(id)
    }

    /// `Inventory.CmdDropAmmo` → `ServerDropAmmo(type, amount, checkMinimals: true)`.
    #[allow(clippy::too_many_arguments)]
    pub fn drop_ammo(
        &mut self,
        conn: ConnectionId,
        item_type: i32,
        amount: u16,
        position: [f32; 3],
        inventories: &mut Inventories,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        waypoints: &Waypoints,
    ) -> Vec<u32> {
        self.drop_ammo_inner(
            conn,
            item_type,
            amount,
            true,
            position,
            inventories,
            players,
            world,
            server,
            now,
            waypoints,
        )
    }

    /// `ServerDropEverything` and the other whole-inventory drops: no `checkMinimals`.
    #[allow(clippy::too_many_arguments)]
    pub fn drop_ammo_all(
        &mut self,
        conn: ConnectionId,
        item_type: i32,
        amount: u16,
        position: [f32; 3],
        inventories: &mut Inventories,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        waypoints: &Waypoints,
    ) -> Vec<u32> {
        self.drop_ammo_inner(
            conn,
            item_type,
            amount,
            false,
            position,
            inventories,
            players,
            world,
            server,
            now,
            waypoints,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn drop_ammo_inner(
        &mut self,
        conn: ConnectionId,
        item_type: i32,
        amount: u16,
        check_minimals: bool,
        position: [f32; 3],
        inventories: &mut Inventories,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        waypoints: &Waypoints,
    ) -> Vec<u32> {
        let (Some(schema), Some((template, _)), true) = (
            self.schema.clone(),
            self.catalog.get(&item_type).cloned(),
            inventories.is_ammo(item_type),
        ) else {
            return Vec::new();
        };
        let reserve = inventories.reserve_ammo(conn, item_type);
        if reserve == 0 {
            return Vec::new();
        }
        let mut to_drop = amount.min(reserve);
        let default_saved = inventories.ammo_drop_amount(item_type);
        if check_minimals {
            // `ServerDropAmmo`: only raise a small manual drop when the reserve is above the
            // half-stack minimum of the pickup drop model.
            let minimum = default_saved / 2;
            if to_drop < minimum && reserve > minimum {
                to_drop = minimum;
            }
        }
        if to_drop == 0 {
            return Vec::new();
        }
        // `AmmoPickup.MaxAmmo` limits each spawned pickup; `AmmoItem.Weight` uses the drop
        // model's `SavedAmmo`, not the amount being dropped.
        let max_ammo = inventories.ammo_pickup_max(item_type).max(1);
        let weight = 0.25 + default_saved as f32 * 0.01;
        let pickup = SpawnedPickup {
            item_type,
            position,
            rotation: [0.0, 0.0, 0.0, 1.0],
            weight: Some(weight),
            locked: false,
            source: sl_mapgen::pickups::PickupSource::Spawnpoint("dropped ammo".into()),
            deferred: None,
        };
        let Some(component) = template
            .behaviours
            .iter()
            .find(|b| b.sync_var_index("SavedAmmo").is_some())
        else {
            return Vec::new();
        };
        let script = component.script.clone();
        let mut remaining = to_drop;
        let mut objects = Vec::new();
        let mut reserved_serials = Vec::new();
        fn release_reserved(inventories: &mut Inventories, serials: &mut Vec<u16>) {
            for serial in serials.drain(..) {
                inventories.release_pickup_serial(serial);
            }
        }
        while remaining > 0 {
            let chunk = remaining.min(max_ammo);
            // `ServerDropAmmo` passes serial 0 to `PickupSyncInfo`; its constructor replaces
            // that with `ItemSerialGenerator.GenerateNext()` for each spawned stack.
            let serial = inventories.next_serial();
            if serial == 0 || !inventories.reserve_pickup_serial(serial) {
                release_reserved(inventories, &mut reserved_serials);
                return Vec::new();
            }
            reserved_serials.push(serial);
            let Ok(mut object) = instantiate_pickup(&schema, &template, &pickup, serial, waypoints)
            else {
                release_reserved(inventories, &mut reserved_serials);
                return Vec::new();
            };
            if set_sync_var(
                &schema,
                &template,
                &mut object,
                &script,
                "SavedAmmo",
                json!(chunk),
            )
            .is_err()
            {
                release_reserved(inventories, &mut reserved_serials);
                return Vec::new();
            }
            objects.push(object);
            remaining -= chunk;
        }
        if !inventories.remove_ammo(conn, item_type, to_drop, players, world, server, now) {
            release_reserved(inventories, &mut reserved_serials);
            return Vec::new();
        }
        objects
            .into_iter()
            .map(|object| {
                let id = world.spawn(server, object, None, now);
                self.register(world, id, &template);
                id
            })
            .collect()
    }
    pub fn add_template(&mut self, item_type: i32, template: ObjectTemplate, weight: Option<f32>) {
        self.catalog.insert(item_type, (template, weight));
    }

    pub(crate) fn pickup_asset_ids(&self) -> Vec<u32> {
        self.catalog
            .values()
            .map(|(template, _)| template.asset_id)
            .collect()
    }

    pub(crate) fn has_drop_template(&self, item_type: i32) -> bool {
        self.catalog.contains_key(&item_type)
    }

    /// `InventoryItemProvider.SpawnPreviousInventoryPickups`: armor stays on the ground.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn reclaim_after_escape(
        &mut self,
        conn: ConnectionId,
        net_id: u32,
        inventories: &mut Inventories,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(pickup) = self.pickups.get(&net_id) else {
            return;
        };
        if pickup.item == item::SCP330 {
            self.collect_candy_pickup(
                conn,
                net_id,
                inventories,
                players,
                world,
                server,
                now,
                crate::inventory::item_event::SOURCE_ESCAPE_RECLAIM,
            );
        } else if !inventories.is_armor(pickup.item)
            && inventories.collect_tracked(
                conn,
                pickup.serial,
                pickup.item,
                false,
                players,
                world,
                server,
                now,
                net_id,
                crate::inventory::item_event::SOURCE_ESCAPE_RECLAIM,
            )
        {
            self.remove_tracked(net_id);
            world.destroy(server, net_id, now);
        }
    }

    /// `ExplosionGrenade.Explode`'s `IExplosionTrigger` half. `OnExplosionDetected` ignores the
    /// blast past 40 % of its radius and anything behind the throw blocker mask; accepted
    /// pickups are replaced by their projectile on the next `TimedGrenadePickup.Update`.
    pub(crate) fn explosion_triggers(
        &self,
        center: [f32; 3],
        max_radius: f32,
        is_grenade: impl Fn(i32) -> bool,
        blocker: u32,
        physics: Option<&PhysicsWorld>,
        world: &World,
    ) -> Vec<TriggeredGrenade> {
        if max_radius <= 0.0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (&net_id, pickup) in &self.pickups {
            if !is_grenade(pickup.item) {
                continue;
            }
            // `InventoryItemLoader.AvailableItems[item] is ThrowableItem`: the pickup prefab
            // carries `TimedGrenadePickup`, which the other projectile pickups do not.
            let timed = self.catalog.get(&pickup.item).is_some_and(|(template, _)| {
                template
                    .behaviours
                    .iter()
                    .any(|b| b.script.ends_with("TimedGrenadePickup"))
            });
            if !timed {
                continue;
            }
            let Some(object) = world.get(net_id) else {
                continue;
            };
            let distance = crate::geometry::length(crate::geometry::sub(object.position, center));
            if distance / max_radius > 0.4 {
                continue;
            }
            if physics.is_some_and(|p| p.linecast(object.position, center, blocker)) {
                continue;
            }
            out.push(TriggeredGrenade {
                net_id,
                item: pickup.item,
                serial: pickup.serial,
                position: object.position,
                rotation: object.rotation,
            });
        }
        out
    }

    pub fn template(&self, item_type: i32) -> Option<&(ObjectTemplate, Option<f32>)> {
        self.catalog.get(&item_type)
    }

    pub(crate) fn set_pickup_candies(&mut self, id: u32, candies: Vec<Candy>) {
        self.candy_pickups.insert(id, candies);
    }

    /// Sets a freshly placed pickup's launch motion (`Scp956DamageHandler`'s candy scatter);
    /// the physics body takes it when the body is built.
    pub(crate) fn set_initial_motion(&mut self, id: u32, motion: Motion) {
        if let Some(pickup) = self.pickups.get_mut(&id) {
            pickup.initial_motion = Some(motion);
            pickup.ordinary_inventory_drop = false;
            self.pending_bodies.insert(id);
        }
    }

    /// `Scp330SearchCompletor.Complete`: a partial pickup remains on the floor.
    #[allow(clippy::too_many_arguments)]
    fn collect_candy_pickup(
        &mut self,
        conn: ConnectionId,
        net_id: u32,
        inventories: &mut Inventories,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        source: i32,
    ) -> bool {
        let Some((pickup, candies)) = self
            .pickups
            .get(&net_id)
            .zip(self.candy_pickups.get_mut(&net_id))
        else {
            return false;
        };
        let serial = pickup.serial;
        if !inventories.collect_candies(
            conn,
            serial,
            candies,
            players,
            world,
            server,
            now,
            net_id,
            source,
        ) {
            return false;
        }
        if candies.is_empty() {
            self.remove_tracked(net_id);
            self.collected_pickups.push(net_id);
            inventories.release_pickup_serial(serial);
            world.destroy(server, net_id, now);
        } else {
            self.busy(world, net_id, false);
        }
        true
    }

    pub(crate) fn take_new_pickup(&mut self) -> Option<u32> {
        self.new_pickups.pop_first()
    }

    pub(crate) fn pickup_place(&self, world: &World, id: u32) -> Option<(i32, [f32; 3])> {
        Some((self.pickups.get(&id)?.item, world.get(id)?.position))
    }

    pub fn pickup_views(&self, world: &World) -> Vec<PickupView> {
        self.pickups
            .iter()
            .filter_map(|(&id, p)| {
                let object = world.get(id)?;
                let saved_ammo = p.ammo_index.and_then(|i| {
                    NetworkReader::new(object.components[p.component].state().sync_vars.get(i))
                        .read_u16()
                        .ok()
                });
                Some(PickupView {
                    net_id: id,
                    item_type: p.item,
                    serial: p.serial,
                    position: object.position,
                    rotation: object.rotation,
                    locked: p.flags & 1 != 0,
                    saved_ammo,
                })
            })
            .collect()
    }

    /// Retires a pickup and returns the serial that the owner must release. A transfer uses
    /// `remove_tracked` instead and keeps the serial state alive.
    pub(crate) fn forget_pickup(&mut self, id: u32) -> Option<u16> {
        let serial = self.pickup_serial(id);
        self.remove_tracked(id);
        self.active.retain(|_, s| s.target != id);
        serial
    }

    pub(crate) fn pickup_motion_sync(&self, id: u32) -> Option<MotionSync> {
        self.pickups.get(&id)?.motion_sync.clone()
    }

    pub(crate) fn set_previous_owner(
        &mut self,
        id: u32,
        conn: ConnectionId,
        attacker: crate::damage::Attacker,
    ) {
        if self.pickups.contains_key(&id) {
            self.previous_owners.insert(id, (conn, attacker));
        }
    }

    pub(crate) fn previous_owner(
        &self,
        id: u32,
    ) -> Option<&(ConnectionId, crate::damage::Attacker)> {
        self.previous_owners.get(&id)
    }

    pub(crate) fn pickup_item(&self, net_id: u32) -> Option<i32> {
        self.pickups.get(&net_id).map(|p| p.item)
    }
    pub(crate) fn tracked_pickup_weight(&self, net_id: u32) -> Option<f32> {
        self.pickups.get(&net_id).map(|p| p.weight)
    }
    pub(crate) fn pickup_serial(&self, net_id: u32) -> Option<u16> {
        self.pickups.get(&net_id).map(|p| p.serial)
    }
    /// Reverse lookup for destruction by serial. Linear scan over live
    /// pickups; only used by explicit destroy operations.
    pub(crate) fn net_id_for_serial(&self, serial: u16) -> Option<u32> {
        self.pickups
            .iter()
            .find(|(_, pickup)| pickup.serial == serial)
            .map(|(&net_id, _)| net_id)
    }
    pub(crate) fn pickup_component(&self, net_id: u32) -> Option<usize> {
        self.pickups.get(&net_id).map(|p| p.component)
    }
    pub(crate) fn pickup_ammo_index(&self, net_id: u32) -> Option<usize> {
        self.pickups.get(&net_id).and_then(|p| p.ammo_index)
    }
    pub(crate) fn pickup_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.pickups.keys().copied()
    }

    pub(crate) fn pickup_locked(&self, net_id: u32) -> bool {
        self.pickups
            .get(&net_id)
            .is_none_or(|pickup| pickup.flags & 1 != 0)
    }
    pub(crate) fn saved_ammo(&self, world: &World, net_id: u32) -> Option<u16> {
        let component = self.pickup_component(net_id)?;
        let ammo_index = self.pickup_ammo_index(net_id)?;
        let object = world.get(net_id)?;
        let mut reader = mirror_proto::NetworkReader::new(
            object.components[component]
                .state()
                .sync_vars
                .get(ammo_index),
        );
        reader.read_u16().ok()
    }
    pub(crate) fn set_saved_ammo(&mut self, world: &mut World, net_id: u32, amount: u16) -> bool {
        let Some(component) = self.pickup_component(net_id) else {
            return false;
        };
        let Some(ammo_index) = self.pickup_ammo_index(net_id) else {
            return false;
        };
        let Some(object) = world.get_mut(net_id) else {
            return false;
        };
        object.components[component]
            .state_mut()
            .sync_vars
            .set(ammo_index, amount.to_le_bytes().to_vec());
        true
    }
    pub(crate) fn remove_tracked(&mut self, id: u32) {
        self.jars.remove(&id);
        self.untrack_pickup(id);
    }

    fn untrack_pickup(&mut self, id: u32) {
        self.candy_pickups.remove(&id);
        self.pending_bodies.remove(&id);
        self.new_pickups.remove(&id);
        self.previous_owners.remove(&id);
        if let Some(pickup) = self.pickups.remove(&id)
            && pickup.motion_sync.is_some()
        {
            self.removed_bodies.push(id);
        }
    }

    pub fn register(&mut self, world: &World, net_id: u32, template: &ObjectTemplate) {
        if self.pickups.contains_key(&net_id) {
            return;
        }
        let Some(object) = world.get(net_id) else {
            return;
        };
        let Some((component, info_index)) = template
            .behaviours
            .iter()
            .enumerate()
            .find_map(|(c, b)| b.sync_var_index("Info").map(|i| (c, i)))
        else {
            return;
        };
        let mut r = NetworkReader::new(
            object.components[component]
                .state()
                .sync_vars
                .get(info_index),
        );
        let (Ok(item), Ok(serial), Ok(weight), Ok(flags)) =
            (r.read_i8(), r.read_u16(), r.read_f32(), r.read_u8())
        else {
            return;
        };
        self.pickups.insert(
            net_id,
            Pickup {
                item: item as i32,
                serial,
                weight,
                component,
                info_index,
                flags,
                from_locker: false,
                radio_fields: template.behaviours[component]
                    .sync_var_index("SavedEnabled")
                    .zip(template.behaviours[component].sync_var_index("SavedRange")),
                ammo_index: template.behaviours[component].sync_var_index("SavedAmmo"),
                scp1576_horn_index: (template.behaviours[component].script
                    == crate::scp1576::PICKUP)
                    .then(|| {
                        template.behaviours[component].sync_var_index(crate::scp1576::PICKUP_HORN)
                    })
                    .flatten(),
                initial_motion: None,
                ordinary_inventory_drop: false,
                motion_sync: None,
                attachment_code: 0,
            },
        );
        self.pending_bodies.insert(net_id);
        self.new_pickups.insert(net_id);
        self.register_jar(net_id, item as i32, template, object);
    }

    /// OnAdded reads the stored byte before the pickup is destroyed.
    pub(crate) fn recover_scp1576_horn(
        &self,
        id: u32,
        inventories: &mut Inventories,
        world: &World,
    ) {
        let Some(pickup) = self.pickups.get(&id).filter(|p| p.item == item::SCP1576) else {
            return;
        };
        let horn = pickup
            .scp1576_horn_index
            .and_then(|index| {
                world.get(id)?.components[pickup.component]
                    .state()
                    .sync_vars
                    .get(index)
                    .first()
                    .copied()
            })
            .unwrap_or_default();
        inventories.restore_scp1576_horn(pickup.serial, horn);
    }

    pub fn mark_from_locker(&mut self, net_id: u32) {
        if let Some(p) = self.pickups.get_mut(&net_id) {
            p.from_locker = true;
        }
    }

    pub(crate) fn set_attachment_code(&mut self, net_id: u32, attachment_code: u32) {
        if let Some(pickup) = self.pickups.get_mut(&net_id) {
            pickup.attachment_code = attachment_code;
        }
    }

    pub(crate) fn update_attachment_body(
        &mut self,
        id: u32,
        code: u32,
        world: &World,
        dynamics: Option<&mut Dynamics>,
    ) {
        let Some(pickup) = self.pickups.get_mut(&id) else {
            return;
        };
        if pickup.attachment_code == code {
            return;
        }
        pickup.attachment_code = code;
        if let (Some(dynamics), Some(object)) = (dynamics, world.get(id)) {
            dynamics.update_pickup_attachments(id, object.asset_id, pickup.item, code);
        }
    }

    pub(crate) fn transport_locker_pickups(
        &self,
        waypoint: u8,
        before: crate::waypoints::LockerFrame,
        after: crate::waypoints::LockerFrame,
        world: &mut World,
        mut dynamics: Option<&mut Dynamics>,
    ) {
        if before.pose == after.pose {
            return;
        }
        let Some(inverse) = before.pose.inverse() else {
            return;
        };
        let delta = after.pose.then(&inverse);
        let rotation = sl_physics::math::q_from_affine(&delta);
        for (&id, _) in self
            .locker_parents
            .iter()
            .filter(|(_, parent)| **parent == waypoint)
        {
            let Some(object) = world.get_mut(id) else {
                continue;
            };
            let motion = dynamics
                .as_deref()
                .and_then(|sim| sim.motion(id))
                .unwrap_or_else(|| Motion::at(object.position, object.rotation));
            object.position = delta.point(motion.position);
            object.rotation = crate::geometry::multiply(rotation, motion.rotation);
            if let Some(sim) = dynamics.as_deref_mut() {
                sim.transport_pickup(id, object.position, object.rotation, rotation);
            }
        }
    }

    /// `LockerWaypoint.AdoptPickups`: the position and pickup collider must overlap the bounds.
    pub(crate) fn adopt_locker_pickups(
        &mut self,
        waypoint: u8,
        frame: crate::waypoints::LockerFrame,
        world: &World,
        dynamics: Option<&Dynamics>,
    ) {
        let (center, extents) = frame.bounds();
        for &id in self.pickups.keys() {
            let Some(object) = world.get(id) else {
                continue;
            };
            let motion = dynamics
                .and_then(|sim| sim.motion(id))
                .unwrap_or_else(|| Motion::at(object.position, object.rotation));
            if frame.contains(motion.position)
                && (self.pending_bodies.contains(&id)
                    || dynamics.is_none_or(|sim| {
                        sim.locker_pickup_intersects_box(id, center, extents)
                            .unwrap_or(false)
                    }))
            {
                self.locker_parents.insert(id, waypoint);
            }
        }
    }

    /// `LockerWaypoint.RevalidateAdoptedPickups`, called on both state changes.
    pub(crate) fn revalidate_locker_pickups(
        &mut self,
        waypoint: u8,
        frame: crate::waypoints::LockerFrame,
        world: &World,
        mut dynamics: Option<&mut Dynamics>,
    ) {
        self.locker_parents.retain(|&id, parent| {
            if *parent != waypoint {
                return true;
            }
            let Some(object) = world.get(id) else {
                return false;
            };
            let position = dynamics
                .as_deref()
                .and_then(|sim| sim.motion(id))
                .map_or(object.position, |m| m.position);
            if !frame.contains(position) {
                return false;
            }
            if let Some(sim) = dynamics.as_deref_mut() {
                sim.wake_pickup(id);
            }
            true
        });
    }

    /// Builds per-observer spawn snapshots without changing the shared SyncList or sequence.
    /// The snapshot does not depend on a locker waypoint assignment.
    pub(crate) fn locker_late_join_snapshots(
        &self,
        world: &World,
        dynamics: Option<&Dynamics>,
        waypoints: &Waypoints,
    ) -> Vec<(u32, usize, Vec<u8>)> {
        self.pickups
            .iter()
            .filter_map(|(&id, pickup)| {
                if !pickup.from_locker && !self.locker_parents.contains_key(&id) {
                    return None;
                }
                let object = world.get(id)?;
                let motion = dynamics
                    .and_then(|sim| sim.motion(id))
                    .unwrap_or_else(|| Motion::at(object.position, object.rotation));
                let sequence = pickup
                    .motion_sync
                    .as_ref()
                    .map_or(0, |sync| sync.sequence.wrapping_sub(1));
                let mut writer = NetworkWriter::new();
                if !write_relative_motion(
                    &mut writer,
                    sequence,
                    motion,
                    motion.sleeping,
                    waypoints,
                    waypoints.relative_static(motion.position),
                ) {
                    return None;
                }
                Some((id, pickup.component, writer.into_bytes()))
            })
            .collect()
    }

    pub fn sync_bodies(&mut self, sim: &mut Dynamics, world: &World, waypoints: &Waypoints) {
        self.remove_bodies(sim);
        while let Some(id) = self.pending_bodies.pop_first() {
            let (Some(pickup), Some(object)) = (self.pickups.get_mut(&id), world.get(id)) else {
                continue;
            };
            let motion = pickup
                .initial_motion
                .take()
                .unwrap_or_else(|| Motion::at(object.position, object.rotation));
            let continuous = motion.velocity != [0.0; 3];
            let motion = waypoints.spawn_motion(motion);
            let mass = Some(pickup.weight.max(MIN_PHYSICS_WEIGHT));
            let variant = Some((pickup.item, pickup.attachment_code));
            let spawned = if pickup.ordinary_inventory_drop
                && !pickup.from_locker
                && !self.locker_parents.contains_key(&id)
            {
                sim.spawn_inventory_drop(id, object.asset_id, motion, mass, variant)
            } else {
                sim.spawn_item(id, object.asset_id, motion, mass, continuous, variant)
            };
            if spawned {
                if matches!(pickup.item, item::SCP018 | item::SCP2176) {
                    sim.watch(id);
                }
                pickup
                    .motion_sync
                    .get_or_insert_with(MotionSync::after_spawn);
            } else {
                pickup.motion_sync = None;
            }
        }
    }

    pub(crate) fn remove_bodies(&mut self, sim: &mut Dynamics) {
        for id in self.removed_bodies.drain(..) {
            sim.remove(id);
        }
    }

    /// `PickupStandardPhysics.UpdateServer`: periodic RPC while active, a SyncList snapshot
    /// on sleep, and an immediate update when the same rigid body wakes again.
    pub fn sync_motion(
        &mut self,
        id: u32,
        motion: Motion,
        waypoints: &Waypoints,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Option<u16> {
        let pickup = self.pickups.get_mut(&id)?;
        let sync = pickup.motion_sync.as_mut()?;
        let Some(object) = world.get_mut(id) else {
            return self.forget_pickup(id);
        };
        let (motion, relative) = waypoints.project_pickup(motion);
        object.position = motion.position;
        object.rotation = motion.rotation;
        let delivery = sync.observe(motion, now)?;
        let relative = waypoints
            .locker_relative(motion.position)
            .or(relative)
            .unwrap_or_else(|| waypoints.relative_static(motion.position));
        let mut snapshot = NetworkWriter::new();
        let in_range = write_relative_motion(
            &mut snapshot,
            sync.next_sequence(),
            motion,
            delivery.frozen,
            waypoints,
            relative,
        );
        if !in_range && !delivery.frozen {
            if sl_physics::dynamics::traced_item() == Some(id) {
                eprintln!(
                    "physics trace pickup_remove id={id} time={now:.6} cause=out_of_range relative={relative:?} position={:?}",
                    motion.position
                );
            }
            let serial = self.forget_pickup(id);
            world.destroy(server, id, now);
            return serial;
        }
        publish_motion(
            world,
            server,
            id,
            pickup.component as u8,
            PHYSICS_RPC,
            snapshot.as_bytes(),
            delivery.snapshot_only,
            now,
        );
        None
    }

    /// `Cleanup.ItemsCommand`: destroys up to `limit` spawned pickups (all with `usize::MAX`).
    pub fn cleanup_items(
        &mut self,
        limit: usize,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> usize {
        self.cleanup_items_retiring(limit, world, server, now, |_, _| {})
    }

    pub(crate) fn cleanup_items_retiring(
        &mut self,
        limit: usize,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        retired: impl FnMut(u32, u16),
    ) -> usize {
        let count = limit.min(self.pickups.len());
        let targets: Vec<u32> = self.pickups.keys().copied().take(count).collect();
        self.destroy_targets(&targets, world, server, now, retired)
    }

    pub(crate) fn destroy_one_retiring(
        &mut self,
        net_id: u32,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        retired: impl FnMut(u32, u16),
    ) -> bool {
        if !self.pickups.contains_key(&net_id) || world.get(net_id).is_none() {
            return false;
        }
        self.destroy_targets(&[net_id], world, server, now, retired) == 1
    }

    fn destroy_targets(
        &mut self,
        targets: &[u32],
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        mut retired: impl FnMut(u32, u16),
    ) -> usize {
        let searching: Vec<ConnectionId> = self
            .active
            .iter()
            .filter_map(|(&conn, search)| targets.contains(&search.target).then_some(conn))
            .collect();
        for conn in searching {
            self.cancel(conn, world, server, now);
        }
        for &net_id in targets {
            if let Some(serial) = self.pickup_serial(net_id) {
                retired(net_id, serial);
            }
            self.remove_tracked(net_id);
            world.destroy(server, net_id, now);
        }
        targets.len()
    }

    /// `AlphaWarheadController.Detonate`: SCP-244 pickups inside lift bounds are destroyed.
    pub(crate) fn destroy_scp244_pickups(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        waypoints: &Waypoints,
        retired: impl FnMut(u32, u16),
    ) -> usize {
        let targets: Vec<_> = self
            .pickups
            .iter()
            .filter_map(|(&net_id, pickup)| {
                (crate::scp244::is_jar(pickup.item)
                    && world
                        .get(net_id)
                        .is_some_and(|object| waypoints.inside_elevator(object.position)))
                .then_some(net_id)
            })
            .collect();
        self.destroy_targets(&targets, world, server, now, retired)
    }

    /// `PickupSyncInfo.Locked`: locked pickups cannot be searched (locker contents until their
    /// chamber first opens).
    pub fn set_locked(&mut self, world: &mut World, target: u32, locked: bool) {
        let Some(p) = self.pickups.get_mut(&target) else {
            return;
        };
        p.flags = (p.flags & !1) | locked as u8;
        if let Some(object) = world.get_mut(target) {
            let vars = &mut object.components[p.component].state_mut().sync_vars;
            let mut info = vars.get(p.info_index).to_vec();
            info[7] = (info[7] & !1) | locked as u8;
            vars.set(p.info_index, info);
        }
    }

    fn busy(&mut self, world: &mut World, target: u32, busy: bool) {
        let Some(p) = self.pickups.get(&target) else {
            return;
        };
        if let Some(object) = world.get_mut(target) {
            let vars = &mut object.components[p.component].state_mut().sync_vars;
            let mut info = vars.get(p.info_index).to_vec();
            info[7] = p.flags | if busy { 2 } else { 0 };
            vars.set(p.info_index, info);
        }
    }

    pub fn cancel(
        &mut self,
        conn: ConnectionId,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if let Some(s) = self.active.remove(&conn) {
            self.busy(world, s.target, false);
            SearchMessage::invalidate(server, conn, s.id, now);
        }
    }

    pub fn forget(&mut self, conn: ConnectionId) {
        self.last_request.remove(&conn);
        // The next update cancels the active search and unlocks its target once the role is gone.
    }

    fn valid(
        &self,
        conn: ConnectionId,
        target: u32,
        roles: &HashMap<ConnectionId, PlayerRole>,
        inventories: &Inventories,
        world: &World,
    ) -> bool {
        let Some(role) = roles.get(&conn) else {
            return false;
        };
        // HumanRole implements IInventoryRole; so does Scp3114Role, with CanPickupItem's
        // blacklist (SCP items, special weapons, the O5 and Facility Manager keycards).
        if role.role == crate::roles::role::SCP_953 {
            // Session checks TargetDisguiseSafe.InventoryEnabled on start and each tick.
            if !self
                .pickups
                .get(&target)
                .is_some_and(|p| inventories.scp953_can_pickup(p.item))
            {
                return false;
            }
        } else if !crate::roles::is_human(role.role) {
            if role.role != crate::roles::role::SCP_3114 {
                return false;
            }
            let Some(p) = self.pickups.get(&target) else {
                return false;
            };
            if matches!(p.item, item::KEYCARD_O5 | item::KEYCARD_FACILITY_MANAGER)
                || matches!(
                    inventories.item_category(p.item),
                    Some(
                        crate::inventory::category::SCP_ITEM
                            | crate::inventory::category::SPECIAL_WEAPON
                    )
                )
            {
                return false;
            }
        }
        let (Some(p), Some(object)) = (self.pickups.get(&target), world.get(target)) else {
            return false;
        };
        p.flags & 1 == 0
            && !inventories.contains_serial(p.serial)
            && (p.item != item::SCP330
                || self
                    .candy_pickups
                    .get(&target)
                    .is_some_and(|c| !c.is_empty()))
            && p.weight.is_finite()
            && p.weight >= 0.0
            && inventories.can_collect(conn, p.item)
            && role.position.iter().all(|v| v.is_finite())
            && object.position.iter().all(|v| v.is_finite())
            && crate::geometry::sqr_distance(role.position, object.position) <= 3.0 * 3.0 * 1.2
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_message(
        &mut self,
        conn: ConnectionId,
        id: u16,
        payload: &[u8],
        roles: &HashMap<ConnectionId, PlayerRole>,
        inventories: &Inventories,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        self.on_message_with_custody(
            conn,
            id,
            payload,
            false,
            roles,
            inventories,
            world,
            server,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_message_with_custody(
        &mut self,
        conn: ConnectionId,
        id: u16,
        payload: &[u8],
        disarmed: bool,
        roles: &HashMap<ConnectionId, PlayerRole>,
        inventories: &Inventories,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        self.on_message_with_modifiers(
            conn,
            id,
            payload,
            disarmed,
            1.0,
            roles,
            inventories,
            world,
            server,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_message_with_modifiers(
        &mut self,
        conn: ConnectionId,
        id: u16,
        payload: &[u8],
        disarmed: bool,
        search_multiplier: f32,
        roles: &HashMap<ConnectionId, PlayerRole>,
        inventories: &Inventories,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let Some(message) = SearchMessage::read(id, payload) else {
            return false;
        };
        match message {
            SearchMessage::Abort(id) if self.active_id(conn) == Some(id) => {
                self.cancel(conn, world, server, now);
            }
            SearchMessage::Abort(_) => {}
            SearchMessage::Request { id, target } => {
                self.start_search(
                    conn,
                    id,
                    target,
                    disarmed,
                    search_multiplier,
                    0.0,
                    roles,
                    inventories,
                    world,
                    server,
                    now,
                );
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_search(
        &mut self,
        conn: ConnectionId,
        request_id: u8,
        target: u32,
        disarmed: bool,
        search_multiplier: f32,
        search_addition: f32,
        roles: &HashMap<ConnectionId, PlayerRole>,
        inventories: &Inventories,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        if disarmed {
            self.cancel(conn, world, server, now);
            SearchMessage::invalidate(server, conn, request_id, now);
            return false;
        }
        if self
            .last_request
            .get(&conn)
            .is_some_and(|last| now - last < 0.1)
        {
            SearchMessage::invalidate(server, conn, request_id, now);
            return false;
        }
        self.last_request.insert(conn, now);
        self.cancel(conn, world, server, now);
        if !self.valid(conn, target, roles, inventories, world)
            || self.active.values().any(|s| s.target == target)
        {
            SearchMessage::invalidate(server, conn, request_id, now);
            return false;
        }
        // Use the server's clock and duration; client timestamps cannot complete a search early.
        let base = 0.245_f32 + 0.175_f32 * self.pickups[&target].weight;
        let duration =
            base * search_multiplier.max(0.0) + search_addition + self.jar_search_time(target);
        let finish = now + f64::from(duration);
        self.active.insert(
            conn,
            Search {
                id: request_id,
                target,
                finish,
            },
        );
        self.busy(world, target, true);
        SearchMessage::promise(server, conn, target, now, finish);
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        roles: &HashMap<ConnectionId, PlayerRole>,
        inventories: &mut Inventories,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        waypoints: &Waypoints,
    ) {
        for (target, p) in &self.pickups {
            if let (Some((enabled, range)), Some(state), Some(object)) = (
                p.radio_fields,
                inventories.radio_state(p.serial),
                world.get_mut(*target),
            ) {
                let vars = &mut object.components[p.component].state_mut().sync_vars;
                vars.set(enabled, vec![state.enabled as u8]);
                vars.set(range, vec![state.range]);
            }
        }
        let pending: Vec<_> = self.active.iter().map(|(&c, &s)| (c, s)).collect();
        for (conn, s) in pending {
            if !self.valid(conn, s.target, roles, inventories, world) {
                self.cancel(conn, world, server, now);
                continue;
            }
            if now < s.finish {
                continue;
            }
            let p = &self.pickups[&s.target];
            if p.item == item::SCP330 {
                if self.collect_candy_pickup(
                    conn,
                    s.target,
                    inventories,
                    players,
                    world,
                    server,
                    now,
                    crate::inventory::item_event::SOURCE_SEARCH,
                ) {
                    self.active.remove(&conn);
                } else {
                    self.cancel(conn, world, server, now);
                }
                continue;
            }
            if let Some(index) = p.ammo_index {
                let component = p.component;
                let item = p.item;
                let serial = p.serial;
                let Some(object) = world.get(s.target) else {
                    self.cancel(conn, world, server, now);
                    continue;
                };
                let amount =
                    NetworkReader::new(object.components[component].state().sync_vars.get(index))
                        .read_u16()
                        .unwrap_or(0);
                if amount == 0 {
                    // `AmmoSearchCompletor.Complete`: an empty pickup is destroyed even though
                    // it transfers no rounds.
                    self.active.remove(&conn);
                    self.remove_tracked(s.target);
                    inventories.release_pickup_serial(serial);
                    world.destroy(server, s.target, now);
                    continue;
                }
                let take =
                    inventories.collect_ammo(conn, item, amount, players, world, server, now);
                if take == 0 {
                    self.cancel(conn, world, server, now);
                    continue;
                }
                self.active.remove(&conn);
                if take == amount {
                    self.remove_tracked(s.target);
                    inventories.release_pickup_serial(serial);
                    world.destroy(server, s.target, now);
                } else if let Some(object) = world.get_mut(s.target) {
                    object.components[component]
                        .state_mut()
                        .sync_vars
                        .set(index, (amount - take).to_le_bytes().to_vec());
                    self.busy(world, s.target, false);
                }
                continue;
            }
            if inventories.is_armor(p.item)
                && let Some((old, _)) = inventories.worn_armor(conn)
            {
                let position = crate::geometry::add(roles[&conn].position, [0.0, 0.25, 0.0]);
                if self
                    .drop_item(
                        conn,
                        old,
                        position,
                        inventories,
                        players,
                        world,
                        server,
                        now,
                        waypoints,
                        crate::inventory::item_event::DROP_ARMOR_SWAP,
                    )
                    .is_none()
                {
                    self.cancel(conn, world, server, now);
                    continue;
                }
            }
            let p = &self.pickups[&s.target];
            let (serial, item, from_locker) = (p.serial, p.item, p.from_locker);
            let collected = if from_locker {
                inventories.collect_from_locker(conn, serial, item, players, world, server, now)
            } else {
                inventories.collect(conn, serial, item, players, world, server, now)
            };
            if collected {
                self.recover_scp1576_horn(s.target, inventories, world);
                inventories.patch_pickup_net_id(conn, serial, s.target);
                if inventories.is_scp_objective_item(item)
                    && self.objective_blacklisted_serials.insert(serial)
                {
                    self.objective_pickups.push((conn, item));
                }
                self.active.remove(&conn);
                self.collected_pickups.push(s.target);
                if !self.hide_jar(s.target, crate::scp244::State::PickedUp, world) {
                    self.remove_tracked(s.target);
                    world.destroy(server, s.target, now);
                }
                if from_locker
                    && matches!(
                        item,
                        crate::inventory::item::PARTICLE_DISRUPTOR
                            | crate::inventory::item::JAILBIRD
                    )
                {
                    inventories.select_serial(conn, serial, players, world);
                }
            } else {
                self.cancel(conn, world, server, now);
            }
        }
        for (conn, items, ammo) in inventories.take_capacity_overflow() {
            let Some(role) = roles.get(&conn) else {
                continue;
            };
            let pos = crate::geometry::add(role.position, [0.0, 0.25, 0.0]);
            for serial in items {
                self.drop_item(
                    conn,
                    serial,
                    pos,
                    inventories,
                    players,
                    world,
                    server,
                    now,
                    waypoints,
                    crate::inventory::item_event::DROP_CAPACITY,
                );
            }
            for (item, amount) in ammo {
                self.drop_ammo_all(
                    conn,
                    item,
                    amount,
                    pos,
                    inventories,
                    players,
                    world,
                    server,
                    now,
                    waypoints,
                );
            }
        }
    }
}

pub fn instantiate_pickup(
    schema: &Schema,
    template: &ObjectTemplate,
    pickup: &SpawnedPickup,
    serial: u16,
    waypoints: &Waypoints,
) -> Result<NetObject, ObjectError> {
    let mut object = instantiate(template);
    object.position = pickup.position;
    object.rotation = pickup.rotation;
    let physics = template
        .behaviours
        .iter()
        .position(|b| b.sync_var_index("Info").is_some())
        .ok_or_else(|| {
            ObjectError::MissingComponent(template.object.clone(), "ItemPickupBase".into())
        })?;
    set_sync_var(
        schema,
        template,
        &mut object,
        &template.behaviours[physics].script,
        "Info",
        json!({
            "ItemId": pickup.item_type,
            "Serial": serial,
            "WeightKg": pickup.weight.unwrap_or(0.0),
            "SyncedFlags": if pickup.locked { 1 } else { 0 },
        }),
    )?;
    // LockerChamber.SpawnItem overrides SavedAmmo (not weight or quantity)
    // for a PersonnelLocker ammo bundle. Preserve the normal pickup prefab defaults otherwise.
    if let sl_mapgen::pickups::PickupSource::Locker {
        ammo_amount: Some(amount),
        ..
    } = pickup.source {
        set_sync_var(
            schema,
            template,
            &mut object,
            "InventorySystem.Items.Firearms.Ammo.AmmoPickup",
            "SavedAmmo",
            json!(amount),
        )?;
    }
    // `PickupStandardPhysics` initializes this list before a throw applies its linear and
    // angular velocity. The first active RPC publishes the launched body's motion.
    let mut w = NetworkWriter::new();
    let motion = Motion::at(pickup.position, pickup.rotation);
    write_motion(&mut w, 0, motion, false, waypoints);
    let Some(physics_list) = object.components[physics].state_mut().lists.first_mut() else {
        return Err(ObjectError::MissingComponent(
            template.object.clone(),
            "ItemPickupBase.PhysicsModuleSyncData".into(),
        ));
    };
    physics_list.reset_bytes(w.as_bytes());
    Ok(object)
}

fn write_motion(
    writer: &mut NetworkWriter,
    sequence: u8,
    motion: Motion,
    frozen: bool,
    waypoints: &Waypoints,
) -> bool {
    write_relative_motion(
        writer,
        sequence,
        motion,
        frozen,
        waypoints,
        waypoints.relative_pickup(motion.position),
    )
}

pub(crate) fn write_relative_motion(
    writer: &mut NetworkWriter,
    sequence: u8,
    motion: Motion,
    frozen: bool,
    waypoints: &Waypoints,
    relative: crate::waypoints::RelativePosition,
) -> bool {
    writer.write_u8(sequence);
    relative.write(writer);
    for component in waypoints.relative_rotation(relative.waypoint, motion.rotation) {
        writer.write_i8((component * 127.0).clamp(-127.0, 127.0) as i8);
    }
    if !frozen {
        writer
            .write_vector3(motion.velocity)
            .write_vector3(motion.angular_velocity);
    }
    !relative.out_of_range
}

/// `PickupPhysicsModule.ServerSetSyncData` / `ServerSendRpc`: only transitions to sleep can
/// change the initialized SyncList. Periodic RPCs are independent of its pending delta.
#[allow(clippy::too_many_arguments)]
pub(crate) fn publish_motion(
    world: &mut World,
    server: &mut MirrorServer,
    net_id: u32,
    component_index: u8,
    rpc: &str,
    snapshot: &[u8],
    snapshot_only: bool,
    now: f64,
) {
    let Some(object) = world.get_mut(net_id) else {
        return;
    };
    if sl_physics::dynamics::traced_item() == Some(net_id) {
        let mut reader = NetworkReader::new(snapshot);
        if let (Ok(sequence), Ok(relative)) = (
            reader.read_u8(),
            crate::waypoints::RelativePosition::read(&mut reader),
        ) {
            let quaternion =
                std::array::from_fn::<_, 4, _>(|_| reader.read_i8().unwrap_or_default());
            let velocities = reader.read_vector3().ok().zip(reader.read_vector3().ok());
            eprintln!(
                "physics trace wire id={net_id} time={now:.6} seq={sequence} delta={snapshot_only} relative={relative:?} quaternion={quaternion:?} velocities={velocities:?} server_position={:?}",
                object.position
            );
        }
    }
    if snapshot_only {
        let list = &mut object.components[usize::from(component_index)]
            .state_mut()
            .lists[0];
        list.apply(ListChange::Clear);
        for &byte in snapshot {
            list.apply(ListChange::Add(vec![byte]));
        }
    } else {
        let mut writer = NetworkWriter::new();
        writer.write_bytes_and_size(Some(snapshot));
        world.send_rpc(
            server,
            RemoteCall {
                net_id,
                component_index,
                function_hash: function_hash(rpc),
                payload: writer.into_bytes(),
            },
            true,
            RELIABLE,
            now,
        );
    }
}

#[cfg(test)]
mod pocket_tests {
    use super::*;
    use mirror_proto::component::{ComponentState, SyncVars};

    #[test]
    fn ordinary_pickup_sends_one_sleep_snapshot_and_wakes_before_the_rpc_deadline() {
        let mut sync = MotionSync::after_spawn();
        let mut motion = Motion::at([0.0; 3], [0.0, 0.0, 0.0, 1.0]);
        motion.velocity[1] = -3.0;
        let running = sync.observe(motion, 1.0).unwrap();
        assert!(!running.snapshot_only && !running.frozen);
        assert_eq!(sync.next_sequence(), 1);
        assert!(sync.observe(motion, 1.01).is_none());

        motion.sleeping = true;
        motion.velocity = [0.0; 3];
        let stopped = sync.observe(motion, 1.02).unwrap();
        assert!(stopped.snapshot_only && stopped.frozen);
        assert_eq!(sync.next_sequence(), 2);
        assert!(sync.observe(motion, 1.03).is_none());

        motion.sleeping = false;
        motion.velocity[1] = 3.0;
        let awake = sync.observe(motion, 1.04).unwrap();
        assert!(!awake.snapshot_only && !awake.frozen);
        assert_eq!(sync.next_sequence(), 3);
        assert!(sync.observe(motion, 1.25).is_none());
        assert!(sync.observe(motion, 1.30).is_some());
        motion.sleeping = true;
        assert!(sync.observe(motion, 1.31).unwrap().snapshot_only);
        assert!(sync.observe(motion, 2.0).is_none());
    }

    fn late_join_locker_snapshot(position: [f32; 3], moving: bool) {
        use sl_physics::math::Affine;
        let mut server = MirrorServer::new(sl_net::ServerConfig::default());
        let mut world = World::new();
        let mut component = ComponentState::new(SyncVars::new(vec![], vec![]), 1);
        component.lists[0].reset_bytes(&[99, 1, 2, 3]);
        let id = world.spawn(
            &mut server,
            NetObject::new(0, 1, vec![Box::new(component)]),
            None,
            0.0,
        );
        world.get_mut(id).unwrap().position = position;
        let original = world.get(id).unwrap().components[0].state().lists[0].clone();
        let mut searches = Searches::default();
        searches.pickups.insert(
            id,
            Pickup {
                item: crate::inventory::item::SCP500,
                serial: 1,
                weight: 1.0,
                component: 0,
                info_index: 0,
                flags: 0,
                from_locker: true,
                radio_fields: None,
                ammo_index: None,
                scp1576_horn_index: None,
                initial_motion: None,
                ordinary_inventory_drop: false,
                motion_sync: Some(MotionSync {
                    sequence: 7,
                    ..Default::default()
                }),
                attachment_code: 0,
            },
        );
        let mut waypoints = Waypoints::from_net_ids(vec![(1, [10.0, 0.0, 0.0])]);
        waypoints.set_locker_frame(
            1,
            crate::waypoints::LockerFrame {
                pose: Affine::from_pose(position, [0.0, 0.0, 0.0, 1.0]),
                center: [0.0; 3],
                extents: [2.0; 3],
            },
            moving,
        );
        let snapshots = searches.locker_late_join_snapshots(&world, None, &waypoints);
        let [(actual_id, component, bytes)] = snapshots.as_slice() else {
            panic!("expected one snapshot")
        };
        assert_eq!((*actual_id, *component), (id, 0));
        let mut reader = NetworkReader::new(bytes);
        assert_eq!(reader.read_u8().unwrap(), 6);
        let relative = crate::waypoints::RelativePosition::read(&mut reader).unwrap();
        assert_eq!(
            relative.waypoint,
            waypoints.relative_static(position).waypoint
        );
        let actual = waypoints.world(&relative);
        assert!(crate::geometry::length(crate::geometry::sub(actual, position)) < 0.01);
        assert_eq!(
            world.get(id).unwrap().components[0].state().lists[0],
            original
        );
        assert_eq!(
            searches.pickups[&id].motion_sync.as_ref().unwrap().sequence,
            7
        );
    }

    #[test]
    fn locker_late_join_closed_snapshot() {
        late_join_locker_snapshot([10.0, 1.0, 0.0], false);
    }

    #[test]
    fn locker_late_join_moving_snapshot() {
        late_join_locker_snapshot([10.5, 1.0, 0.0], true);
    }

    #[test]
    fn locker_late_join_open_snapshot() {
        late_join_locker_snapshot([11.0, 1.0, 0.0], false);
    }

    #[test]
    fn locker_adoption_persists_until_revalidated() {
        use sl_physics::math::Affine;
        let mut server = MirrorServer::new(sl_net::ServerConfig::default());
        let mut world = World::new();
        let id = world.spawn(&mut server, NetObject::new(0, 0, vec![]), None, 0.0);
        let mut searches = Searches::default();
        searches.pickups.insert(
            id,
            Pickup {
                item: crate::inventory::item::SCP500,
                serial: 1,
                weight: 1.0,
                component: 0,
                info_index: 0,
                flags: 0,
                from_locker: false,
                radio_fields: None,
                ammo_index: None,
                scp1576_horn_index: None,
                initial_motion: None,
                ordinary_inventory_drop: false,
                motion_sync: None,
                attachment_code: 0,
            },
        );
        let frame = crate::waypoints::LockerFrame {
            pose: Affine::IDENTITY,
            center: [0.0; 3],
            extents: [1.0; 3],
        };
        let moved = crate::waypoints::LockerFrame {
            pose: Affine::from_pose([1.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]),
            ..frame
        };
        searches.adopt_locker_pickups(1, frame, &world, None);
        assert_eq!(searches.locker_parents.get(&id), Some(&1));
        // A body can leave the bounds between updates: parenting continues until a state change.
        world.get_mut(id).unwrap().position = [2.0, 0.0, 0.0];
        searches.transport_locker_pickups(1, frame, moved, &mut world, None);
        assert_eq!(world.get(id).unwrap().position, [3.0, 0.0, 0.0]);
        searches.revalidate_locker_pickups(1, moved, &world, None);
        assert!(!searches.locker_parents.contains_key(&id));
        searches.transport_locker_pickups(1, moved, frame, &mut world, None);
        assert_eq!(world.get(id).unwrap().position, [3.0, 0.0, 0.0]);
        world.get_mut(id).unwrap().position = [1.0, 0.0, 0.0];
        searches.adopt_locker_pickups(1, moved, &world, None);
        searches.revalidate_locker_pickups(1, moved, &world, None);
        assert_eq!(searches.locker_parents.get(&id), Some(&1));
    }

    #[test]
    fn locker_transport_keeps_real_dynamic_pickups_and_revalidates_bounds() {
        use sl_physics::data::{ColliderFile, WorldBuilder};
        use sl_physics::math::Affine;

        // Deliberately synthetic geometry/settings: exercise the actual Rapier
        // pickup and locker coupling, not the authored PB2 drawer animation.
        const PICKUP_ASSET: u32 = 10001;
        const WRONG_LAYER_ASSET: u32 = 10002;
        let shape = |layer| {
            json!({
                "layer": layer, "matrix": [1,0,0,0, 0,1,0,0, 0,0,1,0],
                "identity": null, "path": "synthetic-box", "shape": "box",
                "center": [0,0,0], "size": [0.25,0.25,0.25]
            })
        };
        let rigid = json!({
            "mass": 1.0, "linear_damping": 0.0, "angular_damping": 0.0,
            "gravity": false, "kinematic": false, "constraints": 0
        });
        let data: ColliderFile = serde_json::from_value(json!({
            "layers": ["Default", "InteractableNoPlayerCollision"],
            "collision_matrix": [3,3], "meshes": [], "terrains": [],
            "prefabs": {"pickup:10001": [shape(1)], "pickup:10002": [shape(0)]},
            "dynamics": {
                "gravity": [0,0,0], "fixed_step": 0.125,
                "pickups": {"10001": rigid.clone(), "10002": rigid}
            }
        }))
        .unwrap();
        let mut physics = WorldBuilder::new(&data).build_with_dynamics().unwrap();
        let sim = physics.dynamics_mut().expect("actual synthetic Dynamics");
        assert_eq!(sim.pickup_prefab_count(), 2);
        let mut server = MirrorServer::new(sl_net::ServerConfig::default());
        let mut world = World::new();
        let mut searches = Searches::default();
        let rotation = [0.0, 0.0, 0.0, 1.0];
        let moving_motion = Motion {
            velocity: [0.5, 0.0, 0.0],
            angular_velocity: [0.0, 0.0, 0.25],
            ..Motion::at([0.25, 0.0, 0.5], rotation)
        };
        let sleeping_motion = Motion {
            sleeping: true,
            ..Motion::at([-0.5, 0.0, 0.25], rotation)
        };
        let wrong_motion = Motion::at([0.0, 0.0, 0.0], rotation);
        let outside_motion = Motion::at([4.0, 0.0, 0.0], rotation);
        let cases = [
            // Deliberately stale world positions: adoption must use the live rigid body.
            (PICKUP_ASSET, moving_motion, [9.0, 0.0, 0.0]),
            (PICKUP_ASSET, sleeping_motion, sleeping_motion.position),
            (WRONG_LAYER_ASSET, wrong_motion, wrong_motion.position),
            (PICKUP_ASSET, outside_motion, [0.0, 0.0, 0.0]),
        ];
        let mut ids = [0; 4];
        for (i, (asset, motion, world_position)) in cases.into_iter().enumerate() {
            let id = world.spawn(&mut server, NetObject::new(0, asset, vec![]), None, 0.0);
            ids[i] = id;
            world.get_mut(id).unwrap().position = world_position;
            searches.pickups.insert(
                id,
                Pickup {
                    item: crate::inventory::item::SCP500,
                    serial: i as u16 + 1,
                    weight: 1.0,
                    component: 0,
                    info_index: 0,
                    flags: 0,
                    from_locker: false,
                    radio_fields: None,
                    ammo_index: None,
                    scp1576_horn_index: None,
                    initial_motion: None,
                    ordinary_inventory_drop: false,
                    motion_sync: None,
                    attachment_code: 0,
                },
            );
            assert!(sim.spawn(id, asset, motion, None, false));
        }
        let [moving, retained, wrong_layer, outside] = ids;
        assert!(searches.pending_bodies.is_empty());
        assert!(sim.motion(retained).unwrap().sleeping);
        let closed = crate::waypoints::LockerFrame {
            pose: Affine::IDENTITY,
            center: [0.0; 3],
            extents: [1.0; 3],
        };
        let opened = crate::waypoints::LockerFrame {
            pose: Affine::from_pose([2.0, 0.0, 0.0], rotation),
            ..closed
        };
        let mut waypoints = Waypoints::from_net_ids(vec![(100, [0.0; 3])]);
        let waypoint = waypoints.claim_id().unwrap();
        waypoints.set_locker_frame(waypoint, closed, true);
        let (center, extents) = closed.bounds();
        assert_eq!(
            sim.locker_pickup_intersects_box(moving, center, extents),
            Some(true)
        );
        assert_eq!(
            sim.locker_pickup_intersects_box(wrong_layer, center, extents),
            Some(false)
        );
        assert_eq!(
            sim.locker_pickup_intersects_box(outside, center, extents),
            Some(false)
        );
        searches.adopt_locker_pickups(waypoint, closed, &world, Some(&*sim));
        assert_eq!(searches.locker_parents.len(), 2);
        assert_eq!(searches.locker_parents.get(&moving), Some(&waypoint));
        assert_eq!(searches.locker_parents.get(&retained), Some(&waypoint));
        let local = waypoints.relative_pickup(sim.motion(moving).unwrap().position);
        assert_eq!(local.waypoint, waypoint);
        assert!(!local.out_of_range);

        let before = sim.motion(moving).unwrap();
        let wrong_before = sim.motion(wrong_layer).unwrap();
        let outside_before = sim.motion(outside).unwrap();
        searches.transport_locker_pickups(waypoint, closed, opened, &mut world, Some(&mut *sim));
        waypoints.set_locker_frame(waypoint, opened, true);
        let moved = sim.motion(moving).unwrap();
        assert_eq!(moved.position, [2.25, 0.0, 0.5]);
        assert_eq!(world.get(moving).unwrap().position, moved.position);
        assert_eq!(world.get(moving).unwrap().rotation, moved.rotation);
        assert_eq!(moved.velocity, before.velocity);
        assert_eq!(moved.angular_velocity, before.angular_velocity);
        assert_eq!(waypoints.relative_pickup(moved.position), local);
        assert_eq!(waypoints.world(&local), moved.position);
        assert_eq!(sim.motion(retained).unwrap().position, [1.5, 0.0, 0.25]);
        assert_eq!(world.get(retained).unwrap().position, [1.5, 0.0, 0.25]);
        assert_eq!(sim.motion(wrong_layer).unwrap(), wrong_before);
        assert_eq!(sim.motion(outside).unwrap(), outside_before);
        assert_eq!(
            world.get(wrong_layer).unwrap().position,
            wrong_motion.position
        );
        assert_eq!(world.get(outside).unwrap().position, [0.0; 3]);

        // The live body leaves the chamber while its last networked pose is still inside.
        // Revalidation must detach it, wake the retained body, and not carry it back.
        assert!(sim.teleport(moving, [4.5, 0.0, 0.0], rotation));
        searches.revalidate_locker_pickups(waypoint, opened, &world, Some(&mut *sim));
        assert!(!searches.locker_parents.contains_key(&moving));
        assert_eq!(searches.locker_parents.len(), 1);
        assert_eq!(searches.locker_parents.get(&retained), Some(&waypoint));
        assert!(!sim.motion(retained).unwrap().sleeping);
        let escaped = sim.motion(moving).unwrap();
        searches.transport_locker_pickups(waypoint, opened, closed, &mut world, Some(&mut *sim));
        waypoints.set_locker_frame(waypoint, closed, false);
        assert_eq!(sim.motion(moving).unwrap(), escaped);
        assert_eq!(world.get(moving).unwrap().position, moved.position);
        assert_eq!(
            sim.motion(retained).unwrap().position,
            sleeping_motion.position
        );
        assert_eq!(
            world.get(retained).unwrap().position,
            sleeping_motion.position
        );
        assert_eq!(sim.motion(wrong_layer).unwrap(), wrong_before);
        assert_eq!(sim.motion(outside).unwrap(), outside_before);
        let inactive_relative = waypoints.relative_pickup(sleeping_motion.position);
        assert_ne!(inactive_relative.waypoint, waypoint);
        assert_eq!(
            waypoints.world(&inactive_relative),
            sleeping_motion.position
        );
    }

    #[test]
    fn warhead_destroys_only_scp244_pickups_inside_lifts_and_cancels_their_searches() {
        let mut server = MirrorServer::new(sl_net::ServerConfig::default());
        let mut world = World::new();
        let object = || {
            NetObject::new(
                0,
                0,
                vec![Box::new(ComponentState::new(
                    SyncVars::new(vec![8], vec![vec![0; 8]; 8]),
                    0,
                ))],
            )
        };
        let scp244 = world.spawn(&mut server, object(), None, 0.0);
        let regular = world.spawn(&mut server, object(), None, 0.0);
        let outside = world.spawn(&mut server, object(), None, 0.0);
        world.get_mut(outside).unwrap().position = [5.0, 0.0, 0.0];
        let mut waypoints = Waypoints::default();
        waypoints.set_movable(1, [0.0; 3], [0.0, 0.0, 0.0, 1.0], [0.0; 3], [2.0; 3]);
        let mut searches = Searches::default();
        for (id, item) in [
            (scp244, crate::inventory::item::SCP244A),
            (regular, crate::inventory::item::SCP500),
            (outside, crate::inventory::item::SCP244B),
        ] {
            searches.pickups.insert(
                id,
                Pickup {
                    item,
                    serial: id as u16,
                    weight: 1.0,
                    component: 0,
                    info_index: 0,
                    flags: 0,
                    from_locker: false,
                    radio_fields: None,
                    ammo_index: None,
                    scp1576_horn_index: None,
                    initial_motion: None,
                    ordinary_inventory_drop: false,
                    motion_sync: None,
                    attachment_code: 0,
                },
            );
        }
        searches.active.insert(
            7,
            Search {
                id: 3,
                target: scp244,
                finish: 20.0,
            },
        );
        assert_eq!(
            searches.destroy_scp244_pickups(
                &mut world,
                &mut server,
                1.0,
                &waypoints,
                |id, _| assert_eq!(id, scp244)
            ),
            1
        );
        assert!(world.get(scp244).is_none());
        assert!(world.get(regular).is_some());
        assert!(world.get(outside).is_some());
        assert!(!searches.pickups.contains_key(&scp244));
        assert!(searches.pickups.contains_key(&regular));
        assert!(!searches.active.contains_key(&7));
        assert_eq!(
            searches.destroy_scp244_pickups(
                &mut world,
                &mut server,
                2.0,
                &waypoints,
                |_, _| unreachable!()
            ),
            0
        );
        assert!(world.get(regular).is_some());
    }

    #[test]
    fn cleanup_items_destroys_up_to_the_limit_and_cancels_searches() {
        let mut server = MirrorServer::new(sl_net::ServerConfig::default());
        let mut world = World::new();
        let object = || {
            NetObject::new(
                0,
                0,
                vec![Box::new(ComponentState::new(
                    SyncVars::new(vec![8], vec![vec![0; 8]; 8]),
                    0,
                ))],
            )
        };
        let first = world.spawn(&mut server, object(), None, 0.0);
        let second = world.spawn(&mut server, object(), None, 0.0);
        let mut searches = Searches::default();
        for (id, item) in [
            (first, crate::inventory::item::SCP500),
            (second, crate::inventory::item::KEYCARD_SCIENTIST),
        ] {
            searches.pickups.insert(
                id,
                Pickup {
                    item,
                    serial: id as u16,
                    weight: 1.0,
                    component: 0,
                    info_index: 0,
                    flags: 0,
                    from_locker: false,
                    radio_fields: None,
                    ammo_index: None,
                    scp1576_horn_index: None,
                    initial_motion: None,
                    ordinary_inventory_drop: false,
                    motion_sync: None,
                    attachment_code: 0,
                },
            );
        }
        searches.active.insert(
            7,
            Search {
                id: 3,
                target: first,
                finish: 20.0,
            },
        );
        assert_eq!(searches.cleanup_items(1, &mut world, &mut server, 1.0), 1);
        assert_eq!(searches.pickups.len(), 1);
        assert_eq!(
            searches.cleanup_items(usize::MAX, &mut world, &mut server, 2.0),
            1
        );
        assert!(searches.pickups.is_empty());
        assert!(searches.active.is_empty());
        assert_eq!(
            searches.cleanup_items(usize::MAX, &mut world, &mut server, 3.0),
            0
        );
    }
}
