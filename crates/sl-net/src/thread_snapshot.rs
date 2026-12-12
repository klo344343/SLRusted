//! Snapshot of transport counters for the owner and Monitor.
#[derive(Clone, Copy, Debug, Default)]
pub struct TransportSnapshot {
    pub datagrams: usize,
    pub bytes: usize,
    pub reliable_bytes: usize,
    pub effective_acks: u64,
    pub reliable_retransmits: u64,
    pub max_peer_reliable_bytes: usize,
    pub pending_requests: usize,
}
