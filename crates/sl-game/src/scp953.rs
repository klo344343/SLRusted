//! SCP-953 (`Scp953Role` and its subroutines): the slash attack, fox hunt and pounce,
//! bewitch, the grapple/drag with its kill-or-disguise decision, the essence economy
//! and the polymorphic disguises.
//!
//! Terminal snapshots use the independent Rapier rig root. Its joint and contact
//! response is approximate and diverges from native PhysX after spawn.
//!
//! `LongerGrappleCommand.ExtraDecisionTime` (an admin toggle) always reads 0 here:
//! the decision window is the native 6 s (server fallback 6.5 s).

use std::collections::HashMap;

pub mod physics;

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};
use serde::Deserialize;
use sl_mapgen::data::AnimationCurveData;
use sl_net::ConnectionId;

use crate::damage::scp953_damage;
use crate::effects::Effect;
use crate::fpc::read_player_id;
use crate::geometry::{Camera, Vec3, add, normalized, rotate, scale, sqr_distance, sub};
use crate::roles::role;
use crate::scp173::Recipients;
use crate::scp939::{Context, Destructible, Me, attack_result};
use crate::spawnpoints::{HumanRoleData, base_role};
use crate::subroutines::AbilityCooldown;
use crate::waypoints::RelativePosition;

/// `Scp953PounceAbility` (`Scp953PounceState`).
pub mod pounce_state {
    pub const NONE: u8 = 0;
    pub const CHARGING: u8 = 1;
    pub const TRIGGERED: u8 = 2;
    pub const LAND_MISS: u8 = 3;
    pub const LAND_HIT_REGULAR: u8 = 4;
    pub const LAND_GRAPPLE: u8 = 5;
}

/// `Scp953GrappleHandler.RequestType`.
pub mod grapple_request {
    pub const DECISION_MADE: u8 = 0;
    pub const DECISION_ANIMATION_FINALIZED: u8 = 1;
    pub const HIT_REGULAR: u8 = 2;
    pub const HIT_GRAPPLE: u8 = 3;
    pub const GRAPPLE_FAIL: u8 = 4;
    pub const NEXT_SIMULATOR_SERIAL: u8 = 5;
}

/// `Scp953GrappleHandler.GrappleDecision`.
pub mod grapple_decision {
    pub const NOT_DECIDED: u8 = 0;
    pub const KILL: u8 = 1;
    pub const DISGUISE: u8 = 2;
}

/// `Scp953GrapplePhysicsSimulator.Fate`.
pub mod fate {
    pub const UNKNOWN: u8 = 0;
    pub const DRAGGED_ALIVE: u8 = 1;
    pub const DRAGGED_DEAD: u8 = 2;
    pub const DISGUISED: u8 = 3;
    pub const ABANDONED: u8 = 4;
}

/// `Scp953PolymorphicAbility.DisguiseChangeErrorCode`.
pub mod disguise_error {
    pub const NONE: u8 = 0;
    pub const NOT_ENOUGH_ESSENCE: u8 = 1;
    pub const COOLDOWN: u8 = 2;
    pub const PREVENTED: u8 = 3;
    pub const NOT_AVAILABLE: u8 = 4;
    pub const ALREADY_ACTIVE: u8 = 5;
}

/// `ClientDisguiseRequestType` (the polymorphic command tail byte).
pub mod disguise_request {
    pub const NORMAL: u8 = 0;
    pub const MENU_OTHER_PLAYER: u8 = 1;
    pub const MENU_SELF: u8 = 2;
}

/// `Scp953BewitchAbility` server tolerance (`ServerToleranceMs = 100`).
const SERVER_TOLERANCE: f64 = 0.1;
/// `Scp953SlashAbility` revealed-form base cooldown (C# getter; the 0.29 s
/// attack delay is client-side pacing of the two-step protocol).
const SLASH_BASE_COOLDOWN: f64 = 0.6;
/// `ZombieAttackAbility` (the zombie disguise's custom attack stats).
const ZOMBIE_DAMAGE: f32 = 40.0;
const ZOMBIE_COOLDOWN: f64 = 1.3;
/// `Scp953GrappleHandler` constants.
const GRAPPLE_REGULAR_HIT_DAMAGE: f32 = 60.0;
const TIME_TO_DECIDE: f32 = 6.0;
const SERVER_DECIDE_FALLBACK: f64 = 6.5;
const KILL_ANIMATION_TIME: f32 = 1.5;
const DISGUISE_ANIMATION_TIME: f32 = 2.0;
const KILL_MOVEMENT_BOOST_TIME: f64 = 8.0;
const KILL_ESSENCE_BONUS: f32 = 40.0;
const KILL_HUME_BONUS: f32 = 400.0;
const POUNCE_HIT_HUME_BONUS: f32 = 250.0;
const POUNCE_KILL_ESSENCE_BONUS: f32 = 25.0;
/// `Scp953FoxHuntAbility` constants.
const HUNT_HEX_DURATION: f32 = 12.0;
const HUNT_MANUAL_EXIT_COOLDOWN: f64 = 10.0;
const HUNT_GRAPPLE_EXIT_COOLDOWN: f64 = 8.0;
/// `EssenceStat.DefaultMaxValue`.
pub const ESSENCE_MAX: f32 = 100.0;
/// `Scp953EssenceController` constants.
const REGEN_CHECK_INTERVAL: f64 = 1.0;
const DECAY_COOLDOWN_ON_DAMAGE: f64 = 10.0;
/// `Scp953KillAssistTracker.AssistDuration`.
const ASSIST_DURATION: f64 = 5.0;
/// `Scp953Motor` pounce overlap radius.
pub const POUNCE_OVERLAP_RADIUS: f32 = 0.6;

/// One disguise asset (`disguises.json`, FastResources order = wire index).
#[derive(Clone, Debug, Deserialize)]
pub struct DisguiseData {
    pub script: String,
    pub name: String,
    pub target_role: i32,
    #[serde(default)]
    pub essence_cost: f32,
    #[serde(default)]
    pub min_essence_requirement: f32,
    #[serde(default)]
    pub is_default_option: bool,
    #[serde(default)]
    pub unlockable: bool,
    #[serde(default)]
    pub movement_package: Option<MovementPackageData>,
    #[serde(default)]
    pub slowdown_speed_multiplier: Option<f32>,
}

impl DisguiseData {
    /// `Scp953DisguiseBase.EssenceRequirement`.
    pub fn essence_requirement(&self) -> f32 {
        self.min_essence_requirement.max(self.essence_cost)
    }

    /// `Scp953RevealForm` is the reveal disguise (its serialized TargetRole is -1).
    pub fn is_reveal(&self) -> bool {
        self.script.ends_with("Scp953RevealForm")
    }
}

/// `Scp953MovementOverride` as serialized on SCP disguise assets.
#[derive(Clone, Copy, Debug, Deserialize)]
pub struct MovementPackageData {
    #[serde(default)]
    pub sneak_speed: f32,
    #[serde(default)]
    pub walk_speed: f32,
    #[serde(default)]
    pub sprint_speed: f32,
    #[serde(default)]
    pub jump_speed: f32,
    #[serde(default)]
    pub stamina_usage_override: f32,
}

/// `Scp953EssenceController.RegenerationSettings`.
#[derive(Clone, Copy, Debug)]
pub struct RegenSettings {
    pub passive_cap: f32,
    pub passive_per_second: f32,
    pub near_armed_bonus: f32,
    pub near_unarmed_bonus: f32,
    pub max_per_second: f32,
    pub damage_conversion: f32,
}

/// Another player as SCP-953's abilities see it.
#[derive(Clone, Debug, PartialEq)]
pub struct Target953 {
    pub conn: ConnectionId,
    pub player_id: i32,
    pub team: i32,
    pub fpc: bool,
    pub alive: bool,
    pub position: Vec3,
    pub yaw: f32,
    pub radius: f32,
    pub height: f32,
    /// Whether the slash/pounce detection sphere overlaps this player's hitboxes
    /// (session-computed).
    pub hitbox_hit: bool,
    pub recent: crate::geometry::Bounds,
    /// `Hexed.IsEnabled` on the target.
    pub hexed: bool,
    /// `IsHumanArmed`: any held item with the `ItemFlags.Lethal` flag.
    pub armed: bool,
}

/// The identity a disguise steals (nickname/unit) for the disguise RPC.
#[derive(Clone, Debug, PartialEq)]
pub struct Identity {
    pub role: i32,
    pub nickname: String,
    pub unit: u8,
}

