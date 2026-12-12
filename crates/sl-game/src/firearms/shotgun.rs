//! 12-gauge Shotgun (`PumpActionModule`, `TubeAmmoModule` via `MagazineModule`,
//! `AnimationToggleableReloaderModule`, `BuckshotHitreg`).
//!
//! Two barrels are cocked by the pump; each trigger pull fires
//! `round(ShotsPerTriggerPull * AmmoConsumptionMultiplier)` barrels. When the hammers run
//! out and tube ammo remains, the pump is scheduled after `shotsFired * CooldownAfterShot`
//! and its animation event ejects the spent shells and chambers fresh ones. Shells load
//! one or two at a time through looping reload clips; shooting or aiming cancels the
//! reload (`ReloaderMessageHeader.Stop` from the client).

use std::collections::VecDeque;

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};

use crate::hume_shield::HumeProvider;
use crate::motor::MobilityModifiers;

use super::animator::{Job, JobKind, Op, RateParameter, Sequence};
use super::attachments::{AttachmentTable, param};
use super::audio::AudioTemplate;
use super::audio_penalty;
use super::buckshot::{Pattern, ShotSpec};
use super::inaccuracy;
use super::types::{
    AddReason, AmmoBank, Backtrack, DropAction, Effect, OwnerContext, RawFirearm, Shot, ShotKind,
    To, field, float, sub,
};

/// `PumpActionModule.RpcType`.
mod msg {
    pub const RESYNC_ONE: u8 = 0;
    pub const RESYNC_ALL: u8 = 1;
    pub const SHOOT: u8 = 2;
    pub const SCHEDULE_PUMP: u8 = 3;
}

/// `AnimatorReloaderModuleBase.ReloaderMessageHeader`.
mod reloader {
    pub const RELOAD: u8 = 0;
    pub const UNLOAD: u8 = 1;
    pub const STOP: u8 = 2;
    pub const REQUEST_REJECTED: u8 = 3;
    pub const CUSTOM: u8 = 4;
    /// `AnimationToggleableReloaderModule.RpcType`.
    pub const LOADABLE_AMMO_SYNC: u8 = 0;
    pub const STOP_ANIMATIONS: u8 = 1;
}

/// `FullAutoShotsQueue.NetworkShootRequestTimeout`.
const SHOT_TIMEOUT: f64 = 0.22;
/// `AnimationToggleableReloaderModule._postCancelLimiter` (`RateLimiter(0.7f)`).
const POST_CANCEL_LIMIT: f64 = 0.7;

#[derive(Clone, Debug)]
pub struct Template {
    pub action: u8,
    pub reloader: u8,
    pub magazine: u8,
    pub ammo_type: i32,
    pub damage: f32,
    pub penetration: f32,
    pub full_damage_distance: f32,
    pub falloff_distance: f32,
    pub inaccuracy: f32,
    barrels: i32,
    shots_per_pull: i32,
    pumping_duration: f32,
    cooldown_after_shot: f32,
    capacity: i32,
    fixed_magazine: bool,
    pattern: Pattern,
    /// (`BuckshotPatternAttachment` UniqueComponentId, its pattern).
    pattern_overrides: Vec<(i64, Pattern)>,
    /// The first-draw pump (`DBB_pickup`): Pump, then Equip + Stop.
    pickup: Sequence,
    /// The scheduled pump clip (`DBB_pump`).
    pump: Sequence,
    reload_start: Sequence,
    load_one: Sequence,
    load_two: Sequence,
    load_two_full_exit: f32,
    reload_end: Sequence,
    unload_start: Sequence,
    unload_loop: Sequence,
    unload_end: Sequence,
    audio: Option<AudioTemplate>,
    /// Registered gunshot indices by remaining chamber count (`_shotClipPerBarrelIndex`).
    shot_clips: Vec<u8>,
    dry_fire_clip: Option<u8>,
}

