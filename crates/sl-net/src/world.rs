//! Spawned objects and their observers: `NetworkServer.Spawn`, `AddPlayerForConnection`,
//! `SpawnObserversForConnection`, `Destroy` and the per-tick entity state broadcast.
//!
//! SCP:SL's `CustomInterestManagement` makes every ready connection observe every object that is
//! not force-hidden, which is what this implements.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use mirror_proto::component::{
    Component, SerializationScratch, serialize_server_into_shared, serialize_server_with,
};
use mirror_proto::messages::{SpawnRef, write_entity_state, write_spawn};
use mirror_proto::{Message, NetworkWriter, RemoteCall};

use crate::server::{ConnectionId, MirrorServer, RELIABLE};

/// `NetworkServer.localConnection`'s id.
pub const HOST_CONNECTION: ConnectionId = 0;

/// A networked object (`NetworkIdentity`) with its components in `NetworkBehaviours` order.
pub struct NetObject {
    pub scene_id: u64,
    pub asset_id: u32,
    pub server_only: bool,
    /// `Visibility.ForceHidden`.
    pub force_hidden: bool,
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub components: Vec<Box<dyn Component>>,
    owner: Option<ConnectionId>,
    observers: BTreeSet<ConnectionId>,
}

impl NetObject {
    pub fn new(scene_id: u64, asset_id: u32, components: Vec<Box<dyn Component>>) -> Self {
        Self {
            scene_id,
            asset_id,
            server_only: false,
            force_hidden: false,
            position: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            components,
            owner: None,
            observers: BTreeSet::new(),
        }
    }

    pub fn owner(&self) -> Option<ConnectionId> {
        self.owner
    }

    pub fn observers(&self) -> impl Iterator<Item = ConnectionId> + '_ {
        self.observers.iter().copied()
    }

    fn components_mut(&mut self) -> Vec<&mut dyn Component> {
        self.components
            .iter_mut()
            .map(|c| &mut **c as &mut dyn Component)
            .collect()
    }
}

/// A packed `EntityState` larger than this is not cached. It is encoded on emit instead, so one
/// adversarial SyncVar cannot monopolise the cache. No message is dropped: the fallback writes
/// exactly the same bytes.
pub const MAX_CACHED_PACKED_BYTES: usize = 256 * 1024;

/// Total bytes retained for packed entity states in one prepared tick. Entries are considered in
/// net-id order until the budget is spent; the rest use the same on-emit fallback. Mandatory
/// messages are never dropped to stay under this bound.
pub const MAX_PACKED_CACHE_BYTES: usize = 4 * 1024 * 1024;

/// `u16 message id + u32 net id + u32 byte-array length`, as written by `write_entity_state`.
const ENTITY_STATE_OVERHEAD: usize = 2 + 4 + 4;

/// One object's contribution to the current send tick. Slots stay in net-id order and are reused
/// between ticks, so a recipient can index them directly instead of looking up a `BTreeMap` once
/// per object × observer. A destroyed object only invalidates its slot: indices never shift in the
/// middle of a prepared tick, which is what makes stale net ids impossible to emit.
struct TickEntry {
    net_id: u32,
    active: bool,
    /// Owner and observer bytes are identical, so only the owner half is filled. Set by
    /// `serialize_server_into_shared` (payload) and reused for the packed message.
    shared: bool,
    owner_payload: Vec<u8>,
    observers_payload: Vec<u8>,
    owner_packed: Vec<u8>,
    observers_packed: Vec<u8>,
    /// The payload exceeded [`MAX_CACHED_PACKED_BYTES`]; encode it during emit instead.
    uncached: bool,
}

impl TickEntry {
    fn new(net_id: u32) -> Self {
        Self {
            net_id,
            active: false,
            shared: false,
            owner_payload: Vec::new(),
            observers_payload: Vec::new(),
            owner_packed: Vec::new(),
            observers_packed: Vec::new(),
            uncached: false,
        }
    }

    fn activate(&mut self, net_id: u32) {
        self.net_id = net_id;
        self.active = true;
    }

    fn invalidate(&mut self) {
        self.active = false;
        self.shared = false;
        self.uncached = false;
        self.owner_payload.clear();
        self.observers_payload.clear();
        self.owner_packed.clear();
        self.observers_packed.clear();
    }

    /// Bytes of one recipient variant. A shared entry has exactly one authoritative payload, so
    /// both variants return it; the empty other half is never observed.
    fn payload(&self, owner: bool) -> &[u8] {
        if owner || self.shared {
            &self.owner_payload
        } else {
            &self.observers_payload
        }
    }

    fn packed(&self, owner: bool) -> &[u8] {
        if owner || self.shared {
            &self.owner_packed
        } else {
            &self.observers_packed
        }
    }

    fn payload_bytes(&self) -> usize {
        self.owner_payload.len()
            + if self.shared {
                0
            } else {
                self.observers_payload.len()
            }
    }

    fn packed_bytes(&self) -> usize {
        self.owner_packed.len()
            + if self.shared {
                0
            } else {
                self.observers_packed.len()
            }
    }
}

/// One independent unit of message building: a distinct entity state, never an object×observer
/// pair. The payloads are borrowed from the authoritative plan and the packed buffers are owned by
/// that plan, so an executor can build several jobs concurrently without sharing output buffers.
///
/// Every field that describes the authoritative state is private. An executor may reorder jobs
/// freely, but it must call [`PackedStateJob::encode`] exactly once per job. Skipping, duplicating,
/// panicking or returning a wrong count makes the replication path rebuild every state on emit
/// from the authoritative payloads, so a faulty executor cannot emit stale or partial bytes.
#[derive(Debug)]
pub struct PackedStateJob<'a> {
    net_id: u32,
    owner_payload: &'a [u8],
    observers_payload: &'a [u8],
    owner_packed: &'a mut Vec<u8>,
    observers_packed: &'a mut Vec<u8>,
    /// Both payloads are the same bytes; encoding the owner variant covers the observer one.
    shared: bool,
    /// The payload exceeded the cache bound; leave the buffers empty so emit uses the fallback.
    uncached: bool,
    encoded: usize,
}

impl PackedStateJob<'_> {
    pub fn net_id(&self) -> u32 {
        self.net_id
    }

    pub fn owner_payload(&self) -> &[u8] {
        self.owner_payload
    }

    pub fn observers_payload(&self) -> &[u8] {
        self.observers_payload
    }

    pub fn is_uncached(&self) -> bool {
        self.uncached
    }

    /// The observer payload is byte-identical to the owner payload, so [`Self::encode`] writes a
    /// single message and the observer buffer stays empty.
    pub fn shares_payload(&self) -> bool {
        self.shared
    }

    /// Whether this job has already been encoded. Executors can use this to avoid duplicates.
    pub fn is_done(&self) -> bool {
        self.encoded == 1
    }

    /// Writes both variants of this object's `EntityStateMessage` into the job's own buffers.
    /// Repeated calls are counted so the caller can fall back instead of trusting a duplicate.
    pub fn encode(&mut self) {
        self.encoded = self.encoded.saturating_add(1);
        if self.uncached {
            self.owner_packed.clear();
            self.observers_packed.clear();
            return;
        }
        pack_into(self.net_id, self.owner_payload, self.owner_packed);
        if self.shared {
            self.observers_packed.clear();
        } else {
            pack_into(self.net_id, self.observers_payload, self.observers_packed);
        }
    }

    fn is_valid(&self) -> bool {
        self.encoded == 1
    }
}

fn pack_into(net_id: u32, payload: &[u8], target: &mut Vec<u8>) {
    if payload.is_empty() {
        target.clear();
        return;
    }
    // Move the cached buffer into the writer and back: the job does not copy the payload twice
    // and the buffer keeps its capacity for the next tick.
    let mut writer = NetworkWriter::from_buffer(std::mem::take(target));
    write_entity_state(&mut writer, net_id, payload);
    *target = writer.into_bytes();
}

/// Builds the packed `EntityState` messages of one send tick. Production uses the sequential
/// implementation; this trait only describes the parallelisable stage so an executor can be
/// supplied by an integrator once its ordering and ownership guarantees are proven.
///
/// The executor is `Send` so a worker-pool owner can move it between threads, but it is
/// deliberately not `Sync`: jobs contain `&mut Vec<u8>` and must be split into disjoint slices
/// before being handed to workers. It never receives a reference to `World`.
pub trait EntityStateExecutor: Send {
    /// Returns the number of jobs it believes it completed. The caller validates that every job
    /// was encoded exactly once and falls back on any mismatch or panic.
    fn build_packed(&mut self, jobs: &mut [PackedStateJob<'_>]) -> usize;
}

/// The production executor: one job at a time, in net-id order, with one reusable writer per job.
#[derive(Debug, Default)]
pub struct SequentialEntityStateExecutor;

impl EntityStateExecutor for SequentialEntityStateExecutor {
    fn build_packed(&mut self, jobs: &mut [PackedStateJob<'_>]) -> usize {
        let count = jobs.len();
        for job in jobs.iter_mut() {
            job.encode();
        }
        count
    }
}

/// One object visible to one connection in the current send tick. `slot` indexes
/// [`TickPlan::entries`]; the owner flag is re-derived whenever ownership changes, because every
/// mutation goes through [`World::set_owner`] and invalidates `visible`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VisibleState {
    slot: usize,
    owner: bool,
}

type VisibleIds = Vec<VisibleState>;

/// Reused per-tick replication plan, split along the pipeline stages: authoritative payloads
/// (serialization), recipient lists (selection), packed messages (parallelisable building) and the
/// ordered per-connection emit performed by `MirrorServer`. Buffers keep their capacity across
/// ticks but not their contents; oversized packed messages use the on-emit fallback.
struct TickPlan {
    entries: Vec<TickEntry>,
    slot_by_id: HashMap<u32, usize>,
    visible: HashMap<ConnectionId, VisibleIds>,
    visible_revision: u64,
    /// Number of dense slots that were active in the previous tick. Used only to detect whether
    /// this tick reassigned the same object to the same slot.
    active_count: usize,
    /// Full visibility-index rebuilds since the world was created (diagnostic).
    visibility_rebuilds: u64,
    packed_time: Option<f64>,
    scratch: SerializationScratch,
    /// Writer used for the on-emit fallback and for `SpawnMessage`s.
    pack_writer: NetworkWriter,
    executor: Option<Box<dyn EntityStateExecutor>>,
}

impl Default for TickPlan {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            slot_by_id: HashMap::new(),
            visible: HashMap::new(),
            visible_revision: 0,
            active_count: 0,
            visibility_rebuilds: 0,
            packed_time: None,
            scratch: SerializationScratch::new(),
            pack_writer: NetworkWriter::new(),
            executor: None,
        }
    }
}

/// Owner-side cost and volume of one prepared send tick. All fields are aggregates over the
/// prepared slots; no per-observer work and no allocation, so it is cheap enough for a per-frame
/// Monitor refresh. Delivered messages and bytes come from [`MirrorServer::last_send_stats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplicationStats {
    /// Objects with an active delta in this tick.
    pub states: usize,
    /// Serialized owner+observer payload bytes (one copy for a shared entry).
    pub payload_bytes: usize,
    /// Cached packed `EntityState` bytes (one copy for a shared entry).
    pub packed_bytes: usize,
    /// Entries whose owner and observer variants are the same bytes.
    pub shared_states: usize,
    /// Entries over the packed-cache bound, encoded on emit.
    pub uncached_states: usize,
}

