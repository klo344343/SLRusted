//! `StatusEffectBase` states, timed or (duration 0) until disabled, and the ticks of
//! `TickingEffectBase`. The player's SyncList carries their intensities.

use std::collections::HashMap;

use mirror_proto::{NetworkWriter, RemoteCall, function_hash};
use sl_net::server::RELIABLE;
use sl_net::{ConnectionId, MirrorServer, world::World};

use crate::inventory::item;
use crate::motor::MobilityModifiers;
use crate::players::Players;

#[allow(dead_code)]
const PLAYER_EFFECTS_CONTROLLER: &str = "PlayerEffectsController";
#[allow(dead_code)]
const TARGET_RPC_RECEIVE_PULSE: &str = "System.Void PlayerEffectsController::TargetRpcReceivePulse(Mirror.NetworkConnection,System.Byte)";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(clippy::enum_variant_names)]
pub enum Effect {
    /// `Scp1853`: the SCP-1853 candy effect; its intensity is clamped by `MaxIntensity`.
    Scp1853,
    AmnesiaVision,
    /// `AmnesiaItems`: SCP-939's amnestic cloud, a purely client-side inventory overlay.
    AmnesiaItems,
    /// `Asphyxiated`: the drowning effect, ticking damage is dealt by the water module.
    Asphyxiated,
    /// `Scp1344`: the active visor (its wearer ignores SCP-268 invisibility).
    Scp1344,
    /// `Scp1344Detected`: the marker on players seen through the active visor.
    Scp1344Detected,
    /// `Bleeding`: ticking damage that halves with every tick.
    Bleeding,
    Blurred,
    Burned,
    Concussed,
    /// `Corroding`: SCP-106's attack, ticking damage from the stored attacker.
    Corroding,
    /// `PocketCorroding`: the pocket dimension's movement penalty and ticking damage.
    PocketCorroding,
    Deafened,
    Decontaminating,
    Disabled,
    Ensnared,
    Exhausted,
    Flashed,
    Hemorrhage,
    Hypothermia,
    /// `Invigorated`: the SCP-207-free stamina boost.
    Invigorated,
    Poisoned,
    Scp207,
    /// `Invisible`: SCP-268's invisibility, read by the visibility controller.
    Invisible,
    /// `Sinkhole`: the SCP-106 sinkhole marker.
    Sinkhole,
    /// `Stained`: SCP-173's tantrum, x0.8 speed and no sprinting.
    Stained,
    SeveredHands,
    /// `RainbowTaste`: scales Hypothermia exposure and Bleeding damage.
    RainbowTaste,
    /// `BodyshotReduction`: reduces damage to the body only.
    BodyshotReduction,
    /// `DamageReduction`: reduces damage to every hitbox.
    DamageReduction,
    /// `MovementBoost.MovementSpeedMultiplier`: `(100 + intensity) / 100`.
    MovementBoost,
    /// `Vitality`: a marker read by Hypothermia and cleared by SCP-021-J.
    Vitality,
    /// `Traumatized`: the trauma marker applied by SCP-939's attack.
    Traumatized,
    /// `CardiacArrest`: SCP-049's attack, 8 damage per tick until cured or expired.
    CardiacArrest,
    /// `SoundtrackMute`: the soundtrack-muting marker applied by SCP-079.
    SoundtrackMute,
    /// `SpawnProtected`: spawn immunity. Damage is cancelled in `Session::deal_damage`.
    SpawnProtected,
    InsufficientLighting,
    /// `Scanned`: the breach scanner's detection marker.
    Scanned,
    /// `Strangled`: SCP-3114's hold; the SCP-3114 module deals the ticking damage.
    Strangled,
    /// `MarshmallowEffect`: the holiday disguise with damage and movement modifiers.
    MarshmallowEffect,
    /// `Ghostly`: the SCP-1344 phantom marker.
    Ghostly,
    /// `SilentWalk`: the silent-footsteps marker.
    SilentWalk,
    /// `FogControl`: the fog controller marker; `MaxIntensity` is 13.
    FogControl,
    /// `Slowness.MovementSpeedMultiplier`: `1 - intensity / 100`.
    Slowness,
    /// `BecomingFlamingo`: the alpha's transformation fog (Christmas / AprilFools).
    BecomingFlamingo,
    /// `Blindness`: the blindness marker whose intensity a heal reduces.
    Blindness,
    /// `SeveredEyes`: the vision loss marker.
    SeveredEyes,
    /// `PitDeath`: kills on landing or after the fallback delay.
    PitDeath,
    /// `Scp559Effect`: the cake slice (Christmas / AprilFools).
    Scp559Effect,
    /// `Scp956Target`: the pinata victim (`EffectReason` in the intensity).
    Scp956Target,
    /// `Snowed`: the snowball's marker (Christmas / AprilFools).
    Snowed,
    /// `Scp1576`: SCP-1576's duration, mirrored into the intensity byte.
    Scp1576,
    /// `Fade`: the fade-to-black marker.
    Fade,
    /// `Lightweight.JumpStrengthMultplier`: `1 + intensity / 100`.
    Lightweight,
    /// `HeavyFooted`: the heavy-footsteps marker.
    HeavyFooted,
    /// `SugarRush`: the sugar rush (Halloween).
    SugarRush,
    /// `Spicy`: the spicy candy effect (Halloween).
    Spicy,
    /// `Prismatic`: the prismatic candy effect (Halloween).
    Prismatic,
    /// `Metal`: the metal candy effect (Halloween), a pulse effect.
    Metal,
    /// `SugarHigh`: the sugar high (Halloween).
    SugarHigh,
    /// `SugarCrave`: the sugar craving (Halloween / Christmas).
    SugarCrave,
    /// `OrangeCandy`: the orange candy effect (Halloween).
    OrangeCandy,
    /// `OrangeWitness`: the orange witness marker (Halloween).
    OrangeWitness,
    /// `TraumatizedByEvil`: the evil marshmallow's marker (Halloween); SCP-500 heals it.
    TraumatizedByEvil,
    /// `WhiteCandy`: the white candy effect (Halloween).
    WhiteCandy,
    /// `SlowMetabolism`: the slow-metabolism effect (Halloween).
    SlowMetabolism,
    /// `TemporaryBypass`: the temporary friendly-fire bypass (Halloween).
    TemporaryBypass,
    /// `Scp1509Resurrected`: SCP-1509's resurrection marker.
    Scp1509Resurrected,
    /// `NightVision`: the night-vision marker.
    NightVision,
    /// `FocusedVision`: SCP-939's temporary focus (client-side).
    FocusedVision,
    /// `AnomalousRegeneration`: fills the hume shield and bypasses its cooldown.
    AnomalousRegeneration,
    /// `AnomalousTarget`: marks non-SCP players for the SCPs (TargetFinder).
    AnomalousTarget,
    /// `MouseLock`: the camera-lock technical effect (15.0).
    MouseLock,
    /// `Hexed`: SCP-953's bewitch marker; adrenaline halves its remaining time.
    Hexed,
    /// `Grappled`: SCP-953's grapple marker (interaction blocker), applied by the grapple handler.
    Grappled,
    /// `BarbedWire`: the barbed-wire hazard's ticking slow + damage.
    BarbedWire,
    AntiScp207,
    Rappelling,
}

/// `PlayerEffectsController.AllEffects` (and `_syncEffectsIntensity`) in prefab order.
pub(crate) const ALL: [Effect; 78] = [
    Effect::Scp1853,
    Effect::AmnesiaVision,
    Effect::AmnesiaItems,
    Effect::Asphyxiated,
    Effect::Scp1344,
    Effect::Scp1344Detected,
    Effect::Bleeding,
    Effect::Blurred,
    Effect::Burned,
    Effect::Concussed,
    Effect::Corroding,
    Effect::PocketCorroding,
    Effect::Deafened,
    Effect::Decontaminating,
    Effect::Disabled,
    Effect::Ensnared,
    Effect::Exhausted,
    Effect::Flashed,
    Effect::Hemorrhage,
    Effect::Hypothermia,
    Effect::Invigorated,
    Effect::Poisoned,
    Effect::Scp207,
    Effect::Invisible,
    Effect::Sinkhole,
    Effect::Stained,
    Effect::SeveredHands,
    Effect::RainbowTaste,
    Effect::BodyshotReduction,
    Effect::DamageReduction,
    Effect::MovementBoost,
    Effect::Vitality,
    Effect::Traumatized,
    Effect::CardiacArrest,
    Effect::SoundtrackMute,
    Effect::SpawnProtected,
    Effect::InsufficientLighting,
    Effect::Scanned,
    Effect::Strangled,
    Effect::MarshmallowEffect,
    Effect::Ghostly,
    Effect::SilentWalk,
    Effect::FogControl,
    Effect::Slowness,
    Effect::BecomingFlamingo,
    Effect::Blindness,
    Effect::SeveredEyes,
    Effect::PitDeath,
    Effect::Scp559Effect,
    Effect::Scp956Target,
    Effect::Snowed,
    Effect::Scp1576,
    Effect::Fade,
    Effect::Lightweight,
    Effect::HeavyFooted,
    Effect::SugarRush,
    Effect::Spicy,
    Effect::Prismatic,
    Effect::Metal,
    Effect::SugarHigh,
    Effect::SugarCrave,
    Effect::OrangeCandy,
    Effect::OrangeWitness,
    Effect::TraumatizedByEvil,
    Effect::WhiteCandy,
    Effect::SlowMetabolism,
    Effect::TemporaryBypass,
    Effect::Scp1509Resurrected,
    Effect::NightVision,
    Effect::FocusedVision,
    Effect::AnomalousRegeneration,
    Effect::AnomalousTarget,
    Effect::MouseLock,
    Effect::Hexed,
    Effect::Grappled,
    Effect::BarbedWire,
    Effect::AntiScp207,
    Effect::Rappelling,
];

/// `Bleeding.maxDamage`, the `damagePerTick` a freshly enabled effect starts from.
const BLEED_MAX_DAMAGE: f32 = 20.0;
/// `Bleeding.minDamage`.
pub(crate) const BLEED_MIN_DAMAGE: f32 = 2.0;
/// `MarshmallowEffect.TurnBackIntensityCode`.
const MARSHMALLOW_TURN_BACK_INTENSITY: u8 = u8::MAX;
/// `MarshmallowEffect.TurnBackTime`: the server's `TimeLeft` threshold for the turn-back.
const MARSHMALLOW_TURN_BACK_TIME: f32 = 1.1;

/// `IHolidayEffect.IsAvailable`: prefab indices filtered by `GameCore.Version.ActiveHoliday`.
/// The four arrays are `None`, `Christmas`, `Halloween` and `AprilFools`.
const AVAILABLE: [&[usize]; 4] = [
    &[
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
        25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 40, 41, 42, 43, 45, 46, 47, 51, 52,
        53, 54, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77,
    ],
    &[
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
        25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47,
        48, 49, 50, 51, 52, 53, 54, 60, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77,
    ],
    &[
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
        25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 45, 46, 47, 51,
        52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74,
        75, 76, 77,
    ],
    &[
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
        25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 40, 41, 42, 43, 44, 45, 46, 47, 48,
        49, 50, 51, 52, 53, 54, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77,
    ],
];

impl Effect {
    /// `PlayerEffectsController.TryGetEffect` by the component's script name.
    pub(crate) fn from_script(script: &str) -> Option<Self> {
        ALL.into_iter().find(|effect| effect.script() == script)
    }

