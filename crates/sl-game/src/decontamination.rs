//! `DecontaminationController`: the Light Containment Zone's countdown. Clients play the
//! announcements from `RoundStartTime`; the server follows the same phases to send subtitles,
//! open the zone's doors for the evacuation and, at the end, lock the zone, send its elevators
//! up and give everyone left inside `Decontaminating`.

use mirror_proto::{NetworkWriter, message_id, pack};
use serde_json::json;
use sl_net::world::World;
use sl_proto::{ObjectTemplate, Schema};

use crate::objects::set_sync_var;

pub const COMPONENT: &str = "LightContainmentZoneDecontamination.DecontaminationController";
pub const SUBTITLE: &str = "Subtitles.SubtitleMessage";
/// `KillPlayers`: zone checks for the effect once a second.
pub const KILL_CHECK_INTERVAL: f64 = 1.0;

/// `DecontaminationController.DecontaminationStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    None = 0,
    Disabled = 1,
    Forced = 2,
}

/// `DecontaminationPhase.PhaseFunction`.
mod function {
    pub const GLOBALLY_AUDIBLE: u8 = 1;
    pub const OPEN_CHECKPOINTS: u8 = 2;
    pub const FINAL: u8 = 3;
}

/// `Subtitles.SubtitleType`.
mod subtitle {
    pub const DECONTAMINATION_START: u8 = 19;
    pub const DECONTAMINATION_MINUTES: u8 = 20;
    pub const DECONTAMINATION_1_MINUTE: u8 = 21;
    pub const DECONTAMINATION_COUNTDOWN: u8 = 22;
    pub const DECONTAMINATION_LOCKDOWN: u8 = 23;
}