#[derive(Default)]
pub struct World {
    objects: BTreeMap<u32, NetObject>,
    next_net_id: u32,
    players: HashMap<ConnectionId, u32>,
    next_spawn_list_overrides: HashMap<u32, (usize, Vec<u8>)>,
    deferred_pickups: HashMap<ConnectionId, BTreeSet<u32>>,
    deferred_pickup_assets: BTreeSet<u32>,
    plan: TickPlan,
    tick_time: Option<f64>,
    /// Bumped whenever identities are removed, so stale plugin handles can be rejected
    /// without an intervening lookup.
    lifecycle_epoch: u64,
    /// Bumped whenever an observer set or the object set changes. Used to rebuild only `visible`
    /// when a late observer would otherwise miss an already prepared tick.
    revision: u64,
    /// Reused to encode `SpawnMessage` without cloning the initial payload per observer.
    spawn_writer: NetworkWriter,
    /// Reused ready-connection list for mass spawn: one vector per world instead of one per
    /// spawned object, and one pass over the connections instead of a tree lookup per entry.
    ready_scratch: Vec<ConnectionId>,
    /// Reused encoder for control messages that go to every observer (`ObjectDestroy`,
    /// `ChangeOwner`). One allocation per object instead of one per object × observer.
    control_writer: NetworkWriter,
}

fn serialize_initial_object(
    object: &mut NetObject,
    scratch: &mut SerializationScratch,
    now: f64,
) -> Option<(Vec<u8>, Vec<u8>)> {
    if object.server_only || object.components.is_empty() {
        return None;
    }
    let mut components = object.components_mut();
    Some(serialize_server_with(scratch, &mut components, true, now))
}

/// Adds one observer and emits its initial state synchronously. The caller advances its
/// visibility revision on success. All paths use this helper so first-observer dirty clearing,
/// ownership and serialization stay identical for normal spawns and late joins.
#[allow(clippy::too_many_arguments)]
fn add_observer_to_object(
    server: &mut MirrorServer,
    object: &mut NetObject,
    net_id: u32,
    conn: ConnectionId,
    now: f64,
    initial: Option<&(Vec<u8>, Vec<u8>)>,
    list_override: Option<&(usize, Vec<u8>)>,
    is_local_player: bool,
    scratch: &mut SerializationScratch,
    spawn_writer: &mut NetworkWriter,
) -> bool {
    if !object.observers.insert(conn) {
        return false;
    }
    if object.observers.len() == 1 {
        for component in &mut object.components {
            component.state_mut().clear_dirty(now);
        }
    }
    let fallback = if initial.is_none() {
        let mut items =
            list_override.map(|(_, bytes)| bytes.iter().map(|&b| vec![b]).collect::<Vec<_>>());
        if let (Some((component, _)), Some(items)) = (list_override, items.as_mut())
            && let Some(list) = object
                .components
                .get_mut(*component)
                .and_then(|c| c.state_mut().lists.first_mut())
        {
            list.swap_initial_items(items);
        }
        let payload = serialize_initial_object(object, scratch, now);
        if let (Some((component, _)), Some(items)) = (list_override, items.as_mut())
            && let Some(list) = object
                .components
                .get_mut(*component)
                .and_then(|c| c.state_mut().lists.first_mut())
        {
            list.swap_initial_items(items);
        }
        payload
    } else {
        None
    };
    if object.server_only {
        return true;
    }
    let is_owner = object.owner == Some(conn);
    let payload = initial.or(fallback.as_ref()).map(|(owner, observers)| {
        if is_owner {
            owner.as_slice()
        } else {
            observers.as_slice()
        }
    });
    spawn_writer.clear();
    write_spawn(
        spawn_writer,
        SpawnRef {
            net_id,
            is_local_player,
            is_owner,
            scene_id: object.scene_id,
            asset_id: object.asset_id,
            position: object.position,
            rotation: object.rotation,
            scale: object.scale,
            payload,
        },
    );
    server.send_packed(conn, spawn_writer.as_bytes(), RELIABLE, now);
    true
}

impl World {
    pub fn new() -> Self {
        Self::default()
    }

    /// Per-connection list contents for the next mass spawn only.
    pub fn set_next_spawn_list_overrides(&mut self, overrides: Vec<(u32, usize, Vec<u8>)>) {
        self.next_spawn_list_overrides = overrides
            .into_iter()
            .map(|(id, component, bytes)| (id, (component, bytes)))
            .collect();
    }

    /// Hold pickup spawns for an online player until its ordinary authentication completes.
    pub fn defer_pickups_until_authenticated(
        &mut self,
        conn: ConnectionId,
        ids: Vec<u32>,
        assets: Vec<u32>,
    ) {
        self.deferred_pickup_assets.extend(assets);
        self.deferred_pickups
            .insert(conn, ids.into_iter().collect());
    }

    /// Show held pickups after the locker assignments, using freshly prepared spawn snapshots.
    pub fn release_authenticated_pickups(
        &mut self,
        server: &mut MirrorServer,
        conn: ConnectionId,
        now: f64,
    ) {
        let Some(ids) = self.deferred_pickups.remove(&conn) else {
            self.next_spawn_list_overrides.clear();
            return;
        };
        let overrides = std::mem::take(&mut self.next_spawn_list_overrides);
        let local = self.players.get(&conn).copied();
        for id in ids {
            let Some(object) = self.objects.get_mut(&id) else {
                continue;
            };
            if !object.force_hidden
                && add_observer_to_object(
                    server,
                    object,
                    id,
                    conn,
                    now,
                    None,
                    overrides.get(&id),
                    local == Some(id),
                    &mut self.plan.scratch,
                    &mut self.spawn_writer,
                )
            {
                self.revision = self.revision.wrapping_add(1);
            }
        }
    }

    /// Replaces the message-building executor. Sequential by default; an external executor must
    /// preserve net-id order per connection and must never emit an object×observer pair twice.
    pub fn set_entity_state_executor(&mut self, executor: Box<dyn EntityStateExecutor>) {
        self.plan.executor = Some(executor);
    }

    /// Bumped on identity removal; external handle caches compare this value.
    pub fn lifecycle_epoch(&self) -> u64 {
        self.lifecycle_epoch
    }

    /// Full visibility-index rebuilds since this world was created. A rebuild is O(active
    /// objects × observers) and is skipped when a tick keeps the same slots and revision, so this
    /// counter shows how often the optimized path still has to rebuild (spawn, destroy, observer
    /// or ownership change).
    pub fn visibility_rebuilds(&self) -> u64 {
        self.plan.visibility_rebuilds
    }

    /// Per-tick replication volume for the Runtime Monitor. Reads the already prepared plan only.
    pub fn replication_stats(&self) -> ReplicationStats {
        let mut stats = ReplicationStats::default();
        for entry in &self.plan.entries {
            if !entry.active {
                continue;
            }
            stats.states += 1;
            stats.payload_bytes += entry.payload_bytes();
            stats.packed_bytes += entry.packed_bytes();
            stats.shared_states += usize::from(entry.shared);
            stats.uncached_states += usize::from(entry.uncached);
        }
        stats
    }

    /// Bytes retained by the prepared packed-state cache. Bounded by
    /// [`MAX_PACKED_CACHE_BYTES`]; messages over the bound are encoded on emit instead.
    pub fn packed_cache_bytes(&self) -> usize {
        self.plan.entries.iter().map(TickEntry::packed_bytes).sum()
    }

    /// Number of reusable slots in the current replication plan. Diagnostic for churn: a stable
    /// world reaches a steady state and does not allocate a new slot every tick.
    pub fn plan_slots(&self) -> usize {
        self.plan.entries.len()
    }

    /// The scene reload removes these identities on each client. Net IDs remain monotonic.
    pub fn clear_scene(&mut self) {
        self.lifecycle_epoch = self.lifecycle_epoch.wrapping_add(1);
        self.objects.clear();
        self.players = HashMap::new();
        self.spawn_writer = NetworkWriter::new();
        self.ready_scratch = Vec::new();
        self.tick_time = None;
        // A scene boundary releases the high-water mark of plan-owned buffers while
        // retaining the runtime's configured executor for the next scene.
        let executor = self.plan.executor.take();
        self.plan = TickPlan {
            executor,
            ..TickPlan::default()
        };
        self.bump_revision();
        self.plan.visible_revision = self.revision;
    }

    fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn get(&self, net_id: u32) -> Option<&NetObject> {
        self.objects.get(&net_id)
    }

    pub fn get_mut(&mut self, net_id: u32) -> Option<&mut NetObject> {
        self.objects.get_mut(&net_id)
    }

    /// Internal ownership mutation. Spawn uses it because the `SpawnMessage` itself carries the
    /// owner flag; later transfers must go through [`World::set_owner`] to notify observers.
    fn set_owner_internal(&mut self, net_id: u32, owner: Option<ConnectionId>) -> bool {
        let changed = match self.objects.get_mut(&net_id) {
            Some(object) if object.owner != owner => {
                object.owner = owner;
                true
            }
            _ => false,
        };
        if changed {
            self.bump_revision();
        }
        changed
    }

    /// `NetworkIdentity.SetOwner` / `SendChangeOwnerMessage`. Every observer learns the new owner
    /// flag on the reliable channel; the payloads stay cached and recipient lists are rebuilt, so
    /// the new owner receives the owner superset in the currently prepared tick.
    pub fn set_owner(
        &mut self,
        server: &mut MirrorServer,
        net_id: u32,
        owner: Option<ConnectionId>,
        now: f64,
    ) -> bool {
        if !self.set_owner_internal(net_id, owner) {
            return false;
        }
        let Self {
            objects, players, ..
        } = self;
        let Some(object) = objects.get(&net_id) else {
            return false;
        };
        // The message only depends on the (is_owner, is_local_player) pair, so at most four
        // encodings serve the whole observer set instead of one per connection.
        let mut cache: [Option<Vec<u8>>; 4] = [None, None, None, None];
        for &conn in &object.observers {
            let is_owner = object.owner == Some(conn);
            let is_local_player = players.get(&conn) == Some(&net_id);
            let index = usize::from(is_owner) * 2 + usize::from(is_local_player);
            let packed = cache[index].get_or_insert_with(|| {
                Message::ChangeOwner {
                    net_id,
                    is_owner,
                    is_local_player,
                }
                .encode()
            });
            server.send_packed(conn, packed, RELIABLE, now);
        }
        true
    }

    pub fn objects(&self) -> impl Iterator<Item = (u32, &NetObject)> {
        self.objects.iter().map(|(id, o)| (*id, o))
    }

    /// The player object of a connection (`conn.identity`).
    pub fn player(&self, conn: ConnectionId) -> Option<u32> {
        self.players.get(&conn).copied()
    }

