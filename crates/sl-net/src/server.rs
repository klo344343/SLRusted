//! Sans-IO port of `Mirror.NetworkServer`'s connection handling: per-connection unbatching and
//! batching, message dispatch, Ping/Pong, time snapshots and the ready state.
//!
//! Transport events go in through `on_*`; batches to send come out of [`MirrorServer::broadcast`]
//! and [`MirrorServer::poll_transmit`]. Times are `NetworkTime.localTime`: seconds since start.

use std::collections::{BTreeMap, HashSet, VecDeque};

use litenet::DeliveryMethod;
use mirror_proto::{Batcher, Message, NetworkWriter, RemoteCall, unbatch, unpack};
use sl_metrics::Metrics;
use sl_plugin_api::{Cancellable, ConnectionClosed, ConnectionOpened, ConnectionOpening, EventBus};

/// Mirror connection id: the LiteNetLib peer id plus one (0 is the host's local connection).
pub type ConnectionId = i32;

/// `LiteNetLib4MirrorTransport.channels`, indexed by Mirror channel id.
pub const CHANNELS: [DeliveryMethod; 5] = [
    DeliveryMethod::ReliableOrdered,
    DeliveryMethod::Unreliable,
    DeliveryMethod::Sequenced,
    DeliveryMethod::ReliableSequenced,
    DeliveryMethod::ReliableUnordered,
];

/// `Channels.Reliable` / `Channels.Unreliable`.
pub const RELIABLE: u8 = 0;
pub const UNRELIABLE: u8 = 1;

/// Whether a failed send requires disconnect rather than silently dropping the message.
pub(crate) fn is_reliable_delivery(delivery: DeliveryMethod) -> bool {
    matches!(
        delivery,
        DeliveryMethod::ReliableOrdered
            | DeliveryMethod::ReliableUnordered
            | DeliveryMethod::ReliableSequenced
    )
}

/// `NetworkTime.PingInterval`, seconds.
pub const PING_INTERVAL: f64 = 2.0;

/// Smallest MTU that can carry a timestamped, length-prefixed Mirror message on every channel.
pub const MIN_SERVER_MTU: usize = litenet::packet::CHANNELED_HEADER_SIZE
    + mirror_proto::batch::TIMESTAMP_SIZE
    + 1 // minimum variable-length size prefix
    + std::mem::size_of::<u16>(); // Mirror message ID

#[derive(Clone, Debug)]
pub struct ServerConfig {
    /// `server_tickrate` (Mirror's `sendRate`).
    pub send_rate: u32,
    /// `NetworkManager.networkSceneName`, sent in `SceneMessage` on connect.
    pub scene_name: String,
    /// The peer MTU (fixed in SCP:SL's LiteNetLib).
    pub mtu: usize,
    pub max_connections: usize,
    /// `disconnectInactiveConnections` / `disconnectInactiveTimeout`.
    pub inactive_timeout: Option<f64>,
    /// Per-connection game-message rate guard (messages per second, sustained). The game
    /// has no such limit. Its compatibility with every legitimate burst is not proven.
    /// Over the limit, messages are dropped (counted), never disconnected. 0 disables it.
    pub message_rate_limit: u32,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            send_rate: 60,
            scene_name: "Facility".into(),
            mtu: litenet::packet::MTU,
            max_connections: usize::MAX,
            inactive_timeout: None,
            message_rate_limit: 4096,
        }
    }
}

impl ServerConfig {
    /// Validate the Mirror threshold against the fixed LiteNetLib transport MTU.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(MIN_SERVER_MTU..=litenet::packet::MTU).contains(&self.mtu) {
            return Err("Mirror MTU must fit a message and not exceed the transport MTU");
        }
        Ok(())
    }

    /// `LiteNetLib4MirrorCore.GetMaxPacketSize`, which is also the batch threshold.
    pub fn max_packet_size(&self, channel: u8) -> usize {
        match CHANNELS.get(channel as usize) {
            Some(DeliveryMethod::ReliableUnordered | DeliveryMethod::ReliableOrdered) => {
                65535usize.saturating_mul(self.mtu.saturating_sub(6))
            }
            Some(DeliveryMethod::Sequenced | DeliveryMethod::ReliableSequenced) => {
                self.mtu.saturating_sub(4)
            }
            Some(DeliveryMethod::Unreliable) => self.mtu.saturating_sub(1),
            None => 0,
        }
    }

    /// `NetworkMessages.MaxMessageSize`.
    pub fn max_message_size(&self, channel: u8) -> usize {
        let max = self.max_packet_size(channel);
        let overhead = mirror_proto::batch::TIMESTAMP_SIZE + var_uint_size(max as u64);
        max.saturating_sub(overhead)
    }
}

fn var_uint_size(v: u64) -> usize {
    let mut w = mirror_proto::NetworkWriter::new();
    w.write_var_u64(v);
    w.len()
}

/// What happened on a connection that the game has to handle.
#[derive(Clone, Debug, PartialEq)]
pub enum ServerEvent {
    Connected(ConnectionId),
    /// `ReadyMessage`: the connection is now ready; the game spawns its observed objects.
    Ready(ConnectionId),
    AddPlayer(ConnectionId),
    Command {
        conn: ConnectionId,
        call: RemoteCall,
    },
    EntityState {
        conn: ConnectionId,
        net_id: u32,
        payload: Vec<u8>,
    },
    /// A game message registered with [`MirrorServer::register`].
    Message {
        conn: ConnectionId,
        id: u16,
        payload: Vec<u8>,
    },
    /// The connection is gone (transport disconnect or kicked by the server).
    Disconnected(ConnectionId),
}