/// SCP-953's prefab data: subroutine sync indices, settings and the disguise registry.
#[derive(Clone, Debug)]
pub struct Scp953Params {
    pub slash: u8,
    pub fox_hunt: u8,
    pub bewitch: u8,
    pub pounce: u8,
    pub grapple: u8,
    pub polymorphic: u8,
    pub disguise_controller: u8,
    pub essence_controller: u8,
    pub registry: u8,
    pub disguises: Vec<DisguiseData>,
    pub reveal_index: usize,
    /// `Scp953SlashAbility` fields.
    pub detection_radius: f32,
    pub detection_offset: f32,
    pub base_damage: f32,
    pub hexed_damage: f32,
    pub essence_gain_per_hit: f32,
    /// `ZombieAttackAbility` detection (the zombie disguise's custom attack).
    pub zombie_detection_radius: f32,
    pub zombie_detection_offset: f32,
    /// `Scp953FoxHuntAbility` (`SmoothBoolean` durations + speed multiplier).
    pub hunt_on_duration: f32,
    pub hunt_off_duration: f32,
    pub hunt_speed_multiplier: f32,
    /// `Scp953BewitchAbility` fields.
    pub bewitch_press_time: f32,
    pub bewitch_cooldown: f64,
    pub bewitch_range: f32,
    pub bewitch_essence_requirement: f32,
    pub bewitch_essence_cost: f32,
    pub bewitch_flashed: f32,
    pub bewitch_concussed: f32,
    pub bewitch_hexed: f32,
    pub bewitch_speed_limit: f32,
    /// `Scp953PounceAbility` fields.
    pub pounce_charge_duration: f32,
    pub pounce_charging_speed_multiplier: f32,
    pub pounce_recovery_speed_multiplier: f32,
    pub pounce_recovery_time: f32,
    pub pounce_jump_over_pitch: AnimationCurveData,
    pub pounce_forward_over_pitch: AnimationCurveData,
    /// `Scp953GrappleHandler` fields.
    pub grapple_overall_tolerance: f32,
    pub grapple_bottom_tolerance: f32,
    pub grapple_speed_multiplier: f32,
    /// `Scp953PolymorphicAbility._onDisguiseCooldown`.
    pub disguise_cooldown: f64,
    /// `Scp953DisguiseController` fields.
    pub disguise_transition: f32,
    pub reveal_transition: f32,
    pub disguise_speed_limit: f32,
    /// `Scp953EssenceController` fields.
    pub regen_activate_countdown: f64,
    pub normal_regen: RegenSettings,
    pub alone_regen: RegenSettings,
    pub revealed_decay: f32,
    pub hunting_decay: f32,
    pub idle_decay: f32,
    pub idle_decay_threshold: f32,
    pub last_standing_decay_cap: f32,
    pub human_detection_distance: f32,
    /// `Scp953KillAssistTracker` fields.
    pub hexed_kill_essence_gain: f32,
    pub hexed_kill_hume_gain: f32,
    /// `Scp953Role` disguised damage scales.
    pub disguised_damage_scale: f32,
    pub round_start_disguised_damage_scale: f32,
    /// `Scp953RoleDisguise` roles whose module uses unit names (NTF/Chaos families),
    /// for the stolen unit id.
    pub unit_named_roles: Vec<i32>,
}

impl Scp953Params {
    pub fn from_roles(roles: &[HumanRoleData], disguises: Vec<DisguiseData>) -> Option<Self> {
        let data = base_role(roles, i32::from(role::SCP_953))?;
        let reveal_index = disguises.iter().position(|d| d.is_reveal())?;
        let index = |name: &str| {
            data.subroutines
                .iter()
                .position(|s| s.script.ends_with(name))
                .map(|i| i as u8 + 1)
        };
        let fields = |name: &str| {
            data.subroutines
                .iter()
                .find(|s| s.script.ends_with(name))
                .map(|s| &s.fields)
        };
        let float = |v: &serde_json::Value| v.as_f64().map(|f| f as f32);
        let curve = |v: &serde_json::Value| serde_json::from_value(v.clone()).ok();
        let slash = fields(".Scp953SlashAbility")?;
        let hunt = fields(".Scp953FoxHuntAbility")?;
        let hunt_smooth = &hunt["<IsHunting>k__BackingField"];
        let bewitch = fields(".Scp953BewitchAbility")?;
        let pounce = fields(".Scp953PounceAbility")?;
        let grapple = fields(".Scp953GrappleHandler")?;
        let polymorphic = fields(".Scp953PolymorphicAbility")?;
        let disguise_ctrl = fields(".Scp953DisguiseController")?;
        let essence = fields(".Scp953EssenceController")?;
        let regen = |name: &str| -> Option<RegenSettings> {
            let s = &essence[name];
            Some(RegenSettings {
                passive_cap: float(&s["<PassiveRegenerationCap>k__BackingField"])?,
                passive_per_second: float(&s["<PassiveRegenerationPerSecond>k__BackingField"])?,
                near_armed_bonus: float(&s["<NearArmedHumanRegenBonus>k__BackingField"])?,
                near_unarmed_bonus: float(&s["<NearUnarmedHumanRegenBonus>k__BackingField"])?,
                max_per_second: float(&s["<MaxRegenPerSecond>k__BackingField"])?,
                damage_conversion: float(&s["<DamagePercentageConversion>k__BackingField"])?,
            })
        };
        let zombie = base_role(roles, i32::from(role::SCP_049_2))
            .and_then(|z| {
                z.subroutines
                    .iter()
                    .find(|s| s.script.ends_with("ZombieAttackAbility"))
            })
            .map(|s| &s.fields);
        let kill_assist = fields(".Scp953KillAssistTracker");
        Some(Self {
            slash: index(".Scp953SlashAbility")?,
            fox_hunt: index(".Scp953FoxHuntAbility")?,
            bewitch: index(".Scp953BewitchAbility")?,
            pounce: index(".Scp953PounceAbility")?,
            grapple: index(".Scp953GrappleHandler")?,
            polymorphic: index(".Scp953PolymorphicAbility")?,
            disguise_controller: index(".Scp953DisguiseController")?,
            essence_controller: index(".Scp953EssenceController")?,
            registry: index(".Scp953DisguiseRegistry")?,
            disguises,
            reveal_index,
            detection_radius: float(&slash["_detectionRadius"])?,
            detection_offset: float(&slash["_detectionOffset"])?,
            base_damage: float(&slash["<BaseDamage>k__BackingField"])?,
            hexed_damage: float(&slash["<HexedDamage>k__BackingField"])?,
            essence_gain_per_hit: float(&slash["<EssenceGainPerHit>k__BackingField"])?,
            zombie_detection_radius: zombie
                .and_then(|f| float(&f["_detectionRadius"]))
                .unwrap_or(0.7),
            zombie_detection_offset: zombie
                .and_then(|f| float(&f["_detectionOffset"]))
                .unwrap_or(0.5),
            hunt_on_duration: float(&hunt_smooth["<ToggleOnDuration>k__BackingField"])?,
            hunt_off_duration: float(&hunt_smooth["<ToggleOffDuration>k__BackingField"])?,
            hunt_speed_multiplier: float(&hunt["<MovementSpeedMultiplier>k__BackingField"])?,
            bewitch_press_time: float(&bewitch["<PressActivationTime>k__BackingField"])?,
            bewitch_cooldown: bewitch["<OnUsageCooldown>k__BackingField"].as_f64()?,
            bewitch_range: float(&bewitch["<AbilityRange>k__BackingField"])?,
            bewitch_essence_requirement: float(&bewitch["<EssenceRequirement>k__BackingField"])?,
            bewitch_essence_cost: float(&bewitch["<EssenceCost>k__BackingField"])?,
            bewitch_flashed: float(&bewitch["<FlashedEffectDuration>k__BackingField"])?,
            bewitch_concussed: float(&bewitch["<ConcussedEffectDuration>k__BackingField"])?,
            bewitch_hexed: float(&bewitch["<HexedEffectDuration>k__BackingField"])?,
            bewitch_speed_limit: float(&bewitch["<MovementSpeedLimit>k__BackingField"])?,
            pounce_charge_duration: float(&pounce["<ChargeUpDuration>k__BackingField"])?,
            pounce_charging_speed_multiplier: float(
                &pounce["<ChargingMoveSpeedMultiplier>k__BackingField"],
            )?,
            pounce_recovery_speed_multiplier: float(
                &pounce["<RecoveryMoveSpeedMultiplier>k__BackingField"],
            )?,
            pounce_recovery_time: float(&pounce["_recoveryTime"])?,
            pounce_jump_over_pitch: curve(&pounce["_jumpSpeedOverPitch"])?,
            pounce_forward_over_pitch: curve(&pounce["_forwardSpeedOverPitch"])?,
            grapple_overall_tolerance: float(&grapple["_overallTolerance"])?,
            grapple_bottom_tolerance: float(&grapple["_bottomTolerance"])?,
            grapple_speed_multiplier: float(&grapple["<MovementSpeedMultiplier>k__BackingField"])?,
            disguise_cooldown: polymorphic["_onDisguiseCooldown"].as_f64()?,
            disguise_transition: float(
                &disguise_ctrl["<DisguiseTransitionDuration>k__BackingField"],
            )?,
            reveal_transition: float(&disguise_ctrl["<RevealTransitionDuration>k__BackingField"])?,
            disguise_speed_limit: float(&disguise_ctrl["<MovementSpeedLimit>k__BackingField"])?,
            regen_activate_countdown: essence["<RegenerationActivateCountdown>k__BackingField"]
                .as_f64()?,
            normal_regen: regen("<NormalRegenerationSettings>k__BackingField")?,
            alone_regen: regen("<AloneRegenerationSettings>k__BackingField")?,
            revealed_decay: float(&essence["<RevealedDecayPerSecond>k__BackingField"])?,
            hunting_decay: float(&essence["<HuntingDecayPerSecond>k__BackingField"])?,
            idle_decay: float(&essence["<IdleDecayPerSecond>k__BackingField"])?,
            idle_decay_threshold: float(&essence["<IdleDecayTimeThreshold>k__BackingField"])?,
            last_standing_decay_cap: float(&essence["<LastStandingDecayCap>k__BackingField"])?,
            human_detection_distance: float(
                &essence["<HumanDetectionDistanceMeters>k__BackingField"],
            )?,
            hexed_kill_essence_gain: kill_assist
                .and_then(|f| float(&f["<HexedKillEssenceGain>k__BackingField"]))
                .unwrap_or(15.0),
            hexed_kill_hume_gain: kill_assist
                .and_then(|f| float(&f["<HexedKillHumeGain>k__BackingField"]))
                .unwrap_or(150.0),
            disguised_damage_scale: data.disguised_damage_scale?,
            round_start_disguised_damage_scale: data.round_start_disguised_damage_scale?,
            unit_named_roles: roles
                .iter()
                .filter(|r| {
                    r.movement
                        .as_ref()
                        .is_some_and(|m| m.script.ends_with("HumanMovementModule"))
                        && matches!(r.team, 1 | 2)
                })
                .map(|r| r.role)
                .collect(),
        })
    }

