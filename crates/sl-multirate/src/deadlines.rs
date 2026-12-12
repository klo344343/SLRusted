//! Bounded event and deadline queues. Nothing here is dropped silently.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;

use crate::clock::{ClockDomain, Due, DueReason, SystemId, TimerId};
use crate::time::Timestamp;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub system: SystemId,
    pub sequence: u128,
    pub arrival: Timestamp,
    pub domain: ClockDomain,
    pub payload: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueError {
    pub capacity: usize,
}

impl fmt::Display for QueueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "scheduler queue is full (capacity {})", self.capacity)
    }
}

impl std::error::Error for QueueError {}

/// FIFO of input events for event-driven systems. Capacity is fixed; a full queue returns an
/// error to the producer instead of dropping an event.
///
/// Mandatory events use a separate priority lane. An accepted mandatory event is never dropped;
/// if that lane is also full the producer gets `QueueError` and retains the payload for a retry.
#[derive(Clone, Debug)]
pub struct EventQueue {
    capacity: usize,
    events: VecDeque<Event>,
    mandatory: VecDeque<Event>,
    next_seq: u128,
    rejected: u64,
    rejected_mandatory: u64,
}

impl EventQueue {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            events: VecDeque::new(),
            mandatory: VecDeque::new(),
            next_seq: 0,
            rejected: 0,
            rejected_mandatory: 0,
        }
    }

    pub fn push(
        &mut self,
        system: SystemId,
        domain: ClockDomain,
        arrival: Timestamp,
        payload: u64,
    ) -> Result<u128, QueueError> {
        if self.events.len() >= self.capacity {
            self.rejected = self.rejected.saturating_add(1);
            return Err(QueueError {
                capacity: self.capacity,
            });
        }
        let event = self.new_event(system, domain, arrival, payload);
        let sequence = event.sequence;
        self.events.push_back(event);
        Ok(sequence)
    }

    /// Enqueues an event in the mandatory lane, which is drained before ordinary events.
    /// A rejection means the event was **not accepted**; the caller still owns the payload.
    pub fn push_mandatory(
        &mut self,
        system: SystemId,
        domain: ClockDomain,
        arrival: Timestamp,
        payload: u64,
    ) -> Result<u128, QueueError> {
        if self.mandatory.len() >= self.capacity {
            self.rejected_mandatory = self.rejected_mandatory.saturating_add(1);
            return Err(QueueError {
                capacity: self.capacity,
            });
        }
        let event = self.new_event(system, domain, arrival, payload);
        let sequence = event.sequence;
        self.mandatory.push_back(event);
        Ok(sequence)
    }

    fn new_event(
        &mut self,
        system: SystemId,
        domain: ClockDomain,
        arrival: Timestamp,
        payload: u64,
    ) -> Event {
        let sequence = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        Event {
            system,
            sequence,
            arrival,
            domain,
            payload,
        }
    }

    /// Delivers at most `max_events` ready events. Events whose arrival is in the future stay
    /// in place and do not block later events that are already ready.
    pub fn drain(
        &mut self,
        max_events: usize,
        wall_now: Timestamp,
        network_now: Timestamp,
        sim_now: Timestamp,
        sequence: &mut u128,
        out: &mut Vec<Due>,
    ) -> usize {
        let mut delivered = Self::drain_lane(
            &mut self.mandatory,
            max_events,
            wall_now,
            network_now,
            sim_now,
            sequence,
            out,
        );
        if delivered < max_events {
            delivered += Self::drain_lane(
                &mut self.events,
                max_events - delivered,
                wall_now,
                network_now,
                sim_now,
                sequence,
                out,
            );
        }
        delivered
    }

    fn drain_lane(
        lane: &mut VecDeque<Event>,
        max_events: usize,
        wall_now: Timestamp,
        network_now: Timestamp,
        sim_now: Timestamp,
        sequence: &mut u128,
        out: &mut Vec<Due>,
    ) -> usize {
        let mut delivered = 0;
        let mut deferred = VecDeque::new();
        while let Some(event) = lane.pop_front() {
            let now = match event.domain {
                ClockDomain::Wall => wall_now,
                ClockDomain::Network => network_now,
                ClockDomain::Simulation => sim_now,
            };
            if event.arrival > now || delivered == max_events {
                deferred.push_back(event);
                continue;
            }
            out.push(Due {
                system: event.system,
                domain: event.domain,
                order_time: event.arrival,
                order_seq: *sequence,
                sim_time: sim_now,
                reason: DueReason::Event {
                    event_seq: event.sequence,
                    payload: event.payload,
                },
            });
            *sequence = sequence.saturating_add(1);
            delivered += 1;
        }
        while let Some(event) = deferred.pop_back() {
            lane.push_front(event);
        }
        delivered
    }

    pub fn len(&self) -> usize {
        self.events.len() + self.mandatory.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.mandatory.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn rejected(&self) -> u64 {
        self.rejected
    }

    pub fn rejected_mandatory(&self) -> u64 {
        self.rejected_mandatory
    }

    /// Round restart: accepted-but-undelivered events are intentionally discarded.
    pub fn clear(&mut self) {
        self.events.clear();
        self.mandatory.clear();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TimerKey {
    due: Timestamp,
    seq: u128,
}

#[derive(Clone, Debug)]
struct TimerEntry {
    domain: ClockDomain,
    key: TimerKey,
}

/// One-shot deadlines keyed by caller-owned `TimerId`. Rescheduling replaces the previous
/// entry, so a stalled system cannot accumulate duplicate timers.
///
/// Wall and simulation timers live in separate ordered maps: a far-future simulation deadline
/// can never block a due wall deadline.
#[derive(Clone, Debug)]
pub struct DeadlineQueue {
    capacity: usize,
    wall: BTreeMap<TimerKey, TimerId>,
    network: BTreeMap<TimerKey, TimerId>,
    simulation: BTreeMap<TimerKey, TimerId>,
    by_id: HashMap<TimerId, TimerEntry>,
    next_seq: u128,
    late_fires: u64,
    rejected: u64,
}

impl DeadlineQueue {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            wall: BTreeMap::new(),
            network: BTreeMap::new(),
            simulation: BTreeMap::new(),
            by_id: HashMap::new(),
            next_seq: 0,
            late_fires: 0,
            rejected: 0,
        }
    }

    pub fn schedule(
        &mut self,
        id: TimerId,
        due: Timestamp,
        domain: ClockDomain,
    ) -> Result<(), QueueError> {
        if let Some(old) = self.by_id.remove(&id) {
            self.queue_mut(old.domain).remove(&old.key);
        }
        if self.len() >= self.capacity {
            self.rejected = self.rejected.saturating_add(1);
            return Err(QueueError {
                capacity: self.capacity,
            });
        }
        let key = TimerKey {
            due,
            seq: self.next_seq,
        };
        self.next_seq = self.next_seq.saturating_add(1);
        self.queue_mut(domain).insert(key, id);
        self.by_id.insert(id, TimerEntry { domain, key });
        Ok(())
    }

    pub fn cancel(&mut self, id: TimerId) -> bool {
        let Some(entry) = self.by_id.remove(&id) else {
            return false;
        };
        self.queue_mut(entry.domain).remove(&entry.key);
        true
    }

    pub fn contains(&self, id: TimerId) -> bool {
        self.by_id.contains_key(&id)
    }

    fn queue(&self, domain: ClockDomain) -> &BTreeMap<TimerKey, TimerId> {
        match domain {
            ClockDomain::Wall => &self.wall,
            ClockDomain::Network => &self.network,
            ClockDomain::Simulation => &self.simulation,
        }
    }

    fn queue_mut(&mut self, domain: ClockDomain) -> &mut BTreeMap<TimerKey, TimerId> {
        match domain {
            ClockDomain::Wall => &mut self.wall,
            ClockDomain::Network => &mut self.network,
            ClockDomain::Simulation => &mut self.simulation,
        }
    }

    /// Fires every due timer, however late. Order inside one domain is `(deadline, insertion)`;
    /// wall timers are emitted before simulation timers and the timeline applies the final sort.
    pub fn poll(
        &mut self,
        wall_now: Timestamp,
        network_now: Timestamp,
        sim_now: Timestamp,
        sequence: &mut u128,
        out: &mut Vec<Due>,
    ) -> usize {
        self.poll_limited(usize::MAX, wall_now, network_now, sim_now, sequence, out)
    }

    /// Fires at most `max_timers` due timers; the rest stay queued for the next poll.
    pub fn poll_limited(
        &mut self,
        max_timers: usize,
        wall_now: Timestamp,
        network_now: Timestamp,
        sim_now: Timestamp,
        sequence: &mut u128,
        out: &mut Vec<Due>,
    ) -> usize {
        let mut delivered = 0;
        for domain in [
            ClockDomain::Wall,
            ClockDomain::Network,
            ClockDomain::Simulation,
        ] {
            let now = match domain {
                ClockDomain::Wall => wall_now,
                ClockDomain::Network => network_now,
                ClockDomain::Simulation => sim_now,
            };
            let mut domain_delivered = 0;
            while domain_delivered < max_timers {
                let Some((&key, &timer)) = self.queue(domain).iter().next() else {
                    break;
                };
                if key.due > now {
                    break;
                }
                self.queue_mut(domain).remove(&key);
                self.by_id.remove(&timer);
                let late_ns = now.as_nanos().saturating_sub(key.due.as_nanos());
                if late_ns > 0 {
                    self.late_fires = self.late_fires.saturating_add(1);
                }
                out.push(Due {
                    system: SystemId::TIMERS,
                    domain,
                    order_time: key.due,
                    order_seq: *sequence,
                    sim_time: sim_now,
                    reason: DueReason::Timer {
                        timer,
                        due: key.due,
                        late_ns,
                    },
                });
                *sequence = sequence.saturating_add(1);
                domain_delivered += 1;
                delivered += 1;
            }
        }
        delivered
    }

    pub fn len(&self) -> usize {
        self.wall.len() + self.network.len() + self.simulation.len()
    }

    pub fn is_empty(&self) -> bool {
        self.wall.is_empty() && self.network.is_empty() && self.simulation.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn late_fires(&self) -> u64 {
        self.late_fires
    }

    pub fn rejected(&self) -> u64 {
        self.rejected
    }

    /// Round restart: timers from the previous round are intentionally discarded.
    pub fn clear(&mut self) {
        self.wall.clear();
        self.network.clear();
        self.simulation.clear();
        self.by_id.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_queues_reject_instead_of_dropping() {
        let mut events = EventQueue::new(1);
        assert_eq!(
            events.push(SystemId::new(1), ClockDomain::Wall, Timestamp::ZERO, 1),
            Ok(0)
        );
        assert!(
            events
                .push(SystemId::new(1), ClockDomain::Wall, Timestamp::ZERO, 2)
                .is_err()
        );
        assert_eq!(events.rejected(), 1);

        let mut timers = DeadlineQueue::new(1);
        assert!(
            timers
                .schedule(TimerId::new(1), Timestamp::ZERO, ClockDomain::Wall)
                .is_ok()
        );
        assert!(
            timers
                .schedule(TimerId::new(2), Timestamp::ZERO, ClockDomain::Wall)
                .is_err()
        );
        assert_eq!(timers.rejected(), 1);
    }

    #[test]
    fn rescheduling_replaces_a_timer_instead_of_duplicating_it() {
        let mut timers = DeadlineQueue::new(2);
        timers
            .schedule(
                TimerId::new(7),
                Timestamp::from_nanos(10),
                ClockDomain::Wall,
            )
            .unwrap();
        timers
            .schedule(
                TimerId::new(7),
                Timestamp::from_nanos(30),
                ClockDomain::Wall,
            )
            .unwrap();
        assert_eq!(timers.len(), 1);
        let mut out = Vec::new();
        let mut sequence = 0;
        timers.poll(
            Timestamp::from_nanos(20),
            Timestamp::ZERO,
            Timestamp::ZERO,
            &mut sequence,
            &mut out,
        );
        assert!(out.is_empty());
        timers.poll(
            Timestamp::from_nanos(30),
            Timestamp::ZERO,
            Timestamp::ZERO,
            &mut sequence,
            &mut out,
        );
        assert_eq!(out.len(), 1);
        assert!(timers.is_empty());
    }

    #[test]
    fn future_events_do_not_block_ready_events() {
        let mut events = EventQueue::new(4);
        events
            .push(
                SystemId::new(1),
                ClockDomain::Wall,
                Timestamp::from_nanos(20),
                1,
            )
            .unwrap();
        events
            .push(
                SystemId::new(2),
                ClockDomain::Wall,
                Timestamp::from_nanos(10),
                2,
            )
            .unwrap();
        let mut out = Vec::new();
        let mut sequence = 0;
        let delivered = events.drain(
            4,
            Timestamp::from_nanos(10),
            Timestamp::ZERO,
            Timestamp::ZERO,
            &mut sequence,
            &mut out,
        );
        assert_eq!(delivered, 1);
        assert_eq!(out[0].system, SystemId::new(2));
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn mandatory_events_survive_a_full_ordinary_queue() {
        let mut events = EventQueue::new(1);
        events
            .push(SystemId::new(1), ClockDomain::Wall, Timestamp::ZERO, 1)
            .unwrap();
        events
            .push_mandatory(SystemId::new(2), ClockDomain::Wall, Timestamp::ZERO, 2)
            .unwrap();
        let mut out = Vec::new();
        let mut sequence = 0;
        let delivered = events.drain(
            1,
            Timestamp::ZERO,
            Timestamp::ZERO,
            Timestamp::ZERO,
            &mut sequence,
            &mut out,
        );
        assert_eq!(delivered, 1);
        assert_eq!(out[0].system, SystemId::new(2));
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn cross_domain_timers_do_not_block_each_other() {
        let mut timers = DeadlineQueue::new(4);
        timers
            .schedule(
                TimerId::new(1),
                Timestamp::from_nanos(10),
                ClockDomain::Wall,
            )
            .unwrap();
        timers
            .schedule(
                TimerId::new(2),
                Timestamp::from_nanos(1),
                ClockDomain::Simulation,
            )
            .unwrap();
        let mut out = Vec::new();
        let mut sequence = 0;
        let delivered = timers.poll(
            Timestamp::from_nanos(10),
            Timestamp::ZERO,
            Timestamp::from_nanos(1),
            &mut sequence,
            &mut out,
        );
        assert_eq!(delivered, 2);
        assert_eq!(out[0].domain, ClockDomain::Wall);
        assert_eq!(out[1].domain, ClockDomain::Simulation);
        assert!(timers.is_empty());
    }
}
