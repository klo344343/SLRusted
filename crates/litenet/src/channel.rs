//! `ReliableChannel` and `SequencedChannel`.

use std::collections::VecDeque;

use crate::packet::{
    CHANNELED_HEADER_SIZE, DeliveryMethod, MAX_SEQUENCE, Packet, Property, WINDOW_SIZE, read_u16,
    relative_sequence, write_u16,
};

/// What a channel hands back to its peer.
pub(crate) struct ChannelIo<'a> {
    /// `DateTime.UtcNow.Ticks`-like clock (100 ns units) for resend timing.
    pub now_ticks: i64,
    /// `LiteNetPeer.ResendDelay` in milliseconds.
    pub resend_delay: f32,
    pub mtu: usize,
    /// Packets for `LiteNetPeer.SendUserData`.
    pub send: &'a mut Vec<Packet>,
    /// Received packets: for reliable channels they go through `AddReliablePacket` (fragment
    /// reassembly), for sequenced channels straight to the user.
    pub received: &'a mut Vec<Received>,
    pub retransmits: &'a mut u64,
}

pub(crate) enum Received {
    /// Channeled packet (4-byte header, possibly a fragment) for `AddReliablePacket`.
    Reliable(Packet, DeliveryMethod),
    /// Channeled packet delivered as is (payload after the 4-byte header).
    Direct(Packet, DeliveryMethod),
}

pub(crate) enum Channel {
    Reliable(ReliableChannel),
    Sequenced(SequencedChannel),
}

impl Channel {
    /// `NetPeer.CreateChannel`: the delivery method is `id % 4`.
    pub fn new(id: u8) -> Self {
        match DeliveryMethod::from_byte(id % 4).expect("id % 4 is a valid delivery method") {
            DeliveryMethod::ReliableUnordered => Channel::Reliable(ReliableChannel::new(false, id)),
            DeliveryMethod::Sequenced => Channel::Sequenced(SequencedChannel::new(false, id)),
            DeliveryMethod::ReliableOrdered => Channel::Reliable(ReliableChannel::new(true, id)),
            DeliveryMethod::ReliableSequenced => {
                Channel::Sequenced(SequencedChannel::new(true, id))
            }
            DeliveryMethod::Unreliable => unreachable!("id % 4 < 4"),
        }
    }

    pub fn add_to_queue(&mut self, packet: Packet) {
        match self {
            Channel::Reliable(c) => {
                c.bytes += packet.len();
                c.outgoing.push_back(packet);
            }
            Channel::Sequenced(c) => {
                if c.reliable {
                    c.bytes += packet.len();
                }
                c.outgoing.push_back(packet);
            }
        }
    }

    pub fn reliable_bytes(&self) -> usize {
        match self {
            Channel::Reliable(c) => c.bytes,
            Channel::Sequenced(c) => c.bytes,
        }
    }

    /// Returns whether the channel still has work (`SendNextPackets`).
    pub fn send_next_packets(&mut self, io: &mut ChannelIo) -> bool {
        match self {
            Channel::Reliable(c) => c.send_next_packets(io),
            Channel::Sequenced(c) => c.send_next_packets(io),
        }
    }

    /// `ProcessPacket`. Returns whether the channel now has something to send.
    pub fn process_packet(&mut self, packet: Packet, io: &mut ChannelIo) -> bool {
        match self {
            Channel::Reliable(c) => c.process_packet(packet, io),
            Channel::Sequenced(c) => c.process_packet(packet, io),
        }
    }
}

#[derive(Clone)]
struct PendingPacket {
    packet: Option<Packet>,
    timestamp: i64,
    sent: bool,
    charge: usize,
}

impl PendingPacket {
    /// Sends (or re-sends after the resend delay); returns whether it is still pending.
    fn try_send(&mut self, io: &mut ChannelIo) -> bool {
        let Some(packet) = &self.packet else {
            return false;
        };
        if self.sent && ((io.now_ticks - self.timestamp) as f64) < io.resend_delay as f64 * 10000.0
        {
            return true;
        }
        self.timestamp = io.now_ticks;
        *io.retransmits += u64::from(self.sent);
        self.sent = true;
        io.send.push(packet.clone());
        true
    }
}