/// An outgoing batch for the transport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transmit {
    pub conn: ConnectionId,
    /// Mirror channel id; also the LiteNetLib channel number.
    pub channel: u8,
    pub delivery: DeliveryMethod,
    pub data: Vec<u8>,
}

/// What one Mirror send tick put into the batchers, for the Runtime Monitor. Reset at the start
/// of every send tick; a frame that is not a send tick keeps the previous values. These are
/// owner-side counts: a batch is not a delivered datagram and `entity_states` counts messages,
/// not recipients that had already disconnected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SendTickStats {
    /// Monotonic send-tick serial. A consumer that reads the stats once per frame can tell an
    /// unchanged frame from a new tick with an identical shape (for example an empty tick).
    pub tick: u64,
    /// Connections visited by the tick (ready or not).
    pub connections: usize,
    /// `EntityState` messages added to reliable batchers by ready connections.
    pub entity_states: u64,
    /// Batches handed to the transport, all channels.
    pub batches: u64,
    /// Bytes of those batches.
    pub batch_bytes: u64,
}

/// One connection's reliable batcher for the duration of a send tick. Resolving it once removes a
/// connection lookup, a channel-limit lookup and a batcher search per entity state, which is the
/// dominant per-message cost for a large observer set. The size check, disconnect policy and
/// batch bytes are exactly those of [`MirrorServer::send_packed`].
struct ConnectionEmit<'a> {
    batchers: &'a mut Vec<(u8, Batcher)>,
    /// Index of the reliable batcher, resolved on the first accepted message so a ready
    /// connection with nothing to send does not gain an empty batcher.
    batcher: Option<usize>,
    threshold: usize,
    max_message_size: usize,
    timestamp: f64,
    accepted: u64,
    rejected: bool,
}

impl ConnectionEmit<'_> {
    fn push(&mut self, packed: &[u8]) {
        if self.rejected {
            return;
        }
        if packed.len() < std::mem::size_of::<u16>() || packed.len() > self.max_message_size {
            // A rejected reliable message disconnects its recipient; the messages already batched
            // for it keep their normal flush path.
            self.rejected = true;
            return;
        }
        let index = match self.batcher {
            Some(index) => index,
            None => {
                let index = match self.batchers.iter().position(|(ch, _)| *ch == RELIABLE) {
                    Some(index) => index,
                    None => {
                        self.batchers.push((RELIABLE, Batcher::new(self.threshold)));
                        self.batchers.len() - 1
                    }
                };
                self.batcher = Some(index);
                index
            }
        };
        self.batchers[index].1.add_message(packed, self.timestamp);
        self.accepted += 1;
    }
}

#[derive(Debug)]
struct Connection {
    ready: bool,
    closing: bool,
    /// Batchers in creation order (`Dictionary` enumeration order).
    batchers: Vec<(u8, Batcher)>,
    last_message_time: f64,
    last_ping_time: f64,
    remote_timestamp: f64,
    rtt: Option<f64>,
    /// Token bucket for the game-message rate guard: tokens, last refill time.
    rate_tokens: f64,
    rate_refill: f64,
}

#[derive(Debug)]
pub struct MirrorServer {
    config: ServerConfig,
    // MTU is immutable after construction. Calculating the varint overhead on every
    // send would allocate a temporary writer for every recipient and message.
    channel_limits: [(usize, usize); CHANNELS.len()],
    scene_loading: bool,
    connections: BTreeMap<ConnectionId, Connection>,
    registered: HashSet<u16>,
    last_send_time: f64,
    events: VecDeque<ServerEvent>,
    transmits: VecDeque<Transmit>,
    disconnects: VecDeque<(ConnectionId, Option<Vec<u8>>)>,
    metrics: Option<std::sync::Arc<Metrics>>,
    plugin_events: EventBus,
    /// Reused connection list for the send tick: no allocation per tick.
    send_conns: Vec<ConnectionId>,
    /// Reused encoder for the per-tick control messages (time snapshot, ping), which are the
    /// same bytes for every recipient.
    control_writer: NetworkWriter,
    send_stats: SendTickStats,
}

impl MirrorServer {
    pub fn new(config: ServerConfig) -> Self {
        Self::try_new(config).expect("invalid Mirror server configuration")
    }