    pub fn disguise(&self, index: usize) -> Option<&DisguiseData> {
        self.disguises.get(index)
    }

    /// `Scp953DisguiseRegistry.GetRandomDefaultDisguiseRole` pool (indices).
    pub fn default_disguises(&self) -> Vec<usize> {
        self.disguises
            .iter()
            .enumerate()
            .filter(|(_, d)| d.is_default_option && !d.is_reveal())
            .map(|(i, _)| i)
            .collect()
    }

    /// `Scp953DisguiseRegistry.IsDisguiseAvailable` (unlock state is per-state).
    pub fn disguise_of_role(&self, role: i32) -> Option<usize> {
        self.disguises
            .iter()
            .position(|d| !d.is_reveal() && d.target_role == role)
    }
}

/// What the session does for SCP-953.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Rpc {
        index: u8,
        payload: Vec<u8>,
        to: Recipients,
    },
    /// `DealDamage(Scp953DamageHandler)` (or the zombie handler for a zombie disguise slash).
    Damage {
        target: ConnectionId,
        damage: f32,
        damage_type: u8,
        hit_position: RelativePosition,
        zombie: bool,
    },
    DamageDestructible {
        net_id: u32,
        damage: f32,
        is_window: bool,
    },
    /// `Hitmarker.SendHitmarkerDirectly(owner, size)`.
    Hitmarker(f32),
    /// `EnableEffect<T>(duration)` on a target.
    EnableEffect {
        target: ConnectionId,
        effect: Effect,
        duration: f32,
    },
    /// `HumeShieldStat.AddAmount` on the owner.
    HumeGain(f32),
    /// The grapple initializes: the session drops the victim's inventory (recording the
    /// pickup ids in the grapple state), applies `Grappled` and spawns the simulator sync.
    GrappleInit { victim: ConnectionId },
    /// `FateChangedMessage` for a grapple simulator (session resolves the ragdoll serial).
    FateChanged {
        serial: u16,
        fate: u8,
        victim: ConnectionId,
    },
    /// `ServerDropEverything` on the owner (the new disguise has no inventory).
    DropSelfInventory,
    /// `InventoryItemProvider.ServerGrantLoadout` for the disguise's role.
    GrantLoadout(i32),
    /// A queued disguise change reached the front: the session resolves the stolen
    /// identity, then calls `apply_disguise_resolved` on the state.
    ApplyDisguise {
        index: usize,
        request_type: u8,
        identity: Option<Identity>,
        /// From the spawnpoint handler (first disguise): grant the target loadout.
        first: bool,
    },
}

/// An in-progress grapple (`Scp953GrappleHandler` + simulator fate).
#[derive(Clone, Debug)]
pub struct GrappleState {
    pub victim: ConnectionId,
    pub serial: u16,
    pub decision: u8,
    pub elapsed: f64,
    pub apply_delay: f64,
    pub dropped: Vec<u32>,
    pub victim_role: i32,
    pub victim_team: i32,
    pub victim_nickname: String,
    pub victim_unit: u8,
    pub fate_sent: u8,
    /// Set from the actual AutoHumanRagdoll spawned for this grapple, never a prior life.
    pub ragdoll_serial: u16,
}

/// The server-side state of one SCP-953.
#[derive(Clone, Debug)]
pub struct Scp953 {
    // Essence (`EssenceStat` + `Scp953EssenceController`).
    pub essence: f32,
    last_gain_at: Option<f64>,
    drain_until: f64,
    override_time_check: bool,
    pub last_standing: bool,
    nearby_bonus: f32,
    regen_check_at: f64,
    /// Last essence floor sent to clients (dirty check on integer change).
    pub sent_essence: i32,
    // Disguise (`Scp953DisguiseController`).
    pub disguise: usize,
    queued: Option<(usize, u8)>,
    transition_end: f64,
    pub prev_disguise: Option<usize>,
    pub stolen_nickname: Option<String>,
    pub stolen_unit: u8,
    pub has_stolen_unit: bool,
    disguise_cooldown: AbilityCooldown,
    /// The spawn disguise still needs its loadout grant (set at spawn).
    pub spawn_loadout_pending: bool,
    // Fox hunt (`Scp953FoxHuntAbility` + `SmoothBoolean`).
    hunt_target: bool,
    hunt_progress: f64,
    hunt_cooldown: AbilityCooldown,
    // Pounce (`Scp953PounceAbility`).
    pub pounce_state: u8,
    pounce_held: bool,
    pounce_held_time: f32,
    pounce_requested: bool,
    pounce_recovery: AbilityCooldown,
    pub pounce_pitch: f32,
    /// Previous position for the motor overlap detection (session-maintained).
    pub pounce_prev_pos: Vec3,
    // Bewitch (`Scp953BewitchAbility`).
    bewitch_held: bool,
    bewitch_held_time: f32,
    bewitch_cooldown: AbilityCooldown,
    // Slash (`ScpAttackAbilityBase`).
    slash_cooldown: AbilityCooldown,
    slash_triggered: bool,
    slash_result: u8,
    // Grapple (`Scp953GrappleHandler`).
    pub grapple: Option<GrappleState>,
    pub next_serial: Option<u16>,
    boost_until: f64,
    // Kill assist (`Scp953KillAssistTracker`): victim -> last slash damage time.
    slash_marks: HashMap<ConnectionId, f64>,
    /// Identity to steal when the queued disguise applies (grapple victim).
    pending_identity: Option<Identity>,
    // Disguise expiration (`Scp953DisguiseExpirationModule`): last role damaged/dealt.
    pub last_damaged_role: Option<i32>,
    // Unlockable (military) disguises, by disguise index.
    pub unlocked: Vec<bool>,
}

impl Scp953 {
    pub fn spawn(now: f64, disguise: usize) -> Self {
        Self {
            essence: 0.0,
            last_gain_at: None,
            drain_until: 0.0,
            override_time_check: false,
            last_standing: false,
            nearby_bonus: 0.0,
            regen_check_at: now,
            sent_essence: 0,
            disguise,
            queued: None,
            transition_end: now,
            prev_disguise: None,
            stolen_nickname: None,
            stolen_unit: 0,
            has_stolen_unit: false,
            disguise_cooldown: AbilityCooldown::default(),
            spawn_loadout_pending: true,
            hunt_target: false,
            hunt_progress: 0.0,
            hunt_cooldown: AbilityCooldown::default(),
            pounce_state: pounce_state::NONE,
            pounce_held: false,
            pounce_held_time: 0.0,
            pounce_requested: false,
            pounce_recovery: AbilityCooldown::default(),
            pounce_pitch: 0.0,
            pounce_prev_pos: [0.0, 0.0, 0.0],
            bewitch_held: false,
            bewitch_held_time: 0.0,
            bewitch_cooldown: AbilityCooldown::default(),
            slash_cooldown: AbilityCooldown::default(),
            slash_triggered: false,
            slash_result: attack_result::NONE,
            grapple: None,
            next_serial: None,
            boost_until: 0.0,
            slash_marks: HashMap::new(),
            pending_identity: None,
            last_damaged_role: None,
            unlocked: Vec::new(),
        }
    }

    pub fn init_unlocks(&mut self, p: &Scp953Params) {
        // `SmoothBoolean.Reset`: the transition starts complete at the off duration.
        self.hunt_progress = f64::from(p.hunt_off_duration);
        self.unlocked = p
            .disguises
            .iter()
            .map(|d| !d.unlockable)
            .collect::<Vec<_>>();
        if self.unlocked.len() != p.disguises.len() {
            self.unlocked.resize(p.disguises.len(), true);
        }
    }

    pub fn target_disguised(&self, p: &Scp953Params) -> bool {
        self.disguise != p.reveal_index
    }

    pub fn fully_disguised(&self, p: &Scp953Params, now: f64) -> bool {
        self.target_disguised(p) && now >= self.transition_end
    }

    pub fn fully_revealed(&self, p: &Scp953Params, now: f64) -> bool {
        !self.target_disguised(p) && now >= self.transition_end
    }

    /// `Scp953EssenceController.IsEssenceRegenerationAllowed`.
    pub fn regen_allowed(&self, p: &Scp953Params, now: f64, round_elapsed: f64) -> bool {
        self.fully_disguised(p, now)
            && (self.override_time_check || round_elapsed >= p.regen_activate_countdown)
    }

    pub fn add_essence(&mut self, amount: f32, now: f64) {
        if amount > 0.0 {
            self.last_gain_at = Some(now);
        }
        self.essence = (self.essence + amount).clamp(0.0, ESSENCE_MAX);
    }

    fn time_since_last_gain(&self, now: f64) -> f64 {
        self.last_gain_at.map_or(0.0, |t| now - t)
    }

    /// `Scp953FoxHuntAbility.IsHunting.FullyTrue`.
    pub fn hunting_fully(&self, p: &Scp953Params) -> bool {
        self.hunt_target && self.hunt_progress >= f64::from(p.hunt_on_duration)
    }

    pub fn hunting_fully_false(&self, p: &Scp953Params) -> bool {
        !self.hunt_target && self.hunt_progress >= f64::from(p.hunt_off_duration)
    }

    fn hunting_in_progress(&self, p: &Scp953Params) -> bool {
        if self.hunt_target {
            self.hunt_progress < f64::from(p.hunt_on_duration)
        } else {
            self.hunt_progress < f64::from(p.hunt_off_duration)
        }
    }

    /// Whether the current disguise can attack with the target role's own attack
    /// (`ICustomAttackDisguise`: only the zombie disguise).
    fn disguise_attack(&self, p: &Scp953Params) -> bool {
        p.disguise(self.disguise)
            .is_some_and(|d| d.script.ends_with("ZombieDisguise"))
    }