pub(crate) struct ReliableChannel {
    id: u8,
    ordered: bool,
    delivery: DeliveryMethod,
    outgoing: VecDeque<Packet>,
    bytes: usize,
    outgoing_acks: Packet,
    pending: Vec<PendingPacket>,
    received_packets: Vec<Option<Packet>>,
    early_received: Vec<bool>,
    local_sequence: i32,
    remote_sequence: i32,
    local_window_start: i32,
    remote_window_start: i32,
    must_send_acks: bool,
}

/// `ReliableChannel.MergeSizeThreshold`.
const MERGE_SIZE_THRESHOLD: usize = 20;

impl ReliableChannel {
    fn new(ordered: bool, id: u8) -> Self {
        let mut outgoing_acks = Packet::new(Property::Ack, (WINDOW_SIZE - 1) / 8 + 2);
        outgoing_acks.set_channel_id(id);
        Self {
            id,
            ordered,
            delivery: if ordered {
                DeliveryMethod::ReliableOrdered
            } else {
                DeliveryMethod::ReliableUnordered
            },
            outgoing: VecDeque::new(),
            bytes: 0,
            outgoing_acks,
            pending: vec![
                PendingPacket {
                    packet: None,
                    timestamp: 0,
                    sent: false,
                    charge: 0,
                };
                WINDOW_SIZE
            ],
            received_packets: vec![None; WINDOW_SIZE],
            early_received: vec![false; WINDOW_SIZE],
            local_sequence: 0,
            remote_sequence: 0,
            local_window_start: 0,
            remote_window_start: 0,
            must_send_acks: false,
        }
    }

    /// `GetNextOutgoingPacket`: packs as many small queued packets as fit into a ReliableMerged.
    fn next_outgoing_packet(&mut self, mtu: usize) -> (Packet, usize) {
        let capacity = mtu - CHANNELED_HEADER_SIZE;
        let mut merged: Option<Packet> = None;
        let mut used = 0usize;
        let mut charge = 0usize;
        while let Some(next) = self.outgoing.front() {
            if next.is_fragmented() {
                break;
            }
            let payload = next.len() - CHANNELED_HEADER_SIZE;
            let total = used + 2 + payload;
            if (total + MERGE_SIZE_THRESHOLD > capacity && used > 0) || total > capacity {
                break;
            }
            let m = merged.get_or_insert_with(|| {
                let mut p = Packet(vec![0u8; mtu]);
                p.set_property(Property::ReliableMerged);
                p
            });
            let at = CHANNELED_HEADER_SIZE + used;
            write_u16(&mut m.0, at, payload as u16);
            m.0[at + 2..at + 2 + payload].copy_from_slice(&next.0[CHANNELED_HEADER_SIZE..]);
            used += payload + 2;
            charge += next.len();
            self.outgoing.pop_front();
        }
        match merged {
            Some(mut m) => {
                m.0.truncate(CHANNELED_HEADER_SIZE + used);
                (m, charge)
            }
            None => {
                let packet = self
                    .outgoing
                    .pop_front()
                    .expect("called with a non-empty queue");
                let charge = packet.len();
                (packet, charge)
            }
        }
    }

    fn send_next_packets(&mut self, io: &mut ChannelIo) -> bool {
        if self.must_send_acks {
            self.must_send_acks = false;
            io.send.push(self.outgoing_acks.clone());
        }
        while !self.outgoing.is_empty()
            && relative_sequence(self.local_sequence, self.local_window_start) < WINDOW_SIZE as i32
        {
            let (mut packet, charge) = self.next_outgoing_packet(io.mtu);
            packet.set_sequence(self.local_sequence as u16);
            packet.set_channel_id(self.id);
            let slot = &mut self.pending[self.local_sequence as usize % WINDOW_SIZE];
            slot.packet = Some(packet);
            slot.charge = charge;
            slot.sent = false;
            self.local_sequence = (self.local_sequence + 1) % MAX_SEQUENCE;
        }
        let mut has_pending = false;
        let mut seq = self.local_window_start;
        while seq != self.local_sequence {
            if self.pending[seq as usize % WINDOW_SIZE].try_send(io) {
                has_pending = true;
            }
            seq = (seq + 1) % MAX_SEQUENCE;
        }
        has_pending || self.must_send_acks || !self.outgoing.is_empty()
    }

