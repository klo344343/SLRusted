#![allow(dead_code)] // Included as a module by several examples, each uses a different subset.
//! Shared, reproducible workload for the replication comparison binaries.
//!
//! Every observer is a real ready player, so the observer sets are non-empty. The dirty selector
//! uses an exact `ceil(objects * percent / 100)` rotating window and writes a fresh SyncVar value
//! on every tick, so 1% and 50% mean what they say and no percentage silently reuses stale bytes.

use std::collections::HashSet;
use std::time::Instant;

use mirror_proto::component::{Component, ComponentState, SyncVars};
use mirror_proto::{Message, unbatch};
use sl_net::world::{EntityStateExecutor, NetObject, World};
use sl_net::{ConnectionId, MirrorServer, ServerConfig};

pub const WARMUP: usize = 20;
pub const TICKS: usize = 100;

pub struct Metrics {
    pub messages: usize,
    pub bytes: usize,
    pub checksum: u64,
    pub batches: usize,
    pub wire_bytes: usize,
}

impl Metrics {
    fn new() -> Self {
        Self {
            messages: 0,
            bytes: 0,
            checksum: 0,
            batches: 0,
            wire_bytes: 0,
        }
    }

    fn add(&mut self, bytes: &[u8], entity_state: bool) {
        if entity_state {
            self.messages += 1;
            self.bytes += bytes.len();
            let mut hash = 0xcbf29ce484222325_u64;
            for byte in bytes {
                hash = (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
            }
            self.checksum = self.checksum.wrapping_add(hash);
        }
        std::hint::black_box(bytes);
    }
}

fn object() -> NetObject {
    let state = ComponentState::new(SyncVars::new(vec![1], vec![vec![0; 8]]), 0);
    NetObject::new(0, 7, vec![Box::new(state) as Box<dyn Component>])
}

fn empty_player() -> NetObject {
    NetObject::new(0, 99, vec![])
}

pub struct Workload {
    pub server: MirrorServer,
    pub world: World,
    pub observers: ConnectionId,
    visible_ids: Vec<u32>,
}

impl Workload {
    pub fn new(objects: usize, observers: ConnectionId, hidden_percent: usize) -> Self {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let mut visible_ids = Vec::with_capacity(objects);
        let hidden_count = (objects * hidden_percent).div_ceil(100);

        for index in 0..objects {
            let mut next = object();
            if index < hidden_count {
                next.force_hidden = true;
            }
            let id = world.spawn(&mut server, next, None, 0.0);
            if index >= hidden_count {
                visible_ids.push(id);
            }
        }
        for conn in 1..=observers {
            server.on_connected(conn, 0.0);
            world
                .add_player(&mut server, conn, empty_player(), 0.0)
                .expect("unique connection");
        }
        for index in 0..objects {
            let expected = if index < hidden_count {
                0
            } else {
                observers as usize
            };
            let id = index as u32 + 1;
            assert_eq!(
                world.get(id).unwrap().observers().count(),
                expected,
                "observer set for net id {id}"
            );
        }
        server.flush(0.0);
        while server.poll_transmit().is_some() {}

        Self {
            server,
            world,
            observers,
            visible_ids,
        }
    }

    /// Establish and verify real fan-out plus a following clean tick before timing.
    pub fn preflight(&mut self, dirty_now: f64, clean_now: f64) {
        for &id in &self.visible_ids {
            self.world.get_mut(id).unwrap().components[0]
                .state_mut()
                .sync_vars
                .set(0, 1_u64.to_le_bytes().to_vec());
        }
        let metrics = self.collect(dirty_now);
        assert_eq!(
            metrics.messages,
            self.visible_ids.len() * self.observers as usize
        );
        assert!(metrics.bytes > 0);
        assert_eq!(self.collect(clean_now).messages, 0);
    }

    /// Marks an exact percentage of the currently visible objects and returns that count.
    pub fn mark_dirty(&mut self, percent: usize, tick: usize) -> usize {
        self.mark_dirty_with_size(percent, tick, 8)
    }

