//! The bot connection: LiteNetLib preauthentication, the Mirror handshake (Scene + Seed →
//! Ready + AddPlayer), world state from Spawn/Despawn/EntityState, and the game messages a
//! test client sends. Offline mode only: this is not a production-auth client and never talks
//! to the Central Server.

use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[path = "local_schema_version.rs"]
mod local_schema_version;
use local_schema_version::schema_version;

use litenet::{Config, DataReader, DataWriter, DeliveryMethod, Event, UdpHost};
use mirror_proto::{
    Batcher, Message, NetworkReader, NetworkWriter, RemoteCall, Spawn, function_hash, message_id,
    pack, unbatch, unpack,
};
use sl_proto::{ObjectTemplate, Schema, Templates};

use crate::decode::{self, ComponentView, RoleSync, SssEntry, StatUpdate};

/// `MapGeneration.SeedSynchronizer+SeedMessage`.
pub const SEED_MESSAGE: &str = "MapGeneration.SeedSynchronizer+SeedMessage";
/// `RoundRestarting.RoundRestartMessage`.
pub const ROUND_RESTART_MESSAGE: &str = "RoundRestarting.RoundRestartMessage";
/// `PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage`.
pub const POSITION_OVERRIDE: &str =
    "PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionOverrideMessage";

fn synthetic_lobby_voice(payload: &[u8]) -> Option<(i32, u32)> {
    let frame = sl_game::voice::Frame::read(payload)?;
    if frame.channel != Some(sl_game::voice::Channel::PreGameLobby)
        || frame.opus.len() != 64
        || !frame.opus[4..].iter().all(|&b| b == 0x5a)
    {
        return None;
    }
    let sequence = u32::from_le_bytes(frame.opus[..4].try_into().ok()?);
    Some((frame.speaker, sequence))
}

/// One decoded server message, kept in the event ring for reports and assertions.
#[derive(Clone, Debug)]
pub enum NetEvent {
    Scene(String),
    Seed(i32),
    Spawn {
        net_id: u32,
        asset_id: u32,
        scene_id: u64,
        is_local_player: bool,
        position: [f32; 3],
    },
    /// A spawn arrived for an id that was already present in the current scene.
    DuplicateSpawn(u32),
    Despawn(u32),
    EntityState {
        net_id: u32,
        components: Vec<(usize, String)>,
    },
    Rpc {
        net_id: u32,
        component: u8,
        hash: u16,
        len: usize,
    },
    Role(RoleSync),
    Stat(StatUpdate),
    SearchPromise {
        target: u32,
        start: f64,
        finish: f64,
    },
    PositionOverride(sl_game::waypoints::RelativePosition),
    Restart(u8),
    NotReady,
    SpawnFinished,
    SssPack(Vec<SssEntry>),
    /// A game message the bot does not decode further: id and payload length.
    Game {
        id: u16,
        len: usize,
    },
    /// A message the bot could not decode (kept for diagnostics, never fatal by itself).
    Undecodable {
        id: u16,
        error: String,
    },
    Disconnected(String),
}

/// Events observed by this bot; scene clears are not counted as destroy messages.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct TrafficCounts {
    pub spawns: u64,
    pub destroys: u64,
    pub rpcs: u64,
    pub undecodable: u64,
}

impl TrafficCounts {
    fn observe(&mut self, event: &NetEvent) {
        match event {
            NetEvent::Spawn { .. } => self.spawns = self.spawns.saturating_add(1),
            NetEvent::Despawn(_) => self.destroys = self.destroys.saturating_add(1),
            NetEvent::Rpc { .. } => self.rpcs = self.rpcs.saturating_add(1),
            NetEvent::Undecodable { .. } => self.undecodable = self.undecodable.saturating_add(1),
            _ => {}
        }
    }

    pub fn add(&mut self, other: Self) {
        self.spawns = self.spawns.saturating_add(other.spawns);
        self.destroys = self.destroys.saturating_add(other.destroys);
        self.rpcs = self.rpcs.saturating_add(other.rpcs);
        self.undecodable = self.undecodable.saturating_add(other.undecodable);
    }
}

/// A spawned object as the bot sees it.
#[derive(Clone, Debug)]
pub struct BotObject {
    pub spawn: Spawn,
    /// Local scene generation in which this object was received.
    pub generation: u64,
    /// The template matched by asset id (prefab) or scene id, when known.
    pub template: Option<ObjectTemplate>,
    /// Decoded component states, by component index. Deltas merge into the initial state.
    pub components: BTreeMap<usize, ComponentView>,
}

impl BotObject {
    pub fn var(&self, script: &str, name: &str) -> Option<&serde_json::Value> {
        self.components
            .values()
            .find(|c| c.script == script)
            .and_then(|c| c.var(name))
    }
}

/// The bot's view of the server world.
#[derive(Default)]
pub struct BotWorld {
    pub objects: BTreeMap<u32, BotObject>,
    pub seed: Option<i32>,
    pub scene: Option<String>,
    pub spawn_finished: bool,
    pub generation: u64,
    /// Repeated spawns before a corresponding despawn, across the whole connection.
    pub duplicate_spawns: u64,
    pub last_duplicate_spawn: Option<u32>,
    /// Net-id waypoints in the server's order: objects with `net_id_waypoint`, ids from 32.
    pub waypoints: sl_game::waypoints::Waypoints,
    /// The last restart type received (`RoundRestartMessage`), if any.
    pub restart: Option<u8>,
}

/// A sanitized control message observed on the local test transport.
#[derive(Clone, Debug)]
pub struct CapturedMessage {
    pub channel: u8,
    pub timestamp: f64,
    pub bytes: Vec<u8>,
}

