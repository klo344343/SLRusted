//! Firearm ADS (`LinearAdsModule`, `DisruptorAdsModule`) and inaccuracy aggregation
//! (`BulletInaccuracy`, `Hip`/`Ads` inaccuracy, `MovementInaccuracyModule`,
//! `SubsequentShotsInaccuracyModule`).
//!
//! Wave 2 owner: Slice 2 (`author-inaccuracy`).

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};

use crate::motor::inverse_lerp;

use super::attachments::{AttachmentTable, param};
use super::types::{Effect, OwnerContext, RawFirearm, To, field, float};

/// `FirearmCategory` values from the extracted schema.
mod category {
    pub const PISTOL: i64 = 1;
    pub const REVOLVER: i64 = 2;
    pub const SUBMACHINE_GUN: i64 = 3;
    pub const RIFLE: i64 = 4;
    pub const LIGHT_MACHINE_GUN: i64 = 5;
    pub const SHOTGUN: i64 = 6;
}

#[derive(Clone, Debug)]
struct Movement {
    min: f32,
    max: f32,
    weight: (f32, f32),
    length: (f32, f32),
}

impl Movement {
    fn evaluate(&self, table: &AttachmentTable, code: u32, ctx: &OwnerContext) -> f32 {
        if ctx.sprint_speed <= 0.0 {
            return 0.0;
        }
        let weight = inverse_lerp(self.weight.0, self.weight.1, table.total_weight_kg(code));
        let length = inverse_lerp(self.length.0, self.length.1, table.total_length_in(code));
        let running = (self.min + (self.max - self.min) * (weight + length) * 0.5)
            * table.value_for_owner(code, param::RUNNING_INACCURACY_MULTIPLIER, ctx);
        // `MovementInaccuracyModule`: airborne users receive a flat addition to the running value.
        if !ctx.grounded {
            return running + 3.0;
        }
        let [x, _, z] = ctx.velocity;
        let mut speed = (x * x + z * z).sqrt();
        let sneaking = ctx.sneak_speed * 1.1;
        if speed < ctx.sprint_speed - 1.0 && sneaking < speed {
            speed = sneaking;
        }
        let ratio = speed / ctx.sprint_speed;
        let eased = if ratio < 0.5 {
            4.0 * ratio * ratio * ratio
        } else {
            let x = 2.0 - 2.0 * ratio;
            1.0 - x * x * x / 2.0
        };
        running * eased
    }
}

#[derive(Clone, Debug)]
struct Burst {
    deviation: f32,
    shots_to_reach: f32,
    offset: f32,
    modifier: StatModifier,
}

#[derive(Clone, Debug)]
enum StatModifier {
    Inactive,
    Add(f32),
    Multiply(f32),
    Override(f32),
}

impl StatModifier {
    fn parse(fields: &serde_json::Value) -> Self {
        // `StatModifier.ModifierMode` in the extracted schema.
        const ADD: i64 = 1;
        const MULTIPLY: i64 = 2;
        const OVERRIDE: i64 = 3;
        let value = float(&fields["Modifier"]).unwrap_or_default();
        match fields["Mode"].as_i64() {
            Some(ADD) => Self::Add(value),
            Some(MULTIPLY) => Self::Multiply(value),
            Some(OVERRIDE) => Self::Override(value),
            _ => Self::Inactive,
        }
    }