    /// Serializes the initial state of one object exactly once, including the unused owner half
    /// for owner-only components: the owner may be selected later as observers are added.
    fn serialize_initial(&mut self, net_id: u32, now: f64) -> Option<(Vec<u8>, Vec<u8>)> {
        let Self { objects, plan, .. } = self;
        serialize_initial_object(objects.get_mut(&net_id)?, &mut plan.scratch, now)
    }

    /// `NetworkServer.Spawn`: assigns the next netId and shows the object to every ready
    /// connection. The initial payload is serialized once for the whole observer set; only the
    /// final `SpawnMessage` bytes are written per recipient.
    pub fn spawn(
        &mut self,
        server: &mut MirrorServer,
        object: NetObject,
        owner: Option<ConnectionId>,
        now: f64,
    ) -> u32 {
        self.next_net_id = self
            .next_net_id
            .checked_add(1)
            .expect("net id space exhausted (u32 overflow)");
        let net_id = self.next_net_id;
        self.objects.insert(net_id, object);
        self.set_owner_internal(net_id, owner);
        if !self.objects[&net_id].force_hidden {
            // Reuse one list across spawns: a mass spawn must not allocate a connection vector
            // per object, and `ready_connections` walks the map once without a lookup per entry.
            let mut ready = std::mem::take(&mut self.ready_scratch);
            server.ready_connections(&mut ready);
            let initial = if ready.is_empty() {
                None
            } else {
                self.serialize_initial(net_id, now)
            };
            for &conn in &ready {
                if self
                    .deferred_pickup_assets
                    .contains(&self.objects[&net_id].asset_id)
                    && let Some(ids) = self.deferred_pickups.get_mut(&conn)
                {
                    ids.insert(net_id);
                    continue;
                }
                self.add_observer(server, net_id, conn, now, initial.as_ref());
            }
            self.ready_scratch = ready;
        }
        net_id
    }

    /// `AddPlayerForConnection`: the connection becomes ready, gets every existing object, then
    /// the player object is spawned for everyone. `None` if the connection already has a player.
    pub fn add_player(
        &mut self,
        server: &mut MirrorServer,
        conn: ConnectionId,
        object: NetObject,
        now: f64,
    ) -> Option<u32> {
        if self.players.contains_key(&conn) {
            self.next_spawn_list_overrides.clear();
            return None;
        }
        // conn.identity is set before the net id exists; reserve the id it will get.
        let reserved = self
            .next_net_id
            .checked_add(1)
            .expect("net id space exhausted (u32 overflow)");
        self.players.insert(conn, reserved);
        server.set_ready(conn);
        self.spawn_observers_for_connection(server, conn, now);
        Some(self.spawn(server, object, Some(conn), now))
    }

    /// The host's own player (`StartHost`): owned by the local connection 0, which is not a
    /// network peer, so remote clients see it as any other player.
    pub fn add_host_player(
        &mut self,
        server: &mut MirrorServer,
        object: NetObject,
        now: f64,
    ) -> u32 {
        let reserved = self
            .next_net_id
            .checked_add(1)
            .expect("net id space exhausted (u32 overflow)");
        self.players.insert(HOST_CONNECTION, reserved);
        self.spawn(server, object, Some(HOST_CONNECTION), now)
    }

    /// `ReadyMessage`: only a connection that already has a player gets the objects again.
    pub fn on_ready(&mut self, server: &mut MirrorServer, conn: ConnectionId, now: f64) {
        if self.players.contains_key(&conn) {
            self.spawn_observers_for_connection(server, conn, now);
        } else {
            self.next_spawn_list_overrides.clear();
        }
    }

    fn spawn_observers_for_connection(
        &mut self,
        server: &mut MirrorServer,
        conn: ConnectionId,
        now: f64,
    ) {
        if !server.is_ready(conn) {
            self.next_spawn_list_overrides.clear();
            return;
        }
        server.send(conn, &Message::ObjectSpawnStarted, RELIABLE, now);
        let overrides = std::mem::take(&mut self.next_spawn_list_overrides);
        let held = self.deferred_pickups.get(&conn);
        // Traverse the authoritative map directly: collecting ids and looking each one up again
        // adds an allocation and repeated tree searches to every late join.
        let Self {
            objects,
            players,
            plan,
            spawn_writer,
            revision,
            ..
        } = self;
        // The joining connection's player id is fixed for the whole snapshot. Read it once
        // instead of hashing `players` for every object in the late-join spawn list.
        let local_player = players.get(&conn).copied();
        for (&net_id, object) in objects.iter_mut() {
            if !held.is_some_and(|ids| ids.contains(&net_id))
                && !object.force_hidden
                && add_observer_to_object(
                    server,
                    object,
                    net_id,
                    conn,
                    now,
                    None,
                    overrides.get(&net_id),
                    local_player == Some(net_id),
                    &mut plan.scratch,
                    spawn_writer,
                )
            {
                *revision = revision.wrapping_add(1);
            }
        }
        server.send(conn, &Message::ObjectSpawnFinished, RELIABLE, now);
    }

    /// `NetworkIdentity.AddObserver` + `ShowForConnection`. `initial` lets a mass spawn share one
    /// serialization across all ready connections; late joins compute it here instead.
    fn add_observer(
        &mut self,
        server: &mut MirrorServer,
        net_id: u32,
        conn: ConnectionId,
        now: f64,
        initial: Option<&(Vec<u8>, Vec<u8>)>,
    ) {
        let Self {
            objects,
            players,
            plan,
            spawn_writer,
            revision,
            ..
        } = self;
        let Some(object) = objects.get_mut(&net_id) else {
            return;
        };
        if add_observer_to_object(
            server,
            object,
            net_id,
            conn,
            now,
            initial,
            None,
            players.get(&conn) == Some(&net_id),
            &mut plan.scratch,
            spawn_writer,
        ) {
            *revision = revision.wrapping_add(1);
        }
    }

    /// `NetworkServer.Destroy`: observers get `ObjectDestroyMessage`.
    pub fn destroy(&mut self, server: &mut MirrorServer, net_id: u32, now: f64) {
        let Some(object) = self.objects.remove(&net_id) else {
            return;
        };
        self.lifecycle_epoch = self.lifecycle_epoch.wrapping_add(1);
        // An in-flight send tick must not emit a state for an object that no longer exists.
        // Invalidating the slot drops the cached bytes without shifting other slots, so no later
        // emit can resurrect the destroyed id.
        if let Some(&slot) = self.plan.slot_by_id.get(&net_id) {
            self.plan.entries[slot].invalidate();
            self.plan.slot_by_id.remove(&net_id);
            for states in self.plan.visible.values_mut() {
                states.retain(|state| state.slot != slot);
            }
        }
        self.bump_revision();
        if !object.observers.is_empty() {
            // `ObjectDestroy` is identical for every former observer: encode it once. A mass
            // despawn must not allocate one message buffer per object × connection.
            let writer = &mut self.control_writer;
            writer.clear();
            Message::ObjectDestroy { net_id }.encode_into(writer);
            for conn in object.observers {
                server.send_packed(conn, writer.as_bytes(), RELIABLE, now);
            }
        }
        self.players.retain(|_, id| *id != net_id);
    }

    /// `OnTransportDisconnected` → `DestroyPlayerForConnection`: owned objects are destroyed and
    /// the connection stops observing.
    pub fn on_disconnected(&mut self, server: &mut MirrorServer, conn: ConnectionId, now: f64) {
        self.deferred_pickups.remove(&conn);
        let mut observer_changed = false;
        for object in self.objects.values_mut() {
            observer_changed |= object.observers.remove(&conn);
        }
        if observer_changed {
            self.bump_revision();
        }
        let owned: Vec<u32> = self
            .objects
            .iter()
            .filter(|(_, o)| o.owner == Some(conn))
            .map(|(id, _)| *id)
            .collect();
        for net_id in owned {
            self.destroy(server, net_id, now);
        }
        self.players.remove(&conn);
        // Discard both cached states and retained capacity for a departing connection.
        self.plan.visible.remove(&conn);
    }

    /// `ClientRpc` (`SendToReadyObservers`, owner included unless `include_owner` is false).
    pub fn send_rpc(
        &self,
        server: &mut MirrorServer,
        call: RemoteCall,
        include_owner: bool,
        channel: u8,
        now: f64,
    ) {
        let Some(object) = self.objects.get(&call.net_id) else {
            return;
        };
        let message = Message::Rpc(call);
        for &conn in &object.observers {
            if (include_owner || object.owner != Some(conn)) && server.is_ready(conn) {
                server.send(conn, &message, channel, now);
            }
        }
    }

    /// `TargetRpc` to one connection (the owner when `conn` is `None`).
    pub fn send_target_rpc(
        &self,
        server: &mut MirrorServer,
        call: RemoteCall,
        conn: Option<ConnectionId>,
        channel: u8,
        now: f64,
    ) {
        let Some(object) = self.objects.get(&call.net_id) else {
            return;
        };
        let Some(conn) = conn.or(object.owner) else {
            return;
        };
        server.send(conn, &Message::Rpc(call), channel, now);
    }