    /// Detection sphere parameters for the current slash form (zombie disguise or not).
    pub fn slash_detection(&self, p: &Scp953Params, now: f64) -> (f32, f32, bool) {
        if self.using_disguise_attack(p, now) {
            (p.zombie_detection_radius, p.zombie_detection_offset, true)
        } else {
            (p.detection_radius, p.detection_offset, false)
        }
    }

    fn using_disguise_attack(&self, p: &Scp953Params, now: f64) -> bool {
        self.fully_disguised(p, now) && self.disguise_attack(p)
    }

    /// `Scp953Role.ValidateDisguiseChange` over the preventers that run server-side
    /// (fox hunt may force itself off for an important change, then still refuse).
    fn validate_disguise_change(
        &mut self,
        p: &Scp953Params,
        important: bool,
        now: f64,
        out: &mut Vec<Action>,
    ) -> bool {
        // `Scp953PounceAbility.ValidateDisguiseChange`.
        if !matches!(
            self.pounce_state,
            pounce_state::NONE | pounce_state::CHARGING
        ) {
            return false;
        }
        // `Scp953FoxHuntAbility.ValidateDisguiseChange`.
        if !self.hunting_fully_false(p) {
            if !important {
                return false;
            }
            if self.pounce_state != pounce_state::NONE
                && self.pounce_state != pounce_state::CHARGING
            {
                return false;
            }
            if !self.hunting_fully(p) {
                return false;
            }
            self.set_hunt_target(p, false, now, out);
            self.hunt_cooldown.trigger(HUNT_MANUAL_EXIT_COOLDOWN, now);
            out.push(self.fox_rpc(p));
            return false;
        }
        true
    }

    fn set_hunt_target(
        &mut self,
        p: &Scp953Params,
        target: bool,
        _now: f64,
        _out: &mut Vec<Action>,
    ) {
        if self.hunt_target != target {
            self.hunt_target = target;
            self.hunt_progress = 0.0;
        }
        let _ = p;
    }

    fn rpc(&self, index: u8, payload: Vec<u8>, to: Recipients) -> Action {
        Action::Rpc { index, payload, to }
    }

    fn fox_rpc(&self, p: &Scp953Params) -> Action {
        let mut w = NetworkWriter::new();
        w.write_bool(self.hunt_target);
        self.hunt_cooldown.write(&mut w);
        self.rpc(p.fox_hunt, w.into_bytes(), Recipients::All)
    }

    fn pounce_rpc(&self, p: &Scp953Params) -> Action {
        let mut w = NetworkWriter::new();
        self.pounce_recovery.write(&mut w);
        w.write_bool(self.pounce_held).write_u8(self.pounce_state);
        self.rpc(p.pounce, w.into_bytes(), Recipients::All)
    }

    fn set_pounce_state(&mut self, p: &Scp953Params, state: u8, out: &mut Vec<Action>) {
        if self.pounce_state != state {
            self.pounce_state = state;
            out.push(self.pounce_rpc(p));
        }
    }

    /// `Scp953PolymorphicAbility.CanChangeDisguise`.
    fn can_change_disguise(
        &self,
        p: &Scp953Params,
        index: usize,
        now: f64,
        validate: bool,
    ) -> Result<(), u8> {
        let Some(disguise) = p.disguise(index) else {
            return Err(disguise_error::NOT_AVAILABLE);
        };
        if disguise.unlockable && !self.unlocked.get(index).copied().unwrap_or(false) {
            return Err(disguise_error::NOT_AVAILABLE);
        }
        if index == self.disguise {
            return Err(disguise_error::ALREADY_ACTIVE);
        }
        if self.essence < disguise.essence_requirement() {
            return Err(disguise_error::NOT_ENOUGH_ESSENCE);
        }
        if !self.disguise_cooldown.is_ready(now) {
            return Err(disguise_error::COOLDOWN);
        }
        if validate
            && !matches!(
                self.pounce_state,
                pounce_state::NONE | pounce_state::CHARGING
            )
        {
            return Err(disguise_error::PREVENTED);
        }
        if validate && !self.hunting_fully_false(p) {
            return Err(disguise_error::PREVENTED);
        }
        Ok(())
    }

    fn queue_disguise(&mut self, index: usize, request_type: u8) {
        self.queued = Some((index, request_type));
    }

