//! First person movement sync: `FpcFromClientMessage` (a player's own movement) and
//! `FpcPositionMessage` (everyone else's, as deltas per receiver), both built on `FpcSyncData`.

use std::collections::HashMap;

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};
use sl_net::ConnectionId;

use crate::waypoints::RelativePosition;

pub const FPC_FROM_CLIENT: &str =
    "PlayerRoles.FirstPersonControl.NetworkMessages.FpcFromClientMessage";
pub const FPC_POSITION: &str = "PlayerRoles.FirstPersonControl.NetworkMessages.FpcPositionMessage";

/// Last movement state sent to each recipient, indexed by original connection.
pub type PositionHistory = HashMap<ConnectionId, HashMap<ConnectionId, FpcState>>;

/// What a player's movement module holds for sync.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FpcState {
    /// `PlayerMovementState` (5 bits).
    pub movement_state: u8,
    pub position: RelativePosition,
    pub rot_h: u16,
    pub rot_v: u16,
    /// `IsGrounded`, sent to others in the custom bit.
    pub grounded: bool,
}

impl Default for FpcState {
    fn default() -> Self {
        Self {
            movement_state: 0,
            position: RelativePosition::NONE,
            rot_h: 0,
            rot_v: 0,
            grounded: true,
        }
    }
}

/// A decoded `FpcSyncData`: fields are present only when their bit is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncData {
    pub movement_state: u8,
    pub position: Option<RelativePosition>,
    pub rotation: Option<(u16, u16)>,
    /// The custom bit: a jump from clients, `IsGrounded` from the server.
    pub custom: bool,
}

impl SyncData {
    /// `new FpcSyncData(reader)`: bits 0-4 movement state, 5 mouse look, 6 position, 7 custom.
    pub fn read(r: &mut NetworkReader) -> Result<Self, ReadError> {
        let flags = r.read_u8()?;
        let position = if flags & 0x40 != 0 {
            Some(RelativePosition::read(r)?)
        } else {
            None
        };
        let rotation = if flags & 0x20 != 0 {
            Some((r.read_u16()?, r.read_u16()?))
        } else {
            None
        };
        Ok(Self {
            movement_state: flags & 0x1F,
            position,
            rotation,
            custom: flags & 0x80 != 0,
        })
    }

    /// `new FpcSyncData(prev, ...)`: position and rotation only when they changed.
    pub fn delta(prev: &FpcState, now: &FpcState) -> Self {
        Self {
            movement_state: now.movement_state & 0x1F,
            position: (prev.position != now.position).then_some(now.position),
            rotation: (prev.rot_h != now.rot_h || prev.rot_v != now.rot_v)
                .then_some((now.rot_h, now.rot_v)),
            custom: now.grounded,
        }
    }

    pub fn write(&self, w: &mut NetworkWriter) {
        let flags = self.movement_state & 0x1F
            | if self.rotation.is_some() { 0x20 } else { 0 }
            | if self.position.is_some() { 0x40 } else { 0 }
            | if self.custom { 0x80 } else { 0 };
        w.write_u8(flags);
        if let Some(p) = &self.position {
            p.write(w);
        }
        if let Some((h, v)) = self.rotation {
            w.write_u16(h).write_u16(v);
        }
    }

    /// `FpcSyncData.TryApply` on the server's copy of a player's movement.
    pub fn apply(&self, state: &mut FpcState) {
        state.movement_state = self.movement_state;
        if let Some(p) = self.position {
            state.position = p;
        }
        if let Some((h, v)) = self.rotation {
            state.rot_h = h;
            state.rot_v = v;
        }
    }
}

/// `WriteRecyclablePlayerId`: 255s then the remainder.
pub fn write_player_id(w: &mut NetworkWriter, id: i32) {
    let mut n = id;
    while n >= 0 {
        w.write_u8(n.min(255) as u8);
        n -= 255;
    }
}

/// `ReadRecyclablePlayerId`: bytes summed up to the first one below 255.
pub fn read_player_id(r: &mut NetworkReader) -> Result<i32, ReadError> {
    let mut id = 0i32;
    loop {
        let b = r.read_u8()?;
        id += b as i32;
        if b != 255 {
            return Ok(id);
        }
    }
}

/// `FpcServerPositionDistributor.WriteAll`: (player id, delta) of every other visible player.
pub fn write_positions(w: &mut NetworkWriter, entries: &[(i32, SyncData)]) {
    w.write_u16(entries.len() as u16);
    for (id, data) in entries {
        write_player_id(w, *id);
        data.write(w);
    }
}

/// Private packet bytes for one recipient. Entries are prepared on the owner thread;
/// encoding can run in parallel and the owner publishes the completed packet.
pub struct PositionPacket {
    ordinal: usize,
    message_id: u16,
    entries: Vec<(i32, SyncData)>,
    writer: NetworkWriter,
    encoded: bool,
}

impl PositionPacket {
    pub(crate) fn new() -> Self {
        Self {
            ordinal: 0,
            message_id: 0,
            entries: Vec::new(),
            writer: NetworkWriter::new(),
            encoded: false,
        }
    }

    pub(crate) fn reset(&mut self, message_id: u16, ordinal: usize) -> &mut Vec<(i32, SyncData)> {
        self.ordinal = ordinal;
        self.message_id = message_id;
        self.encoded = false;
        self.entries.clear();
        &mut self.entries
    }

    pub fn encode(&mut self) {
        if self.encoded {
            return;
        }
        self.writer.clear();
        self.writer.write_u16(self.message_id);
        write_positions(&mut self.writer, &self.entries);
        self.encoded = true;
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn ordinal(&self) -> usize {
        self.ordinal
    }

    pub(crate) fn bytes(&mut self) -> &[u8] {
        self.encode();
        self.writer.as_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_packet_matches_legacy_bytes_and_resets_for_the_next_frame() {
        let mut packet = PositionPacket::new();
        let entry = (
            300,
            SyncData::delta(&FpcState::default(), &FpcState::default()),
        );
        packet.reset(77, 0).push(entry);
        packet.encode();
        packet.encode();
        let mut expected = NetworkWriter::new();
        expected.write_u16(77);
        write_positions(&mut expected, &[entry]);
        assert_eq!(packet.bytes(), expected.as_bytes());
        packet.reset(99, 1);
        expected.clear();
        expected.write_u16(99);
        write_positions(&mut expected, &[]);
        assert_eq!(packet.bytes(), expected.as_bytes());
    }

    #[test]
    fn round_trip_and_delta() {
        let pos = RelativePosition {
            waypoint: 33,
            x: 10,
            y: -2,
            z: 300,
            out_of_range: false,
        };
        let data = SyncData {
            movement_state: 3,
            position: Some(pos),
            rotation: Some((1, 2)),
            custom: true,
        };
        let mut w = NetworkWriter::new();
        data.write(&mut w);
        assert_eq!(w.as_bytes()[0], 3 | 0x20 | 0x40 | 0x80);
        assert_eq!(
            SyncData::read(&mut NetworkReader::new(w.as_bytes())).unwrap(),
            data
        );

        let mut state = FpcState::default();
        data.apply(&mut state);
        let same = SyncData::delta(&state, &state);
        assert_eq!((same.position, same.rotation), (None, None));
        let mut w = NetworkWriter::new();
        write_positions(&mut w, &[(300, same)]);
        assert_eq!(w.as_bytes(), &[1, 0, 255, 45, 3 | 0x80]);
    }
}
