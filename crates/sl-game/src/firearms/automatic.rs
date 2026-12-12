//! Standard automatic firearms (`AutomaticActionModule`, `MagazineModule`,
//! `AnimationTriggerReloaderModule`, `SingleBulletHitscan` / `MultiBarrelHitscan`):
//! COM-15, COM-18, COM-45, FSP-9, Crossvec, E-11-SR, AK, Logicer, FR-MG-0, and A7.
//!
//! Wave 2 owner: Slice 4a (`author-auto-parity`).

use std::collections::VecDeque;
use std::sync::OnceLock;

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};

use crate::hume_shield::HumeProvider;
use crate::motor::MobilityModifiers;

use super::animator::{
    AnimationRates, DrawAnimation, DrawInputs, DrawPlayback, Job, JobKind, Op, RateParameter,
    Sequence, terminal_magazine_reload_sequence,
};
use super::attachments::{AttachmentTable, param};
use super::audio_penalty;
use super::inaccuracy;
use super::types::{
    AddReason, AmmoBank, Backtrack, DropAction, Effect, OwnerContext, RawFirearm, Shot, ShotKind,
    To, field, float, sub,
};

/// `FullAutoShotsQueue.NetworkShootRequestTimeout`.
const SHOT_TIMEOUT: f64 = 0.22;
// `AnimatorReloaderModuleBase.ReloaderMessageHeader`.
const RELOADER_STOP: u8 = 2;
const RELOADER_REQUEST_REJECTED: u8 = 3;

/// `SLRUSTED_SHOT_TRACE=1`: record rejected automatic shot requests, off by default.
fn shot_trace_enabled() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| std::env::var("SLRUSTED_SHOT_TRACE").as_deref() == Ok("1"))
}

#[derive(Clone, Copy, Debug)]
struct ShotRequest {
    command_id: u64,
    predicted_reserve: u8,
    correction_version: u8,
    backtrack: Backtrack,
}

#[derive(Clone, Debug)]
pub struct Template {
    pub action: u8,
    pub fire_rate: f32,
    pub chamber_size: i32,
    pub open_bolt: bool,
    pub mag_locks_bolt: bool,
    pub magazine: u8,
    pub capacity: i32,
    pub ammo_type: i32,
    pub fixed_magazine: bool,
    pub reloader: u8,
    pub randomize: bool,
    pub damage: f32,
    pub penetration: f32,
    pub full_damage_distance: f32,
    pub falloff_distance: f32,
    pub inaccuracy: f32,
    pub(crate) reload_tactical: Option<Sequence>,
    pub(crate) reload_empty: Option<Sequence>,
    pub(crate) reload_selector: Option<RawFirearm>,
    pub(crate) unload: Option<Sequence>,
    pub(crate) load: Option<Sequence>,
    pub(crate) load_chamber: Option<Sequence>,
    pub(crate) chamber: Option<Sequence>,
    /// Animator reload/load transition to a cycle-action state when IsCocked is false.
    pub(crate) charge_after_uncocked_reload: bool,
    pub(crate) pickup: Option<Sequence>,
    pub(crate) draw: Option<DrawAnimation>,
    /// `AudioModule` registry: gunshot definitions and the dry-fire clip.
    pub(crate) audio: Option<super::audio::AudioTemplate>,
    pub(crate) dry_fire_clip: Option<u8>,
}

impl Template {
    pub(crate) fn parse(
        _item_type: i32,
        raw: &RawFirearm,
        _item_fields: &serde_json::Value,
    ) -> Option<Self> {
        let action = raw.subcomponent_index(".AutomaticActionModule")?;
        let magazine = raw.subcomponent_index(".MagazineModule")?;
        let reloader = raw.subcomponent_index(".AnimationTriggerReloaderModule")?;
        let hitreg = raw
            .subcomponent_index(".SingleBulletHitscan")
            .or_else(|| raw.subcomponent_index(".MultiBarrelHitscan"))?;
        Self::parse_with(
            raw,
            action,
            magazine,
            reloader,
            hitreg,
            ".SingleBulletHitscan",
        )
    }

