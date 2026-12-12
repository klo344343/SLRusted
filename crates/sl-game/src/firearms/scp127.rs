//! SCP-127 "The Living Gun" (`GunSCP127`, `Scp127ActionModule`, `Scp127MagazineModule`,
//! `Scp127TierManagerModule`, `Scp127HumeModule`, `Scp127Hitscan`,
//! `CustomReasonFirearmDamageHandler`).
//!
//! The action is the automatic one with tier-scaled fire rates; the magazine regenerates
//! bullets per tier (2/3/5 per second after a 5/3/1 s post-fire pause) and grants kill and
//! rank-up bonuses. Experience comes from damage dealt (halved against Hume Shield and
//! zombies), kills (+150) and a passive 2/s while held; tiers at 1000 and 2500 damage
//! raise the fire rate, damage, penetration, accuracy and the Hume Shield ceiling.

use std::collections::HashMap;

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};

use crate::hume_shield::HumeProvider;
use crate::motor::MobilityModifiers;

use super::attachments::{AttachmentTable, param};
use super::audio_penalty;
use super::automatic;
use super::inaccuracy;
use super::scp127_voice;
use super::types::{
    AddReason, AmmoBank, DropAction, Effect, OwnerContext, RawFirearm, To, field, float, sub,
};

/// `Scp127Tier`.
pub mod tier {
    pub const TIER1: u8 = 0;
    pub const TIER2: u8 = 1;
    pub const TIER3: u8 = 2;
}

/// `Scp127TierManagerModule`: damage-to-Hume and zombie multipliers.
const DAMAGE_TO_HUME_EXP: f32 = 0.5;
const LOW_REWARD_ROLE_EXP: f32 = 0.5;

/// Per-tier stats (`Scp127Hitscan._statPairs`, `Scp127ActionModule._fireRates`,
/// `Scp127MagazineModule._regenerationPerTier`, `Scp127HumeModule._maxPerTier`).
#[derive(Clone, Copy, Debug)]
struct TierStats {
    damage: f32,
    penetration: f32,
    inaccuracy: f32,
    fire_rate: f32,
    bullets_per_second: f32,
    post_fire_delay: f32,
    max_shield: f32,
}

#[derive(Clone, Debug)]
pub struct Template {
    pub action: u8,
    pub reloader: u8,
    pub tier_manager: u8,
    pub ammo_type: i32,
    pub damage: f32,
    pub penetration: f32,
    pub full_damage_distance: f32,
    pub falloff_distance: f32,
    pub inaccuracy: f32,
    /// The shared automatic action (draw/reload clips, chamber cycling).
    pub automatic: automatic::Template,
    capacity: i32,
    tiers: [TierStats; 3],
    /// `Scp127TierManagerModule.Thresholds`: (tier, required damage).
    thresholds: Vec<(u8, f32)>,
    kill_bonus_exp: f32,
    passive_exp: f32,
    passive_interval: f32,
    kill_bonus_ammo: i32,
    rank_up_bonus_ammo: i32,
    shield_regen: f32,
    shield_decay: f32,
    shield_pause: f32,
    unequip_decay_delay: f32,
    /// `Scp127VoiceLineManagerModule` and the nine voice triggers.
    pub(crate) voice: scp127_voice::Template,
}