fn capture_control_message(message: &[u8]) -> Option<Vec<u8>> {
    let decoded = Message::decode(message).ok()??;
    let safe = match decoded {
        Message::Ping { .. } => Message::Ping { local_time: 0.0 },
        Message::Pong { .. } => Message::Pong { local_time: 0.0 },
        Message::Ready
        | Message::NotReady
        | Message::AddPlayer
        | Message::TimeSnapshot
        | Message::ObjectSpawnStarted
        | Message::ObjectSpawnFinished => decoded,
        _ => return None,
    };
    Some(safe.encode())
}

impl BotWorld {
    fn insert_object(&mut self, object: BotObject) -> bool {
        let net_id = object.spawn.net_id;
        let duplicate = self.objects.insert(net_id, object).is_some();
        if duplicate {
            self.duplicate_spawns = self.duplicate_spawns.saturating_add(1);
            self.last_duplicate_spawn = Some(net_id);
        }
        duplicate
    }

    /// Count entries retained from a previous scene generation.
    pub fn stale_object_count(&self) -> usize {
        self.objects
            .values()
            .filter(|o| o.generation != self.generation)
            .count()
    }

    /// The world position of a `RelativePosition` through the bot's waypoint table.
    pub fn world(&self, rel: &sl_game::waypoints::RelativePosition) -> [f32; 3] {
        self.waypoints.world(rel)
    }

    fn rebuild_waypoints(&mut self) {
        let anchors: Vec<(u32, [f32; 3])> = self
            .objects
            .values()
            .filter(|o| o.template.as_ref().is_some_and(|t| t.net_id_waypoint))
            .map(|o| (o.spawn.net_id, o.spawn.position))
            .collect();
        self.waypoints = sl_game::waypoints::Waypoints::from_net_ids(anchors);
    }

    /// Clears the scene state on a fast restart, keeping nothing (`World.clear_scene`).
    fn clear_scene(&mut self) {
        self.objects.clear();
        self.generation = self.generation.saturating_add(1);
        self.seed = None;
        self.spawn_finished = false;
        self.waypoints = sl_game::waypoints::Waypoints::default();
    }
}

/// A test client connection.
pub struct Bot {
    pub host: UdpHost,
    pub peer: litenet::PeerId,
    pub server_addr: SocketAddr,
    /// Rejection payload reason bytes observed before the successful challenge.
    pub preauth_reasons: BTreeMap<u8, u64>,
    /// Validated synthetic voice frames indexed by speaker and sequence.
    pub voice_frames: std::collections::BTreeSet<(i32, u32)>,
    pub voice_duplicates: u64,
    pub voice_overflow: u64,
    pub world: BotWorld,
    /// The bot's own player object net id (0 until it spawns).
    pub net_id: u32,
    /// The bot's player id as the server assigned it (`players` console order).
    pub player_id: Option<i32>,
    pub role: Option<RoleSync>,
    /// Latest stat values of the bot's own player: (sync id, max) → value.
    pub stats: BTreeMap<(u8, bool), f64>,
    /// The bot's inventory from `TargetRefreshItems`: (item type, serial).
    pub inventory: Vec<(i32, u16)>,
    pub sss_entries: Vec<SssEntry>,
    /// The server's `ServerRandom` salt (EncryptedChannelManager), for password login.
    pub server_random: Option<String>,
    /// `ServerRoles.TargetSetRemoteAdmin(true)` was received (RA access granted).
    pub ra_granted: bool,
    /// The bot's encrypted channel (set up by the offline password login).
    channel: sl_auth::channel::EncryptedChannel,
    /// The bot's ECDH keys from the password login (to derive the channel key).
    ecdh: Option<sl_crypto::ecdh::EcdhKeys>,
    /// Decrypted game-console lines the server sent (colour#text).
    pub console_lines: Vec<String>,
    /// Ring of the last network events (for failure snapshots).
    pub events: VecDeque<(f64, NetEvent)>,
    pub event_limit: usize,
    /// A bounded sample of decoding problems; `traffic.undecodable` is the total.
    pub undecodable: Vec<(u16, String)>,
    pub traffic: TrafficCounts,
    schema: Schema,
    templates: Templates,
    /// Local clock for batch timestamps (`NetworkTime.localTime`).
    started: Instant,
    /// Scene/seed/ready handshake state for the current scene generation.
    scene_seen: bool,
    seed_seen: bool,
    ready_sent: bool,
    /// The disconnect payload, when the server dropped the connection.
    pub disconnected: Option<String>,
    /// Allowlisted, re-encoded control messages only; no raw or protected payloads.
    pub capture: Option<Vec<CapturedMessage>>,
}

/// `CustomLiteNetLib4MirrorTransport`'s connection request.
fn request([major, minor, patch]: [u8; 3], challenge: Option<(i32, &[u8])>) -> Vec<u8> {
    let mut w = DataWriter::new();
    w.put_u8(0)
        .put_u8(major)
        .put_u8(minor)
        .put_u8(patch)
        .put_bool(false);
    match challenge {
        None => {
            w.put_i32(0);
        }
        Some((id, reply)) => {
            w.put_i32(id).put_bytes_with_length(reply);
        }
    }
    w.into_bytes()
}

impl Bot {
    /// Connects to a local offline server: preauth challenge, then the real connect request.
    pub fn connect(
        server_addr: SocketAddr,
        schema: Schema,
        templates: Templates,
        timeout: Duration,
    ) -> Result<Self, String> {
        Self::connect_with(server_addr, schema, templates, timeout, || Ok(()))
    }

