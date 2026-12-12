//! `Subtitles.SubtitleMessage`: the CASSIE subtitle lines clients show under the announcements.

use mirror_proto::{NetworkWriter, message_id, pack};
use sl_net::server::RELIABLE;
use sl_net::{ConnectionId, MirrorServer};

/// The message's id in `data/schema/schema.json`.
pub const SUBTITLE_MESSAGE: &str = "Subtitles.SubtitleMessage";

/// `Subtitles.SubtitleType`.
pub mod ty {
    pub const TERMINATION_CAUSE_UNSPECIFIED: u8 = 4;
    pub const TERMINATED_BY_SCP: u8 = 5;
    pub const TERMINATED_BY_SECURITY_SYSTEM: u8 = 6;
    pub const TERMINATED_BY_WARHEAD: u8 = 7;
    pub const CONTAINED_BY_SCIENTIST: u8 = 8;
    pub const CONTAINED_BY_CLASS_D: u8 = 9;
    pub const CONTAINED_BY_CHAOS: u8 = 10;
    pub const CONTAIN_UNIT: u8 = 13;
    pub const LOST_IN_DECONTAMINATION: u8 = 14;
    pub const GENERATORS_ACTIVATED: u8 = 15;
    pub const ALL_GENERATORS_ENGAGED: u8 = 16;
    pub const OVERCHARGE_IN: u8 = 17;
    pub const OPERATIONAL_MODE: u8 = 18;
    pub const DECONTAMINATION_START: u8 = 19;
    pub const DECONTAMINATION_MINUTES: u8 = 20;
    pub const DECONTAMINATION_ONE_MINUTE: u8 = 21;
    pub const DECONTAMINATION_COUNTDOWN: u8 = 22;
    pub const DECONTAMINATION_LOCKDOWN: u8 = 23;
    pub const ALPHA_WARHEAD_ENGAGE: u8 = 24;
    pub const ALPHA_WARHEAD_CANCELLED: u8 = 25;
    pub const ALPHA_WARHEAD_RESUMED: u8 = 26;
    pub const TERMINATED_BY_MARSHMALLOW_MAN: u8 = 27;
    pub const SCP: u8 = 11;
}

/// `SubtitleMessageExtensions.WriteSubtitleMessage`: a `SubtitlePart` is the optional string
/// data, then the `SubtitleType`.
pub fn write(w: &mut NetworkWriter, parts: &[(u8, &[&str])]) {
    w.write_u8(parts.len() as u8);
    for (subtitle, data) in parts {
        w.write_u8(data.len() as u8);
        for s in *data {
            w.write_string(Some(s));
        }
        w.write_u8(*subtitle);
    }
}

/// Sends the message to every connection (`NetworkWriterExtensions.SendTo*`).
pub fn send(
    server: &mut MirrorServer,
    conns: impl IntoIterator<Item = ConnectionId>,
    parts: &[(u8, &[&str])],
    now: f64,
) {
    let mut w = NetworkWriter::new();
    write(&mut w, parts);
    let message = pack(message_id(SUBTITLE_MESSAGE), w.as_bytes());
    for c in conns {
        server.send_packed(c, &message, RELIABLE, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_encoding() {
        let mut w = NetworkWriter::new();
        write(
            &mut w,
            &[
                (ty::ALPHA_WARHEAD_ENGAGE, &["90"]),
                (ty::ALPHA_WARHEAD_CANCELLED, &[]),
            ],
        );
        // One part, one string "90" (u16 length 3 including the terminator), type 24; then one
        // part without data.
        assert_eq!(w.as_bytes(), &[2, 1, 3, 0, 57, 48, 24, 0, 25]);
    }
}
