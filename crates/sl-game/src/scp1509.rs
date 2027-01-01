//! SCP-1509 "Blade of Rebirth" (`Scp1509Item`, `MeleeAutoSync`, `IHumeShieldProvider`,
//! `Scp1509DamageHandler`, spectator resurrection, and `Scp1509Resurrected` status effect).
//!
//! The melee swing is the shared `MeleeAutoSync.ServerAttack` sphere (default 1.5 offset /
//! radius); the primary target takes full `MeleeDamage`, every other detected target half.
//! A kill with the blade resurrects an eligible spectator as the victim's faction role
//! (`Scp1509RespawnCriteria*`) on the 30 s `ReviveCooldown`, granting the `Scp1509Resurrected`
//! effect (75 HP / 25 AHP) and filling the owner's Hume Shield.

use std::collections::HashMap;

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};

use crate::firearms::types::{field, float};
use crate::firearms::{AddReason, Effect, To};
use crate::hume_shield::HumeProvider;
use crate::melee::{MeleeAttackPacket, TolerantCooldown};
use crate::roles::{role, team};

/// `Scp1509MessageType`.
pub mod msg {
    pub const HOLSTERED: u8 = 0;
    pub const ATTACK_TRIGGERED: u8 = 1;
    pub const ATTACK_PERFORMED_HIT_WALL: u8 = 2;
    pub const ATTACK_PERFORMED_HIT_FLESH: u8 = 3;
    pub const ATTACK_PERFORMED_HIT_MISSED: u8 = 4;
    pub const SPAWN_RESURRECT_PARTICLES: u8 = 5;
    pub const ATTACK_PERFORMED: u8 = 6;
    pub const INSPECT: u8 = 7;
    pub const CAN_RESURRECT: u8 = 8;
    pub const CAN_NOT_RESURRECT: u8 = 9;
    pub const KILLED_PLAYER: u8 = 10;
    pub const NEW_PLAYER_FULL_RESYNC: u8 = 11;
}

/// `TolerantAbilityCooldown`'s default tolerance.
const ATTACK_TOLERANCE: f64 = 0.2;

/// The owner viewmodel predicts an attack sound before the server result.
/// Avoid a second world confirmation clip for the owner by default; the
/// other recipients and hitmarker retain their normal feedback. The previous
/// routing remains available with SLRUSTED_SCP1509_OWNER_AUDIO_QA=0 for A/B.
/// Local prediction can still choose a different clip when it disagrees.
fn qa_owner_audio_disabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("SLRUSTED_SCP1509_OWNER_AUDIO_QA").as_deref() != Ok("0")
    })
}

/// `Scp1509Item.RevivedPlayerMaxHP` / `RevivedPlayerMaxAHP`.
pub const REVIVED_MAX_HP: f32 = 100.0;
pub const REVIVED_MAX_AHP: f32 = 25.0;
/// `Scp1509Item.Weight`.
pub const WEIGHT_KG: f32 = 1.7;
/// `Scp1509Resurrected.DamageImmunityTime`: measured from the effect being enabled.
pub const DAMAGE_IMMUNITY_TIME: f64 = 3.0;

#[derive(Clone, Debug)]
pub struct Scp1509Template {
    pub melee_damage: f32,
    /// PB2 Scp1509Item._secondaryTargetDamage (20, including breakable glass).
    pub secondary_target_damage: f32,
    pub melee_delay: f32,
    pub melee_cooldown: f32,
    pub shield_regen: f32,
    pub shield_decay: f32,
    pub shield_pause: f32,
    pub unequip_decay_delay: f32,
    pub revive_cooldown: f64,
    pub equipped_hs: f32,
    pub revived_blur_time: f32,
    pub revived_aoe_bonus_ahp: f32,
    pub revived_aoe_distance: f32,
}