    /// Connect while allowing already-connected clients to service their transports.
    pub fn connect_with(
        server_addr: SocketAddr,
        schema: Schema,
        templates: Templates,
        timeout: Duration,
        service_others: impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        Self::connect_with_local(
            server_addr,
            "127.0.0.1:0".parse().unwrap(),
            schema,
            templates,
            timeout,
            service_others,
        )
    }

    /// Use a distinct loopback source address for local multi-client load testing.
    pub fn connect_with_local(
        server_addr: SocketAddr,
        local_addr: SocketAddr,
        schema: Schema,
        templates: Templates,
        timeout: Duration,
        mut service_others: impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        if !server_addr.ip().is_loopback() || !local_addr.ip().is_loopback() {
            return Err("sl-bot only connects to loopback test servers".into());
        }
        let version = schema_version(schema.game_version.as_deref())?;
        let mut host = UdpHost::bind(local_addr, Config::default()).map_err(|e| e.to_string())?;
        let deadline = Instant::now() + timeout;
        let mut challenge = None;
        let mut preauth_reasons = BTreeMap::new();
        while challenge.is_none() && Instant::now() < deadline {
            service_others()?;
            host.host.connect(server_addr, &request(version, None));
            challenge = host
                .run_until(
                    Duration::from_millis(500),
                    Duration::from_millis(5),
                    |_, e| match e {
                        Event::Disconnected { data, .. } if data.first() == Some(&13) => {
                            let mut r = DataReader::new(&data[1..]);
                            let _mode = r.get_u8().ok()?;
                            let id = r.get_i32().ok()?;
                            let reply = r.get_bytes_with_length().ok()?;
                            Some((id, reply))
                        }
                        Event::Disconnected { data, .. } => {
                            if let Some(reason) = data.first() {
                                *preauth_reasons.entry(*reason).or_insert(0) += 1;
                            }
                            None
                        }
                        _ => None,
                    },
                )
                .map_err(|e| e.to_string())?;
        }
        let (id, bytes) = challenge.ok_or("no preauth challenge (server down or not offline)")?;
        let peer = host
            .host
            .connect(server_addr, &request(version, Some((id, &bytes))))
            .ok_or("connect failed")?;
        Ok(Self {
            host,
            peer,
            server_addr,
            preauth_reasons,
            voice_frames: std::collections::BTreeSet::new(),
            voice_duplicates: 0,
            voice_overflow: 0,
            world: BotWorld::default(),
            net_id: 0,
            player_id: None,
            role: None,
            stats: BTreeMap::new(),
            inventory: Vec::new(),
            sss_entries: Vec::new(),
            server_random: None,
            ra_granted: false,
            channel: sl_auth::channel::EncryptedChannel::default(),
            ecdh: None,
            console_lines: Vec::new(),
            events: VecDeque::new(),
            event_limit: 512,
            undecodable: Vec::new(),
            traffic: TrafficCounts::default(),
            schema,
            templates,
            started: Instant::now(),
            scene_seen: false,
            seed_seen: false,
            ready_sent: false,
            disconnected: None,
            capture: None,
        })
    }

    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    fn record(&mut self, event: NetEvent) {
        self.traffic.observe(&event);
        if let NetEvent::Undecodable { id, error } = &event
            && self.undecodable.len() < 256
        {
            self.undecodable.push((*id, error.clone()));
        }
        let now = self.now();
        self.events.push_back((now, event));
        while self.events.len() > self.event_limit {
            self.events.pop_front();
        }
    }

    /// Sends packed messages in one reliable batch.
    pub fn send_messages(&mut self, messages: &[Vec<u8>]) {
        let mut batch = Batcher::new(usize::MAX);
        for message in messages {
            batch.add_message(message, self.now());
        }
        if let Some(data) = batch.take_batch() {
            let _ = self
                .host
                .host
                .send(self.peer, 0, DeliveryMethod::ReliableOrdered, &data);
        }
    }

    pub fn send_message(&mut self, id: u16, payload: &[u8]) {
        self.send_messages(&[pack(id, payload)]);
    }

    /// A `CommandMessage` on the bot's own player object.
    pub fn command(&mut self, component: u8, hash: u16, payload: &[u8]) {
        let call = RemoteCall {
            net_id: self.net_id,
            component_index: component,
            function_hash: hash,
            payload: payload.to_vec(),
        };
        self.send_messages(&[Message::Command(call).encode()]);
    }

    pub(crate) fn component_index(&self, script: &str) -> Option<u8> {
        let template = self.world.objects.get(&self.net_id)?.template.as_ref()?;
        template.behaviour_index(script).map(|i| i as u8)
    }

    /// Polls the transport once, processing every pending event. Returns the number of
    /// messages processed.
    pub fn poll(&mut self) -> Result<usize, String> {
        self.host.poll().map_err(|e| e.to_string())?;
        let mut count = 0;
        let mut to_send = Vec::new();
        while let Some(event) = self.host.host.poll_event() {
            match event {
                Event::Receive { channel, data, .. } => {
                    let Ok((_, messages)) = unbatch(&data) else {
                        self.record(NetEvent::Undecodable {
                            id: 0,
                            error: "malformed batch".into(),
                        });
                        continue;
                    };
                    for message in messages {
                        count += 1;
                        if self.capture.is_some()
                            && let Some(bytes) = capture_control_message(message)
                        {
                            let timestamp = self.now();
                            if let Some(capture) = &mut self.capture {
                                capture.push(CapturedMessage {
                                    channel,
                                    timestamp,
                                    bytes,
                                });
                            }
                        }
                        self.on_message(message, &mut to_send);
                    }
                }
                Event::Disconnected { reason, data, .. } => {
                    let text = format!("{reason:?}: {} bytes", data.len());
                    self.disconnected = Some(text.clone());
                    self.record(NetEvent::Disconnected(text));
                }
                _ => {}
            }
        }
        if !to_send.is_empty() {
            self.send_messages(&to_send);
        }
        self.host.flush().map_err(|e| e.to_string())?;
        Ok(count)
    }