/// What the controller asks of the rest of the server.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A phase's announcement: the `SubtitleMessage` for players who can hear it, everyone if
    /// `global`, else those in the zone.
    Announce { message: Vec<u8>, global: bool },
    /// `OpenCheckpoints`: `DoorEventOpenerExtension` `DeconEvac`.
    Evacuate,
    /// `FinishDecontamination`: `DeconFinish`, `DisableElevators`, then `KillPlayers`.
    Finish,
    /// The configured `DeconBroadcastDeconMessage` sent by `Broadcast.RpcAddElement`.
    Broadcast {
        net_id: u32,
        component_index: u8,
        text: String,
        duration: u16,
    },
    /// The override set back to `None` or `Disabled`: `EnableElevators` and
    /// `ServerDisableDecontamination` (`DeconReset`, the effect lifted in the zone).
    Reset,
    /// A phase boundary was crossed (15.0): the session sends the phase's
    /// `DecontaminationAnnouncementMessage` and the elapsed-time message.
    PhaseAdvanced { index: usize, elapsed: f32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoBroadcast {
    pub enabled: bool,
    pub text: String,
    pub duration: u16,
    pub net_id: u32,
    pub component_index: u8,
}

impl Default for AutoBroadcast {
    fn default() -> Self {
        Self {
            enabled: false,
            text: "Light Containment Zone is being decontaminated".to_owned(),
            duration: 10,
            net_id: 0,
            component_index: 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Phase {
    /// `TimeTrigger`, in seconds (`Start` scales the serialized minutes).
    trigger: f32,
    function: u8,
    announcement: bool,
}

pub struct Decontamination {
    net_id: u32,
    template: ObjectTemplate,
    phases: Vec<Phase>,
    round_start: f64,
    time_offset: f32,
    just_joined_cooldown: f32,
    last_update: Option<f64>,
    status: Status,
    next_phase: usize,
    stop_updating: bool,
    begun: bool,
    auto_broadcast: AutoBroadcast,
}

impl Decontamination {
    /// The scene's controller, if its template carries the phases.
    pub fn new(net_id: u32, template: &ObjectTemplate) -> Option<Self> {
        let behaviour = &template.behaviours[template.behaviour_index(COMPONENT)?];
        let phases: Vec<Phase> = behaviour
            .decontamination
            .iter()
            .map(|p| Phase {
                trigger: p.time_trigger * 60.0,
                function: p.function,
                announcement: p.announcement,
            })
            .collect();
        if phases.is_empty() {
            return None;
        }
        Some(Self {
            net_id,
            template: template.clone(),
            phases,
            round_start: 0.0,
            time_offset: 0.0,
            just_joined_cooldown: 0.0,
            last_update: None,
            status: Status::None,
            next_phase: 0,
            stop_updating: false,
            begun: false,
            auto_broadcast: AutoBroadcast::default(),
        })
    }

    /// Client-side gas hook follows the replicated override, independently of
    /// the damage coroutine and the local announcement audio.
    pub fn gas_enabled(&self) -> bool {
        self.status == Status::Forced
    }

    pub fn status(&self) -> Status {
        self.status
    }

    /// `IsDecontaminating`.
    pub fn is_decontaminating(&self) -> bool {
        self.begun
    }

    /// The `KillPlayers` coroutine runs.
    pub fn killing(&self) -> bool {
        self.begun && self.status == Status::Forced
    }

    /// `DecontaminationController.TimeOffset`.
    pub fn time_offset(&self) -> f32 {
        self.time_offset
    }

    pub fn set_auto_broadcast(&mut self, config: AutoBroadcast) {
        self.auto_broadcast = config;
    }

    /// Seconds into the countdown (`GetServerTime`).
    pub fn elapsed(&self, now: f64) -> Option<f64> {
        (self.round_start > 0.0).then_some(server_time_elapsed(
            now,
            self.round_start,
            self.time_offset,
        ))
    }

    /// `ServersideSetup` once the round has started: `RoundStartTime` is set.
    pub fn start(&mut self, schema: &Schema, world: &mut World, now: f64) {
        self.ensure_started(schema, world, now, true);
    }

    /// The original calls `ServersideSetup()` every frame while `_stopUpdating` is false, so a
    /// controller disabled in the lobby and re-enabled after the round still gets its clock.
    /// This is the watchdog form of [`Self::start`] used by the per-frame update.
    pub fn ensure_started(
        &mut self,
        _schema: &Schema,
        _world: &mut World,
        now: f64,
        round_started: bool,
    ) {
        if !round_started
            || self.stop_updating
            || self.status != Status::None
            || self.round_start != 0.0
        {
            return;
        }
        // NetworkTime.time is never 0 on a running server; keep the "unset" marker apart.
        // 15.0 removed the RoundStartTime/_timeOffset SyncVars: the elapsed clock
        // is internal and synchronised with DecontaminationElapsedMessage instead.
        self.round_start = now.max(f64::MIN_POSITIVE);
    }

    /// `TimeOffset` setter: give a newly adjusted clock one second before its next announcement.
    pub fn set_time_offset(&mut self, _schema: &Schema, _world: &mut World, value: f32, now: f64) {
        if !value.is_finite() {
            return;
        }
        self.time_offset = value;
        self.just_joined_cooldown = 9.0;
        self.last_update = Some(now);
    }

    /// The `DecontaminationOverride` setter.
    pub fn set_status(&mut self, schema: &Schema, world: &mut World, status: Status) -> Vec<Event> {
        self.status = status;
        self.set_var(
            schema,
            world,
            "_decontaminationOverride",
            json!(status as u8),
        );
        match status {
            Status::Forced => {
                let first_start = !self.begun;
                self.begun = true;
                let mut events = vec![Event::Finish];
                if first_start && self.auto_broadcast.enabled {
                    events.push(Event::Broadcast {
                        net_id: self.auto_broadcast.net_id,
                        component_index: self.auto_broadcast.component_index,
                        text: self.auto_broadcast.text.clone(),
                        duration: self.auto_broadcast.duration,
                    });
                }
                events
            }
            Status::None | Status::Disabled => vec![Event::Reset],
        }
    }

    /// `UpdateTime`: at most one phase per frame, as the original.
    pub fn update(&mut self, schema: &Schema, world: &mut World, now: f64) -> Vec<Event> {
        let dt = self
            .last_update
            .map_or(0.0, |last| (now - last).max(0.0) as f32);
        self.update_with_delta(schema, world, now, dt)
    }

    pub fn update_with_delta(
        &mut self,
        schema: &Schema,
        world: &mut World,
        now: f64,
        dt: f32,
    ) -> Vec<Event> {
        let mut events = Vec::new();
        if self.stop_updating || self.status != Status::None {
            return events;
        }
        let Some(elapsed) = self.elapsed(now) else {
            return events;
        };
        self.last_update = Some(now);
        self.just_joined_cooldown = (self.just_joined_cooldown + dt).min(10.0);
        let Some(phase) = self.phases.get(self.next_phase).copied() else {
            self.stop_updating = true;
            return events;
        };
        if elapsed as f32 <= phase.trigger {
            return events;
        }
        if phase.announcement && self.just_joined_cooldown >= 10.0 {
            events.push(Event::Announce {
                message: subtitle_message(self.next_phase),
                global: matches!(phase.function, function::GLOBALLY_AUDIBLE | function::FINAL),
            });
        }
        if phase.function == function::FINAL {
            events.extend(self.set_status(schema, world, Status::Forced));
        }
        if phase.function == function::OPEN_CHECKPOINTS {
            events.push(Event::Evacuate);
        }
        events.push(Event::PhaseAdvanced {
            index: self.next_phase,
            elapsed: elapsed as f32,
        });
        if self.next_phase == self.phases.len() - 1 {
            self.stop_updating = true;
        } else {
            self.next_phase += 1;
        }
        events
    }

    fn set_var(&self, schema: &Schema, world: &mut World, name: &str, value: serde_json::Value) {
        if let Some(object) = world.get_mut(self.net_id) {
            let _ = set_sync_var(schema, &self.template, object, COMPONENT, name, value);
        }
    }
}

fn server_time_elapsed(now: f64, round_start: f64, time_offset: f32) -> f64 {
    now - round_start + f64::from(time_offset)
}

#[cfg(test)]
mod offset_tests {
    use super::*;

    #[test]
    fn offset_changes_server_time_and_non_finite_values_are_ignored() {
        assert_eq!(server_time_elapsed(105.0, 100.0, 0.0), 5.0);
        assert_eq!(server_time_elapsed(105.0, 100.0, 30.0), 35.0);
    }
}

/// The subtitles `UpdateTime` sends for a phase (by its index), as a packed `SubtitleMessage`.
fn subtitle_message(phase: usize) -> Vec<u8> {
    let part: Option<(u8, Option<&str>)> = match phase {
        0 => Some((subtitle::DECONTAMINATION_START, None)),
        1 => Some((subtitle::DECONTAMINATION_MINUTES, Some("10"))),
        2 => Some((subtitle::DECONTAMINATION_MINUTES, Some("5"))),
        3 => Some((subtitle::DECONTAMINATION_1_MINUTE, None)),
        4 => Some((subtitle::DECONTAMINATION_COUNTDOWN, None)),
        6 => Some((subtitle::DECONTAMINATION_LOCKDOWN, None)),
        _ => None,
    };
    match part {
        Some((kind, data)) => subtitle(kind, data),
        None => pack(message_id(SUBTITLE), &[0]),
    }
}

/// `SubtitleMessageExtensions.WriteSubtitleMessage`: one part with optional parameters.
pub(crate) fn subtitle(kind: u8, data: Option<&str>) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    // SubtitleMessageExtensions.WriteSubtitleMessage: the part count, then each part's optional
    // strings and its type.
    w.write_u8(1);
    match data {
        Some(text) => {
            w.write_u8(1).write_string(Some(text));
        }
        None => {
            w.write_u8(0);
        }
    }
    w.write_u8(kind);
    pack(message_id(SUBTITLE), w.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirror_proto::unpack;

    #[test]
    fn subtitles_match_the_phases() {
        let message = subtitle_message(0);
        let (_, payload) = unpack(&message).unwrap();
        assert_eq!(payload, &[1, 0, subtitle::DECONTAMINATION_START]);
        let message = subtitle_message(1);
        let (_, payload) = unpack(&message).unwrap();
        assert_eq!(
            payload,
            &[1, 1, 3, 0, b'1', b'0', subtitle::DECONTAMINATION_MINUTES]
        );
        let message = subtitle_message(5);
        let (_, payload) = unpack(&message).unwrap();
        assert_eq!(payload, &[0]);
    }
}
