//! Micro-HID (`MicroHIDItem`, `EnergyManagerModule`, `CycleController`, `PrimaryFireModeModule`,
//! `ChargeFireModeModule`, `BrokenFireModeModule`, `BrokenSyncModule`, `InputSyncModule`,
//! `WindupSyncModule`, `CycleSyncModule`, `BacktrackerModule`, `DrawAndInspectorModule`).
//!
//! The cycle controller runs Standby → WindingUp → WoundUpSustain → Firing → WindingDown.
//! Primary fire winds up in 3 s and beams 400 damage/s at 7 m; charge fire winds up in 7 s,
//! sustains (exploding after 8 s) and beams 1000 damage/s at 10 m, forcing doors open.
//! A broken HID fires a 30° cone at 4 m. Energy drains per phase; the overcharge explosion
//! breaks the weapon, damages the owner and flickers the room lights.

use std::collections::{BTreeSet, HashMap};

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};

use crate::firearms::audio_penalty::{MOVEMENT_PENALTY_MODULE, Penalty};
use crate::firearms::types::float;
use crate::firearms::{AddReason, Effect, To};
use crate::motor::MobilityModifiers;
use crate::waypoints::RelativePosition;

/// `MicroHidPhase`.
pub mod phase {
    pub const STANDBY: u8 = 0;
    pub const WINDING_UP: u8 = 1;
    pub const WINDING_DOWN: u8 = 2;
    pub const WOUND_UP_SUSTAIN: u8 = 3;
    pub const FIRING: u8 = 4;
}

/// `MicroHidFiringMode`.
pub mod mode {
    pub const PRIMARY_FIRE: u8 = 0;
    pub const CHARGE_FIRE: u8 = 1;
    pub const BROKEN_FIRE: u8 = 2;
}

/// `InputSyncModule.SyncData` flags.
pub mod input {
    pub const PRIMARY: u8 = 1;
    pub const SECONDARY: u8 = 2;
}

/// `CycleController.MinIdleCooldown`.
const MIN_IDLE_COOLDOWN: f32 = 1.5;
/// `ChargeFireModeModule.MaxSustainBeforeExplosionSeconds`.
const MAX_SUSTAIN: f32 = 8.0;
/// `ChargeFireModeModule.StartFiringEnergyUse`.
const START_FIRING_ENERGY_USE: f32 = 0.1;
/// `ChargeFireModeModule.ExplosionEnergyPenalty`.
const EXPLOSION_ENERGY_PENALTY: f32 = 0.25;
/// `ChargeFireModeModule.ExplosionPlayerDamage`.
const EXPLOSION_PLAYER_DAMAGE: f32 = 125.0;
/// `ChargeFireModeModule.ExplosionDoorDamage`.
pub const EXPLOSION_DOOR_DAMAGE: f32 = 350.0;
/// `ChargeFireModeModule.ExplosionRadius`.
pub const EXPLOSION_RADIUS: f32 = 10.0;
/// `ChargeFireModeModule.ExplosionBlackoutSeconds`.
pub const EXPLOSION_BLACKOUT: f32 = 1.0;

/// Per-mode constants (`FiringModeControllerModule` subclasses).
#[derive(Clone, Copy, Debug)]
pub struct ModeParams {
    pub wind_up_rate: f32,
    pub wind_down_rate: f32,
    pub drain_wind_up: f32,
    pub drain_sustain: f32,
    pub drain_firing: f32,
    pub firing_range: f32,
    pub damage_per_sec: f32,
    /// `PrimaryFireModeModule.RaycastThickness` / `ChargeFireModeModule` 0.65.
    pub thickness: f32,
}

/// `PrimaryFireModeModule`.
pub const PRIMARY: ModeParams = ModeParams {
    wind_up_rate: 1.0 / 3.0,
    wind_down_rate: 1.0,
    drain_wind_up: 0.0,
    drain_sustain: 0.0,
    drain_firing: 0.04,
    firing_range: 7.0,
    damage_per_sec: 400.0,
    thickness: 0.55,
};

/// `ChargeFireModeModule`.
pub const CHARGE: ModeParams = ModeParams {
    wind_up_rate: 1.0 / 7.0,
    wind_down_rate: 1.0 / 7.0,
    drain_wind_up: 0.01,
    drain_sustain: 0.015,
    drain_firing: 0.1,
    firing_range: 10.0,
    damage_per_sec: 1000.0,
    thickness: 0.65,
};

/// `BrokenFireModeModule`: a 30° cone at 4 m.
pub const BROKEN: ModeParams = ModeParams {
    wind_up_rate: 1.0 / 3.0,
    wind_down_rate: 1.0,
    drain_wind_up: 0.0,
    drain_sustain: 0.0,
    drain_firing: 0.05,
    firing_range: 4.0,
    damage_per_sec: 400.0,
    thickness: 0.0,
};

#[cfg(test)]
#[test]
fn primary_mode_uses_pb2_beam_range_and_thickness() {
    let params = mode_params(mode::PRIMARY_FIRE);
    assert_eq!(params.firing_range, 7.0);
    assert_eq!(params.thickness, 0.55);
    assert_eq!(params.damage_per_sec, 400.0);
}

pub fn mode_params(mode: u8) -> ModeParams {
    match mode {
        mode::CHARGE_FIRE => CHARGE,
        mode::BROKEN_FIRE => BROKEN,
        _ => PRIMARY,
    }
}

/// `BrokenFireModeModule.FiringConeDot` = `Mathf.Cos(MathF.PI / 6f)`. The C# field
/// `FiringConeAngleDeg = 30f` is the full cone angle, so the half-angle used by the dot
/// product is 30°, not 15°.
pub const BROKEN_CONE_DOT: f32 = 0.866_025_4; // Mathf.Cos(MathF.PI / 6f)