    fn on_message(&mut self, message: &[u8], to_send: &mut Vec<Vec<u8>>) {
        let Ok((id, payload)) = unpack(message) else {
            self.record(NetEvent::Undecodable {
                id: 0,
                error: "message shorter than its id".into(),
            });
            return;
        };
        if id == message_id(sl_game::voice::MESSAGE)
            && let Some((speaker, sequence)) = synthetic_lobby_voice(payload)
        {
            if self.voice_frames.contains(&(speaker, sequence)) {
                self.voice_duplicates += 1;
            } else if self.voice_frames.len() >= 16_384 {
                self.voice_overflow += 1;
            } else {
                self.voice_frames.insert((speaker, sequence));
            }
            return;
        }
        if id == message_id(SEED_MESSAGE) {
            let seed = NetworkReader::new(payload).read_i32().ok();
            if let Some(seed) = seed {
                self.world.seed = Some(seed);
                self.seed_seen = true;
                self.record(NetEvent::Seed(seed));
            }
            self.maybe_ready(to_send);
            return;
        }
        if id == message_id(ROUND_RESTART_MESSAGE) {
            let kind = payload.first().copied().unwrap_or(0);
            self.world.restart = Some(kind);
            self.record(NetEvent::Restart(kind));
            return;
        }
        if id == message_id(sl_game::roles::ROLE_SYNC_INFO) {
            match decode::decode_role_sync(payload, self.net_id) {
                Ok(sync) => {
                    if sync.net_id == self.net_id {
                        self.role = Some(sync.clone());
                    }
                    self.record(NetEvent::Role(sync));
                }
                Err(e) => self.record(NetEvent::Undecodable {
                    id,
                    error: e.to_string(),
                }),
            }
            return;
        }
        if id == message_id(sl_game::stats::STAT_MESSAGE) {
            match decode::decode_stat(payload) {
                Ok(stat) => {
                    if stat.net_id == self.net_id {
                        self.stats.insert((stat.sync_id, stat.max), stat.value);
                    }
                    self.record(NetEvent::Stat(stat));
                }
                Err(e) => self.record(NetEvent::Undecodable {
                    id,
                    error: e.to_string(),
                }),
            }
            return;
        }
        if id == message_id(sl_game::pickups::SEARCH_SESSION) {
            let mut r = NetworkReader::new(payload);
            if let (Ok(target), Ok(start), Ok(finish)) = (r.read_u32(), r.read_f64(), r.read_f64())
            {
                self.record(NetEvent::SearchPromise {
                    target,
                    start,
                    finish,
                });
            }
            return;
        }
        if id == message_id(POSITION_OVERRIDE) {
            if let Ok(rel) =
                sl_game::waypoints::RelativePosition::read(&mut NetworkReader::new(payload))
            {
                self.record(NetEvent::PositionOverride(rel));
            }
            return;
        }
        if id == message_id(sl_game::auth::ENCRYPTED_MESSAGE) {
            if let Some((level, data)) = sl_auth::channel::decode_outside(payload)
                && let Ok((channel, content)) = self.channel.unpack(level, &data)
            {
                let text = String::from_utf8_lossy(&content).into_owned();
                let _ = channel;
                self.console_lines.push(text);
            }
            return;
        }
        if id == message_id(sl_game::sss::ENTRIES_PACK) {
            match decode::decode_entries_pack(payload) {
                Ok((_, entries)) => {
                    self.sss_entries = entries.clone();
                    self.record(NetEvent::SssPack(entries));
                }
                Err(e) => self.record(NetEvent::Undecodable {
                    id,
                    error: e.to_string(),
                }),
            }
            return;
        }
        match Message::decode(message) {
            Ok(Some(Message::Scene { scene_name, .. })) => {
                let name = scene_name.unwrap_or_default();
                self.world.scene = Some(name.clone());
                self.world.clear_scene();
                self.scene_seen = true;
                self.seed_seen = false;
                self.ready_sent = false;
                self.net_id = 0;
                self.player_id = None;
                self.role = None;
                self.stats.clear();
                self.inventory.clear();
                self.sss_entries.clear();
                self.record(NetEvent::Scene(name));
                self.maybe_ready(to_send);
            }
            Ok(Some(Message::NotReady)) => {
                self.record(NetEvent::NotReady);
            }
            Ok(Some(Message::ObjectSpawnFinished)) => {
                self.world.spawn_finished = true;
                self.record(NetEvent::SpawnFinished);
            }
            Ok(Some(Message::Spawn(spawn))) => {
                if spawn.is_local_player {
                    self.net_id = spawn.net_id;
                }
                self.on_spawn(spawn);
            }
            Ok(Some(Message::ObjectDestroy { net_id })) => {
                self.world.objects.remove(&net_id);
                self.world.rebuild_waypoints();
                self.record(NetEvent::Despawn(net_id));
            }
            Ok(Some(Message::EntityState { net_id, payload })) => {
                self.on_entity_state(net_id, &payload, id);
            }
            Ok(Some(Message::Rpc(call))) => {
                self.on_rpc(&call);
                self.record(NetEvent::Rpc {
                    net_id: call.net_id,
                    component: call.component_index,
                    hash: call.function_hash,
                    len: call.payload.len(),
                });
            }
            Ok(Some(Message::Ping { local_time })) => {
                to_send.push(Message::Pong { local_time }.encode());
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                self.record(NetEvent::Game {
                    id,
                    len: payload.len(),
                });
            }
            Err(e) => self.record(NetEvent::Undecodable {
                id,
                error: e.to_string(),
            }),
        }
    }