impl Template {
    pub(crate) fn parse(
        _item_type: i32,
        raw: &RawFirearm,
        _item_fields: &serde_json::Value,
    ) -> Option<Self> {
        let action = raw.subcomponent_index(".Scp127ActionModule")?;
        let reloader = raw.subcomponent_index(".AnimationTriggerReloaderModule")?;
        let magazine = raw.subcomponent_index(".Scp127MagazineModule")?;
        let tier_manager = raw.subcomponent_index(".Scp127TierManagerModule")?;
        let hume = raw.subcomponent_index(".Scp127HumeModule")?;
        let hitreg = raw.subcomponent_index(".Scp127Hitscan")?;
        let a = &raw.subcomponents[action].fields;
        let m = &raw.subcomponents[magazine].fields;
        let t = &raw.subcomponents[tier_manager].fields;
        let hs = &raw.subcomponents[hume].fields;
        let h = &raw.subcomponents[hitreg].fields;
        let automatic = automatic::Template::parse_with(
            raw,
            action,
            magazine,
            reloader,
            hitreg,
            ".Scp127Hitscan",
        )?;
        let base = TierStats {
            damage: float(field(h, "BaseDamage"))?,
            penetration: float(field(h, "BasePenetration"))?,
            inaccuracy: float(field(h, "BaseBulletInaccuracy"))?,
            fire_rate: float(field(a, "BaseFireRate"))?,
            bullets_per_second: 0.0,
            post_fire_delay: 0.0,
            max_shield: 0.0,
        };
        let mut tiers = [base; 3];
        for pair in h["_statPairs"].as_array()? {
            let idx = pair["Tier"].as_u64()? as usize;
            if idx < 3 {
                tiers[idx].damage = float(&pair["Damage"])?;
                tiers[idx].penetration = float(&pair["Penetration"])?;
                tiers[idx].inaccuracy = float(&pair["BulletAccuracy"])?;
            }
        }
        for pair in a["_fireRates"].as_array()? {
            let idx = pair["Tier"].as_u64()? as usize;
            if idx < 3 {
                tiers[idx].fire_rate = float(&pair["FireRate"])?;
            }
        }
        for pair in m["_regenerationPerTier"].as_array()? {
            let idx = pair["Tier"].as_u64()? as usize;
            if idx < 3 {
                tiers[idx].bullets_per_second = float(&pair["BulletsPerSecond"])?;
                tiers[idx].post_fire_delay = float(&pair["PostFireDelay"])?;
            }
        }
        for pair in hs["_maxPerTier"].as_array()? {
            let idx = pair["Tier"].as_u64()? as usize;
            if idx < 3 {
                tiers[idx].max_shield = float(&pair["MaxShield"])?;
            }
        }
        let thresholds = t["<Thresholds>k__BackingField"]
            .as_array()?
            .iter()
            .filter_map(|v| Some((v["Tier"].as_u64()? as u8, float(&v["RequiredDamage"])?)))
            .collect();
        let voice = scp127_voice::Template::parse(raw)?;
        Some(Self {
            action: action as u8,
            reloader: reloader as u8,
            tier_manager: tier_manager as u8,
            ammo_type: m["_ammoType"].as_i64().unwrap_or(-1) as i32,
            damage: base.damage,
            penetration: base.penetration,
            full_damage_distance: float(field(h, "FullDamageDistance"))?,
            falloff_distance: float(field(h, "DamageFalloffDistance"))?,
            inaccuracy: base.inaccuracy,
            automatic,
            capacity: m["_defaultCapacity"].as_i64()? as i32,
            tiers,
            thresholds,
            kill_bonus_exp: float(field(t, "KillBonus"))?,
            passive_exp: float(field(t, "PassiveExpAmount"))?,
            passive_interval: float(field(t, "PassiveExpInterval"))?,
            kill_bonus_ammo: field(m, "KillBonus").as_i64()? as i32,
            rank_up_bonus_ammo: field(m, "RankUpBonus").as_i64()? as i32,
            shield_regen: float(field(hs, "ShieldRegenRate"))?,
            shield_decay: float(field(hs, "ShieldDecayRate"))?,
            shield_pause: float(field(hs, "ShieldOnDamagePause"))?,
            unequip_decay_delay: float(field(hs, "UnequipDecayDelay"))?,
            voice,
        })
    }

    pub fn ammo_max(&self, table: &AttachmentTable, code: u32) -> i32 {
        self.capacity + table.value(code, param::MAGAZINE_CAPACITY_MODIFIER, 0) as i32
    }

    fn tier_for_exp(&self, exp: f32) -> u8 {
        let mut tier = tier::TIER1;
        for &(t, required) in &self.thresholds {
            if required <= exp && t >= tier {
                tier = t;
            }
        }
        tier
    }

    fn exp_for_tier(&self, tier: u8) -> f32 {
        self.thresholds
            .iter()
            .find(|(t, _)| *t == tier)
            .map_or(0.0, |(_, e)| *e)
    }

    fn progress(&self, tier: u8, exp: f32) -> f32 {
        let cur = self.exp_for_tier(tier);
        let next = self.exp_for_tier(tier + 1);
        if next != 0.0 {
            crate::motor::inverse_lerp(cur, next, exp)
        } else {
            0.0
        }
    }