    /// The disguise RPC payload for a late joiner (`ServerWriteRpc` shape).
    pub fn disguise_rpc_payload(&self) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        w.write_i32(self.disguise as i32);
        w.write_bool(self.stolen_nickname.is_some());
        w.write_bool(self.has_stolen_unit);
        if let Some(nick) = &self.stolen_nickname {
            w.write_string(Some(nick));
        }
        if self.has_stolen_unit {
            w.write_u8(self.stolen_unit);
        }
        w.into_bytes()
    }

    pub fn essence_rpc_payload(&self) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        w.write_bool(self.last_standing);
        w.into_bytes()
    }

    pub fn registry_rpc_payload(&self, p: &Scp953Params) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        // `Misc.WriteBoolArray`: packed bits, no length prefix.
        let flags: Vec<bool> = p
            .disguises
            .iter()
            .enumerate()
            .filter(|(_, d)| d.unlockable)
            .map(|(i, _)| self.unlocked.get(i).copied().unwrap_or(false))
            .collect();
        let mut byte = 0u8;
        for (i, flag) in flags.iter().enumerate() {
            if *flag {
                byte |= 1 << (i % 8);
            }
            if i % 8 == 7 || i + 1 == flags.len() {
                w.write_u8(byte);
                byte = 0;
            }
        }
        w.into_bytes()
    }

    fn polymorphic_rpc(&self, p: &Scp953Params, error: u8) -> Action {
        let mut w = NetworkWriter::new();
        w.write_u8(error);
        self.disguise_cooldown.write(&mut w);
        self.rpc(p.polymorphic, w.into_bytes(), Recipients::All)
    }

    fn bewitch_rpc(&self, p: &Scp953Params, jumpscare_only: bool) -> Action {
        let mut w = NetworkWriter::new();
        if jumpscare_only {
            w.write_u8(1);
        } else {
            w.write_u8(0);
            self.bewitch_cooldown.write(&mut w);
        }
        self.rpc(p.bewitch, w.into_bytes(), Recipients::All)
    }

    fn slash_rpc(&self, p: &Scp953Params) -> Action {
        let mut w = NetworkWriter::new();
        if !self.slash_triggered {
            w.write_u8(self.slash_result);
        }
        self.rpc(p.slash, w.into_bytes(), Recipients::All)
    }

    /// `ScpAttackAbilityBase` two-step slash (mirrors the SCP-939 claw protocol).
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    fn on_slash(
        &mut self,
        p: &Scp953Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        targets: &[Target953],
        destructibles: &[Destructible],
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let now = ctx.now;
        if !self.hunting_fully_false(p) {
            return Ok(());
        }
        let using_disguise = self.using_disguise_attack(p, now);
        if !self.fully_revealed(p, now) && !using_disguise {
            return Ok(());
        }
        let position = RelativePosition::read(r)?;
        if position.waypoint == 0 {
            self.slash_triggered = true;
            out.push(self.slash_rpc(p));
            return Ok(());
        }
        let cooldown = if using_disguise {
            ZOMBIE_COOLDOWN
        } else {
            SLASH_BASE_COOLDOWN
        };
        if now < self.slash_cooldown.next_use - SERVER_TOLERANCE {
            return Ok(());
        }
        self.slash_triggered = false;
        let (radius, offset) = if using_disguise {
            (p.zombie_detection_radius, p.zombie_detection_offset)
        } else {
            (p.detection_radius, p.detection_offset)
        };
        let claimed = ctx.waypoints.world(&position);
        let rotation = crate::geometry::read_low_precision_quaternion(r)?;
        let forward = normalized(rotate(rotation, [0.0, 0.0, 1.0]));
        let mut claims: Vec<(i32, Vec3)> = Vec::new();
        while r.remaining() > 0 {
            let id = read_player_id(r)?;
            let rel = RelativePosition::read(r)?;
            claims.push((id, ctx.waypoints.world(&rel)));
        }
        let owner_position = me.recent.closest_point(claimed);
        let camera = add(
            owner_position,
            [0.0, me.camera.position[1] - me.position[1], 0.0],
        );
        let origin = add(camera, scale(forward, offset));
        self.slash_result = attack_result::NONE;
        let base_damage = if using_disguise {
            ZOMBIE_DAMAGE
        } else {
            p.base_damage
        };
        for d in destructibles {
            if sqr_distance(origin, d.center) > radius * radius {
                continue;
            }
            let blocked = ctx
                .collisions
                .is_some_and(|c| c.world.linecast(camera, d.center, c.attack));
            if blocked {
                continue;
            }
            out.push(Action::DamageDestructible {
                net_id: d.net_id,
                damage: base_damage,
                is_window: d.is_window,
            });
            self.slash_result |= attack_result::ATTACKED_OBJECT;
        }
        // `Scp953SlashAbility.DamagePlayers`: only the primary target is damaged.
        let mut detected: Vec<(&Target953, Vec3)> = Vec::new();
        for t in targets {
            if !t.fpc || !t.alive || t.team == 0 || !t.hitbox_hit {
                continue;
            }
            let claim = claims
                .iter()
                .find(|(id, _)| *id == t.player_id)
                .map(|(_, pos)| *pos);
            let center = match claim {
                Some(c) => t.recent.closest_point(c),
                None => t.position,
            };
            detected.push((t, center));
        }
        if let Some((primary, _)) = detected.iter().copied().max_by(|a, b| {
            let da = get_dot(&me.camera, a.1, a.0.radius, a.0.height);
            let db = get_dot(&me.camera, b.1, b.0.radius, b.0.height);
            da.total_cmp(&db)
        }) {
            let damage = if primary.hexed {
                p.hexed_damage
            } else {
                base_damage
            };
            out.push(Action::Damage {
                target: primary.conn,
                damage,
                damage_type: scp953_damage::SLASH,
                hit_position: position,
                zombie: using_disguise,
            });
            self.slash_result |= attack_result::ATTACKED_PLAYER;
            if !using_disguise {
                self.add_essence(p.essence_gain_per_hit, now);
            }
            self.slash_marks.insert(primary.conn, now);
        }
        if self.slash_cooldown.is_ready(now) {
            self.slash_cooldown.trigger(cooldown, now);
        } else {
            self.slash_cooldown.next_use += cooldown;
        }
        out.push(self.slash_rpc(p));
        if self.slash_result != attack_result::NONE {
            out.push(Action::Hitmarker(1.0));
        }
        Ok(())
    }

    /// `Scp953FoxHuntAbility.ServerProcessCmd` (empty key payload: toggle).
    fn on_fox_hunt(&mut self, p: &Scp953Params, now: f64, out: &mut Vec<Action>) {
        if self.fully_revealed(p, now)
            && self.hunt_cooldown.is_ready(now)
            && matches!(
                self.pounce_state,
                pounce_state::NONE | pounce_state::CHARGING
            )
            && !self.hunting_in_progress(p)
        {
            let target = !self.hunt_target;
            if !target {
                self.hunt_cooldown.trigger(HUNT_MANUAL_EXIT_COOLDOWN, now);
            }
            self.set_hunt_target(p, target, now, out);
            out.push(self.fox_rpc(p));
        }
    }

    /// `Scp953PounceAbility.ServerProcessCmd`: `[held, requested]`.
    fn on_pounce_cmd(
        &mut self,
        p: &Scp953Params,
        r: &mut NetworkReader,
        now: f64,
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        self.pounce_held = r.read_bool()?;
        let requested = r.read_bool()?;
        if requested && self.pounce_recovery.is_ready(now) {
            self.pounce_requested = true;
        }
        out.push(self.pounce_rpc(p));
        Ok(())
    }

    /// Whether the pounce can trigger now (`IsTriggerReady` + recovery ready).
    pub fn pounce_trigger_ready(&self, p: &Scp953Params, now: f64) -> bool {
        self.pounce_state == pounce_state::CHARGING
            && self.pounce_held_time >= p.pounce_charge_duration - SERVER_TOLERANCE as f32
            && self.pounce_recovery.is_ready(now)
    }

    pub fn pounce_charge_normalized(&self, p: &Scp953Params) -> f32 {
        if p.pounce_charge_duration > 0.0 {
            (self.pounce_held_time / p.pounce_charge_duration).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// The motor asks to trigger the pounce (grounded jump or the shoot request).
    /// Returns the jump speed when the pounce actually triggers.
    pub fn try_trigger_pounce(
        &mut self,
        p: &Scp953Params,
        pitch: f32,
        now: f64,
        out: &mut Vec<Action>,
    ) -> Option<f32> {
        if self.pounce_trigger_ready(p, now) {
            self.pounce_pitch = pitch;
            self.pounce_requested = false;
            self.set_pounce_state(p, pounce_state::TRIGGERED, out);
            return Some(curve_eval(&p.pounce_jump_over_pitch, pitch));
        }
        None
    }

    pub fn pounce_forward_speed(&self, p: &Scp953Params) -> f32 {
        curve_eval(&p.pounce_forward_over_pitch, self.pounce_pitch)
    }

    pub fn pounce_jump_speed(&self, p: &Scp953Params) -> f32 {
        curve_eval(&p.pounce_jump_over_pitch, self.pounce_pitch)
    }

    /// `Scp953GrappleHandler.ClientSendHit` validated server-side (also driven by the
    /// motor overlap): returns whether the hit landed as a grapple.
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    pub fn process_pounce_hit(
        &mut self,
        p: &Scp953Params,
        ctx: &Context,
        me: &Me,
        victim: &Target953,
        wants_grapple: bool,
        next_serial: u16,
        out: &mut Vec<Action>,
    ) -> bool {
        if self.pounce_state != pounce_state::TRIGGERED {
            return false;
        }
        let owner_pos = me.recent.closest_point(me.position);
        let victim_center = victim.recent.closest_point(victim.position);
        let v = sub(victim_center, owner_pos);
        let flat2 = v[0] * v[0] + v[2] * v[2];
        if flat2 > p.grapple_overall_tolerance * p.grapple_overall_tolerance {
            return false;
        }
        if v[1] > p.grapple_overall_tolerance || v[1] < -p.grapple_bottom_tolerance {
            return false;
        }
        let blocked = ctx
            .collisions
            .is_some_and(|c| c.world.linecast(owner_pos, victim_center, c.attack));
        if blocked {
            return false;
        }
        let grapple_ok = wants_grapple && victim.hexed && victim.alive && victim.fpc;
        if grapple_ok {
            self.grapple = Some(GrappleState {
                victim: victim.conn,
                serial: next_serial,
                decision: grapple_decision::NOT_DECIDED,
                elapsed: 0.0,
                apply_delay: 0.0,
                dropped: Vec::new(),
                victim_role: 0,
                victim_team: 0,
                victim_nickname: String::new(),
                victim_unit: 0,
                fate_sent: fate::DRAGGED_ALIVE,
                ragdoll_serial: 0,
            });
            self.set_pounce_state(p, pounce_state::LAND_GRAPPLE, out);
            out.push(Action::GrappleInit {
                victim: victim.conn,
            });
            let mut w = NetworkWriter::new();
            w.write_u8(grapple_request::HIT_GRAPPLE)
                .write_u16(next_serial)
                .write_f32(TIME_TO_DECIDE);
            out.push(self.rpc(p.grapple, w.into_bytes(), Recipients::Only(vec![me.conn])));
            true
        } else {
            out.push(Action::HumeGain(POUNCE_HIT_HUME_BONUS));
            out.push(Action::Damage {
                target: victim.conn,
                damage: GRAPPLE_REGULAR_HIT_DAMAGE,
                damage_type: scp953_damage::POUNCE,
                hit_position: ctx.waypoints.relative(owner_pos),
                zombie: false,
            });
            out.push(Action::Hitmarker(1.0));
            self.set_pounce_state(p, pounce_state::LAND_HIT_REGULAR, out);
            false
        }
    }

    /// A pounce regular-hit kill by this 953 (session damage outcome hook).
    pub fn on_pounce_kill(&mut self, now: f64) {
        self.add_essence(POUNCE_KILL_ESSENCE_BONUS, now);
    }

    /// `Scp953GrappleHandler.ServerProcessDecision`.
    fn server_process_decision(
        &mut self,
        p: &Scp953Params,
        decision: u8,
        now: f64,
        out: &mut Vec<Action>,
    ) {
        if self.pounce_state != pounce_state::LAND_GRAPPLE {
            return;
        }
        let Some(mut g) = self.grapple.take() else {
            return;
        };
        if g.decision != grapple_decision::NOT_DECIDED {
            self.grapple = Some(g);
            return;
        }
        match decision {
            grapple_decision::DISGUISE => {
                g.apply_delay = f64::from(DISGUISE_ANIMATION_TIME);
                // `Scp953DisguiseController.ApplyDisguise(in Footprint)`: the victim's
                // own role disguise, else a same-team one, else a default.
                let victim_role = g.victim_role;
                let victim_team = g.victim_team;
                let index = p
                    .disguise_of_role(victim_role)
                    .or_else(|| {
                        p.disguises.iter().position(|d| {
                            !d.is_reveal()
                                && d.target_role >= 0
                                && team_of_role(d.target_role) == victim_team
                        })
                    })
                    .or_else(|| p.default_disguises().into_iter().next());
                if let Some(index) = index {
                    self.pending_identity = Some(Identity {
                        role: victim_role,
                        nickname: g.victim_nickname.clone(),
                        unit: g.victim_unit,
                    });
                    self.queue_disguise(index, disguise_request::NORMAL);
                }
            }
            grapple_decision::KILL => {
                g.apply_delay = f64::from(KILL_ANIMATION_TIME);
                self.add_essence(KILL_ESSENCE_BONUS, now);
                out.push(Action::HumeGain(KILL_HUME_BONUS));
                g.dropped.clear();
            }
            _ => {
                self.grapple = Some(g);
                return;
            }
        }
        g.decision = decision;
        self.grapple = Some(g);
        let mut w = NetworkWriter::new();
        w.write_u8(grapple_request::DECISION_MADE)
            .write_u8(decision);
        out.push(self.rpc(p.grapple, w.into_bytes(), Recipients::All));
        // `Scp953FoxHuntAbility.OnGrappleDecisionMade`.
        self.hunt_cooldown.trigger(HUNT_GRAPPLE_EXIT_COOLDOWN, now);
        self.set_hunt_target(p, false, now, out);
        out.push(self.fox_rpc(p));
    }

    /// `Scp953GrappleHandler.ServerProcessCmd`.
    #[allow(clippy::too_many_arguments)]
    fn on_grapple_cmd(
        &mut self,
        p: &Scp953Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        targets: &[Target953],
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let now = ctx.now;
        match r.read_u8()? {
            grapple_request::HIT_REGULAR => {
                self.on_grapple_hit_cmd(p, ctx, r, me, targets, false, out)?;
            }
            grapple_request::HIT_GRAPPLE => {
                let ok = self.on_grapple_hit_cmd(p, ctx, r, me, targets, true, out)?;
                if !ok {
                    let mut w = NetworkWriter::new();
                    w.write_u8(grapple_request::GRAPPLE_FAIL);
                    out.push(self.rpc(p.grapple, w.into_bytes(), Recipients::Only(vec![me.conn])));
                }
            }
            grapple_request::DECISION_MADE => {
                let decision = r.read_u8()?;
                if !matches!(
                    decision,
                    grapple_decision::KILL | grapple_decision::DISGUISE
                ) {
                    return Err(ReadError::EndOfStream {
                        needed: 1,
                        remaining: 0,
                    });
                }
                self.server_process_decision(p, decision, now, out);
            }
            grapple_request::DECISION_ANIMATION_FINALIZED => {}
            _ => {
                return Err(ReadError::EndOfStream {
                    needed: 1,
                    remaining: 0,
                });
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    fn on_grapple_hit_cmd(
        &mut self,
        p: &Scp953Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        targets: &[Target953],
        wants_grapple: bool,
        out: &mut Vec<Action>,
    ) -> Result<bool, ReadError> {
        if self.pounce_state != pounce_state::TRIGGERED {
            // Still consume the claim fields so the reader stays aligned.
            let _ = RelativePosition::read(r)?;
            let _ = read_player_id(r)?;
            let _ = RelativePosition::read(r)?;
            return Ok(false);
        }
        let _claimed_owner = RelativePosition::read(r)?;
        let victim_id = read_player_id(r)?;
        let _claimed_victim = RelativePosition::read(r)?;
        let Some(victim) = targets.iter().find(|t| t.player_id == victim_id) else {
            return Ok(false);
        };
        if victim.team == 0 || !victim.fpc {
            return Ok(false);
        }
        let serial = self.next_serial.unwrap_or(0);
        Ok(self.process_pounce_hit(p, ctx, me, victim, wants_grapple, serial, out))
    }

    /// `Scp953PolymorphicAbility.ServerProcessCmd`: `[disguise i32, request byte]`.
    fn on_polymorphic(
        &mut self,
        p: &Scp953Params,
        r: &mut NetworkReader,
        now: f64,
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let index = r.read_i32()?;
        let request_type = r.read_u8()?;
        if index < 0 || index as usize >= p.disguises.len() {
            return Err(ReadError::EndOfStream {
                needed: 1,
                remaining: 0,
            });
        }
        match self.can_change_disguise(p, index as usize, now, true) {
            Ok(()) => {
                let cost = p.disguises[index as usize].essence_cost;
                self.add_essence(-cost, now);
                self.queue_disguise(index as usize, request_type);
            }
            Err(error) => {
                out.push(self.polymorphic_rpc(p, error));
            }
        }
        Ok(())
    }

    /// A `SubroutineMessage` from SCP-953's owner.
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    pub fn on_command(
        &mut self,
        p: &Scp953Params,
        ctx: &Context,
        index: u8,
        payload: &[u8],
        me: &Me,
        targets: &[Target953],
        destructibles: &[Destructible],
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let now = ctx.now;
        let mut r = NetworkReader::new(payload);
        if index == p.slash {
            self.on_slash(p, ctx, &mut r, me, targets, destructibles, out)?;
        } else if index == p.fox_hunt {
            self.on_fox_hunt(p, now, out);
        } else if index == p.bewitch {
            self.bewitch_held = r.read_bool()?;
        } else if index == p.pounce {
            self.on_pounce_cmd(p, &mut r, now, out)?;
        } else if index == p.grapple {
            self.on_grapple_cmd(p, ctx, &mut r, me, targets, out)?;
        } else if index == p.polymorphic {
            self.on_polymorphic(p, &mut r, now, out)?;
        }
        Ok(())
    }

    /// The per-frame update (essence, fox hunt, pounce, bewitch, grapple, queue).
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        p: &Scp953Params,
        ctx: &Context,
        me: &Me,
        targets: &[Target953],
        round_elapsed: f64,
        dt: f32,
        out: &mut Vec<Action>,
    ) {
        let now = ctx.now;
        let dt64 = f64::from(dt);
        // Fox hunt smooth-boolean transition (+ hex on completion).
        let was_in_progress = self.hunting_in_progress(p);
        self.hunt_progress += dt64;
        if was_in_progress && self.hunting_fully(p) {
            // `ServerTriggerEffects`: hex enemies within 15 m with line of sight.
            for t in targets {
                if t.team == 0 || !t.alive || !t.fpc {
                    continue;
                }
                if sqr_distance(me.position, t.position) > 225.0 {
                    continue;
                }
                let blocked = ctx
                    .collisions
                    .is_some_and(|c| c.world.linecast(me.position, t.position, c.attack));
                if !blocked {
                    out.push(Action::EnableEffect {
                        target: t.conn,
                        effect: Effect::Hexed,
                        duration: HUNT_HEX_DURATION,
                    });
                }
            }
        }
        // Pounce key time and state machine.
        if self.pounce_held {
            self.pounce_held_time += dt;
        } else {
            self.pounce_held_time = 0.0;
        }
        match self.pounce_state {
            pounce_state::NONE => {
                if self.pounce_held_time > 0.0 {
                    self.set_pounce_state(p, pounce_state::CHARGING, out);
                }
            }
            pounce_state::CHARGING => {
                if self.pounce_held_time <= 0.0 {
                    self.set_pounce_state(p, pounce_state::NONE, out);
                }
            }
            pounce_state::LAND_MISS | pounce_state::LAND_HIT_REGULAR => {
                self.pounce_recovery
                    .trigger(f64::from(p.pounce_recovery_time), now);
                self.set_pounce_state(p, pounce_state::NONE, out);
            }
            _ => {}
        }
        if !self.pounce_trigger_ready(p, now) {
            self.pounce_requested = false;
        }
        // Bewitch hold activation.
        let can_bewitch = self.fully_disguised(p, now)
            && self.bewitch_cooldown.is_ready(now)
            && self.essence >= p.bewitch_essence_requirement;
        if can_bewitch && self.bewitch_held {
            self.bewitch_held_time += dt;
        } else {
            self.bewitch_held_time = 0.0;
        }
        if can_bewitch && self.bewitch_held_time >= p.bewitch_press_time - SERVER_TOLERANCE as f32 {
            self.add_essence(-p.bewitch_essence_cost, now);
            self.bewitch_cooldown.trigger(p.bewitch_cooldown, now);
            out.push(self.bewitch_rpc(p, false));
            let range2 = p.bewitch_range * p.bewitch_range;
            let mut affected: Vec<ConnectionId> = vec![me.conn];
            for t in targets {
                if t.team == 0 || !t.alive || !t.fpc {
                    continue;
                }
                if sqr_distance(me.position, t.position) >= range2 {
                    continue;
                }
                for (effect, duration) in [
                    (Effect::Flashed, p.bewitch_flashed),
                    (Effect::Concussed, p.bewitch_concussed),
                    (Effect::Hexed, p.bewitch_hexed),
                ] {
                    out.push(Action::EnableEffect {
                        target: t.conn,
                        effect,
                        duration,
                    });
                }
                affected.push(t.conn);
            }
            // Reveal without essence, then the jumpscare to the filtered set.
            self.queue_disguise(p.reveal_index, disguise_request::NORMAL);
            let mut w = NetworkWriter::new();
            w.write_u8(1);
            out.push(self.rpc(p.bewitch, w.into_bytes(), Recipients::Only(affected)));
            self.bewitch_held_time = 0.0;
        }
        // Disguise queue: hand the change to the session (it resolves the stolen
        // identity and runs the inventory effects, then calls `apply_disguise_resolved`).
        if let Some((index, request_type)) = self.queued
            && self.validate_disguise_change(p, true, now, out)
        {
            self.queued = None;
            out.push(Action::ApplyDisguise {
                index,
                request_type,
                identity: self.pending_identity.take(),
                first: false,
            });
        }
        // Grapple decision timers.
        if let Some(g) = self.grapple.as_mut() {
            g.elapsed += dt64;
        }
        let undecided_timed_out = self.grapple.as_ref().is_some_and(|g| {
            g.decision == grapple_decision::NOT_DECIDED && g.elapsed >= SERVER_DECIDE_FALLBACK
        });
        if undecided_timed_out {
            self.server_process_decision(p, grapple_decision::KILL, now, out);
        } else if let Some(g) = self.grapple.as_mut() {
            {
                g.apply_delay -= dt64;
                if g.decision != grapple_decision::NOT_DECIDED && g.apply_delay <= 0.0 {
                    let decision = g.decision;
                    let victim = g.victim;
                    let serial = g.serial;
                    // Keep the grapple alive while death spawns the ragdoll. The
                    // session records its serial before consuming the grapple for the final fate.
                    out.push(Action::Damage {
                        target: victim,
                        damage: -1.0,
                        damage_type: scp953_damage::GRAPPLED,
                        hit_position: RelativePosition::NONE,
                        zombie: false,
                    });
                    out.push(Action::FateChanged {
                        serial,
                        fate: if decision == grapple_decision::DISGUISE {
                            fate::DISGUISED
                        } else {
                            fate::ABANDONED
                        },
                        victim,
                    });
                    self.set_pounce_state(p, pounce_state::NONE, out);
                    self.boost_until = if decision == grapple_decision::KILL {
                        now + KILL_MOVEMENT_BOOST_TIME
                    } else {
                        0.0
                    };
                    let mut w = NetworkWriter::new();
                    w.write_u8(grapple_request::DECISION_ANIMATION_FINALIZED)
                        .write_f64(self.boost_until);
                    out.push(self.rpc(p.grapple, w.into_bytes(), Recipients::All));
                }
            }
        }
        // Essence regen checks (1 s cadence) and regen/decay.
        if now >= self.regen_check_at {
            self.regen_check_at = now + REGEN_CHECK_INTERVAL;
            // `UpdateRangeCalculations`.
            let mut last_standing = true;
            let (mut armed_n, mut unarmed_n) = (0, 0);
            let det2 = p.human_detection_distance * p.human_detection_distance;
            for t in targets {
                if t.alive && t.team == 0 {
                    last_standing = false;
                }
                if t.alive && t.fpc && t.team != 0 && sqr_distance(me.position, t.position) <= det2
                {
                    if t.armed {
                        armed_n += 1;
                    } else {
                        unarmed_n += 1;
                    }
                }
            }
            if self.last_standing != last_standing {
                self.last_standing = last_standing;
                let mut w = NetworkWriter::new();
                w.write_bool(last_standing);
                out.push(self.rpc(p.essence_controller, w.into_bytes(), Recipients::All));
            }
            let settings = if self.last_standing {
                &p.alone_regen
            } else {
                &p.normal_regen
            };
            self.nearby_bonus = settings.near_unarmed_bonus * unarmed_n as f32
                + settings.near_armed_bonus * armed_n as f32;
        }
        let settings = if self.last_standing {
            &p.alone_regen
        } else {
            &p.normal_regen
        };
        if self.regen_allowed(p, now, round_elapsed) {
            let mut gain = dt * self.nearby_bonus;
            let headroom = settings.passive_cap - self.essence;
            if headroom > 0.0 {
                gain += (settings.passive_per_second * dt).min(headroom);
            }
            gain = gain.min(settings.max_per_second * dt);
            if gain > 0.0 {
                self.add_essence(gain, now);
            }
        }
        if now >= self.drain_until {
            if self.target_disguised(p) {
                if self.time_since_last_gain(now) >= f64::from(p.idle_decay_threshold) {
                    let over = self.essence - settings.passive_cap;
                    if over > 0.0 {
                        self.add_essence(-(p.idle_decay * dt).min(over), now);
                    }
                }
            } else if self.pounce_state != pounce_state::LAND_GRAPPLE
                && !self.hunting_in_progress(p)
            {
                let rate = if self.hunt_target {
                    p.hunting_decay
                } else {
                    p.revealed_decay
                };
                let mut next = self.essence - rate * dt;
                if self.last_standing {
                    next = next.max(p.last_standing_decay_cap * ESSENCE_MAX);
                }
                self.essence = next.clamp(0.0, ESSENCE_MAX);
            }
        }
        // Disguise expiration: at zero essence while revealed (and not last
        // standing), take a disguise again without paying essence.
        if self.essence <= 0.0
            && !self.target_disguised(p)
            && !self.last_standing
            && self.queued.is_none()
            && self.validate_disguise_change(p, true, now, out)
        {
            let chosen = self
                .last_damaged_role
                .and_then(|r| p.disguise_of_role(r))
                .filter(|&i| {
                    let d = &p.disguises[i];
                    !d.unlockable || self.unlocked.get(i).copied().unwrap_or(false)
                })
                .or_else(|| self.prev_disguise.filter(|&i| i != p.reveal_index))
                .or_else(|| p.default_disguises().into_iter().next());
            if let Some(index) = chosen {
                self.queue_disguise(index, disguise_request::NORMAL);
            }
        }
    }

    /// Applies a queued/spawn disguise after the session resolved the stolen
    /// identity: state transition, stolen nickname/unit, the disguise RPC and
    /// the inventory side-effect actions for the session to run.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_disguise_resolved(
        &mut self,
        p: &Scp953Params,
        index: usize,
        request_type: u8,
        identity: Option<Identity>,
        first: bool,
        now: f64,
        out: &mut Vec<Action>,
    ) {
        if index == self.disguise && !first {
            return;
        }
        let Some(disguise) = p.disguise(index).cloned() else {
            return;
        };
        let prev = self.disguise;
        self.prev_disguise = Some(prev);
        let duration = if index == p.reveal_index {
            p.reveal_transition
        } else {
            p.disguise_transition
        };
        self.disguise = index;
        self.transition_end = if first {
            now
        } else {
            now + f64::from(duration)
        };
        self.queued = None;
        if index == p.reveal_index {
            self.override_time_check = true;
            self.stolen_nickname = None;
            self.stolen_unit = 0;
            self.has_stolen_unit = false;
        } else if !first {
            if request_type != disguise_request::MENU_SELF
                && let Some(id) = &identity
            {
                self.stolen_nickname = Some(id.nickname.clone());
            }
            if p.unit_named_roles.contains(&disguise.target_role)
                && let Some(id) = &identity
            {
                self.stolen_unit = id.unit;
                self.has_stolen_unit = true;
            }
        }
        out.push(Action::Rpc {
            index: p.disguise_controller,
            payload: self.disguise_rpc_payload(),
            to: Recipients::All,
        });
        if !disguise_inventory_enabled(p, &disguise) {
            out.push(Action::DropSelfInventory);
        }
        // `ServerSaveCustomDisguiseData`: the first disguise grants its target
        // role's loadout; the reveal form returns before the grant.
        if first && disguise.target_role >= 0 {
            out.push(Action::GrantLoadout(disguise.target_role));
        }
        // `Scp953PolymorphicAbility.OnDisguiseChanged`: the disguise cooldown.
        self.disguise_cooldown.trigger(p.disguise_cooldown, now);
    }

    /// `Scp953EssenceController.OnDamaged`.
    pub fn on_damaged(&mut self, p: &Scp953Params, damage: f32, standard: bool, now: f64) {
        if !self.target_disguised(p) {
            self.drain_until = now + DECAY_COOLDOWN_ON_DAMAGE;
        } else if standard {
            let settings = if self.last_standing {
                &p.alone_regen
            } else {
                &p.normal_regen
            };
            self.add_essence(damage * settings.damage_conversion, now);
        }
    }

    /// Records an attacker-role sighting for the expiration module and tracks the
    /// kill-assist window (slash damage dealt by this 953).
    pub fn note_slash_damage(&mut self, victim: ConnectionId, now: f64) {
        self.slash_marks.insert(victim, now);
    }

    pub fn note_damaged_by(&mut self, attacker_role: i32) {
        if self.last_damaged_role.is_none() {
            self.last_damaged_role = Some(attacker_role);
        }
    }

    pub fn note_dealt_damage(&mut self, victim_role: i32) {
        if self.last_damaged_role.is_none() {
            self.last_damaged_role = Some(victim_role);
        }
    }

    /// Kill-assist check on a victim's death: returns the grants when due.
    pub fn kill_assist(
        &mut self,
        p: &Scp953Params,
        victim: ConnectionId,
        victim_hexed: bool,
        now: f64,
    ) -> Option<(f32, f32)> {
        let at = self.slash_marks.get(&victim).copied()?;
        if now - at > ASSIST_DURATION {
            self.slash_marks.remove(&victim);
            return None;
        }
        if victim_hexed {
            Some((p.hexed_kill_essence_gain, p.hexed_kill_hume_gain))
        } else {
            None
        }
    }

    /// Movement speed multiplier product and limit (`Scp953MovementModule.Update`).
    pub fn speed_modifiers(&self, p: &Scp953Params, now: f64) -> (f32, f32) {
        let mut mul = 1.0f32;
        let mut limit = f32::MAX;
        if self.hunting_fully(p) {
            mul *= p.hunt_speed_multiplier;
        }
        if !self.pounce_recovery.is_ready(now) {
            mul *= p.pounce_recovery_speed_multiplier;
        } else if self.pounce_state == pounce_state::CHARGING {
            mul *=
                1.0 + (p.pounce_charging_speed_multiplier - 1.0) * self.pounce_charge_normalized(p);
        }
        if now < self.boost_until {
            mul *= p.grapple_speed_multiplier;
        }
        if now < self.transition_end {
            limit = limit.min(p.disguise_speed_limit);
        }
        if self.bewitch_held
            && self.fully_disguised(p, now)
            && self.bewitch_cooldown.is_ready(now)
            && self.essence >= p.bewitch_essence_requirement
        {
            limit = limit.min(p.bewitch_speed_limit);
        }
        (mul, limit)
    }

    pub fn pounce_requested_flag(&self) -> bool {
        self.pounce_requested
    }

    pub fn pounce_held_time_value(&self) -> f32 {
        self.pounce_held_time
    }

    pub fn is_pouncing(&self) -> bool {
        self.pounce_state == pounce_state::TRIGGERED
    }

    pub fn grapple_victim(&self) -> Option<ConnectionId> {
        self.grapple.as_ref().map(|g| g.victim)
    }
}

/// `RoleTypeId.GetTeam` for the human/SCP families the disguises cover.
fn team_of_role(role: i32) -> i32 {
    match role {
        1 | 6 | 14 => 3,
        4 | 11 | 12 | 13 | 15 => 1,
        8 | 18 | 19 | 20 => 2,
        0 | 3 | 5 | 7 | 9 | 10 | 16 | 23 | 30 => 0,
        _ => -1,
    }
}

/// `Scp953DisguiseBase.InventoryEnabled`: the target role is an inventory role
/// (humans, and the zombie whose module carries an inventory).
pub(crate) fn disguise_inventory_enabled(_p: &Scp953Params, disguise: &DisguiseData) -> bool {
    !disguise.is_reveal()
        && (crate::roles::is_human(disguise.target_role as i8)
            || disguise.target_role == i32::from(role::SCP_049_2))
}

fn curve_eval(curve: &AnimationCurveData, t: f32) -> f32 {
    sl_mapgen::curve::AnimationCurve::new(curve).map_or(t, |c| c.evaluate(t))
}

/// `FpcExtensionMethods.GetDot` (same helper as SCP-939's claw).
fn get_dot(camera: &Camera, target: Vec3, radius: f32, height: f32) -> f32 {
    let mut local = camera.inverse_transform_point(target);
    local[0] = crate::geometry::move_towards(local[0], 0.0, radius * 0.5);
    local[1] = crate::geometry::move_towards(local[1], 0.0, height * 0.5);
    normalized(local)[2]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scp939::Context;

    fn curve(keys: Vec<(f32, f32)>) -> AnimationCurveData {
        AnimationCurveData {
            keys: keys
                .into_iter()
                .map(|(time, value)| sl_mapgen::data::KeyframeData {
                    time,
                    value,
                    in_slope: 0.0,
                    out_slope: 0.0,
                    weighted_mode: 0,
                    in_weight: 0.0,
                    out_weight: 0.0,
                })
                .collect(),
            pre_infinity: 2,
            post_infinity: 2,
        }
    }

    fn disguise(name: &str, role: i32, cost: f32) -> DisguiseData {
        DisguiseData {
            script: name.to_string(),
            name: name.to_string(),
            target_role: role,
            essence_cost: cost,
            min_essence_requirement: 0.0,
            is_default_option: false,
            unlockable: false,
            movement_package: None,
            slowdown_speed_multiplier: None,
        }
    }

    fn params() -> Scp953Params {
        Scp953Params {
            slash: 1,
            fox_hunt: 2,
            bewitch: 3,
            pounce: 4,
            grapple: 5,
            polymorphic: 7,
            disguise_controller: 10,
            essence_controller: 9,
            registry: 11,
            disguises: vec![
                disguise("ClassD", 1, 5.0),
                DisguiseData {
                    script: "PlayerRoles.PlayableScps.Scp953.Disguises.Scp953RevealForm".into(),
                    name: "Reveal".into(),
                    target_role: -1,
                    essence_cost: 0.0,
                    min_essence_requirement: 50.0,
                    is_default_option: false,
                    unlockable: false,
                    movement_package: None,
                    slowdown_speed_multiplier: None,
                },
            ],
            reveal_index: 1,
            detection_radius: 1.0,
            detection_offset: 0.8,
            base_damage: 30.0,
            hexed_damage: 40.0,
            essence_gain_per_hit: 5.0,
            zombie_detection_radius: 0.7,
            zombie_detection_offset: 0.5,
            hunt_on_duration: 1.0,
            hunt_off_duration: 0.5,
            hunt_speed_multiplier: 1.3,
            bewitch_press_time: 2.0,
            bewitch_cooldown: 20.0,
            bewitch_range: 7.5,
            bewitch_essence_requirement: 75.0,
            bewitch_essence_cost: 25.0,
            bewitch_flashed: 0.7,
            bewitch_concussed: 4.0,
            bewitch_hexed: 23.0,
            bewitch_speed_limit: 4.2,
            pounce_charge_duration: 1.5,
            pounce_charging_speed_multiplier: 0.7,
            pounce_recovery_speed_multiplier: 0.3,
            pounce_recovery_time: 0.8,
            pounce_jump_over_pitch: curve(vec![(-13.0, 4.5), (13.0, 4.5)]),
            pounce_forward_over_pitch: curve(vec![(-13.0, 15.0), (13.0, 15.0)]),
            grapple_overall_tolerance: 0.8,
            grapple_bottom_tolerance: 1.7,
            grapple_speed_multiplier: 1.175,
            disguise_cooldown: 1.0,
            disguise_transition: 2.0,
            reveal_transition: 0.8,
            disguise_speed_limit: 4.2,
            regen_activate_countdown: 90.0,
            normal_regen: RegenSettings {
                passive_cap: 50.0,
                passive_per_second: 1.0,
                near_armed_bonus: 1.0,
                near_unarmed_bonus: 0.5,
                max_per_second: 2.0,
                damage_conversion: 0.25,
            },
            alone_regen: RegenSettings {
                passive_cap: 100.0,
                passive_per_second: 5.0,
                near_armed_bonus: 2.0,
                near_unarmed_bonus: 1.0,
                max_per_second: 10.0,
                damage_conversion: 0.25,
            },
            revealed_decay: 3.0,
            hunting_decay: 5.0,
            idle_decay: 1.0,
            idle_decay_threshold: 25.0,
            last_standing_decay_cap: 0.1,
            human_detection_distance: 7.5,
            hexed_kill_essence_gain: 15.0,
            hexed_kill_hume_gain: 150.0,
            disguised_damage_scale: 0.75,
            round_start_disguised_damage_scale: 0.5,
            unit_named_roles: vec![4, 11, 12, 13, 18, 19, 20],
        }
    }

    fn me() -> Me {
        Me {
            conn: 1,
            player_id: 1,
            position: [0.0, 0.0, 0.0],
            camera: Camera {
                position: [0.0, 0.628, 0.0],
                yaw: 0.0,
                pitch: 0.0,
            },
            grounded: true,
            yaw: 0.0,
            recent: crate::geometry::Bounds::point([0.0, 0.0, 0.0]),
            health: 2500.0,
            hume_shield: 800.0,
            max_health: 2500.0,
        }
    }

    static W: std::sync::LazyLock<crate::waypoints::Waypoints> =
        std::sync::LazyLock::new(crate::waypoints::Waypoints::default);

    fn ctx(now: f64) -> Context<'static> {
        Context {
            waypoints: &W,
            collisions: None,
            now,
            simulation_now: now,
        }
    }

    #[test]
    fn essence_decays_while_revealed_and_regens_while_disguised() {
        let p = params();
        let mut s = Scp953::spawn(0.0, p.reveal_index);
        s.init_unlocks(&p);
        s.essence = 50.0;
        let mut out = Vec::new();
        s.update(&p, &ctx(1.0), &me(), &[], 100.0, 1.0, &mut out);
        assert!(
            (s.essence - 47.0).abs() < 1e-4,
            "revealed decay: {}",
            s.essence
        );
        // Disguised past the regen countdown: passive regen to the cap. A second
        // alive SCP keeps the normal (not alone) regeneration settings in play.
        s.disguise = 0;
        s.transition_end = 0.0;
        let scp = Target953 {
            conn: 9,
            player_id: 9,
            team: 0,
            fpc: true,
            alive: true,
            position: [30.0, 0.0, 0.0],
            yaw: 0.0,
            radius: 0.36,
            height: 1.8,
            hitbox_hit: false,
            recent: crate::geometry::Bounds::point([30.0, 0.0, 0.0]),
            hexed: false,
            armed: false,
        };
        s.update(&p, &ctx(2.0), &me(), &[scp], 100.0, 1.0, &mut out);
        assert!(
            (s.essence - 48.0).abs() < 1e-4,
            "passive regen: {}",
            s.essence
        );
    }

    #[test]
    fn fox_hunt_hexes_on_transition_end() {
        let p = params();
        let mut s = Scp953::spawn(0.0, p.reveal_index);
        s.init_unlocks(&p);
        let mut out = Vec::new();
        s.on_fox_hunt(&p, 2.0, &mut out);
        assert!(s.hunt_target);
        let targets = vec![Target953 {
            conn: 2,
            player_id: 2,
            team: 4,
            fpc: true,
            alive: true,
            position: [3.0, 0.0, 0.0],
            yaw: 0.0,
            radius: 0.36,
            height: 1.8,
            hitbox_hit: false,
            recent: crate::geometry::Bounds::point([3.0, 0.0, 0.0]),
            hexed: false,
            armed: false,
        }];
        s.update(&p, &ctx(2.5), &me(), &targets, 0.0, 0.5, &mut out);
        assert!(out.iter().all(|a| !matches!(
            a,
            Action::EnableEffect {
                effect: Effect::Hexed,
                ..
            }
        )));
        s.update(&p, &ctx(3.0), &me(), &targets, 0.0, 0.5, &mut out);
        assert!(out.iter().any(|a| matches!(
            a,
            Action::EnableEffect {
                effect: Effect::Hexed,
                duration,
                ..
            } if *duration == 12.0
        )));
    }

    #[test]
    fn grapple_decision_applies_kill_after_delay() {
        let p = params();
        let mut s = Scp953::spawn(0.0, p.reveal_index);
        s.init_unlocks(&p);
        s.pounce_state = pounce_state::LAND_GRAPPLE;
        s.grapple = Some(GrappleState {
            victim: 2,
            serial: 7,
            decision: grapple_decision::NOT_DECIDED,
            elapsed: 0.0,
            apply_delay: 0.0,
            dropped: Vec::new(),
            victim_role: 1,
            victim_team: 4,
            victim_nickname: String::new(),
            victim_unit: 0,
            fate_sent: fate::DRAGGED_ALIVE,
            ragdoll_serial: 0,
        });
        let mut out = Vec::new();
        s.server_process_decision(&p, grapple_decision::KILL, 1.0, &mut out);
        assert!((s.essence - 40.0).abs() < 1e-4);
        assert!(
            out.iter()
                .any(|a| matches!(a, Action::HumeGain(v) if *v == 400.0))
        );
        s.update(&p, &ctx(2.0), &me(), &[], 0.0, 1.4, &mut out);
        assert!(s.grapple.is_some(), "still applying");
        s.update(&p, &ctx(2.6), &me(), &[], 0.0, 0.2, &mut out);
        // The session consumes the grapple only after the actual ragdoll is available.
        let damage = out.iter().position(|a| matches!(
            a, Action::Damage { target: 2, damage_type, .. } if *damage_type == scp953_damage::GRAPPLED
        )).unwrap();
        let fate = out
            .iter()
            .position(|a| {
                matches!(
                    a,
                    Action::FateChanged {
                        serial: 7,
                        fate: fate::ABANDONED,
                        victim: 2
                    }
                )
            })
            .unwrap();
        assert!(damage < fate);
    }

    #[test]
    fn disguise_change_checks_essence_and_cooldown() {
        let p = params();
        let mut s = Scp953::spawn(0.0, p.reveal_index);
        s.init_unlocks(&p);
        assert_eq!(
            s.can_change_disguise(&p, 0, 0.0, true),
            Err(disguise_error::NOT_ENOUGH_ESSENCE)
        );
        s.essence = 10.0;
        assert!(s.can_change_disguise(&p, 0, 2.0, true).is_ok());
        assert_eq!(disguise_error::ALREADY_ACTIVE, 5);
    }
}