    pub fn mark_dirty_with_size(&mut self, percent: usize, tick: usize, bytes: usize) -> usize {
        let mut value = vec![0; bytes.max(8)];
        value[..8].copy_from_slice(&(tick as u64 + 2).to_le_bytes());
        let len = self.visible_ids.len();
        if percent == 0 || len == 0 {
            return 0;
        }
        if percent == 10 {
            // Keep the exact baseline selection so its 10% checksum stays comparable.
            let mut selected = 0;
            for (index, &id) in self.visible_ids.iter().enumerate() {
                if (index + tick).is_multiple_of(10) {
                    self.world.get_mut(id).unwrap().components[0]
                        .state_mut()
                        .sync_vars
                        .set(0, value.clone());
                    selected += 1;
                }
            }
            return selected;
        }
        let count = (len * percent).div_ceil(100);
        let start = (tick * count) % len;
        for offset in 0..count {
            let id = self.visible_ids[(start + offset) % len];
            self.world.get_mut(id).unwrap().components[0]
                .state_mut()
                .sync_vars
                .set(0, value.clone());
        }
        count
    }

    /// Marks the same leading `percent` of visible objects with a tick-dependent value, so the
    /// dirty set is identical from tick to tick. A quiet scene with a fixed set of moving objects
    /// looks like this; the rotating window in [`Self::mark_dirty`] is the adversarial pattern for
    /// slot-stable preparation because every tick reorders the active set.
    pub fn mark_dirty_stable(&mut self, percent: usize, tick: usize) -> usize {
        let len = self.visible_ids.len();
        if percent == 0 || len == 0 {
            return 0;
        }
        let count = (len * percent).div_ceil(100);
        let value = (tick as u64 + 2).to_le_bytes().to_vec();
        for &id in &self.visible_ids[..count] {
            self.world.get_mut(id).unwrap().components[0]
                .state_mut()
                .sync_vars
                .set(0, value.clone());
        }
        count
    }

    /// Destroys and respawns an exact percentage of visible objects inside one tick.
    pub fn churn(&mut self, percent: usize, tick: usize, now: f64) {
        let len = self.visible_ids.len();
        if percent == 0 || len == 0 {
            return;
        }
        let count = (len * percent).div_ceil(100);
        let start = (tick * count) % len;
        let doomed: Vec<u32> = (0..count)
            .map(|offset| self.visible_ids[(start + offset) % len])
            .collect();
        let doomed_set: HashSet<u32> = doomed.iter().copied().collect();
        for id in doomed {
            self.world.destroy(&mut self.server, id, now);
        }
        self.visible_ids.retain(|id| !doomed_set.contains(id));
        for _ in 0..count {
            let id = self.world.spawn(&mut self.server, object(), None, now);
            self.visible_ids.push(id);
        }
    }

    /// The owned-Message path (what `replication_compare` has always measured).
    pub fn collect(&mut self, now: f64) -> Metrics {
        let mut metrics = Metrics::new();
        for conn in 1..=self.observers {
            for message in self.world.entity_states(conn, now) {
                let encoded = message.encode();
                metrics.add(&encoded, true);
            }
        }
        metrics
    }

    /// Direct packed path with no batching: lets a harness distinguish cold and warm cache use
    /// inside the same send tick.
    pub fn collect_packed(&mut self, now: f64) -> Metrics {
        let mut metrics = Metrics::new();
        for conn in 1..=self.observers {
            self.world.entity_states_packed(conn, now, &mut |bytes| {
                metrics.add(bytes, true);
            });
        }
        metrics
    }

    /// The production `broadcast_packed` path, including batching and size checks but no UDP.
    pub fn collect_broadcast(&mut self, now: f64) -> Metrics {
        self.collect_broadcast_with(now, None)
    }