    /// The effect's GameObject name, which `TryGetEffect` matches as a prefix.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Scp1853 => "Scp1853",
            Self::AmnesiaVision => "AmnesiaVision",
            Self::AmnesiaItems => "AmnesiaItems",
            Self::Asphyxiated => "Asphyxiated",
            Self::Scp1344 => "Scp1344",
            Self::Scp1344Detected => "Scp1344Detected",
            Self::Bleeding => "Bleeding",
            Self::Blurred => "Blurred",
            Self::Burned => "Burned",
            Self::Concussed => "Concussed",
            Self::Corroding => "Corroding",
            Self::PocketCorroding => "PocketCorroding",
            Self::Deafened => "Deafened",
            Self::Decontaminating => "Decontaminating",
            Self::Disabled => "Disabled",
            Self::Ensnared => "Ensnared",
            Self::Exhausted => "Exhausted",
            Self::Flashed => "Flashed",
            Self::Hemorrhage => "Hemorrhage",
            Self::Hypothermia => "Hypothermia",
            Self::Invigorated => "Invigorated",
            Self::Poisoned => "Poisoned",
            Self::Scp207 => "Scp207",
            Self::Rappelling => "Rappelling",
            Self::AntiScp207 => "AntiScp207",
            Self::Invisible => "Invisible",
            Self::Sinkhole => "Sinkhole",
            Self::Stained => "Stained",
            Self::SeveredHands => "SeveredHands",
            Self::RainbowTaste => "RainbowTaste",
            Self::BodyshotReduction => "BodyshotReduction",
            Self::DamageReduction => "DamageReduction",
            Self::MovementBoost => "MovementBoost",
            Self::Vitality => "Vitality",
            Self::Traumatized => "Traumatized",
            Self::CardiacArrest => "CardiacArrest",
            Self::SoundtrackMute => "SoundtrackMute",
            Self::SpawnProtected => "SpawnProtected",
            Self::InsufficientLighting => "InsufficientLighting",
            Self::Scanned => "Scanned",
            Self::Strangled => "Strangled",
            Self::MarshmallowEffect => "MarshmallowEffect",
            Self::Ghostly => "Ghostly",
            Self::SilentWalk => "SilentWalk",
            Self::FogControl => "FogControl",
            Self::Slowness => "Slowness",
            Self::BecomingFlamingo => "BecomingFlamingo",
            Self::Blindness => "Blindness",
            Self::SeveredEyes => "SeveredEyes",
            Self::PitDeath => "PitDeath",
            Self::Scp559Effect => "Scp559Effect",
            Self::Scp956Target => "Scp956Target",
            Self::Snowed => "Snowed",
            Self::Scp1576 => "Scp1576",
            Self::Fade => "Fade",
            Self::Lightweight => "Lightweight",
            Self::HeavyFooted => "HeavyFooted",
            Self::SugarRush => "SugarRush",
            Self::Spicy => "Spicy",
            Self::Prismatic => "Prismatic",
            Self::Metal => "Metal",
            Self::SugarHigh => "SugarHigh",
            Self::SugarCrave => "SugarCrave",
            Self::OrangeCandy => "OrangeCandy",
            Self::OrangeWitness => "OrangeWitness",
            Self::TraumatizedByEvil => "Traumatized (Evil)",
            Self::WhiteCandy => "WhiteCandy",
            Self::SlowMetabolism => "SlowMetabolism",
            Self::TemporaryBypass => "TemporaryBypass",
            Self::Scp1509Resurrected => "Scp1509Resurrected",
            Self::NightVision => "NightVision",
            Self::FocusedVision => "FocusedVision",
            Self::AnomalousRegeneration => "AnomalousRegeneration",
            Self::AnomalousTarget => "AnomalousTarget",
            Self::MouseLock => "MouseLock",
            Self::Hexed => "Hexed",
            Self::Grappled => "Grappled",
            Self::BarbedWire => "BarbedWire",
        }
    }

    /// `TryGetEffect`'s component script name.
    pub(crate) fn script(self) -> &'static str {
        match self {
            Self::Scp1853 => "CustomPlayerEffects.Scp1853",
            Self::AmnesiaVision => "CustomPlayerEffects.AmnesiaVision",
            Self::AmnesiaItems => "CustomPlayerEffects.AmnesiaItems",
            Self::Asphyxiated => "CustomPlayerEffects.Asphyxiated",
            Self::Scp1344 => "CustomPlayerEffects.Scp1344",
            Self::Scp1344Detected => "CustomPlayerEffects.Scp1344Detected",
            Self::Bleeding => "CustomPlayerEffects.Bleeding",
            Self::Blurred => "CustomPlayerEffects.Blurred",
            Self::Burned => "CustomPlayerEffects.Burned",
            Self::Concussed => "CustomPlayerEffects.Concussed",
            Self::Corroding => "CustomPlayerEffects.Corroding",
            Self::PocketCorroding => "CustomPlayerEffects.PocketCorroding",
            Self::Deafened => "CustomPlayerEffects.Deafened",
            Self::Decontaminating => "CustomPlayerEffects.Decontaminating",
            Self::Disabled => "CustomPlayerEffects.Disabled",
            Self::Ensnared => "CustomPlayerEffects.Ensnared",
            Self::Exhausted => "CustomPlayerEffects.Exhausted",
            Self::Flashed => "CustomPlayerEffects.Flashed",
            Self::Hemorrhage => "CustomPlayerEffects.Hemorrhage",
            Self::Hypothermia => crate::scp244::HYPOTHERMIA,
            Self::Invigorated => "CustomPlayerEffects.Invigorated",
            Self::Poisoned => "CustomPlayerEffects.Poisoned",
            Self::Scp207 => "CustomPlayerEffects.Scp207",
            Self::Rappelling => {
                "PlayerRoles.FirstPersonControl.Spawnpoints.SpawnSequences.NtfHelicopter.Rappelling"
            }
            Self::AntiScp207 => "CustomPlayerEffects.AntiScp207",
            Self::Invisible => "CustomPlayerEffects.Invisible",
            Self::Sinkhole => "CustomPlayerEffects.Sinkhole",
            Self::Stained => "CustomPlayerEffects.Stained",
            Self::SeveredHands => "CustomPlayerEffects.SeveredHands",
            Self::RainbowTaste => "CustomPlayerEffects.RainbowTaste",
            Self::BodyshotReduction => "CustomPlayerEffects.BodyshotReduction",
            Self::DamageReduction => "CustomPlayerEffects.DamageReduction",
            Self::MovementBoost => "CustomPlayerEffects.MovementBoost",
            Self::Vitality => "CustomPlayerEffects.Vitality",
            Self::Traumatized => "CustomPlayerEffects.Traumatized",
            Self::CardiacArrest => "CustomPlayerEffects.CardiacArrest",
            Self::SoundtrackMute => "CustomPlayerEffects.SoundtrackMute",
            Self::SpawnProtected => "CustomPlayerEffects.SpawnProtected",
            Self::InsufficientLighting => "CustomPlayerEffects.InsufficientLighting",
            Self::Scanned => "CustomPlayerEffects.Scanned",
            Self::Strangled => "CustomPlayerEffects.Strangled",
            Self::MarshmallowEffect => "InventorySystem.Items.MarshmallowMan.MarshmallowEffect",
            Self::Ghostly => "CustomPlayerEffects.Ghostly",
            Self::SilentWalk => "CustomPlayerEffects.SilentWalk",
            Self::FogControl => "CustomPlayerEffects.FogControl",
            Self::Slowness => "CustomPlayerEffects.Slowness",
            Self::BecomingFlamingo => "CustomPlayerEffects.BecomingFlamingo",
            Self::Blindness => "CustomPlayerEffects.Blindness",
            Self::SeveredEyes => "CustomPlayerEffects.SeveredEyes",
            Self::PitDeath => "CustomPlayerEffects.PitDeath",
            Self::Scp559Effect => "Scp559Effect",
            Self::Scp956Target => "Scp956Target",
            Self::Snowed => "Snowed",
            Self::Scp1576 => "CustomPlayerEffects.Scp1576",
            Self::Fade => "CustomPlayerEffects.Fade",
            Self::Lightweight => "CustomPlayerEffects.Lightweight",
            Self::HeavyFooted => "CustomPlayerEffects.HeavyFooted",
            Self::SugarRush => "CustomPlayerEffects.SugarRush",
            Self::Spicy => "CustomPlayerEffects.Spicy",
            Self::Prismatic => "CustomPlayerEffects.Prismatic",
            Self::Metal => "CustomPlayerEffects.Metal",
            Self::SugarHigh => "CustomPlayerEffects.SugarHigh",
            Self::SugarCrave => "CustomPlayerEffects.SugarCrave",
            Self::OrangeCandy => "CustomPlayerEffects.OrangeCandy",
            Self::OrangeWitness => "CustomPlayerEffects.OrangeWitness",
            Self::TraumatizedByEvil => "CustomPlayerEffects.TraumatizedByEvil",
            Self::WhiteCandy => "CustomPlayerEffects.WhiteCandy",
            Self::SlowMetabolism => "CustomPlayerEffects.SlowMetabolism",
            Self::TemporaryBypass => "CustomPlayerEffects.TemporaryBypass",
            Self::Scp1509Resurrected => "CustomPlayerEffects.Scp1509Resurrected",
            Self::NightVision => "CustomPlayerEffects.NightVision",
            Self::FocusedVision => "CustomPlayerEffects.FocusedVision",
            Self::AnomalousRegeneration => "CustomPlayerEffects.AnomalousRegeneration",
            Self::AnomalousTarget => "CustomPlayerEffects.AnomalousTarget",
            Self::MouseLock => "CustomPlayerEffects.MouseLock",
            Self::Hexed => "CustomPlayerEffects.Hexed",
            Self::Grappled => "CustomPlayerEffects.Grappled",
            Self::BarbedWire => "CustomPlayerEffects.BarbedWire",
        }
    }

    /// Whether the effect is in `AllEffects` for this holiday.
    pub(crate) fn available(self, active_holiday: i32) -> bool {
        let table = match active_holiday {
            crate::seasonal::holiday::CHRISTMAS => AVAILABLE[1],
            crate::seasonal::holiday::HALLOWEEN => AVAILABLE[2],
            crate::seasonal::holiday::APRIL_FOOLS => AVAILABLE[3],
            _ => AVAILABLE[0],
        };
        table.contains(&(self as usize))
    }

    /// `StatusEffectBase.MaxIntensity`: only `FogControl` and `Scp1853` override the byte limit.
    pub(crate) fn max_intensity(self) -> u8 {
        match self {
            // `FogControl.MaxIntensity = Enum.GetValues<FogType>().Length`.
            Self::FogControl => 13,
            // `Scp1853.MaxIntensity => 20`.
            Self::Scp1853 => 20,
            _ => u8::MAX,
        }
    }

    /// `StatusEffectBase.EffectClassification`: everything not overridden is `Negative`.
    fn negative(self) -> bool {
        !matches!(
            self,
            Self::AnomalousRegeneration
                | Self::AntiScp207
                | Self::BodyshotReduction
                | Self::DamageReduction
                | Self::Fade
                | Self::FocusedVision
                | Self::FogControl
                | Self::Ghostly
                | Self::HeavyFooted
                | Self::InsufficientLighting
                | Self::Invisible
                | Self::Invigorated
                | Self::Lightweight
                | Self::Metal
                | Self::MovementBoost
                | Self::NightVision
                | Self::OrangeCandy
                | Self::Prismatic
                | Self::RainbowTaste
                | Self::Scanned
                | Self::Scp1344
                | Self::Scp1509Resurrected
                | Self::Scp1576
                | Self::Scp1853
                | Self::Scp207
                | Self::SilentWalk
                | Self::SoundtrackMute
                | Self::SpawnProtected
                | Self::SugarHigh
                | Self::SugarRush
                | Self::Vitality
                | Self::WhiteCandy
        )
    }

    /// The other `CokeBase` on the player, whose conflict disables this one and makes its
    /// owner explode (`CokeBase.CheckConflicts`).
    pub(crate) fn other_cola(self) -> Option<Self> {
        match self {
            Self::Scp207 => Some(Self::AntiScp207),
            Self::AntiScp207 => Some(Self::Scp207),
            _ => None,
        }
    }

    /// `IMovementSpeedModifier` and `IStaminaModifier` for an enabled status effect.
    fn mobility(self, intensity: u8, disabled_speed: f32, rainbow: f32) -> MobilityModifiers {
        let mut modifiers = MobilityModifiers::default();
        match self {
            Self::MovementBoost => {
                modifiers.movement_speed_multiplier = (100.0 + f32::from(intensity)) / 100.0;
            }
            Self::Slowness => {
                modifiers.movement_speed_multiplier = (1.0 - f32::from(intensity) * 0.01).max(0.0);
                modifiers.sprinting_disabled = intensity == 100;
            }
            Self::Disabled => {
                modifiers.movement_speed_multiplier = (disabled_speed - 1.0) * rainbow + 1.0;
            }
            Self::PocketCorroding => {
                // `PocketCorroding.MovementSpeedMultiplier` and `SprintingDisabled`.
                modifiers.movement_speed_multiplier = 0.75;
                modifiers.sprinting_disabled = true;
            }
            Self::Invigorated | Self::Scp207 => modifiers.stamina_usage_multiplier = 0.0,
            // CardiacArrest.StaminaUsageMultiplier; sprinting stays allowed.
            Self::CardiacArrest => modifiers.stamina_usage_multiplier = 3.0,
            // Corroding.StaminaRegenMultiplier = 0.
            Self::Corroding => modifiers.stamina_regen_multiplier = 0.0,
            // Asphyxiated.StaminaRegenMultiplier = 0; its tick drains stamina directly.
            Self::Asphyxiated => modifiers.stamina_regen_multiplier = 0.0,
            // Ensnared: MovementSpeedMultiplier = 0, MovementSpeedLimit = 0,
            // SprintingDisabled = true.
            Self::Ensnared | Self::Rappelling => {
                modifiers.movement_speed_multiplier = 0.0;
                modifiers.movement_speed_limit = 0.0;
                modifiers.sprinting_disabled = true;
            }
            // Stained: x0.8 speed, sprinting disabled.
            Self::Stained => {
                modifiers.movement_speed_multiplier = 0.8;
                modifiers.sprinting_disabled = true;
            }
            Self::Strangled => {
                // `Strangled.Enabled`: `MovementSpeedLimit = 0f` and
                // `IStaminaModifier.SprintingDisabled`. The local-player look/speed override
                // in `UpdateInputOverride` has no dedicated-server equivalent.
                modifiers.movement_speed_limit = 0.0;
                modifiers.sprinting_disabled = true;
            }
            Self::Scp559Effect => {
                modifiers.movement_speed_multiplier = 1.05;
                modifiers.stamina_usage_multiplier = 0.5;
            }
            Self::MarshmallowEffect => {
                // `MarshmallowEffect.MovementSpeedMultiplier = 1.55f` and `SprintingDisabled`.
                // Its 0.5 speed limit is gated on `IsLocalPlayer`, so a dedicated server keeps
                // the default limit.
                modifiers.movement_speed_multiplier = 1.55;
                modifiers.sprinting_disabled = true;
            }
            // `SlowMetabolism.MovementSpeedMultiplier = 0.9f`.
            Self::SlowMetabolism => modifiers.movement_speed_multiplier = 0.9,
            // `SugarCrave.StaminaUsageMultiplier/StaminaRegenMultiplier = 0`.
            Self::SugarCrave => {
                modifiers.stamina_usage_multiplier = 0.0;
                modifiers.stamina_regen_multiplier = 0.0;
            }
            // `SugarRush`: 1.5 speed, no stamina usage, forced sprint (the latter is a client
            // movement override and is not simulated for real players).
            Self::SugarRush => {
                modifiers.movement_speed_multiplier = 1.5;
                modifiers.stamina_usage_multiplier = 0.0;
            }
            // `Metal.MovementSpeedMultiplier = 0.75f`; its gravity is a separate FPC override.
            Self::Metal => modifiers.movement_speed_multiplier = 0.75,
            // `BarbedWire`: x0.5 speed, limit 1, sprinting disabled.
            Self::BarbedWire => {
                modifiers.movement_speed_multiplier = 0.5;
                modifiers.movement_speed_limit = 1.0;
                modifiers.sprinting_disabled = true;
            }
            // `Hexed.StaminaUsageMultiplier = 1.2`.
            Self::Hexed => modifiers.stamina_usage_multiplier = 1.2,
            // `Sinkhole`: speed multiplier `1 - _slowAmount * 0.01`, sprinting disabled.
            // `_slowAmount` is a serialized prefab field the extractor does not dump;
            // the shipped config template's `sinkhole_slow_amount: 30` is the only
            // installed-game evidence for its value.
            Self::Sinkhole => {
                modifiers.movement_speed_multiplier = 0.7;
                modifiers.sprinting_disabled = true;
            }
            // `Grappled` (interaction blocker) and `MouseLock` (camera lock) have
            // no server-side mobility modifier; their application paths belong to
            // the SCP-953 / hazard work.
            Self::Grappled | Self::MouseLock => {}
            Self::Scp956Target => {
                // `Scp956Target.IsAffected` gates the lock (2.2 s candy / 10 s child); the
                // session applies it via `scp956_target_locked` once the effect aged enough.
            }
            _ => {}
        }
        modifiers
    }

    /// `IJumpModifierEffect.JumpStrengthMultplier` at `intensity` (both implementing effects).
    pub(crate) fn jump_multiplier(self, intensity: u8) -> f32 {
        match self {
            // `Lightweight.JumpStrengthMultplier = 1 + intensity * 0.01`.
            Self::Lightweight => 1.0 + f32::from(intensity) * 0.01,
            // `HeavyFooted.JumpStrengthMultplier = Mathf.Max(1 - intensity * 0.01, 0)`.
            Self::HeavyFooted => (1.0 - f32::from(intensity) * 0.01).max(0.0),
            // `BarbedWire.JumpStrengthMultplier = 0.5`.
            Self::BarbedWire => 0.5,
            _ => 1.0,
        }
    }

    /// `IDamageModifierEffect.GetDamageModifier` at `intensity`. `body` is whether the
    /// handler's hitbox is `HitboxType.Body`, `rainbow` is `RainbowTaste.CurrentMultiplier`.
    pub(crate) fn damage_multiplier(self, intensity: u8, body: bool, rainbow: f32) -> f32 {
        match self {
            Self::BodyshotReduction if body => {
                const MULTIPLIERS: [f32; 5] = [1.0, 0.95, 0.9, 0.875, 0.85];
                MULTIPLIERS[(intensity as usize).min(MULTIPLIERS.len() - 1)]
            }
            Self::DamageReduction => 1.0 - f32::from(intensity) * 0.005,
            // `Burned.DamageMultiplier = 0.25 * RainbowTaste.CurrentMultiplier(hub) + 1`.
            Self::Burned => 1.0 + 0.25 * rainbow,
            // `MarshmallowEffect.GetDamageModifier` returns a constant 0.75 while enabled.
            Self::MarshmallowEffect => 0.75,
            _ => 1.0,
        }
    }

    /// `RainbowTaste.CurrentMultiplier`.
    pub(crate) fn rainbow_multiplier(intensity: u8) -> f32 {
        const MULTIPLIERS: [f32; 4] = [1.0, 0.6, 0.4, 0.35];
        MULTIPLIERS[(intensity as usize).min(MULTIPLIERS.len() - 1)]
    }

    fn heals_with(self, item: i32) -> bool {
        match self {
            Self::Burned => matches!(item, item::MEDKIT | item::SCP500),
            Self::Concussed => matches!(item, item::SCP500 | item::ADRENALINE | item::PAINKILLERS),
            Self::Deafened | Self::Scp1853 | Self::Poisoned => item == item::SCP500,
            // CardiacArrest.IsHealable: SCP-500 and Adrenaline.
            Self::CardiacArrest => matches!(item, item::SCP500 | item::ADRENALINE),
            // CokeBase.IsHealable: SCP-500's UseMedicalItem disables both colas.
            Self::Scp207 | Self::AntiScp207 => item == item::SCP500,
            // `SlowMetabolism.IsHealable`: SCP-500 clears the purple-candy effect.
            Self::SlowMetabolism => item == item::SCP500,
            Self::Bleeding => item == item::MEDKIT,
            // Scp559Effect.IsHealable and TraumatizedByEvil.IsHealable.
            Self::Scp559Effect | Self::TraumatizedByEvil => item == item::SCP500,
            _ => false,
        }
    }
}