    fn process_ack(&mut self, packet: &Packet) {
        if packet.len() != self.outgoing_acks.len() {
            return;
        }
        let ack_window_start = packet.sequence() as i32;
        let distance = relative_sequence(self.local_window_start, ack_window_start);
        if ack_window_start >= MAX_SEQUENCE || distance < 0 || distance >= WINDOW_SIZE as i32 {
            return;
        }
        let mut seq = self.local_window_start;
        while seq != self.local_sequence
            && relative_sequence(seq, ack_window_start) < WINDOW_SIZE as i32
        {
            let idx = seq as usize % WINDOW_SIZE;
            if packet.0[4 + idx / 8] & (1 << (idx % 8)) != 0 {
                if seq == self.local_window_start {
                    self.local_window_start = (self.local_window_start + 1) % MAX_SEQUENCE;
                }
                if self.pending[idx].packet.take().is_some() {
                    self.bytes -= self.pending[idx].charge;
                    self.pending[idx].charge = 0;
                }
            }
            seq = (seq + 1) % MAX_SEQUENCE;
        }
    }

    fn process_incoming(&self, packet: Packet, io: &mut ChannelIo) {
        if packet.property() != Some(Property::ReliableMerged) {
            io.received.push(Received::Reliable(packet, self.delivery));
            return;
        }
        let mut at = CHANNELED_HEADER_SIZE;
        while at + 2 <= packet.len() {
            let size = read_u16(&packet.0, at) as usize;
            at += 2;
            if size == 0 || at + size > packet.len() {
                break;
            }
            let mut inner = Packet::new(Property::Channeled, size);
            inner.set_channel_id(packet.channel_id());
            inner.0[CHANNELED_HEADER_SIZE..].copy_from_slice(&packet.0[at..at + size]);
            at += size;
            io.received.push(Received::Reliable(inner, self.delivery));
        }
    }

    fn process_packet(&mut self, packet: Packet, io: &mut ChannelIo) -> bool {
        if packet.property() == Some(Property::Ack) {
            self.process_ack(&packet);
            return false;
        }
        let seq = packet.sequence() as i32;
        if seq >= MAX_SEQUENCE {
            return false;
        }
        let relative = relative_sequence(seq, self.remote_window_start);
        if relative_sequence(seq, self.remote_sequence) > WINDOW_SIZE as i32
            || relative < 0
            || relative >= WINDOW_SIZE as i32 * 2
        {
            return false;
        }
        if relative >= WINDOW_SIZE as i32 {
            let new_start =
                (self.remote_window_start + relative - WINDOW_SIZE as i32 + 1) % MAX_SEQUENCE;
            self.outgoing_acks.set_sequence(new_start as u16);
            while self.remote_window_start != new_start {
                let idx = self.remote_window_start as usize % WINDOW_SIZE;
                self.outgoing_acks.0[4 + idx / 8] &= !(1u8 << (idx % 8));
                self.remote_window_start = (self.remote_window_start + 1) % MAX_SEQUENCE;
            }
        }
        self.must_send_acks = true;
        let idx = seq as usize % WINDOW_SIZE;
        if self.outgoing_acks.0[4 + idx / 8] & (1 << (idx % 8)) != 0 {
            return true; // duplicate: only the ack needs sending
        }
        self.outgoing_acks.0[4 + idx / 8] |= 1 << (idx % 8);

        if seq == self.remote_sequence {
            self.process_incoming(packet, io);
            self.remote_sequence = (self.remote_sequence + 1) % MAX_SEQUENCE;
            if self.ordered {
                while let Some(p) =
                    self.received_packets[self.remote_sequence as usize % WINDOW_SIZE].take()
                {
                    self.process_incoming(p, io);
                    self.remote_sequence = (self.remote_sequence + 1) % MAX_SEQUENCE;
                }
            } else {
                while self.early_received[self.remote_sequence as usize % WINDOW_SIZE] {
                    self.early_received[self.remote_sequence as usize % WINDOW_SIZE] = false;
                    self.remote_sequence = (self.remote_sequence + 1) % MAX_SEQUENCE;
                }
            }
            return true;
        }
        if self.ordered {
            self.received_packets[idx] = Some(packet);
        } else {
            self.early_received[idx] = true;
            self.process_incoming(packet, io);
        }
        true
    }
}