impl Scp1509Template {
    pub fn parse(item: &serde_json::Value) -> Option<Self> {
        let f = &item["fields"];
        let melee_damage = float(field(f, "MeleeDamage"))?;
        Some(Self {
            melee_damage,
            // Older data did not serialize this separately.
            secondary_target_damage: float(field(f, "_secondaryTargetDamage"))
                .unwrap_or(melee_damage / 2.0),
            melee_delay: float(field(f, "_meleeDelay"))?,
            melee_cooldown: float(field(f, "_meleeCooldown"))?,
            shield_regen: float(field(f, "ShieldRegenRate"))?,
            shield_decay: float(field(f, "ShieldDecayRate"))?,
            shield_pause: float(field(f, "ShieldOnDamagePause"))?,
            unequip_decay_delay: float(field(f, "UnequipDecayDelay"))?,
            revive_cooldown: field(f, "ReviveCooldown").as_f64()?,
            equipped_hs: float(field(f, "EquippedHS"))?,
            revived_blur_time: float(field(f, "RevivedPlayerBlurTime"))?,
            revived_aoe_bonus_ahp: float(field(f, "RevivedPlayerAOEBonusAHP"))?,
            revived_aoe_distance: float(field(f, "RevivedPlayerAOEBonusAHPDistance"))?,
        })
    }