/// `BrokenFireModeModule.ServerFire`: a target inside 1 m² is always included; otherwise its
/// direction must be within `BROKEN_CONE_DOT` of the camera forward and within the 4 m range.
pub fn in_broken_cone(delta: [f32; 3], forward: [f32; 3]) -> bool {
    let dist_sq = delta.iter().map(|v| v * v).sum::<f32>();
    if dist_sq > BROKEN.firing_range * BROKEN.firing_range {
        return false;
    }
    dist_sq <= 1.0
        || crate::geometry::dot(crate::geometry::normalized(delta), forward) >= BROKEN_CONE_DOT
}

/// `BacktrackerModule.ServerProcessCmd`: the owner's claimed pose plus every detected
/// `(ReferenceHub, RelativePosition)` pair. Unlike `ShotBacktrackData` there is no target
/// count and no single primary target: `BacktrackAll` moves all of the listed victims.
#[derive(Clone, Debug, PartialEq)]
pub struct HidBacktrack {
    pub owner_position: RelativePosition,
    pub owner_rotation: [f32; 4],
    pub targets: Vec<(i32, RelativePosition)>,
}

impl Instance {
    /// `BacktrackerModule.BacktrackAll` drops any message older than 0.5 s.
    pub fn fresh_backtrack(&self, now: f64) -> Option<&HidBacktrack> {
        (now - self.backtrack_at <= BACKTRACK_EXPIRATION)
            .then_some(self.backtrack.as_ref())
            .flatten()
    }
}

impl HidBacktrack {
    /// `BacktrackerModule.ServerProcessCmd`: `ReadRelativePosition`, `ReadQuaternion`, then
    /// pairs until the payload ends. `TryReadReferenceHub` still consumes the position of a
    /// null hub, but that pair is discarded. Zero pairs are valid.
    pub fn read(r: &mut NetworkReader) -> Result<Self, ReadError> {
        let owner_position = RelativePosition::read(r)?;
        let owner_rotation = [r.read_f32()?, r.read_f32()?, r.read_f32()?, r.read_f32()?];
        if !owner_rotation.iter().all(|v| v.is_finite()) {
            return Err(ReadError::InvalidData(
                "non-finite Micro-HID backtrack rotation",
            ));
        }
        let mut targets = Vec::new();
        while r.remaining() > 0 {
            let player_id = crate::fpc::read_player_id(r)?;
            let position = RelativePosition::read(r)?;
            if player_id != 0 {
                targets.push((player_id, position));
            }
        }
        Ok(Self {
            owner_position,
            owner_rotation,
            targets,
        })
    }
}

/// `FpcBacktracker` defaults for the owner (`backtrack = 0.1`, `forecast = 0.15`) and a
/// victim (`backtrack = 0.4`) in `BacktrackerModule.BacktrackAll`.
pub const BACKTRACK_EXPIRATION: f64 = 0.5;
pub const OWNER_BACKTRACK: f64 = 0.1;
pub const OWNER_FORECAST: f32 = 0.15;
pub const VICTIM_BACKTRACK: f64 = 0.4;

/// `AudioController`'s three `AudioSource.maxDistance` values, exported by the extractor from
/// the prefab's `_audioControllerPrefab`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SoundEmissionRanges {
    pub windup: f32,
    pub winddown: f32,
    pub firing: f32,
}

#[derive(Clone, Debug, Default)]
pub struct MicroHidTemplate {
    pub raw: serde_json::Value,
    mobility: MobilityModifiers,
    movement: Option<(u8, f32)>,
    /// Sync ids of the subcomponents the server writes.
    pub energy_sync: u8,
    pub cycle_sync: u8,
    pub broken_sync: u8,
    pub input_sync: u8,
    pub draw_sync: u8,
    pub windup_sync: u8,
    /// `AudioManagerModule._audioControllerPrefab` source ranges, read by SCP-939's visibility
    /// controller when the Micro-HID is the held item.
    pub sound_ranges: Option<SoundEmissionRanges>,
}

impl MicroHidTemplate {
    pub fn parse(item: &serde_json::Value) -> Option<Self> {
        let mut mobility = MobilityModifiers::default();
        let mut sound_ranges = None;
        let mut movement = None;
        let mut ids = HashMap::new();
        if let Some(components) = item["subcomponents"].as_array() {
            for (i, component) in components.iter().enumerate() {
                let fields = &component["fields"];
                let script = component["script"].as_str().unwrap_or("");
                ids.insert(script.to_owned(), i as u8);
                match script {
                    "InventorySystem.Items.MicroHID.Modules.MovementSpeedModule" => {
                        movement = Some((
                            i as u8,
                            float(&fields["_movementSpeedLimit"]).unwrap_or(f32::MAX),
                        ));
                    }
                    MOVEMENT_PENALTY_MODULE => {
                        // `WeightPercentage` is zero when the item isn't a `Firearm`.
                        mobility.combine(Penalty::parse(fields, (0.0, 0.0)).modifiers(0.0));
                    }
                    "InventorySystem.Items.MicroHID.Modules.AudioManagerModule" => {
                        let ranges = &fields["emission_ranges"];
                        sound_ranges = Some(SoundEmissionRanges {
                            windup: float(&ranges["windup_range"])?,
                            winddown: float(&ranges["winddown_range"])?,
                            firing: float(&ranges["firing_range"])?,
                        });
                    }
                    _ => {}
                }
            }
        }
        let id = |suffix: &str| -> u8 {
            ids.iter()
                .find(|(s, _)| s.ends_with(suffix))
                .map_or(0, |(_, i)| *i)
        };
        Some(Self {
            raw: item.clone(),
            mobility,
            movement,
            energy_sync: id(".EnergyManagerModule"),
            cycle_sync: id(".CycleSyncModule"),
            broken_sync: id(".BrokenSyncModule"),
            input_sync: id(".InputSyncModule"),
            draw_sync: id(".DrawAndInspectorModule"),
            windup_sync: id(".WindupSyncModule"),
            sound_ranges,
        })
    }