    /// The same parse with explicit subcomponent indices, so `Scp127ActionModule` (an
    /// `AutomaticActionModule` subclass) can reuse the clips and chamber logic.
    pub(crate) fn parse_with(
        raw: &RawFirearm,
        action: usize,
        magazine: usize,
        reloader: usize,
        hitreg: usize,
        _hitreg_script: &str,
    ) -> Option<Self> {
        let a = &raw.subcomponents[action].fields;
        let m = &raw.subcomponents[magazine].fields;
        let r = &raw.subcomponents[reloader].fields;
        let h = &raw.subcomponents[hitreg].fields;

        let sorted = Sequence::sorted_from_events(&raw.events);
        let find = |pred: &dyn Fn(&Sequence) -> bool| sorted.iter().find(|s| pred(s)).cloned();
        let remove = |o: &Op| *o == Op::RemoveMagazine;
        let insert = |o: &Op| matches!(o, Op::InsertMagazine | Op::LoadAmmo(_));
        let cycle = |o: &Op| *o == Op::CycleAction;
        let unload_chambered = |o: &Op| *o == Op::UnloadChambered;
        let stop = |o: &Op| *o == Op::Stop;
        let equip = |o: &Op| *o == Op::Equip;

        // `AutomaticActionModule.OnInit`: the dry-fire clip, then every gunshot sound.
        let mut action_clips: Vec<&serde_json::Value> = Vec::new();
        if a["_dryfireSound"].is_object() {
            action_clips.push(&a["_dryfireSound"]);
        }
        if let Some(defs) = a["_gunshotSounds"].as_array() {
            for def in defs {
                if let Some(sounds) = def["RandomSounds"].as_array() {
                    for clip in sounds {
                        action_clips.push(clip);
                    }
                }
            }
        }
        let audio = super::audio::AudioTemplate::parse(raw, &action_clips, Vec::new());
        let gunshots = audio
            .as_ref()
            .map(|t| super::audio::gunshot_defs(a, &t.by_path))
            .unwrap_or_default();
        let audio = audio.map(|mut t| {
            t.gunshots = gunshots;
            t
        });
        let dry_fire_clip = audio.as_ref().and_then(|t| {
            t.by_path
                .get(&a["_dryfireSound"]["path_id"].as_i64()?)
                .copied()
        });

        Some(Self {
            action: action as u8,
            fire_rate: float(field(a, "BaseFireRate")).unwrap_or(10.0),
            chamber_size: field(a, "ChamberSize").as_i64().unwrap_or(1) as i32,
            open_bolt: field(a, "OpenBolt").as_i64().unwrap_or(0) != 0,
            mag_locks_bolt: field(a, "MagLocksBolt").as_i64().unwrap_or(0) != 0,
            magazine: magazine as u8,
            capacity: m["_defaultCapacity"].as_i64().unwrap_or(0) as i32,
            ammo_type: m["_ammoType"].as_i64().unwrap_or(-1) as i32,
            fixed_magazine: m["IsFixedMagazine"].as_i64().unwrap_or(0) != 0,
            reloader: reloader as u8,
            randomize: r["_randomize"].as_i64().unwrap_or(0) != 0,
            damage: float(field(h, "BaseDamage")).unwrap_or(0.0),
            penetration: float(field(h, "BasePenetration")).unwrap_or(0.0),
            full_damage_distance: float(field(h, "FullDamageDistance")).unwrap_or(0.0),
            falloff_distance: float(field(h, "DamageFalloffDistance")).unwrap_or(1.0),
            inaccuracy: float(field(h, "BaseBulletInaccuracy")).unwrap_or(0.0),
            reload_empty: find(&|s| s.has(remove) && s.has(insert) && s.has(cycle)),
            reload_tactical: find(&|s| s.has(remove) && s.has(insert) && !s.has(cycle)),
            reload_selector: raw.animator.as_ref().and_then(|animator| {
                animator
                    .layers
                    .iter()
                    .any(|layer| {
                        layer.any_state_transitions.iter().any(|tr| {
                            tr.conditions.iter().any(|c| c.param == "Reload")
                                && tr.conditions.iter().any(|c| c.param == "AmmunitionId")
                        })
                    })
                    .then(|| RawFirearm {
                        events: raw.events.clone(),
                        affected_layers: raw.affected_layers,
                        animator: Some(animator.clone()),
                        ..RawFirearm::default()
                    })
            }),
            // Open-bolt firearms can unload without an UnloadChambered event.
            unload: find(&|s| {
                s.has(remove) && !s.has(insert) && (s.has(unload_chambered) || s.has(stop))
            }),
            load: find(&|s| s.has(insert) && !s.has(remove) && !s.has(cycle)),
            load_chamber: find(&|s| s.has(insert) && !s.has(remove) && s.has(cycle)),
            chamber: find(&|s| s.has(cycle) && !s.has(insert) && !s.has(remove) && !s.has(equip)),
            charge_after_uncocked_reload: raw.animator.as_ref().is_some_and(|animator| {
                let sequences = Sequence::by_state(&raw.events);
                animator.layers.iter().any(|layer| {
                    layer.states.iter().any(|state| {
                        sequences.get(&state.hash).is_some_and(|s| s.has(insert))
                            && state.transitions.iter().any(|transition| {
                                transition.conditions.iter().any(|condition| {
                                    condition.param == "IsCocked"
                                        && condition.matches(0.0)
                                        && !condition.matches(1.0)
                                }) && layer
                                    .states
                                    .iter()
                                    .find(|next| Some(next.index) == transition.destination_state)
                                    .and_then(|next| sequences.get(&next.hash))
                                    .is_some_and(|s| s.has(cycle))
                            })
                    })
                })
            }),
            pickup: find(&|s| s.has(equip) && s.has(cycle)),
            draw: DrawAnimation::parse(raw),
            audio,
            dry_fire_clip,
        })
    }