    /// Reject invalid thresholds before creating any connection or batcher.
    pub fn try_new(config: ServerConfig) -> Result<Self, &'static str> {
        config.validate()?;
        let channel_limits = std::array::from_fn(|channel| {
            let channel = channel as u8;
            (
                config.max_packet_size(channel),
                config.max_message_size(channel),
            )
        });
        Ok(Self {
            config,
            channel_limits,
            scene_loading: false,
            connections: BTreeMap::new(),
            registered: HashSet::new(),
            last_send_time: 0.0,
            events: VecDeque::new(),
            transmits: VecDeque::new(),
            disconnects: VecDeque::new(),
            metrics: None,
            plugin_events: EventBus::default(),
            send_conns: Vec::new(),
            control_writer: NetworkWriter::new(),
            send_stats: SendTickStats::default(),
        })
    }

    /// Attaches the metric registry (message/batch counters).
    pub fn set_metrics(&mut self, metrics: std::sync::Arc<Metrics>) {
        metrics
            .active_connections
            .set(self.connections.len() as u64);
        self.metrics = Some(metrics);
    }

    pub fn config(&self) -> &ServerConfig {
        &self.config
    }

    /// `NetworkServer.active`: the Mirror server is started and has finished loading the
    /// initial scene. The Rust binary only constructs the server once it is listening.
    pub fn is_active(&self) -> bool {
        !self.scene_loading
    }

    /// Registers trusted, statically linked Rust event handlers for this server instance.
    ///
    /// ```
    /// use sl_net::{MirrorServer, ServerConfig};
    /// use sl_plugin_api::{Cancellable, ConnectionOpening};
    /// let mut server = MirrorServer::new(ServerConfig::default());
    /// server.plugin_events().subscribe::<ConnectionOpening>(|event| event.cancel()).unwrap();
    /// server.on_connected(1, 0.0);
    /// assert_eq!(server.poll_disconnect(), Some((1, None)));
    /// ```
    pub fn plugin_events(&mut self) -> &mut EventBus {
        &mut self.plugin_events
    }

    /// A config reload changed the send rate or the slot count. Existing connections are
    /// untouched; the new rate applies from the next send interval.
    pub fn set_live_config(&mut self, send_rate: u32, max_connections: usize) {
        self.config.send_rate = send_rate.max(1);
        self.config.max_connections = max_connections;
    }

    /// Accepts a game message id. Like Mirror, a message without a handler disconnects the client.
    pub fn register(&mut self, id: u16) {
        self.registered.insert(id);
    }

    pub fn connections(&self) -> impl Iterator<Item = ConnectionId> + '_ {
        self.connections.keys().copied()
    }

    /// Fills `out` with every ready connection id, ascending. One pass over the map: callers
    /// that used to filter `connections()` with `is_ready` did a second tree lookup per element,
    /// which a mass spawn repeats for every new object.
    pub fn ready_connections(&self, out: &mut Vec<ConnectionId>) {
        out.clear();
        out.extend(
            self.connections
                .iter()
                .filter(|(_, c)| c.ready)
                .map(|(&id, _)| id),
        );
    }

    /// Counters from the last send tick (see [`SendTickStats`]).
    pub fn last_send_stats(&self) -> SendTickStats {
        self.send_stats
    }

    /// Whether this recipient has a connection, including before it becomes ready.
    pub fn has_connection(&self, conn: ConnectionId) -> bool {
        self.connections.contains_key(&conn)
    }

    pub fn is_ready(&self, conn: ConnectionId) -> bool {
        self.connections.get(&conn).is_some_and(|c| c.ready)
    }

    /// Latest round trip time measured with Ping/Pong, seconds.
    pub fn rtt(&self, conn: ConnectionId) -> Option<f64> {
        self.connections.get(&conn).and_then(|c| c.rtt)
    }

    /// The sender timestamp of the last batch received on the connection.
    pub fn remote_timestamp(&self, conn: ConnectionId) -> Option<f64> {
        self.connections.get(&conn).map(|c| c.remote_timestamp)
    }

    pub fn poll_event(&mut self) -> Option<ServerEvent> {
        let event = self.events.pop_front()?;
        if !matches!(
            event,
            ServerEvent::Connected(_) | ServerEvent::Disconnected(_)
        ) && let Some(metrics) = &self.metrics
        {
            metrics.message_events_delivered.inc();
        }
        Some(event)
    }

    pub fn poll_transmit(&mut self) -> Option<Transmit> {
        self.transmits.pop_front()
    }

    /// Pending Mirror transmits: count and total payload bytes. Diagnostic for backpressure;
    /// the production driver drains this queue on every send tick.
    pub fn transmit_queue(&self) -> (usize, usize) {
        (
            self.transmits.len(),
            self.transmits.iter().map(|t| t.data.len()).sum(),
        )
    }

    /// Bytes retained by per-connection Mirror batchers before they become transmits.
    pub fn batcher_buffers(&self) -> (usize, usize) {
        let mut batches = 0;
        let mut bytes = 0;
        for connection in self.connections.values() {
            for (_, batcher) in &connection.batchers {
                batches += 1;
                bytes += batcher.buffered_bytes();
            }
        }
        (batches, bytes)
    }

    /// Connections the transport should disconnect, with optional payload
    /// bytes carried by the transport Disconnect packet (15.0 kick reasons).
    pub fn poll_disconnect(&mut self) -> Option<(ConnectionId, Option<Vec<u8>>)> {
        self.disconnects.pop_front()
    }

    /// `OnTransportConnected` + `OnServerAuthenticated` (SCP:SL has no Mirror authenticator).
    pub fn on_connected(&mut self, conn: ConnectionId, now: f64) {
        if conn == 0
            || self.connections.contains_key(&conn)
            || self.connections.len() >= self.config.max_connections
        {
            self.disconnects.push_back((conn, None));
            return;
        }
        let mut opening = ConnectionOpening::new(conn);
        self.plugin_events.dispatch(&mut opening);
        if opening.is_cancelled() {
            self.disconnects.push_back((conn, None));
            return;
        }
        self.connections.insert(
            conn,
            Connection {
                ready: false,
                closing: false,
                batchers: Vec::new(),
                last_message_time: now,
                last_ping_time: 0.0,
                remote_timestamp: 0.0,
                rtt: None,
                rate_tokens: self.config.message_rate_limit as f64,
                rate_refill: now,
            },
        );
        if let Some(metrics) = &self.metrics {
            metrics
                .active_connections
                .set(self.connections.len() as u64);
        }
        self.events.push_back(ServerEvent::Connected(conn));
        self.plugin_events.dispatch(&mut ConnectionOpened {
            connection_id: conn,
        });
        if !self.scene_loading {
            self.send_scene(conn, now);
        }
    }

    fn send_scene(&mut self, conn: ConnectionId, now: f64) {
        if !self.config.scene_name.is_empty() {
            let scene = Message::Scene {
                scene_name: Some(self.config.scene_name.clone()),
                operation: mirror_proto::messages::SceneOperation::Normal,
                custom_handling: false,
            };
            self.send(conn, &scene, RELIABLE, now);
        }
    }

    /// `ServerChangeScene`: keep the transport peers but stop publishing the old scene.
    pub fn begin_scene_reload(&mut self, now: f64) {
        self.scene_loading = true;
        let connections: Vec<_> = self.connections().collect();
        for conn in connections {
            self.set_not_ready(conn, now);
        }
    }

    /// Send the same scene name again. Each client must send `Ready` and `AddPlayer` for it.
    pub fn finish_scene_reload(&mut self, now: f64) {
        self.scene_loading = false;
        let connections: Vec<_> = self.connections().collect();
        for conn in connections {
            self.send_scene(conn, now);
        }
    }

    /// `OnTransportDisconnected`.
    pub fn on_disconnected(&mut self, conn: ConnectionId) {
        if self.connections.remove(&conn).is_some() {
            if let Some(metrics) = &self.metrics {
                metrics
                    .active_connections
                    .set(self.connections.len() as u64);
            }
            self.events.push_back(ServerEvent::Disconnected(conn));
            self.plugin_events.dispatch(&mut ConnectionClosed {
                connection_id: conn,
            });
        }
    }

    /// `NetworkConnectionToClient.Disconnect`.
    pub fn disconnect(&mut self, conn: ConnectionId) {
        self.disconnect_inner(conn, None);
    }

    /// Disconnects with payload bytes in the transport Disconnect packet
    /// (15.0 `DisconnectClient` with a typed disconnect response).
    pub fn disconnect_with_data(&mut self, conn: ConnectionId, data: Vec<u8>) {
        self.disconnect_inner(conn, Some(data));
    }

    fn disconnect_inner(&mut self, conn: ConnectionId, data: Option<Vec<u8>>) {
        if let Some(c) = self.connections.get_mut(&conn)
            && !c.closing
        {
            c.ready = false;
            c.closing = true;
            self.disconnects.push_back((conn, data));
        }
    }

    /// `OnTransportData`: unbatches and dispatches; a malformed batch or an unknown message
    /// disconnects the client, like Mirror.
    pub fn on_data(&mut self, conn: ConnectionId, data: &[u8], now: f64) {
        if !self.connections.contains_key(&conn) {
            return;
        }
        let Ok((timestamp, messages)) = unbatch(data) else {
            if let Some(m) = &self.metrics {
                m.malformed_disconnects.inc();
            }
            self.disconnect(conn);
            return;
        };
        if let Some(m) = &self.metrics {
            m.batches_in.inc();
            m.messages_in.add(messages.len() as u64);
        }
        for message in messages {
            if message.len() < 2 || !self.dispatch(conn, message, timestamp, now) {
                if let Some(m) = &self.metrics {
                    m.malformed_disconnects.inc();
                }
                self.disconnect(conn);
                return;
            }
        }
    }

    /// The game-message rate guard: a token bucket refilled at `message_rate_limit` per
    /// second with a one-second burst. Returns whether the message may be handled. Mirror's
    /// own messages (ping/pong/ready) are exempt; only game messages and commands count.
    fn rate_allow(&mut self, conn: ConnectionId, now: f64) -> bool {
        let limit = self.config.message_rate_limit;
        if limit == 0 {
            return true;
        }
        let Some(c) = self.connections.get_mut(&conn) else {
            return false;
        };
        let elapsed = (now - c.rate_refill).max(0.0);
        c.rate_refill = now;
        c.rate_tokens = (c.rate_tokens + elapsed * limit as f64).min(limit as f64);
        if c.rate_tokens >= 1.0 {
            c.rate_tokens -= 1.0;
            true
        } else {
            if let Some(m) = &self.metrics {
                m.rate_limited.inc();
            }
            false
        }
    }

    fn dispatch(&mut self, conn: ConnectionId, message: &[u8], timestamp: f64, now: f64) -> bool {
        {
            let Some(c) = self.connections.get_mut(&conn) else {
                return false;
            };
            c.remote_timestamp = timestamp;
        }
        // The rate guard covers game messages and commands, not Mirror's own protocol.
        let decoded = Message::decode(message);
        let rate_limited = matches!(
            decoded,
            Ok(Some(Message::Command(_) | Message::EntityState { .. })) | Ok(None)
        ) && !self.rate_allow(conn, now);
        if rate_limited {
            // Drop, do not disconnect: a flood is ignored, a lagging client recovers.
            let c = self.connections.get_mut(&conn).unwrap();
            c.last_message_time = now;
            return true;
        }
        let c = self.connections.get_mut(&conn).unwrap();
        let event = match decoded {
            Ok(Some(Message::Ready | Message::AddPlayer)) if self.scene_loading => {
                c.last_message_time = now;
                return true;
            }
            Ok(Some(Message::Ready)) => {
                c.ready = true;
                ServerEvent::Ready(conn)
            }
            Ok(Some(Message::AddPlayer)) => ServerEvent::AddPlayer(conn),
            // `NetworkServer.OnCommandMessage`: scene transitions can leave commands in flight.
            // Preserve the connection, but wait for Ready before they reach gameplay handlers.
            Ok(Some(Message::Command(_))) if !c.ready => {
                c.last_message_time = now;
                return true;
            }
            Ok(Some(Message::Command(call))) => ServerEvent::Command { conn, call },
            Ok(Some(Message::EntityState { net_id, payload })) => ServerEvent::EntityState {
                conn,
                net_id,
                payload,
            },
            Ok(Some(Message::Ping { local_time })) => {
                c.last_message_time = now;
                self.send(conn, &Message::Pong { local_time }, UNRELIABLE, now);
                return true;
            }
            Ok(Some(Message::Pong { local_time })) => {
                if local_time <= now {
                    c.rtt = Some(now - local_time);
                }
                c.last_message_time = now;
                return true;
            }
            Ok(Some(Message::TimeSnapshot)) => {
                c.last_message_time = now;
                return true;
            }
            // Messages only the server sends have no server handler.
            Ok(Some(_)) => return false,
            Ok(None) => {
                let Ok((id, payload)) = unpack(message) else {
                    return false;
                };
                if !self.registered.contains(&id) {
                    return false;
                }
                ServerEvent::Message {
                    conn,
                    id,
                    payload: payload.to_vec(),
                }
            }
            Err(_) => return false,
        };
        c.last_message_time = now;
        self.events.push_back(event);
        true
    }

    /// `NetworkConnection.Send`: packs into the channel's batch. A rejected reliable message
    /// disconnects its recipient; a rejected unreliable message is dropped.
    pub fn send(&mut self, conn: ConnectionId, message: &Message, channel: u8, now: f64) -> bool {
        self.send_packed(conn, &message.encode(), channel, now)
    }

    /// Sends an already packed message (id + payload).
    pub fn send_packed(
        &mut self,
        conn: ConnectionId,
        packed: &[u8],
        channel: u8,
        now: f64,
    ) -> bool {
        let Some(&(threshold, max_message_size)) = self.channel_limits.get(channel as usize) else {
            return false;
        };
        if packed.len() < std::mem::size_of::<u16>() || packed.len() > max_message_size {
            if is_reliable_delivery(CHANNELS[channel as usize]) {
                self.disconnect(conn);
            }
            return false;
        }
        let Some(c) = self.connections.get_mut(&conn) else {
            return false;
        };
        if c.closing {
            return false;
        }
        let batcher = match c.batchers.iter().position(|(ch, _)| *ch == channel) {
            Some(i) => &mut c.batchers[i].1,
            None => {
                c.batchers.push((channel, Batcher::new(threshold)));
                &mut c.batchers.last_mut().unwrap().1
            }
        };
        batcher.add_message(packed, now);
        if let Some(m) = &self.metrics {
            m.messages_out.inc();
        }
        true
    }

    /// `NetworkServer.SetClientReady` (the object spawning part is [`crate::world::World`]'s).
    pub fn set_ready(&mut self, conn: ConnectionId) {
        if let Some(c) = self.connections.get_mut(&conn)
            && !c.closing
        {
            c.ready = true;
        }
    }

    /// `NetworkServer.SetClientNotReady`.
    pub fn set_not_ready(&mut self, conn: ConnectionId, now: f64) {
        if let Some(c) = self.connections.get_mut(&conn) {
            c.ready = false;
            self.send(conn, &Message::NotReady, RELIABLE, now);
        }
    }

    /// `NetworkLateUpdate`: at `sendRate`, for every connection: the inactivity check, then for
    /// ready ones a time snapshot and the entity states from `entity_states`, then the ping and
    /// the batches. Returns whether this was a send tick.
    /// Sends what is batched right away, whatever the send rate (before shutting down).
    pub fn flush(&mut self, now: f64) {
        self.last_send_time = f64::NEG_INFINITY;
        self.broadcast(now, |_| Vec::new());
    }

    /// Like [`Self::flush`], but also sends each ready connection's entity states first. Used by
    /// tests that drive the clock by hand and need the SyncVar deltas in the same tick.
    pub fn flush_with_states(
        &mut self,
        now: f64,
        entity_states: impl FnMut(ConnectionId) -> Vec<Message>,
    ) {
        self.last_send_time = f64::NEG_INFINITY;
        self.broadcast(now, entity_states);
    }

    pub fn broadcast(
        &mut self,
        now: f64,
        mut entity_states: impl FnMut(ConnectionId) -> Vec<Message>,
    ) -> bool {
        self.broadcast_inner(now, |conn, emit| {
            for message in entity_states(conn) {
                emit(&message.encode());
            }
        })
    }

    /// The same send tick, but entity states arrive as complete packed Mirror messages instead
    /// of owned [`Message`]s. Used by the replication fast path to avoid cloning the payload and
    /// re-encoding it for every observer.
    pub fn broadcast_packed(
        &mut self,
        now: f64,
        entity_states: impl FnMut(ConnectionId, &mut dyn FnMut(&[u8])),
    ) -> bool {
        self.broadcast_inner(now, entity_states)
    }

    fn broadcast_inner(
        &mut self,
        now: f64,
        mut entity_states: impl FnMut(ConnectionId, &mut dyn FnMut(&[u8])),
    ) -> bool {
        let interval = 1.0 / self.config.send_rate as f64;
        if now < self.last_send_time + interval {
            return false;
        }
        self.last_send_time = (now / interval).trunc() * interval;
        // The per-tick control messages are byte-identical for every recipient: encode each once
        // instead of allocating one message buffer per connection.
        let mut control = std::mem::take(&mut self.control_writer);
        control.clear();
        Message::TimeSnapshot.encode_into(&mut control);
        let mut ping = NetworkWriter::new();
        Message::Ping { local_time: now }.encode_into(&mut ping);
        let mut conns = std::mem::take(&mut self.send_conns);
        conns.clear();
        conns.extend(self.connections.keys().copied());
        self.send_stats = SendTickStats {
            tick: self.send_stats.tick.wrapping_add(1),
            connections: conns.len(),
            ..SendTickStats::default()
        };
        for &conn in &conns {
            let (inactive, ready) = {
                let c = &self.connections[&conn];
                let inactive = self
                    .config
                    .inactive_timeout
                    .is_some_and(|timeout| now - c.last_message_time >= timeout);
                (inactive, c.ready)
            };
            if inactive {
                self.disconnect(conn);
                continue;
            }
            if ready {
                self.send_packed(conn, control.as_bytes(), UNRELIABLE, now);
                self.emit_entity_states(conn, now, &mut entity_states);
            }
            if now >= self.connections[&conn].last_ping_time + PING_INTERVAL {
                self.send_packed(conn, ping.as_bytes(), UNRELIABLE, now);
                self.connections.get_mut(&conn).unwrap().last_ping_time = now;
            }
            let c = self.connections.get_mut(&conn).unwrap();
            for (channel, batcher) in &mut c.batchers {
                while let Some(data) = batcher.take_batch() {
                    if let Some(m) = &self.metrics {
                        m.batches_out.inc();
                    }
                    self.send_stats.batches += 1;
                    self.send_stats.batch_bytes += data.len() as u64;
                    self.transmits.push_back(Transmit {
                        conn,
                        channel: *channel,
                        delivery: CHANNELS[*channel as usize],
                        data,
                    });
                }
            }
        }
        self.send_conns = conns;
        self.control_writer = control;
        true
    }

    /// Adds one ready connection's entity states to its reliable batcher. The connection, its
    /// channel limit and the batcher are resolved once for the whole list; the bytes, order,
    /// refusal and disconnect behaviour are those of [`Self::send_packed`].
    fn emit_entity_states(
        &mut self,
        conn: ConnectionId,
        now: f64,
        entity_states: &mut impl FnMut(ConnectionId, &mut dyn FnMut(&[u8])),
    ) {
        let (threshold, max_message_size) = self.channel_limits[RELIABLE as usize];
        let Some(c) = self.connections.get_mut(&conn) else {
            return;
        };
        if c.closing {
            return;
        }
        let rejected = {
            let mut emitter = ConnectionEmit {
                batchers: &mut c.batchers,
                batcher: None,
                threshold,
                max_message_size,
                timestamp: now,
                accepted: 0,
                rejected: false,
            };
            entity_states(conn, &mut |packed| emitter.push(packed));
            if emitter.accepted > 0 {
                if let Some(m) = &self.metrics {
                    m.messages_out.add(emitter.accepted);
                }
                self.send_stats.entity_states += emitter.accepted;
            }
            emitter.rejected
        };
        if rejected {
            self.disconnect(conn);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirror_proto::{Batcher, unbatch};

    #[test]
    fn mirror_server_remains_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<MirrorServer>();
    }

    #[test]
    fn connection_events_can_cancel_without_registering_a_peer() {
        use sl_plugin_api::{Cancellable, ConnectionClosed, ConnectionOpened, ConnectionOpening};
        use std::sync::{Arc, Mutex};

        let mut server = MirrorServer::new(ServerConfig::default());
        let seen = Arc::new(Mutex::new(Vec::new()));
        server
            .plugin_events()
            .subscribe::<ConnectionOpening>(|event| {
                if event.connection_id() == 2 {
                    event.cancel();
                }
            })
            .unwrap();
        let opened = Arc::clone(&seen);
        server
            .plugin_events()
            .subscribe::<ConnectionOpened>(move |event| {
                opened.lock().unwrap().push(("open", event.connection_id));
            })
            .unwrap();
        let closed = Arc::clone(&seen);
        server
            .plugin_events()
            .subscribe::<ConnectionClosed>(move |event| {
                closed.lock().unwrap().push(("close", event.connection_id));
            })
            .unwrap();

        server.on_connected(1, 0.0);
        server.on_connected(2, 0.0);
        assert_eq!(server.connections().collect::<Vec<_>>(), vec![1]);
        assert_eq!(server.poll_disconnect(), Some((2, None)));
        assert_eq!(server.poll_event(), Some(ServerEvent::Connected(1)));
        assert_eq!(server.poll_event(), None);
        server.on_disconnected(2);
        server.on_disconnected(1);
        assert_eq!(server.poll_event(), Some(ServerEvent::Disconnected(1)));
        assert_eq!(*seen.lock().unwrap(), [("open", 1), ("close", 1)]);
    }

    #[test]
    fn active_connections_gauge_follows_accepted_peers() {
        let metrics = std::sync::Arc::new(Metrics::default());
        let mut server = MirrorServer::new(ServerConfig::default());
        server.on_connected(1, 0.0);
        server.set_metrics(metrics.clone());
        assert_eq!(metrics.active_connections.get(), 1);
        server.on_connected(0, 0.0);
        server.on_connected(1, 0.0);
        assert_eq!(metrics.active_connections.get(), 1);
        server.on_connected(2, 0.0);
        assert_eq!(metrics.active_connections.get(), 2);
        server.on_disconnected(1);
        server.on_disconnected(99);
        assert_eq!(metrics.active_connections.get(), 1);
        server.on_disconnected(2);
        assert_eq!(metrics.active_connections.get(), 0);
    }

    #[test]
    fn message_event_counter_counts_delivery_not_connection_events_or_pings() {
        let metrics = std::sync::Arc::new(Metrics::default());
        let mut server = MirrorServer::new(ServerConfig::default());
        server.set_metrics(metrics.clone());
        server.on_connected(1, 0.0);
        assert_eq!(server.poll_event(), Some(ServerEvent::Connected(1)));
        server.on_data(
            1,
            &batch(&[
                Message::Ready,
                Message::AddPlayer,
                Message::Ping { local_time: 1.0 },
            ]),
            1.0,
        );
        assert_eq!(metrics.messages_in.get(), 3);
        assert_eq!(metrics.message_events_delivered.get(), 0);
        assert_eq!(server.poll_event(), Some(ServerEvent::Ready(1)));
        assert_eq!(server.poll_event(), Some(ServerEvent::AddPlayer(1)));
        assert_eq!(server.poll_event(), None);
        server.on_disconnected(1);
        assert_eq!(server.poll_event(), Some(ServerEvent::Disconnected(1)));
        assert_eq!(metrics.message_events_delivered.get(), 2);
    }

    fn batch(messages: &[Message]) -> Vec<u8> {
        let mut b = Batcher::new(usize::MAX);
        for m in messages {
            b.add_message(&m.encode(), 0.5);
        }
        b.take_batch().unwrap()
    }

    fn sent(server: &mut MirrorServer) -> Vec<(u8, Message)> {
        let mut out = Vec::new();
        while let Some(t) = server.poll_transmit() {
            let (_, messages) = unbatch(&t.data).unwrap();
            out.extend(
                messages
                    .into_iter()
                    .map(|m| (t.channel, Message::decode(m).unwrap().unwrap())),
            );
        }
        out
    }

    #[test]
    fn connect_ready_ping() {
        let mut s = MirrorServer::new(ServerConfig::default());
        s.on_connected(1, 0.0);
        assert_eq!(s.poll_event(), Some(ServerEvent::Connected(1)));
        assert!(s.broadcast(0.1, |_| vec![]));
        let out = sent(&mut s);
        assert_eq!(out.len(), 1);
        assert!(
            matches!(&out[0], (0, Message::Scene { scene_name: Some(n), .. }) if n == "Facility")
        );

        s.on_data(
            1,
            &batch(&[
                Message::Ready,
                Message::AddPlayer,
                Message::Ping { local_time: 0.05 },
            ]),
            0.2,
        );
        assert_eq!(s.poll_event(), Some(ServerEvent::Ready(1)));
        assert_eq!(s.poll_event(), Some(ServerEvent::AddPlayer(1)));
        assert!(s.is_ready(1));
        assert!(!s.broadcast(0.11, |_| vec![]), "same tick");
        assert!(s.broadcast(0.25, |_| vec![Message::EntityState {
            net_id: 4,
            payload: vec![1]
        }]));
        let out = sent(&mut s);
        // Batchers flush in creation order: channel 0 was created for the SceneMessage.
        assert_eq!(
            out,
            vec![
                (
                    0,
                    Message::EntityState {
                        net_id: 4,
                        payload: vec![1]
                    }
                ),
                (1, Message::Pong { local_time: 0.05 }),
                (1, Message::TimeSnapshot)
            ]
        );

        // The first ping goes out once PingInterval has passed since time 0.
        assert!(s.broadcast(2.0, |_| vec![]));
        assert_eq!(
            sent(&mut s),
            vec![
                (1, Message::TimeSnapshot),
                (1, Message::Ping { local_time: 2.0 })
            ]
        );
    }

    #[test]
    fn unknown_messages_disconnect() {
        let mut s = MirrorServer::new(ServerConfig::default());
        s.on_connected(1, 0.0);
        s.register(0x1234);
        let mut ok = Batcher::new(usize::MAX);
        ok.add_message(&mirror_proto::pack(0x1234, &[7]), 0.0);
        s.on_data(1, &ok.take_batch().unwrap(), 0.0);
        let _ = s.poll_event();
        assert_eq!(
            s.poll_event(),
            Some(ServerEvent::Message {
                conn: 1,
                id: 0x1234,
                payload: vec![7]
            })
        );
        let mut bad = Batcher::new(usize::MAX);
        bad.add_message(&mirror_proto::pack(0x4321, &[]), 0.0);
        s.on_data(1, &bad.take_batch().unwrap(), 0.0);
        assert_eq!(s.poll_disconnect(), Some((1, None)));
    }

    #[test]
    fn limits_follow_litenetlib4mirror() {
        let c = ServerConfig::default();
        assert_eq!(c.max_packet_size(UNRELIABLE), 1023);
        assert_eq!(c.max_packet_size(RELIABLE), 65535 * 1018);
        assert_eq!(c.max_message_size(UNRELIABLE), 1023 - 8 - 2);
    }

    #[test]
    fn small_mtu_message_size_does_not_underflow_intermediate_arithmetic() {
        let config = ServerConfig {
            mtu: 11,
            ..ServerConfig::default()
        };
        assert_eq!(config.max_message_size(UNRELIABLE), 1);
    }

    #[test]
    fn invalid_mtu_and_channel_do_not_overflow_size_calculation() {
        let config = ServerConfig {
            mtu: 0,
            ..ServerConfig::default()
        };
        assert_eq!(config.max_packet_size(RELIABLE), 0);
        assert_eq!(config.max_message_size(UNRELIABLE), 0);
        assert_eq!(config.max_packet_size(u8::MAX), 0);
        let huge = ServerConfig {
            mtu: usize::MAX,
            ..ServerConfig::default()
        };
        assert!(huge.max_packet_size(RELIABLE) > 0);
    }

    #[test]
    fn server_rejects_mtu_outside_transport_and_batch_limits() {
        for mtu in [0, MIN_SERVER_MTU - 1, litenet::packet::MTU + 1, usize::MAX] {
            assert!(
                MirrorServer::try_new(ServerConfig {
                    mtu,
                    ..ServerConfig::default()
                })
                .is_err()
            );
        }
        for mtu in [MIN_SERVER_MTU, litenet::packet::MTU] {
            let config = ServerConfig {
                mtu,
                ..ServerConfig::default()
            };
            assert!(
                CHANNELS
                    .iter()
                    .enumerate()
                    .all(|(channel, _)| config.max_message_size(channel as u8)
                        >= std::mem::size_of::<u16>())
            );
            let mut server = MirrorServer::try_new(config).unwrap();
            assert!(!server.send_packed(1, &[0, 0], u8::MAX, 0.0));
        }
    }

    #[test]
    fn oversized_reliable_message_disconnects_only_its_recipient() {
        let config = ServerConfig {
            mtu: MIN_SERVER_MTU,
            ..ServerConfig::default()
        };
        let unreliable_max = config.max_message_size(UNRELIABLE);
        let reliable_max = config.max_message_size(RELIABLE);
        let mut server = MirrorServer::new(config);
        server.on_connected(1, 0.0);
        server.on_connected(2, 0.0);
        server.set_ready(1);
        server.set_ready(2);
        assert!(!server.send_packed(2, &vec![0; unreliable_max + 1], UNRELIABLE, 0.0));
        assert_eq!(server.poll_disconnect(), None);
        assert!(!server.send_packed(1, &vec![0; reliable_max + 1], RELIABLE, 0.0));
        assert!(!server.send_packed(1, &vec![0; reliable_max + 1], RELIABLE, 0.0));
        assert!(!server.send_packed(1, &[0, 0], RELIABLE, 0.0));
        assert_eq!(server.poll_disconnect(), Some((1, None)));
        assert_eq!(server.poll_disconnect(), None);
        server.set_ready(1);
        assert!(!server.is_ready(1));
        assert!(server.is_ready(2));
    }

    #[test]
    fn cached_channel_limits_match_configuration_across_live_updates() {
        for mtu in [MIN_SERVER_MTU, 250, 1024] {
            let config = ServerConfig {
                mtu,
                ..ServerConfig::default()
            };
            let mut server = MirrorServer::new(config.clone());
            server.set_live_config(120, 100);
            for channel in 0..CHANNELS.len() {
                assert_eq!(
                    server.channel_limits[channel],
                    (
                        config.max_packet_size(channel as u8),
                        config.max_message_size(channel as u8),
                    )
                );
            }
        }
    }

    #[test]
    fn broadcast_packed_emits_exactly_the_same_batches_as_broadcast() {
        fn run(packed: bool) -> Vec<Transmit> {
            use crate::world::{NetObject, World};
            use mirror_proto::component::{ComponentState, SyncVars};

            let mut server = MirrorServer::new(ServerConfig::default());
            let mut world = World::new();
            let component = Box::new(ComponentState::new(
                SyncVars::new(vec![1], vec![vec![3]]),
                0,
            )) as Box<dyn mirror_proto::component::Component>;
            world.spawn(
                &mut server,
                NetObject::new(0xAA, 7, vec![component]),
                None,
                0.0,
            );
            for conn in 1..=2 {
                server.on_connected(conn, 0.0);
                world.add_player(&mut server, conn, NetObject::new(0, 99, vec![]), 0.0);
            }
            world.get_mut(1).unwrap().components[0]
                .state_mut()
                .sync_vars
                .set(0, vec![9]);
            if packed {
                server.broadcast_packed(1.0, |conn, emit| {
                    world.entity_states_packed(conn, 1.0, emit)
                });
            } else {
                server.broadcast(1.0, |conn| world.entity_states(conn, 1.0));
            }
            std::iter::from_fn(|| server.poll_transmit()).collect()
        }

        assert_eq!(run(false), run(true));
    }
}