    fn stats(&self, tier: u8) -> &TierStats {
        &self.tiers[tier as usize % 3]
    }

    pub(crate) fn stats_rpc(&self, serial: u16, net_id: u32, tier: u8, progress: f32) -> Effect {
        let mut w = NetworkWriter::new();
        sub(&mut w, self.tier_manager, 0);
        w.write_u16(serial)
            .write_u32(net_id)
            .write_u8(tier)
            .write_u8((progress * 255.0).floor().clamp(0.0, 255.0) as u8);
        Effect::Rpc {
            to: To::All,
            payload: w.into_bytes(),
        }
    }
}

/// Per-owner experience (`Scp127TierManagerModule.InstanceRecord.OwnerStats`).
#[derive(Clone, Copy, Debug, Default)]
struct OwnerStats {
    exp: f32,
    tier: u8,
}

#[derive(Clone, Debug)]
pub struct State {
    /// The automatic action state (magazine, chamber, draw/reload jobs).
    pub automatic: automatic::State,
    /// Experience by owner net id.
    owners: HashMap<u32, OwnerStats>,
    /// The current owner's net id (0 while on the ground).
    owner: u32,
    /// `Scp127MagazineModule._remainingRegenPause` / `_regenProgress`.
    regen_pause: f32,
    regen_progress: f32,
    /// `DropTimes`: when the pickup may resume regeneration.
    drop_resume_at: f64,
    /// `Scp127TierManagerModule._remainingInterval`.
    passive_remaining: f32,
    last_update: Option<f64>,
    /// SCP-127 voice manager and trigger state.
    voice: scp127_voice::State,
}

impl State {
    #[allow(clippy::too_many_arguments)]
    pub fn new_added(
        tmpl: &Template,
        table: &AttachmentTable,
        serial: u16,
        item_type: i32,
        code: u32,
        reason: AddReason,
        bank: &mut dyn AmmoBank,
        out: &mut Vec<Effect>,
    ) -> Self {
        let automatic = automatic::State::new_added(
            &tmpl.automatic,
            table,
            serial,
            item_type,
            code,
            reason,
            bank,
            out,
        );
        Self {
            automatic,
            owners: HashMap::new(),
            owner: 0,
            regen_pause: 0.0,
            regen_progress: 0.0,
            drop_resume_at: 0.0,
            passive_remaining: tmpl.passive_interval,
            last_update: None,
            voice: scp127_voice::State::default(),
        }
    }

    fn stats(&self) -> OwnerStats {
        self.owners.get(&self.owner).copied().unwrap_or_default()
    }

    fn tier(&self) -> u8 {
        self.stats().tier
    }

    pub fn magazine_ammo(&self) -> i32 {
        self.automatic.magazine_ammo()
    }

    pub fn chambered(&self) -> i32 {
        self.automatic.chambered()
    }

    pub fn cocked(&self) -> bool {
        self.automatic.cocked()
    }

    pub fn busy(&self) -> bool {
        self.automatic.busy()
    }

    pub fn allow_holster(&self, _tmpl: &Template) -> bool {
        true
    }

    pub fn on_before_drop(&self, _tmpl: &Template) -> DropAction {
        DropAction::SpawnPickup
    }

    pub fn extra_mobility(&self, _tmpl: &Template) -> MobilityModifiers {
        MobilityModifiers::default()
    }

    /// `Scp127HumeModule`: the tier's shield ceiling while equipped.
    pub fn hume_provider(&self, tmpl: &Template) -> Option<HumeProvider> {
        Some(HumeProvider {
            max_shield: tmpl.stats(self.tier()).max_shield,
            regen_rate: tmpl.shield_regen,
            decay_rate: tmpl.shield_decay,
            on_damage_pause: tmpl.shield_pause,
            unequip_decay_delay: tmpl.unequip_decay_delay,
        })
    }

    pub fn resync(&self, tmpl: &Template, serial: u16, out: &mut Vec<Effect>) {
        self.automatic.resync(&tmpl.automatic, serial, out);
        let stats = self.stats();
        out.push(tmpl.stats_rpc(
            serial,
            self.owner,
            stats.tier,
            tmpl.progress(stats.tier, stats.exp),
        ));
    }