    pub fn ammo_max(&self, table: &AttachmentTable, code: u32) -> i32 {
        self.capacity + table.value(code, param::MAGAZINE_CAPACITY_MODIFIER, 0) as i32
    }

    fn magazine_sync(&self, serial: u16, s: &State) -> Effect {
        let mut w = NetworkWriter::new();
        w.write_u8(self.magazine)
            .write_u16(serial)
            .write_i32(s.magazine);
        Effect::Rpc {
            to: To::All,
            payload: w.into_bytes(),
        }
    }

    fn action_flags(&self, s: &State) -> u8 {
        (s.chambered.clamp(0, 15) as u8)
            | if s.cocked { 0x10 } else { 0 }
            | if s.bolt_locked { 0x20 } else { 0 }
    }

    fn action_sync(&self, s: &State) -> Effect {
        let mut w = NetworkWriter::new();
        sub(&mut w, self.action, 1);
        w.write_u8(self.action_flags(s));
        Effect::Rpc {
            to: To::All,
            payload: w.into_bytes(),
        }
    }

    fn reloader_rpc(&self, header: u8, to: To) -> Effect {
        let mut w = NetworkWriter::new();
        sub(&mut w, self.reloader, header);
        if self.randomize && header <= 1 {
            w.write_u8(rand::random());
        }
        Effect::Rpc {
            to,
            payload: w.into_bytes(),
        }
    }

    fn cycle(&self, serial: u16, s: &mut State, out: &mut Vec<Effect>) {
        s.cocked = true;
        if !self.open_bolt {
            let n = s
                .magazine_ammo()
                .min(self.chamber_size - s.chambered)
                .max(0);
            s.chambered += n;
            s.set_magazine_ammo(s.magazine_ammo() - n);
            s.bolt_locked = s.chambered == 0 && self.mag_locks_bolt && s.magazine_inserted();
            out.push(self.magazine_sync(serial, s));
        }
        out.push(self.action_sync(s));
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        table: &AttachmentTable,
        code: u32,
        serial: u16,
        s: &mut State,
        op: Op,
        speed: f32,
        bank: &mut dyn AmmoBank,
        out: &mut Vec<Effect>,
    ) {
        match op {
            Op::RemoveMagazine => {
                bank.add_ammo(self.ammo_type, s.magazine_ammo());
                s.magazine = 0;
                out.push(Effect::AmmoChanged);
                out.push(self.magazine_sync(serial, s));
            }
            Op::InsertEmptyMagazine => {
                s.magazine = s.magazine.max(1);
                out.push(self.magazine_sync(serial, s));
            }
            Op::InsertMagazine => {
                s.magazine = s.magazine.max(1);
                self.load(table, code, serial, s, i32::MAX, bank, out);
            }
            Op::LoadAmmo(limit) => self.load(table, code, serial, s, limit, bank, out),
            Op::CycleAction => self.cycle(serial, s, out),
            Op::UnloadChambered => {
                bank.add_ammo(self.ammo_type, s.chambered);
                s.chambered = 0;
                out.push(Effect::AmmoChanged);
                out.push(self.action_sync(s));
            }
            Op::LockBolt => {
                s.bolt_locked = true;
                out.push(self.action_sync(s));
            }
            Op::Stop | Op::Equip => {}
            // `AudioModule.PlayQuiet`/`PlayNormal` fired from the clip: the players near
            // the owner hear it, pitched by the state's speed multiplier.
            Op::Audio { path_id, quiet } => {
                if let Some(audio) = &self.audio
                    && let Some(effect) = audio.event_clip(path_id, quiet, speed)
                {
                    out.push(effect);
                }
            }
            Op::PlayVoice { path_id } => s.pending_voice.push(path_id),
            // Revolver/shotgun-only events never appear in an automatic firearm's clips.
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn load(
        &self,
        table: &AttachmentTable,
        code: u32,
        serial: u16,
        s: &mut State,
        limit: i32,
        bank: &mut dyn AmmoBank,
        out: &mut Vec<Effect>,
    ) {
        let room = self.ammo_max(table, code) - s.magazine_ammo();
        let n = (bank.ammo(self.ammo_type) as i32)
            .min(room)
            .min(limit)
            .max(0);
        bank.add_ammo(self.ammo_type, -n);
        s.set_magazine_ammo(s.magazine_ammo() + n);
        out.push(Effect::AmmoChanged);
        out.push(self.magazine_sync(serial, s));
    }
}

#[derive(Clone, Debug)]
pub struct State {
    /// `MagazineModule.SyncData`: 0 without a magazine, else ammo + 1.
    pub(crate) magazine: i32,
    pub(crate) chambered: i32,
    pub(crate) cocked: bool,
    pub(crate) bolt_locked: bool,
    pub(crate) job: Option<Job>,
    queue: VecDeque<ShotRequest>,
    cooldown: f32,
    last_was_ready: bool,
    last_update: Option<f64>,
    last_shot_at: Option<f64>,
    next_command_id: u64,
    draw: Option<DrawPlayback>,
    /// SCP-127 voice collections emitted by animation clip events, drained by the archetype.
    pending_voice: Vec<i64>,
}

impl State {
    /// SCP-127's animation clip events since the last drain.
    pub fn take_voice_events(&mut self) -> Vec<i64> {
        std::mem::take(&mut self.pending_voice)
    }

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
            magazine: 0,
            chambered: 0,
            cocked: false,
            bolt_locked: false,
            job: None,
            queue: VecDeque::new(),
            cooldown: 0.0,
            last_was_ready: true,
            last_update: None,
            last_shot_at: None,
            next_command_id: 0,
            draw: None,
            pending_voice: Vec::new(),
        };
        if tmpl.fixed_magazine {
            s.magazine = s.magazine.max(1);
        }
        match reason {
            AddReason::AdminCommand | AddReason::MapPickup | AddReason::Scp2536 => {
                s.magazine = tmpl.ammo_max(table, code) + 1;
                out.push(tmpl.magazine_sync(serial, &s));
            }
            AddReason::StartingItem => {
                tmpl.run(
                    table,
                    code,
                    serial,
                    &mut s,
                    Op::InsertMagazine,
                    1.0,
                    bank,
                    out,
                );
            }
            AddReason::Scp914 => out.push(tmpl.magazine_sync(serial, &s)),
        }
        out.push(tmpl.action_sync(&s));
        s
    }