    fn maybe_ready(&mut self, to_send: &mut Vec<Vec<u8>>) {
        if self.scene_seen && self.seed_seen && !self.ready_sent {
            to_send.push(Message::Ready.encode());
            to_send.push(Message::AddPlayer.encode());
            self.ready_sent = true;
        }
    }

    fn find_template(&self, spawn: &Spawn) -> Option<ObjectTemplate> {
        if spawn.scene_id != 0 {
            self.templates
                .scene
                .iter()
                .find(|t| t.scene_id == spawn.scene_id)
                .cloned()
        } else {
            self.templates.prefabs.get(&spawn.asset_id).cloned()
        }
    }

    fn on_spawn(&mut self, spawn: Spawn) {
        let template = self.find_template(&spawn);
        if std::env::var("SLBOT_DECODE_TRACE").is_ok() && spawn.is_local_player {
            eprintln!(
                "local spawn: asset_id={}, scene_id={}, template={:?}, payload={:?}",
                spawn.asset_id,
                spawn.scene_id,
                template.as_ref().map(|t| t.object.clone()),
                spawn.payload.as_ref().map(|p| p.len())
            );
        }
        let mut components = BTreeMap::new();
        if let (Some(t), Some(payload)) = (&template, &spawn.payload) {
            match decode::decode_identity(&self.schema, payload, &t.behaviours, true) {
                Ok(decoded) => components = decoded,
                Err(e) => {
                    if std::env::var("SLBOT_DECODE_TRACE").is_ok() {
                        eprintln!(
                            "initial spawn decode error net id {}: {e}; payload length {}",
                            spawn.net_id,
                            payload.len()
                        );
                    }
                    self.record(NetEvent::Undecodable {
                        id: message_id(mirror_proto::messages::names::SPAWN),
                        error: format!("net id {}: {e}", spawn.net_id),
                    })
                }
            }
        }
        // The player id lives in ReferenceHub._playerId.
        if spawn.is_local_player {
            if let Some(view) = components.values().find(|c| c.script == "ReferenceHub")
                && let Some(value) = view.var("_playerId")
            {
                self.player_id = value
                    .get("Value")
                    .and_then(|v| v.as_i64())
                    .map(|v| v as i32);
            }
            if std::env::var("SLBOT_DECODE_TRACE").is_ok() {
                eprintln!(
                    "local player spawn: player_id={:?}, {} components, scripts={:?}",
                    self.player_id,
                    components.len(),
                    components
                        .values()
                        .map(|c| c.script.clone())
                        .collect::<Vec<_>>()
                );
            }
        }
        // The password salt is the HOST's EncryptedChannelManager.ServerRandom (the host
        // player object spawns before ours; every client reads it from there).
        if let Some(view) = components
            .values()
            .find(|c| c.script == "EncryptedChannelManager")
            && let Some(value) = view.var("ServerRandom")
            && let Some(salt) = value.as_str()
            && !salt.is_empty()
        {
            self.server_random = Some(salt.to_owned());
        }
        self.record(NetEvent::Spawn {
            net_id: spawn.net_id,
            asset_id: spawn.asset_id,
            scene_id: spawn.scene_id,
            is_local_player: spawn.is_local_player,
            position: spawn.position,
        });
        let net_id = spawn.net_id;
        if self.world.insert_object(BotObject {
            spawn,
            generation: self.world.generation,
            template,
            components,
        }) {
            self.record(NetEvent::DuplicateSpawn(net_id));
        }
        self.world.rebuild_waypoints();
    }

    fn on_entity_state(&mut self, net_id: u32, payload: &[u8], id: u16) {
        let Some(object) = self.world.objects.get(&net_id) else {
            self.record(NetEvent::Undecodable {
                id,
                error: format!("entity state for unknown net id {net_id}"),
            });
            return;
        };
        let Some(template) = object.template.clone() else {
            return;
        };
        match decode::decode_identity(&self.schema, payload, &template.behaviours, false) {
            Ok(decoded) => {
                let object = self.world.objects.get_mut(&net_id).unwrap();
                let names: Vec<(usize, String)> = decoded
                    .iter()
                    .map(|(i, c)| (*i, c.script.clone()))
                    .collect();
                for (i, delta) in decoded {
                    let entry = object.components.entry(i).or_insert_with(|| delta.clone());
                    for var in delta.vars {
                        match entry.vars.iter_mut().find(|v| v.name == var.name) {
                            Some(existing) => *existing = var,
                            None => entry.vars.push(var),
                        }
                    }
                    entry.raw = delta.raw;
                }
                // Deltas can carry what the initial spawn omitted (the owner payload only
                // includes components dirty at spawn time): the player id and the host's salt.
                if net_id == self.net_id
                    && self.player_id.is_none()
                    && let Some(view) = object
                        .components
                        .values()
                        .find(|c| c.script == "ReferenceHub")
                    && let Some(value) = view.var("_playerId")
                {
                    self.player_id = value
                        .get("Value")
                        .and_then(|v| v.as_i64())
                        .map(|v| v as i32);
                }
                if self.server_random.is_none()
                    && let Some(view) = object
                        .components
                        .values()
                        .find(|c| c.script == "EncryptedChannelManager")
                    && let Some(salt) = view.var("ServerRandom").and_then(|v| v.as_str())
                    && !salt.is_empty()
                {
                    self.server_random = Some(salt.to_owned());
                }
                self.record(NetEvent::EntityState {
                    net_id,
                    components: names,
                });
            }
            Err(e) => {
                if std::env::var("SLBOT_DECODE_TRACE").is_ok() {
                    eprintln!(
                        "decode trace: net id {net_id} object {:?} error {e} payload length {}",
                        object.template.as_ref().map(|t| t.object.clone()),
                        payload.len()
                    );
                    for (i, b) in template.behaviours.iter().enumerate() {
                        let lists = b.state.lists.len();
                        let vars: Vec<&str> = b.sync_vars.iter().map(|(n, _)| n.as_str()).collect();
                        eprintln!(
                            "  component {i}: {} ({}) lists={lists} vars={vars:?}",
                            b.script, b.path
                        );
                    }
                }
                self.record(NetEvent::Undecodable {
                    id,
                    error: format!("net id {net_id}: {e}"),
                })
            }
        }
    }