    pub fn collect_broadcast_with(
        &mut self,
        now: f64,
        mut executor: Option<&mut dyn EntityStateExecutor>,
    ) -> Metrics {
        let mut metrics = Metrics::new();
        let sent = self.server.broadcast_packed(now, |conn, emit| {
            let executor = executor
                .as_mut()
                .map(|executor| &mut **executor as &mut dyn EntityStateExecutor);
            self.world
                .entity_states_packed_with(conn, now, executor, emit)
        });
        assert!(sent, "broadcast_packed must run on a fresh send tick");
        while let Some(transmit) = self.server.poll_transmit() {
            metrics.batches += 1;
            metrics.wire_bytes += transmit.data.len();
            std::hint::black_box(&transmit.data);
            let (_, messages) = unbatch(&transmit.data).expect("valid outgoing batch");
            for message in messages {
                let entity_state = matches!(
                    Message::decode(message),
                    Ok(Some(Message::EntityState { .. }))
                );
                metrics.add(message, entity_state);
            }
        }
        metrics
    }
}

pub fn percentile(samples: &mut [u128], percent: usize) -> u128 {
    samples.sort_unstable();
    samples[samples.len() * percent / 100
        + (!(samples.len() * percent).is_multiple_of(100)) as usize
        - 1]
}

pub fn report_owned(
    objects: usize,
    observers: ConnectionId,
    dirty_percent: usize,
    scenario: &str,
    samples: &mut [u128],
    metrics: &Metrics,
) {
    let suffix = if scenario.is_empty() {
        String::new()
    } else {
        format!(" scenario={scenario}")
    };
    println!(
        "objects={objects} observers={observers} dirty={dirty_percent}% ticks={TICKS} p50_ns={} p95_ns={} p99_ns={} max_ns={} messages={} bytes={} checksum={:016x}{suffix}",
        percentile(samples, 50),
        percentile(samples, 95),
        percentile(samples, 99),
        samples[samples.len() - 1],
        metrics.messages,
        metrics.bytes,
        metrics.checksum,
    );
}

pub fn report_packed(
    objects: usize,
    observers: ConnectionId,
    dirty_percent: usize,
    scenario: &str,
    samples: &mut [u128],
    metrics: &Metrics,
) {
    let suffix = if scenario.is_empty() {
        String::new()
    } else {
        format!(" scenario={scenario}")
    };
    println!(
        "path=packed objects={objects} observers={observers} dirty={dirty_percent}% ticks={TICKS} p50_ns={} p95_ns={} p99_ns={} max_ns={} messages={} bytes={} checksum={:016x} batches={} wire_bytes={}{suffix}",
        percentile(samples, 50),
        percentile(samples, 95),
        percentile(samples, 99),
        samples[samples.len() - 1],
        metrics.messages,
        metrics.bytes,
        metrics.checksum,
        metrics.batches,
        metrics.wire_bytes,
    );
}

/// One timed run. `collector` selects the owned or packed production path.
pub fn run(
    objects: usize,
    observers: ConnectionId,
    dirty_percent: usize,
    hidden_percent: usize,
    churn_percent: usize,
    scenario: &str,
    packed: bool,
) {
    let mut workload = Workload::new(objects, observers, hidden_percent);
    workload.preflight(1.0, 2.0);

    let mut samples = Vec::with_capacity(TICKS);
    let mut totals = Metrics::new();
    for tick in 0..WARMUP + TICKS {
        let now = 3.0 + tick as f64;
        if churn_percent > 0 {
            workload.churn(churn_percent, tick, now);
        }
        let dirty = workload.mark_dirty(dirty_percent, tick);
        let start = Instant::now();
        let metrics = if packed {
            workload.collect_broadcast(now)
        } else {
            workload.collect(now)
        };
        let elapsed = start.elapsed();
        assert_eq!(
            metrics.messages,
            dirty * observers as usize,
            "one entity state per dirty object and observer"
        );
        if tick >= WARMUP {
            samples.push(elapsed.as_nanos());
            totals.messages += metrics.messages;
            totals.bytes += metrics.bytes;
            totals.checksum = totals.checksum.wrapping_add(metrics.checksum);
            totals.batches += metrics.batches;
            totals.wire_bytes += metrics.wire_bytes;
        }
    }
    if packed {
        report_packed(
            objects,
            observers,
            dirty_percent,
            scenario,
            &mut samples,
            &totals,
        );
    } else {
        report_owned(
            objects,
            observers,
            dirty_percent,
            scenario,
            &mut samples,
            &totals,
        );
    }
}