    pub fn magazine_ammo(&self) -> i32 {
        (self.magazine - 1).max(0)
    }

    /// `MagazineModule.ServerModifyAmmo` for SCP-127's regeneration and bonuses.
    pub(crate) fn add_magazine_ammo(&mut self, amount: i32) {
        if self.magazine > 0 {
            self.magazine = (self.magazine_ammo() + amount).max(0) + 1;
        }
    }

    /// The magazine sync RPC for an external caller (SCP-127 regeneration).
    pub(crate) fn magazine_sync_effect(&self, tmpl: &Template, serial: u16) -> Effect {
        tmpl.magazine_sync(serial, self)
    }

    pub fn chambered(&self) -> i32 {
        self.chambered
    }

    pub fn cocked(&self) -> bool {
        self.cocked
    }

    pub fn busy(&self) -> bool {
        matches!(
            &self.job,
            Some(j) if matches!(j.kind, JobKind::Reload | JobKind::Unload | JobKind::Chamber)
        )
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

    fn magazine_inserted(&self) -> bool {
        self.magazine > 0
    }

    fn set_magazine_ammo(&mut self, ammo: i32) {
        if self.magazine_inserted() {
            self.magazine = ammo.max(0) + 1;
        }
    }

    pub fn resync(&self, tmpl: &Template, serial: u16, out: &mut Vec<Effect>) {
        out.push(tmpl.magazine_sync(serial, self));
        out.push(tmpl.action_sync(self));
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
        sub(&mut act, tmpl.action, 5);
        for (serial, s) in list {
            mag.write_u16(*serial).write_i32(s.magazine);
            act.write_u16(*serial).write_u8(tmpl.action_flags(s));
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
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.last_update = Some(now);
        let rates = AnimationRates::for_owner(table, code, ctx);
        let inputs = DrawInputs {
            table,
            code,
            chambered: self.chambered,
            magazine: self.magazine_ammo(),
            cocked: self.cocked,
        };
        self.draw = tmpl
            .draw
            .as_ref()
            .and_then(|draw| draw.prepare(serial, |name| inputs.parameter(name), now, rates));
        out.push(tmpl.magazine_sync(serial, self));
        if !self.cocked && self.magazine_ammo() + self.chambered > 0 {
            let rate_parameter = self
                .draw
                .as_ref()
                .and_then(DrawPlayback::equip_rate_parameter)
                .unwrap_or(RateParameter::Draw);
            let speed = rates.rate(rate_parameter).max(0.05);
            let sequence = tmpl.pickup.clone().unwrap_or(Sequence {
                events: vec![(0.0, Op::CycleAction)],
                length: 0.0,
                loop_clip: false,
            });
            self.job = Some(Job {
                kind: JobKind::Pickup,
                started: now,
                speed,
                rate_parameter,
                sequence,
                next: 0,
                chamber_after: false,
            });
        }
        out.push(tmpl.action_sync(self));
    }

    pub fn on_holstered(&mut self, tmpl: &Template, _serial: u16, out: &mut Vec<Effect>) {
        self.draw = None;
        if let Some(job) = self.job.take()
            && matches!(
                job.kind,
                JobKind::Reload | JobKind::Unload | JobKind::Chamber
            )
        {
            out.push(tmpl.reloader_rpc(2, To::All));
        }
        if !self.magazine_inserted() {
            self.bolt_locked = false;
            out.push(tmpl.action_sync(self));
        }
    }

    /// A dropped item destroys the inventory instance; its pickup keeps only synced state.
    pub(crate) fn reset_on_drop(&mut self) {
        self.queue.clear();
        self.cooldown = 0.0;
        self.last_was_ready = true;
        self.last_update = None;
        self.last_shot_at = None;
        self.next_command_id = 0;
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
        if self.magazine_inserted() {
            let max = tmpl.ammo_max(table, new_code).max(0);
            let cur = self.magazine_ammo();
            if cur > max {
                bank.add_ammo(tmpl.ammo_type, cur - max);
                self.set_magazine_ammo(max);
                out.push(Effect::AmmoChanged);
                out.push(tmpl.magazine_sync(serial, self));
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
        if sync_id == tmpl.action {
            if r.read_u8()? != 0 {
                return Ok(true);
            }
            let predicted_reserve = r.read_u8()?;
            let correction_version = r.read_u8()?;
            let backtrack = Backtrack::read(r, now)?;
            self.next_command_id = self.next_command_id.wrapping_add(1);
            self.queue.push_back(ShotRequest {
                command_id: self.next_command_id,
                predicted_reserve,
                correction_version,
                backtrack,
            });
            return Ok(true);
        }
        if sync_id == tmpl.reloader {
            let header = r.read_u8()?;
            let reload = match header {
                0 => true,
                1 => false,
                _ => return Ok(true),
            };
            let ammo_max = tmpl.ammo_max(table, code);
            let prevent = table.value(code, param::PREVENT_RELOAD, ctx.scp1853_intensity) > 0.0;
            let scp127 = item_type == crate::inventory::item::GUN_SCP127;
            // EventBasedEquipperModule.IsBusy stays true until the draw's Equip event.
            // SCP-127 requests reload every client frame while its chamber is empty, including
            // during its first draw. Do not replace that draw's pending animation events.
            let drawing = scp127
                && self.draw.as_mut().is_some_and(|draw| {
                    !draw.advance(now, AnimationRates::for_owner(table, code, ctx))
                });
            // `AutomaticActionModule.IsBusy`: queued shots and its rate limiter also block reload.
            let action_busy = !self.queue.is_empty() || self.cooldown > 0.0;
            let allowed = !drawing
                && !self.busy()
                && !action_busy
                && !prevent
                && if scp127 {
                    // Scp127ActionModule allows reload only with an empty chamber; its
                    // magazine vetoes it while empty and does not use reserve ammo.
                    reload
                        && self.chambered == 0
                        && self.magazine_ammo() > 0
                        && tmpl.chamber.is_some()
                } else if reload {
                    self.magazine_ammo() < ammo_max && bank.ammo(tmpl.ammo_type) > 0
                } else {
                    self.magazine_ammo() > 0
                };
            if !allowed {
                let why = if drawing {
                    "drawing"
                } else if self.busy() {
                    "busy"
                } else if action_busy {
                    "action busy"
                } else if prevent {
                    "prevented by attachment"
                } else if !reload {
                    "the magazine is empty"
                } else if self.magazine_ammo() >= ammo_max {
                    "the magazine is full"
                } else {
                    "no reserve ammo"
                };
                out.push(Effect::Log(format!(
                    "{} refused: {why} ({}/{ammo_max}, reserve {})",
                    if reload { "reload" } else { "unload" },
                    self.magazine_ammo(),
                    bank.ammo(tmpl.ammo_type)
                )));
                out.push(tmpl.reloader_rpc(RELOADER_REQUEST_REJECTED, To::Owner));
                // A refused second request must not end the ongoing reload on clients.
                if !self.busy() {
                    out.push(tmpl.reloader_rpc(RELOADER_STOP, To::All));
                }
                return Ok(true);
            }
            out.push(tmpl.reloader_rpc(header, To::All));
            out.push(Effect::Log(format!(
                "{} started ({}/{ammo_max}, reserve {})",
                if reload { "reload" } else { "unload" },
                self.magazine_ammo(),
                bank.ammo(tmpl.ammo_type)
            )));
            let speed = table
                .value_for_owner(code, param::RELOAD_SPEED_MULTIPLIER, ctx)
                .max(0.05);
            let selected_reload = if reload && self.magazine_inserted() {
                let inputs = DrawInputs {
                    table,
                    code,
                    chambered: self.chambered,
                    magazine: self.magazine_ammo(),
                    cocked: self.cocked,
                };
                tmpl.reload_selector.as_ref().and_then(|raw| {
                    terminal_magazine_reload_sequence(raw, &|name| match name {
                        "IsMagInserted" => Some(1.0),
                        _ => inputs.parameter(name),
                    })
                })
            } else {
                None
            };
            let (sequence, chamber_after) = if scp127 {
                (tmpl.chamber.clone(), false)
            } else if !reload {
                (tmpl.unload.clone(), false)
            } else if let Some(sequence) = selected_reload {
                (Some(sequence), false)
            } else if !self.magazine_inserted() {
                match &tmpl.load_chamber {
                    Some(seq) if self.chambered == 0 => (Some(seq.clone()), false),
                    _ => (tmpl.load.clone(), true),
                }
            } else if self.chambered > 0 || tmpl.reload_empty.is_none() {
                (tmpl.reload_tactical.clone(), false)
            } else {
                (tmpl.reload_empty.clone(), false)
            };
            let sequence = sequence.unwrap_or_else(|| Sequence {
                events: if reload {
                    vec![(0.0, Op::RemoveMagazine), (0.0, Op::InsertMagazine)]
                } else {
                    vec![(0.0, Op::RemoveMagazine), (0.0, Op::UnloadChambered)]
                },
                length: 0.0,
                loop_clip: false,
            });
            self.job = Some(Job {
                kind: if reload {
                    JobKind::Reload
                } else {
                    JobKind::Unload
                },
                started: now,
                speed,
                rate_parameter: RateParameter::Reload,
                sequence,
                next: 0,
                chamber_after,
            });
            self.advance(tmpl, table, code, serial, bank, now, out);
            return Ok(true);
        }
        Ok(false)
    }

    #[allow(clippy::too_many_arguments)]
    fn advance(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        code: u32,
        serial: u16,
        bank: &mut dyn AmmoBank,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        loop {
            let Some(job) = &mut self.job else {
                return;
            };
            let elapsed = job.elapsed(now);
            if let Some(&(t, op)) = job.sequence.events.get(job.next) {
                if t > elapsed {
                    return;
                }
                job.next += 1;
                let kind = job.kind;
                let speed = job.speed;
                if op == Op::Stop {
                    self.finish(tmpl, table, code, serial, bank, now, out);
                    if kind != JobKind::Pickup {
                        continue;
                    }
                    return;
                }
                tmpl.run(table, code, serial, self, op, speed, bank, out);
                continue;
            }
            if elapsed >= job.sequence.length {
                self.finish(tmpl, table, code, serial, bank, now, out);
            }
            return;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        code: u32,
        serial: u16,
        bank: &mut dyn AmmoBank,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        let Some(job) = self.job.take() else {
            return;
        };
        let charge_uncocked = matches!(job.kind, JobKind::Reload)
            && tmpl.charge_after_uncocked_reload
            && !self.cocked;
        if (charge_uncocked || (job.chamber_after && self.chambered == 0 && !tmpl.open_bolt))
            && self.magazine_ammo() > 0
        {
            if let Some(seq) = &tmpl.chamber {
                self.job = Some(Job {
                    kind: JobKind::Chamber,
                    started: now,
                    speed: job.speed,
                    rate_parameter: job.rate_parameter,
                    sequence: seq.clone(),
                    next: 0,
                    chamber_after: false,
                });
                self.advance(tmpl, table, code, serial, bank, now, out);
                return;
            }
            tmpl.cycle(serial, self, out);
        }
        if matches!(
            job.kind,
            JobKind::Reload | JobKind::Unload | JobKind::Chamber
        ) {
            out.push(tmpl.reloader_rpc(2, To::All));
        }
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
        let rates = AnimationRates::for_owner(table, code, ctx);
        if let Some(job) = &mut self.job {
            job.change_speed(now, rates.rate(job.rate_parameter).max(0.05));
        }
        let drawn = self
            .draw
            .as_mut()
            .is_some_and(|draw| draw.advance(now, rates));
        self.advance(tmpl, table, code, serial, bank, now, out);
        let dt = self.last_update.map_or(0.0, |t| (now - t) as f32);
        self.last_update = Some(now);
        if inacc_tmpl.ads_sync_id.is_some() {
            let ads_speed = table.value_for_owner(code, param::ADS_SPEED_MULTIPLIER, ctx);
            let ready = drawn && !self.busy();
            inacc_state.equip_update(inacc_tmpl, ads_speed, ready, now, out);
        }
        if self.cooldown <= 0.0 {
            self.last_was_ready = true;
        } else {
            self.last_was_ready = false;
            self.cooldown -= dt;
        }
        let request = loop {
            if self.cooldown > 0.0 {
                return;
            }
            let Some(req) = self.queue.pop_front() else {
                return;
            };
            if now - req.backtrack.created < SHOT_TIMEOUT {
                break req;
            }
            out.push(Self::response(tmpl, self, &req));
            out.push(Self::rejection(tmpl, 1, 0));
            self.trace_rejection(
                shot_trace_enabled(),
                serial,
                tmpl.action,
                &req,
                "timed_out",
                None,
                now,
                drawn,
                inacc_state,
                out,
            );
        };
        if !self.cocked {
            out.push(Self::rejection(tmpl, 3, 0));
            self.trace_rejection(
                shot_trace_enabled(),
                serial,
                tmpl.action,
                &request,
                "not_cocked",
                None,
                now,
                drawn,
                inacc_state,
                out,
            );
            return;
        }
        if self.bolt_locked {
            out.push(Self::rejection(tmpl, 4, 0));
            self.trace_rejection(
                shot_trace_enabled(),
                serial,
                tmpl.action,
                &request,
                "bolt_locked",
                None,
                now,
                drawn,
                inacc_state,
                out,
            );
            return;
        }
        if self.busy() {
            out.push(Self::rejection(tmpl, 2, tmpl.reloader));
            self.trace_rejection(
                shot_trace_enabled(),
                serial,
                tmpl.action,
                &request,
                "module_busy",
                Some(tmpl.reloader),
                now,
                drawn,
                inacc_state,
                out,
            );
            return;
        }
        if self.chambered > 0 || (tmpl.open_bolt && self.magazine_ammo() > 0) {
            let fired = if tmpl.open_bolt {
                let n = self.magazine_ammo().min(tmpl.chamber_size);
                self.set_magazine_ammo(self.magazine_ammo() - n);
                // MagazineModule.ServerModifyAmmo resynchronizes the shared serial immediately.
                out.push(tmpl.magazine_sync(serial, self));
                n
            } else {
                std::mem::take(&mut self.chambered)
            };
            self.last_shot_at = Some(now);
            let rate = tmpl.fire_rate
                * table.value(code, param::FIRE_RATE_MULTIPLIER, ctx.scp1853_intensity);
            let between = 1.0 / rate.max(0.01);
            if self.last_was_ready {
                self.cooldown = between;
            } else {
                self.cooldown += between;
            }
            let mut w = NetworkWriter::new();
            sub(&mut w, tmpl.action, 3);
            w.write_u8(fired as u8);
            out.push(Effect::Rpc {
                to: To::AllButOwner,
                payload: w.into_bytes(),
            });
            tmpl.cycle(serial, self, out);
            audio_state.emit_gunshot(audio_tmpl, table, code, ctx.scp1853_intensity, out);
            // `PlayFire`: the gunshot definition matching ShotClipIdOverride and the
            // chambers fired, on the Weapons channel at the loudness-scaled range.
            if let Some(audio) = &tmpl.audio {
                let clip_id =
                    table.value(code, param::SHOT_CLIP_ID_OVERRIDE, ctx.scp1853_intensity) as i32;
                if let Some(effect) = audio.automatic_gunshot(
                    clip_id,
                    fired,
                    table.value(
                        code,
                        param::GUNSHOT_LOUDNESS_MULTIPLIER,
                        ctx.scp1853_intensity,
                    ),
                ) {
                    out.push(effect);
                }
            }
            let inaccuracy_deg =
                inacc_state.effective_inaccuracy(inacc_tmpl, tmpl.inaccuracy, table, code, ctx);
            inacc_state.on_shot_fired(inacc_tmpl, between);
            out.push(Effect::Shot(Shot {
                serial,
                item_type,
                ammo_type: tmpl.ammo_type,
                bullets: fired,
                backtrack: request.backtrack,
                damage: tmpl.damage
                    * table.value(code, param::DAMAGE_MULTIPLIER, ctx.scp1853_intensity),
                penetration: tmpl.penetration
                    * table.value(code, param::PENETRATION_MULTIPLIER, ctx.scp1853_intensity),
                full_damage_distance: tmpl.full_damage_distance,
                falloff_distance: tmpl.falloff_distance,
                inaccuracy: inaccuracy_deg,
                kind: ShotKind::default(),
            }));
        } else {
            self.cocked = false;
            out.push(tmpl.action_sync(self));
            let mut w = NetworkWriter::new();
            sub(&mut w, tmpl.action, 4);
            out.push(Effect::Rpc {
                to: To::All,
                payload: w.into_bytes(),
            });
            // `PlayDryFire`: the dry-fire clip on the DefaultSfx channel (12 m).
            if let (Some(audio), Some(index)) = (&tmpl.audio, tmpl.dry_fire_clip) {
                out.push(audio.clip(index, false, 1.0));
            }
        }
        out.push(Self::response(tmpl, self, &request));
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

    fn response(tmpl: &Template, s: &Self, req: &ShotRequest) -> Effect {
        let mut w = NetworkWriter::new();
        sub(&mut w, tmpl.action, 2);
        let diff = req.predicted_reserve as i32 - s.magazine_ammo();
        w.write_u8(req.correction_version)
            .write_bool(s.cocked)
            .write_i16(diff as i16);
        Effect::Rpc {
            to: To::Owner,
            payload: w.into_bytes(),
        }
    }

    fn rejection(tmpl: &Template, reason: u8, code: u8) -> Effect {
        let mut w = NetworkWriter::new();
        sub(&mut w, tmpl.action, 6);
        w.write_u8(reason).write_u8(code);
        Effect::Rpc {
            to: To::Owner,
            payload: w.into_bytes(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_rejection(
        &self,
        enabled: bool,
        serial: u16,
        action: u8,
        request: &ShotRequest,
        reason: &str,
        blocked_module: Option<u8>,
        now: f64,
        drawn: bool,
        ads: &inaccuracy::State,
        out: &mut Vec<Effect>,
    ) {
        if !enabled {
            return;
        }
        let blocked_module = blocked_module.map_or_else(|| "none".to_owned(), |id| id.to_string());
        let animation = self.job.as_ref().map(|job| (job.kind, job.elapsed(now)));
        out.push(Effect::Log(format!(
            "shot rejected reason={reason} command_id={} action_sync={action} blocked_sync={blocked_module} \
             serial={serial} now={now:.3} received_at={:.3} correction_version={} \
             magazine={} magazine_inserted={} chamber={} cocked={} bolt_locked={} \
             last_shot_at={:?} cooldown={:.3} queued={} draw_ready={drawn} \
             animation={animation:?} ads_target={} ads_amount={:.3}",
            request.command_id,
            request.backtrack.created,
            request.correction_version,
            self.magazine_ammo(),
            self.magazine_inserted(),
            self.chambered,
            self.cocked,
            self.bolt_locked,
            self.last_shot_at,
            self.cooldown,
            self.queue.len(),
            ads.ads_target(),
            ads.ads_amount(),
        )));
    }
}

#[cfg(test)]
mod trace_tests {
    use super::*;
    use crate::waypoints::RelativePosition;

    #[test]
    fn shot_rejection_trace_is_opt_in_and_correlates_the_request() {
        const TEST_SERIAL: u16 = 42;
        const TEST_ACTION_SYNC_ID: u8 = 0;
        const TEST_RELOADER_SYNC_ID: u8 = 1;
        let state = State {
            magazine: 12,
            chambered: 1,
            cocked: true,
            bolt_locked: false,
            job: None,
            queue: VecDeque::new(),
            cooldown: 0.25,
            last_was_ready: false,
            last_update: None,
            last_shot_at: Some(8.5),
            next_command_id: 7,
            draw: None,
            pending_voice: Vec::new(),
        };
        let request = ShotRequest {
            command_id: 7,
            predicted_reserve: 10,
            correction_version: 3,
            backtrack: Backtrack {
                owner_position: RelativePosition::NONE,
                owner_rotation: [0.0, 0.0, 0.0, 1.0],
                target: 0,
                target_position: RelativePosition::NONE,
                created: 9.0,
            },
        };
        let ads = inaccuracy::State::default();
        let mut out = Vec::new();
        state.trace_rejection(
            false,
            TEST_SERIAL,
            TEST_ACTION_SYNC_ID,
            &request,
            "module_busy",
            Some(TEST_RELOADER_SYNC_ID),
            9.5,
            true,
            &ads,
            &mut out,
        );
        assert!(out.is_empty());
        state.trace_rejection(
            true,
            TEST_SERIAL,
            TEST_ACTION_SYNC_ID,
            &request,
            "module_busy",
            Some(TEST_RELOADER_SYNC_ID),
            9.5,
            true,
            &ads,
            &mut out,
        );
        let [Effect::Log(line)] = out.as_slice() else {
            panic!("expected one diagnostic log");
        };
        for expected in [
            "reason=module_busy",
            "command_id=7",
            "action_sync=0",
            "blocked_sync=1",
            "serial=42",
            "received_at=9.000",
            "correction_version=3",
            "magazine=11",
            "chamber=1",
            "last_shot_at=Some(8.5)",
            "draw_ready=true",
            "ads_target=false",
        ] {
            assert!(line.contains(expected), "missing {expected}: {line}");
        }
    }
}
