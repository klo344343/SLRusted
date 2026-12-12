//! Runs [`MirrorServer`] over a LiteNetLib UDP host (`LiteNetLib4MirrorServer`).

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::time::Instant;

use litenet::{Event, UdpHost};
use mirror_proto::Message;

use crate::server::{ConnectionId, MirrorServer, ServerConfig, is_reliable_delivery};

fn disconnect_trace() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("SLRUSTED_DISCONNECT_TRACE").as_deref() == Ok("1"))
}

/// The answer to a LiteNetLib connection request (preauthentication).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestAnswer {
    Accept,
    Reject { data: Vec<u8>, force: bool },
    Ignore,
}

/// What the driver asks of the game.
pub trait NetHandler {
    /// Decides on a connection request; `pending` is the number of requests not answered yet
    /// in this poll.
    fn connection_request(
        &mut self,
        addr: SocketAddr,
        data: &[u8],
        pending: usize,
    ) -> RequestAnswer;

    /// Entity state messages for a ready connection, on each send tick.
    fn entity_states(&mut self, _conn: ConnectionId, _now: f64) -> Vec<Message> {
        Vec::new()
    }

    /// Wire-identical fast path: emit already packed entity states. The default delegates to
    /// [`Self::entity_states`] so existing handlers keep working unchanged.
    fn entity_states_packed(&mut self, conn: ConnectionId, now: f64, emit: &mut dyn FnMut(&[u8])) {
        for message in self.entity_states(conn, now) {
            emit(&message.encode());
        }
    }
}

pub struct NetDriver {
    pub udp: UdpHost,
    pub mirror: MirrorServer,
    start: Instant,
    peers: ConnectionMap<SocketAddr>,
}

/// LiteNetLib recycles peer slots. An owner-visible id must outlive the slot only as an
/// expired address for queued Mirror work, never as the address of a new connection.
pub(crate) struct ConnectionMap<T> {
    next: ConnectionId,
    by_peer: HashMap<litenet::PeerId, ConnectionId>,
    by_connection: HashMap<ConnectionId, (litenet::PeerId, T)>,
}

impl<T> ConnectionMap<T> {
    pub(crate) fn new() -> Self {
        Self {
            next: 0,
            by_peer: HashMap::new(),
            by_connection: HashMap::new(),
        }
    }

    pub(crate) fn open(
        &mut self,
        peer: litenet::PeerId,
        data: T,
    ) -> io::Result<(ConnectionId, Option<ConnectionId>)> {
        let conn = self
            .next
            .checked_add(1)
            .ok_or_else(|| io::Error::other("connection identifier space exhausted"))?;
        self.next = conn;
        let old = self.close(peer);
        self.by_peer.insert(peer, conn);
        self.by_connection.insert(conn, (peer, data));
        Ok((conn, old))
    }

    pub(crate) fn close(&mut self, peer: litenet::PeerId) -> Option<ConnectionId> {
        let conn = self.by_peer.remove(&peer)?;
        self.by_connection.remove(&conn);
        Some(conn)
    }

    pub(crate) fn connection(&self, peer: litenet::PeerId) -> Option<(ConnectionId, &T)> {
        let conn = *self.by_peer.get(&peer)?;
        Some((conn, &self.by_connection.get(&conn)?.1))
    }

    pub(crate) fn transport(&self, conn: ConnectionId) -> Option<(litenet::PeerId, &T)> {
        self.by_connection
            .get(&conn)
            .map(|(peer, data)| (*peer, data))
    }
}