impl Template {
    pub(crate) fn parse(
        _item_type: i32,
        raw: &RawFirearm,
        _item_fields: &serde_json::Value,
    ) -> Option<Self> {
        let action = raw.subcomponent_index(".PumpActionModule")?;
        let reloader = raw.subcomponent_index(".AnimationToggleableReloaderModule")?;
        let magazine = raw.subcomponent_index(".MagazineModule")?;
        let hitreg = raw.subcomponent_index(".BuckshotHitreg")?;
        let a = &raw.subcomponents[action].fields;
        let m = &raw.subcomponents[magazine].fields;
        let h = &raw.subcomponents[hitreg].fields;
        let pattern = Pattern::parse(field(h, "BasePattern"))?;
        let pattern_overrides = raw
            .subcomponents
            .iter()
            .filter(|s| s.script.ends_with(".BuckshotPatternAttachment"))
            .filter_map(|s| {
                let id = field(&s.fields, "UniqueComponentId").as_i64()?;
                Some((id, Pattern::parse(field(&s.fields, "Pattern"))?))
            })
            .collect();
        // `PumpActionModule.OnInit`: the per-barrel shot clips, then the dry fire clip.
        let mut action_clips: Vec<&serde_json::Value> = Vec::new();
        if let Some(clips) = a["_shotClipPerBarrelIndex"].as_array() {
            for clip in clips {
                action_clips.push(clip);
            }
        }
        if a["_dryFireClip"].is_object() {
            action_clips.push(&a["_dryFireClip"]);
        }
        let audio = AudioTemplate::parse(raw, &action_clips, Vec::new());
        let clip_index = |v: &serde_json::Value| {
            audio
                .as_ref()
                .and_then(|t| t.by_path.get(&v["path_id"].as_i64()?).copied())
        };
        let shot_clips = a["_shotClipPerBarrelIndex"]
            .as_array()
            .map(|clips| clips.iter().filter_map(clip_index).collect())
            .unwrap_or_default();
        let dry_fire_clip = clip_index(&a["_dryFireClip"]);
        let by_name = |name: &str| {
            let mut sequence = super::animator::named_sequence(raw, name)?;
            // The first-draw pickup runs in the Handling layer, whose state speed is 1;
            // its same-named Reload-layer state is used by a different transition.
            if name != "DBB_pickup" {
                let state = raw
                    .animator
                    .as_ref()?
                    .layers
                    .iter()
                    .flat_map(|l| &l.states)
                    .find(|s| s.name.starts_with(name))?;
                if !state.speed.is_finite() || state.speed <= 0.0 {
                    return None;
                }
                sequence.length /= state.speed;
                for (time, _) in &mut sequence.events {
                    *time /= state.speed;
                }
            }
            Some(sequence)
        };
        let load_two_full_exit = raw.animator.as_ref()?.layers.iter().find_map(|layer| {
            let load_two = layer
                .states
                .iter()
                .find(|state| state.name == "DBB_loadTwo")?;
            let end = layer
                .states
                .iter()
                .find(|state| state.name == "DBB_reloadEnd")?;
            load_two
                .transitions
                .iter()
                .find(|transition| {
                    transition.destination_state == Some(end.index)
                        && transition.has_exit_time
                        && transition.conditions.iter().any(|condition| {
                            condition.param == "LoadableAmmo"
                                && condition.matches(0.0)
                                && !condition.matches(1.0)
                        })
                })
                .map(|transition| transition.exit_time)
        })?;
        Some(Self {
            action: action as u8,
            reloader: reloader as u8,
            magazine: magazine as u8,
            ammo_type: m["_ammoType"].as_i64()? as i32,
            damage: float(field(h, "BaseDamage"))?,
            penetration: float(field(h, "BasePenetration"))?,
            full_damage_distance: float(field(h, "FullDamageDistance"))?,
            falloff_distance: float(field(h, "DamageFalloffDistance"))?,
            inaccuracy: float(field(h, "BaseBulletInaccuracy"))?,
            barrels: a["_numberOfBarrels"].as_i64()? as i32,
            shots_per_pull: a["_baseShotsPerTriggerPull"].as_i64()? as i32,
            pumping_duration: float(&a["_basePumpingDuration"])?,
            cooldown_after_shot: float(&a["_baseCooldownAfterShot"])?,
            capacity: m["_defaultCapacity"].as_i64()? as i32,
            fixed_magazine: m["IsFixedMagazine"].as_i64().unwrap_or(0) != 0,
            pattern,
            pattern_overrides,
            pickup: by_name("DBB_pickup")?,
            pump: by_name("DBB_pump")?,
            reload_start: by_name("DBB_reloadStart")?,
            load_one: by_name("DBB_loadOne")?,
            load_two: by_name("DBB_loadTwo")?,
            load_two_full_exit,
            reload_end: by_name("DBB_reloadEnd")?,
            unload_start: by_name("DBB_unload_start")?,
            unload_loop: by_name("DBB_unload_loop")?,
            unload_end: by_name("DBB_unload_end")?,
            audio,
            shot_clips,
            dry_fire_clip,
        })
    }

    pub fn ammo_max(&self, table: &AttachmentTable, code: u32) -> i32 {
        self.capacity + table.value(code, param::MAGAZINE_CAPACITY_MODIFIER, 0) as i32
    }

    fn active_pattern(&self, table: &AttachmentTable, code: u32) -> &Pattern {
        for (id, pattern) in &self.pattern_overrides {
            let enabled = table
                .attachments
                .iter()
                .take(32)
                .enumerate()
                .any(|(i, a)| a.id == *id && code & (1 << i) != 0);
            if enabled {
                return pattern;
            }
        }
        &self.pattern
    }