/// `PlayerEffectsController.TryGetEffect(string)`: the first effect whose GameObject name
/// starts with `text`, ignoring case. Console and test hooks also pass a script class name;
/// `TraumatizedByEvil`'s GameObject name is `Traumatized (Evil)`, so accept its class name as
/// an alias before falling back to the native prefix lookup.
pub(crate) fn by_name(text: &str) -> Option<Effect> {
    let class = text.rsplit('.').next().unwrap_or(text);
    if let Some(effect) = ALL.into_iter().find(|effect| {
        effect
            .script()
            .rsplit('.')
            .next()
            .is_some_and(|script| script.eq_ignore_ascii_case(class))
    }) {
        return Some(effect);
    }
    let wanted = text.to_lowercase();
    ALL.into_iter()
        .find(|e| e.name().to_lowercase().starts_with(&wanted))
}

/// `TickingEffectBase`: the next tick and the ticks so far.
struct Ticks {
    interval: f64,
    next: f64,
    count: u32,
}

#[derive(Default)]
pub(crate) struct Effects {
    expires: HashMap<(ConnectionId, Effect), f64>,
    /// `StatusEffectBase.Duration`: the last total duration, kept across disables
    /// (only `ServerSetState` overwrites it; `ServerChangeDuration(add)` adds to it).
    durations: HashMap<(ConnectionId, Effect), f32>,
    /// The current intensity of every enabled effect (`StatusEffectBase._intensity`).
    intensities: HashMap<(ConnectionId, Effect), u8>,
    ticks: HashMap<(ConnectionId, Effect), Ticks>,
    /// `Bleeding.damagePerTick`, reset to `maxDamage` whenever the effect is enabled.
    bleed_damage: HashMap<ConnectionId, f32>,
    /// `Scp956Target._activeTime`: when the effect was last enabled (0 when disabled).
    scp956_enabled_at: HashMap<ConnectionId, f64>,
    /// `PitDeath._activeElapsed` is measured on the simulation clock.
    pit_death_enabled_at: HashMap<ConnectionId, f64>,
    /// Connections whose `MarshmallowEffect` changed from a nonzero intensity to 255, drained
    /// by `Session` to call `MarshmallowItem.ServerRequestHolster` while the item is equipped.
    marshmallow_holsters: Vec<ConnectionId>,
    /// Connections whose `Exhausted` just became enabled; `Exhausted.Enabled` clamps stamina
    /// to `MaxStamina = 0.5f` once, and `Session` drains this list.
    exhausted_clamps: Vec<ConnectionId>,
    /// The simulation clock of the last update or state change; `Disable` hooks that start a
    /// timed effect (such as `WhiteCandy.Disabled`) need it without taking another parameter.
    clock: f64,
    /// `Prismatic._lastSaveTime`: the last death save, used for the 0.25 s damage immunity and
    /// the 2 s tesla immunity. Kept after the effect is disabled, as in the C# component.
    prismatic_saves: HashMap<ConnectionId, f64>,
    /// Reused plan for `advance`: ordered expiry work plus the white-candy follow-up. Computing
    /// it does not mutate the state, so it can later be prepared away from the owner.
    expiry_plan_scratch: crate::systems::effect_plan::ExpiryPlan,
    /// Intensity changes awaiting Session dispatch to plugins, in change order.
    /// Every authoritative mutation path records here exactly once per actual
    /// change; disconnect cleanup (`forget`) deliberately does not.
    pub(crate) pending_changes: Vec<(ConnectionId, Effect, u8)>,
}

impl Effects {
    pub(crate) fn is_indefinite(&self, conn: ConnectionId, effect: Effect) -> bool {
        self.intensity(conn, effect) > 0
            && self.expires.get(&(conn, effect)) == Some(&f64::INFINITY)
    }

    /// `Scp956Target.IsAffected` on the server (the RTT term is irrelevant on a dedicated
    /// server): 10 s at intensity 255 (HasCandy), 2.2 s at any other intensity (Child).
    pub(crate) fn scp956_target_affected(&self, conn: ConnectionId, now: f64) -> bool {
        let Some(&enabled_at) = self.scp956_enabled_at.get(&conn) else {
            return false;
        };
        let delay = if self.intensity(conn, Effect::Scp956Target) == u8::MAX {
            10.0
        } else {
            2.2
        };
        now - enabled_at > delay
    }

    /// `StatusEffectBase.AllowEnabling`. Lowering an intensity is always allowed; raising it
    /// depends on the classification and on the effect's explicit override.
    fn allows_enabling(&self, conn: ConnectionId, effect: Effect, now: f64) -> bool {
        const ALWAYS: &[Effect] = &[
            Effect::Corroding,
            Effect::Decontaminating,
            Effect::PitDeath,
            Effect::Rappelling,
            Effect::PocketCorroding,
            Effect::SeveredEyes,
            Effect::SeveredHands,
            Effect::Spicy,
        ];
        const NO_VITALITY_CHECK: &[Effect] = &[
            Effect::Blindness,
            Effect::CardiacArrest,
            Effect::Deafened,
            Effect::Ensnared,
            Effect::Flashed,
            Effect::Scanned,
            Effect::Sinkhole,
            Effect::Slowness,
            Effect::Strangled,
            Effect::Traumatized,
        ];
        if ALWAYS.contains(&effect) || !effect.negative() {
            return true;
        }
        if self.active(conn, Effect::SpawnProtected, now) {
            return false;
        }
        if NO_VITALITY_CHECK.contains(&effect) {
            return true;
        }
        !self.active(conn, Effect::Vitality, now)
    }