    /// `IHumeShieldProvider` while equipped (`HsMax = EquippedHS - AHP`).
    pub fn hume_provider(&self) -> HumeProvider {
        HumeProvider {
            max_shield: self.equipped_hs,
            regen_rate: self.shield_regen,
            decay_rate: self.shield_decay,
            on_damage_pause: self.shield_pause,
            unequip_decay_delay: self.unequip_decay_delay,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Instance {
    pub equipped: bool,
    /// `NextResurrectTime`: the earliest time a kill may resurrect again.
    pub next_resurrect_time: f64,
    /// `_lastCanResurrect` / `ResurrectStatuses[serial]`.
    pub can_resurrect: bool,
    /// `_attackTriggered`.
    attack_triggered: bool,
    /// `_serverAttackCooldown`.
    attack_cooldown: TolerantCooldown,
    /// The last swing's claimed attack, applied by the session's hitreg.
    pub pending_attack: Option<MeleeAttackPacket>,
    /// `RevivedPlayers`: everyone this blade has resurrected (for the AOE AHP bonus).
    pub revived_players: Vec<sl_net::ConnectionId>,
}

impl Default for Instance {
    fn default() -> Self {
        Self {
            equipped: false,
            next_resurrect_time: 0.0,
            can_resurrect: false,
            attack_triggered: false,
            attack_cooldown: TolerantCooldown::default(),
            pending_attack: None,
            revived_players: Vec::new(),
        }
    }
}

/// What the session must do after an SCP-1509 tick.
#[derive(Clone, Debug)]
pub enum Scp1509Event {
    /// `Scp1509ServerAttack`: run the melee hitreg for the claimed swing.
    Attack { serial: u16 },
}

#[derive(Clone, Debug, Default)]
pub struct Scp1509s {
    pub template: Option<Scp1509Template>,
    pub instances: HashMap<u16, Instance>,
    /// `Scp1509RespawnEligibility._ineligibleForRoundPlayers`: victims and resurrected
    /// players cannot be resurrected again this round.
    ineligible: std::collections::HashSet<sl_net::ConnectionId>,
    /// `_previousRole`: the role a player held before spectating (faction preference).
    previous_role: HashMap<sl_net::ConnectionId, i8>,
}

impl Scp1509s {
    pub fn new(template: Option<Scp1509Template>) -> Self {
        Self {
            template,
            instances: HashMap::new(),
            ineligible: std::collections::HashSet::new(),
            previous_role: HashMap::new(),
        }
    }

    pub fn get(&self, serial: u16) -> Option<&Instance> {
        self.instances.get(&serial)
    }

    pub fn get_mut(&mut self, serial: u16) -> Option<&mut Instance> {
        self.instances.get_mut(&serial)
    }

    /// `Scp1509Item.AllowHolster`: always true.
    pub fn allow_holster(&self, _serial: u16) -> bool {
        true
    }

    pub fn hume_provider(&self, serial: u16) -> Option<HumeProvider> {
        let tmpl = self.template.as_ref()?;
        self.instances
            .get(&serial)
            .filter(|i| i.equipped)
            .map(|_| tmpl.hume_provider())
    }

    fn rpc(serial: u16, header: u8, extra: impl FnOnce(&mut NetworkWriter)) -> Effect {
        Self::rpc_to(serial, header, To::All, extra)
    }

    fn rpc_to(
        serial: u16,
        header: u8,
        to: To,
        extra: impl FnOnce(&mut NetworkWriter),
    ) -> Effect {
        let mut w = NetworkWriter::new();
        w.write_u8(header);
        extra(&mut w);
        Effect::SerialRpc {
            serial,
            item_type: crate::inventory::item::SCP1509,
            to,
            payload: w.into_bytes(),
        }
    }

    /// The `KilledPlayer` RPC (sent on every SCP-1509 kill, before the resurrect decision).
    pub fn kill_rpc(serial: u16) -> Effect {
        Self::rpc(serial, msg::KILLED_PLAYER, |_| {})
    }

    /// `OnPlayerAdded`: NewPlayerFullResync with every serial's resurrect status.
    pub fn new_player_sync(&self) -> Vec<(u16, i32, Vec<u8>)> {
        let mut w = NetworkWriter::new();
        w.write_u8(msg::NEW_PLAYER_FULL_RESYNC);
        let mut serials: Vec<u16> = self.instances.keys().copied().collect();
        serials.sort_unstable();
        for serial in serials {
            w.write_u16(serial)
                .write_bool(self.instances[&serial].can_resurrect);
        }
        vec![(0, crate::inventory::item::SCP1509, w.into_bytes())]
    }

    pub fn on_added(&mut self, serial: u16, _reason: AddReason) -> Vec<Effect> {
        self.instances.entry(serial).or_default();
        Vec::new()
    }

    pub fn destroy_serial(&mut self, serial: u16) {
        self.instances.remove(&serial);
    }

    pub fn on_equipped(&mut self, serial: u16, _now: f64) -> Vec<Effect> {
        let inst = self.instances.entry(serial).or_default();
        inst.equipped = true;
        Vec::new()
    }

    /// `OnHolstered`: reset the attack, send Holstered (the Hume session decays via the provider).
    pub fn on_holstered(&mut self, serial: u16) -> Vec<Effect> {
        let mut out = Vec::new();
        if let Some(inst) = self.instances.get_mut(&serial) {
            inst.equipped = false;
            inst.attack_triggered = false;
            out.push(Self::rpc(serial, msg::HOLSTERED, |_| {}));
        }
        out
    }

    /// `ServerProcessCmd`: AttackTriggered / AttackPerformed / Inspect.
    pub fn on_command(
        &mut self,
        serial: u16,
        payload: &[u8],
        now: f64,
    ) -> Result<Vec<Effect>, ReadError> {
        let mut out = Vec::new();
        let Some(tmpl) = self.template.clone() else {
            return Ok(out);
        };
        let mut r = NetworkReader::new(payload);
        let header = r.read_u8()?;
        let Some(inst) = self.instances.get_mut(&serial) else {
            return Ok(out);
        };
        if !inst.equipped {
            return Ok(out);
        }
        match header {
            msg::ATTACK_TRIGGERED => {
                if !inst.attack_cooldown.is_ready(now, ATTACK_TOLERANCE) {
                    return Ok(out);
                }
                inst.attack_triggered = true;
                inst.attack_cooldown
                    .trigger_tolerant(now, f64::from(tmpl.melee_cooldown));
                out.push(Self::rpc(serial, msg::ATTACK_TRIGGERED, |_| {}));
            }
            msg::ATTACK_PERFORMED => {
                let packet = MeleeAttackPacket::read(&mut r)?;
                if r.remaining() != 0 {
                    return Err(ReadError::InvalidData("trailing scp1509 attack"));
                }
                if inst.attack_triggered {
                    inst.attack_triggered = false;
                    inst.pending_attack = Some(packet);
                }
            }
            msg::INSPECT => {
                if r.remaining() != 0 {
                    return Err(ReadError::InvalidData("trailing scp1509 inspect"));
                }
                out.push(Self::rpc(serial, msg::INSPECT, |_| {}));
            }
            _ => return Ok(out),
        }
        Ok(out)
    }

    /// `EquipUpdate`: queue the claimed swing for the session's hitreg.
    pub fn update(&mut self, serial: u16) -> Vec<Scp1509Event> {
        let mut events = Vec::new();
        if let Some(inst) = self.instances.get(&serial)
            && inst.pending_attack.is_some()
        {
            events.push(Scp1509Event::Attack { serial });
        }
        events
    }

    /// `Scp1509ServerAttack` after the hitreg: the HitFlesh/HitWall/HitMissed RPC.
    pub fn finish_attack(
        &mut self,
        serial: u16,
        hit_player: bool,
        hit_wall: bool,
        out: &mut Vec<Effect>,
    ) {
        self.finish_attack_with_feedback(serial, hit_player, hit_wall, hit_player, out);
    }

    pub(crate) fn finish_attack_with_feedback(
        &mut self,
        serial: u16,
        hit_player: bool,
        hit_wall: bool,
        play_audio: bool,
        out: &mut Vec<Effect>,
    ) {
        if let Some(inst) = self.instances.get_mut(&serial) {
            inst.pending_attack = None;
        }
        let header = if hit_player {
            msg::ATTACK_PERFORMED_HIT_FLESH
        } else if hit_wall {
            msg::ATTACK_PERFORMED_HIT_WALL
        } else {
            msg::ATTACK_PERFORMED_HIT_MISSED
        };
        Self::route_attack_feedback(
            serial, header, hit_player && play_audio, qa_owner_audio_disabled(), out,
        );
    }

    fn route_attack_feedback(
        serial: u16,
        header: u8,
        play_audio: bool,
        owner_audio_qa: bool,
        out: &mut Vec<Effect>,
    ) {
        // Only a true Flesh world-confirmation is split. Each recipient still
        // receives exactly one identical result kind with its own audio bool.
        // The trigger, hitmarker, damage, and all other item RPCs are unchanged.
        if owner_audio_qa && header == msg::ATTACK_PERFORMED_HIT_FLESH && play_audio {
            out.push(Self::rpc_to(serial, header, To::Owner, |w| {
                w.write_bool(false);
            }));
            out.push(Self::rpc_to(serial, header, To::AllButOwner, |w| {
                w.write_bool(true);
            }));
        } else {
            out.push(Self::rpc(serial, header, |w| {
                w.write_bool(play_audio);
            }));
        }
    }

    /// `AlwaysUpdate`: broadcast a changed CanResurrect status.
    pub fn set_can_resurrect(&mut self, serial: u16, can: bool, out: &mut Vec<Effect>) {
        if let Some(inst) = self.instances.get_mut(&serial)
            && inst.can_resurrect != can
        {
            inst.can_resurrect = can;
            out.push(Self::rpc(
                serial,
                if can {
                    msg::CAN_RESURRECT
                } else {
                    msg::CAN_NOT_RESURRECT
                },
                |_| {},
            ));
        }
    }

    /// `Scp1509RespawnEligibility.OnServerRoleSet`: remember the role before spectating.
    pub fn record_role(&mut self, conn: sl_net::ConnectionId, r: i8) {
        self.previous_role.insert(conn, r);
    }

    /// `Scp1509RespawnEligibility.OnServer1509Kill`: the victim is ineligible this round.
    pub fn mark_ineligible(&mut self, conn: sl_net::ConnectionId) {
        self.ineligible.insert(conn);
    }

    pub fn is_eligible(&self, conn: sl_net::ConnectionId) -> bool {
        !self.ineligible.contains(&conn)
    }

    /// `GetEligibleSpectator`: the longest-spectating eligible player, preferring one whose
    /// previous role matches the respawn role or its team. `candidates` are ready spectators
    /// with their spectator active time; returns the chosen connection.
    pub fn pick_spectator(
        &mut self,
        respawn_role: i8,
        respawn_team: u8,
        candidates: &[(sl_net::ConnectionId, f64)],
    ) -> Option<sl_net::ConnectionId> {
        let mut eligible: Vec<(sl_net::ConnectionId, f64)> = candidates
            .iter()
            .copied()
            .filter(|(c, _)| self.is_eligible(*c))
            .collect();
        // Longest active time first.
        eligible.sort_by(|a, b| b.1.total_cmp(&a.1));
        let preferred = eligible.iter().find(|(c, _)| {
            self.previous_role.get(c).is_some_and(|&prev| {
                prev == respawn_role || crate::roles::team_of(prev) == respawn_team
            })
        });
        let chosen = preferred.or(eligible.first()).map(|(c, _)| *c)?;
        self.ineligible.insert(chosen);
        Some(chosen)
    }

    /// `ServerProcessKill`: the KilledPlayer RPC and the resurrect cooldown bookkeeping.
    /// Returns the respawn role to resurrect as, if the cooldown allows and a role applies.
    pub fn on_kill(
        &mut self,
        serial: u16,
        killer_role: i8,
        victim_role: i8,
        victim_team: u8,
        now: f64,
        out: &mut Vec<Effect>,
    ) -> Option<i8> {
        out.push(Self::rpc(serial, msg::KILLED_PLAYER, |_| {}));
        let inst = self.instances.get_mut(&serial)?;
        if inst.next_resurrect_time > now {
            return None;
        }
        let tmpl = self.template.as_ref()?;
        let respawn = respawn_role_for(killer_role, victim_role, victim_team);
        if respawn == role::NONE {
            return None;
        }
        inst.next_resurrect_time = now + tmpl.revive_cooldown;
        Some(respawn)
    }
}

/// `Scp1509RespawnCriteriaManager.ServerGetRespawnRole`: the first criterion whose KillerRoles
/// contains the killer. The ClassD/Scientist criteria depend on the round's starting counts,
/// which the session supplies through `respawn_role_with_counts`.
pub fn respawn_role_for(killer_role: i8, victim_role: i8, victim_team: u8) -> i8 {
    // The non-count criteria (NTF, CI, Tutorial) and the skippable-role check.
    if is_skippable_victim(victim_role, victim_team) {
        return role::NONE;
    }
    match killer_role {
        role::NTF_CAPTAIN
        | role::NTF_PRIVATE
        | role::NTF_SERGEANT
        | role::NTF_SPECIALIST
        | role::FACILITY_GUARD => role::NTF_PRIVATE,
        role::CHAOS_CONSCRIPT
        | role::CHAOS_MARAUDER
        | role::CHAOS_REPRESSOR
        | role::CHAOS_RIFLEMAN => role::CHAOS_CONSCRIPT,
        role::TUTORIAL => role::TUTORIAL,
        // ClassD and Scientist need the round counts; the session resolves them.
        role::CLASS_D | role::SCIENTIST => role::NONE,
        _ => role::NONE,
    }
}

/// `Scp1509RespawnCriteriaBase.IsSkippableRole`: SCPs except SCP-049-2 and SCP-939.
fn is_skippable_victim(victim_role: i8, victim_team: u8) -> bool {
    victim_team == team::SCPS && victim_role != role::SCP_049_2 && victim_role != role::SCP_939
}

/// The ClassD/Scientist criteria with the round's starting and escaped counts
/// (`RoundSummary.classlistStart` + `EscapedClassD`/`EscapedScientists` + `CountRole`).
#[allow(clippy::too_many_arguments)]
pub fn respawn_role_with_counts(
    killer_role: i8,
    victim_role: i8,
    victim_team: u8,
    start_class_ds: i32,
    start_scientists: i32,
    escaped_class_ds: i32,
    escaped_scientists: i32,
    living_class_ds: i32,
    living_scientists: i32,
) -> i8 {
    if is_skippable_victim(victim_role, victim_team) {
        return role::NONE;
    }
    match killer_role {
        role::CLASS_D => {
            if escaped_class_ds + living_class_ds < start_class_ds {
                role::CLASS_D
            } else {
                role::CHAOS_CONSCRIPT
            }
        }
        role::SCIENTIST => {
            if escaped_scientists + living_scientists < start_scientists {
                role::SCIENTIST
            } else {
                role::FACILITY_GUARD
            }
        }
        _ => respawn_role_for(killer_role, victim_role, victim_team),
    }
}

#[cfg(test)]
mod owner_audio_qa_tests {
    use super::*;

    fn routed(header: u8, audio: bool, qa: bool) -> Vec<(To, Vec<u8>)> {
        let mut out = Vec::new();
        Scp1509s::route_attack_feedback(41, header, audio, qa, &mut out);
        out.into_iter()
            .map(|event| match event {
                Effect::SerialRpc {
                    serial, item_type, to, payload,
                } => {
                    assert_eq!(serial, 41);
                    assert_eq!(item_type, crate::inventory::item::SCP1509);
                    (to, payload)
                }
                _ => panic!("unexpected feedback event"),
            })
            .collect()
    }

    #[test]
    fn owner_audio_qa_splits_only_the_confirmed_flesh_bool() {
        let flesh = msg::ATTACK_PERFORMED_HIT_FLESH;
        assert_eq!(routed(flesh, true, false), vec![(To::All, vec![flesh, 1])]);
        assert_eq!(
            routed(flesh, true, true),
            vec![(To::Owner, vec![flesh, 0]), (To::AllButOwner, vec![flesh, 1])]
        );
        for header in [flesh, msg::ATTACK_PERFORMED_HIT_WALL, msg::ATTACK_PERFORMED_HIT_MISSED] {
            assert_eq!(routed(header, false, false), routed(header, false, true));
            assert_eq!(routed(header, false, true), vec![(To::All, vec![header, 0])]);
        }
    }
}