    fn cooldown(&self, table: &AttachmentTable, code: u32, ctx: &OwnerContext) -> f32 {
        self.cooldown_after_shot
            / table
                .value(code, param::FIRE_RATE_MULTIPLIER, ctx.scp1853_intensity)
                .max(0.05)
    }

    fn pumping_duration(&self, table: &AttachmentTable, code: u32, ctx: &OwnerContext) -> f32 {
        self.pumping_duration
            / table
                .value(code, param::FIRE_RATE_MULTIPLIER, ctx.scp1853_intensity)
                .max(0.05)
    }

    fn shots_per_pull(&self, table: &AttachmentTable, code: u32, ctx: &OwnerContext) -> i32 {
        (self.shots_per_pull as f32
            * table.value(
                code,
                param::AMMO_CONSUMPTION_MULTIPLIER,
                ctx.scp1853_intensity,
            ))
        .round_ties_even() as i32
    }

    fn magazine_sync(&self, serial: u16, magazine: i32) -> Effect {
        let mut w = NetworkWriter::new();
        w.write_u8(self.magazine)
            .write_u16(serial)
            .write_i32(magazine);
        Effect::Rpc {
            to: To::All,
            payload: w.into_bytes(),
        }
    }

    fn resync_rpc(&self, chambered: i32, cocked: i32) -> Effect {
        let mut w = NetworkWriter::new();
        sub(&mut w, self.action, msg::RESYNC_ONE);
        w.write_u8(chambered.clamp(0, 255) as u8)
            .write_u8(cocked.clamp(0, 255) as u8);
        Effect::Rpc {
            to: To::All,
            payload: w.into_bytes(),
        }
    }

    fn reloader_rpc(&self, header: u8, to: To) -> Effect {
        let mut w = NetworkWriter::new();
        sub(&mut w, self.reloader, header);
        Effect::Rpc {
            to,
            payload: w.into_bytes(),
        }
    }