    /// `StatusEffectBase.ServerChangeDuration(addDuration: true)` with the requested intensity.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn extend_state(
        &mut self,
        conn: ConnectionId,
        effect: Effect,
        intensity: u8,
        duration: f32,
        now: f64,
        players: &Players,
        world: &mut World,
    ) {
        // `ServerSetState` assigns `Intensity` before `ServerChangeDuration(addDuration: true)`,
        // which sets `TimeLeft = Duration = Duration + duration` (only for a positive
        // addition). `Flashed.IntensityChanged` writes `TimeLeft` in between, but the
        // change-duration call right after overwrites it with the new `Duration`.
        let new_duration = if duration > 0.0 {
            self.durations.get(&(conn, effect)).copied().unwrap_or(0.0) + duration
        } else {
            duration
        };
        self.set_state(conn, effect, intensity, new_duration, now, players, world);
    }

    /// `PlayerEffectsController.EnableEffect(duration, addDuration: false)`: a re-enable
    /// replaces `Duration` and `TimeLeft` instead of adding to the remaining time.
    pub(crate) fn enable(
        &mut self,
        conn: ConnectionId,
        effect: Effect,
        duration: f32,
        now: f64,
        players: &Players,
        world: &mut World,
    ) {
        self.set_state(conn, effect, 1, duration, now, players, world);
    }

    /// `EnableEffect(0)`: on until disabled.
    pub(crate) fn enable_until_disabled(
        &mut self,
        conn: ConnectionId,
        effect: Effect,
        now: f64,
        players: &Players,
        world: &mut World,
    ) {
        self.set_state(conn, effect, 1, 0.0, now, players, world);
    }

    /// `PlayerEffectsController.ChangeState(intensity)` with the default duration. Returns the
    /// cola that the fresh one conflicted with (`CokeBase.CheckConflicts`): the effect already
    /// on stays enabled and goes on to explode, the incoming drink is disabled by the caller.
    pub(crate) fn change_state(
        &mut self,
        conn: ConnectionId,
        effect: Effect,
        intensity: u8,
        now: f64,
        players: &Players,
        world: &mut World,
    ) -> Option<Effect> {
        if intensity == 0 {
            self.disable(conn, effect, players, world);
            return None;
        }
        // `IConflictableEffect.OnEnabled` only runs on a 0 -> nonzero transition.
        if !self.active(conn, effect, now)
            && let Some(other) = effect.other_cola()
            && self.active(conn, other, now)
        {
            return Some(other);
        }
        self.set_state(conn, effect, intensity, 0.0, now, players, world);
        None
    }

    /// `StatusEffectBase.ServerSetState`: intensity first, then `ServerChangeDuration`.
    /// A non-positive duration leaves the effect on until it is disabled.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_state(
        &mut self,
        conn: ConnectionId,
        effect: Effect,
        intensity: u8,
        duration: f32,
        now: f64,
        players: &Players,
        world: &mut World,
    ) {
        if intensity == 0 {
            // Only WhiteCandy's explicit disable starts another timed effect.
            // Use this call's simulation clock, not a prior effect's clock.
            if effect == Effect::WhiteCandy
                && now.is_finite()
                && self.expires.contains_key(&(conn, effect))
            {
                self.clock = now;
            }
            self.disable(conn, effect, players, world);
            return;
        }
        if !duration.is_finite() || !players.factory.effect_available(effect.script()) {
            return;
        }
        self.clock = now;
        // `Blindness.CheckConflicts` disables an already enabled `Flashed`, and vice versa
        // through the `Flashed` guard in the original `Intensity` setter.
        if effect == Effect::Blindness {
            self.disable(conn, Effect::Flashed, players, world);
        } else if effect == Effect::Flashed && self.active(conn, Effect::Blindness, now) {
            return;
        }
        // The three Halloween candy effects disable each other in `Enabled()`. The calls happen
        // only on the 0 -> nonzero transition: re-adding duration must not restart the conflict.
        if !self.active(conn, effect, now)
            && matches!(
                effect,
                Effect::OrangeCandy | Effect::WhiteCandy | Effect::Metal
            )
        {
            for other in [Effect::OrangeCandy, Effect::WhiteCandy, Effect::Metal] {
                if other != effect && self.active(conn, other, now) {
                    self.disable(conn, other, players, world);
                }
            }
        }
        let expires = if duration > 0.0 {
            now + f64::from(duration)
        } else {
            f64::INFINITY
        };
        self.expires.insert((conn, effect), expires);
        self.durations.insert((conn, effect), duration);
        // `ServerSetState` sets `Intensity` first; `Enabled()` and the tick reset only run when the
        // gate lets a zero intensity rise, and the intensity byte is clamped by `MaxIntensity`.
        if self.set_intensity(conn, effect, intensity, now, players, world) {
            // `StatusEffectBase.Enabled` and `TickingEffectBase.Enabled`.
            self.restart_ticks(conn, effect, now, players);
            if effect == Effect::Bleeding {
                self.bleed_damage.insert(conn, BLEED_MAX_DAMAGE);
            }
            if effect == Effect::Scp956Target {
                self.scp956_enabled_at.insert(conn, now);
            }
            if effect == Effect::PitDeath {
                self.pit_death_enabled_at.insert(conn, now);
            }
            if effect == Effect::Exhausted {
                self.exhausted_clamps.push(conn);
            }
        }
    }

    /// `TickingEffectBase.Enabled` restarts the ticks. `CardiacArrest.Enabled` sets the first
    /// tick to the current frame instead of a full interval.
    fn restart_ticks(&mut self, conn: ConnectionId, effect: Effect, now: f64, players: &Players) {
        if let Some(interval) = players.factory.tick_interval(effect.script())
            && interval > 0.0
        {
            let interval = f64::from(interval);
            self.ticks.insert(
                (conn, effect),
                Ticks {
                    interval,
                    next: if effect == Effect::CardiacArrest {
                        now
                    } else {
                        now + interval
                    },
                    count: 0,
                },
            );
        }
    }

    /// Every connection with the effect enabled now, in a stable order.
    pub(crate) fn owners(&self, effect: Effect, now: f64) -> Vec<ConnectionId> {
        let mut out: Vec<ConnectionId> = self
            .expires
            .keys()
            .filter_map(|&(conn, e)| {
                (e == effect && self.active(conn, effect, now)).then_some(conn)
            })
            .collect();
        out.sort_unstable();
        out
    }

    /// `StatusEffectBase.Intensity` of an enabled effect, 0 when it is off.
    pub(crate) fn intensity(&self, conn: ConnectionId, effect: Effect) -> u8 {
        self.intensities.get(&(conn, effect)).copied().unwrap_or(0)
    }

    /// `StatusEffectBase.Intensity`: a raise is gated by `AllowEnabling`, a reduction is always
    /// applied. Returns true when this call enabled the effect (0 to nonzero).
    fn set_intensity(
        &mut self,
        conn: ConnectionId,
        effect: Effect,
        intensity: u8,
        now: f64,
        players: &Players,
        world: &mut World,
    ) -> bool {
        let previous = self.intensity(conn, effect);
        if intensity <= previous || self.allows_enabling(conn, effect, now) {
            self.force_intensity(conn, effect, intensity, players, world)
        } else {
            false
        }
    }

    /// `StatusEffectBase.Intensity` assigned from the effect's own update (as
    /// `SlowMetabolism.OnTick` does): this bypasses `AllowEnabling` for an already enabled
    /// effect, but still clamps to `MaxIntensity`.
    pub(crate) fn set_intensity_direct(
        &mut self,
        conn: ConnectionId,
        effect: Effect,
        intensity: u8,
        players: &Players,
        world: &mut World,
    ) -> bool {
        self.force_intensity(conn, effect, intensity, players, world)
    }

    /// `StatusEffectBase.ForceIntensity`: ignores `AllowEnabling` but still clamps to
    /// `MaxIntensity`, syncs the byte and runs the `IntensityChanged` transition.
    fn force_intensity(
        &mut self,
        conn: ConnectionId,
        effect: Effect,
        intensity: u8,
        players: &Players,
        world: &mut World,
    ) -> bool {
        let previous = self.intensity(conn, effect);
        let intensity = intensity.min(effect.max_intensity());
        if previous == intensity {
            return false;
        }
        self.pending_changes.push((conn, effect, intensity));
        self.intensities.insert((conn, effect), intensity);
        Self::sync(conn, effect, intensity, players, world);
        if effect == Effect::MarshmallowEffect
            && previous != 0
            && intensity == MARSHMALLOW_TURN_BACK_INTENSITY
        {
            self.marshmallow_holsters.push(conn);
        }
        previous == 0 && intensity > 0
    }

    /// `MarshmallowEffect.OnEffectUpdate`: a timed, still-enabled effect sets intensity 255
    /// once `TimeLeft <= TurnBackTime`. The expiry itself is handled by `advance`, which runs
    /// after this update like `StatusEffectBase.Update` (`RefreshTime` before `OnEffectUpdate`).
    pub(crate) fn update_marshmallow_turnbacks(
        &mut self,
        now: f64,
        players: &Players,
        world: &mut World,
    ) {
        let conns: Vec<ConnectionId> = self
            .expires
            .keys()
            .filter_map(|&(conn, effect)| {
                (effect == Effect::MarshmallowEffect && self.active(conn, effect, now))
                    .then_some(conn)
            })
            .collect();
        for conn in conns {
            if self.intensity(conn, Effect::MarshmallowEffect) == MARSHMALLOW_TURN_BACK_INTENSITY {
                continue;
            }
            if self
                .time_left(conn, Effect::MarshmallowEffect, now)
                .is_some_and(|left| left <= MARSHMALLOW_TURN_BACK_TIME)
            {
                self.set_intensity(
                    conn,
                    Effect::MarshmallowEffect,
                    MARSHMALLOW_TURN_BACK_INTENSITY,
                    now,
                    players,
                    world,
                );
            }
        }
    }

    /// The holster requests recorded by `MarshmallowEffect.IntensityChanged`.
    pub(crate) fn take_marshmallow_holsters(&mut self) -> Vec<ConnectionId> {
        std::mem::take(&mut self.marshmallow_holsters)
    }

    /// `Exhausted.Enabled` requests made since the last frame.
    pub(crate) fn take_exhausted_clamps(&mut self) -> Vec<ConnectionId> {
        std::mem::take(&mut self.exhausted_clamps)
    }

    /// `FirstPersonMovementModule.VelocityForState` and `FpcStateProcessor` combine active effects.
    pub(crate) fn mobility(
        &self,
        conn: ConnectionId,
        now: f64,
        disabled_speed: f32,
    ) -> MobilityModifiers {
        let mut modifiers = MobilityModifiers::default();
        for effect in [
            Effect::MovementBoost,
            Effect::Slowness,
            Effect::Disabled,
            Effect::PocketCorroding,
            Effect::Invigorated,
            Effect::Scp207,
            Effect::CardiacArrest,
            Effect::Asphyxiated,
            Effect::Ensnared,
            Effect::Rappelling,
            Effect::Stained,
            Effect::Strangled,
            Effect::Scp559Effect,
            Effect::MarshmallowEffect,
            Effect::SlowMetabolism,
            Effect::SugarCrave,
            Effect::SugarRush,
            Effect::Metal,
            Effect::Hexed,
            Effect::BarbedWire,
        ] {
            if self.active(conn, effect, now) {
                let rainbow =
                    if effect == Effect::Disabled && self.active(conn, Effect::RainbowTaste, now) {
                        Effect::rainbow_multiplier(self.intensity(conn, Effect::RainbowTaste))
                    } else {
                        1.0
                    };
                modifiers.combine(effect.mobility(
                    self.intensity(conn, effect),
                    disabled_speed,
                    rainbow,
                ));
            }
        }
        // `Scp956Target.IsAffected`: the lock starts 2.2 s (HasCandy) or 10 s (Child) after
        // the effect was enabled; the server ignores the RTT compensation term.
        if self.scp956_target_affected(conn, now) {
            modifiers.movement_speed_multiplier = 0.0;
            modifiers.movement_speed_limit = 0.0;
            modifiers.sprinting_disabled = true;
        }
        modifiers
    }

    /// `FpcJumpController.Jump`: multiplies the role's jump speed by every enabled
    /// `IJumpModifierEffect` (Lightweight, HeavyFooted and BarbedWire).
    pub(crate) fn jump_multiplier(&self, conn: ConnectionId, now: f64) -> f32 {
        let mut multiplier = 1.0;
        for effect in [Effect::Lightweight, Effect::HeavyFooted, Effect::BarbedWire] {
            if self.active(conn, effect, now) {
                multiplier *= effect.jump_multiplier(self.intensity(conn, effect));
            }
        }
        multiplier
    }

    /// `Bleeding.damagePerTick` of the next tick (20 until the first tick halves it).
    pub(crate) fn bleed_damage(&self, conn: ConnectionId) -> f32 {
        self.bleed_damage
            .get(&conn)
            .copied()
            .unwrap_or(BLEED_MAX_DAMAGE)
    }

    /// The `damagePerTick` after `Bleeding.OnTick` applied it: half, clamped to
    /// `minDamage..maxDamage`.
    pub(crate) fn halve_bleed_damage(&mut self, conn: ConnectionId) {
        let damage = self.bleed_damage(conn) * 0.5;
        self.bleed_damage
            .insert(conn, damage.clamp(BLEED_MIN_DAMAGE, BLEED_MAX_DAMAGE));
    }

    /// `DisableEffect`.
    pub(crate) fn disable(
        &mut self,
        conn: ConnectionId,
        effect: Effect,
        players: &Players,
        world: &mut World,
    ) {
        if self.intensity(conn, effect) > 0 {
            self.pending_changes.push((conn, effect, 0));
        }
        self.ticks.remove(&(conn, effect));
        self.intensities.remove(&(conn, effect));
        if effect == Effect::Bleeding {
            self.bleed_damage.remove(&conn);
        }
        if effect == Effect::Scp956Target {
            self.scp956_enabled_at.remove(&conn);
        }
        if effect == Effect::PitDeath {
            self.pit_death_enabled_at.remove(&conn);
        }
        if effect == Effect::Exhausted {
            self.exhausted_clamps.retain(|&owner| owner != conn);
        }
        if self.expires.remove(&(conn, effect)).is_some() {
            Self::sync(conn, effect, 0, players, world);
            // `WhiteCandy.Disabled`: the player can pass through doors and use a temporary
            // friendly-fire bypass for the next 3 s (intensity 2, default duration).
            if effect == Effect::WhiteCandy {
                self.set_state(
                    conn,
                    Effect::TemporaryBypass,
                    2,
                    3.0,
                    self.clock,
                    players,
                    world,
                );
            }
        }
    }

    /// `TickingEffectBase.OnEffectUpdate`: at most one tick per frame per effect, even when the
    /// simulation clock skipped several intervals. Disabled effects never tick.
    /// Turns an effect on without a player object to sync it.
    #[cfg(test)]
    pub(crate) fn activate_for_test(&mut self, conn: ConnectionId, effect: Effect) {
        self.intensities.insert((conn, effect), 1);
        self.expires.insert((conn, effect), f64::INFINITY);
    }

    #[cfg(test)]
    pub(crate) fn take_ticks(&mut self, now: f64) -> Vec<(ConnectionId, Effect, u32)> {
        let mut due = Vec::new();
        self.take_ticks_into(now, &mut due);
        due
    }

    /// Like [`Self::take_ticks`], but writes into a caller-provided buffer so hot paths can
    /// reuse its allocation.
    pub(crate) fn take_ticks_into(&mut self, now: f64, due: &mut Vec<(ConnectionId, Effect, u32)>) {
        for (&(conn, effect), t) in &mut self.ticks {
            // Read the two maps directly: `active` would immutably borrow all of `self` while
            // `ticks` is already mutably borrowed.
            let enabled = self
                .intensities
                .get(&(conn, effect))
                .is_some_and(|&intensity| intensity > 0)
                && self.expires.get(&(conn, effect)).is_some_and(|t| *t > now);
            if enabled && t.next <= now {
                due.push((conn, effect, t.count));
                t.count += 1;
                t.next += t.interval;
            }
        }
        due.sort_by_key(|(conn, _, count)| (*conn, *count));
    }

    /// `StatusEffectBase.IsEnabled` together with a still-running `TimeLeft`. A timed effect whose
    /// `TimeLeft` reached zero is disabled by `StatusEffectBase.Update` before `OnEffectUpdate`.
    pub(crate) fn active(&self, conn: ConnectionId, effect: Effect, now: f64) -> bool {
        self.intensity(conn, effect) > 0
            && self.expires.get(&(conn, effect)).is_some_and(|t| *t > now)
    }

    /// `Scp956Target._activeTime`: seconds since the effect was enabled (0 when off).
    #[allow(dead_code)]
    pub(crate) fn scp956_active_time(&self, conn: ConnectionId, now: f64) -> f64 {
        self.scp956_enabled_at
            .get(&conn)
            .map_or(0.0, |t| (now - t).max(0.0))
    }

    pub(crate) fn pit_death_elapsed(&self, conn: ConnectionId, now: f64) -> Option<f64> {
        self.pit_death_enabled_at
            .get(&conn)
            .map(|start| now - start)
    }

    /// `StatusEffectBase.TimeLeft`: what is left of a timed effect (none when it is off).
    pub(crate) fn time_left(&self, conn: ConnectionId, effect: Effect, now: f64) -> Option<f32> {
        let expires = *self.expires.get(&(conn, effect))?;
        Some((expires - now).max(0.0) as f32)
    }

    /// `Scp1576.OnEffectUpdate`: the intensity mirrors `TimeLeft`, truncated to a byte, and an
    /// intensity of 0 disables the effect (`StatusEffectBase.TimeLeft` reaching zero).
    pub(crate) fn follow_remaining_time(
        &mut self,
        effect: Effect,
        now: f64,
        players: &Players,
        world: &mut World,
    ) {
        let conns: Vec<ConnectionId> = self
            .expires
            .keys()
            .filter_map(|&(conn, e)| (e == effect).then_some(conn))
            .collect();
        for conn in conns {
            let Some(left) = self.time_left(conn, effect, now) else {
                continue;
            };
            let intensity = left.clamp(0.0, 255.0) as u8;
            if intensity == 0 {
                self.disable(conn, effect, players, world);
                continue;
            }
            if self.intensity(conn, effect) == intensity {
                continue;
            }
            self.set_intensity(conn, effect, intensity, now, players, world);
        }
    }

    /// `StatusEffectBase.Update` for every timed effect. The scan is a pure plan; removal and
    /// SyncVar writes remain here in the plan's order, so the sequential wire order is unchanged.
    pub(crate) fn advance(&mut self, now: f64, players: &Players, world: &mut World) {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::EFFECTS);
        self.clock = now;
        let mut plan = std::mem::take(&mut self.expiry_plan_scratch);
        crate::systems::effect_plan::plan_into(&self.expires, now, &mut plan);
        for expiry in &plan.expired {
            if !crate::systems::effect_plan::still_expired(&self.expires, *expiry, now) {
                continue;
            }
            let (conn, effect) = (expiry.connection, expiry.effect);
            if self.intensity(conn, effect) > 0 {
                self.pending_changes.push((conn, effect, 0));
            }
            self.ticks.remove(&(conn, effect));
            self.intensities.remove(&(conn, effect));
            if effect == Effect::Bleeding {
                self.bleed_damage.remove(&conn);
            }
            if effect == Effect::Scp956Target {
                self.scp956_enabled_at.remove(&conn);
            }
            Self::sync(conn, effect, 0, players, world);
        }
        self.expires.retain(|_, expires_at| *expires_at > now);
        // `WhiteCandy.Disabled` runs on expiry too, not only on an explicit `DisableEffect`.
        for &conn in &plan.white_candy {
            self.set_state(conn, Effect::TemporaryBypass, 2, 3.0, now, players, world);
        }
        self.expiry_plan_scratch = plan;
    }

    pub(crate) fn use_medicine(
        &mut self,
        conn: ConnectionId,
        item: i32,
        simulation_now: f64,
        players: &Players,
        world: &mut World,
    ) {
        // `Hexed.OnHeal` (ICustomHealableEffect): adrenaline halves the effect's
        // remaining TimeLeft, which advances with scaled Time.deltaTime.
        if item == item::ADRENALINE
            && let Some(expires_at) = self.expires.get_mut(&(conn, Effect::Hexed))
        {
            *expires_at = simulation_now + (*expires_at - simulation_now).max(0.0) * 0.5;
        }
        // `Bleeding.IsHealable`: SCP-500 resets the damage per tick but does not disable the
        // effect (it returns false), the medkit heals it away.
        if item == item::SCP500 && self.expires.contains_key(&(conn, Effect::Bleeding)) {
            self.bleed_damage.insert(conn, BLEED_MIN_DAMAGE);
        }
        // `Blindness.OnHeal` reduces a healable intensity to its minimum.
        if item == item::SCP500 && (16..=100).contains(&self.intensity(conn, Effect::Blindness)) {
            self.pending_changes.push((conn, Effect::Blindness, 15));
            self.intensities.insert((conn, Effect::Blindness), 15);
            Self::sync(conn, Effect::Blindness, 15, players, world);
        }
        let healed: Vec<Effect> = self
            .intensities
            .iter()
            .filter(|&(&(owner, effect), &intensity)| {
                owner == conn && intensity > 0 && effect.heals_with(item)
            })
            .map(|(&(_, effect), _)| effect)
            .collect();
        self.expires.retain(|&(owner, effect), _| {
            if owner != conn || !effect.heals_with(item) {
                return true;
            }
            self.ticks.remove(&(owner, effect));
            self.intensities.remove(&(owner, effect));
            if effect == Effect::Scp956Target {
                self.scp956_enabled_at.remove(&owner);
            }
            Self::sync(conn, effect, 0, players, world);
            false
        });
        for effect in healed {
            self.pending_changes.push((conn, effect, 0));
        }
    }

    /// `StatusEffectBase.OnRoleChanged` disables every effect. `BecomingFlamingo` overrides it
    /// and stays enabled when the new role is an `Scp1507Role`, so `Session::change_role` can
    /// keep that one effect (`StatusEffectBase.OnRoleChanged` is only called in that case).
    pub(crate) fn reset(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        keep: Option<Effect>,
    ) {
        let cleared: Vec<Effect> = self
            .intensities
            .iter()
            .filter_map(|(&(owner, effect), &intensity)| {
                (owner == conn && intensity > 0 && Some(effect) != keep).then_some(effect)
            })
            .collect();
        for effect in cleared {
            self.pending_changes.push((conn, effect, 0));
        }
        self.marshmallow_holsters.retain(|&owner| owner != conn);
        self.exhausted_clamps.retain(|&owner| owner != conn);
        self.ticks
            .retain(|&(owner, effect), _| owner != conn || Some(effect) == keep);
        self.bleed_damage.remove(&conn);
        self.scp956_enabled_at.remove(&conn);
        self.pit_death_enabled_at.remove(&conn);
        self.prismatic_saves.remove(&conn);
        self.expires.retain(|&(owner, effect), _| {
            if owner != conn || Some(effect) == keep {
                return true;
            }
            Self::sync(conn, effect, 0, players, world);
            false
        });
        self.intensities
            .retain(|&(owner, effect), _| owner != conn || Some(effect) == keep);
    }

    pub(crate) fn forget(&mut self, conn: ConnectionId) {
        // Disconnect cleanup records nothing and drops queued changes so a
        // later drain cannot attribute them to a reused connection ID.
        self.pending_changes.retain(|&(owner, _, _)| owner != conn);
        self.marshmallow_holsters.retain(|&owner| owner != conn);
        self.exhausted_clamps.retain(|&owner| owner != conn);
        self.expires.retain(|&(owner, _), _| owner != conn);
        self.durations.retain(|&(owner, _), _| owner != conn);
        self.intensities.retain(|&(owner, _), _| owner != conn);
        self.ticks.retain(|&(owner, _), _| owner != conn);
        self.bleed_damage.retain(|&owner, _| owner != conn);
        self.scp956_enabled_at.remove(&conn);
        self.pit_death_enabled_at.remove(&conn);
        self.prismatic_saves.remove(&conn);
    }

    /// `Prismatic._lastSaveTime` after a death save.
    pub(crate) fn prismatic_save(&self, conn: ConnectionId) -> Option<f64> {
        self.prismatic_saves.get(&conn).copied()
    }

    /// `Prismatic.GetDamageModifier`: records the death save time. The caller disables the
    /// effect through the same code path as any other `DisableEffect`.
    pub(crate) fn save_prismatic(&mut self, conn: ConnectionId, now: f64) {
        self.prismatic_saves.insert(conn, now);
    }

    /// `PlayerEffectsController.ServerSendPulse<T>()`: sends `TargetRpcReceivePulse` to `target`
    /// and any spectators currently spectating `target` (`spectators`).
    #[allow(dead_code, clippy::too_many_arguments)]
    pub(crate) fn send_pulse(
        target: ConnectionId,
        spectators: &[ConnectionId],
        effect: Effect,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(player) = players.get(target) else {
            return;
        };
        let (Some(component_index), Some(effect_index)) = (
            players.factory.component_index(PLAYER_EFFECTS_CONTROLLER),
            players.factory.effect_index(effect.script()),
        ) else {
            return;
        };
        let Ok(effect_index) = u8::try_from(effect_index) else {
            return;
        };
        let mut w = NetworkWriter::new();
        w.write_u8(effect_index);
        let call = RemoteCall {
            net_id: player.net_id,
            component_index,
            function_hash: function_hash(TARGET_RPC_RECEIVE_PULSE),
            payload: w.into_bytes(),
        };
        world.send_target_rpc(server, call.clone(), Some(target), RELIABLE, now);
        for &spec in spectators {
            if spec != target {
                world.send_target_rpc(server, call.clone(), Some(spec), RELIABLE, now);
            }
        }
    }

    fn sync(
        conn: ConnectionId,
        effect: Effect,
        intensity: u8,
        players: &Players,
        world: &mut World,
    ) {
        if let Some(player) = players.get(conn)
            && let Some(object) = world.get_mut(player.net_id)
        {
            players.factory.set_effect(object, effect, intensity);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::{PlayerConfig, PlayerFactory};
    use sl_net::ServerConfig;
    use std::{path::Path, sync::Arc};

    /// The full player prefab is needed for SyncList writes and tick intervals. Missing data
    /// skips the test, as in the other suites that read `data/`.
    fn player_harness() -> Option<(Players, World, MirrorServer)> {
        player_harness_with_holiday(0)
    }

    fn player_harness_with_holiday(active_holiday: i32) -> Option<(Players, World, MirrorServer)> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        player_harness_from(&root, active_holiday)
    }

    fn player_harness_from(
        root: &Path,
        active_holiday: i32,
    ) -> Option<(Players, World, MirrorServer)> {
        if !root.join("world/identities.json").exists() {
            return None;
        }
        let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).ok()?);
        let templates =
            sl_proto::Templates::load(&schema, &root.join("world/identities.json")).ok()?;
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let mut players = Players::new(
            PlayerFactory::new(schema, &templates, PlayerConfig::default(), active_holiday).ok()?,
            "salt".into(),
        );
        players.spawn_host(&mut world, &mut server, 0.0).ok()?;
        server.on_connected(1, 0.0);
        players
            .on_add_player(&mut world, &mut server, 1, 0.0)
            .ok()??;
        Some((players, world, server))
    }

    #[test]
    fn all_schema_effects_have_a_variant_and_a_stock_index() {
        let root = std::env::var_os("SLRUSTED_TEST_DATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data"));
        if std::env::var_os("SLRUSTED_STRICT_FIXTURES").is_some() {
            assert!(
                root.join("schema/schema.json").exists()
                    && root.join("world/identities.json").exists()
            );
        }
        if !root.join("schema/schema.json").exists() {
            return;
        }
        let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
        assert_eq!(
            ALL.len(),
            schema.status_effects.len(),
            "regenerate schema.json and update Effect::ALL"
        );
        assert_eq!(ALL.len(), 78);
        for script in schema.status_effects.keys() {
            assert!(
                Effect::from_script(script).is_some(),
                "missing Effect variant for {script}"
            );
        }
        if !root.join("world/identities.json").exists() {
            return;
        }
        let templates =
            sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
        for (holiday, anomalous_index) in [
            (0, 54),
            (crate::seasonal::holiday::CHRISTMAS, 60),
            (crate::seasonal::holiday::HALLOWEEN, 67),
            (crate::seasonal::holiday::APRIL_FOOLS, 58),
        ] {
            let factory =
                PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), holiday)
                    .unwrap();
            assert_eq!(
                factory.effect_index(Effect::Scp1853.script()),
                Some(0),
                "regenerate identities.json if the AllEffects order changed"
            );
            assert_eq!(
                factory.effect_index(Effect::AnomalousTarget.script()),
                Some(anomalous_index),
                "regenerate identities.json if the holiday {holiday} AllEffects order changed"
            );
        }
    }

    #[test]
    fn reapplying_a_timed_effect_replaces_its_duration() {
        let Some((players, mut world, _)) = player_harness() else {
            return;
        };
        let mut effects = Effects::default();
        effects.enable(1, Effect::MovementBoost, 10.0, 0.0, &players, &mut world);
        assert_eq!(effects.time_left(1, Effect::MovementBoost, 0.0), Some(10.0));
        // `ServerChangeDuration(addDuration: false)` overwrites `Duration` and `TimeLeft`.
        effects.enable(1, Effect::MovementBoost, 4.0, 2.0, &players, &mut world);
        assert_eq!(effects.time_left(1, Effect::MovementBoost, 2.0), Some(4.0));
    }

    #[test]
    fn additive_duration_extends_an_active_effect_instead_of_replacing_it() {
        let Some((players, mut world, _)) = player_harness() else {
            return;
        };
        let mut effects = Effects::default();
        effects.enable(1, Effect::Invigorated, 3.0, 0.0, &players, &mut world);
        // `ServerChangeDuration(2f, addDuration: true)` accumulates into `Duration`
        // (3 + 2) and resets `TimeLeft` to it, refilling the elapsed second.
        effects.extend_state(1, Effect::Invigorated, 1, 2.0, 1.0, &players, &mut world);
        assert_eq!(effects.time_left(1, Effect::Invigorated, 1.0), Some(5.0));
        assert_eq!(effects.time_left(1, Effect::Invigorated, 4.5), Some(1.5));
        // A plain re-enable replaces the whole duration again.
        effects.enable(1, Effect::Invigorated, 1.0, 5.0, &players, &mut world);
        assert_eq!(effects.time_left(1, Effect::Invigorated, 5.0), Some(1.0));
    }

    /// `Flashed.IntensityChanged` writes `TimeLeft = intensity * 0.1f`, but the
    /// `ServerChangeDuration` that `ServerSetState` runs right after assigns
    /// `TimeLeft = Duration` (accumulated), overwriting it.
    #[test]
    fn flashed_additive_duration_starts_from_the_intensity_byte() {
        let Some((players, mut world, _)) = player_harness() else {
            return;
        };
        let mut effects = Effects::default();
        effects.extend_state(1, Effect::Flashed, 1, 0.5, 0.0, &players, &mut world);
        assert_eq!(effects.time_left(1, Effect::Flashed, 0.0), Some(0.5));
        effects.extend_state(1, Effect::Flashed, 1, 0.5, 0.1, &players, &mut world);
        assert_eq!(effects.time_left(1, Effect::Flashed, 0.1), Some(1.0));
        // A non-additive state change overwrites TimeLeft with Duration after the byte changes.
        effects.set_state(1, Effect::Flashed, 3, 0.4, 0.1, &players, &mut world);
        assert_eq!(effects.time_left(1, Effect::Flashed, 0.1), Some(0.4));
    }

    #[test]
    fn negative_effects_respect_allow_enabling() {
        let Some((players, mut world, _)) = player_harness() else {
            return;
        };
        let mut effects = Effects::default();
        effects.enable_until_disabled(1, Effect::Vitality, 0.0, &players, &mut world);
        effects.enable(1, Effect::Burned, 5.0, 0.0, &players, &mut world);
        assert_eq!(
            effects.intensity(1, Effect::Burned),
            0,
            "Vitality blocks a fresh negative effect"
        );
        // `AllowEnabling = true` overrides ignore Vitality.
        effects.enable(1, Effect::Corroding, 5.0, 0.0, &players, &mut world);
        assert_eq!(effects.intensity(1, Effect::Corroding), 1);
        effects.set_state(1, Effect::Vitality, 0, 0.0, 0.0, &players, &mut world);
        effects.set_state(1, Effect::Burned, 5, 5.0, 0.0, &players, &mut world);
        assert_eq!(effects.intensity(1, Effect::Burned), 5);
        // Lowering an already enabled intensity is always allowed, even with Vitality back on.
        effects.enable_until_disabled(1, Effect::Vitality, 0.0, &players, &mut world);
        effects.set_state(1, Effect::Burned, 2, 5.0, 0.0, &players, &mut world);
        assert_eq!(effects.intensity(1, Effect::Burned), 2);
    }

    #[test]
    fn overridden_max_intensities_clamp_the_sync_byte() {
        let Some((players, mut world, _)) = player_harness() else {
            return;
        };
        let mut effects = Effects::default();
        effects.set_state(1, Effect::FogControl, 255, 0.0, 0.0, &players, &mut world);
        assert_eq!(effects.intensity(1, Effect::FogControl), 13);
        effects.set_state(1, Effect::Scp1853, 255, 0.0, 0.0, &players, &mut world);
        assert_eq!(effects.intensity(1, Effect::Scp1853), 20);
    }

    #[test]
    fn traumatized_by_evil_is_a_distinct_effect_healed_by_scp500() {
        assert_eq!(
            by_name("Traumatized (Evil)"),
            Some(Effect::TraumatizedByEvil)
        );
        assert_eq!(
            by_name("TraumatizedByEvil"),
            Some(Effect::TraumatizedByEvil)
        );
        assert_eq!(
            by_name("CustomPlayerEffects.TraumatizedByEvil"),
            Some(Effect::TraumatizedByEvil)
        );
        assert_eq!(by_name("Traumatized"), Some(Effect::Traumatized));
        assert_eq!(
            Effect::TraumatizedByEvil.script(),
            "CustomPlayerEffects.TraumatizedByEvil"
        );
        assert!(Effect::TraumatizedByEvil.heals_with(item::SCP500));
        assert!(!Effect::TraumatizedByEvil.heals_with(item::MEDKIT));
    }

    #[test]
    fn effect_names_match_as_prefixes() {
        assert_eq!(by_name("invig"), Some(Effect::Invigorated));
        assert_eq!(by_name("SCP207"), Some(Effect::Scp207));
        assert_eq!(by_name("Anti"), Some(Effect::AntiScp207));
        assert_eq!(by_name("deaf"), Some(Effect::Deafened));
        assert_eq!(by_name("invis"), Some(Effect::Invisible));
        assert_eq!(by_name("scp1344"), Some(Effect::Scp1344));
        assert_eq!(by_name("nope"), None);
        assert_eq!(Effect::Scp207.name(), "Scp207");
    }

    #[test]
    fn candy_effects_scale_movement_jumps_and_damage() {
        let close = |a: f32, b: f32| (a - b).abs() < 1e-6;
        let mobility = |effect: Effect, intensity| effect.mobility(intensity, 1.0, 1.0);
        assert!(close(
            mobility(Effect::MovementBoost, 25).movement_speed_multiplier,
            1.25
        ));
        assert!(close(
            mobility(Effect::Slowness, 25).movement_speed_multiplier,
            0.75
        ));
        assert_eq!(
            mobility(Effect::Slowness, 255).movement_speed_multiplier,
            0.0
        );
        assert_eq!(
            mobility(Effect::Invigorated, 10).stamina_usage_multiplier,
            0.0
        );
        assert!(close(Effect::Lightweight.jump_multiplier(60), 1.6));
        assert!(close(Effect::HeavyFooted.jump_multiplier(60), 0.4));
        assert_eq!(Effect::HeavyFooted.jump_multiplier(255), 0.0);
        assert_eq!(Effect::MovementBoost.jump_multiplier(25), 1.0);
        // `BodyShotReduction` only covers the body, `DamageReduction` every hitbox.
        assert_eq!(
            Effect::BodyshotReduction.damage_multiplier(3, true, 1.0),
            0.875
        );
        assert_eq!(
            Effect::BodyshotReduction.damage_multiplier(3, false, 1.0),
            1.0
        );
        assert!(close(
            Effect::BodyshotReduction.damage_multiplier(9, true, 1.0),
            0.85
        ));
        assert!(close(
            Effect::DamageReduction.damage_multiplier(40, false, 1.0),
            0.8
        ));
        assert!(close(
            Effect::DamageReduction.damage_multiplier(40, true, 1.0),
            0.8
        ));
        assert_eq!(Effect::rainbow_multiplier(0), 1.0);
        assert!(close(Effect::rainbow_multiplier(3), 0.35));
        assert!(close(Effect::rainbow_multiplier(200), 0.35));
        // `Burned.DamageMultiplier` tracks RainbowTaste rather than its own intensity.
        assert!(close(Effect::Burned.damage_multiplier(1, true, 1.0), 1.25));
        assert!(close(
            Effect::Burned.damage_multiplier(1, true, 0.35),
            1.0875
        ));
        // Movement modifiers introduced by the holiday candy effects.
        assert!(close(
            mobility(Effect::SlowMetabolism, 1).movement_speed_multiplier,
            0.9
        ));
        assert!(close(
            mobility(Effect::SugarRush, 1).movement_speed_multiplier,
            1.5
        ));
        assert!(close(
            mobility(Effect::Metal, 1).movement_speed_multiplier,
            0.75
        ));
        assert_eq!(
            mobility(Effect::SugarCrave, 1).stamina_regen_multiplier,
            0.0
        );
        assert!(Effect::SlowMetabolism.heals_with(item::SCP500));
        assert!(mobility(Effect::Slowness, 100).sprinting_disabled);
        assert!(!mobility(Effect::Slowness, 99).sprinting_disabled);
        // `Strangled.Enabled` sets a hard zero speed limit; the local-player look override
        // is intentionally absent on a dedicated server.
        assert_eq!(mobility(Effect::Strangled, 1).movement_speed_limit, 0.0);
        assert!(mobility(Effect::Strangled, 1).sprinting_disabled);
    }

    #[test]
    fn jump_modifiers_stack_and_scp500_clears_slow_metabolism() {
        // SlowMetabolism is a Halloween effect, so the prefab must be built for that holiday.
        let Some((players, mut world, _)) =
            player_harness_with_holiday(crate::seasonal::holiday::HALLOWEEN)
        else {
            return;
        };
        let mut effects = Effects::default();
        effects.set_state(1, Effect::Lightweight, 60, 0.0, 0.0, &players, &mut world);
        effects.set_state(1, Effect::HeavyFooted, 50, 0.0, 0.0, &players, &mut world);
        assert!((effects.jump_multiplier(1, 0.0) - 0.8).abs() < 1e-6);
        effects.enable_until_disabled(1, Effect::SlowMetabolism, 0.0, &players, &mut world);
        assert!(effects.active(1, Effect::SlowMetabolism, 0.0));
        // Vitality blocks normal enabling, but the effect's own tick writes the byte directly.
        effects.enable_until_disabled(1, Effect::Vitality, 0.0, &players, &mut world);
        assert!(!effects.set_intensity(1, Effect::SlowMetabolism, 2, 0.0, &players, &mut world));
        effects.set_intensity_direct(1, Effect::SlowMetabolism, 2, &players, &mut world);
        assert_eq!(effects.intensity(1, Effect::SlowMetabolism), 2);
        effects.use_medicine(1, item::SCP500, 0.0, &players, &mut world);
        assert!(!effects.active(1, Effect::SlowMetabolism, 0.0));
    }

    /// SCP-500 in a mixed set (`UseMedicalItem`, 15.0): healable effects are
    /// disabled (Poisoned), custom-healable ones stay with reduced severity
    /// (Blindness intensity 50 -> 15, Bleeding damage -> minimum), and
    /// non-healable ones are untouched (Hexed keeps its remaining time;
    /// only Adrenaline halves it).
    #[test]
    fn scp500_clears_only_healable_effects_in_a_mixed_set() {
        let Some((players, mut world, _)) =
            player_harness_with_holiday(crate::seasonal::holiday::HALLOWEEN)
        else {
            return;
        };
        let mut effects = Effects::default();
        effects.set_state(1, Effect::Poisoned, 1, 30.0, 0.0, &players, &mut world);
        effects.set_state(1, Effect::Hexed, 1, 30.0, 0.0, &players, &mut world);
        effects.set_state(1, Effect::Blindness, 50, 30.0, 0.0, &players, &mut world);
        effects.set_state(1, Effect::Bleeding, 1, 30.0, 0.0, &players, &mut world);
        for effect in [
            Effect::Poisoned,
            Effect::Hexed,
            Effect::Blindness,
            Effect::Bleeding,
        ] {
            assert!(effects.active(1, effect, 0.0), "{effect:?} enabled");
        }
        let hexed_expires = effects.expires[&(1, Effect::Hexed)];

        effects.use_medicine(1, item::SCP500, 0.0, &players, &mut world);

        assert!(
            !effects.active(1, Effect::Poisoned, 0.0),
            "healable: disabled"
        );
        assert!(
            effects.active(1, Effect::Hexed, 0.0),
            "not healable by SCP-500"
        );
        assert_eq!(effects.expires[&(1, Effect::Hexed)], hexed_expires);
        assert!(
            effects.active(1, Effect::Blindness, 0.0),
            "custom heal: stays"
        );
        assert_eq!(effects.intensity(1, Effect::Blindness), 15);
        assert!(
            effects.active(1, Effect::Bleeding, 0.0),
            "custom heal: stays"
        );
        assert_eq!(effects.bleed_damage(1), BLEED_MIN_DAMAGE);
    }

    #[test]
    fn marshmallow_effect_scales_damage_and_movement_and_blocks_sprinting() {
        let marshmallow = Effect::MarshmallowEffect.mobility(1, 0.8, 1.0);
        assert!((marshmallow.movement_speed_multiplier - 1.55).abs() < 1e-6);
        // `MovementSpeedLimit = 0.5` only applies to the local player at intensity 255; a
        // dedicated server must keep the unlimited movement modifier.
        assert_eq!(marshmallow.movement_speed_limit, f32::MAX);
        assert!(marshmallow.sprinting_disabled);
        assert_eq!(marshmallow.stamina_usage_multiplier, 1.0);
        assert_eq!(marshmallow.stamina_regen_multiplier, 1.0);
        assert_eq!(
            Effect::MarshmallowEffect.damage_multiplier(1, true, 1.0),
            0.75
        );
        assert_eq!(
            Effect::MarshmallowEffect.damage_multiplier(255, false, 1.0),
            0.75
        );
    }

    #[test]
    fn enabled_marshmallow_effect_is_included_in_the_aggregated_modifiers() {
        let mut effects = Effects::default();
        effects.expires.insert((1, Effect::MarshmallowEffect), 3.0);
        effects
            .intensities
            .insert((1, Effect::MarshmallowEffect), 1);
        let modifiers = effects.mobility(1, 2.0, 1.0);
        assert!((modifiers.movement_speed_multiplier - 1.55).abs() < 1e-6);
        assert!(modifiers.sprinting_disabled);
        assert_eq!(modifiers.movement_speed_limit, f32::MAX);
    }

    #[test]
    fn hexed_increases_sprint_stamina_use_only_while_active() {
        use crate::motor::{Stamina, StaminaSettings};

        let root = std::env::var_os("SLRUSTED_TEST_DATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data"));
        let Some((players, mut world, _)) = player_harness_from(&root, 0) else {
            assert_ne!(
                std::env::var("SLRUSTED_STRICT_FIXTURES").as_deref(),
                Ok("1"),
                "missing or invalid player effect fixture under {}",
                root.display()
            );
            return;
        };
        let mut effects = Effects::default();
        let sprint_drain = |effects: &Effects, time: f64| {
            let mods = effects.mobility(1, time, 1.0);
            let mut stamina = Stamina::new(true, &StaminaSettings::default(), 0.0);
            let state = stamina.update_with_regen(
                crate::motor::state::SPRINTING,
                1.0,
                time,
                mods.stamina_usage_multiplier,
                mods.stamina_regen_multiplier,
                mods.sprinting_disabled,
                time,
            );
            assert_eq!(state, crate::motor::state::SPRINTING);
            1.0 - stamina.value
        };

        let normal = sprint_drain(&effects, 4.0);
        assert!((normal - 0.05).abs() < 1e-6);
        effects.enable(1, Effect::Hexed, 2.0, 4.0, &players, &mut world);
        assert_eq!(effects.intensity(1, Effect::Hexed), 1);
        assert!((sprint_drain(&effects, 5.0) - normal * 1.2).abs() < 1e-6);
        effects.advance(6.0, &players, &mut world);
        assert_eq!(effects.intensity(1, Effect::Hexed), 0);
        assert!((sprint_drain(&effects, 6.0) - normal).abs() < 1e-6);
    }

    #[test]
    fn movement_effects_stack_and_expire_independently() {
        let mut effects = Effects::default();
        let conn = 1;
        for (effect, intensity, expires) in [
            (Effect::Disabled, 1, 8.0),
            (Effect::RainbowTaste, 1, 2.0),
            (Effect::PocketCorroding, 1, 4.0),
            (Effect::MovementBoost, 25, 3.0),
            (Effect::Invigorated, 1, 5.0),
            (Effect::Scp207, 1, 6.0),
        ] {
            effects.intensities.insert((conn, effect), intensity);
            effects.expires.insert((conn, effect), expires);
        }
        let mobility = |now| effects.mobility(conn, now, 0.8);
        let first = mobility(1.0);
        assert!((first.movement_speed_multiplier - 0.88 * 0.75 * 1.25).abs() < 1e-6);
        assert!(first.sprinting_disabled);
        assert_eq!(first.stamina_usage_multiplier, 0.0);
        assert!((mobility(2.0).movement_speed_multiplier - 0.8 * 0.75 * 1.25).abs() < 1e-6);
        assert!((mobility(4.0).movement_speed_multiplier - 0.8).abs() < 1e-6);
        assert!(!mobility(4.0).sprinting_disabled);
        assert_eq!(mobility(5.0).stamina_usage_multiplier, 0.0);
        assert_eq!(mobility(6.0).stamina_usage_multiplier, 1.0);
        assert_eq!(mobility(8.0), MobilityModifiers::default());
    }

    #[test]
    fn bleeding_damage_halves_and_stays_within_the_asset_limits() {
        let mut effects = Effects::default();
        effects.bleed_damage.insert(1, BLEED_MAX_DAMAGE);
        assert_eq!(effects.bleed_damage(1), 20.0);
        effects.halve_bleed_damage(1);
        assert_eq!(effects.bleed_damage(1), 10.0);
        for _ in 0..8 {
            effects.halve_bleed_damage(1);
        }
        assert_eq!(effects.bleed_damage(1), BLEED_MIN_DAMAGE);
    }

    #[test]
    fn ticking_effect_deadlines_follow_the_supplied_simulation_clock() {
        let mut effects = Effects::default();
        // A ticking effect only ticks while it is enabled.
        effects
            .expires
            .insert((1, Effect::Decontaminating), f64::INFINITY);
        effects.intensities.insert((1, Effect::Decontaminating), 1);
        effects.ticks.insert(
            (1, Effect::Decontaminating),
            Ticks {
                interval: 1.0,
                next: 2.0,
                count: 0,
            },
        );
        assert!(effects.take_ticks(1.99).is_empty());
        assert_eq!(
            effects.take_ticks(2.01),
            vec![(1, Effect::Decontaminating, 0)]
        );
        assert_eq!(
            effects.take_ticks(3.01),
            vec![(1, Effect::Decontaminating, 1)]
        );
    }

    #[test]
    fn ticking_effect_never_catches_up_more_than_one_tick_per_frame() {
        let mut effects = Effects::default();
        effects
            .expires
            .insert((1, Effect::Decontaminating), f64::INFINITY);
        effects.intensities.insert((1, Effect::Decontaminating), 1);
        effects.ticks.insert(
            (1, Effect::Decontaminating),
            Ticks {
                interval: 0.5,
                next: 1.0,
                count: 0,
            },
        );
        // Three intervals elapsed, but the original `OnEffectUpdate` still runs one tick.
        assert_eq!(
            effects.take_ticks(3.0),
            vec![(1, Effect::Decontaminating, 0)]
        );
        assert_eq!(
            effects.take_ticks(3.02),
            vec![(1, Effect::Decontaminating, 1)]
        );
    }

    #[test]
    fn disabled_and_expired_effects_are_not_active_or_owned() {
        let mut effects = Effects::default();
        effects.expires.insert((1, Effect::Blurred), 2.0);
        assert!(!effects.active(1, Effect::Blurred, 1.0), "no intensity");
        effects.intensities.insert((1, Effect::Blurred), 1);
        assert!(effects.active(1, Effect::Blurred, 1.0));
        assert_eq!(effects.owners(Effect::Blurred, 1.0), vec![1]);
        assert!(
            !effects.active(1, Effect::Blurred, 2.0),
            "time left is zero"
        );
        assert!(effects.owners(Effect::Blurred, 2.0).is_empty());
    }

    #[test]
    fn expired_effects_are_removed_before_on_effect_update() {
        let Some((players, mut world, _)) = player_harness() else {
            return;
        };
        let mut effects = Effects::default();
        effects.enable(1, Effect::MarshmallowEffect, 1.0, 0.0, &players, &mut world);
        // The simulation clock jumps past the expiry: the effect is gone, so its `OnEffectUpdate`
        // must not turn it back or request a holster.
        effects.advance(2.0, &players, &mut world);
        effects.update_marshmallow_turnbacks(2.0, &players, &mut world);
        assert_eq!(effects.intensity(1, Effect::MarshmallowEffect), 0);
        assert!(effects.take_marshmallow_holsters().is_empty());
    }

    #[test]
    fn holiday_effects_only_exist_for_the_active_holiday() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        if !root.join("schema/schema.json").exists() || !root.join("world/identities.json").exists()
        {
            return;
        }
        let schema = Arc::new(sl_proto::Schema::load(&root.join("schema/schema.json")).unwrap());
        let templates =
            sl_proto::Templates::load(&schema, &root.join("world/identities.json")).unwrap();
        let stock =
            PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
        let christmas = PlayerFactory::new(
            schema,
            &templates,
            PlayerConfig::default(),
            crate::seasonal::holiday::CHRISTMAS,
        )
        .unwrap();
        assert!(!stock.effect_available(Effect::Scp559Effect.script()));
        assert!(christmas.effect_available(Effect::Scp559Effect.script()));
        assert_eq!(stock.effect_index(Effect::Scp559Effect.script()), None);
        assert_eq!(
            christmas.effect_index(Effect::Scp559Effect.script()),
            Some(48),
            "regenerate identities.json if the Christmas AllEffects order changed"
        );
    }

    #[test]
    fn scp956_target_delay_depends_on_candy_intensity() {
        let Some((players, mut world, _)) =
            player_harness_with_holiday(crate::seasonal::holiday::CHRISTMAS)
        else {
            return;
        };
        let mut effects = Effects::default();
        effects.enable_until_disabled(1, Effect::Scp956Target, 0.0, &players, &mut world);
        assert_eq!(effects.intensity(1, Effect::Scp956Target), 1);
        assert!(!effects.scp956_target_affected(1, 2.2));
        assert!(effects.scp956_target_affected(1, 2.21));
        // HasCandy (255) uses the longer delay; `_activeTime` is not restarted by this write.
        effects.force_intensity(1, Effect::Scp956Target, 255, &players, &mut world);
        assert!(!effects.scp956_target_affected(1, 9.0));
        assert!(effects.scp956_target_affected(1, 10.01));
    }

    #[test]
    fn cardiac_arrest_ticks_on_the_frame_it_is_enabled() {
        let Some((players, mut world, _)) = player_harness() else {
            return;
        };
        let mut effects = Effects::default();
        effects.enable_until_disabled(1, Effect::CardiacArrest, 5.0, &players, &mut world);
        assert_eq!(effects.take_ticks(5.0), vec![(1, Effect::CardiacArrest, 0)]);
    }

    /// The server-side `IStaminaModifier`/`IMovementSpeedModifier` contracts that were added in
    /// the second parity pass. Their local-player camera/look overrides stay client-side.
    #[test]
    fn status_effect_mobility_contracts_match_the_native_interfaces() {
        let mobility = |effect: Effect| effect.mobility(1, 1.0, 1.0);
        assert_eq!(mobility(Effect::Corroding).stamina_regen_multiplier, 0.0);
        assert_eq!(mobility(Effect::Asphyxiated).stamina_regen_multiplier, 0.0);
        assert_eq!(mobility(Effect::Ensnared).movement_speed_multiplier, 0.0);
        assert_eq!(mobility(Effect::Ensnared).movement_speed_limit, 0.0);
        assert!(mobility(Effect::Ensnared).sprinting_disabled);
        assert_eq!(mobility(Effect::Strangled).movement_speed_limit, 0.0);
        assert!(mobility(Effect::Strangled).sprinting_disabled);
    }

    /// Row 4, PB2 sibling (data-independent, no fixture root). PB2 `BarbedWire`
    /// (`CustomPlayerEffects\BarbedWire.cs:37-47`) implements the stamina, speed
    /// and jump interfaces with speed 0.5, limit 1, sprinting disabled and jump
    /// strength 0.5; `IStaminaModifier` leaves usage/regen at 1.
    /// `Lightweight.JumpStrengthMultplier = 1 + intensity * 0.01`
    /// (`CustomPlayerEffects\Lightweight.cs:7`), so intensity 20 is 1.2. The PB1
    /// fixture-backed stack/clear test above is preserved unchanged.
    #[test]
    fn pb2_barbed_wire_static_modifiers_match_the_decompiled_contract() {
        let lightweight = Effect::Lightweight.mobility(20, 0.0, 0.0);
        assert_eq!(lightweight.movement_speed_multiplier, 1.0);
        assert_eq!(lightweight.stamina_usage_multiplier, 1.0);
        assert_eq!(lightweight.stamina_regen_multiplier, 1.0);
        assert!(!lightweight.sprinting_disabled);
        assert!((Effect::Lightweight.jump_multiplier(20) - 1.2).abs() < 1e-6);

        let barbed = Effect::BarbedWire.mobility(1, 0.0, 0.0);
        assert_eq!(barbed.movement_speed_multiplier, 0.5);
        assert_eq!(barbed.movement_speed_limit, 1.0);
        assert!(barbed.sprinting_disabled);
        assert_eq!(barbed.stamina_usage_multiplier, 1.0);
        assert_eq!(barbed.stamina_regen_multiplier, 1.0);
        assert_eq!(Effect::BarbedWire.jump_multiplier(1), 0.5);
    }

    #[test]
    fn barbed_wire_fpc_modifiers_stack_and_clear_with_the_effect() {
        let root = std::env::var_os("SLRUSTED_TEST_DATA").map_or_else(
            || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data"),
            std::path::PathBuf::from,
        );
        let (players, mut world, _) =
            player_harness_from(&root, 0).expect("required PB1 effects fixture");
        let mut effects = Effects::default();
        effects.set_state(1, Effect::Lightweight, 20, 10.0, 0.0, &players, &mut world);
        assert!((effects.jump_multiplier(1, 0.0) - 1.2).abs() < 1e-6);
        effects.set_state(1, Effect::BarbedWire, 1, 1.0, 0.0, &players, &mut world);
        let clipped = effects.mobility(1, 0.0, 1.0);
        assert_eq!(clipped.movement_speed_multiplier, 0.5);
        assert_eq!(clipped.movement_speed_limit, 1.0);
        assert!(clipped.sprinting_disabled);
        assert_eq!(clipped.stamina_regen_multiplier, 1.0);
        assert_eq!(clipped.stamina_usage_multiplier, 1.0);
        assert!((effects.jump_multiplier(1, 0.0) - 0.6).abs() < 1e-6);

        effects.disable(1, Effect::BarbedWire, &players, &mut world);
        let restored = effects.mobility(1, 0.1, 1.0);
        assert_eq!(restored.movement_speed_multiplier, 1.0);
        assert!(!restored.sprinting_disabled);
        assert!((effects.jump_multiplier(1, 0.1) - 1.2).abs() < 1e-6);
    }

    #[test]
    fn disconnect_discards_pending_stamina_clamps_for_only_that_connection() {
        let mut effects = Effects::default();
        effects.exhausted_clamps.extend([1, 2, 1, 3]);

        effects.forget(1);

        assert_eq!(effects.take_exhausted_clamps(), vec![2, 3]);
        assert!(effects.take_exhausted_clamps().is_empty());
    }

    #[test]
    fn exhausted_queues_a_stamina_clamp_once_per_enable() {
        let Some((players, mut world, _)) = player_harness() else {
            return;
        };
        let mut effects = Effects::default();
        effects.enable(1, Effect::Exhausted, 10.0, 0.0, &players, &mut world);
        assert_eq!(effects.take_exhausted_clamps(), vec![1]);
        assert!(effects.take_exhausted_clamps().is_empty());
        // Re-enabling while active only changes the duration; `Enabled()` does not rerun.
        effects.enable(1, Effect::Exhausted, 20.0, 1.0, &players, &mut world);
        assert!(effects.take_exhausted_clamps().is_empty());
        // After expiry a fresh enable clamps again.
        effects.advance(21.0, &players, &mut world);
        effects.enable(1, Effect::Exhausted, 5.0, 21.0, &players, &mut world);
        assert_eq!(effects.take_exhausted_clamps(), vec![1]);
        effects.disable(1, Effect::Exhausted, &players, &mut world);
        assert!(!effects.active(1, Effect::Exhausted, 21.0));
    }

    #[test]
    fn halloween_candy_effects_replace_each_other_and_start_the_bypass() {
        let Some((players, mut world, _)) =
            player_harness_with_holiday(crate::seasonal::holiday::HALLOWEEN)
        else {
            return;
        };
        let mut effects = Effects::default();
        effects.enable(1, Effect::OrangeCandy, 20.0, 0.0, &players, &mut world);
        effects.enable(1, Effect::WhiteCandy, 25.0, 1.0, &players, &mut world);
        assert_eq!(effects.intensity(1, Effect::OrangeCandy), 0);
        assert_eq!(effects.intensity(1, Effect::WhiteCandy), 1);
        // `addDuration: true` on an already active candy must not re-run `Enabled()`.
        effects.extend_state(1, Effect::WhiteCandy, 1, 2.0, 2.0, &players, &mut world);
        assert_eq!(effects.intensity(1, Effect::WhiteCandy), 1);
        // `Duration` accumulates (25 + 2) and `TimeLeft` resets to it.
        assert_eq!(effects.time_left(1, Effect::WhiteCandy, 2.0), Some(27.0));
        // `WhiteCandy.Disabled` grants the three-second friendly-fire/door bypass (intensity 2).
        effects.enable(1, Effect::Metal, 30.0, 3.0, &players, &mut world);
        assert_eq!(effects.intensity(1, Effect::WhiteCandy), 0);
        assert_eq!(effects.intensity(1, Effect::Metal), 1);
        assert_eq!(effects.intensity(1, Effect::TemporaryBypass), 2);
        assert_eq!(
            effects.time_left(1, Effect::TemporaryBypass, 3.0),
            Some(3.0)
        );
    }

    #[test]
    fn white_candy_expiry_starts_the_three_second_bypass() {
        let Some((players, mut world, _)) =
            player_harness_with_holiday(crate::seasonal::holiday::HALLOWEEN)
        else {
            return;
        };
        let mut effects = Effects::default();
        effects.enable(1, Effect::WhiteCandy, 25.0, 0.0, &players, &mut world);
        effects.advance(25.0, &players, &mut world);
        assert_eq!(effects.intensity(1, Effect::WhiteCandy), 0);
        assert_eq!(effects.intensity(1, Effect::TemporaryBypass), 2);
        effects.advance(28.0, &players, &mut world);
        assert_eq!(effects.intensity(1, Effect::TemporaryBypass), 0);
    }

    #[test]
    fn role_change_reset_keeps_becoming_flamingo_only_for_the_flamingo_role() {
        let Some((players, mut world, _)) =
            player_harness_with_holiday(crate::seasonal::holiday::CHRISTMAS)
        else {
            return;
        };
        let mut effects = Effects::default();
        effects.enable(1, Effect::BecomingFlamingo, 30.0, 0.0, &players, &mut world);
        effects.enable(1, Effect::Scp1853, 20.0, 0.0, &players, &mut world);
        effects.reset(1, &players, &mut world, Some(Effect::BecomingFlamingo));
        assert_eq!(effects.intensity(1, Effect::BecomingFlamingo), 1);
        assert_eq!(effects.intensity(1, Effect::Scp1853), 0);
        effects.reset(1, &players, &mut world, None);
        assert_eq!(effects.intensity(1, Effect::BecomingFlamingo), 0);
    }
}
