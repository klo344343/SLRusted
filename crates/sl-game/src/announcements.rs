//! CASSIE reinforcement announcements (`WaveAnnouncementBase` and its wave variants).

use mirror_proto::{NetworkWriter, message_id, pack};

use crate::respawn::Wave;
use crate::roles;
use crate::subtitles::ty;

const CASSIE_TTS_PAYLOAD: &str = "Cassie.CassieTtsPayload";

/// `CassieTtsPayload.SubtitleMode`. `SubtitleMessageExtensions` encodes background playback by
/// *adding* this offset to the mode (and subtracting it on read); it is not a bit flag.
pub mod mode {
    pub const NONE: u8 = 0;
    pub const AUTOMATIC: u8 = 1;
    pub const CUSTOM: u8 = 2;
    pub const TRANSLATION: u8 = 3;
    pub const BACKGROUND: u8 = 127;
}

/// `Subtitles.SubtitleType` values from the 14.2.9 schema.
mod subtitle {
    pub const NTF_ENTRANCE: u8 = 0;
    pub const AWAIT_CONTAIN_PLURAL: u8 = 1;
    pub const AWAIT_CONTAIN_SINGLE: u8 = 2;
    pub const THREAT_REMAINS: u8 = 3;
    pub const NTF_MINIWAVE_ENTRANCE: u8 = 28;
    pub const CHAOS_ENTRANCE: u8 = 29;
    pub const CHAOS_MINIWAVE_ENTRANCE: u8 = 30;
}

/// One `Subtitles.SubtitlePart`: its type and optional data strings. The array is written in
/// full, because `SubtitleType.GeneratorsActivated` carries both the engaged and total counts.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub kind: u8,
    pub data: Vec<String>,
}

/// `CassieTtsPayload.SubtitleMode` and the data it carries.
#[derive(Clone, Debug, PartialEq)]
pub enum Subtitles {
    None,
    Automatic,
    Custom(String),
    Translation(Vec<Part>),
}

/// `CassieTtsPayload`: what the queue holds until the announcement plays. The content may be
/// glitchified (`CassieAnnouncement.OnStartedPlaying`) before `packet` serializes it.
#[derive(Clone, Debug)]
pub struct Payload {
    pub content: String,
    pub background: bool,
    pub subtitles: Subtitles,
}

impl Payload {
    /// `CassieTtsPayload(customAnnouncement, autoGenerateSubtitles, playBackground)`.
    pub fn tts(content: impl Into<String>, automatic: bool, background: bool) -> Self {
        Self {
            content: content.into(),
            background,
            subtitles: if automatic {
                Subtitles::Automatic
            } else {
                Subtitles::None
            },
        }
    }

    /// `CassieTtsPayload(customAnnouncement, customSubtitles, playBackground)`.
    pub fn custom(
        content: impl Into<String>,
        subtitles: impl Into<String>,
        background: bool,
    ) -> Self {
        Self {
            content: content.into(),
            background,
            subtitles: Subtitles::Custom(subtitles.into()),
        }
    }

    /// `CassieTtsPayload.WriteSelf`.
    pub fn packet(&self) -> Vec<u8> {
        let mut writer = NetworkWriter::new();
        writer.write_string(Some(&self.content));
        let mode = match &self.subtitles {
            Subtitles::None => mode::NONE,
            Subtitles::Automatic => mode::AUTOMATIC,
            Subtitles::Custom(_) => mode::CUSTOM,
            Subtitles::Translation(_) => mode::TRANSLATION,
        };
        writer.write_u8(mode + if self.background { mode::BACKGROUND } else { 0 });
        match &self.subtitles {
            Subtitles::Custom(text) => {
                writer.write_string(Some(text));
            }
            Subtitles::Translation(parts) => {
                writer.write_u8(parts.len() as u8);
                for part in parts {
                    writer.write_u8(part.data.len() as u8);
                    for value in &part.data {
                        writer.write_string(Some(value));
                    }
                    writer.write_u8(part.kind);
                }
            }
            _ => {}
        }
        pack(message_id(CASSIE_TTS_PAYLOAD), writer.as_bytes())
    }
}