    fn loadable_rpc(&self, loadable: i32) -> Effect {
        let mut w = NetworkWriter::new();
        sub(&mut w, self.reloader, reloader::CUSTOM);
        w.write_u8(reloader::LOADABLE_AMMO_SYNC)
            .write_u8(loadable.clamp(0, 255) as u8);
        Effect::Rpc {
            to: To::All,
            payload: w.into_bytes(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    /// `MagazineModule.SyncData`: 0 without a tube magazine, else ammo + 1.
    magazine: i32,
    chambered: i32,
    cocked: i32,
    queue: VecDeque<Backtrack>,
    /// `FullAutoRateLimiter _serverQueuedShots` cooldown.
    shot_cooldown: f32,
    last_was_ready: bool,
    /// `SchedulePumping`: (delay remaining, pumping remaining after it).
    pump_delay: f32,
    pump_remaining: f32,
    pump_scheduled: bool,
    /// The pump clip currently animating (its `Pump` event chambers shells).
    pump_job: Option<Job>,
    /// The reload/unload state machine (`DBB_reloadStart` → loop → end).
    reload: Option<ReloadJob>,
    /// `_postCancelLimiter`: reload requests are ignored until this time after a cancel.
    post_cancel_until: f64,
    loadable_sent: i32,
    last_update: Option<f64>,
}

/// The staged shell loader: a start clip, a looping insertion clip and an end clip.
#[derive(Clone, Debug)]
struct ReloadJob {
    unloading: bool,
    stage: Stage,
    started: f64,
    speed: f32,
    sequence: Sequence,
    next: usize,
    /// Loop iterations completed (each fires its insertion events once).
    loops: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Start,
    Loop,
    End,
}

impl State {
    #[allow(clippy::too_many_arguments)]
    pub fn new_added(
        tmpl: &Template,
        table: &AttachmentTable,
        serial: u16,
        _item_type: i32,
        code: u32,
        reason: AddReason,
        bank: &mut dyn AmmoBank,
        out: &mut Vec<Effect>,
    ) -> Self {
        let mut s = Self {
            loadable_sent: -1,
            ..Self::default()
        };
        if tmpl.fixed_magazine {
            s.magazine = 1;
        }
        match reason {
            AddReason::AdminCommand | AddReason::MapPickup | AddReason::Scp2536 => {
                s.magazine = tmpl.ammo_max(table, code) + 1;
            }
            AddReason::StartingItem => {
                s.magazine = s.magazine.max(1);
                let room = tmpl.ammo_max(table, code);
                let n = (bank.ammo(tmpl.ammo_type) as i32).min(room).max(0);
                bank.add_ammo(tmpl.ammo_type, -n);
                s.set_magazine_ammo(n);
                out.push(Effect::AmmoChanged);
            }
            AddReason::Scp914 => {}
        }
        out.push(tmpl.magazine_sync(serial, s.magazine));
        out.push(tmpl.resync_rpc(s.chambered, s.cocked));
        s
    }

    /// The tube's shells (the chambered shells are `chambered`).
    pub fn magazine_ammo(&self) -> i32 {
        (self.magazine - 1).max(0)
    }

    fn set_magazine_ammo(&mut self, ammo: i32) {
        if self.magazine > 0 {
            self.magazine = ammo.max(0) + 1;
        }
    }

    pub fn chambered(&self) -> i32 {
        self.chambered
    }

    pub fn cocked(&self) -> bool {
        self.cocked > 0
    }

    fn pump_idle(&self) -> bool {
        self.pump_remaining <= 0.0 && !self.pump_scheduled && self.pump_job.is_none()
    }

    /// The first-draw pump (`DBB_pickup`) chambers the first shells; unlike a mid-fight
    /// pump it does not block aiming (`EventBasedEquipperModule.Equip` fires mid-clip).
    fn drawing(&self) -> bool {
        self.pump_job
            .as_ref()
            .is_some_and(|j| j.kind == JobKind::Pickup)
    }

    /// `PumpActionModule.IsBusy` plus the reloader.
    pub fn busy(&self) -> bool {
        (!self.pump_idle() && !self.drawing())
            || self.shot_cooldown > 0.0
            || !self.queue.is_empty()
            || self.reload.is_some()
    }

    /// `LinearAdsModule.AllowAds`: only the toggleable reloader's `IsReloadingOrUnloading`
    /// blocks aiming; the pump cycle and the shot cooldown do not (`PumpActionModule` is
    /// neither an `IAdsPreventerModule` nor a reloader), and the prefab's `SetAdsLock`/
    /// `ReleaseAdsLock` clip events call methods that no longer exist and are swallowed
    /// by `FirearmEvent.InvokeSafe`.
    pub fn ads_blocking(&self) -> bool {
        self.reload.is_some()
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

    pub fn hume_provider(&self, _tmpl: &Template) -> Option<HumeProvider> {
        None
    }

    pub fn resync(&self, tmpl: &Template, serial: u16, out: &mut Vec<Effect>) {
        out.push(tmpl.magazine_sync(serial, self.magazine));
        out.push(tmpl.resync_rpc(self.chambered, self.cocked));
    }

    pub fn new_player_sync_batch(
        tmpl: &Template,
        item_type: i32,
        list: &[(u16, &Self)],
        out: &mut Vec<(u16, i32, Vec<u8>)>,
    ) {
        let mut mag = NetworkWriter::new();
        mag.write_u8(tmpl.magazine);
        let mut act = NetworkWriter::new();
        sub(&mut act, tmpl.action, msg::RESYNC_ALL);
        for (serial, s) in list {
            mag.write_u16(*serial).write_i32(s.magazine);
            act.write_u16(*serial)
                .write_u8(s.chambered.clamp(0, 255) as u8)
                .write_u8(s.cocked.clamp(0, 255) as u8);
        }
        out.push((0, item_type, mag.into_bytes()));
        out.push((0, item_type, act.into_bytes()));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_equipped(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        serial: u16,
        code: u32,
        _scp1853: u8,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.queue.clear();
        self.last_update = Some(now);
        out.push(tmpl.magazine_sync(serial, self.magazine));
        out.push(tmpl.resync_rpc(self.chambered, self.cocked));
        // The Handling layer's Selector: an empty chamber with tube ammo plays DBB_pickup,
        // whose Pump event chambers the first shells (speed 1, no rate parameter).
        if self.chambered == 0 && self.magazine_ammo() > 0 && self.pump_job.is_none() {
            self.pump_job = Some(Job {
                kind: JobKind::Pickup,
                started: now,
                speed: 1.0,
                rate_parameter: RateParameter::Constant,
                sequence: tmpl.pickup.clone(),
                next: 0,
                chamber_after: false,
            });
            // While the pickup pumps, the mechanism is busy.
            self.pump_remaining = tmpl.pickup.length;
        }
        let _ = (table, code);
    }

    pub fn on_holstered(&mut self, tmpl: &Template, _serial: u16, out: &mut Vec<Effect>) {
        // `PumpActionModule.OnHolstered`: the scheduled pump is dropped.
        self.pump_scheduled = false;
        self.pump_remaining = 0.0;
        self.pump_delay = 0.0;
        self.pump_job = None;
        self.queue.clear();
        if let Some(job) = self.reload.take() {
            let _ = job;
            out.push(tmpl.reloader_rpc(reloader::STOP, To::All));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_code_changed(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        serial: u16,
        _old_code: u32,
        new_code: u32,
        bank: &mut dyn AmmoBank,
        out: &mut Vec<Effect>,
    ) {
        // `MagazineModule.OnAttachmentsApplied`: overflow shells go back to the reserve.
        if self.magazine > 0 {
            let max = tmpl.ammo_max(table, new_code).max(0);
            let cur = self.magazine_ammo();
            if cur > max {
                bank.add_ammo(tmpl.ammo_type, cur - max);
                self.set_magazine_ammo(max);
                out.push(Effect::AmmoChanged);
                out.push(tmpl.magazine_sync(serial, self.magazine));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_command(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        _inacc_tmpl: &inaccuracy::Template,
        _inacc_state: &mut inaccuracy::State,
        _audio_tmpl: &audio_penalty::Template,
        _audio_state: &mut audio_penalty::State,
        _serial: u16,
        _item_type: i32,
        code: u32,
        sync_id: u8,
        r: &mut NetworkReader,
        bank: &mut dyn AmmoBank,
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) -> Result<bool, ReadError> {
        if sync_id == tmpl.action {
            // `ServerProcessCmd`: the payload is exactly the backtrack data.
            let backtrack = Backtrack::read(r, now)?;
            self.queue.push_back(backtrack);
            return Ok(true);
        }
        if sync_id == tmpl.reloader {
            let header = r.read_u8()?;
            if r.remaining() != 0 {
                return Err(ReadError::InvalidData("trailing reloader command"));
            }
            match header {
                reloader::STOP => {
                    // `AnimationToggleableReloaderModule`: the client cancels on Shoot/Zoom.
                    if let Some(job) = &mut self.reload {
                        if job.stage != Stage::End {
                            job.stage = Stage::End;
                            job.sequence = if job.unloading {
                                tmpl.unload_end.clone()
                            } else {
                                tmpl.reload_end.clone()
                            };
                            job.started = now;
                            job.next = 0;
                        }
                        self.post_cancel_until = now + POST_CANCEL_LIMIT;
                        let mut w = NetworkWriter::new();
                        sub(&mut w, tmpl.reloader, reloader::CUSTOM);
                        w.write_u8(reloader::STOP_ANIMATIONS);
                        out.push(Effect::Rpc {
                            to: To::All,
                            payload: w.into_bytes(),
                        });
                    }
                    return Ok(true);
                }
                reloader::RELOAD | reloader::UNLOAD => {}
                _ => return Ok(true),
            }
            if now < self.post_cancel_until {
                return Ok(true);
            }
            let reload = header == reloader::RELOAD;
            let ammo_max = tmpl.ammo_max(table, code);
            let prevent = table.value(code, param::PREVENT_RELOAD, ctx.scp1853_intensity) > 0.0;
            // `PumpActionModule.ReloadAuthorization` is Idle; the tube magazine allows a
            // reload when it has room and the reserve has shells. Unload needs stored ammo.
            let allowed = !self.busy()
                && !prevent
                && if reload {
                    self.magazine_ammo() < ammo_max && bank.ammo(tmpl.ammo_type) > 0
                } else {
                    self.magazine_ammo() > 0 || self.chambered > 0
                };
            if !allowed {
                out.push(tmpl.reloader_rpc(reloader::REQUEST_REJECTED, To::Owner));
                if self.reload.is_none() {
                    out.push(tmpl.reloader_rpc(reloader::STOP, To::All));
                }
                return Ok(true);
            }
            out.push(tmpl.reloader_rpc(header, To::All));
            let speed = table
                .value_for_owner(code, param::RELOAD_SPEED_MULTIPLIER, ctx)
                .max(0.05);
            let sequence = if reload {
                tmpl.reload_start.clone()
            } else {
                tmpl.unload_start.clone()
            };
            self.reload = Some(ReloadJob {
                unloading: !reload,
                stage: Stage::Start,
                started: now,
                speed,
                sequence,
                next: 0,
                loops: 0,
            });
            // `ServerSendLoadableAmmo` on StartReloading.
            let loadable = self.loadable(tmpl, table, code, bank);
            self.loadable_sent = loadable;
            out.push(tmpl.loadable_rpc(loadable));
            return Ok(true);
        }
        Ok(false)
    }

    fn loadable(
        &self,
        tmpl: &Template,
        table: &AttachmentTable,
        code: u32,
        bank: &dyn AmmoBank,
    ) -> i32 {
        let room = tmpl.ammo_max(table, code) - self.magazine_ammo();
        room.min(bank.ammo(tmpl.ammo_type) as i32).max(0)
    }

    /// `PumpActionModule.Pump` (the animation event): eject the chambered shells, cock both
    /// barrels and chamber up to `Barrels` fresh shells from the tube.
    fn pump(
        &mut self,
        tmpl: &Template,
        serial: u16,
        bank: &mut dyn AmmoBank,
        out: &mut Vec<Effect>,
    ) {
        if self.reload.is_some() {
            return;
        }
        if self.chambered > 0 {
            bank.add_ammo(tmpl.ammo_type, self.chambered);
            out.push(Effect::AmmoChanged);
        }
        self.cocked = tmpl.barrels;
        self.chambered = self.magazine_ammo().min(tmpl.barrels);
        self.set_magazine_ammo(self.magazine_ammo() - self.chambered);
        out.push(tmpl.magazine_sync(serial, self.magazine));
        out.push(tmpl.resync_rpc(self.chambered, self.cocked));
    }

    /// `PullTrigger(clientside: false)`: fire up to `ShotsPerTriggerPull` cocked barrels.
    #[allow(clippy::too_many_arguments)]
    fn pull_trigger(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        inacc_tmpl: &inaccuracy::Template,
        inacc_state: &mut inaccuracy::State,
        serial: u16,
        item_type: i32,
        code: u32,
        ctx: &OwnerContext,
        backtrack: Backtrack,
        out: &mut Vec<Effect>,
    ) {
        let shots = tmpl
            .shots_per_pull(table, code, ctx)
            .min(self.cocked)
            .max(0);
        let mut fired = 0;
        let chambered_before = self.chambered;
        let mut barrel_ids = Vec::new();
        for _ in 0..shots {
            self.cocked -= 1;
            if self.chambered == 0 {
                if let (Some(audio), Some(index)) = (&tmpl.audio, tmpl.dry_fire_clip) {
                    out.push(audio.clip(index, false, 1.0));
                }
            } else {
                self.chambered -= 1;
                barrel_ids.push(self.chambered);
                if let Some(audio) = &tmpl.audio
                    && !tmpl.shot_clips.is_empty()
                {
                    let index = tmpl.shot_clips[self.chambered as usize % tmpl.shot_clips.len()];
                    out.push(audio.gunshot(
                        index,
                        table.value(
                            code,
                            param::GUNSHOT_LOUDNESS_MULTIPLIER,
                            ctx.scp1853_intensity,
                        ),
                    ));
                }
                fired += 1;
            }
        }
        // `ServerResync` after every pull.
        out.push(tmpl.resync_rpc(self.chambered, self.cocked));
        if fired == 0 {
            return;
        }
        self.shot_cooldown = tmpl.cooldown(table, code, ctx);
        self.last_was_ready = false;
        // `SendRpc(ply != Owner, WriteShots)`: barrel ids high to low.
        let mut w = NetworkWriter::new();
        sub(&mut w, tmpl.action, msg::SHOOT);
        for id in barrel_ids.iter().rev() {
            w.write_u8(*id as u8);
        }
        out.push(Effect::Rpc {
            to: To::AllButOwner,
            payload: w.into_bytes(),
        });
        let pattern = tmpl.active_pattern(table, code);
        let inaccuracy =
            inacc_state.effective_inaccuracy(inacc_tmpl, tmpl.inaccuracy, table, code, ctx);
        inacc_state.on_shot_fired(inacc_tmpl, tmpl.cooldown(table, code, ctx));
        out.push(Effect::Shot(Shot {
            serial,
            item_type,
            ammo_type: tmpl.ammo_type,
            bullets: fired,
            backtrack,
            damage: tmpl.damage
                * table.value(code, param::DAMAGE_MULTIPLIER, ctx.scp1853_intensity),
            penetration: tmpl.penetration
                * table.value(code, param::PENETRATION_MULTIPLIER, ctx.scp1853_intensity),
            full_damage_distance: tmpl.full_damage_distance,
            falloff_distance: tmpl.falloff_distance,
            inaccuracy,
            kind: ShotKind::Buckshot(ShotSpec {
                pattern: pattern.clone(),
                spread_multiplier: table.value(
                    code,
                    param::SPREAD_MULTIPLIER,
                    ctx.scp1853_intensity,
                ),
                spread_predictability: table.value(
                    code,
                    param::SPREAD_PREDICTABILITY,
                    ctx.scp1853_intensity,
                ),
            }),
        }));
        let _ = chambered_before;
        // `SchedulePumping` when the hammers are spent and the tube still has shells.
        if self.cocked <= 0 && self.magazine_ammo() > 0 {
            self.schedule_pumping(tmpl, table, code, ctx, fired, out);
        }
    }

    fn schedule_pumping(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        code: u32,
        ctx: &OwnerContext,
        shots_fired: i32,
        out: &mut Vec<Effect>,
    ) {
        self.pump_scheduled = true;
        self.pump_delay = shots_fired as f32 * tmpl.cooldown(table, code, ctx);
        let mut w = NetworkWriter::new();
        sub(&mut w, tmpl.action, msg::SCHEDULE_PUMP);
        w.write_u8(shots_fired.clamp(0, 255) as u8);
        out.push(Effect::Rpc {
            to: To::All,
            payload: w.into_bytes(),
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn equip_update(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        inacc_tmpl: &inaccuracy::Template,
        inacc_state: &mut inaccuracy::State,
        _audio_tmpl: &audio_penalty::Template,
        _audio_state: &mut audio_penalty::State,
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
        if self.shot_cooldown <= 0.0 {
            self.last_was_ready = true;
        } else {
            self.last_was_ready = false;
            self.shot_cooldown -= dt;
        }
        self.pump_remaining = (self.pump_remaining - dt).max(0.0);
        if self.pump_scheduled {
            self.pump_delay -= dt;
            if self.pump_delay <= 0.0 {
                self.pump_scheduled = false;
                self.pump_remaining = tmpl.pumping_duration(table, code, ctx);
                // The Pump trigger starts the handling-layer clip; its event chambers.
                let speed = table
                    .value(code, param::FIRE_RATE_MULTIPLIER, ctx.scp1853_intensity)
                    .max(0.05);
                self.pump_job = Some(Job {
                    kind: JobKind::Chamber,
                    started: now,
                    speed,
                    rate_parameter: RateParameter::Constant,
                    sequence: tmpl.pump.clone(),
                    next: 0,
                    chamber_after: false,
                });
            }
        }
        // The pump clip's `Pump` event.
        if let Some(job) = &mut self.pump_job {
            let elapsed = job.elapsed(now);
            let mut pumps = 0;
            while let Some(&(t, op)) = job.sequence.events.get(job.next) {
                if t > elapsed {
                    break;
                }
                job.next += 1;
                match op {
                    Op::Pump => pumps += 1,
                    Op::Audio { path_id, quiet } => {
                        if let Some(audio) = &tmpl.audio
                            && let Some(effect) = audio.event_clip(path_id, quiet, job.speed)
                        {
                            out.push(effect);
                        }
                    }
                    _ => {}
                }
            }
            if elapsed >= job.sequence.length {
                self.pump_job = None;
            }
            for _ in 0..pumps {
                self.pump(tmpl, serial, bank, out);
            }
        }
        self.update_reload(tmpl, table, serial, code, bank, ctx, now, out);
        // `UpdateServer`: dequeue a shot when nothing else is busy and the pump is idle.
        if self.reload.is_none() && self.pump_idle() && self.shot_cooldown <= 0.0 {
            while let Some(backtrack) = self.queue.pop_front() {
                if now - backtrack.created >= SHOT_TIMEOUT {
                    continue;
                }
                self.pull_trigger(
                    tmpl,
                    table,
                    inacc_tmpl,
                    inacc_state,
                    serial,
                    item_type,
                    code,
                    ctx,
                    backtrack,
                    out,
                );
                break;
            }
        }
        // `AnimationToggleableReloaderModule.UpdateServer`: keep LoadableAmmo in sync.
        let loadable = self.loadable(tmpl, table, code, bank);
        if loadable != self.loadable_sent {
            self.loadable_sent = loadable;
            out.push(tmpl.loadable_rpc(loadable));
        }
    }

    /// The staged reload/unload clips: start → looping insertions → end.
    #[allow(clippy::too_many_arguments)]
    fn update_reload(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        serial: u16,
        code: u32,
        bank: &mut dyn AmmoBank,
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        let speed = table
            .value_for_owner(code, param::RELOAD_SPEED_MULTIPLIER, ctx)
            .max(0.05);
        loop {
            let Some(job) = &mut self.reload else {
                return;
            };
            if job.speed != speed {
                let elapsed = (now - job.started).max(0.0) as f32 * job.speed;
                job.started = now - f64::from(elapsed) / f64::from(speed);
                job.speed = speed;
            }
            let elapsed = (now - job.started).max(0.0) as f32 * job.speed;
            let mut insertions: Vec<i32> = Vec::new();
            let mut pumps = 0;
            let mut stopped = false;
            while let Some(&(t, op)) = job.sequence.events.get(job.next) {
                if t > elapsed {
                    break;
                }
                job.next += 1;
                match op {
                    Op::LoadAmmo(limit) => insertions.push(limit),
                    Op::Pump => pumps += 1,
                    Op::Stop => stopped = true,
                    Op::Audio { path_id, quiet } => {
                        if let Some(audio) = &tmpl.audio
                            && let Some(effect) = audio.event_clip(path_id, quiet, job.speed)
                        {
                            out.push(effect);
                        }
                    }
                    _ => {}
                }
            }
            let looped = job.stage == Stage::Loop && job.sequence.loop_clip;
            let finished = elapsed >= job.sequence.length;
            let stage = job.stage;
            let unloading = job.unloading;
            let loops = job.loops;
            let chambered = self.chambered;
            let tube = self.magazine_ammo();
            let loadable = self.loadable(tmpl, table, code, bank);
            // Apply the events with the borrow released.
            let inserted = !insertions.is_empty();
            for limit in insertions {
                let room = tmpl.ammo_max(table, code) - self.magazine_ammo();
                let n = (bank.ammo(tmpl.ammo_type) as i32)
                    .min(room)
                    .min(limit)
                    .max(0);
                if n > 0 {
                    bank.add_ammo(tmpl.ammo_type, -n);
                    self.set_magazine_ammo(self.magazine_ammo() + n);
                    out.push(Effect::AmmoChanged);
                    out.push(tmpl.magazine_sync(serial, self.magazine));
                }
            }
            for _ in 0..pumps {
                self.pump(tmpl, serial, bank, out);
            }
            let chambered = if pumps > 0 { self.chambered } else { chambered };
            let tube = if pumps > 0 {
                self.magazine_ammo()
            } else {
                tube
            };
            let loadable = if inserted {
                self.loadable(tmpl, table, code, bank)
            } else {
                loadable
            };
            let Some(job) = &mut self.reload else {
                return;
            };
            if stopped {
                self.reload = None;
                out.push(tmpl.reloader_rpc(reloader::STOP, To::All));
                if !unloading && chambered == 0 && tube > 0 {
                    self.pump_job = Some(Job {
                        kind: JobKind::Pickup,
                        started: now,
                        speed: 1.0,
                        rate_parameter: RateParameter::Constant,
                        sequence: tmpl.pickup.clone(),
                        next: 0,
                        chamber_after: false,
                    });
                    self.pump_remaining = tmpl.pickup.length;
                }
                return;
            }
            // DBB_loadTwo -> DBB_reloadEnd when LoadableAmmo == 0; the Animator's
            // exit time is extracted from the controller, not inferred from clip length.
            if looped
                && !unloading
                && loadable == 0
                && job.sequence.length == tmpl.load_two.length
                && elapsed >= job.sequence.length * tmpl.load_two_full_exit
            {
                job.stage = Stage::End;
                job.sequence = tmpl.reload_end.clone();
                job.next = 0;
                job.started = now;
                continue;
            }
            if looped && finished {
                // Restart the loop; the exit conditions decide whether it continues.
                job.loops += 1;
                job.started = now;
                job.next = 0;
                let continue_loop = if unloading {
                    // `DBB_unload_loop` exits when the chamber is empty (Pump ran out).
                    chambered > 0 || tube > 0
                } else {
                    loadable > 0
                };
                if continue_loop {
                    continue;
                }
                job.stage = Stage::End;
                job.sequence = if unloading {
                    tmpl.unload_end.clone()
                } else {
                    tmpl.reload_end.clone()
                };
                job.next = 0;
                job.started = now;
                continue;
            }
            if finished && stage == Stage::Start {
                // The start clip's exit selects the insertion loop.
                job.stage = Stage::Loop;
                job.sequence = if unloading {
                    tmpl.unload_loop.clone()
                } else if loadable > 1 {
                    tmpl.load_two.clone()
                } else if loadable == 1 {
                    tmpl.load_one.clone()
                } else {
                    job.stage = Stage::End;
                    tmpl.reload_end.clone()
                };
                job.next = 0;
                job.started = now;
                continue;
            }
            if finished && stage == Stage::End {
                self.reload = None;
                out.push(tmpl.reloader_rpc(reloader::STOP, To::All));
                // `DBB_reloadEnd` chains into the first-draw pump when nothing is chambered.
                if !unloading && chambered == 0 && tube > 0 {
                    self.schedule_pumping(tmpl, table, code, ctx, 0, out);
                }
                return;
            }
            // `DBB_loadTwo` drops to `DBB_loadOne` when one shell remains.
            if stage == Stage::Loop
                && !unloading
                && job.sequence.loop_clip
                && loadable == 1
                && loops > 0
                && job.sequence.length != tmpl.load_one.length
            {
                job.sequence = tmpl.load_one.clone();
                job.next = 0;
                job.started = now;
                continue;
            }
            return;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn always_update(
        &mut self,
        _tmpl: &Template,
        _table: &AttachmentTable,
        _serial: u16,
        _item_type: i32,
        _code: u32,
        _equipped: bool,
        _ctx: &OwnerContext,
        _dt: f32,
        _now: f64,
        _out: &mut Vec<Effect>,
    ) {
    }
}