pub(crate) struct SequencedChannel {
    id: u8,
    reliable: bool,
    bytes: usize,
    outgoing: VecDeque<Packet>,
    local_sequence: i32,
    remote_sequence: u16,
    last_packet: Option<Packet>,
    last_packet_send_time: i64,
    ack_packet: Option<Packet>,
    must_send_ack: bool,
}

impl SequencedChannel {
    fn new(reliable: bool, id: u8) -> Self {
        let ack_packet = reliable.then(|| {
            let mut p = Packet::new(Property::Ack, 0);
            p.set_channel_id(id);
            p
        });
        Self {
            id,
            reliable,
            bytes: 0,
            outgoing: VecDeque::new(),
            local_sequence: 0,
            remote_sequence: 0,
            last_packet: None,
            last_packet_send_time: 0,
            ack_packet,
            must_send_ack: false,
        }
    }

    fn send_next_packets(&mut self, io: &mut ChannelIo) -> bool {
        if self.reliable && self.outgoing.is_empty() {
            let elapsed = (io.now_ticks - self.last_packet_send_time) as f32;
            if elapsed >= io.resend_delay * 10000.0
                && let Some(last) = &self.last_packet
            {
                self.last_packet_send_time = io.now_ticks;
                *io.retransmits += 1;
                io.send.push(last.clone());
            }
        } else {
            while let Some(mut packet) = self.outgoing.pop_front() {
                self.local_sequence = (self.local_sequence + 1) % MAX_SEQUENCE;
                packet.set_sequence(self.local_sequence as u16);
                packet.set_channel_id(self.id);
                io.send.push(packet.clone());
                if self.reliable && self.outgoing.is_empty() {
                    if let Some(old) = self.last_packet.replace(packet) {
                        self.bytes -= old.len();
                    }
                    self.last_packet_send_time = io.now_ticks;
                } else if self.reliable {
                    self.bytes -= packet.len();
                }
            }
        }
        if self.reliable && self.must_send_ack {
            self.must_send_ack = false;
            let ack = self
                .ack_packet
                .as_mut()
                .expect("reliable channels have an ack packet");
            ack.set_sequence(self.remote_sequence);
            io.send.push(ack.clone());
        }
        self.last_packet.is_some()
    }

    fn process_packet(&mut self, packet: Packet, io: &mut ChannelIo) -> bool {
        if packet.is_fragmented() {
            return false;
        }
        if packet.property() == Some(Property::Ack) {
            if self.reliable
                && self
                    .last_packet
                    .as_ref()
                    .is_some_and(|l| l.sequence() == packet.sequence())
                && let Some(last) = self.last_packet.take()
            {
                self.bytes -= last.len();
            }
            return false;
        }
        let relative = relative_sequence(packet.sequence() as i32, self.remote_sequence as i32);
        if (packet.sequence() as i32) < MAX_SEQUENCE && relative > 0 {
            self.remote_sequence = packet.sequence();
            let method = if self.reliable {
                DeliveryMethod::ReliableSequenced
            } else {
                DeliveryMethod::Sequenced
            };
            io.received.push(Received::Direct(packet, method));
        }
        if self.reliable {
            self.must_send_ack = true;
            return true;
        }
        false
    }
}
