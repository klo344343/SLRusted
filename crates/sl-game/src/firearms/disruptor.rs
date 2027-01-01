//! 3-X Molecular Disruptor (`ParticleDisruptor`, `DisruptorActionModule`, `DisruptorHitregModule`,
//! `DisruptorModeSelector`, `DisruptorAdsModule`, `MagazineModule` internal energy).
//!
//! One trigger request spends one charge and starts a firing animation whose shot times
//! (`_singleShotTimes` / `_rapidShotTimes`) enqueue server shot tickets; each ticket waits
//! up to 0.07 s for the client's `CmdConfirmDischarge` backtrack before firing anyway.
//! The animation's `EndShootingAnimation` event marks the serial reload-required; the
//! reload clip's `FinishReloading` clears it. A last charge plays the break clip, whose
//! `ServerDestroyItem` event destroys the weapon.

use std::collections::VecDeque;

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};

use crate::hume_shield::HumeProvider;
use crate::motor::MobilityModifiers;

use super::attachments::{AttachmentTable, param};
use super::audio::AudioTemplate;
use super::audio_penalty;
use super::inaccuracy;
use super::types::{
    AddReason, AmmoBank, Backtrack, DisruptorExplosion, DropAction, Effect, OwnerContext,
    RawFirearm, Shot, ShotKind, To, field, float, sub,
};

/// `DisruptorActionModule.MessageType`.
pub(crate) mod msg {
    pub const RPC_REQUIRE_RELOAD_TRUE: u8 = 0;
    pub const RPC_REQUIRE_RELOAD_FALSE: u8 = 1;
    pub const RPC_REQUIRE_RELOAD_FULL_RESYNC: u8 = 2;
    pub const RPC_START_FIRING: u8 = 3;
    #[allow(dead_code)] // sent only when a plugin blocks the shot; no plugin API yet
    pub const RPC_STOP_FIRING: u8 = 4;
    pub const RPC_ON_SHOT: u8 = 5;
    pub const CMD_REQUEST_START_FIRING: u8 = 6;
    pub const CMD_CONFIRM_DISCHARGE: u8 = 7;
}

/// `DisruptorActionModule.FiringState`.
pub mod firing_state {
    pub const NONE: u8 = 0;
    pub const FIRING_RAPID: u8 = 1;
    pub const FIRING_SINGLE: u8 = 2;
}

/// `DisruptorActionModule.ShotTicketTimeout`.
const SHOT_TICKET_TIMEOUT: f64 = 0.07;
/// `DisruptorModeSelector.SwitchCooldown`.
const MODE_SWITCH_COOLDOWN: f64 = 0.4;

/// `DisruptorAudioModule.FiringModeAudio`: the four clips registered in `Cache` order
/// (action normal/last, then firing normal/last).
#[derive(Clone, Copy, Debug, Default)]
struct FiringModeAudio {
    action_normal: u8,
    action_last: u8,
    firing_normal: u8,
    firing_last: u8,
}