/// `WaveAnnouncementBase.PlayAnnouncement`: a CASSIE line and translated subtitle parts.
/// `callsign` is the current NTF naming rule's `ALPHA-03` name.
pub fn wave_payload(
    wave: Wave,
    callsign: Option<&str>,
    scp_count: usize,
    spawned_count: usize,
) -> Payload {
    let (content, parts) = match wave {
        Wave::Ntf => ntf_primary(callsign, scp_count),
        Wave::Chaos => (
            format!(
                "ATTENTIONALLPERSONNEL . DETECTED {spawned_count} CHAOSINSURGENCY FORCES AT GATE A . LETHALFORCEAUTHORIZED"
            ),
            vec![Part {
                kind: subtitle::CHAOS_ENTRANCE,
                data: vec![spawned_count.to_string()],
            }],
        ),
        Wave::NtfMini => ntf_mini(scp_count),
        Wave::ChaosMini => (
            format!(
                "ACQUIRED {spawned_count} ADDITIONAL HOSTILEFORCES AT GATE A . DEFENSEMODULEUPDATED"
            ),
            vec![Part {
                kind: subtitle::CHAOS_MINIWAVE_ENTRANCE,
                data: vec![spawned_count.to_string()],
            }],
        ),
    };

    Payload {
        content,
        background: true,
        subtitles: Subtitles::Translation(parts),
    }
}

/// `CassieScpTerminationAnnouncement.OnStartedPlaying`: the "SCP <number>" prefix and its
/// `SubtitleType.SCP` parts are built from every victim when the queued announcement starts.
/// The handler supplies the trailing TTS and subtitle parts (`CassieDeathAnnouncement`).
pub fn scp_termination_payload(victims: &[i8], announcement: &str, subtitles: &[Part]) -> Payload {
    let mut content = String::new();
    let mut parts = Vec::with_capacity(victims.len() + subtitles.len());
    for (index, &victim) in victims.iter().enumerate() {
        let (without_space, with_space) = roles::cassie_scp_number(victim);
        if index == 0 {
            content.push_str("SCP ");
        } else {
            content.push_str(". SCP ");
        }
        // `ConvertSCP` leaves a trailing space after the last digit.
        content.push_str(with_space);
        parts.push(Part {
            kind: ty::SCP,
            data: vec![without_space.to_owned()],
        });
    }
    content.push_str(announcement);
    parts.extend_from_slice(subtitles);
    Payload {
        content,
        // The `(string, params SubtitlePart[])` constructor enables background playback.
        background: true,
        subtitles: Subtitles::Translation(parts),
    }
}

/// The serialized wave announcement (tests and callers that send it directly).
pub fn wave_packet(
    wave: Wave,
    callsign: Option<&str>,
    scp_count: usize,
    spawned_count: usize,
) -> Vec<u8> {
    wave_payload(wave, callsign, scp_count, spawned_count).packet()
}

/// `CassieTtsPayload` with `Automatic` (or `None`) subtitles: the announcement commands.
pub fn tts_packet(content: &str, automatic_subtitles: bool, background: bool) -> Vec<u8> {
    Payload::tts(content, automatic_subtitles, background).packet()
}

/// `CassieTtsPayload` with `SubtitleMode.Custom`: `cassieadvanced`.
pub fn custom_tts_packet(content: &str, subtitles: &str, background: bool) -> Vec<u8> {
    Payload::custom(content, subtitles, background).packet()
}

/// `CassieAnnouncementDispatcher.ClearAll`: an empty custom payload silences the clients.
pub fn clear_packet() -> Vec<u8> {
    custom_tts_packet("", "", false)
}

fn ntf_primary(callsign: Option<&str>, scp_count: usize) -> (String, Vec<Part>) {
    let Some(callsign) = callsign else {
        // Native returns null subtitles when the team's naming rule is unavailable.
        return (String::new(), Vec::new());
    };
    let translated = translate_ntf_callsign(callsign);
    let mut content =
        format!("MTFUNIT EPSILON 11 DESIGNATED {translated} HASENTERED ALLREMAINING ");
    let mut parts = vec![Part {
        kind: subtitle::NTF_ENTRANCE,
        data: vec![callsign.to_owned()],
    }];
    append_scp_status(&mut content, &mut parts, scp_count);
    (content, parts)
}

fn ntf_mini(scp_count: usize) -> (String, Vec<Part>) {
    let mut content = String::from("NINETAILEDFOXBACKUPUNIT HASENTERED ");
    let mut parts = vec![Part {
        kind: subtitle::NTF_MINIWAVE_ENTRANCE,
        data: Vec::new(),
    }];
    append_scp_status(&mut content, &mut parts, scp_count);
    (content, parts)
}