    /// `AudioController.TryGetSoundEmissionRange`: SCP-939 hears the held Micro-HID at the
    /// source's `maxDistance` for the current phase, and not at all in Standby.
    pub fn sound_emission_range(&self, phase: u8) -> Option<f32> {
        let ranges = self.sound_ranges?;
        match phase {
            phase::WINDING_UP | phase::WOUND_UP_SUSTAIN => Some(ranges.windup),
            phase::WINDING_DOWN => Some(ranges.winddown),
            phase::FIRING => Some(ranges.firing),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SpeedModifier {
    pub active: bool,
    pub multiplier: f32,
    pub limit: f32,
}

impl SpeedModifier {
    fn write(self, writer: &mut NetworkWriter) {
        writer
            .write_bool(self.active)
            .write_f32(self.multiplier)
            .write_f32(self.limit);
    }
}

#[derive(Clone, Debug)]
pub struct Instance {
    pub energy: f32,
    pub broken: bool,
    pub equipped: bool,
    pub(crate) speed: Option<SpeedModifier>,
    /// `CycleController._phase` / `LastFiringMode`.
    pub phase: u8,
    pub mode: u8,
    /// `ServerWindUpProgress`.
    pub windup: f32,
    /// `InputSyncModule._lastReceived`.
    pub input: u8,
    /// `CycleController._serverIdleTimer`.
    idle_timer: f32,
    /// `ChargeFireModeModule._woundUpElapsed`.
    sustain_elapsed: f32,
    /// `ChargeFireModeModule._alreadyExploded`.
    exploded: bool,
    /// Whether the broken marker was already broadcast.
    broken_sent: bool,
    /// The last energy byte sent (`EnergyManagerModule._serverLastSentEnergy`).
    energy_sent: u8,
    /// The last windup byte sent (`WindupSyncModule.ReceivedData`).
    windup_sent: u8,
    /// The last phase sent (`CycleSyncModule.LastSentPhase`).
    phase_sent: Option<u8>,
    /// The most recent client backtrack (`BacktrackerModule`), with its arrival time.
    pub backtrack: Option<HidBacktrack>,
    pub backtrack_at: f64,
    last_update: Option<f64>,
    /// Wind-down readiness captured by `on_holstered` (which sets the phase
    /// directly, bypassing `update`'s transition detection); emitted as the
    /// next `update`'s WindDown event.
    wind_down_pending: Option<f32>,
}

impl Default for Instance {
    fn default() -> Self {
        Self {
            energy: 1.0,
            broken: false,
            equipped: false,
            speed: None,
            phase: phase::STANDBY,
            mode: mode::PRIMARY_FIRE,
            windup: 0.0,
            input: 0,
            idle_timer: 0.0,
            sustain_elapsed: 0.0,
            exploded: false,
            broken_sent: false,
            energy_sent: 255,
            windup_sent: 0,
            phase_sent: None,
            backtrack: None,
            backtrack_at: 0.0,
            last_update: None,
            wind_down_pending: None,
        }
    }
}

impl Instance {
    fn primary(&self) -> bool {
        self.input & input::PRIMARY != 0
    }

    fn secondary(&self) -> bool {
        self.input & input::SECONDARY != 0
    }

    /// `CycleController.UpdateStandby`: the three controllers are checked in prefab order
    /// (Primary, Charge, Broken) and the first one whose `ValidateStart` and `ValidateUpdate`
    /// both pass wins. With both inputs held a healthy HID therefore fires Primary.
    fn start_mode(&self) -> Option<u8> {
        if self.primary() && !self.broken {
            return Some(mode::PRIMARY_FIRE);
        }
        if self.secondary() && !self.broken {
            return Some(mode::CHARGE_FIRE);
        }
        if self.primary() && self.broken {
            return Some(mode::BROKEN_FIRE);
        }
        None
    }

    /// `ValidateUpdate`: the inputs still hold and energy remains. The broken mode
    /// (`BrokenFireModeModule.ValidateUpdate`) requires primary only and ignores `Broken`.
    fn validate_update(&self) -> bool {
        if self.broken {
            return self.primary() && self.energy > 0.0;
        }
        (self.primary() || self.secondary()) && self.energy > 0.0
    }

    /// `ValidateEnterFire`: primary pressed.
    fn validate_enter_fire(&self) -> bool {
        self.primary()
    }
}

/// What the session must do after a Micro-HID tick.
#[derive(Clone, Debug)]
pub enum HidEvent {
    /// `ServerFire`: beam damage along the owner's camera (the session traces it).
    Fire { serial: u16, mode: u8, damage: f32 },
    /// `ChargeFireModeModule.ServerExplode`: the overcharge explosion.
    Explode { serial: u16 },
    /// `CycleController.OnPhaseChanged` with `MicroHidPhase.WindingDown`: the wind-up progress
    /// at that moment (`HidStoppedReward`).
    WindDown { serial: u16, readiness: f32 },
}

#[derive(Clone, Debug, Default)]
pub struct MicroHids {
    pub template: Option<MicroHidTemplate>,
    pub instances: HashMap<u16, Instance>,
    /// `DrawAndInspectorModule.PickupAnimSerials`, registered by Micro-HID pedestals.
    pickup_serials: BTreeSet<u16>,
    cleared_speed: BTreeSet<u16>,
}

impl MicroHids {
    pub fn new(template: Option<MicroHidTemplate>) -> Self {
        Self {
            template,
            instances: HashMap::new(),
            pickup_serials: BTreeSet::new(),
            cleared_speed: BTreeSet::new(),
        }
    }

    pub fn get(&self, serial: u16) -> Option<&Instance> {
        self.instances.get(&serial)
    }

    pub fn get_mut(&mut self, serial: u16) -> Option<&mut Instance> {
        self.instances.get_mut(&serial)
    }

    fn speed_payload(sync: u8, serial: u16, modifier: Option<SpeedModifier>) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        w.write_u8(sync)
            .write_u16(serial)
            .write_bool(modifier.is_none());
        if let Some(modifier) = modifier {
            modifier.write(&mut w);
        }
        w.into_bytes()
    }

    pub(crate) fn set_speed(
        &mut self,
        serial: u16,
        modifier: Option<SpeedModifier>,
    ) -> Option<Effect> {
        let (sync, _) = self.template.as_ref()?.movement?;
        let instance = self.instances.get_mut(&serial)?;
        instance.speed = modifier;
        self.cleared_speed.remove(&serial);
        Some(Effect::SerialRpc {
            serial,
            item_type: crate::inventory::item::MICRO_HID,
            to: To::All,
            payload: Self::speed_payload(sync, serial, modifier),
        })
    }

    pub(crate) fn clear_removed_speeds(&mut self) -> Vec<Effect> {
        let Some((sync, _)) = self
            .template
            .as_ref()
            .and_then(|template| template.movement)
        else {
            return Vec::new();
        };
        std::mem::take(&mut self.cleared_speed)
            .into_iter()
            .map(|serial| Effect::SerialRpc {
                serial,
                item_type: crate::inventory::item::MICRO_HID,
                to: To::All,
                payload: Self::speed_payload(sync, serial, None),
            })
            .collect()
    }

    /// `MicroHIDItem.AllowHolster`: only in Standby.
    pub fn allow_holster(&self, serial: u16) -> bool {
        self.instances
            .get(&serial)
            .is_none_or(|i| i.phase == phase::STANDBY)
    }

    pub fn mobility_modifiers(&self, serial: u16) -> MobilityModifiers {
        if let Some(instance) = self
            .instances
            .get(&serial)
            .filter(|instance| instance.equipped)
            && let Some(template) = &self.template
        {
            let mut mobility = template.mobility;
            if let Some((_, default_limit)) = template.movement {
                let modifier = instance.speed.unwrap_or(SpeedModifier {
                    active: true,
                    multiplier: 1.0,
                    limit: default_limit,
                });
                if modifier.active {
                    mobility.movement_speed_multiplier *= modifier.multiplier;
                    mobility.movement_speed_limit =
                        mobility.movement_speed_limit.min(modifier.limit);
                }
            }
            return mobility;
        }
        MobilityModifiers::default()
    }

    fn energy_rpc(tmpl: Option<&MicroHidTemplate>, serial: u16, energy: f32) -> Option<Effect> {
        let tmpl = tmpl?;
        let mut w = NetworkWriter::new();
        w.write_u8(tmpl.energy_sync)
            .write_u16(serial)
            .write_u8((energy * 255.0) as u8);
        Some(Effect::SerialRpc {
            serial,
            item_type: crate::inventory::item::MICRO_HID,
            to: To::All,
            payload: w.into_bytes(),
        })
    }

    fn windup_rpc(tmpl: Option<&MicroHidTemplate>, serial: u16, windup: f32) -> Option<Effect> {
        let tmpl = tmpl?;
        let mut w = NetworkWriter::new();
        w.write_u8(tmpl.windup_sync)
            .write_u8((windup * 255.0).round_ties_even().clamp(0.0, 255.0) as u8);
        Some(Effect::SerialRpc {
            serial,
            item_type: crate::inventory::item::MICRO_HID,
            to: To::All,
            payload: w.into_bytes(),
        })
    }

    fn cycle_rpc(
        tmpl: Option<&MicroHidTemplate>,
        serial: u16,
        phase: u8,
        mode: u8,
    ) -> Option<Effect> {
        let tmpl = tmpl?;
        let mut w = NetworkWriter::new();
        w.write_u8(tmpl.cycle_sync)
            .write_u16(serial)
            .write_u8(phase);
        if phase != phase::STANDBY {
            w.write_u8(mode);
        }
        Some(Effect::SerialRpc {
            serial,
            item_type: crate::inventory::item::MICRO_HID,
            to: To::All,
            payload: w.into_bytes(),
        })
    }

    fn broken_rpc(tmpl: Option<&MicroHidTemplate>, serial: u16, broken: bool) -> Option<Effect> {
        let tmpl = tmpl?;
        let mut w = NetworkWriter::new();
        w.write_u8(tmpl.broken_sync)
            .write_u8(if broken { 0 } else { 2 })
            .write_u16(serial);
        Some(Effect::SerialRpc {
            serial,
            item_type: crate::inventory::item::MICRO_HID,
            to: To::All,
            payload: w.into_bytes(),
        })
    }

    /// `DrawAndInspectorModule` RPC type 0: the serials whose next equip plays the pickup sound.
    fn pickup_serials_payload(tmpl: &MicroHidTemplate, serials: &[u16]) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        w.write_u8(tmpl.draw_sync).write_u8(0);
        for serial in serials {
            w.write_u16(*serial);
        }
        w.into_bytes()
    }

    /// `MicroHIDPedestal.ServerFillChambers` -> `DrawAndInspectorModule.ServerRegisterSerial`.
    pub fn register_pickup_serial(&mut self, serial: u16) -> Vec<Effect> {
        let Some(tmpl) = &self.template else {
            return Vec::new();
        };
        self.pickup_serials.insert(serial);
        vec![Self::pickup_serial_rpc(tmpl, serial)]
    }

    fn pickup_serial_rpc(tmpl: &MicroHidTemplate, serial: u16) -> Effect {
        // Native ServerRegisterSerial is invoked on the item template. The outer
        // Autosync item serial is zero; the actual pickup serial is in its payload.
        Effect::SerialRpc {
            serial: 0,
            item_type: crate::inventory::item::MICRO_HID,
            to: To::All,
            payload: Self::pickup_serials_payload(tmpl, &[serial]),
        }
    }

    /// `ServerOnPlayerConnected`: energy, active cycles, broken serials, pickup animations.
    pub fn new_player_sync(&self) -> Vec<(u16, i32, Vec<u8>)> {
        let Some(tmpl) = &self.template else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let item = crate::inventory::item::MICRO_HID;
        // EnergyManagerModule: every serial's energy.
        let mut w = NetworkWriter::new();
        w.write_u8(tmpl.energy_sync);
        let mut serials: Vec<u16> = self.instances.keys().copied().collect();
        serials.sort_unstable();
        if let Some((sync, _)) = tmpl.movement {
            for serial in &serials {
                if let Some(speed) = self.instances[serial].speed {
                    out.push((0, item, Self::speed_payload(sync, *serial, Some(speed))));
                }
            }
        }
        for serial in &serials {
            let inst = &self.instances[serial];
            w.write_u16(*serial).write_u8((inst.energy * 255.0) as u8);
        }
        out.push((0, item, w.into_bytes()));
        // CycleSyncModule: the active (non-Standby) cycles.
        let mut w = NetworkWriter::new();
        w.write_u8(tmpl.cycle_sync);
        for serial in &serials {
            let inst = &self.instances[serial];
            if inst.phase != phase::STANDBY {
                w.write_u16(*serial)
                    .write_u8(inst.phase)
                    .write_u8(inst.mode);
            }
        }
        out.push((0, item, w.into_bytes()));
        // BrokenSyncModule: ResyncAll.
        let mut w = NetworkWriter::new();
        w.write_u8(tmpl.broken_sync).write_u8(1);
        for serial in &serials {
            if self.instances[serial].broken {
                w.write_u16(*serial);
            }
        }
        out.push((0, item, w.into_bytes()));
        // `DrawAndInspectorModule.ServerOnPlayerConnected`: all pedestal pickup animations.
        // `WindupSyncModule` has no such override; its server-side `ReceivedData` dedups per
        // serial, so a late joiner only receives future windup changes.
        if let Some(tmpl) = &self.template
            && !self.pickup_serials.is_empty()
        {
            let serials: Vec<u16> = self.pickup_serials.iter().copied().collect();
            out.push((0, item, Self::pickup_serials_payload(tmpl, &serials)));
        }
        out
    }

    pub fn on_added(&mut self, serial: u16, _reason: AddReason) -> Vec<Effect> {
        self.instances.entry(serial).or_default();
        let mut out = Vec::new();
        if let Some(inst) = self.instances.get(&serial) {
            if let Some(e) = Self::energy_rpc(self.template.as_ref(), serial, inst.energy) {
                out.push(e);
            }
            if inst.broken
                && let Some(e) = Self::broken_rpc(self.template.as_ref(), serial, true)
            {
                out.push(e);
            }
        }
        out
    }

    /// World pickups and inventory items share the same `serial`: removing from inventory on drop
    /// keeps the instance state (`energy`, `broken`); `destroy_serial` deletes it permanently.
    pub fn destroy_serial(&mut self, serial: u16) {
        if self
            .instances
            .remove(&serial)
            .is_some_and(|instance| instance.speed.is_some())
        {
            self.cleared_speed.insert(serial);
        }
        self.pickup_serials.remove(&serial);
    }

    pub fn on_equipped(&mut self, serial: u16, now: f64) -> Vec<Effect> {
        let inst = self.instances.entry(serial).or_default();
        inst.equipped = true;
        inst.last_update = Some(now);
        let mut out = Vec::new();
        // The native pickup preference is template-scoped and idempotent. Replay
        // immediately before the first equip sound marker, in case the client
        // was not ready or reloaded its template after pedestal registration.
        if let Some(tmpl) = &self.template {
            if self.pickup_serials.contains(&serial) {
                out.push(Self::pickup_serial_rpc(tmpl, serial));
            }
            let mut w = NetworkWriter::new();
            w.write_u8(tmpl.draw_sync).write_u8(1);
            out.push(Effect::SerialRpc {
                serial,
                item_type: crate::inventory::item::MICRO_HID,
                to: To::All,
                payload: w.into_bytes(),
            });
        }
        out
    }

    pub fn on_holstered(&mut self, serial: u16) -> Vec<Effect> {
        let mut out = Vec::new();
        let was_equipped = self
            .instances
            .get(&serial)
            .is_some_and(|inst| inst.equipped);
        if let Some(inst) = self.instances.get_mut(&serial) {
            inst.equipped = false;
            inst.input = 0;
            // The cycle winds down without an owner (`UpdatePhase` with `_hasOwner` false).
            if inst.phase != phase::STANDBY && inst.phase != phase::WINDING_DOWN {
                inst.wind_down_pending = Some(inst.windup);
                inst.phase = phase::WINDING_DOWN;
            }
        }
        // Inventory removal also invokes this helper on never-selected items.
        // Only a real holster emits the native audio-stop marker and removes
        // pickup preference. The existing mechanical state cleanup above is unchanged.
        if !was_equipped {
            return out;
        }
        self.pickup_serials.remove(&serial);
        if let Some(tmpl) = &self.template {
            let mut w = NetworkWriter::new();
            w.write_u8(tmpl.draw_sync).write_u8(2);
            out.push(Effect::SerialRpc {
                serial,
                item_type: crate::inventory::item::MICRO_HID,
                to: To::All,
                payload: w.into_bytes(),
            });
        }
        out
    }

    pub fn on_command(
        &mut self,
        serial: u16,
        payload: &[u8],
        now: f64,
    ) -> Result<Vec<Effect>, ReadError> {
        let Some(tmpl) = &self.template else {
            return Ok(Vec::new());
        };
        let mut r = NetworkReader::new(payload);
        let sync_id = r.read_u8()?;
        let mut out = Vec::new();
        if sync_id == tmpl.input_sync {
            // `InputSyncModule.ServerProcessCmd`: the flags byte.
            let flags = r.read_u8()?;
            if r.remaining() != 0 {
                return Err(ReadError::InvalidData("trailing HID input"));
            }
            if let Some(inst) = self.instances.get_mut(&serial) {
                inst.input = flags & (input::PRIMARY | input::SECONDARY);
            }
            return Ok(out);
        }
        if sync_id == tmpl.backtracker_sync() {
            // `BacktrackerModule.ServerProcessCmd`: owner pos/rot, then every detected
            // `(hub, position)` pair until the payload ends. The beam backtracks all of them.
            let backtrack = HidBacktrack::read(&mut r)?;
            if let Some(inst) = self.instances.get_mut(&serial) {
                inst.backtrack = Some(backtrack);
                inst.backtrack_at = now;
            }
            return Ok(out);
        }
        if sync_id == tmpl.draw_sync {
            // `DrawAndInspectorModule.ServerProcessCmd`: inspect echo.
            if r.remaining() != 0 {
                return Err(ReadError::InvalidData("trailing HID inspect"));
            }
            let mut w = NetworkWriter::new();
            w.write_u8(tmpl.draw_sync).write_u8(3);
            out.push(Effect::SerialRpc {
                serial,
                item_type: crate::inventory::item::MICRO_HID,
                to: To::All,
                payload: w.into_bytes(),
            });
            return Ok(out);
        }
        Ok(out)
    }

    /// `CycleController.UpdatePhase` + `EnergyManagerModule.EquipUpdate` for one instance.
    /// Returns the beam/explosion events the session must apply.
    pub fn update(&mut self, serial: u16, dt: f32, now: f64) -> (Vec<Effect>, Vec<HidEvent>) {
        let mut out = Vec::new();
        let mut events = Vec::new();
        let Some(inst) = self.instances.get_mut(&serial) else {
            return (out, events);
        };
        let params = mode_params(inst.mode);
        let previous_phase = inst.phase;
        if let Some(readiness) = inst.wind_down_pending.take() {
            events.push(HidEvent::WindDown { serial, readiness });
        }
        match inst.phase {
            phase::STANDBY => {
                inst.idle_timer += dt;
                if inst.idle_timer >= MIN_IDLE_COOLDOWN
                    && inst.equipped
                    && let Some(mode) = inst.start_mode()
                {
                    inst.idle_timer = 0.0;
                    inst.phase = phase::WINDING_UP;
                    inst.mode = mode;
                    inst.exploded = false;
                }
            }
            phase::WINDING_UP => {
                let params = mode_params(inst.mode);
                inst.windup = (inst.windup + params.wind_up_rate * dt).min(1.0);
                if !inst.equipped || !inst.validate_update() {
                    inst.phase = phase::WINDING_DOWN;
                } else if inst.windup >= 1.0 {
                    inst.phase = if inst.validate_enter_fire() {
                        phase::FIRING
                    } else {
                        phase::WOUND_UP_SUSTAIN
                    };
                    if inst.phase == phase::FIRING && inst.mode == mode::CHARGE_FIRE {
                        inst.energy = (inst.energy - START_FIRING_ENERGY_USE).max(0.0);
                    }
                    if inst.phase == phase::WOUND_UP_SUSTAIN {
                        inst.sustain_elapsed = 0.0;
                    }
                }
            }
            phase::WOUND_UP_SUSTAIN => {
                if !inst.equipped || !inst.validate_update() {
                    inst.phase = phase::WINDING_DOWN;
                } else if inst.validate_enter_fire() {
                    inst.phase = phase::FIRING;
                    if inst.mode == mode::CHARGE_FIRE {
                        inst.energy = (inst.energy - START_FIRING_ENERGY_USE).max(0.0);
                    }
                } else if inst.mode == mode::CHARGE_FIRE {
                    inst.sustain_elapsed += dt;
                    if inst.sustain_elapsed >= MAX_SUSTAIN && !inst.exploded {
                        inst.exploded = true;
                        inst.broken = true;
                        inst.energy = (inst.energy - EXPLOSION_ENERGY_PENALTY).max(0.0);
                        events.push(HidEvent::Explode { serial });
                    }
                }
            }
            phase::FIRING => {
                if !inst.equipped || !inst.validate_update() {
                    inst.phase = phase::WINDING_DOWN;
                } else {
                    events.push(HidEvent::Fire {
                        serial,
                        mode: inst.mode,
                        damage: params.damage_per_sec * dt,
                    });
                }
            }
            phase::WINDING_DOWN => {
                inst.windup = (inst.windup - params.wind_down_rate * dt).max(0.0);
                if inst.windup <= 0.0 {
                    inst.phase = phase::STANDBY;
                }
            }
            _ => {}
        }
        // `CycleController.Phase` setter: the change notification fires once per transition.
        if inst.phase == phase::WINDING_DOWN && previous_phase != phase::WINDING_DOWN {
            events.push(HidEvent::WindDown {
                serial,
                readiness: inst.windup,
            });
        }
        // `EnergyManagerModule.EquipUpdate`: drain by phase.
        if inst.phase != phase::STANDBY {
            let params = mode_params(inst.mode);
            let drain = match inst.phase {
                phase::WINDING_UP => params.drain_wind_up,
                phase::WOUND_UP_SUSTAIN => params.drain_sustain,
                phase::FIRING => params.drain_firing,
                _ => 0.0,
            };
            inst.energy = (inst.energy - drain * dt).max(0.0);
        }
        // Sync the changed values.
        let energy_byte = (inst.energy * 255.0) as u8;
        if energy_byte != inst.energy_sent {
            inst.energy_sent = energy_byte;
            if let Some(e) = Self::energy_rpc(self.template.as_ref(), serial, inst.energy) {
                out.push(e);
            }
        }
        let windup_byte = (inst.windup * 255.0).round_ties_even().clamp(0.0, 255.0) as u8;
        if windup_byte != inst.windup_sent {
            inst.windup_sent = windup_byte;
            if let Some(e) = Self::windup_rpc(self.template.as_ref(), serial, inst.windup) {
                out.push(e);
            }
        }
        if inst.phase_sent != Some(inst.phase) {
            inst.phase_sent = Some(inst.phase);
            if let Some(e) = Self::cycle_rpc(self.template.as_ref(), serial, inst.phase, inst.mode)
            {
                out.push(e);
            }
        }
        // `BrokenSyncModule`: the broken marker goes out once, when the overcharge
        // explosion breaks the weapon (not every tick afterwards).
        if inst.broken && inst.exploded && !inst.broken_sent {
            inst.broken_sent = true;
            if let Some(e) = Self::broken_rpc(self.template.as_ref(), serial, true) {
                out.push(e);
            }
        }
        let _ = now;
        (out, events)
    }

    /// `MicroHidDamageHandler(125, micro)`: the overcharge self-damage.
    pub fn explosion_player_damage() -> f32 {
        EXPLOSION_PLAYER_DAMAGE
    }

    pub fn set_scp914_state(
        &mut self,
        serial: u16,
        broken: Option<bool>,
        energy: Option<f32>,
    ) -> Vec<Effect> {
        let mut out = Vec::new();
        let inst = self.instances.entry(serial).or_default();
        if let Some(b) = broken
            && inst.broken != b
        {
            inst.broken = b;
            inst.broken_sent = b;
            if let Some(e) = Self::broken_rpc(self.template.as_ref(), serial, b) {
                out.push(e);
            }
        }
        if let Some(e) = energy {
            inst.energy = e.clamp(0.0, 1.0);
            inst.energy_sent = (inst.energy * 255.0) as u8;
            if let Some(rpc) = Self::energy_rpc(self.template.as_ref(), serial, inst.energy) {
                out.push(rpc);
            }
        }
        out
    }
}

impl MicroHidTemplate {
    fn backtracker_sync(&self) -> u8 {
        self.raw["subcomponents"]
            .as_array()
            .and_then(|subs| {
                subs.iter().enumerate().find_map(|(i, s)| {
                    s["script"]
                        .as_str()
                        .is_some_and(|s| s.ends_with(".BacktrackerModule"))
                        .then_some(i as u8)
                })
            })
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hids() -> MicroHids {
        let template = MicroHidTemplate {
            raw: serde_json::Value::Null,
            mobility: MobilityModifiers::default(),
            movement: Some((7, 5.4)),
            energy_sync: 1,
            cycle_sync: 2,
            broken_sync: 3,
            input_sync: 4,
            draw_sync: 5,
            windup_sync: 6,
            sound_ranges: None,
        };
        MicroHids::new(Some(template))
    }

    #[test]
    fn movement_override_replays_and_clears_on_item_destruction() {
        let mut hids = hids();
        hids.on_equipped(42, 0.0);
        let speed = SpeedModifier {
            active: true,
            multiplier: 0.5,
            limit: 3.0,
        };
        let effect = hids.set_speed(42, Some(speed)).unwrap();
        let Effect::SerialRpc { payload, .. } = effect else {
            panic!("expected a serial update")
        };
        assert_eq!(hids.mobility_modifiers(42).movement_speed_limit, 3.0);
        assert_eq!(hids.mobility_modifiers(42).movement_speed_multiplier, 0.5);
        assert!(
            hids.new_player_sync()
                .into_iter()
                .any(|(serial, _, data)| serial == 0 && data == payload)
        );
        hids.destroy_serial(42);
        assert!(matches!(hids.clear_removed_speeds().as_slice(),
            [Effect::SerialRpc { serial: 42, payload, .. }] if payload == &[7, 42, 0, 1]));
        assert!(hids.clear_removed_speeds().is_empty());
    }

    #[test]
    fn pedestal_serials_reach_late_joiners_but_windup_does_not() {
        let mut hids = hids();
        let effects = hids.register_pickup_serial(42);
        assert_eq!(effects.len(), 1);
        assert!(matches!(
            &effects[0],
            Effect::SerialRpc { serial, payload, .. }
                if *serial == 0 && payload == &vec![5, 0, 42, 0]
        ));

        let sync = hids.new_player_sync();
        assert!(
            sync.iter()
                .any(|(_, _, payload)| payload == &vec![5, 0, 42, 0]),
            "DrawAndInspectorModule.ServerOnPlayerConnected sends the pickup serials"
        );
        assert!(
            sync.iter()
                .all(|(_, _, payload)| payload.first() != Some(&6)),
            "WindupSyncModule has no ServerOnPlayerConnected override"
        );
    }

    #[test]
    fn pedestal_pickup_preference_precedes_equip_once_and_expires_on_holster() {
        let mut hids = hids();
        let serial = 42;
        let registration = hids.register_pickup_serial(serial);
        assert!(matches!(
            &registration[..],
            [Effect::SerialRpc { serial: 0, payload, .. }] if payload.as_slice() == [5, 0, 42, 0]
        ));
        hids.on_added(serial, AddReason::MapPickup);

        // Merely collecting or removing an unselected item is not a real holster.
        assert!(hids.on_holstered(serial).is_empty());
        assert!(
            hids.new_player_sync()
                .iter()
                .any(|(_, _, payload)| payload.as_slice() == [5, 0, 42, 0])
        );

        let equip = hids.on_equipped(serial, 1.0);
        assert!(matches!(
            &equip[..],
            [Effect::SerialRpc { serial: 0, payload: first, .. },
             Effect::SerialRpc { serial: 42, payload: second, .. }]
                if first.as_slice() == [5, 0, 42, 0] && second.as_slice() == [5, 1]
        ));
        assert!(
            hids.new_player_sync()
                .iter()
                .any(|(_, _, payload)| payload.as_slice() == [5, 0, 42, 0])
        );

        let holster = hids.on_holstered(serial);
        assert!(matches!(
            &holster[..],
            [Effect::SerialRpc { serial: 42, payload, .. }] if payload.as_slice() == [5, 2]
        ));
        assert!(
            hids.new_player_sync()
                .iter()
                .all(|(_, _, payload)| payload.as_slice() != [5, 0, 42, 0])
        );
        let equip_again = hids.on_equipped(serial, 2.0);
        assert!(matches!(
            &equip_again[..],
            [Effect::SerialRpc { serial: 42, payload, .. }] if payload.as_slice() == [5, 1]
        ));

        hids.register_pickup_serial(43);
        hids.destroy_serial(43);
        assert!(
            hids.new_player_sync()
                .iter()
                .all(|(_, _, payload)| payload.as_slice() != [5, 0, 43, 0])
        );
    }

    #[test]
    fn microhid_locker_pickup_then_inventory_selection_emits_native_sound_order() {
        use crate::inventory::{Inventories, ItemData, item};
        use crate::players::Players;
        use sl_net::world::World;
        use sl_net::{MirrorServer, ServerConfig};

        let mut data = ItemData::default();
        data.categories
            .insert(item::MICRO_HID, crate::inventory::category::SPECIAL_WEAPON);
        data.microhid = hids().template;
        let mut inv = Inventories::new(data);
        let mut world = World::new();
        let mut server = MirrorServer::new(ServerConfig::default());
        let players = Players::test_roster(&[(1, 10)]);
        inv.give(1, item::COIN, 1, &players, &mut world, &mut server, 0.0)
            .unwrap();
        inv.take_outbox();

        let serial = 42;
        assert!(inv.reserve_pickup_serial(serial));
        inv.microhids.register_pickup_serial(serial);
        assert!(inv.collect_from_locker(
            1,
            serial,
            item::MICRO_HID,
            &players,
            &mut world,
            &mut server,
            1.0
        ));
        assert!(inv.current(1).is_none());
        let draw = |outbox: Vec<crate::inventory::Outgoing>| {
            outbox
                .into_iter()
                .filter_map(|o| match o.effect {
                    Effect::SerialRpc {
                        serial,
                        item_type,
                        payload,
                        ..
                    } if item_type == crate::inventory::item::MICRO_HID
                        && payload.first() == Some(&5) =>
                    {
                        Some((serial, payload))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert!(
            draw(inv.take_outbox()).is_empty(),
            "collection does not play an equip sound"
        );
        assert_eq!(
            inv.select_serial(1, serial, &players, &mut world),
            Some((serial, item::MICRO_HID))
        );
        assert_eq!(
            draw(inv.take_outbox()),
            vec![(0, vec![5, 0, 42, 0]), (42, vec![5, 1])]
        );
        assert_eq!(inv.select_serial(1, 0, &players, &mut world), Some((0, -1)));
        assert_eq!(draw(inv.take_outbox()), vec![(42, vec![5, 2])]);
        assert_eq!(
            inv.select_serial(1, serial, &players, &mut world),
            Some((serial, item::MICRO_HID))
        );
        assert_eq!(draw(inv.take_outbox()), vec![(42, vec![5, 1])]);
    }

    #[test]
    fn sound_emission_ranges_follow_the_audio_controller_phase() {
        let mut tmpl = hids().template.unwrap();
        tmpl.sound_ranges = Some(SoundEmissionRanges {
            windup: 30.0,
            winddown: 25.0,
            firing: 45.0,
        });
        assert_eq!(tmpl.sound_emission_range(phase::WINDING_UP), Some(30.0));
        assert_eq!(
            tmpl.sound_emission_range(phase::WOUND_UP_SUSTAIN),
            Some(30.0)
        );
        assert_eq!(tmpl.sound_emission_range(phase::WINDING_DOWN), Some(25.0));
        assert_eq!(tmpl.sound_emission_range(phase::FIRING), Some(45.0));
        assert_eq!(tmpl.sound_emission_range(phase::STANDBY), None);
    }
}