impl FiringModeAudio {
    /// `FiringModeAudio.Play`: `(firing clip, action clip)` for the current charge.
    fn clip_indices(self, last: bool) -> (u8, u8) {
        if last {
            (self.firing_last, self.action_last)
        } else {
            (self.firing_normal, self.action_normal)
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct GroundTemplate {
    pub muzzle: [f32; 3],
    pub direction: [f32; 3],
    pub single_force: f32,
    pub rapid_force: f32,
    pub torque: f32,
    pub break_duration: f64,
    pub hitreg: u8,
}

#[derive(Clone, Debug)]
pub(crate) struct GroundSequence {
    firing: u8,
    remaining: VecDeque<f64>,
    broken_at: Option<f64>,
}

#[derive(Clone, Debug)]
pub(crate) struct GroundFrame {
    pub shots: Vec<u8>,
    pub broken: bool,
    pub retired: bool,
    pub unlock: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Template {
    pub action: u8,
    pub reloader: u8,
    pub mode_selector: u8,
    pub ammo_type: i32,
    pub damage: f32,
    pub penetration: f32,
    pub full_damage_distance: f32,
    pub falloff_distance: f32,
    pub inaccuracy: f32,
    magazine: u8,
    capacity: i32,
    single_shot_times: Vec<f32>,
    rapid_shot_times: Vec<f32>,
    single_damage: f32,
    single_falloff: f32,
    single_division: f32,
    single_thickness: f32,
    rapid_damage: f32,
    rapid_falloff: f32,
    explosion: Option<DisruptorExplosion>,
    /// The shoot/break clip lengths (the firing state ends with `EndShootingAnimation` or
    /// `ServerDestroyItem`; both are timed from the extracted animator events).
    shoot_single_end: f32,
    shoot_rapid_end: f32,
    break_single_destroy: f32,
    break_rapid_destroy: f32,
    reload_finish: f32,
    battery_drop: Option<(f32, u8, bool)>,
    audio: Option<AudioTemplate>,
    pub(crate) ground: Option<GroundTemplate>,
    single_audio: FiringModeAudio,
    rapid_audio: FiringModeAudio,
}

impl Template {
    pub(crate) fn parse(
        _item_type: i32,
        raw: &RawFirearm,
        _item_fields: &serde_json::Value,
    ) -> Option<Self> {
        let action = raw.subcomponent_index(".DisruptorActionModule")?;
        let magazine = raw.subcomponent_index(".MagazineModule")?;
        let hitreg = raw.subcomponent_index(".DisruptorHitregModule")?;
        let mode_selector = raw.subcomponent_index(".DisruptorModeSelector")?;
        let a = &raw.subcomponents[action].fields;
        let m = &raw.subcomponents[magazine].fields;
        let h = &raw.subcomponents[hitreg].fields;
        let times = |v: &serde_json::Value| -> Option<Vec<f32>> {
            v.as_array()?
                .iter()
                .map(|t| Some(t.as_f64()? as f32))
                .collect()
        };
        // The single-shot explosion settings (`ExplosionGrenade` prefab reference).
        let explosion = {
            let ex = &h["_singleShotExplosionSettings"];
            let f = &ex["fields"];
            let curve = |name: &str| -> Option<sl_mapgen::data::AnimationCurveData> {
                serde_json::from_value(ex["curves"][name].clone()).ok()
            };
            Some(DisruptorExplosion {
                max_radius: float(&f["MaxRadius"])?,
                scp_damage_multiplier: float(&f["ScpDamageMultiplier"])?,
                shield_multiplier: float(&f["_humeShieldMultipler"])?,
                force: float(&f["_rigidbodyBaseForce"])?,
                lift: float(&f["_rigidbodyLiftForce"])?,
                detection_mask: f["DetectionMask"].as_u64()? as u32,
                burned_duration: float(&f["_burnedDuration"])?,
                deafened_duration: float(&f["_deafenedDuration"])?,
                concussed_duration: float(&f["_concussedDuration"])?,
                min_duration: float(&f["_minimalDuration"])?,
                damage_curve: curve("_playerDamageOverDistance")?,
                duration_curve: curve("_effectDurationOverDistance")?,
                door_curve: curve("_doorDamageOverDistance"),
            })
        };
        // Animation event times: EndShootingAnimation / ServerDestroyItem / FinishReloading.
        let event_time = |method: &str, clip_prefix: &str| -> Option<f32> {
            let animator = raw.animator.as_ref()?;
            for e in &raw.events {
                if !e.calls.iter().any(|c| c.method == method) {
                    continue;
                }
                let clip = e.clip.as_ref()?;
                if !clip.name.starts_with(clip_prefix) {
                    continue;
                }
                let _ = animator;
                return Some(e.frame / clip.sample_rate.max(1.0));
            }
            None
        };
        let mut audio = AudioTemplate::parse(raw, &[], Vec::new());
        // `DisruptorAudioModule.OnInit`: base registers `_eventClips`, then this module
        // registers the single-shot and rapid-fire clips in `AllClips` order.
        let (single_audio, rapid_audio) = if let Some(registry) = audio.as_mut() {
            let index = raw.subcomponent_index(".DisruptorAudioModule")?;
            let clips = &raw.subcomponents[index].fields;
            let registered = registry.register_late(&[
                &clips["_singleShotAudio"]["ClipActionNormal"],
                &clips["_singleShotAudio"]["ClipActionLast"],
                &clips["_singleShotAudio"]["ClipFiringNormal"],
                &clips["_singleShotAudio"]["ClipFiringLast"],
                &clips["_rapidFireAudio"]["ClipActionNormal"],
                &clips["_rapidFireAudio"]["ClipActionLast"],
                &clips["_rapidFireAudio"]["ClipFiringNormal"],
                &clips["_rapidFireAudio"]["ClipFiringLast"],
            ])?;
            let [
                single_action_normal,
                single_action_last,
                single_firing_normal,
                single_firing_last,
                rapid_action_normal,
                rapid_action_last,
                rapid_firing_normal,
                rapid_firing_last,
            ] = registered.as_slice()
            else {
                return None;
            };
            (
                FiringModeAudio {
                    action_normal: *single_action_normal,
                    action_last: *single_action_last,
                    firing_normal: *single_firing_normal,
                    firing_last: *single_firing_last,
                },
                FiringModeAudio {
                    action_normal: *rapid_action_normal,
                    action_last: *rapid_action_last,
                    firing_normal: *rapid_firing_normal,
                    firing_last: *rapid_firing_last,
                },
            )
        } else {
            (FiringModeAudio::default(), FiringModeAudio::default())
        };
        let reload_finish = event_time("FinishReloading", "reload")?;
        let battery_drop = (|| {
            let time = event_time("ServerDropBatteryConditionally", "reload")?;
            if !time.is_finite() || !reload_finish.is_finite() || time < 0.0 || time > reload_finish
            {
                return None;
            }
            let index = raw.subcomponent_index(".ClutterDroppingModule")?;
            let requires_empty =
                raw.subcomponents[index].fields["server_magazine_drop"]["requires_empty"]
                    .as_bool()?;
            Some((time, u8::try_from(index).ok()?, requires_empty))
        })();
        Some(Self {
            action: action as u8,
            reloader: action as u8,
            mode_selector: mode_selector as u8,
            ammo_type: m["_ammoType"].as_i64().unwrap_or(-1) as i32,
            damage: float(field(h, "BaseDamage"))?,
            penetration: float(field(h, "BasePenetration"))?,
            full_damage_distance: float(field(h, "FullDamageDistance"))?,
            falloff_distance: float(field(h, "DamageFalloffDistance"))?,
            inaccuracy: float(field(h, "BaseBulletInaccuracy"))?,
            magazine: magazine as u8,
            capacity: m["_defaultCapacity"].as_i64()? as i32,
            single_shot_times: times(&a["_singleShotTimes"])?,
            rapid_shot_times: times(&a["_rapidShotTimes"])?,
            single_damage: float(&h["_singleShotBaseDamage"])?,
            single_falloff: float(&h["_singleShotFalloffDistance"])?,
            single_division: float(&h["_singleShotDivisionPerTarget"])?,
            single_thickness: float(&h["_singleShotThickness"])?,
            rapid_damage: float(&h["_rapidFireBaseDamage"])?,
            rapid_falloff: float(&h["_rapidFireFalloffDistance"])?,
            explosion,
            shoot_single_end: event_time("EndShootingAnimation", "shoot_single")?,
            shoot_rapid_end: event_time("EndShootingAnimation", "shoot_rapid")?,
            break_single_destroy: event_time("ServerDestroyItem", "break_single")?,
            break_rapid_destroy: event_time("ServerDestroyItem", "break_rapid")?,
            reload_finish,
            battery_drop,
            audio,
            ground: (|| {
                let wm = raw.worldmodel.as_ref()?;
                let barrel = wm.barrel_tip.as_ref()?;
                let ext = wm.action_extension.as_ref()?;
                let speed = float(&ext["_breakingSpeed"])?;
                let threshold = float(&ext["_breakingDestroyThreshold"])?;
                if speed <= 0.0 || threshold < 0.0
                    || !barrel.local_position.iter().chain(barrel.local_direction.iter()).all(|x| x.is_finite())
                    || barrel.local_direction.iter().all(|x| *x == 0.0)
                {
                    return None;
                }
                Some(GroundTemplate {
                    muzzle: barrel.local_position,
                    direction: barrel.local_direction,
                    single_force: float(&ext["_singleShotForce"])?,
                    rapid_force: float(&ext["_rapidFireForce"])?,
                    torque: float(&ext["_torqueMultiplier"])?,
                    break_duration: f64::from(threshold / speed),
                    hitreg: hitreg as u8,
                })
            })(),
            single_audio,
            rapid_audio,
        })
    }

    pub fn ammo_max(&self, table: &AttachmentTable, code: u32) -> i32 {
        self.capacity + table.value(code, param::MAGAZINE_CAPACITY_MODIFIER, 0) as i32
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

    fn require_reload_rpc(&self, required: bool) -> Effect {
        let mut w = NetworkWriter::new();
        sub(
            &mut w,
            self.action,
            if required {
                msg::RPC_REQUIRE_RELOAD_TRUE
            } else {
                msg::RPC_REQUIRE_RELOAD_FALSE
            },
        );
        Effect::Rpc {
            to: To::All,
            payload: w.into_bytes(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    /// `MagazineModule.SyncData`: zero for absent, otherwise one plus remaining charges.
    magazine: i32,
    /// `DisruptorModeSelector.SingleShotSelected` (server mirror of the client's choice).
    single_selected: bool,
    mode_switch_at: f64,
    /// `CurFiringState` and `_firingElapsed`.
    firing: u8,
    last_active: u8,
    firing_elapsed: f32,
    /// Whether the current clip is the break variant (last charge).
    breaking: bool,
    /// `ReloadRequiredSerials` membership.
    reload_required: bool,
    reload_elapsed: f32,
    battery_dropped: bool,
    /// `_shotTickets`: creation times of shots the animation owed.
    tickets: VecDeque<f64>,
    /// `_receivedShots`: client discharge confirmations.
    received: VecDeque<Backtrack>,
    destroy_pending: bool,
    pub(crate) ground: Option<GroundSequence>,
    last_update: Option<f64>,
}

impl State {
    /// The server's mirror of `DisruptorModeSelector.SingleShotSelected`.
    pub fn single_selected(&self) -> bool {
        self.single_selected
    }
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
        _bank: &mut dyn AmmoBank,
        out: &mut Vec<Effect>,
    ) -> Self {
        let mut state = Self::default();
        if matches!(
            reason,
            AddReason::MapPickup | AddReason::AdminCommand | AddReason::Scp914
        ) {
            state.on_scp914_recharge(tmpl, table, serial, code, out);
        }
        state
    }

    pub fn magazine_ammo(&self) -> i32 {
        (self.magazine - 1).max(0)
    }

    pub fn chambered(&self) -> i32 {
        0
    }

    pub fn cocked(&self) -> bool {
        false
    }

    /// `DisruptorActionModule.IsBusy`: firing or reload-required.
    pub fn busy(&self) -> bool {
        self.firing != firing_state::NONE || self.reload_required
    }

    /// `ParticleDisruptor.AllowHolster`: firing prohibits switching, independent of ammo.
    /// An empty idle weapon may be holstered; dropping it instead destroys it.
    pub fn allow_holster(&self, _tmpl: &Template) -> bool {
        self.firing == firing_state::NONE
    }

    /// `ParticleDisruptor.ServerDropItem`: DeleteOnDrop destroys the item instead.
    pub fn on_before_drop(&self, _tmpl: &Template) -> DropAction {
        if self.magazine_ammo() == 0 && self.firing == firing_state::NONE {
            DropAction::Destroy
        } else {
            DropAction::SpawnPickup
        }
    }

    pub fn extra_mobility(&self, _tmpl: &Template) -> MobilityModifiers {
        MobilityModifiers::default()
    }

    pub fn hume_provider(&self, _tmpl: &Template) -> Option<HumeProvider> {
        None
    }

    pub fn resync(&self, tmpl: &Template, serial: u16, out: &mut Vec<Effect>) {
        out.push(tmpl.magazine_sync(serial, self.magazine));
        if self.reload_required {
            out.push(tmpl.require_reload_rpc(true));
        }
        // `DisruptorModeSelector`: the current mode to the new owner (bool only).
        let mut w = NetworkWriter::new();
        w.write_u8(tmpl.mode_selector)
            .write_bool(self.single_selected);
        out.push(Effect::Rpc {
            to: To::All,
            payload: w.into_bytes(),
        });
    }

    /// `ParticleDisruptor.ServerSendBrokenRpc`: the main-component (255) broken marker.
    pub fn broken_rpc(serial: u16) -> Effect {
        let mut w = NetworkWriter::new();
        w.write_u8(u8::MAX).write_u16(serial);
        Effect::Rpc {
            to: To::All,
            payload: w.into_bytes(),
        }
    }

    pub fn new_player_sync_batch(
        tmpl: &Template,
        item_type: i32,
        list: &[(u16, &Self)],
        out: &mut Vec<(u16, i32, Vec<u8>)>,
    ) {
        let mut w = NetworkWriter::new();
        w.write_u8(tmpl.magazine);
        for &(serial, state) in list {
            w.write_u16(serial).write_i32(state.magazine);
        }
        out.push((0, item_type, w.into_bytes()));
        // `RpcRequireReloadFullResync`.
        let mut w = NetworkWriter::new();
        sub(&mut w, tmpl.action, msg::RPC_REQUIRE_RELOAD_FULL_RESYNC);
        for &(serial, state) in list {
            if state.reload_required {
                w.write_u16(serial);
            }
        }
        out.push((0, item_type, w.into_bytes()));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_equipped(
        &mut self,
        tmpl: &Template,
        _table: &AttachmentTable,
        serial: u16,
        _code: u32,
        _scp1853: u8,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        self.last_update = Some(now);
        self.received.clear();
        out.push(tmpl.magazine_sync(serial, self.magazine));
    }

    /// Capture the remaining animation events at native OnRemoved, before OnHolstered
    /// clears the equipped action state. Pickup lock lasts through this sequence.
    pub(crate) fn prepare_ground_drop(&mut self, tmpl: &Template, now: f64) {
        if self.firing == firing_state::NONE || tmpl.ground.is_none() {
            return;
        }
        let times = if self.firing == firing_state::FIRING_SINGLE {
            &tmpl.single_shot_times
        } else {
            &tmpl.rapid_shot_times
        };
        let remaining = times.iter()
            .filter(|&&t| t >= self.firing_elapsed)
            .map(|&t| now + f64::from(t - self.firing_elapsed))
            .collect();
        self.ground = Some(GroundSequence {
            firing: self.firing,
            remaining,
            broken_at: None,
        });
    }

    pub(crate) fn advance_ground(&mut self, tmpl: &Template, now: f64) -> Option<GroundFrame> {
        let data = tmpl.ground.as_ref()?;
        let sequence = self.ground.as_mut()?;
        let mut frame = GroundFrame { shots: Vec::new(), broken: false, retired: false, unlock: false };
        while sequence.remaining.front().is_some_and(|&deadline| deadline <= now) {
            sequence.remaining.pop_front();
            frame.shots.push(sequence.firing);
        }
        if sequence.remaining.is_empty() {
            if self.magazine <= 1 {
                match sequence.broken_at {
                    Some(at) if now > at + data.break_duration => frame.retired = true,
                    Some(_) => {},
                    None => {
                        sequence.broken_at = Some(now);
                        frame.broken = true;
                    }
                }
            } else {
                frame.unlock = true;
            }
        }
        if frame.retired || frame.unlock {
            self.ground = None;
        }
        Some(frame)
    }

    pub(crate) fn pickup_rpc(tmpl: &Template, serial: u16, state: u8) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        w.write_u8(tmpl.ground.as_ref().expect("ground template").hitreg)
            .write_u16(serial)
            .write_u8(state);
        w.into_bytes()
    }

    pub(crate) fn pickup_shot(tmpl: &Template, serial: u16, state: u8) -> Shot {
        let single = state == firing_state::FIRING_SINGLE;
        let (damage, falloff) = if single {(tmpl.single_damage, tmpl.single_falloff)} else {(tmpl.rapid_damage, tmpl.rapid_falloff)};
        let origin = crate::waypoints::RelativePosition { waypoint: 0, x: 0, y: 0, z: 0, out_of_range: false };
        Shot {
            serial,
            item_type: crate::inventory::item::PARTICLE_DISRUPTOR,
            ammo_type: tmpl.ammo_type,
            bullets: 1,
            backtrack: Backtrack { owner_position: origin, owner_rotation: [0.0,0.0,0.0,1.0], target: 0, target_position: origin, created: 0.0 },
            damage,
            penetration: tmpl.penetration,
            full_damage_distance: tmpl.full_damage_distance,
            falloff_distance: falloff,
            inaccuracy: 0.0,
            kind: ShotKind::Disruptor {
                firing_state: state,
                radius: tmpl.single_thickness,
                range: tmpl.full_damage_distance + falloff,
                explosion: single.then(|| tmpl.explosion.clone()).flatten(),
                division_per_target: tmpl.single_division,
            },
        }
    }

    pub fn on_holstered(&mut self, tmpl: &Template, _serial: u16, out: &mut Vec<Effect>) {
        // Ground sequences are captured separately before this equipped-state cleanup.
        if self.firing != firing_state::NONE {
            self.reload_required = true;
            out.push(Effect::ReloadPhase {
                phase: 0,
                unloading: false,
            });
            out.push(tmpl.require_reload_rpc(true));
        }
        self.firing = firing_state::NONE;
        self.tickets.clear();
        self.received.clear();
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
        // `MagazineModule.OnAttachmentsApplied` (the Disruptor has no attachment slots in
        // 14.2.9, but keep the invariant for extracted overrides).
        let max = tmpl.ammo_max(table, new_code);
        if self.magazine_ammo() > max {
            self.magazine = max + 1;
            out.push(tmpl.magazine_sync(serial, self.magazine));
        }
        let _ = bank;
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
        _bank: &mut dyn AmmoBank,
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) -> Result<bool, ReadError> {
        if sync_id == tmpl.action {
            let header = r.read_u8()?;
            match header {
                msg::CMD_REQUEST_START_FIRING => {
                    let single = r.read_bool()?;
                    if r.remaining() != 0 {
                        return Err(ReadError::InvalidData("trailing start-firing command"));
                    }
                    self.start_firing(tmpl, table, serial, item_type, code, ctx, single, now, out);
                }
                msg::CMD_CONFIRM_DISCHARGE => {
                    let backtrack = Backtrack::read(r, now)?;
                    self.received.push_back(backtrack);
                    self.update_shot_requests(tmpl, table, serial, item_type, code, ctx, now, out);
                }
                _ => return Ok(true),
            }
            return Ok(true);
        }
        if sync_id == tmpl.mode_selector {
            let single = r.read_bool()?;
            if r.remaining() != 0 {
                return Err(ReadError::InvalidData("trailing mode command"));
            }
            // `DisruptorModeSelector.ServerProcessCmd`: echo the new mode to everyone
            // (the module writes just the bool, no subheader).
            self.single_selected = single;
            self.mode_switch_at = now + MODE_SWITCH_COOLDOWN;
            let mut w = NetworkWriter::new();
            w.write_u8(tmpl.mode_selector).write_bool(single);
            out.push(Effect::Rpc {
                to: To::All,
                payload: w.into_bytes(),
            });
            return Ok(true);
        }
        Ok(false)
    }

    #[allow(clippy::too_many_arguments)]
    fn start_firing(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        serial: u16,
        _item_type: i32,
        code: u32,
        ctx: &OwnerContext,
        single: bool,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        // `ServerProcessStartCmd`: not reloading, not firing, charges remain.
        if self.reload_required || self.firing != firing_state::NONE || self.magazine_ammo() == 0 {
            return;
        }
        let last = self.magazine_ammo() == 1;
        let mut w = NetworkWriter::new();
        sub(&mut w, tmpl.action, msg::RPC_START_FIRING);
        w.write_bool(single).write_bool(last);
        out.push(Effect::Rpc {
            to: To::All,
            payload: w.into_bytes(),
        });
        self.magazine -= 1;
        out.push(tmpl.magazine_sync(serial, self.magazine));
        self.firing = if single {
            firing_state::FIRING_SINGLE
        } else {
            firing_state::FIRING_RAPID
        };
        self.last_active = self.firing;
        self.breaking = last;
        self.firing_elapsed = 0.0;
        self.last_update = Some(now);
        // `DisruptorAudioModule.PlayDisruptorShot`: the firing clip on the Weapons channel
        // and the action clip on NoDucking at 15 m.
        if let Some(audio) = &tmpl.audio {
            let mode = if single {
                tmpl.single_audio
            } else {
                tmpl.rapid_audio
            };
            let (firing, action) = mode.clip_indices(last);
            out.push(audio.gunshot(
                firing,
                table.value(
                    code,
                    param::GUNSHOT_LOUDNESS_MULTIPLIER,
                    ctx.scp1853_intensity,
                ),
            ));
            out.push(Effect::Audio(super::types::AudioRequest {
                sync_id: audio.sync_id,
                clip_index: action,
                channel: super::audio::channel::NO_DUCKING,
                range: 15.0,
                pitch: 1.0,
            }));
        }
    }

    /// `ServerUpdateShotRequests`: pair animation tickets with client confirmations;
    /// a ticket older than 0.07 s fires without a backtrack.
    #[allow(clippy::too_many_arguments)]
    fn update_shot_requests(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        serial: u16,
        item_type: i32,
        code: u32,
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        while let Some(&created) = self.tickets.front() {
            let backtrack = match self.received.pop_front() {
                Some(b) => Some(b),
                None if now - created >= SHOT_TICKET_TIMEOUT => None,
                None => return,
            };
            self.tickets.pop_front();
            self.server_fire(tmpl, table, serial, item_type, code, ctx, backtrack, out);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn server_fire(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        serial: u16,
        item_type: i32,
        code: u32,
        ctx: &OwnerContext,
        backtrack: Option<Backtrack>,
        out: &mut Vec<Effect>,
    ) {
        let state = self.last_active;
        let mut w = NetworkWriter::new();
        sub(&mut w, tmpl.action, msg::RPC_ON_SHOT);
        w.write_u8(state);
        out.push(Effect::Rpc {
            to: To::AllButOwner,
            payload: w.into_bytes(),
        });
        let Some(backtrack) = backtrack else {
            // No confirmation arrived: the shot still happens (the original fires with a
            // null primary target from the owner's current camera); without a backtrack
            // there is no ray to trace, so only the RPC above goes out.
            return;
        };
        let (damage, falloff) = match state {
            firing_state::FIRING_SINGLE => (tmpl.single_damage, tmpl.single_falloff),
            firing_state::FIRING_RAPID => (tmpl.rapid_damage, tmpl.rapid_falloff),
            _ => return,
        };
        out.push(Effect::Shot(Shot {
            serial,
            item_type,
            ammo_type: tmpl.ammo_type,
            bullets: 1,
            backtrack,
            damage: damage * table.value(code, param::DAMAGE_MULTIPLIER, ctx.scp1853_intensity),
            penetration: tmpl.penetration,
            full_damage_distance: tmpl.full_damage_distance,
            falloff_distance: falloff,
            inaccuracy: tmpl.inaccuracy,
            kind: ShotKind::Disruptor {
                firing_state: state,
                radius: tmpl.single_thickness,
                range: tmpl.full_damage_distance + falloff,
                explosion: (state == firing_state::FIRING_SINGLE)
                    .then(|| tmpl.explosion.clone())
                    .flatten(),
                division_per_target: tmpl.single_division,
            },
        }));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn equip_update(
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
        _bank: &mut dyn AmmoBank,
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        let dt = self.last_update.map_or(0.0, |t| (now - t) as f32);
        self.last_update = Some(now);
        // `UpdateAction`: the shot times inside the firing clip enqueue tickets.
        if self.firing != firing_state::NONE {
            let times = match self.firing {
                firing_state::FIRING_SINGLE => &tmpl.single_shot_times,
                _ => &tmpl.rapid_shot_times,
            };
            let next = self.firing_elapsed + dt;
            for &t in times {
                if t > self.firing_elapsed && t <= next {
                    self.tickets.push_back(now);
                }
            }
            self.firing_elapsed = next;
            let end = match (self.firing, self.breaking) {
                (firing_state::FIRING_SINGLE, false) => tmpl.shoot_single_end,
                (firing_state::FIRING_SINGLE, true) => tmpl.break_single_destroy,
                (_, false) => tmpl.shoot_rapid_end,
                (_, true) => tmpl.break_rapid_destroy,
            };
            if self.firing_elapsed >= end {
                if self.breaking {
                    // `ServerDestroyItem`: the break clip ends the weapon.
                    self.destroy_pending = true;
                    out.push(Self::broken_rpc(serial));
                    out.push(Effect::DestroyItem);
                } else {
                    // `EndShootingAnimation`: reload required.
                    self.reload_required = true;
                    out.push(Effect::ReloadPhase {
                        phase: 0,
                        unloading: false,
                    });
                    out.push(tmpl.require_reload_rpc(true));
                }
                self.firing = firing_state::NONE;
                self.firing_elapsed = 0.0;
            }
        } else if self.reload_required {
            self.advance_reload(tmpl, dt, out);
        }
        self.update_shot_requests(tmpl, table, serial, item_type, code, ctx, now, out);
    }

    fn advance_reload(&mut self, tmpl: &Template, dt: f32, out: &mut Vec<Effect>) {
        self.reload_elapsed += dt;
        if let Some((at, sync_id, requires_empty)) = tmpl.battery_drop
            && !self.battery_dropped
            && self.reload_elapsed >= at
        {
            self.battery_dropped = true;
            if !requires_empty || self.magazine_ammo() == 0 {
                out.push(Effect::DropMagazineClutter { sync_id });
            }
        }
        if self.reload_elapsed >= tmpl.reload_finish {
            self.reload_required = false;
            self.reload_elapsed = 0.0;
            self.battery_dropped = false;
            out.push(Effect::ReloadPhase {
                phase: 1,
                unloading: false,
            });
            out.push(tmpl.require_reload_rpc(false));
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

    /// `MagazineModule.ServerProcessScp914Creation` / `DisruptorItemProcessor` Fine/VeryFine:
    /// the charges refill to the capacity, the serial is kept.
    pub fn on_scp914_recharge(
        &mut self,
        tmpl: &Template,
        table: &AttachmentTable,
        serial: u16,
        code: u32,
        out: &mut Vec<Effect>,
    ) {
        self.magazine = tmpl.ammo_max(table, code) + 1;
        if self.reload_required {
            out.push(Effect::ReloadPhase {
                phase: 1,
                unloading: false,
            });
        }
        self.reload_required = false;
        self.reload_elapsed = 0.0;
        self.battery_dropped = false;
        out.push(tmpl.magazine_sync(serial, self.magazine));
        out.push(tmpl.require_reload_rpc(false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropped_charge_keeps_native_single_event_and_sends_template_rpc_once() {
        let template = Template {
            single_shot_times: vec![2.5],
            ground: Some(GroundTemplate {
                muzzle: [0.0,0.0,-0.5], direction: [0.0,0.0,-1.0],
                single_force: 90.0, rapid_force: 30.0, torque: 4.0,
                break_duration: 0.65, hitreg: 3,
            }),
            ..Default::default()
        };
        let mut state = State { magazine: 3, firing: firing_state::FIRING_SINGLE, firing_elapsed: 1.0, ..Default::default() };
        state.prepare_ground_drop(&template, 10.0);
        let mut effects = Vec::new();
        state.on_holstered(&template, 42, &mut effects);
        assert!(effects.iter().all(|effect| !matches!(effect, Effect::Audio(_))));
        assert_eq!(state.firing, firing_state::NONE);
        assert!(state.ground.is_some());
        assert!(state.advance_ground(&template, 11.49).unwrap().shots.is_empty());
        let frame = state.advance_ground(&template, 11.5).unwrap();
        assert_eq!(frame.shots, [firing_state::FIRING_SINGLE]);
        assert!(frame.unlock);
        assert!(!frame.broken);
        assert_eq!(State::pickup_rpc(&template,42,frame.shots[0]), [3,42,0,firing_state::FIRING_SINGLE]);
        assert!(state.advance_ground(&template, 12.0).is_none());
    }

    #[test]
    fn dropped_last_charge_waits_for_dissolve_and_does_not_repeat_shot() {
        let template = Template {
            rapid_shot_times: vec![1.0,1.25,1.5],
            ground: Some(GroundTemplate {
                muzzle: [0.0;3], direction: [0.0,0.0,-1.0],
                single_force: 90.0, rapid_force: 30.0, torque: 4.0,
                break_duration: 0.65, hitreg: 3,
            }),
            ..Default::default()
        };
        let mut state = State { magazine: 1, firing: firing_state::FIRING_RAPID, firing_elapsed: 1.1, ..Default::default() };
        state.prepare_ground_drop(&template, 10.0);
        state.on_holstered(&template, 42, &mut Vec::new());
        assert!(state.advance_ground(&template, 10.1).unwrap().shots.is_empty());
        assert_eq!(state.advance_ground(&template,10.16).unwrap().shots.len(),1);
        let last = state.advance_ground(&template,10.41).unwrap();
        assert_eq!(last.shots.len(),1);
        assert!(last.broken);
        assert!(!last.unlock);
        let midway = state.advance_ground(&template,11.0).unwrap();
        assert!(!midway.retired && !midway.broken && midway.shots.is_empty());
        assert!(state.advance_ground(&template,11.1).unwrap().retired);
        assert!(state.advance_ground(&template,12.0).is_none());
    }

    #[test]
    fn empty_disruptor_can_holster_but_is_destroyed_on_drop() {
        let template = Template::default();
        for magazine in [0, 1, 5] {
            let mut state = State { magazine, ..Default::default() };
            assert!(state.allow_holster(&template));
            assert_eq!(
                state.on_before_drop(&template),
                if magazine > 1 { DropAction::SpawnPickup } else { DropAction::Destroy }
            );
            state.firing = 1;
            assert!(!state.allow_holster(&template));
            assert_eq!(state.on_before_drop(&template), DropAction::SpawnPickup);
        }
    }

    #[test]
    fn pb2_disruptor_battery_drop_once_per_reload() {
        let at = 95.0 / 60.0;
        let tmpl = Template {
            reload_finish: 325.0 / 60.0,
            battery_drop: Some((at, 3, false)),
            ..Default::default()
        };
        let mut state = State {
            magazine: 5,
            reload_required: true,
            ..Default::default()
        };
        let mut out = Vec::new();
        let drops = |effects: &[Effect]| {
            effects
                .iter()
                .filter(|e| matches!(e, Effect::DropMagazineClutter { sync_id: 3 }))
                .count()
        };
        state.advance_reload(&tmpl, 0.5, &mut out);
        assert_eq!(drops(&out), 0);
        state.advance_reload(&tmpl, at - 0.5, &mut out);
        assert_eq!(drops(&out), 1);
        state.on_holstered(&tmpl, 1, &mut out);
        state.on_equipped(&tmpl, &AttachmentTable::default(), 1, 0, 0, 2.0, &mut out);
        state.advance_reload(&tmpl, 0.5, &mut out);
        assert_eq!(drops(&out), 1);
        state.advance_reload(&tmpl, tmpl.reload_finish, &mut out);
        assert!(!state.reload_required);
        assert!(!state.battery_dropped);
        assert_eq!(drops(&out), 1);
        assert_eq!(state.magazine, 5);
        assert!(!out.iter().any(|e| matches!(e, Effect::AmmoChanged)));

        out.clear();
        state.reload_required = true;
        state.advance_reload(&tmpl, tmpl.reload_finish, &mut out);
        assert!(matches!(
            out.first(),
            Some(Effect::DropMagazineClutter { sync_id: 3 })
        ));
        assert!(matches!(
            out.get(1),
            Some(Effect::ReloadPhase { phase: 1, .. })
        ));
        assert_eq!(drops(&out), 1);
        assert!(!state.reload_required);
        assert_eq!(state.magazine, 5);
        assert!(!out.iter().any(|e| matches!(e, Effect::AmmoChanged)));
    }

    #[test]
    fn pb2_disruptor_battery_drop_respects_policy() {
        for (battery_drop, magazine, expected) in [
            (None, 5, false),
            (Some((1.0, 3, true)), 5, false),
            (Some((1.0, 3, true)), 1, true),
        ] {
            let tmpl = Template {
                reload_finish: 5.0,
                battery_drop,
                ..Default::default()
            };
            let mut state = State {
                magazine,
                reload_required: true,
                ..Default::default()
            };
            let mut out = Vec::new();
            state.advance_reload(&tmpl, 1.0, &mut out);
            assert_eq!(
                out.iter()
                    .any(|e| matches!(e, Effect::DropMagazineClutter { sync_id: 3 })),
                expected
            );
            assert_eq!(state.battery_dropped, battery_drop.is_some());
            assert_eq!(state.magazine, magazine);
            assert!(!out.iter().any(|e| matches!(e, Effect::AmmoChanged)));
            out.clear();
            // A suppressed callback must not become eligible later in the same reload.
            state.magazine = 1;
            state.advance_reload(&tmpl, 0.5, &mut out);
            assert!(out.is_empty());
            state.on_scp914_recharge(&tmpl, &AttachmentTable::default(), 1, 0, &mut out);
            assert!(!state.reload_required);
            assert!(!state.battery_dropped);
        }
    }

    #[test]
    #[ignore = "requires explicit authentic PB2 items fixture"]
    fn pb2_disruptor_authored_battery_drop_metadata() {
        use super::super::types::RawItems;
        let root = std::path::PathBuf::from(
            std::env::var_os("SLRUSTED_TEST_DATA").expect("explicit PB2 data root required"),
        );
        let bytes = std::fs::read(root.join("world/items.json")).expect("PB2 items.json");
        let items: RawItems = serde_json::from_slice(&bytes).unwrap();
        let item = items
            .items
            .iter()
            .find(|item| item.item_type == 47)
            .unwrap();
        let tmpl =
            Template::parse(item.item_type, item.firearm.as_ref().unwrap(), &item.fields).unwrap();
        assert_eq!(tmpl.battery_drop, Some((95.0 / 60.0, 3, false)));
        assert_eq!(tmpl.reload_finish, 325.0 / 60.0);
    }
}