impl NetDriver {
    pub fn bind(
        addr: SocketAddr,
        transport: litenet::Config,
        server: ServerConfig,
    ) -> io::Result<Self> {
        Ok(Self {
            udp: UdpHost::bind(addr, transport)?,
            mirror: MirrorServer::new(server),
            start: Instant::now(),
            peers: ConnectionMap::new(),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.udp.local_addr()
    }

    pub fn set_transport_metrics(
        &mut self,
        metrics: std::sync::Arc<sl_metrics::Metrics>,
    ) -> io::Result<()> {
        self.udp.host.set_metrics(metrics);
        Ok(())
    }

    pub fn transport_snapshot(&self) -> crate::thread_snapshot::TransportSnapshot {
        let (datagrams, bytes) = self.udp.host.transmit_queue();
        let (effective_acks, reliable_retransmits) = self.udp.host.reliable_activity();
        crate::thread_snapshot::TransportSnapshot {
            datagrams,
            bytes,
            reliable_bytes: self.udp.host.reliable_bytes(),
            effective_acks,
            reliable_retransmits,
            max_peer_reliable_bytes: self.udp.host.max_peer_reliable_bytes(),
            pending_requests: self.udp.host.pending_requests(),
        }
    }
    /// `NetworkTime.localTime`.
    pub fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    pub fn peer_addr(&self, conn: ConnectionId) -> Option<SocketAddr> {
        self.peers.transport(conn).map(|(_, addr)| *addr)
    }

    /// One server frame: transport receive (early update), then the send tick (late update).
    /// Game events are left in [`MirrorServer::poll_event`].
    pub fn poll(&mut self, handler: &mut impl NetHandler) -> io::Result<()> {
        self.poll_receive(handler)?;
        self.poll_send(handler)
    }

    /// The receive half of [`Self::poll`]: transport, event translation and Mirror dispatch.
    /// Split out so the caller can time the phases separately.
    pub fn poll_receive(&mut self, handler: &mut impl NetHandler) -> io::Result<()> {
        self.udp.poll()?;
        let now = self.now();
        let events: Vec<Event> = std::iter::from_fn(|| self.udp.host.poll_event()).collect();
        let mut pending = events
            .iter()
            .filter(|e| matches!(e, Event::ConnectionRequest { .. }))
            .count();
        for event in events {
            match event {
                Event::ConnectionRequest { addr, data, .. } => {
                    pending -= 1;
                    match handler.connection_request(addr, &data, pending) {
                        RequestAnswer::Accept => {
                            self.udp.host.accept(addr);
                        }
                        RequestAnswer::Reject { data, force } => {
                            self.udp.host.reject(addr, &data, force)
                        }
                        RequestAnswer::Ignore => {}
                    }
                }
                Event::Connected { peer, addr } => {
                    let (conn, old) = self.peers.open(peer, addr)?;
                    if let Some(old) = old {
                        self.mirror.on_disconnected(old);
                    }
                    self.mirror.on_connected(conn, now);
                }
                Event::Disconnected { peer, reason, .. } => {
                    if let Some(conn) = self.peers.close(peer) {
                        if disconnect_trace() {
                            eprintln!(
                                "disconnect trace conn={conn} source=transport reason={reason:?}"
                            );
                        }
                        self.mirror.on_disconnected(conn);
                    }
                }
                Event::Receive { peer, data, .. } => {
                    if let Some((conn, _)) = self.peers.connection(peer) {
                        self.mirror.on_data(conn, &data, now);
                    }
                }
            }
        }
        Ok(())
    }

    /// The send half of [`Self::poll`]: the Mirror send tick and the transport flush.
    pub fn poll_send(&mut self, handler: &mut impl NetHandler) -> io::Result<()> {
        let now = self.now();
        self.mirror.broadcast_packed(now, |conn, emit| {
            handler.entity_states_packed(conn, now, emit)
        });
        self.pump();
        self.udp.flush()
    }

    /// Sends everything queued now (before shutting down).
    pub fn flush(&mut self) -> io::Result<()> {
        let now = self.now();
        self.mirror.flush(now);
        self.pump();
        self.udp.flush()
    }

    /// Hands queued batches and disconnects to the transport.
    fn pump(&mut self) {
        while let Some(t) = self.mirror.poll_transmit() {
            let Some((peer, _)) = self.peers.transport(t.conn) else {
                continue;
            };
            let result = self.udp.host.send(peer, t.channel, t.delivery, &t.data);
            if result.is_err() && is_reliable_delivery(t.delivery) {
                // A reliable batch cannot be silently discarded. Queue overflow already
                // disconnects in Host::send; for other errors terminate the affected peer too.
                // If it has already departed, disconnect is a no-op.
                self.udp.host.disconnect(peer, &[]);
            }
        }
        while let Some((conn, data)) = self.mirror.poll_disconnect() {
            if disconnect_trace() {
                eprintln!("disconnect trace conn={conn} source=server requested_disconnect");
            }
            if let Some((peer, _)) = self.peers.transport(conn) {
                self.udp
                    .host
                    .disconnect(peer, data.as_deref().unwrap_or(&[]));
            }
            self.mirror.on_disconnected(conn);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ConnectionMap;

    #[test]
    fn a_reused_peer_cannot_be_addressed_by_an_old_connection_id() {
        let mut connections = ConnectionMap::new();
        let (old, _) = connections.open(0, "old").unwrap();
        let (new, replaced) = connections.open(0, "new").unwrap();
        assert_eq!(replaced, Some(old));
        assert_ne!(old, new);
        assert_eq!(connections.transport(old), None);
        assert_eq!(connections.transport(new), Some((0, &"new")));
        assert_eq!(connections.close(0), Some(new));
        assert_eq!(connections.connection(0), None);
    }
}