    pub fn new_player_sync_batch(
        tmpl: &Template,
        item_type: i32,
        list: &[(u16, &Self)],
        out: &mut Vec<(u16, i32, Vec<u8>)>,
    ) {
        let autos: Vec<(u16, &automatic::State)> =
            list.iter().map(|(s, st)| (*s, &st.automatic)).collect();
        automatic::State::new_player_sync_batch(&tmpl.automatic, item_type, &autos, out);
        // `Scp127TierManagerModule.ServerOnPlayerConnected`: every owned instance's stats.
        for (serial, s) in list {
            if s.owner != 0 {
                let stats = s.stats();
                let mut w = NetworkWriter::new();
                sub(&mut w, tmpl.tier_manager, 0);
                w.write_u16(*serial)
                    .write_u32(s.owner)
                    .write_u8(stats.tier)
                    .write_u8(
                        (tmpl.progress(stats.tier, stats.exp) * 255.0)
                            .floor()
                            .clamp(0.0, 255.0) as u8,
                    );
                out.push((0, item_type, w.into_bytes()));
            }
            // `Scp127VoiceLineManagerModule.ServerOnPlayerConnected` re-announces the owner.
            if let Some(Effect::Rpc { payload, .. }) = s.voice.late_join_rpc(&tmpl.voice) {
                out.push((*serial, item_type, payload));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_equipped(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        serial: u16,
        code: u32,
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.automatic
            .on_equipped(&tmpl.automatic, table, serial, code, ctx, now, out);
        self.passive_remaining = tmpl.passive_interval;
        self.last_update = Some(now);
        self.voice.on_equipped(&tmpl.voice, ctx, now, out);
    }

    pub fn on_holstered(&mut self, tmpl: &Template, serial: u16, out: &mut Vec<Effect>) {
        self.automatic.on_holstered(&tmpl.automatic, serial, out);
        self.voice.on_holstered();
    }

    /// `Scp127MagazineModule.OnRemoved`: regeneration pauses until the drop time, and the
    /// greetings trigger says goodbye with the owner's `ReferenceHub` as extra data.
    pub fn on_dropped(
        &mut self,
        tmpl: &Template,
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.drop_resume_at = now + f64::from(self.regen_pause.max(0.0));
        self.voice.on_dropped(&tmpl.voice, ctx, now, out);
        self.owner = 0;
    }

    /// `Scp127MagazineModule.OnAdded` after a pickup: offline regeneration credit.
    pub fn on_picked_up(
        &mut self,
        tmpl: &Template,
        from_locker: bool,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.voice.on_picked_up(from_locker, now);
        if self.drop_resume_at > 0.0 {
            let elapsed = (now - self.drop_resume_at) as f32;
            if elapsed < 0.0 {
                self.regen_pause = -elapsed;
            } else {
                let stats = tmpl.stats(self.tier());
                let reward = (elapsed * stats.bullets_per_second).floor() as i32;
                self.grant_ammo(tmpl, reward, out);
            }
            self.drop_resume_at = 0.0;
        }
    }

    /// Sets the owning player's identity (the tier record and voice manager follow the owner).
    pub fn set_owner(&mut self, tmpl: &Template, ctx: &OwnerContext, out: &mut Vec<Effect>) {
        self.owner = ctx.net_id;
        self.owners.entry(ctx.net_id).or_default();
        self.voice.set_owner(&tmpl.voice, ctx, out);
    }

    /// Drops one player's tier record (`Scp127TierManagerModule.OnPlayerRemoved` and
    /// `OnAnyPlayerDied`). A departing owner no longer has an instance to hold.
    pub(crate) fn forget_owner(&mut self, net_id: u32) -> bool {
        let removed = self.owners.remove(&net_id).is_some();
        if self.owner == net_id {
            self.owner = 0;
        }
        removed
    }

    /// The current owner's net id, for the stats RPC (`ServerSendStats`).
    pub fn owner_net_id(&self) -> u32 {
        self.owner
    }

    pub fn voice_late_join_rpc(&self, tmpl: &Template) -> Option<Effect> {
        self.voice.late_join_rpc(&tmpl.voice)
    }

    pub fn voice_registered_player_id(&self) -> i32 {
        self.voice.registered_player_id()
    }

    pub fn on_cassie_wave(
        &mut self,
        tmpl: &Template,
        ctx: &OwnerContext,
        faction: u8,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.voice.on_wave(&tmpl.voice, ctx, faction, now, out);
    }

    pub fn on_cassie_termination(
        &mut self,
        tmpl: &Template,
        ctx: &OwnerContext,
        role: i8,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.voice.on_termination(&tmpl.voice, ctx, role, now, out);
    }

    pub fn voice_clear_player(&mut self, net_id: u32) {
        self.voice.clear_player(net_id);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_code_changed(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        serial: u16,
        old_code: u32,
        new_code: u32,
        bank: &mut dyn AmmoBank,
        out: &mut Vec<Effect>,
    ) {
        self.automatic.on_code_changed(
            &tmpl.automatic,
            table,
            serial,
            old_code,
            new_code,
            bank,
            out,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_command(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        inacc_tmpl: &inaccuracy::Template,
        inacc_state: &mut inaccuracy::State,
        audio_tmpl: &audio_penalty::Template,
        audio_state: &mut audio_penalty::State,
        serial: u16,
        item_type: i32,
        code: u32,
        sync_id: u8,
        r: &mut NetworkReader,
        bank: &mut dyn AmmoBank,
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) -> Result<bool, ReadError> {
        // The action and reloader are the automatic ones; the tier fire rate applies
        // through `equip_update`'s cooldown scaling.
        let before = self.automatic.magazine_ammo() + self.automatic.chambered();
        let handled = self.automatic.on_command(
            &tmpl.automatic,
            table,
            inacc_tmpl,
            inacc_state,
            audio_tmpl,
            audio_state,
            serial,
            item_type,
            code,
            sync_id,
            r,
            bank,
            ctx,
            now,
            out,
        )?;
        let after = self.automatic.magazine_ammo() + self.automatic.chambered();
        for path_id in self.automatic.take_voice_events() {
            self.voice.on_animation(&tmpl.voice, ctx, path_id, now, out);
        }
        if after < before {
            // A shot went out: the post-fire regeneration pause.
            self.regen_pause = tmpl.stats(self.tier()).post_fire_delay;
            self.voice.on_fired(
                &tmpl.voice,
                ctx,
                self.automatic.chambered(),
                tmpl.ammo_max(table, code),
                now,
                out,
            );
        }
        Ok(handled)
    }

    fn grant_ammo(&mut self, tmpl: &Template, amount: i32, out: &mut Vec<Effect>) {
        // `ServerGrantRewardSafe`: up to the capacity, through the magazine module.
        let max = tmpl.capacity;
        let cur = self.automatic.magazine_ammo();
        let n = (cur + amount).min(max) - cur;
        if n > 0 {
            self.automatic.add_magazine_ammo(n);
            let _ = out;
        }
    }

    /// `ServerIncreaseExp`: damage/kill/passive experience, tier-ups grant ammo.
    fn increase_exp(
        &mut self,
        tmpl: &Template,
        serial: u16,
        ctx: &OwnerContext,
        amount: f32,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        let stats = self.owners.entry(self.owner).or_default();
        let old_tier = stats.tier;
        let old_progress = (tmpl.progress(old_tier, stats.exp) * 255.0).floor() as u8;
        stats.exp += amount;
        let new_tier = tmpl.tier_for_exp(stats.exp);
        let leveled = new_tier != old_tier;
        stats.tier = new_tier;
        let progress = (tmpl.progress(new_tier, stats.exp) * 255.0).floor() as u8;
        if leveled || progress != old_progress {
            out.push(tmpl.stats_rpc(serial, self.owner, new_tier, stats.exp));
        }
        if leveled {
            self.grant_ammo(tmpl, tmpl.rank_up_bonus_ammo, out);
            self.voice.on_rank_up(&tmpl.voice, ctx, now, out);
        }
    }

    /// `Scp127TierManagerModule.OnAnyPlayerDamaged` (non-lethal award).
    #[allow(clippy::too_many_arguments)]
    pub fn on_target_damaged(
        &mut self,
        tmpl: &Template,
        serial: u16,
        attacker: &OwnerContext,
        victim_role: i8,
        health_dealt: f32,
        hume_dealt: f32,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        let mut amount = health_dealt + hume_dealt;
        if hume_dealt > 0.0 {
            amount *= DAMAGE_TO_HUME_EXP;
        }
        if victim_role == crate::roles::role::SCP_049_2 {
            amount *= LOW_REWARD_ROLE_EXP;
        }
        self.voice.on_damage();
        self.increase_exp(tmpl, serial, attacker, amount, now, out);
    }

    /// `Scp127TierManagerModule.OnAnyPlayerDied` (lethal award + kill bonus).
    pub fn on_target_killed(
        &mut self,
        tmpl: &Template,
        serial: u16,
        killer: &OwnerContext,
        victim_role: i8,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        if victim_role != crate::roles::role::SCP_049_2 {
            self.increase_exp(tmpl, serial, killer, tmpl.kill_bonus_exp, now, out);
            self.grant_ammo(tmpl, tmpl.kill_bonus_ammo, out);
            self.voice
                .on_kill(&tmpl.voice, killer, victim_role, now, out);
        }
    }

    /// `Scp127OnDieVoiceTrigger`: the owner's death line. Tier records are reset by
    /// `Firearms::scp127_on_player_died`, which also covers guns they no longer hold.
    pub fn on_owner_dying(
        &mut self,
        tmpl: &Template,
        _serial: u16,
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.voice.on_any_death(&tmpl.voice, ctx, now, out);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn equip_update(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        inacc_tmpl: &inaccuracy::Template,
        inacc_state: &mut inaccuracy::State,
        audio_tmpl: &audio_penalty::Template,
        audio_state: &mut audio_penalty::State,
        serial: u16,
        item_type: i32,
        code: u32,
        bank: &mut dyn AmmoBank,
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        let dt = self.last_update.map_or(0.0, |t| (now - t) as f32);
        self.last_update = Some(now);
        // The tier fire rate scales the automatic action's cooldown.
        let stats = tmpl.stats(self.tier());
        let mut tiered = tmpl.automatic.clone();
        tiered.fire_rate = stats.fire_rate;
        tiered.damage = stats.damage;
        tiered.penetration = stats.penetration;
        tiered.inaccuracy = stats.inaccuracy;
        let before = self.automatic.magazine_ammo() + self.automatic.chambered();
        self.automatic.equip_update(
            &tiered,
            table,
            inacc_tmpl,
            inacc_state,
            audio_tmpl,
            audio_state,
            serial,
            item_type,
            code,
            bank,
            ctx,
            now,
            out,
        );
        let after = self.automatic.magazine_ammo() + self.automatic.chambered();
        for path_id in self.automatic.take_voice_events() {
            self.voice.on_animation(&tmpl.voice, ctx, path_id, now, out);
        }
        if after < before {
            self.regen_pause = stats.post_fire_delay;
            self.voice.on_fired(
                &tmpl.voice,
                ctx,
                self.automatic.chambered(),
                tmpl.ammo_max(table, code),
                now,
                out,
            );
        }
        // `Scp127TierManagerModule.EquipUpdate`: passive experience while held.
        self.passive_remaining -= tmpl.passive_interval * dt;
        if self.passive_remaining <= 0.0 {
            self.increase_exp(tmpl, serial, ctx, tmpl.passive_exp, now, out);
            self.passive_remaining += tmpl.passive_interval;
        }
    }

    /// `Scp127MagazineModule.AlwaysUpdate`: regeneration, also while holstered or dropped.
    #[allow(clippy::too_many_arguments)]
    pub fn always_update(
        &mut self,
        tmpl: &Template,
        _table: &AttachmentTable,
        serial: u16,
        _item_type: i32,
        _code: u32,
        equipped: bool,
        ctx: &OwnerContext,
        dt: f32,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.voice
            .always_update(&tmpl.voice, ctx, equipped, now, out);
        if self.owner == 0 && now < self.drop_resume_at {
            return;
        }
        if self.regen_pause > 0.0 {
            self.regen_pause -= dt;
            return;
        }
        let stats = tmpl.stats(self.tier());
        self.regen_progress += dt * stats.bullets_per_second;
        while self.regen_progress >= 1.0 {
            self.regen_progress -= 1.0;
            let before = self.automatic.magazine_ammo();
            self.grant_ammo(tmpl, 1, out);
            if self.automatic.magazine_ammo() != before {
                out.push(self.automatic.magazine_sync_effect(&tmpl.automatic, serial));
            }
        }
    }
}
