//! `Scp244DeployablePickup` and Hypothermia parameters extracted from their prefabs.

use serde::Deserialize;
use sl_mapgen::{curve::AnimationCurve, data::AnimationCurveData};
use sl_proto::templates::EffectSlot;

use crate::firearms::{param, types::ColdWeaponModifiers};
use crate::geometry::{Bounds, Vec3, add, dot, length, scale, sqr_distance, sub};
use crate::inventory::item;
use crate::zones::Rooms;

pub(crate) mod transfer;
use transfer::{Layout, PortalId, Transfer};

pub(crate) const PICKUP: &str = "InventorySystem.Items.Usables.Scp244.Scp244DeployablePickup";
pub(crate) const HYPOTHERMIA: &str = "InventorySystem.Items.Usables.Scp244.Hypothermia.Hypothermia";

/// `Scp244Utils.IntersectRay`: a cloud blocks sight only once it is at least this grown.
const BLOCKING_SIZE: f32 = 0.55;

pub(crate) fn is_jar(item_type: i32) -> bool {
    matches!(item_type, item::SCP244A | item::SCP244B)
}

/// `Scp244State` sync byte.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Idle = 0,
    Active = 1,
    Destroyed = 2,
    PickedUp = 3,
}

impl State {
    pub(crate) fn model_destroyed(self) -> bool {
        matches!(self, Self::Destroyed | Self::PickedUp)
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Settings {
    #[serde(rename = "MaxDiameter")]
    max_diameter: f32,
    #[serde(rename = "_growSpeedOverLifetime")]
    growth: AnimationCurveData,
    #[serde(rename = "_timeToDecay")]
    decay: f32,
    #[serde(rename = "_transitionDistance")]
    transition: f32,
    #[serde(rename = "_fullSubmergeDistance")]
    submerged_distance: f32,
    #[serde(rename = "_minimalInfluenceDistance")]
    minimum_influence: f32,
    #[serde(rename = "_heightRadiusRatio")]
    height_ratio: f32,
    #[serde(rename = "_activationDot")]
    activation_dot: f32,
    #[serde(rename = "_health")]
    pub(crate) health: f32,
    #[serde(rename = "_deployedPickupTime")]
    pub(crate) search_seconds: f32,
}

pub(crate) struct Fog {
    pub(crate) settings: std::sync::Arc<Settings>,
    pub(crate) state: State,
    pub(crate) health: f32,
    age: f32,
    size: f32,
    radius_at_removal: f32,
    tail: f32,
    transfer: Transfer,
}

impl Fog {
    pub(crate) fn new(settings: std::sync::Arc<Settings>, state: State) -> Self {
        Self {
            health: settings.health,
            settings,
            state,
            age: 0.0,
            size: 0.0,
            radius_at_removal: 0.0,
            tail: 0.0,
            transfer: Transfer::default(),
        }
    }

    pub(crate) fn hide_model(&mut self, state: State) {
        self.radius_at_removal = self.radius();
        self.state = state;
    }

    fn growth_speed(&self) -> f32 {
        AnimationCurve::new(&self.settings.growth).map_or(0.0, |curve| curve.evaluate(self.age))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn advance_bounds(
        &mut self,
        position: Vec3,
        layout: &Layout,
        rooms: &Rooms,
        physics: Option<&sl_physics::PhysicsWorld>,
        open: impl FnMut(PortalId) -> bool,
        now: f64,
        dt: f32,
    ) {
        self.transfer.step(
            layout,
            rooms,
            physics,
            open,
            position,
            self.settings.max_diameter,
            self.radius() * 2.0,
            dt * self.growth_speed() * self.settings.max_diameter,
            now,
        );
    }

    pub(crate) fn step(&mut self, dt: f32, up_dot: f32) -> bool {
        self.age += dt;
        if self.state == State::Idle && up_dot < self.settings.activation_dot {
            self.state = State::Active;
            self.age = 0.0;
        }
        if self.state == State::Active {
            self.size = (self.size + dt * self.growth_speed()).clamp(0.0, 1.0);
        } else if self.state.model_destroyed() {
            self.size = (self.size - dt / self.settings.decay).max(0.0);
            if self.size == 0.0 {
                self.tail += dt;
            }
        }
        self.tail < self.settings.decay
    }

    pub(crate) fn size_byte(&self) -> u8 {
        (self.size * f32::from(u8::MAX)).round_ties_even() as u8
    }

    pub(crate) fn resample_bounds(&mut self) {
        self.transfer.resample();
    }

    /// Test hook: install cloud bounds without a room layout.
    #[cfg(test)]
    fn set_bounds_for_test(&mut self, area: Bounds) {
        self.transfer.set_bounds(area);
    }

    pub(crate) fn has_bounds(&self) -> bool {
        self.transfer.active()
    }

    fn radius(&self) -> f32 {
        if self.state.model_destroyed() {
            self.radius_at_removal
        } else {
            self.size * self.settings.max_diameter / 2.0
        }
    }

    /// `Scp244Utils.IntersectRay`: whether the cloud swallows the segment `observer..target`, as
    /// seen by `VisionInformation.TargetInViewDirection`. Only a live, at-least-half-grown cloud
    /// counts, and only when the ray crosses both its bounds and its diameter around the centre.
    pub(crate) fn blocks_sight(&self, center: Vec3, observer: Vec3, target: Vec3) -> bool {
        if self.state == State::Idle || self.size < BLOCKING_SIZE {
            return false;
        }
        if !self.has_bounds() {
            return false;
        }
        let Some(area) = self.transfer.bounds() else {
            return false;
        };
        let direction = sub(target, observer);
        let distance = length(direction);
        if distance == 0.0 {
            return false;
        }
        let unit = scale(direction, 1.0 / distance);
        // `Bounds.IntersectRay`: reject a ray that misses the box or starts beyond it.
        let (near, far) = ray_bounds(area, observer, unit);
        if far < near.max(0.0) || near > distance {
            return false;
        }
        // The closest point of the segment to the cloud's centre must sit inside the radius.
        let to_center = dot(sub(center, observer), unit).clamp(0.0, distance);
        let on_ray = add(observer, scale(unit, to_center));
        sqr_distance(center, on_ray) < self.radius() * self.radius()
    }

    /// Room bounds, radial and vertical falloff in `Scp244DeployablePickup.FogPercentForPoint`.
    pub(crate) fn exposure(&self, center: Vec3, point: Vec3) -> f32 {
        if self.state == State::Idle {
            return 0.0;
        }
        let offset = sub(center, point);
        let distance = length(offset);
        let radius = self.radius();
        if distance > radius + self.settings.transition {
            return 0.0;
        }
        let vertical = if distance == 0.0 {
            0.0
        } else {
            offset[1].abs() / distance
        };
        let adjusted = radius * (1.0 + (self.settings.height_ratio - 1.0) * vertical);
        let radial = distance - adjusted + self.settings.submerged_distance;
        let to_bounds = self
            .transfer
            .distance(point, self.settings.submerged_distance);
        let mut value = 1.0 - (radial.max(to_bounds) / self.settings.transition).clamp(0.0, 1.0);
        if self.state.model_destroyed() {
            value *= self.size;
        }
        value * (radius / self.settings.minimum_influence).min(1.0)
    }
}

#[derive(Deserialize)]
struct TemperatureSettings {
    #[serde(rename = "_maxExitTemp")]
    max_exit: f32,
    #[serde(rename = "_temperatureDrop")]
    drop: f32,
}

#[derive(Deserialize)]
struct InstantSettings {
    #[serde(rename = "_decaySpeed")]
    decay: f32,
    #[serde(rename = "_maxExposure")]
    maximum: f32,
    #[serde(rename = "_movementSpeedMultiplier")]
    movement: f32,
    #[serde(rename = "_searchTimeAdditionIncrease")]
    search_addition: f32,
    #[serde(rename = "_searchTimeMultiplierIncrease")]
    search_multiplier: f32,
    #[serde(default, rename = "_weaponStats")]
    weapon_stats: Vec<WeaponStat>,
}

#[derive(Deserialize)]
struct WeaponStat {
    #[serde(rename = "Parameter")]
    param: usize,
    #[serde(rename = "Value")]
    value: f32,
}

pub(crate) struct Hypothermia {
    temperature: TemperatureSettings,
    instant: InstantSettings,
    damage: AnimationCurveData,
    shield: Option<ShieldSettings>,
}

#[derive(Deserialize)]
struct ShieldSettings {
    #[serde(rename = "_hsSustainTime")]
    sustain: f32,
    #[serde(rename = "_hsDecreaseStartTime")]
    decrease_start: f32,
    #[serde(rename = "_hsDecreaseAbsolute")]
    absolute: f32,
    #[serde(rename = "_hsDecreasePerExposure")]
    per_exposure: f32,
}

impl Hypothermia {
    pub(crate) fn load(effects: &[EffectSlot]) -> Option<Self> {
        let effect = |name: &str| {
            effects.iter().find(|slot| {
                slot.script
                    .strip_prefix("InventorySystem.Items.Usables.Scp244.Hypothermia.")
                    == Some(name)
            })
        };
        Some(Self {
            temperature: serde_json::from_value(effect("TemperatureSubEffect")?.parameters.clone())
                .ok()?,
            instant: serde_json::from_value(effect("InstantStatusSubEffect")?.parameters.clone())
                .ok()?,
            damage: serde_json::from_value(
                effect("DamageSubEffect")?
                    .parameters
                    .get("_damageOverTemperature")?
                    .clone(),
            )
            .ok()?,
            shield: effect("HumeShieldSubEffect")
                .and_then(|slot| serde_json::from_value(slot.parameters.clone()).ok()),
        })
    }

    pub(crate) fn step(
        &self,
        cold: &mut Exposure,
        exposure: f32,
        rainbow: f32,
        can_damage: bool,
        dt: f32,
    ) -> f32 {
        cold.temperature = if exposure > 0.0 {
            cold.temperature + exposure * rainbow * dt
        } else {
            (cold.temperature - self.temperature.drop * dt).clamp(0.0, self.temperature.max_exit)
        };
        cold.instant = (cold.instant - self.instant.decay * dt)
            .max(exposure)
            .min(self.instant.maximum);
        if can_damage {
            let damage = AnimationCurve::new(&self.damage)
                .map_or(0.0, |curve| curve.evaluate(cold.temperature));
            cold.pending_damage += (damage * dt).max(0.0);
        }
        if cold.pending_damage >= 1.0 {
            std::mem::take(&mut cold.pending_damage)
        } else {
            0.0
        }
    }

    pub(crate) fn movement_multiplier(&self, cold: &Exposure, rainbow: f32) -> f32 {
        1.0 + (self.instant.movement - 1.0) * cold.instant * rainbow
    }

    pub(crate) fn search_modifiers(&self, cold: &Exposure, rainbow: f32) -> (f32, f32) {
        let intensity = cold.instant * rainbow;
        (
            1.0 + (self.instant.search_multiplier - 1.0) * intensity,
            self.instant.search_addition * intensity,
        )
    }

    pub(crate) fn weapon_modifiers(&self, cold: &Exposure, rainbow: f32) -> ColdWeaponModifiers {
        let mut speed = ColdWeaponModifiers::default();
        let intensity = cold.instant * rainbow;
        for stat in &self.instant.weapon_stats {
            let delta = (stat.value - 1.0) * intensity;
            match stat.param {
                param::DRAW_SPEED_MULTIPLIER => speed.draw = delta,
                param::RELOAD_SPEED_MULTIPLIER => speed.reload = delta,
                param::ADS_SPEED_MULTIPLIER => speed.ads = delta,
                param::HIP_INACCURACY_MULTIPLIER => speed.hip_inaccuracy = delta,
                param::ADS_INACCURACY_MULTIPLIER => speed.ads_inaccuracy = delta,
                _ => {}
            }
        }
        speed
    }

    /// `HumeShieldSubEffect.UpdateHumeShield`: exposure blocks immediately, then drains once
    /// the integrated exposure reaches the prefab threshold. Sustain only keeps the effect active.
    pub(crate) fn update_shield(
        &self,
        state: &mut ShieldExposure,
        exposure: f32,
        now: f64,
        dt: f32,
    ) -> (f32, bool) {
        let Some(settings) = &self.shield else {
            return (0.0, false);
        };
        let started = !state.blocked && exposure > 0.0;
        state.blocked = exposure > 0.0;
        if !state.blocked {
            state.decrease_time = 0.0;
            return (0.0, false);
        }
        state.sustain_until = now + f64::from(settings.sustain);
        state.decrease_time += exposure * dt;
        let drain = if state.decrease_time >= settings.decrease_start {
            (settings.absolute + exposure * settings.per_exposure) * dt
        } else {
            0.0
        };
        (drain, started)
    }
}

#[derive(Default)]
pub(crate) struct ShieldExposure {
    pub(crate) blocked: bool,
    decrease_time: f32,
    sustain_until: f64,
}

impl ShieldExposure {
    pub(crate) fn active(&self, now: f64) -> bool {
        self.blocked || now < self.sustain_until
    }
}

#[derive(Default)]
pub(crate) struct Exposure {
    temperature: f32,
    instant: f32,
    pending_damage: f32,
}

impl Exposure {
    pub(crate) fn active(&self) -> bool {
        self.temperature > 0.0 || self.instant > 0.0
    }
}

/// The entry and exit parameters of a ray against `area` (`Bounds.IntersectRay`). A ray that
/// misses reports `far < near`.
fn ray_bounds(area: Bounds, origin: Vec3, direction: Vec3) -> (f32, f32) {
    let mut near = f32::NEG_INFINITY;
    let mut far = f32::INFINITY;
    for axis in 0..3 {
        let d = direction[axis];
        let o = origin[axis];
        if d.abs() < f32::EPSILON {
            if o < area.min[axis] || o > area.max[axis] {
                return (1.0, 0.0);
            }
            continue;
        }
        let inv = 1.0 / d;
        let mut t0 = (area.min[axis] - o) * inv;
        let mut t1 = (area.max[axis] - o) * inv;
        if t0 > t1 {
            std::mem::swap(&mut t0, &mut t1);
        }
        near = near.max(t0);
        far = far.min(t1);
    }
    (near, far)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(min: Vec3, max: Vec3) -> Bounds {
        Bounds { min, max }
    }

    #[test]
    fn ray_bounds_reports_the_crossing_interval_and_misses() {
        let box_ = area([-1.0; 3], [1.0; 3]);
        // Straight through the middle, from -5 to +5 on x.
        let (near, far) = ray_bounds(box_, [-5.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
        assert!((near - 4.0).abs() < 1e-5, "near {near}");
        assert!((far - 6.0).abs() < 1e-5, "far {far}");

        // Parallel and outside: no crossing, `far < near`.
        let (near, far) = ray_bounds(box_, [-5.0, 3.0, 0.0], [1.0, 0.0, 0.0]);
        assert!(far < near, "a miss reports far {far} < near {near}");

        // Pointing away from the box behind the origin: the span is entirely negative.
        let (near, far) = ray_bounds(box_, [-5.0, 0.0, 0.0], [-1.0, 0.0, 0.0]);
        assert!(far < 0.0 && near < 0.0, "behind: near {near} far {far}");

        // Inside the box: the entry is behind the origin.
        let (near, far) = ray_bounds(box_, [0.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
        assert!(near < 0.0 && far > 0.0, "inside near {near} far {far}");
    }

    #[test]
    fn tipped_jar_grows_then_its_destroyed_cloud_decays_and_expires() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/world/items.json");
        if !path.exists() {
            return;
        }
        let data = crate::inventory::ItemData::parse(&std::fs::read_to_string(path).unwrap())
            .expect("parse items.json");
        let settings = data
            .jar_settings
            .get(&item::SCP244A)
            .expect("regenerate items.json")
            .clone();
        let activation_dot = settings.activation_dot;
        let decay = settings.decay;
        let mut fog = Fog::new(settings, State::Idle);
        assert!(fog.step(0.1, activation_dot));
        assert_eq!(fog.state, State::Idle);
        assert_eq!(fog.size_byte(), 0);
        assert!(fog.step(0.1, activation_dot - 0.01));
        assert_eq!(fog.state, State::Active);
        for _ in 0..400 {
            assert!(fog.step(0.05, 0.0));
        }
        assert!(fog.size_byte() > 0);
        let radius = fog.radius();
        fog.hide_model(State::Destroyed);
        assert_eq!(fog.radius(), radius);
        assert!(fog.step(decay * 0.5, 0.0));
        assert!(fog.size_byte() < u8::MAX);
        assert!(!fog.step(decay * 2.0, 0.0));
    }

    /// The sight check needs the live bounds, the 55% growth gate and the radius around the
    /// segment's closest point; each is a separate rejection in `Scp244Utils.IntersectRay`.
    #[test]
    fn fog_blocks_sight_only_when_grown_and_actually_in_the_way() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let path = root.join("world/items.json");
        if !path.exists() {
            return;
        }
        let data =
            crate::inventory::ItemData::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let settings = data
            .jar_settings
            .get(&item::SCP244A)
            .expect("regenerate items.json")
            .clone();
        let mut fog = Fog::new(settings, State::Active);
        // Let the cloud grow to full size and register a bound.
        for _ in 0..400 {
            fog.step(0.05, 0.0);
        }
        fog.set_bounds_for_test(Bounds {
            min: [-9.0, -5.0, -9.0],
            max: [9.0, 5.0, 9.0],
        });
        assert!(fog.size >= BLOCKING_SIZE);

        let center = [0.0, 1.0, 0.0];
        // A 20 m line through the cloud, beyond the 8.6 m ignore distance.
        let observer = [-12.0, 1.0, 0.0];
        let target = [12.0, 1.0, 0.0];
        assert!(
            fog.blocks_sight(center, observer, target),
            "a line through the cloud hides the target"
        );
        // A line well outside the cloud's radius does not.
        assert!(
            !fog.blocks_sight(center, [-12.0, 1.0, 40.0], [12.0, 1.0, 40.0]),
            "a line beside the cloud leaves the target visible"
        );

        // A registry-built cloud below the growth gate never hides anything.
        let mut small = Fog::new(
            data.jar_settings.get(&item::SCP244A).unwrap().clone(),
            State::Active,
        );
        small.step(0.01, 0.0);
        small.set_bounds_for_test(Bounds {
            min: [-9.0, -5.0, -9.0],
            max: [9.0, 5.0, 9.0],
        });
        assert!(small.size < BLOCKING_SIZE);
        assert!(
            !small.blocks_sight(center, observer, target),
            "a cloud under half grown does not hide anything"
        );
    }
}