    /// Builds one replication plan for the whole send tick. Serialization (and the dirty-bit
    /// clear it performs) happens exactly as before: once per observed object, on the first
    /// entity-state request for this `now`. A clean object is skipped entirely: it would neither
    /// produce bytes nor clear any bits.
    fn prepare_tick(&mut self, now: f64) {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::REPLICATION);
        if self.tick_time == Some(now) {
            if self.plan.visible_revision != self.revision {
                self.rebuild_visible();
            }
            return;
        }
        let Self { objects, plan, .. } = self;
        // Invalidate (rather than drop) slots: their Vec capacities are reused by the next tick.
        let mut retention = MAX_PACKED_CACHE_BYTES;
        for entry in &mut plan.entries {
            entry.invalidate();
            for payload in [&mut entry.owner_payload, &mut entry.observers_payload] {
                if payload.capacity() > retention || payload.capacity() > MAX_CACHED_PACKED_BYTES {
                    *payload = Vec::new();
                }
                retention -= payload.capacity();
            }
        }
        plan.slot_by_id.clear();
        // The visibility index stores slot indices, so it stays valid only while every object
        // keeps its slot and no observer, owner or object changes. Objects are assigned dense
        // slots in net-id order, which is identical from tick to tick unless the active set
        // changes; `revision` covers every observer and ownership change.
        let previous_active = plan.active_count;
        let mut assignment_unchanged = true;
        // Reuse the reference vector across objects: `serialize_server_with` needs a slice of
        // trait objects, but the component storage must not be reallocated for every object.
        let mut components: Vec<&mut dyn Component> = Vec::new();
        let mut slot = 0usize;
        for (net_id, object) in objects.iter_mut() {
            if object.observers.is_empty()
                || !object.components.iter().any(|c| c.state().is_dirty(now))
            {
                continue;
            }
            components.clear();
            components.extend(
                object
                    .components
                    .iter_mut()
                    .map(|c| &mut **c as &mut dyn Component),
            );
            if slot == plan.entries.len() {
                plan.entries.push(TickEntry::new(*net_id));
            }
            let entry = &mut plan.entries[slot];
            let previous_net_id = entry.net_id;
            entry.shared = serialize_server_into_shared(
                &mut plan.scratch,
                &mut components,
                now,
                &mut entry.owner_payload,
                &mut entry.observers_payload,
            );
            if entry.owner_payload.is_empty() && entry.observers_payload.is_empty() {
                entry.shared = false;
                continue;
            }
            if slot >= previous_active || previous_net_id != *net_id {
                assignment_unchanged = false;
            }
            entry.activate(*net_id);
            plan.slot_by_id.insert(*net_id, slot);
            slot += 1;
        }
        if slot != previous_active {
            assignment_unchanged = false;
        }
        plan.active_count = slot;
        self.tick_time = Some(now);
        // A full rebuild is O(active objects × observers). It is only required when the slot
        // assignment changed or the observer/ownership revision moved; otherwise the previous
        // index still describes exactly the same recipients.
        if !assignment_unchanged || self.plan.visible_revision != self.revision {
            self.rebuild_visible();
        }
    }

    /// Rebuilds only the per-connection index from the slot-indexed payloads and live observer
    /// sets. Needed when an observer is added after `prepare_tick`: no component is serialized
    /// again and no dirty bit is cleared twice. There is one object lookup per state, not one per
    /// object×observer pair as in the `BTreeMap` implementation this replaced.
    fn rebuild_visible(&mut self) {
        self.plan.visibility_rebuilds = self.plan.visibility_rebuilds.wrapping_add(1);
        let revision = self.revision;
        let Self { objects, plan, .. } = self;
        for states in plan.visible.values_mut() {
            states.clear();
        }
        for (slot, entry) in plan.entries.iter().enumerate() {
            if !entry.active {
                continue;
            }
            let Some(object) = objects.get(&entry.net_id) else {
                continue;
            };
            for conn in object.observers.iter().copied() {
                plan.visible.entry(conn).or_default().push(VisibleState {
                    slot,
                    owner: object.owner == Some(conn),
                });
            }
        }
        plan.visible_revision = revision;
    }

    /// Encodes each distinct payload once per send tick. The bytes are identical to
    /// `Message::EntityState { net_id, payload }.encode()`, including the Mirror message id.
    /// Oversized states are left uncached and encoded again on emit; no message is dropped.
    fn ensure_packed(&mut self, now: f64, executor: Option<&mut dyn EntityStateExecutor>) {
        if self.plan.packed_time == Some(now) {
            return;
        }
        let executor = executor.or_else(|| {
            self.plan
                .executor
                .as_mut()
                .map(|executor| executor.as_mut() as &mut dyn EntityStateExecutor)
        });
        let mut budget = MAX_PACKED_CACHE_BYTES;
        let mut jobs: Vec<PackedStateJob<'_>> = Vec::new();
        for entry in &mut self.plan.entries {
            if !entry.active {
                continue;
            }
            entry.owner_packed.clear();
            entry.observers_packed.clear();
            let owner_bytes = if entry.owner_payload.is_empty() {
                0
            } else {
                ENTITY_STATE_OVERHEAD + entry.owner_payload.len()
            };
            let observers_bytes = if entry.shared || entry.observers_payload.is_empty() {
                0
            } else {
                ENTITY_STATE_OVERHEAD + entry.observers_payload.len()
            };
            let too_large =
                owner_bytes > MAX_CACHED_PACKED_BYTES || observers_bytes > MAX_CACHED_PACKED_BYTES;
            let needed = owner_bytes.saturating_add(observers_bytes);
            if too_large || needed > budget {
                entry.uncached = true;
                continue;
            }
            entry.uncached = false;
            budget -= needed;
            let mut job = PackedStateJob {
                net_id: entry.net_id,
                owner_payload: &entry.owner_payload,
                observers_payload: if entry.shared {
                    &[]
                } else {
                    &entry.observers_payload
                },
                owner_packed: &mut entry.owner_packed,
                observers_packed: &mut entry.observers_packed,
                shared: entry.shared,
                uncached: false,
                encoded: 0,
            };
            if executor.is_some() {
                jobs.push(job);
            } else {
                job.encode();
            }
        }
        let valid = executor.is_none_or(|executor| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                executor.build_packed(&mut jobs)
            }))
            .is_ok_and(|processed| {
                processed == jobs.len() && jobs.iter().all(PackedStateJob::is_valid)
            })
        });
        if !valid {
            // A failed executor must not cause a missing or partially encoded message. Re-encode
            // from the authoritative payloads on emit, in exactly the same order as before.
            for entry in &mut self.plan.entries {
                if entry.active {
                    entry.uncached = true;
                    entry.owner_packed.clear();
                    entry.observers_packed.clear();
                }
            }
        }
        self.plan.packed_time = Some(now);
    }

    /// `BroadcastToConnection`: entity states of everything `conn` observes, as owned
    /// `Message`s. Kept for callers that inspect messages instead of sending them.
    pub fn entity_states(&mut self, conn: ConnectionId, now: f64) -> Vec<Message> {
        self.prepare_tick(now);
        let mut messages = Vec::new();
        let Some(visible) = self.plan.visible.get(&conn) else {
            return messages;
        };
        messages.reserve(visible.len());
        for &state in visible {
            let Some(entry) = self.plan.entries.get(state.slot) else {
                continue;
            };
            if !entry.active {
                continue;
            }
            let payload = entry.payload(state.owner);
            if payload.is_empty() {
                continue;
            }
            messages.push(Message::EntityState {
                net_id: entry.net_id,
                payload: payload.to_vec(),
            });
        }
        messages
    }

    /// The wire-identical fast path: emits already packed `EntityState` messages for `conn`
    /// without cloning a payload or encoding the same state for every recipient. Uncached states
    /// are encoded into a shared writer on emit, so they still reach every observer.
    pub fn entity_states_packed(
        &mut self,
        conn: ConnectionId,
        now: f64,
        emit: &mut dyn FnMut(&[u8]),
    ) {
        self.entity_states_packed_with(conn, now, None, emit);
    }

    /// Uses the supplied executor for this send tick's preparation. Jobs complete before any
    /// message is emitted, and the owner retains exclusive access to the tick plan.
    pub fn entity_states_packed_with(
        &mut self,
        conn: ConnectionId,
        now: f64,
        executor: Option<&mut dyn EntityStateExecutor>,
        emit: &mut dyn FnMut(&[u8]),
    ) {
        self.prepare_tick(now);
        self.ensure_packed(now, executor);
        let Self { plan, .. } = self;
        let TickPlan {
            entries,
            visible,
            pack_writer,
            ..
        } = plan;
        let Some(states) = visible.get(&conn) else {
            return;
        };
        for &state in states {
            let Some(entry) = entries.get(state.slot) else {
                continue;
            };
            if !entry.active {
                continue;
            }
            if entry.uncached {
                let payload = entry.payload(state.owner);
                if payload.is_empty() {
                    continue;
                }
                pack_writer.clear();
                write_entity_state(pack_writer, entry.net_id, payload);
                emit(pack_writer.as_bytes());
                continue;
            }
            let packed = entry.packed(state.owner);
            if !packed.is_empty() {
                emit(packed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::server::ServerConfig;
    use mirror_proto::component::{ComponentState, SyncDirection, SyncMode, SyncVars};
    use mirror_proto::unbatch;

    fn locker_late_join_spawn_order(snapshot: &[u8], moving: bool) {
        use mirror_proto::component::ListChange;
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        server.on_connected(1, 0.0);
        world.add_player(&mut server, 1, NetObject::new(0, 99, vec![]), 0.0);
        let locker = world.spawn(&mut server, NetObject::new(0, 100, vec![]), None, 0.0);
        let mut state = ComponentState::new(SyncVars::new(vec![], vec![]), 1);
        state.lists[0].reset_bytes(&[11, 12, 13]);
        let pickup = world.spawn(
            &mut server,
            NetObject::new(0, 101, vec![Box::new(state)]),
            None,
            0.0,
        );
        let list = &mut world.get_mut(pickup).unwrap().components[0]
            .state_mut()
            .lists[0];
        list.apply(ListChange::Add(vec![14]));
        let original = list.clone();
        server.flush(0.0);
        while server.poll_transmit().is_some() {}
        server.on_connected(2, 1.0);
        // The pose at initial readiness can be stale by the time authentication completes.
        world.set_next_spawn_list_overrides(vec![(pickup, 0, vec![91, 92, 93])]);
        world.defer_pickups_until_authenticated(2, vec![pickup], vec![101]);
        world.add_player(&mut server, 2, NetObject::new(0, 99, vec![]), 1.0);
        assert!(!world.get(pickup).unwrap().observers().any(|conn| conn == 2));
        assert!(world.get(pickup).unwrap().observers().any(|conn| conn == 1));
        let id = mirror_proto::hash::message_id(
            "RelativePositioning.LockerWaypoint+LockerWaypointAssignMessage",
        );
        if moving {
            server.send_packed(
                2,
                &mirror_proto::batch::pack(id, &[1, 2, 3, 4, 0, 1]),
                RELIABLE,
                1.0,
            );
        }
        world.set_next_spawn_list_overrides(vec![(pickup, 0, snapshot.to_vec())]);
        world.release_authenticated_pickups(&mut server, 2, 1.0);
        server.flush(1.0);
        let mut messages = Vec::new();
        while let Some(t) = server.poll_transmit() {
            if t.conn == 2 {
                messages.extend(unbatch(&t.data).unwrap().1.into_iter().map(|m| m.to_vec()));
            }
        }
        let index = |predicate: &dyn Fn(&Message) -> bool| {
            messages
                .iter()
                .position(|m| {
                    Message::decode(m)
                        .ok()
                        .flatten()
                        .is_some_and(|v| predicate(&v))
                })
                .unwrap()
        };
        let locker_index = index(&|m| matches!(m, Message::Spawn(s) if s.net_id == locker));
        let pickup_index = index(&|m| matches!(m, Message::Spawn(s) if s.net_id == pickup));
        let finished = index(&|m| matches!(m, Message::ObjectSpawnFinished));
        assert!(locker_index < finished && finished < pickup_index);
        let Message::Spawn(spawn) = Message::decode(&messages[pickup_index]).unwrap().unwrap()
        else {
            unreachable!()
        };
        assert!(
            spawn
                .payload
                .unwrap()
                .windows(snapshot.len())
                .any(|bytes| bytes == snapshot)
        );
        if moving {
            let assignment = messages
                .iter()
                .position(|m| m.starts_with(&id.to_le_bytes()))
                .unwrap();
            assert!(finished < assignment && assignment < pickup_index);
        }
        assert_eq!(
            world.get(pickup).unwrap().components[0].state().lists[0],
            original
        );
    }

    #[test]
    fn locker_closed_late_join_order() {
        locker_late_join_spawn_order(&[51, 52, 53], false);
    }
    #[test]
    fn locker_moving_late_join_order() {
        locker_late_join_spawn_order(&[61, 62, 63], true);
    }
    #[test]
    fn locker_open_late_join_order() {
        locker_late_join_spawn_order(&[71, 72, 73], false);
    }

    #[test]
    fn pickup_spawned_during_auth_is_held_only_for_joiner() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        for conn in [1, 2] {
            server.on_connected(conn, 0.0);
        }
        world.add_player(&mut server, 1, NetObject::new(0, 99, vec![]), 0.0);
        world.defer_pickups_until_authenticated(2, vec![], vec![101]);
        world.add_player(&mut server, 2, NetObject::new(0, 99, vec![]), 0.0);
        let pickup = world.spawn(&mut server, NetObject::new(0, 101, vec![]), None, 1.0);
        assert!(world.get(pickup).unwrap().observers().any(|conn| conn == 1));
        assert!(!world.get(pickup).unwrap().observers().any(|conn| conn == 2));
        world.on_ready(&mut server, 2, 1.05);
        assert!(!world.get(pickup).unwrap().observers().any(|conn| conn == 2));
        server.flush(1.05);
        while server.poll_transmit().is_some() {}
        world.send_rpc(
            &mut server,
            RemoteCall {
                net_id: pickup,
                component_index: 0,
                function_hash: 1,
                payload: vec![],
            },
            true,
            RELIABLE,
            1.1,
        );
        server.flush(1.1);
        let mut rpc_receivers = Vec::new();
        while let Some(transmit) = server.poll_transmit() {
            if unbatch(&transmit.data)
                .unwrap()
                .1
                .iter()
                .any(|message| matches!(Message::decode(message), Ok(Some(Message::Rpc(_)))))
            {
                rpc_receivers.push(transmit.conn);
            }
        }
        assert_eq!(rpc_receivers, vec![1]);
        world.release_authenticated_pickups(&mut server, 2, 2.0);
        assert!(world.get(pickup).unwrap().observers().any(|conn| conn == 2));
    }

    fn component(value: u8) -> Box<dyn Component> {
        Box::new(ComponentState::new(
            SyncVars::new(vec![1], vec![vec![value]]),
            0,
        ))
    }

    fn large_component(value: u8, len: usize) -> Box<dyn Component> {
        Box::new(ComponentState::new(
            SyncVars::new(vec![1], vec![vec![value; len]]),
            0,
        ))
    }

    struct CountingComponent {
        state: ComponentState,
        serializations: Arc<AtomicUsize>,
    }

    impl Component for CountingComponent {
        fn state(&self) -> &ComponentState {
            &self.state
        }

        fn state_mut(&mut self) -> &mut ComponentState {
            &mut self.state
        }

        fn on_serialize(&self, w: &mut NetworkWriter, initial: bool) {
            self.serializations.fetch_add(1, Ordering::Relaxed);
            self.state.on_serialize(w, initial);
        }
    }

    fn counting_component(serializations: &Arc<AtomicUsize>) -> Box<dyn Component> {
        Box::new(CountingComponent {
            state: ComponentState::new(SyncVars::new(vec![1], vec![vec![1]]), 0),
            serializations: Arc::clone(serializations),
        })
    }

    #[derive(Default)]
    struct CountingExecutor {
        jobs: Arc<AtomicUsize>,
        inner: SequentialEntityStateExecutor,
    }

    impl EntityStateExecutor for CountingExecutor {
        fn build_packed(&mut self, jobs: &mut [PackedStateJob<'_>]) -> usize {
            self.jobs.fetch_add(jobs.len(), Ordering::Relaxed);
            self.inner.build_packed(jobs)
        }
    }

    #[derive(Default)]
    struct SkipExecutor;

    impl EntityStateExecutor for SkipExecutor {
        fn build_packed(&mut self, jobs: &mut [PackedStateJob<'_>]) -> usize {
            jobs.len()
        }
    }

    #[derive(Default)]
    struct ReverseExecutor;

    impl EntityStateExecutor for ReverseExecutor {
        fn build_packed(&mut self, jobs: &mut [PackedStateJob<'_>]) -> usize {
            for job in jobs.iter_mut().rev() {
                job.encode();
            }
            jobs.len()
        }
    }

    #[derive(Default)]
    struct DuplicateExecutor;

    impl EntityStateExecutor for DuplicateExecutor {
        fn build_packed(&mut self, jobs: &mut [PackedStateJob<'_>]) -> usize {
            for job in jobs.iter_mut() {
                job.encode();
                job.encode();
            }
            jobs.len()
        }
    }

    #[derive(Default)]
    struct PanickingExecutor;

    impl EntityStateExecutor for PanickingExecutor {
        fn build_packed(&mut self, _jobs: &mut [PackedStateJob<'_>]) -> usize {
            panic!("executor failed");
        }
    }

    fn dirty_world() -> (MirrorServer, World, Vec<u32>) {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let ids: Vec<u32> = (0..3)
            .map(|value| {
                world.spawn(
                    &mut server,
                    NetObject::new(0, 7, vec![component(value)]),
                    None,
                    0.0,
                )
            })
            .collect();
        ready_observers(&mut server, &mut world, 2);
        server.flush(0.0);
        while server.poll_transmit().is_some() {}
        for &id in &ids {
            world.get_mut(id).unwrap().components[0]
                .state_mut()
                .sync_vars
                .set(0, vec![0x77]);
        }
        (server, world, ids)
    }

    fn packed_states(world: &mut World, conn: ConnectionId, now: f64) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        world.entity_states_packed(conn, now, &mut |bytes| out.push(bytes.to_vec()));
        out
    }

    fn encode_all(messages: &[Message]) -> Vec<Vec<u8>> {
        messages.iter().map(Message::encode).collect()
    }

    fn ready_observers(server: &mut MirrorServer, world: &mut World, count: ConnectionId) {
        for conn in 1..=count {
            server.on_connected(conn, 0.0);
            world.add_player(server, conn, NetObject::new(0, 99, vec![]), 0.0);
        }
    }

    fn sent(server: &mut MirrorServer, now: f64) -> HashMap<ConnectionId, Vec<Message>> {
        server.broadcast(now, |_| vec![]);
        let mut out: HashMap<ConnectionId, Vec<Message>> = HashMap::new();
        while let Some(t) = server.poll_transmit() {
            for m in unbatch(&t.data).unwrap().1 {
                let m = Message::decode(m).unwrap().unwrap();
                if !matches!(
                    m,
                    Message::TimeSnapshot | Message::Scene { .. } | Message::Ping { .. }
                ) {
                    out.entry(t.conn).or_default().push(m);
                }
            }
        }
        out
    }

    fn spawned(m: &Message) -> (u32, bool, bool, u64) {
        match m {
            Message::Spawn(s) => (s.net_id, s.is_local_player, s.is_owner, s.scene_id),
            other => panic!("expected a spawn, got {other:?}"),
        }
    }

    /// Reference implementation of the old late-join traversal and owned spawn encoding.
    fn legacy_add_player(server: &mut MirrorServer, world: &mut World, conn: ConnectionId) {
        let reserved = world.next_net_id + 1;
        world.players.insert(conn, reserved);
        server.set_ready(conn);
        server.send(conn, &Message::ObjectSpawnStarted, RELIABLE, 1.0);
        let ids: Vec<_> = world
            .objects
            .iter()
            .filter_map(|(&id, object)| (!object.force_hidden).then_some(id))
            .collect();
        for id in ids {
            let object = world.objects.get_mut(&id).unwrap();
            if !object.observers.insert(conn) {
                continue;
            }
            world.revision = world.revision.wrapping_add(1);
            if object.observers.len() == 1 {
                for component in &mut object.components {
                    component.state_mut().clear_dirty(1.0);
                }
            }
            if object.server_only {
                continue;
            }
            let payload = if object.components.is_empty() {
                None
            } else {
                let mut components = object.components_mut();
                let (owner, observers) =
                    mirror_proto::component::serialize_server(&mut components, true, 1.0);
                Some(if object.owner == Some(conn) {
                    owner
                } else {
                    observers
                })
            };
            server.send(
                conn,
                &Message::Spawn(mirror_proto::messages::Spawn {
                    net_id: id,
                    is_local_player: world.players.get(&conn) == Some(&id),
                    is_owner: object.owner == Some(conn),
                    scene_id: object.scene_id,
                    asset_id: object.asset_id,
                    position: object.position,
                    rotation: object.rotation,
                    scale: object.scale,
                    payload,
                }),
                RELIABLE,
                1.0,
            );
        }
        server.send(conn, &Message::ObjectSpawnFinished, RELIABLE, 1.0);
        world.spawn(server, NetObject::new(0, 99, vec![]), Some(conn), 1.0);
    }

    fn late_join_overload_matches_legacy(objects: u32) {
        let config = ServerConfig {
            mtu: crate::server::MIN_SERVER_MTU,
            ..Default::default()
        };
        let mut servers = [MirrorServer::new(config.clone()), MirrorServer::new(config)];
        let mut worlds = [World::new(), World::new()];
        for (world, server) in worlds.iter_mut().zip(servers.iter_mut()) {
            server.on_connected(1, 0.0);
            world.add_player(server, 1, NetObject::new(0, 99, vec![]), 0.0);
            for index in 0..objects {
                let mut object = NetObject::new(
                    index as u64 + 1,
                    7,
                    vec![large_component(index as u8, 1024)],
                );
                object.force_hidden = index % 97 == 0;
                object.server_only = index % 89 == 0;
                if index % 7 == 0 {
                    object.components[0].state_mut().sync_mode = SyncMode::Owner;
                }
                world.spawn(server, object, (index % 3 == 0).then_some(2), 0.0);
            }
            server.flush(0.0);
            while server.poll_transmit().is_some() {}
            server.on_connected(2, 1.0);
        }
        worlds[0].add_player(&mut servers[0], 2, NetObject::new(0, 99, vec![]), 1.0);
        legacy_add_player(&mut servers[1], &mut worlds[1], 2);
        for (world, server) in worlds.iter_mut().zip(servers.iter_mut()) {
            world.set_owner(server, 3, Some(2), 1.0);
            world.send_target_rpc(
                server,
                RemoteCall {
                    net_id: 3,
                    component_index: 0,
                    function_hash: 123,
                    payload: vec![7],
                },
                Some(2),
                crate::server::UNRELIABLE,
                1.0,
            );
            world.get_mut(3).unwrap().components[0]
                .state_mut()
                .sync_vars
                .set(0, vec![42; 1024]);
            world.destroy(server, 4, 1.0);
            server.broadcast_packed(1.0, |conn, emit| {
                world.entity_states_packed(conn, 1.0, emit)
            });
        }
        let actual: Vec<_> = std::iter::from_fn(|| servers[0].poll_transmit()).collect();
        let expected: Vec<_> = std::iter::from_fn(|| servers[1].poll_transmit()).collect();
        assert_eq!(
            actual, expected,
            "batch boundaries, bytes and channel order"
        );
        let reliable: Vec<_> = actual
            .iter()
            .filter(|t| t.conn == 2 && t.channel == RELIABLE)
            .collect();
        assert!(
            reliable.len() > 1,
            "late join must cross the batch threshold"
        );
        let messages: Vec<_> = reliable
            .iter()
            .flat_map(|t| unbatch(&t.data).unwrap().1)
            .map(|bytes| Message::decode(bytes).unwrap().unwrap())
            .collect();
        let start = messages
            .iter()
            .position(|m| matches!(m, Message::ObjectSpawnStarted))
            .unwrap();
        let finish = messages
            .iter()
            .position(|m| matches!(m, Message::ObjectSpawnFinished))
            .unwrap();
        assert!(start < finish);
        assert!(
            messages[start + 1..finish]
                .iter()
                .filter_map(|m| match m {
                    Message::Spawn(s) => Some(s.net_id),
                    _ => None,
                })
                .is_sorted()
        );
        assert!(
            messages[finish + 1..]
                .iter()
                .any(|m| matches!(m, Message::ChangeOwner { net_id: 3, .. }))
        );
        assert!(
            messages[finish + 1..]
                .iter()
                .any(|m| matches!(m, Message::ObjectDestroy { net_id: 4 }))
        );
        assert!(
            actual
                .iter()
                .any(|t| t.conn == 2 && t.channel == crate::server::UNRELIABLE)
        );
    }

    #[test]
    fn late_join_800_objects_matches_legacy_bytes_and_lifecycle_order() {
        late_join_overload_matches_legacy(800);
    }

    #[test]
    fn late_join_2000_objects_matches_legacy_bytes_and_lifecycle_order() {
        late_join_overload_matches_legacy(2000);
    }

    #[test]
    fn identity_removal_bumps_lifecycle_epoch() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let net_id = world.spawn(&mut server, NetObject::new(0, 7, vec![]), None, 0.0);
        let epoch = world.lifecycle_epoch();
        world.destroy(&mut server, net_id, 0.0);
        assert_eq!(world.lifecycle_epoch(), epoch + 1);
        let epoch = world.lifecycle_epoch();
        world.clear_scene();
        assert_eq!(world.lifecycle_epoch(), epoch + 1);
    }

    #[test]
    fn players_join_see_each_other_and_leave() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let door = world.spawn(
            &mut server,
            NetObject::new(0xAA, 7, vec![component(1)]),
            None,
            0.0,
        );
        let empty = world.spawn(&mut server, NetObject::new(0xBB, 7, vec![]), None, 0.0);
        assert_eq!((door, empty), (1, 2));

        server.on_connected(1, 0.0);
        world.on_ready(&mut server, 1, 0.1);
        assert!(
            sent(&mut server, 0.1).is_empty(),
            "Ready without a player spawns nothing"
        );
        let p1 = world
            .add_player(
                &mut server,
                1,
                NetObject::new(0, 99, vec![component(5)]),
                0.2,
            )
            .unwrap();
        let out = sent(&mut server, 0.2).remove(&1).unwrap();
        assert_eq!(out[0], Message::ObjectSpawnStarted);
        assert_eq!(spawned(&out[1]), (door, false, false, 0xAA));
        assert_eq!(spawned(&out[2]), (empty, false, false, 0xBB));
        assert!(matches!(&out[2], Message::Spawn(s) if s.payload.is_none()));
        assert_eq!(out[3], Message::ObjectSpawnFinished);
        assert_eq!(spawned(&out[4]), (p1, true, true, 0));
        assert_eq!(out.len(), 5);

        server.on_connected(2, 0.3);
        let p2 = world
            .add_player(
                &mut server,
                2,
                NetObject::new(0, 99, vec![component(6)]),
                0.3,
            )
            .unwrap();
        let mut out = sent(&mut server, 0.3);
        let to_2 = out.remove(&2).unwrap();
        assert_eq!(
            to_2.iter()
                .filter(|m| matches!(m, Message::Spawn(_)))
                .map(spawned)
                .collect::<Vec<_>>(),
            vec![
                (door, false, false, 0xAA),
                (empty, false, false, 0xBB),
                (p1, false, false, 0),
                (p2, true, true, 0)
            ]
        );
        assert_eq!(
            out.remove(&1)
                .unwrap()
                .iter()
                .map(spawned)
                .collect::<Vec<_>>(),
            vec![(p2, false, false, 0)]
        );

        // A SyncVar change reaches every observer once per tick.
        let state = world.get_mut(door).unwrap().components[0].state_mut();
        state.sync_vars.set(0, vec![9]);
        let s1 = world.entity_states(1, 1.0);
        let s2 = world.entity_states(2, 1.0);
        assert_eq!(s1, s2);
        assert!(matches!(&s1[..], [Message::EntityState { net_id, .. }] if *net_id == door));
        assert!(world.entity_states(1, 2.0).is_empty());

        // Owner-only components are not sent to other observers.
        let player = world.get_mut(p1).unwrap().components[0].state_mut();
        player.sync_mode = SyncMode::Owner;
        player.sync_vars.set(0, vec![8]);
        assert_eq!(world.entity_states(1, 3.0).len(), 1);
        assert!(world.entity_states(2, 3.0).is_empty());

        world.on_disconnected(&mut server, 2, 4.0);
        server.on_disconnected(2);
        assert_eq!(
            sent(&mut server, 4.0).remove(&1).unwrap(),
            vec![Message::ObjectDestroy { net_id: p2 }]
        );
        assert!(world.get(p2).is_none());
        assert_eq!(world.player(1), Some(p1));
    }

    #[test]
    fn packed_states_are_wire_identical_to_owned_messages() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let shared = world.spawn(
            &mut server,
            NetObject::new(0xAA, 7, vec![component(1)]),
            None,
            0.0,
        );
        let owned = world.spawn(
            &mut server,
            NetObject::new(0, 9, vec![component(2)]),
            Some(1),
            0.0,
        );
        world.get_mut(owned).unwrap().components[0]
            .state_mut()
            .sync_mode = SyncMode::Owner;
        ready_observers(&mut server, &mut world, 2);

        for id in [shared, owned] {
            world.get_mut(id).unwrap().components[0]
                .state_mut()
                .sync_vars
                .set(0, vec![0x42]);
        }

        let owned_to_1 = world.entity_states(1, 5.0);
        let owned_to_2 = world.entity_states(2, 5.0);
        assert_eq!(encode_all(&owned_to_1), packed_states(&mut world, 1, 5.0));
        assert_eq!(encode_all(&owned_to_2), packed_states(&mut world, 2, 5.0));

        // The owner receives owner-only and observer components; other clients only the latter.
        assert_eq!(owned_to_1.len(), 2);
        assert_eq!(owned_to_2.len(), 1);
        assert!(matches!(&owned_to_1[..], [a, b]
            if matches!(a, Message::EntityState { net_id, .. } if *net_id == shared)
                && matches!(b, Message::EntityState { net_id, .. } if *net_id == owned)));
        assert!(
            matches!(&owned_to_2[..], [Message::EntityState { net_id, .. }] if *net_id == shared)
        );

        // A repeated request inside the same tick does not reserialize or re-encode.
        assert_eq!(encode_all(&owned_to_1), packed_states(&mut world, 1, 5.0));
        assert!(packed_states(&mut world, 1, 6.0).is_empty());
    }

    #[test]
    fn packed_states_follow_dirty_ticks_and_lifecycle_changes() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let door = world.spawn(
            &mut server,
            NetObject::new(0xAA, 7, vec![component(1)]),
            Some(1),
            0.0,
        );
        ready_observers(&mut server, &mut world, 2);

        world.get_mut(door).unwrap().components[0]
            .state_mut()
            .sync_vars
            .set(0, vec![7]);
        let first = packed_states(&mut world, 1, 1.0);
        assert_eq!(first, packed_states(&mut world, 2, 1.0));
        assert_eq!(first.len(), 1);
        assert_eq!(packed_states(&mut world, 1, 1.0), first);

        // A change inside an already prepared tick stays cached, exactly like entity_states.
        world.get_mut(door).unwrap().components[0]
            .state_mut()
            .sync_vars
            .set(0, vec![8]);
        assert_eq!(packed_states(&mut world, 1, 1.0), first);
        assert_eq!(packed_states(&mut world, 1, 2.0).len(), 1);

        // Destroying an object removes it from the prepared plan even in the same tick.
        world.destroy(&mut server, door, 2.0);
        assert!(packed_states(&mut world, 1, 2.0).is_empty());
        assert!(packed_states(&mut world, 2, 2.0).is_empty());

        // A late-spawned object reaches the next send tick.
        let late = world.spawn(
            &mut server,
            NetObject::new(0xBB, 7, vec![component(3)]),
            Some(2),
            2.0,
        );
        assert!(packed_states(&mut world, 2, 2.0).is_empty());
        world.get_mut(late).unwrap().components[0]
            .state_mut()
            .sync_vars
            .set(0, vec![9]);
        assert_eq!(packed_states(&mut world, 2, 3.0).len(), 1);

        // A shared object survives a disconnect; only the departing observer loses its state.
        let shared = world.spawn(
            &mut server,
            NetObject::new(0xCC, 7, vec![component(4)]),
            None,
            3.0,
        );
        world.get_mut(shared).unwrap().components[0]
            .state_mut()
            .sync_vars
            .set(0, vec![10]);
        assert_eq!(packed_states(&mut world, 2, 4.0).len(), 1);
        assert_eq!(packed_states(&mut world, 1, 4.0).len(), 1);
        assert!(world.plan.visible.contains_key(&2));
        world.on_disconnected(&mut server, 2, 4.0);
        assert!(!world.plan.visible.contains_key(&2));
        assert!(packed_states(&mut world, 2, 4.0).is_empty());
        assert_eq!(packed_states(&mut world, 1, 4.0).len(), 1);

        world.clear_scene();
        assert!(packed_states(&mut world, 1, 4.0).is_empty());
    }

    #[test]
    fn clean_tick_does_not_build_visible_lists_for_empty_payloads() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let ids: Vec<u32> = (0..32)
            .map(|value| {
                world.spawn(
                    &mut server,
                    NetObject::new(0, 7, vec![component(value)]),
                    None,
                    0.0,
                )
            })
            .collect();
        ready_observers(&mut server, &mut world, 8);

        assert!(packed_states(&mut world, 1, 1.0).is_empty());
        assert!(
            world.plan.visible.is_empty(),
            "no object-observer pairs exist while every payload is empty"
        );

        for &id in &ids {
            world.get_mut(id).unwrap().components[0]
                .state_mut()
                .sync_vars
                .set(0, vec![0x42]);
        }
        assert_eq!(packed_states(&mut world, 1, 2.0).len(), ids.len());
        let retained: usize = world.plan.visible.values().map(Vec::capacity).sum();
        assert!(retained >= ids.len() * 8);

        assert!(packed_states(&mut world, 1, 3.0).is_empty());
        assert!(
            world.plan.visible.values().all(|states| states.is_empty()),
            "the next clean tick clears lists but keeps their capacity"
        );
        let still_retained: usize = world.plan.visible.values().map(Vec::capacity).sum();
        assert!(still_retained >= retained);
    }

    #[test]
    fn ownership_change_after_preparation_uses_the_live_owner_payload() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let id = world.spawn(
            &mut server,
            NetObject::new(0xAA, 7, vec![component(1)]),
            Some(1),
            0.0,
        );
        ready_observers(&mut server, &mut world, 2);
        world.get_mut(id).unwrap().components[0]
            .state_mut()
            .sync_mode = SyncMode::Owner;
        world.get_mut(id).unwrap().components[0]
            .state_mut()
            .sync_vars
            .set(0, vec![0x77]);

        assert_eq!(packed_states(&mut world, 1, 1.0).len(), 1);
        assert!(packed_states(&mut world, 2, 1.0).is_empty());

        let changed = world.set_owner(&mut server, id, Some(2), 1.0);
        assert!(changed);
        assert!(packed_states(&mut world, 1, 1.0).is_empty());
        assert_eq!(packed_states(&mut world, 2, 1.0).len(), 1);
    }

    #[test]
    fn uncached_fallback_skips_empty_owner_payload() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        ready_observers(&mut server, &mut world, 2);
        server.flush(0.0);
        while server.poll_transmit().is_some() {}

        // Client-to-server SyncVars are never sent to the owner, but an observer-only component
        // still produces an observer payload. The fallback must match the owned path exactly.
        let mut state = ComponentState::new(SyncVars::new(vec![1], vec![vec![1]]), 0);
        state.sync_mode = SyncMode::Observers;
        state.sync_direction = SyncDirection::ClientToServer;
        let id = world.spawn(
            &mut server,
            NetObject::new(0, 7, vec![Box::new(state)]),
            Some(1),
            0.0,
        );
        world.get_mut(id).unwrap().components[0]
            .state_mut()
            .sync_vars
            .set(0, vec![2]);

        let expected_owner = encode_all(&world.entity_states(1, 1.0));
        let expected_observer = encode_all(&world.entity_states(2, 1.0));
        assert!(
            expected_owner.is_empty(),
            "owner has no ServerToClient state"
        );
        assert_eq!(expected_observer.len(), 1);

        world.set_entity_state_executor(Box::new(SkipExecutor));
        world.plan.packed_time = None;
        assert_eq!(packed_states(&mut world, 1, 1.0), expected_owner);
        assert_eq!(packed_states(&mut world, 2, 1.0), expected_observer);
    }

    #[test]
    fn shrink_disconnect_and_scene_reload_leave_no_stale_plan_entries() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let ids: Vec<u32> = (0..64)
            .map(|value| {
                world.spawn(
                    &mut server,
                    NetObject::new(0, 7, vec![component(value)]),
                    None,
                    0.0,
                )
            })
            .collect();
        ready_observers(&mut server, &mut world, 4);
        for &id in &ids {
            world.get_mut(id).unwrap().components[0]
                .state_mut()
                .sync_vars
                .set(0, vec![0xFF]);
        }
        assert_eq!(packed_states(&mut world, 1, 1.0).len(), ids.len());

        for &id in &ids[..32] {
            world.destroy(&mut server, id, 1.0);
            assert!(!world.plan.slot_by_id.contains_key(&id));
            assert!(
                world
                    .plan
                    .entries
                    .iter()
                    .all(|entry| entry.net_id != id || !entry.active),
                "destroyed net id must not keep an active slot"
            );
        }
        for &id in &ids[32..] {
            world.get_mut(id).unwrap().components[0]
                .state_mut()
                .sync_vars
                .set(0, vec![0xFE]);
        }
        assert_eq!(packed_states(&mut world, 1, 2.0).len(), 32);

        world.on_disconnected(&mut server, 3, 2.0);
        server.on_disconnected(3);
        assert!(!world.plan.visible.contains_key(&3));
        assert!(world.plan.entries.capacity() > 0);
        assert!(
            world
                .plan
                .entries
                .iter()
                .any(|entry| entry.owner_packed.capacity() > 0)
        );
        world.set_entity_state_executor(Box::new(SequentialEntityStateExecutor));
        assert!(!world.spawn_writer.is_empty());
        assert!(world.players.capacity() > 0);
        world.clear_scene();
        assert_eq!(world.players.capacity(), 0);
        assert_eq!(
            std::mem::take(&mut world.spawn_writer)
                .into_bytes()
                .capacity(),
            0
        );
        assert_eq!(world.plan.entries.capacity(), 0);
        assert_eq!(world.plan.slot_by_id.capacity(), 0);
        assert_eq!(world.plan.visible.capacity(), 0);
        assert!(world.plan.executor.is_some());
        assert!(world.plan.slot_by_id.is_empty());
        assert!(world.plan.entries.iter().all(|entry| !entry.active));
        assert!(
            world
                .plan
                .entries
                .iter()
                .all(|entry| entry.owner_packed.is_empty() && entry.observers_packed.is_empty())
        );
        assert!(world.plan.visible.values().all(Vec::is_empty));

        world
            .add_player(&mut server, 1, NetObject::new(0, 99, vec![]), 3.0)
            .unwrap();
        world
            .add_player(&mut server, 2, NetObject::new(0, 99, vec![]), 3.0)
            .unwrap();
        let fresh = world.spawn(
            &mut server,
            NetObject::new(0, 7, vec![component(9)]),
            None,
            3.0,
        );
        assert!(fresh > *ids.last().unwrap());
        world.get_mut(fresh).unwrap().components[0]
            .state_mut()
            .sync_vars
            .set(0, vec![3]);
        let to_first = packed_states(&mut world, 1, 4.0);
        let to_second = packed_states(&mut world, 2, 4.0);
        assert_eq!(to_first, to_second);
        assert_eq!(to_first.len(), 1);
    }

    #[test]
    fn net_ids_remain_monotonic_after_destroy_and_scene_reload() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let first = world.spawn(&mut server, NetObject::new(0, 7, vec![]), None, 0.0);
        world.destroy(&mut server, first, 0.0);
        let second = world.spawn(&mut server, NetObject::new(0, 7, vec![]), None, 0.0);
        assert!(second > first);
        world.clear_scene();
        let third = world.spawn(&mut server, NetObject::new(0, 7, vec![]), None, 0.0);
        assert!(third > second);
    }

    #[test]
    fn executor_builds_one_job_per_distinct_payload_not_per_observer() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let ids: Vec<u32> = (0..3)
            .map(|value| {
                world.spawn(
                    &mut server,
                    NetObject::new(0, 7, vec![component(value)]),
                    None,
                    0.0,
                )
            })
            .collect();
        ready_observers(&mut server, &mut world, 2);
        for &id in &ids {
            world.get_mut(id).unwrap().components[0]
                .state_mut()
                .sync_vars
                .set(0, vec![0x77]);
        }

        let jobs = Arc::new(AtomicUsize::new(0));
        world.set_entity_state_executor(Box::new(CountingExecutor {
            jobs: Arc::clone(&jobs),
            ..CountingExecutor::default()
        }));
        let expected = encode_all(&world.entity_states(1, 1.0));
        assert_eq!(packed_states(&mut world, 1, 1.0), expected);
        assert_eq!(jobs.load(Ordering::Relaxed), ids.len());

        // A second observer and a repeated request in the same tick add no serialization work.
        assert_eq!(packed_states(&mut world, 2, 1.0), expected);
        assert_eq!(packed_states(&mut world, 1, 1.0), expected);
        assert_eq!(jobs.load(Ordering::Relaxed), ids.len());

        for &id in &ids {
            world.get_mut(id).unwrap().components[0]
                .state_mut()
                .sync_vars
                .set(0, vec![0x88]);
        }
        assert_eq!(packed_states(&mut world, 1, 2.0).len(), ids.len());
        assert_eq!(jobs.load(Ordering::Relaxed), ids.len() * 2);
    }

    #[test]
    fn oversized_payload_is_uncached_but_still_emitted_byte_identically() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let id = world.spawn(
            &mut server,
            NetObject::new(0, 7, vec![component(1)]),
            None,
            0.0,
        );
        ready_observers(&mut server, &mut world, 1);
        while server.poll_transmit().is_some() {}

        world.get_mut(id).unwrap().components[0]
            .state_mut()
            .sync_vars
            .set(0, vec![0xAB; MAX_CACHED_PACKED_BYTES]);
        let expected = encode_all(&world.entity_states(1, 1.0));
        let actual = packed_states(&mut world, 1, 1.0);
        assert_eq!(actual, expected);
        assert!(expected[0].len() > MAX_CACHED_PACKED_BYTES);
        assert!(
            world
                .plan
                .entries
                .iter()
                .any(|entry| entry.uncached && entry.owner_packed.is_empty()),
            "an oversized state must not retain a packed copy"
        );
    }

    #[test]
    fn packed_cache_budget_never_drops_states() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let payload_len = 200 * 1024;
        let count = MAX_PACKED_CACHE_BYTES / payload_len + 1;
        let ids: Vec<u32> = (0..count)
            .map(|_| {
                world.spawn(
                    &mut server,
                    NetObject::new(0, 7, vec![large_component(1, payload_len)]),
                    None,
                    0.0,
                )
            })
            .collect();
        ready_observers(&mut server, &mut world, 1);
        while server.poll_transmit().is_some() {}
        for &id in &ids {
            world.get_mut(id).unwrap().components[0]
                .state_mut()
                .sync_vars
                .set(0, vec![0xCD; payload_len]);
        }

        let expected = encode_all(&world.entity_states(1, 1.0));
        let actual = packed_states(&mut world, 1, 1.0);
        assert_eq!(actual, expected);
        assert_eq!(actual.len(), count);
        let cached: usize = world
            .plan
            .entries
            .iter()
            .map(|entry| entry.owner_packed.len() + entry.observers_packed.len())
            .sum();
        assert!(cached <= MAX_PACKED_CACHE_BYTES);
        assert!(
            world.plan.entries.iter().any(|entry| entry.uncached),
            "the total cache bound must leave at least one state uncached"
        );
    }

    #[test]
    fn dirty_grid_and_observer_counts_keep_both_paths_identical() {
        for &observers in &[20, 40, 50, 100] {
            for &dirty_percent in &[0, 1, 10, 50, 100] {
                let mut server = MirrorServer::new(ServerConfig::default());
                let mut world = World::new();
                let ids: Vec<u32> = (0..40)
                    .map(|value| {
                        world.spawn(
                            &mut server,
                            NetObject::new(0, 7, vec![component(value)]),
                            None,
                            0.0,
                        )
                    })
                    .collect();
                for conn in 1..=observers {
                    server.on_connected(conn, 0.0);
                    world.add_player(&mut server, conn, NetObject::new(0, 99, vec![]), 0.0);
                }
                while server.poll_transmit().is_some() {}

                let dirty_count = (ids.len() * dirty_percent).div_ceil(100);
                for &id in &ids[..dirty_count] {
                    world.get_mut(id).unwrap().components[0]
                        .state_mut()
                        .sync_vars
                        .set(0, vec![0x5A]);
                }
                let owned = world.entity_states(1, 1.0);
                let expected = encode_all(&owned);
                assert_eq!(owned.len(), dirty_count);
                assert_eq!(packed_states(&mut world, 1, 1.0), expected);
                for conn in [observers / 2, observers] {
                    assert_eq!(packed_states(&mut world, conn, 1.0), expected);
                }
            }
        }
    }

    #[test]
    fn mass_spawn_with_two_observers_serializes_initial_state_once_per_object() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        for conn in 1..=2 {
            server.on_connected(conn, 0.0);
            world.add_player(&mut server, conn, NetObject::new(0, 99, vec![]), 0.0);
        }
        server.flush(0.0);
        while server.poll_transmit().is_some() {}

        let serializations = Arc::new(AtomicUsize::new(0));
        for _ in 0..800 {
            world.spawn(
                &mut server,
                NetObject::new(0, 7, vec![counting_component(&serializations)]),
                None,
                0.0,
            );
        }
        assert_eq!(
            serializations.load(Ordering::Relaxed),
            800,
            "initial state must be serialized per object, not per observer"
        );

        server.flush(0.0);
        let mut spawns = 0usize;
        while let Some(transmit) = server.poll_transmit() {
            for message in unbatch(&transmit.data).unwrap().1 {
                if matches!(
                    Message::decode(message).unwrap().unwrap(),
                    Message::Spawn(_)
                ) {
                    spawns += 1;
                }
            }
        }
        assert_eq!(spawns, 800 * 2, "every observer still gets every object");
        assert!(server.poll_transmit().is_none(), "outgoing queue drained");
    }

    #[test]
    fn executor_jobs_are_send_and_executors_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<PackedStateJob<'static>>();
        assert_send::<Box<dyn EntityStateExecutor>>();
    }

    #[test]
    fn reversed_completion_order_still_emits_slot_order() {
        let (mut server, mut world, ids) = dirty_world();
        let expected = encode_all(&world.entity_states(1, 1.0));
        world.set_entity_state_executor(Box::new(ReverseExecutor));
        world.plan.packed_time = None;
        assert_eq!(packed_states(&mut world, 1, 1.0), expected);
        assert_eq!(ids.len(), 3);
        let _ = &mut server;
    }

    #[test]
    fn faulty_executors_fall_back_without_losing_or_corrupting_states() {
        let executors: Vec<Box<dyn EntityStateExecutor>> = vec![
            Box::new(SkipExecutor),
            Box::new(DuplicateExecutor),
            Box::new(PanickingExecutor),
        ];
        for executor in executors {
            let (_server, mut world, ids) = dirty_world();
            let expected = encode_all(&world.entity_states(1, 1.0));
            world.set_entity_state_executor(executor);
            world.plan.packed_time = None;
            assert_eq!(
                packed_states(&mut world, 1, 1.0),
                expected,
                "a faulty executor must not change the wire bytes"
            );
            assert_eq!(packed_states(&mut world, 2, 1.0), expected);
            assert!(world.plan.entries.iter().all(|entry| entry.uncached));
            assert_eq!(ids.len(), expected.len());
        }
    }

    #[test]
    fn ownership_transfer_notifies_observers_and_switches_payloads() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let id = world.spawn(
            &mut server,
            NetObject::new(0, 7, vec![component(1)]),
            Some(1),
            0.0,
        );
        ready_observers(&mut server, &mut world, 2);
        server.flush(0.0);
        while server.poll_transmit().is_some() {}

        world.get_mut(id).unwrap().components[0]
            .state_mut()
            .sync_mode = SyncMode::Owner;
        world.get_mut(id).unwrap().components[0]
            .state_mut()
            .sync_vars
            .set(0, vec![9]);
        assert_eq!(packed_states(&mut world, 1, 1.0).len(), 1);
        assert!(packed_states(&mut world, 2, 1.0).is_empty());

        assert!(world.set_owner(&mut server, id, Some(2), 1.0));
        let queued = sent(&mut server, 1.0);
        for conn in [1, 2] {
            assert_eq!(
                queued[&conn],
                vec![Message::ChangeOwner {
                    net_id: id,
                    is_owner: conn == 2,
                    is_local_player: false,
                }]
            );
        }
        assert!(packed_states(&mut world, 1, 1.0).is_empty());
        assert_eq!(packed_states(&mut world, 2, 1.0).len(), 1);
        assert!(!world.set_owner(&mut server, id, Some(2), 1.0));
    }

    #[test]
    fn rpcs_respect_observers_ownership_and_destroyed_objects() {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let shared = world.spawn(&mut server, NetObject::new(0, 7, vec![]), None, 0.0);
        let owned = world.spawn(&mut server, NetObject::new(0, 7, vec![]), Some(1), 0.0);
        ready_observers(&mut server, &mut world, 2);
        server.flush(0.0);
        while server.poll_transmit().is_some() {}

        let call = || RemoteCall {
            net_id: shared,
            component_index: 3,
            function_hash: 0x1234,
            payload: vec![1, 2, 3],
        };
        world.send_rpc(&mut server, call(), true, RELIABLE, 1.0);
        let queued = sent(&mut server, 1.0);
        assert_eq!(queued[&1].len(), 1);
        assert_eq!(queued[&2].len(), 1);

        world.send_rpc(
            &mut server,
            RemoteCall {
                net_id: owned,
                component_index: 0,
                function_hash: 7,
                payload: vec![],
            },
            false,
            RELIABLE,
            2.0,
        );
        let queued = sent(&mut server, 2.0);
        assert!(!queued.contains_key(&1), "owner is excluded from this RPC");
        assert_eq!(queued[&2].len(), 1);

        world.send_target_rpc(
            &mut server,
            RemoteCall {
                net_id: owned,
                component_index: 0,
                function_hash: 9,
                payload: vec![0xAA],
            },
            None,
            RELIABLE,
            3.0,
        );
        let queued = sent(&mut server, 3.0);
        assert_eq!(queued[&1].len(), 1);
        assert!(!queued.contains_key(&2));

        world.send_rpc(
            &mut server,
            RemoteCall {
                net_id: u32::MAX,
                component_index: 0,
                function_hash: 0,
                payload: vec![],
            },
            true,
            RELIABLE,
            4.0,
        );
        assert!(
            sent(&mut server, 4.0).is_empty(),
            "unknown object gets no RPC"
        );

        world.destroy(&mut server, shared, 5.0);
        world.send_rpc(&mut server, call(), true, RELIABLE, 5.0);
        let queued = sent(&mut server, 5.0);
        assert!(
            queued.values().all(|messages| messages
                .iter()
                .all(|m| matches!(m, Message::ObjectDestroy { net_id } if *net_id == shared))),
            "no RPC may be sent to a destroyed object"
        );
    }

    #[test]
    fn visibility_index_is_only_rebuilt_when_it_can_change() {
        let (mut server, mut world, ids) = dirty_world();
        let _ = packed_states(&mut world, 1, 1.0);
        let after_first = world.visibility_rebuilds();
        assert_eq!(after_first, 1, "the first prepared tick builds the index");

        // Same active set, same observers: every later tick may reuse the index.
        for tick in 2..6u64 {
            for &id in &ids {
                world.get_mut(id).unwrap().components[0]
                    .state_mut()
                    .sync_vars
                    .set(0, vec![tick as u8]);
            }
            let _ = packed_states(&mut world, 1, tick as f64);
            assert_eq!(
                world.visibility_rebuilds(),
                after_first,
                "tick {tick} must not rebuild an unchanged index"
            );
        }

        // A different active set moves an object to a different slot: rebuild required.
        world.get_mut(ids[1]).unwrap().components[0]
            .state_mut()
            .clear_dirty(10.0);
        let _ = packed_states(&mut world, 1, 10.0);
        assert_eq!(
            world.visibility_rebuilds(),
            after_first + 1,
            "a changed slot assignment must rebuild"
        );

        // A late observer changes the revision without changing the active set.
        let before = world.visibility_rebuilds();
        world.add_player(&mut server, 3, NetObject::new(0, 99, vec![]), 11.0);
        let _ = packed_states(&mut world, 1, 11.0);
        assert_eq!(
            world.visibility_rebuilds(),
            before + 1,
            "a new observer must rebuild"
        );
    }

    #[test]
    fn identical_recipient_payloads_are_serialized_and_packed_once() {
        let (_server, mut world, ids) = dirty_world();
        packed_states(&mut world, 1, 1.0);
        let stats = world.replication_stats();
        assert_eq!(stats.states, ids.len());
        assert_eq!(
            stats.shared_states,
            ids.len(),
            "a default component selects the same mask for both recipient variants"
        );
        for entry in world.plan.entries.iter().filter(|entry| entry.active) {
            assert!(entry.shared);
            assert!(
                entry.observers_payload.is_empty(),
                "the shared payload is stored once"
            );
            assert!(
                entry.observers_packed.is_empty(),
                "the shared packed message is encoded once"
            );
            assert!(!entry.owner_packed.is_empty());
            assert_eq!(entry.payload(true), entry.payload(false));
            assert_eq!(entry.packed(true), entry.packed(false));
        }
        let stored: usize = world
            .plan
            .entries
            .iter()
            .filter(|entry| entry.active)
            .map(|entry| entry.owner_payload.len() + entry.owner_packed.len())
            .sum();
        assert_eq!(
            stats.payload_bytes + stats.packed_bytes,
            stored,
            "accounting must not count the shared half twice"
        );
    }

    #[test]
    fn differing_recipient_payloads_keep_both_variants() {
        let (_server, mut world, ids) = dirty_world();
        // An owner-only component is selected for the owner and nobody else, so the two payloads
        // differ and neither may be reused.
        world.get_mut(ids[0]).unwrap().components[0]
            .state_mut()
            .sync_mode = SyncMode::Owner;
        packed_states(&mut world, 1, 1.0);
        let stats = world.replication_stats();
        assert_eq!(stats.shared_states, ids.len() - 1);
        let entry = world
            .plan
            .entries
            .iter()
            .find(|entry| entry.net_id == ids[0])
            .expect("active entry");
        assert!(!entry.shared);
        assert!(!entry.owner_payload.is_empty(), "the owner gets the value");
        assert!(
            entry.observers_payload.is_empty(),
            "observers have nothing dirty"
        );
        assert!(entry.observers_packed.is_empty());
    }

    #[test]
    fn mixed_payloads_store_and_pack_both_variants() {
        let (_server, mut world, ids) = dirty_world();
        let mut client_to_server = ComponentState::new(SyncVars::new(vec![1], vec![vec![9]]), 0);
        client_to_server.sync_direction = SyncDirection::ClientToServer;
        client_to_server.sync_vars.set(0, vec![10]);
        world
            .get_mut(ids[0])
            .unwrap()
            .components
            .push(Box::new(client_to_server));
        packed_states(&mut world, 1, 1.0);
        let entry = world
            .plan
            .entries
            .iter()
            .find(|entry| entry.net_id == ids[0])
            .expect("active entry");
        assert!(!entry.shared);
        assert!(!entry.owner_payload.is_empty());
        assert!(
            !entry.observers_payload.is_empty(),
            "the observer payload still carries the shared component"
        );
        assert!(!entry.owner_packed.is_empty());
        assert!(!entry.observers_packed.is_empty());
        assert_ne!(entry.payload(true), entry.payload(false));
        assert_ne!(entry.packed(true), entry.packed(false));
    }

    #[test]
    fn destroy_encodes_the_message_once_for_every_observer() {
        let (mut server, mut world, ids) = dirty_world();
        world.destroy(&mut server, ids[0], 1.0);
        server.flush(1.0);
        let mut destroys = 0usize;
        while let Some(t) = server.poll_transmit() {
            for message in unbatch(&t.data).unwrap().1 {
                if let Ok(Some(Message::ObjectDestroy { net_id })) = Message::decode(message) {
                    assert_eq!(net_id, ids[0]);
                    destroys += 1;
                }
            }
        }
        assert_eq!(destroys, 2, "one destroy per former observer");
        assert!(
            world.control_writer.as_bytes() == Message::ObjectDestroy { net_id: ids[0] }.encode(),
            "the reusable control writer keeps the canonical encoding"
        );
    }
}
