//! `Respawning.Objectives`: completion feed packets for objectives already rewarded by Session.

use mirror_proto::{NetworkWriter, message_id, pack};

pub const COMPLETION_MESSAGE: &str = "Respawning.ObjectiveCompletionMessage";

/// Timer reduction (positive seconds) and influence in `HumanKillObjective.OnKill`.
/// The caller checks attacker faction and whether the victim is an enemy.
pub(crate) fn human_kill_reward(
    victim_team: u8,
    victim_role: i8,
    holds_weapon: bool,
) -> Option<(f64, f32)> {
    use crate::roles::{role, team};

    match victim_team {
        team::SCPS if victim_role == role::SCP_049_2 => Some((5.0, 0.0)),
        team::SCPS => Some((10.0, 15.0)),
        team::FOUNDATION_FORCES | team::CHAOS_INSURGENCY => Some((4.0, 2.0)),
        team::SCIENTISTS | team::CLASS_D if holds_weapon => Some((4.0, 2.0)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles::{role, team};

    #[test]
    fn pb2_human_kill_objective_uses_stock_influence_rewards() {
        for (faction, victim) in [
            (team::FOUNDATION_FORCES, role::NTF_PRIVATE),
            (team::CHAOS_INSURGENCY, role::CHAOS_MARAUDER),
        ] {
            assert_eq!(human_kill_reward(faction, victim, false), Some((4.0, 2.0)));
        }
        for (faction, victim) in [
            (team::CLASS_D, role::CLASS_D),
            (team::SCIENTISTS, role::SCIENTIST),
        ] {
            assert_eq!(human_kill_reward(faction, victim, true), Some((4.0, 2.0)));
            assert_eq!(human_kill_reward(faction, victim, false), None);
        }
        assert_eq!(
            human_kill_reward(team::SCPS, role::SCP_173, false),
            Some((10.0, 15.0))
        );
        assert_eq!(
            human_kill_reward(team::SCPS, role::SCP_049_2, false),
            Some((5.0, 0.0))
        );
    }
}

/// `FactionInfluenceManager.Objectives` initialization order in game version 14.2.9.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum ObjectiveIndex {
    HumanKill = 0,
    Escape = 1,
    Generator = 2,
    ScpItemPickup = 3,
    HumanDamage = 4,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubFootprint {
    pub nickname: String,
    pub role: i8,
}

impl HubFootprint {
    pub fn new(nickname: impl Into<String>, role: i8) -> Self {
        Self {
            nickname: nickname.into(),
            role,
        }
    }

    fn write(&self, w: &mut NetworkWriter) {
        w.write_string(Some(&self.nickname)).write_i8(self.role);
    }
}

/// Encodes one `ObjectiveCompletionMessage` payload. Reward effects remain owned by `Waves`.
#[derive(Clone, Debug, PartialEq)]
pub enum Completion {
    Kill {
        actor: HubFootprint,
        victim: HubFootprint,
        influence: f32,
        time: f32,
    },
    Escape {
        actor: HubFootprint,
        influence: f32,
        time: f32,
    },
    Generator {
        actor: HubFootprint,
        influence: f32,
        time: f32,
    },
    ScpItemPickup {
        actor: HubFootprint,
        item_type: u8,
        influence: f32,
        time: f32,
    },
    Damage {
        actor: HubFootprint,
        victim: HubFootprint,
        influence: f32,
        time: f32,
    },
}

impl Completion {
    pub fn packet(&self) -> Vec<u8> {
        let (index, actor, influence, time) = match self {
            Self::Kill {
                actor,
                influence,
                time,
                ..
            } => (ObjectiveIndex::HumanKill, actor, *influence, *time),
            Self::Escape {
                actor,
                influence,
                time,
            } => (ObjectiveIndex::Escape, actor, *influence, *time),
            Self::Generator {
                actor,
                influence,
                time,
            } => (ObjectiveIndex::Generator, actor, *influence, *time),
            Self::ScpItemPickup {
                actor,
                influence,
                time,
                ..
            } => (ObjectiveIndex::ScpItemPickup, actor, *influence, *time),
            Self::Damage {
                actor,
                influence,
                time,
                ..
            } => (ObjectiveIndex::HumanDamage, actor, *influence, *time),
        };
        let mut w = NetworkWriter::new();
        w.write_i32(index as i32)
            .write_f32(influence)
            .write_f32(time);
        actor.write(&mut w);
        match self {
            Self::Kill { victim, .. } | Self::Damage { victim, .. } => victim.write(&mut w),
            Self::ScpItemPickup { item_type, .. } => {
                w.write_u8(*item_type);
            }
            Self::Escape { .. } | Self::Generator { .. } => {}
        }
        pack(message_id(COMPLETION_MESSAGE), w.as_bytes())
    }
}