    fn on_rpc(&mut self, call: &RemoteCall) {
        // Remote Admin access granted (password login or a group assignment).
        if call.function_hash
            == function_hash("System.Void ServerRoles::TargetSetRemoteAdmin(System.Boolean)")
            && call.payload.first() == Some(&1)
        {
            self.ra_granted = true;
        }
        // The offline password login's key exchange: derive the channel key from the
        // server's ECDH public key (the MAC proves the server knows the password too).
        if call.function_hash
            == function_hash(
                "System.Void CentralAuth.PlayerAuthenticationManager::RpcFinishExchange(System.String,System.Byte[])",
            )
        {
            let mut r = NetworkReader::new(&call.payload);
            if let (Ok(Some(server_pem)), Ok(Some(_mac))) =
                (r.read_string(), r.read_bytes_and_size())
                && let Some(keys) = &self.ecdh
                && let Ok(shared) = keys.derive_key(&server_pem)
            {
                self.channel.set_key(shared);
            }
        }
        if call.function_hash
            == function_hash(
                "System.Void InventorySystem.Inventory::TargetRefreshItems(InventorySystem.Items.ItemIdentifier[])",
            )
        {
            let mut r = NetworkReader::new(&call.payload);
            let Ok(Some(count)) = r.read_array_len() else {
                return;
            };
            let mut items = Vec::new();
            for _ in 0..count {
                let (Ok(t), Ok(serial)) = (r.read_i32(), r.read_u16()) else {
                    return;
                };
                items.push((t, serial));
            }
            self.inventory = items;
        }
    }

    /// Polls until `f` returns true over the bot's state, or the timeout passes.
    pub fn wait_until(
        &mut self,
        timeout: Duration,
        f: impl FnMut(&Self) -> bool,
    ) -> Result<bool, String> {
        self.wait_until_with(timeout, f, || Ok(()))
    }

    /// Waits while giving the caller an opportunity to service other clients.
    pub fn wait_until_with(
        &mut self,
        timeout: Duration,
        mut f: impl FnMut(&Self) -> bool,
        mut service_others: impl FnMut() -> Result<(), String>,
    ) -> Result<bool, String> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.poll()?;
            service_others()?;
            if self.disconnected.is_some() {
                return Ok(false);
            }
            if f(self) {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(f(self))
    }

    /// Waits for the local player to spawn (the join handshake completes) and its player id
    /// to arrive (the first EntityState delta after `Players::update` runs `Start`).
    pub fn wait_joined(&mut self, timeout: Duration) -> Result<(), String> {
        self.wait_joined_with(timeout, || Ok(()))
    }

    pub fn wait_joined_with(
        &mut self,
        timeout: Duration,
        service_others: impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        let ok = self.wait_until_with(
            timeout,
            |b| b.net_id != 0 && b.world.spawn_finished && b.player_id.is_some(),
            service_others,
        )?;
        if !ok {
            return Err(format!(
                "join timed out (net id {}, disconnected: {:?})",
                self.net_id, self.disconnected
            ));
        }
        Ok(())
    }

    // ---- Client actions ----------------------------------------------------------------------

    /// `NicknameSync.CmdSetNick` (offline mode applies it once).
    pub fn set_nick(&mut self, nick: &str) -> Result<(), String> {
        let component = self
            .component_index("NicknameSync")
            .ok_or("no NicknameSync on the player object")?;
        let mut w = NetworkWriter::new();
        w.write_string(Some(nick));
        self.command(
            component,
            function_hash(sl_game::nickname::CMD_SET_NICK),
            w.as_bytes(),
        );
        Ok(())
    }

    /// `FpcFromClientMessage`: the bot's own movement state.
    pub fn send_fpc(&mut self, data: &sl_game::fpc::SyncData) {
        let mut w = NetworkWriter::new();
        data.write(&mut w);
        self.send_message(message_id(sl_game::fpc::FPC_FROM_CLIENT), w.as_bytes());
    }

    /// Send an opaque synthetic Opus frame on the lobby voice channel.
    pub fn send_lobby_voice(&mut self, sequence: u32) -> bool {
        let Some(id) = self.player_id else {
            return false;
        };
        let mut writer = NetworkWriter::new();
        sl_game::fpc::write_player_id(&mut writer, id);
        let mut opus = [0x5a; 64];
        opus[..4].copy_from_slice(&sequence.to_le_bytes());
        writer
            .write_u8(sl_game::voice::Channel::PreGameLobby as u8)
            .write_u16(opus.len() as u16)
            .write_bytes(&opus);
        self.send_message(message_id(sl_game::voice::MESSAGE), writer.as_bytes());
        true
    }