fn append_scp_status(content: &mut String, parts: &mut Vec<Part>, scp_count: usize) {
    if scp_count == 0 {
        content.push_str("NOSCPSLEFT");
        parts.push(Part {
            kind: subtitle::THREAT_REMAINS,
            data: Vec::new(),
        });
    } else {
        content.push_str("AWAITINGRECONTAINMENT ");
        content.push_str(&scp_count.to_string());
        if scp_count == 1 {
            content.push_str(" SCPSUBJECT");
            parts.push(Part {
                kind: subtitle::AWAIT_CONTAIN_SINGLE,
                data: Vec::new(),
            });
        } else {
            content.push_str(" SCPSUBJECTS");
            parts.push(Part {
                kind: subtitle::AWAIT_CONTAIN_PLURAL,
                data: vec![scp_count.to_string()],
            });
        }
    }
}

/// `NineTailedFoxNamingRule.TranslateToCassie`.
fn translate_ntf_callsign(callsign: &str) -> String {
    let Some((unit, number)) = callsign.split_once('-') else {
        return "ERROR".to_owned();
    };
    let Some(first) = unit.chars().next() else {
        return "ERROR".to_owned();
    };
    if number.is_empty() {
        return "ERROR".to_owned();
    }
    format!("NATO_{first} {number}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::damage::cassie_death;
    use crate::roles::role;

    #[test]
    fn termination_enables_native_background_start_and_end_on_the_wire() {
        let payload = scp_termination_payload(&[role::SCP_173], "SUCCESSFULLY TERMINATED", &[]);
        assert!(
            payload.background,
            "termination must request the native background player"
        );
        let packet = payload.packet();
        let (_, bytes) = mirror_proto::unpack(&packet).unwrap();
        let mut reader = mirror_proto::NetworkReader::new(bytes);
        assert_eq!(
            reader.read_string().unwrap().as_deref(),
            Some("SCP 1 7 3 SUCCESSFULLY TERMINATED")
        );
        assert_eq!(
            reader.read_u8().unwrap(),
            mode::TRANSLATION + mode::BACKGROUND
        );
        assert_eq!(reader.read_u8().unwrap(), 1);
        assert_eq!(reader.read_u8().unwrap(), 1);
        assert_eq!(reader.read_string().unwrap().as_deref(), Some("173"));
        assert_eq!(reader.read_u8().unwrap(), ty::SCP);
        assert_eq!(reader.remaining(), 0);
        let silent = Payload::tts("TEST", true, false);
        assert!(!silent.background, "explicit silent messages stay silent");
    }

    #[test]
    fn marshmallow_termination_builds_the_spaced_scp_prefix_and_subtitle_parts() {
        let payload = scp_termination_payload(
            &[role::SCP_173],
            cassie_death::MARSHMALLOW_ANNOUNCEMENT,
            &[Part {
                kind: ty::TERMINATED_BY_MARSHMALLOW_MAN,
                data: Vec::new(),
            }],
        );
        assert_eq!(payload.content, "SCP 1 7 3 TERMINATED BY MARSHMALLOW MAN");
        assert!(payload.background);
        assert_eq!(
            payload.subtitles,
            Subtitles::Translation(vec![
                Part {
                    kind: ty::SCP,
                    data: vec!["173".to_owned()],
                },
                Part {
                    kind: ty::TERMINATED_BY_MARSHMALLOW_MAN,
                    data: Vec::new(),
                },
            ])
        );
    }

    #[test]
    fn merged_termination_victims_keep_the_native_dot_separator() {
        let payload = scp_termination_payload(
            &[role::SCP_173, role::SCP_106],
            cassie_death::MARSHMALLOW_ANNOUNCEMENT,
            &[],
        );
        assert_eq!(
            payload.content,
            "SCP 1 7 3 . SCP 1 0 6 TERMINATED BY MARSHMALLOW MAN"
        );
        assert_eq!(
            payload.subtitles,
            Subtitles::Translation(vec![
                Part {
                    kind: ty::SCP,
                    data: vec!["173".to_owned()],
                },
                Part {
                    kind: ty::SCP,
                    data: vec!["106".to_owned()],
                },
            ])
        );
    }
}