    fn apply(&self, input: f32) -> f32 {
        match *self {
            Self::Inactive => input,
            Self::Add(value) => input + value,
            Self::Multiply(value) => input * value,
            Self::Override(value) => value,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Template {
    pub ads_sync_id: Option<u8>,
    transition_time: f32,
    hip_deviation: f32,
    ads_deviation: f32,
    movement: Option<Movement>,
    burst: Option<Burst>,
}

impl Default for Template {
    fn default() -> Self {
        Self {
            ads_sync_id: None,
            transition_time: 0.2,
            hip_deviation: 2.0,
            ads_deviation: 0.17,
            movement: None,
            burst: None,
        }
    }
}

impl Template {
    pub(crate) fn parse(
        raw: &RawFirearm,
        item_fields: &serde_json::Value,
        table: &AttachmentTable,
    ) -> Self {
        let ads_module = raw
            .subcomponent_index(".LinearAdsModule")
            .or_else(|| raw.subcomponent_index(".DisruptorAdsModule"))
            .or_else(|| raw.subcomponent_index(".Scp127AdsModule"));
        let category = field(item_fields, "FirearmCategory").as_i64();
        // `LinearAdsModule` dictionaries: hip deviation, ADS deviation and transition time.
        let (hip, ads, transition_time) = match category {
            Some(category::PISTOL) => (1.7, 0.25, 0.2),
            Some(category::REVOLVER) => (1.1, 0.11, 0.2),
            Some(category::SUBMACHINE_GUN) => (1.7, 0.17, 0.28),
            Some(category::RIFLE) => (1.77, 0.07, 0.25),
            Some(category::LIGHT_MACHINE_GUN) => (2.2, 0.13, 0.2),
            Some(category::SHOTGUN) => (1.2, 0.2, 0.18),
            _ => (2.0, 0.17, 0.2),
        };
        let scale = ads_module
            .and_then(|index| float(&raw.subcomponents[index].fields["_inaccuracyScale"]))
            .unwrap_or(1.0);
        let movement = raw
            .subcomponent_index(".MovementInaccuracyModule")
            .and_then(|index| {
                let fields = &raw.subcomponents[index].fields;
                Some(Movement {
                    min: float(field(fields, "MinPenalty"))?,
                    max: float(field(fields, "MaxPenalty"))?,
                    weight: table.weight_range(),
                    length: table.length_range(),
                })
            });
        let burst = raw
            .subcomponent_index(".SubsequentShotsInaccuracyModule")
            .map(|index| {
                // `SubsequentShotsInaccuracyModule.SettingsByCategory`.
                let (deviation, shots_to_reach, offset) = match category {
                    Some(category::PISTOL) => (0.4, 5.0, 0.0),
                    Some(category::REVOLVER) => (0.4, 2.0, 0.0),
                    Some(category::SUBMACHINE_GUN) => (0.4, 18.0, 5.0),
                    Some(category::LIGHT_MACHINE_GUN) => (0.56, 12.0, 3.0),
                    Some(category::RIFLE) => (0.35, 15.0, 2.0),
                    _ => (1.0, 10.0, 1.0),
                };
                Burst {
                    deviation,
                    shots_to_reach,
                    offset,
                    modifier: StatModifier::parse(
                        &raw.subcomponents[index].fields["_optionalModifier"],
                    ),
                }
            });
        Self {
            ads_sync_id: ads_module.and_then(|index| u8::try_from(index).ok()),
            transition_time,
            hip_deviation: hip * scale,
            ads_deviation: ads * scale,
            movement,
            burst,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    input: bool,
    ads_target: bool,
    ads_amount: f32,
    speed: f32,
    amount_at_change: f32,
    last_change: f64,
    burst: BurstState,
}

#[derive(Clone, Debug, Default)]
struct BurstState {
    counter: f32,
    sustain: f32,
    decay_speed: f32,
    next_deviation: f32,
    deviation: f32,
}

impl State {
    pub fn ads_amount(&self) -> f32 {
        self.ads_amount
    }

    pub fn ads_target(&self) -> bool {
        self.ads_target
    }

    pub fn on_equipped(&mut self) {
        *self = Self {
            burst: std::mem::take(&mut self.burst),
            ..Self::default()
        };
    }

    /// `LinearAdsModule.OnHolstered` sends an RPC with just the subcomponent sync id.
    pub fn on_holstered(&mut self, tmpl: &Template, out: &mut Vec<Effect>) {
        if self.ads_target
            && let Some(sync_id) = tmpl.ads_sync_id
        {
            out.push(Effect::Rpc {
                to: To::All,
                payload: vec![sync_id],
            });
        }
        self.on_equipped();
    }

    pub fn on_command(
        &mut self,
        tmpl: &Template,
        sync_id: u8,
        r: &mut NetworkReader,
    ) -> Result<bool, ReadError> {
        if tmpl.ads_sync_id != Some(sync_id) {
            return Ok(false);
        }
        let input = match r.read_u8()? {
            0 => false,
            1 => true,
            _ => return Err(ReadError::InvalidData("invalid aim input")),
        };
        if r.remaining() != 0 {
            return Err(ReadError::InvalidData("trailing aim input"));
        }
        self.input = input;
        Ok(true)
    }

    /// `LinearAdsModule.EquipUpdate` and `AdsData.Update`, including a direction change in
    /// the middle of a transition. The movement limiter itself is local to the owning client.
    pub fn equip_update(
        &mut self,
        tmpl: &Template,
        speed_multiplier: f32,
        allow_ads: bool,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        let Some(sync_id) = tmpl.ads_sync_id else {
            return;
        };
        let speed = speed_multiplier / tmpl.transition_time;
        let speed_changed = self.speed != speed;
        self.speed = speed;
        let offset = ((now - self.last_change).max(0.0) * f64::from(speed)) as f32;
        let direction = if self.ads_target { 1.0 } else { -1.0 };
        self.ads_amount = (self.amount_at_change + offset * direction).clamp(0.0, 1.0);

        let target = self.input && allow_ads;
        let target_changed = self.ads_target != target;
        if target_changed {
            self.ads_target = target;
            self.last_change = now;
            self.amount_at_change = self.ads_amount;
        }
        if target_changed || speed_changed {
            let mut writer = NetworkWriter::new();
            writer
                .write_u8(sync_id)
                .write_f32(if target { speed } else { -speed });
            out.push(Effect::Rpc {
                to: To::All,
                payload: writer.into_bytes(),
            });
        }
    }

    pub fn on_shot_fired(&mut self, tmpl: &Template, cycle_time: f32) {
        if tmpl.burst.is_some() {
            // `SubsequentShotsCounter` increments the ceiling and resets the sustain and decay.
            self.burst.counter = self.burst.counter.ceil() + 1.0;
            self.burst.sustain = cycle_time + 0.1;
            self.burst.decay_speed = self.burst.counter / 0.4;
        }
    }

    /// `SubsequentShotsInaccuracyModule` is present on this weapon (`tmpl.burst.is_some()`), so
    /// [`Self::update_burst`] can change state. Firearms without it skip the per-tick call.
    pub(crate) fn has_burst(tmpl: &Template) -> bool {
        tmpl.burst.is_some()
    }

    pub(crate) fn update_burst(&mut self, tmpl: &Template, dt: f32) {
        let Some(template) = &tmpl.burst else { return };
        let burst = &mut self.burst;
        // The module publishes the previous frame's spread before updating the counter.
        burst.deviation = template.modifier.apply(burst.next_deviation);
        if burst.sustain > 0.0 {
            burst.sustain -= dt;
        } else {
            burst.counter = (burst.counter - burst.decay_speed * dt).max(0.0);
        }
        burst.next_deviation = inverse_lerp(
            template.offset,
            template.shots_to_reach,
            burst.counter.ceil(),
        ) * template.deviation;
    }

    pub fn effective_inaccuracy(
        &self,
        tmpl: &Template,
        base_bullet_inaccuracy: f32,
        table: &AttachmentTable,
        code: u32,
        ctx: &OwnerContext,
    ) -> f32 {
        let bullet = base_bullet_inaccuracy
            * table.value_for_owner(code, param::BULLET_INACCURACY_MULTIPLIER, ctx);
        let ads = if tmpl.ads_sync_id.is_some() {
            let hip = tmpl.hip_deviation
                * table.value_for_owner(code, param::HIP_INACCURACY_MULTIPLIER, ctx);
            let ads = tmpl.ads_deviation
                * table.value_for_owner(code, param::ADS_INACCURACY_MULTIPLIER, ctx);
            let t = self.ads_amount;
            // `LinearAdsModule.Inaccuracy` adds up to 3 degrees during the transition.
            let distance_from_midpoint = (t - 0.5).abs() * 2.0;
            hip + (ads - hip) * t + (1.0 - distance_from_midpoint.powi(4)) * 3.0
        } else {
            0.0
        };
        let movement = tmpl
            .movement
            .as_ref()
            .map_or(0.0, |m| m.evaluate(table, code, ctx));
        bullet + ads + movement + self.burst.deviation
    }

    pub fn new_player_sync(
        &self,
        _tmpl: &Template,
        _serial: u16,
        _item_type: i32,
        _out: &mut Vec<(u16, i32, Vec<u8>)>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shot_spread_includes_hip_aim_and_the_transition_peak() {
        let template = Template {
            ads_sync_id: Some(7),
            hip_deviation: 1.7,
            ads_deviation: 0.17,
            ..Template::default()
        };
        let table = AttachmentTable::default();
        let ctx = OwnerContext::default();
        let mut state = State::default();
        state
            .on_command(&template, 7, &mut NetworkReader::new(&[1]))
            .unwrap();
        let angle = |state: &State| state.effective_inaccuracy(&template, 0.1, &table, 0, &ctx);
        assert!((angle(&state) - 1.8).abs() < 1e-6);
        for (now, expected) in [(0.0, 1.8), (0.1, 4.035), (0.2, 0.27)] {
            state.equip_update(&template, 1.0, true, now, &mut Vec::new());
            assert!((angle(&state) - expected).abs() < 1e-5);
        }
    }

    #[test]
    fn airborne_spread_and_a_burst_are_separate_providers() {
        let template = Template {
            movement: Some(Movement {
                min: 1.0,
                max: 2.0,
                weight: (0.0, 0.0),
                length: (0.0, 0.0),
            }),
            burst: Some(Burst {
                deviation: 0.4,
                offset: 0.0,
                shots_to_reach: 5.0,
                modifier: StatModifier::Multiply(2.0),
            }),
            ..Template::default()
        };
        let table = AttachmentTable::default();
        let ctx = OwnerContext {
            sprint_speed: 5.4,
            sneak_speed: 1.2,
            ..OwnerContext::default()
        };
        let angle = |state: &State| state.effective_inaccuracy(&template, 0.0, &table, 0, &ctx);
        let mut state = State::default();
        assert_eq!(angle(&state), 4.0);
        state.on_shot_fired(&template, 0.1);
        state.update_burst(&template, 0.05);
        assert_eq!(angle(&state), 4.0);
        state.update_burst(&template, 0.05);
        assert!((angle(&state) - 4.16).abs() < 1e-6);
        state.on_holstered(&template, &mut Vec::new());
        assert!((angle(&state) - 4.16).abs() < 1e-6);
        for _ in 0..20 {
            state.update_burst(&template, 0.05);
        }
        assert_eq!(angle(&state), 4.0);
    }
}