    /// `Inventory.CmdSelectItem`.
    pub fn select_item(&mut self, serial: u16) -> Result<(), String> {
        let component = self
            .component_index("InventorySystem.Inventory")
            .ok_or("no Inventory on the player object")?;
        let mut w = NetworkWriter::new();
        w.write_u16(serial);
        self.command(
            component,
            function_hash(sl_game::inventory::CMD_SELECT_ITEM),
            w.as_bytes(),
        );
        Ok(())
    }

    /// `Inventory.CmdDropItem`.
    pub fn drop_item(&mut self, serial: u16, try_throw: bool) -> Result<(), String> {
        let component = self
            .component_index("InventorySystem.Inventory")
            .ok_or("no Inventory on the player object")?;
        let mut w = NetworkWriter::new();
        w.write_u16(serial).write_bool(try_throw);
        self.command(
            component,
            function_hash(sl_game::inventory::CMD_DROP_ITEM),
            w.as_bytes(),
        );
        Ok(())
    }

    /// `Inventory.CmdConfirmAcquisition`.
    pub fn confirm_acquisition(&mut self, serials: &[u16]) -> Result<(), String> {
        let component = self
            .component_index("InventorySystem.Inventory")
            .ok_or("no Inventory on the player object")?;
        let mut w = NetworkWriter::new();
        w.write_array_len(Some(serials.len()));
        for serial in serials {
            w.write_u16(*serial);
        }
        self.command(
            component,
            function_hash(sl_game::inventory::CMD_CONFIRM_ACQUISITION),
            w.as_bytes(),
        );
        Ok(())
    }

    /// `InteractionCoordinator.CmdServerInteract` (doors, lockers, elevators...).
    pub fn interact(&mut self, target_net_id: u32, collider_id: u8) -> Result<(), String> {
        let component = self
            .component_index("PlayerRoles.FirstPersonControl.FpcInteract")
            .or_else(|| self.first_interact_component())
            .ok_or("no interaction component on the player object")?;
        let mut w = NetworkWriter::new();
        w.write_u32(target_net_id).write_u8(collider_id);
        self.command(
            component,
            function_hash(sl_game::doors::CMD_SERVER_INTERACT),
            w.as_bytes(),
        );
        Ok(())
    }

    fn first_interact_component(&self) -> Option<u8> {
        // The command is routed by hash, not component; any owned component index works, but
        // the game sends it on the InteractionCoordinator's own behaviour.
        let template = self.world.objects.get(&self.net_id)?.template.as_ref()?;
        template
            .behaviours
            .iter()
            .position(|b| b.script.contains("InteractionCoordinator"))
            .map(|i| i as u8)
            .or(Some(0))
    }

    /// `SearchRequest`: asks to pick a floor item up.
    pub fn search(&mut self, id: u8, target_net_id: u32) {
        let mut w = NetworkWriter::new();
        w.write_u8(id)
            .write_u32(target_net_id)
            .write_f64(0.0)
            .write_f64(0.0);
        self.send_message(message_id(sl_game::pickups::SEARCH_REQUEST), w.as_bytes());
    }

    /// `SSSClientResponse`: answers a server-specific setting.
    pub fn sss_respond(&mut self, type_code: u8, setting_id: i32, value: &[u8]) {
        let mut w = NetworkWriter::new();
        w.write_u8(type_code)
            .write_i32(setting_id)
            .write_i32(value.len() as i32)
            .write_bytes(value);
        self.send_message(message_id(sl_game::sss::CLIENT_RESPONSE), w.as_bytes());
    }

    /// `CmdHandlePasswordAuthentication`: the offline RA password login. Signs the bot's ECDH
    /// public key with `HMAC-SHA512(DerivePassword(password, ServerRandom, clientSalt))`, which
    /// both proves the password and sets up the encrypted channel (`RpcFinishExchange`).
    /// This is the game's own supported mechanism for offline testing, not an auth bypass.
    pub fn password_login(&mut self, password: &str) -> Result<(), String> {
        let component = self
            .component_index("CentralAuth.PlayerAuthenticationManager")
            .ok_or("no PlayerAuthenticationManager on the player object")?;
        let server_random = self
            .server_random
            .clone()
            .ok_or("ServerRandom not synced yet")?;
        let keys = sl_crypto::ecdh::EcdhKeys::generate();
        let pem = keys.public_key_pem();
        self.ecdh = Some(keys);
        // A fixed 32-character alphanumeric salt keeps the login reproducible in reports.
        let client_salt = "SLBotTestClientSalt0123456789abc";
        let key = sl_crypto::password::derive_password(password, &server_random, client_salt);
        let signature = sl_crypto::password::hmac_sha512(&key, pem.as_bytes());
        let mut w = NetworkWriter::new();
        w.write_string(Some(client_salt))
            .write_bytes_and_size(Some(&signature))
            .write_string(Some(&pem));
        self.command(
            component,
            function_hash(sl_game::auth::CMD_HANDLE_PASSWORD_AUTHENTICATION),
            w.as_bytes(),
        );
        if std::env::var("SLBOT_DECODE_TRACE").is_ok() {
            eprintln!(
                "password login sent: component {component}, hash {}, payload {} bytes",
                function_hash(sl_game::auth::CMD_HANDLE_PASSWORD_AUTHENTICATION),
                w.len()
            );
        }
        Ok(())
    }

    /// `SpectatedNetIdSyncMessage`: selects a spectating target.
    pub fn spectate(&mut self, target_net_id: u32) {
        let mut w = NetworkWriter::new();
        w.write_u32(target_net_id);
        self.send_message(
            message_id(sl_game::session::spectating::SPECTATED_NET_ID_SYNC_MESSAGE),
            w.as_bytes(),
        );
    }

    /// Disconnects the transport cleanly.
    pub fn disconnect(&mut self) {
        self.host.host.disconnect(self.peer, &[]);
        let _ = self.host.flush();
    }

    /// The bot's health as last synced (sync id 0, current).
    pub fn health(&self) -> Option<f64> {
        self.stats.get(&(0, false)).copied()
    }

    /// The bot's hume shield as last synced (sync id 4, current).
    pub fn hume_shield(&self) -> Option<f64> {
        self.stats.get(&(4, false)).copied()
    }

    /// The bot's world position from its last role sync.
    pub fn position(&self) -> Option<[f32; 3]> {
        let rel = self.role.as_ref()?.position.as_ref()?;
        Some(self.world.world(rel))
    }

    /// A snapshot of the last events for a failure report.
    pub fn event_snapshot(&self) -> Vec<(f64, NetEvent)> {
        self.events.iter().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_bot_advertises_the_loaded_game_schema_version() {
        for (text, expected) in [("14.2.9", [14, 2, 9]), ("15.0.0", [15, 0, 0])] {
            let version = schema_version(Some(text)).unwrap();
            assert_eq!(version, expected);
            for payload in [request(version, None), request(version, Some((12, &[7])))] {
                assert_eq!(&payload[1..4], &expected);
            }
        }
        for invalid in [
            None,
            Some("15"),
            Some("15.0.beta"),
            Some("15.0.0.1"),
            Some("256.0.0"),
        ] {
            assert!(schema_version(invalid).is_err());
        }
    }

    #[test]
    fn synthetic_voice_requires_exact_channel_payload_and_sequence() {
        let mut writer = NetworkWriter::new();
        sl_game::fpc::write_player_id(&mut writer, 314);
        let mut frame = [0x5a; 64];
        frame[..4].copy_from_slice(&123u32.to_le_bytes());
        writer
            .write_u8(sl_game::voice::Channel::PreGameLobby as u8)
            .write_u16(64)
            .write_bytes(&frame);
        let payload = writer.as_bytes().to_vec();
        assert_eq!(synthetic_lobby_voice(&payload), Some((314, 123)));
        let mut corrupt = payload.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        assert!(synthetic_lobby_voice(&corrupt).is_none());
        assert!(synthetic_lobby_voice(&payload[..payload.len() - 1]).is_none());
        let mut other_channel = NetworkWriter::new();
        sl_game::fpc::write_player_id(&mut other_channel, 314);
        other_channel
            .write_u8(sl_game::voice::Channel::Radio as u8)
            .write_u16(64)
            .write_bytes(&frame);
        assert!(synthetic_lobby_voice(other_channel.as_bytes()).is_none());
    }

    fn object(net_id: u32, generation: u64) -> BotObject {
        BotObject {
            spawn: Spawn {
                net_id,
                is_local_player: false,
                is_owner: false,
                scene_id: 0,
                asset_id: 0,
                position: [0.0; 3],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0; 3],
                payload: None,
            },
            generation,
            template: None,
            components: BTreeMap::new(),
        }
    }

    #[test]
    fn repeated_active_id_is_recorded_but_reuse_after_despawn_is_not() {
        let mut world = BotWorld::default();
        assert!(!world.insert_object(object(7, world.generation)));
        assert!(world.insert_object(object(7, world.generation)));
        assert_eq!(world.duplicate_spawns, 1);
        assert_eq!(world.last_duplicate_spawn, Some(7));
        world.objects.remove(&7);
        assert!(!world.insert_object(object(7, world.generation)));
        assert_eq!(world.duplicate_spawns, 1);
    }

    #[test]
    fn scene_generation_detects_all_stale_objects() {
        let mut world = BotWorld {
            seed: Some(42),
            ..BotWorld::default()
        };
        world.insert_object(object(100, world.generation));
        world.clear_scene();
        assert!(world.objects.is_empty());
        assert!(world.seed.is_none());
        world.insert_object(object(1, world.generation));
        world.insert_object(object(500, world.generation - 1));
        assert_eq!(world.stale_object_count(), 1);
    }

    #[test]
    fn capture_allows_only_sanitized_control_messages() {
        let ping = Message::Ping { local_time: 123.0 }.encode();
        let captured = capture_control_message(&ping).unwrap();
        assert_eq!(
            Message::decode(&captured).unwrap(),
            Some(Message::Ping { local_time: 0.0 })
        );
        let mut with_trailing_data = Message::Ready.encode();
        with_trailing_data.extend_from_slice(b"synthetic-secret");
        assert_eq!(
            capture_control_message(&with_trailing_data),
            Some(Message::Ready.encode())
        );
        let encrypted = pack(
            message_id(sl_game::auth::ENCRYPTED_MESSAGE),
            b"synthetic-secret",
        );
        assert!(capture_control_message(&encrypted).is_none());
        assert!(capture_control_message(&pack(0xffff, b"synthetic-private-data")).is_none());
    }

    #[test]
    fn observed_events_accumulate_across_reconnects() {
        let mut before = TrafficCounts::default();
        before.observe(&NetEvent::Spawn {
            net_id: 1,
            asset_id: 0,
            scene_id: 0,
            is_local_player: false,
            position: [0.0; 3],
        });
        before.observe(&NetEvent::Despawn(1));
        let mut after = TrafficCounts::default();
        after.observe(&NetEvent::Rpc {
            net_id: 1,
            component: 0,
            hash: 1,
            len: 0,
        });
        after.observe(&NetEvent::Undecodable {
            id: 0,
            error: "bad".into(),
        });
        before.add(after);
        assert_eq!(
            (
                before.spawns,
                before.destroys,
                before.rpcs,
                before.undecodable
            ),
            (1, 1, 1, 1)
        );
    }
}
