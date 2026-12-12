//! SCP-079 (`Scp079Role` and its subroutines): the camera network, auxiliary power, experience
//! tiers, the facility abilities (doors, locks, lockdown, blackouts, elevators, Tesla, ping),
//! the breach scanner and the rewards. The role has no first person body: the client renders
//! through the current camera, and every ability is a `SubroutineMessage`.
//!
//! This module holds the per-player state and the pure rules; `session/scp079.rs` runs its
//! [`Action`]s against the facility systems (`Doors`, `Elevators`, `TeslaGates`, lights).
//! All serialized settings come from the role prefab (`roles.json`); nothing is guessed.

pub mod cameras;
pub mod recontainer;

use std::collections::{HashMap, VecDeque};

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};
use rand::Rng;
use sl_net::ConnectionId;

use crate::fpc::write_player_id;
use crate::geometry::{Vec3, sqr_distance};
use crate::roles::{role, team};
use crate::spawnpoints::{HumanRoleData, base_role};
use crate::subroutines::AbilityCooldown;
use crate::waypoints::RelativePosition;
use crate::zones::zone;

pub use cameras::{Camera, Cameras};

pub const ROLE: i8 = role::SCP_079;

/// `Scp079HudTranslation` members used on the wire (the full enum is in the audit).
pub mod hud {
    /// No error (`Scp079CurrentCameraSync` uses Zoom as the "none" value).
    pub const NONE: u8 = 0;
    pub const NOT_ENOUGH_AUX: u8 = 6;
    pub const INVALID_CAMERA: u8 = 9;
    pub const SIGNAL_LOST: u8 = 36;
    pub const EXP_GAIN_ADMIN_COMMAND: u8 = 45;
    pub const EXP_GAIN_TERMINATION_ASSIST: u8 = 46;
    pub const EXP_GAIN_TERMINATION_DIRECT: u8 = 47;
    pub const EXP_GAIN_TERMINATION_WITNESS: u8 = 48;
    pub const EXP_GAIN_BLOCKING_HUMAN: u8 = 49;
    pub const EXP_GAIN_TEAMMATE_PROTECTION: u8 = 50;
    pub const EXP_GAIN_HID_STOPPED: u8 = 51;
}

/// `Scp079CurrentCameraSync` constants.
const COST_PER_METER: f32 = 0.16;
const COST_PER_FLOOR: i32 = 5;
const COST_PER_ZONE: i32 = 10;
const COST_PER_SKIPPED_ZONE: i32 = 20;
/// `FloorHeight`.
const FLOOR_HEIGHT: f32 = 60.0;
/// `ZoneQueue`: Surface, Entrance, HeavyContainment, LightContainment.
const ZONE_QUEUE: [i32; 4] = [
    zone::SURFACE,
    zone::ENTRANCE,
    zone::HEAVY_CONTAINMENT,
    zone::LIGHT_CONTAINMENT,
];

/// `Scp079RewardManager.MarkDuration`.
const MARK_DURATION: f64 = 12.0;
/// `HumanBlockingRewards`: cooldown 5, reward 5, min dot 0.5, distance cutoff 400 (squared).
const BLOCKING_COOLDOWN: f64 = 5.0;
const BLOCKING_REWARD: i32 = 5;
/// `TeammateProtectionRewards`: cooldown 10, rewards by attacker count.
const PROTECTION_COOLDOWN: f64 = 10.0;
const PROTECTION_REWARDS: [i32; 6] = [0, 10, 15, 25, 40, 60];
const PROTECTION_MIN_DAMAGE: f32 = 100.0;
const PROTECTION_TOLERANCE: f64 = 6.0;
/// `HidStoppedReward`.
const HID_REWARD: i32 = 50;
const HID_MIN_READINESS: f32 = 0.75;
/// `HidStoppedReward.TimeTolerance`: any MicroHID damage blocks the reward for 10 s.
pub const HID_DAMAGE_COOLDOWN: f64 = 10.0;
const HID_TEAMMATE_SQR: f32 = 600.0;

/// `TeammateProtectionRewards.TrackedTeammate`: an FPC SCP's recent attackers.
#[derive(Clone, Debug, Default)]
pub struct TrackedTeammate {
    /// Attacker net id -> the time its damage window ends.
    attackers: HashMap<u32, f64>,
    last_damage: f64,
    damage: f32,
}

impl TrackedTeammate {
    /// `OnDamaged`: an attacker handler (not SCP-018 or an explosion) extends the window.
    pub fn on_damaged(&mut self, attacker: u32, amount: f32, now: f64) {
        if now > self.last_damage {
            self.damage = 0.0;
        }
        self.damage += amount;
        self.last_damage = now + PROTECTION_TOLERANCE;
        self.attackers.insert(attacker, self.last_damage);
    }

    /// `GetAttackersNonAlloc`: the attackers still inside the window when ≥100 damage was
    /// received; clears the tracker.
    pub fn take_attackers(&mut self, now: f64) -> Vec<u32> {
        if now > self.last_damage || self.damage < PROTECTION_MIN_DAMAGE {
            return Vec::new();
        }
        let out: Vec<u32> = self
            .attackers
            .iter()
            .filter(|(_, t)| **t >= now)
            .map(|(&id, _)| id)
            .take(5)
            .collect();
        self.attackers.clear();
        self.damage = 0.0;
        out
    }
}

/// `TeammateProtectionRewards.CheckBlock`: a 079 door interaction with a 079 lock closed the
/// door between tracked SCP teammates and their attackers. `door_z` maps a world position to
/// the door's local z (`transform.InverseTransformPoint`); a teammate and an attacker on
/// opposite sides count once per attacker. Returns the experience gained.
pub fn protection_reward(
    teammates: &mut [(Vec3, TrackedTeammate)],
    attacker_positions: &HashMap<u32, Vec3>,
    door_z: impl Fn(Vec3) -> f32,
    last_grant: &mut f64,
    now: f64,
) -> i32 {
    if *last_grant > now {
        return 0;
    }
    let mut separated = 0usize;
    for (teammate_pos, teammate) in teammates.iter_mut() {
        let attackers = teammate.take_attackers(now);
        if attackers.is_empty() {
            continue;
        }
        let teammate_side = door_z(*teammate_pos) > 0.0;
        for attacker in attackers {
            if let Some(&pos) = attacker_positions.get(&attacker)
                && (door_z(pos) > 0.0) != teammate_side
            {
                separated += 1;
            }
        }
    }
    let reward = PROTECTION_REWARDS[separated.min(PROTECTION_REWARDS.len() - 1)];
    if reward > 0 {
        *last_grant = now + PROTECTION_COOLDOWN;
    }
    reward
}

/// `HidStoppedReward.TryGrant`: a Micro-HID wound down (or its holder died) at ≥75% charge
/// with an SCP teammate within √600 m, in a room a 079 interacted with. `available` is the
/// once-per-life flag; `micro_damage_cooldown` blocks the reward for 10 s after HID damage.
#[allow(clippy::too_many_arguments)]
pub fn hid_stopped_reward(
    s: &mut Scp079,
    p: &Params,
    human_position: Vec3,
    human_room: Option<usize>,
    readiness: f32,
    scp_teammates: &[Vec3],
    available: &mut bool,
    micro_damage_cooldown: f64,
    now: f64,
) -> bool {
    if !*available || now < micro_damage_cooldown || readiness < HID_MIN_READINESS {
        return false;
    }
    let Some(room) = human_room else {
        return false;
    };
    if !scp_teammates
        .iter()
        .any(|pos| sqr_distance(*pos, human_position) < HID_TEAMMATE_SQR)
    {
        return false;
    }
    if !s.room_marked(room, now) {
        return false;
    }
    *available = false;
    s.grant_exp(p, HID_REWARD, hud::EXP_GAIN_HID_STOPPED, role::NONE);
    true
}

/// `Scp079PingAbility` processor ranges (`IPingProcessor.Range`), in index order:
/// Generator, Projectile, MicroHid, Human, Elevator, Door, Default.
pub const PING_RANGES: [f32; 7] = [90.0, 60.0, 60.0, 60.0, 60.0, 60.0, 60.0];

/// `Scp079ScannerSequence` constants.
const SCAN_COUNTDOWN: f64 = 20.0;
const SCAN_ADD_ZONE_PENALTY: f64 = 4.0;
const SCAN_TIME: f64 = 3.2;
/// `Scp079ScannerSequence.ScannedEffectDuration`. The serialized
/// `Scp079ScannerTracker._scannedEffectDuration` is not what the sequence uses.
const SCANNED_EFFECT_DURATION: f32 = 7.5;
/// `Scp079ScannerTrackedPlayer.EnemyProxSqr`.
const SCANNER_ENEMY_PROX_SQR: f32 = 22500.0;

/// `Scp079CurrentCameraSync.ClientSwitchState`.
pub mod switch_state {
    pub const NONE: u8 = 0;
    pub const SWITCHING_ROOM: u8 = 1;
    pub const SWITCHING_ZONE: u8 = 2;
}

/// The subroutine sync indices (index in `AllSubroutines` + 1) and serialized settings of the
/// SCP-079 role prefab.
#[derive(Clone, Debug)]
pub struct Params {
    pub tier: u8,
    pub aux: u8,
    pub rewards: u8,
    pub lost_signal: u8,
    pub rotation: u8,
    pub camera: u8,
    pub map: u8,
    pub scanner_menu: u8,
    pub scanner_team_filter: u8,
    pub scanner_zones: u8,
    pub scanner: u8,
    pub ping: u8,
    pub speaker: u8,
    pub blackout_room: u8,
    pub blackout_zone: u8,
    pub lockdown: u8,
    pub lock_release: u8,
    pub door_state: u8,
    pub door_lock: u8,
    pub elevator: u8,
    pub tesla: u8,

    /// `Scp079TierManager._levelupThresholds` (relative).
    pub levelup_thresholds: Vec<i32>,
    /// `Scp079AuxManager._maxPerTier` / `_regenerationPerTier`.
    pub aux_max: Vec<f32>,
    pub aux_regen: Vec<f32>,
    /// `Scp079LostSignalHandler._ghostlightLockoutDuration`.
    pub ghostlight_lockout: f32,

    /// `Scp079DoorStateChanger._defaultCost` and `_doorCostsheet`.
    pub door_default_cost: i32,
    pub door_costsheet: Vec<(u16, i32)>,
    /// `Scp079DoorLockChanger`.
    pub lock_min_tier: i32,
    pub lock_open_cost: i32,
    pub lock_cost_max_percent: f32,
    pub lock_cost_rounding: i32,
    pub lock_cooldown_baseline: f32,
    pub lock_cooldown_per_time: f32,
    pub lock_cost_per_sec: f32,
    pub lock_cost_pow: f32,
    /// `Scp079DoorLockChanger._baseLockCostDrain` (15.0; 0 in 14.2.9 data).
    pub lock_base_drain: f32,
    /// `Scp079LockdownRoomAbility`.
    pub lockdown_min_tier: i32,
    pub lockdown_regen: Vec<f32>,
    pub lockdown_duration: f32,
    pub lockdown_cooldown: f32,
    pub lockdown_cost: i32,
    pub lockdown_min_state: f32,
    /// `Scp079BlackoutRoomAbility`.
    pub blackout_capacity: Vec<i32>,
    pub blackout_duration: f32,
    pub blackout_cooldown: f32,
    pub blackout_cost: i32,
    pub blackout_surface_cost: i32,
    /// `Scp079BlackoutZoneAbility`.
    pub zone_blackout_cost: i32,
    pub zone_blackout_duration: f32,
    pub zone_blackout_cooldown: f32,
    pub zone_blackout_min_tier: i32,
    pub zone_blackout_zones: Vec<i32>,
    /// `Scp079ElevatorStateChanger._cost`, `Scp079TeslaAbility`.
    pub elevator_cost: i32,
    pub tesla_cost: i32,
    pub tesla_cooldown: f32,
    /// `Scp079PingAbility`.
    pub ping_cost: i32,
    pub ping_instant_cooldown: f32,
    pub ping_group_cooldown: f32,
    pub ping_group_size: usize,
    /// `Scp079SpeakerAbility._regenMultiplier`.
    pub speaker_regen_multiplier: f32,
    /// `Scp079ScannerMenuToggler._minimalTierIndex`, `Scp079ScannerTeamFilterSelector
    /// ._availableFilters`, `Scp079ScannerTracker` settings.
    pub scanner_min_tier: i32,
    pub scanner_teams: Vec<i32>,
    pub scanner_sequence_time: f32,
    pub scanner_max_camping: f32,
    pub scanner_baseline_radius: f32,
    pub scanner_additive_radius: f32,
}

impl Params {
    /// Reads the role prefab's subroutine list and settings (`roles.json`).
    pub fn from_roles(roles: &[HumanRoleData]) -> Option<Self> {
        let data = base_role(roles, ROLE as i32)?;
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
        let int = |v: &serde_json::Value| v.as_i64().map(|i| i as i32);
        let floats = |v: &serde_json::Value| -> Option<Vec<f32>> {
            v.as_array()?.iter().map(float).collect::<Option<Vec<_>>>()
        };
        let ints = |v: &serde_json::Value| -> Option<Vec<i32>> {
            v.as_array()?.iter().map(int).collect::<Option<Vec<_>>>()
        };
        let tier = fields(".Scp079TierManager")?;
        let aux = fields(".Scp079AuxManager")?;
        let lost = fields(".Scp079LostSignalHandler")?;
        let door = fields(".Scp079DoorStateChanger")?;
        let lock = fields(".Scp079DoorLockChanger")?;
        let lockdown = fields(".Scp079LockdownRoomAbility")?;
        let blackout = fields(".Scp079BlackoutRoomAbility")?;
        let zone_blackout = fields(".Scp079BlackoutZoneAbility")?;
        let elevator = fields(".Scp079ElevatorStateChanger")?;
        let tesla = fields(".Scp079TeslaAbility")?;
        let ping = fields(".Scp079PingAbility")?;
        let speaker = fields(".Scp079SpeakerAbility")?;
        let scanner_menu = fields(".Scp079ScannerMenuToggler")?;
        let scanner_teams = fields(".Scp079ScannerTeamFilterSelector")?;
        let scanner = fields(".Scp079ScannerTracker")?;
        let costsheet = door["_doorCostsheet"]
            .as_array()?
            .iter()
            .filter_map(|c| Some((u16::try_from(c["Perm"].as_i64()?).ok()?, int(&c["Cost"])?)))
            .collect();
        Some(Self {
            tier: index(".Scp079TierManager")?,
            aux: index(".Scp079AuxManager")?,
            rewards: index(".Scp079RewardManager")?,
            lost_signal: index(".Scp079LostSignalHandler")?,
            rotation: index(".Scp079CameraRotationSync")?,
            camera: index(".Scp079CurrentCameraSync")?,
            map: index(".Scp079MapToggler")?,
            scanner_menu: index(".Scp079ScannerMenuToggler")?,
            scanner_team_filter: index(".Scp079ScannerTeamFilterSelector")?,
            scanner_zones: index(".Scp079ScannerZoneSelector")?,
            scanner: index(".Scp079ScannerTracker")?,
            ping: index(".Scp079PingAbility")?,
            speaker: index(".Scp079SpeakerAbility")?,
            blackout_room: index(".Scp079BlackoutRoomAbility")?,
            blackout_zone: index(".Scp079BlackoutZoneAbility")?,
            lockdown: index(".Scp079LockdownRoomAbility")?,
            lock_release: index(".Scp079DoorLockReleaser")?,
            door_state: index(".Scp079DoorStateChanger")?,
            door_lock: index(".Scp079DoorLockChanger")?,
            elevator: index(".Scp079ElevatorStateChanger")?,
            tesla: index(".Scp079TeslaAbility")?,
            levelup_thresholds: ints(&tier["_levelupThresholds"])?,
            aux_max: floats(&aux["_maxPerTier"])?,
            aux_regen: floats(&aux["_regenerationPerTier"])?,
            ghostlight_lockout: float(&lost["_ghostlightLockoutDuration"])?,
            door_default_cost: int(&door["_defaultCost"])?,
            door_costsheet: costsheet,
            lock_min_tier: int(&lock["_minTierIndex"])?,
            lock_open_cost: int(&lock["<LockOpenDoorCost>k__BackingField"])?,
            lock_cost_max_percent: float(&lock["_costMaxAuxPercent"])?,
            lock_cost_rounding: int(&lock["_costRounding"])?,
            lock_cooldown_baseline: float(&lock["_cooldownBaseline"])?,
            lock_cooldown_per_time: float(&lock["_cooldownPerTimeLocked"])?,
            lock_cost_per_sec: float(&lock["_lockCostPerSec"])?,
            lock_cost_pow: float(&lock["_lockCostPow"])?,
            lock_base_drain: float(&lock["_baseLockCostDrain"]).unwrap_or(0.0),
            lockdown_min_tier: int(&lockdown["_minimalTierIndex"])?,
            lockdown_regen: floats(&lockdown["_regenerationPerTier"])?,
            lockdown_duration: float(&lockdown["_lockdownDuration"])?,
            lockdown_cooldown: float(&lockdown["_cooldown"])?,
            lockdown_cost: int(&lockdown["_cost"])?,
            lockdown_min_state: float(&lockdown["_minStateToClose"])?,
            blackout_capacity: ints(&blackout["_capacityPerTier"])?,
            blackout_duration: float(&blackout["_blackoutDuration"])?,
            blackout_cooldown: float(&blackout["_cooldown"])?,
            blackout_cost: int(&blackout["_cost"])?,
            blackout_surface_cost: int(&blackout["_surfaceCost"])?,
            zone_blackout_cost: int(&zone_blackout["_cost"])?,
            zone_blackout_duration: float(&zone_blackout["_duration"])?,
            zone_blackout_cooldown: float(&zone_blackout["_cooldown"])?,
            zone_blackout_min_tier: int(&zone_blackout["_minTierIndex"])?,
            zone_blackout_zones: ints(&zone_blackout["_availableZones"])?,
            elevator_cost: int(&elevator["_cost"])?,
            tesla_cost: int(&tesla["_cost"])?,
            tesla_cooldown: float(&tesla["_cooldown"])?,
            ping_cost: int(&ping["_cost"])?,
            ping_instant_cooldown: float(&ping["_instantCooldown"])?,
            ping_group_cooldown: float(&ping["_groupCooldown"])?,
            ping_group_size: int(&ping["_groupSize"])? as usize,
            speaker_regen_multiplier: float(&speaker["_regenMultiplier"])?,
            scanner_min_tier: int(&scanner_menu["_minimalTierIndex"])?,
            scanner_teams: ints(&scanner_teams["_availableFilters"])?,
            scanner_sequence_time: float(&scanner["_sequenceTime"])?,
            scanner_max_camping: float(&scanner["_maxCampingTime"])?,
            scanner_baseline_radius: float(&scanner["_areaBaselineRadius"])?,
            scanner_additive_radius: float(&scanner["_areaAdditiveRadius"])?,
        })
    }

    /// `Scp079TierManager.Awake`: the absolute thresholds are the prefix sums.
    pub fn absolute_thresholds(&self) -> Vec<i32> {
        let mut total = 0;
        self.levelup_thresholds
            .iter()
            .map(|t| {
                total += t;
                total
            })
            .collect()
    }

    fn aux_max(&self, tier: usize) -> f32 {
        self.aux_max[tier.min(self.aux_max.len() - 1)]
    }

    fn aux_regen(&self, tier: usize) -> f32 {
        self.aux_regen[tier.min(self.aux_regen.len() - 1)]
    }

    fn blackout_capacity(&self, tier: usize) -> i32 {
        self.blackout_capacity
            .get(tier.min(self.blackout_capacity.len() - 1))
            .copied()
            .unwrap_or(0)
    }

    /// `Scp079DoorStateChanger.GetCostForDoor`: the default, raised by every cost sheet entry
    /// whose permission flags the door requires; closing the door locked by 079 adds the
    /// lock-cost difference at the given tier's maximum aux.
    pub fn door_cost(&self, required: u16, closing_locked: bool, max_aux: f32) -> i32 {
        let mut cost = self.door_default_cost;
        for (perm, entry) in &self.door_costsheet {
            if required & perm == *perm {
                cost = cost.max(*entry);
            }
        }
        if closing_locked {
            cost += self.lock_closed_cost(max_aux) - self.lock_open_cost;
        }
        cost
    }

    /// `Scp079DoorLockChanger.LockClosedDoorCost`: `MaxAux * percent` truncated, then the
    /// remainder of the rounding added (the game's quirk, not a round-up). `max_aux` is the
    /// current tier's maximum.
    pub fn lock_closed_cost(&self, max_aux: f32) -> i32 {
        let value = (max_aux * self.lock_cost_max_percent) as i32;
        if self.lock_cost_rounding > 0 {
            value + value % self.lock_cost_rounding
        } else {
            value
        }
    }
}

/// `DoorAction` for the shared door validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DoorAction {
    Opened,
    Closed,
    Locked,
    Unlocked,
}

/// What the shared door validation reads about a door (`Scp079DoorAbility.ValidateAction`).
#[derive(Clone, Copy, Debug)]
pub struct DoorView {
    pub locks: u16,
    pub open: bool,
    pub destroyed: bool,
    pub checkpoint: bool,
    /// `INonInteractableDoor.IgnoreLockdowns` (the door is invisible to 079).
    pub ignore_lockdowns: bool,
    /// Whether the door belongs to the camera's room (`CheckVisibility`).
    pub visible: bool,
}

/// `DoorLockUtils.GetMode` bits.
const FULL_LOCK: u16 = crate::doors::lock::ADMIN_COMMAND
    | crate::doors::lock::DECONT_LOCKDOWN
    | crate::doors::lock::SPECIAL_DOOR_FEATURE
    | crate::doors::lock::NO_POWER
    | crate::doors::lock::LOCKDOWN_2176;
const SCP_OVERRIDE: u16 = crate::doors::lock::REGULAR_079 | crate::doors::lock::LOCKDOWN_079;

/// `Scp079DoorAbility.ValidateAction` (the camera-room visibility is `DoorView.visible`).
pub fn validate_door(action: DoorAction, door: DoorView) -> bool {
    use crate::doors::lock;
    if !door.visible || door.ignore_lockdowns {
        return false;
    }
    if door.locks & (lock::WARHEAD | lock::ISOLATION) != 0 {
        return false;
    }
    if door.destroyed {
        return false;
    }
    if door.locks & SCP_OVERRIDE != 0 {
        return true;
    }
    let full_lock = door.locks & FULL_LOCK != 0;
    let can_open_only = door.locks & (lock::WARHEAD | lock::DECONT_EVACUATE) != 0;
    let can_close_only = door.locks & lock::ISOLATION != 0;
    let (can_open, can_close) = if full_lock {
        (false, false)
    } else if can_open_only {
        (true, false)
    } else if can_close_only {
        (false, true)
    } else {
        (true, true)
    };
    match action {
        DoorAction::Opened => can_open,
        DoorAction::Closed => can_close,
        DoorAction::Locked => !full_lock && !door.checkpoint,
        DoorAction::Unlocked => true,
    }
}

/// `Scp079CurrentCameraSync.GetSwitchCost`.
pub fn switch_cost(
    from: Vec3,
    from_zone: i32,
    from_coords: [i32; 3],
    to: Vec3,
    to_zone: i32,
    to_coords: [i32; 3],
) -> i32 {
    let same_floor = (from[1] - to[1]).abs() < FLOOR_HEIGHT;
    let horizontal = (((from[0] - to[0]).powi(2) + (from[2] - to[2]).powi(2)).sqrt()
        * COST_PER_METER)
        .ceil() as i32;
    let base = if same_floor {
        horizontal
    } else {
        COST_PER_FLOOR
    };
    if from_zone == to_zone {
        let adjacent: i32 = (0..3).map(|i| (from_coords[i] - to_coords[i]).pow(2)).sum();
        if adjacent <= 1 {
            if same_floor { 0 } else { base }
        } else if same_floor {
            base
        } else {
            base + horizontal
        }
    } else {
        let index = |z: i32| ZONE_QUEUE.iter().position(|&q| q == z).unwrap_or(0) as i32;
        let skipped = (index(from_zone) - index(to_zone)).abs() - 1;
        base + COST_PER_ZONE + COST_PER_SKIPPED_ZONE * skipped.max(0)
    }
}

/// Who a subroutine RPC goes to.
#[derive(Clone, Debug, PartialEq)]
pub enum Recipients {
    /// `NetworkServer.SendToReady`.
    All,
    Only(Vec<ConnectionId>),
    /// The owner and the spectators watching it (`Scp079AuxManager.SyncValues`).
    OwnerAndSpectators,
    /// Every spectator (`Scp079CurrentCameraSync`'s switch echo, the map sync).
    Spectators,
    /// Everyone but the owner (`Scp079MapToggler`'s close).
    EveryoneButOwner,
    /// `Scp079PingAbility.ServerCheckReceiver`: SCPs near the point (FPC ones by the
    /// processor's range), spectators always.
    Ping {
        position: Vec3,
        processor: u8,
    },
}

/// What the session does for SCP-079. The facility effects go through the existing systems.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Rpc {
        index: u8,
        payload: Vec<u8>,
        to: Recipients,
    },
    /// `DoorVariant.ServerInteract(hub, 0)` with 079's All permissions.
    DoorInteract { door: u32 },
    /// `DoorVariant.ServerChangeLock`.
    DoorLock { door: u32, reason: u16, state: bool },
    /// `NetworkTargetState` (the lockdown closes doors before locking them).
    DoorSetOpen { door: u32, open: bool },
    /// `ElevatorChamber.ServerSetDestination(NextLevel, allowQueueing: false)`.
    ElevatorSend { group: i32 },
    /// `TeslaGate.RpcInstantBurst` through the gate state machine.
    TeslaBurst,
    /// `RoomLightController.ServerFlickerLights` of the camera's room controller.
    BlackoutRoom { seconds: f32 },
    /// Every controller of a zone.
    BlackoutZone { zone: i32, seconds: f32 },
    /// `Scp079RewardManager.MarkRoom(s)`.
    MarkRooms { rooms: Vec<usize> },
    /// `playerEffectsController.EnableEffect<Scanned>`.
    ScanEffect { target: ConnectionId, duration: f32 },
    /// The camera changed: refresh the Tesla idle position and the speaker playback.
    CameraChanged,
}

/// A queued experience notification (`Scp079TierManager.ExpQueuedNotification`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ExpGain {
    amount: u16,
    reason: u8,
    subject: i8,
}

/// `Scp079ScannerSequence.ScanSequenceStep`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanStep {
    Init,
    CountingDown,
    FindTarget,
    FailedCooldown,
    UpdateTarget,
}

/// `Scp079ScannerSequence.TrackerMessage`.
mod tracker_message {
    pub const NONE: u8 = 0;
    pub const DISABLED: u8 = 1;
    pub const TIME_SYNC: u8 = 2;
    pub const NO_RESULTS: u8 = 3;
    pub const SUCCESSFUL: u8 = 4;
}

/// One tracked human (`Scp079ScannerTrackedPlayer`).
#[derive(Clone, Debug)]
struct TrackedPlayer {
    conn: ConnectionId,
    center: Vec3,
    reset_at: f64,
    camping: bool,
    last_zone: i32,
}

/// The breach scanner state of one SCP-079.
#[derive(Clone, Debug)]
struct Scanner {
    menu_open: bool,
    zones: [bool; 6],
    teams: Vec<bool>,
    tracked: Vec<Option<TrackedPlayer>>,
    step: ScanStep,
    next_scan: f64,
    scan_complete: f64,
    prev_zones: usize,
    was_enabled: bool,
    detected: Option<usize>,
    /// The teams/zones captured when the countdown ended.
    scan_teams: Vec<i32>,
    scan_zones: Vec<i32>,
    last_refreshed: usize,
}

impl Scanner {
    fn new(team_count: usize) -> Self {
        Self {
            menu_open: false,
            zones: [false; 6],
            teams: vec![true; team_count],
            tracked: Vec::new(),
            step: ScanStep::Init,
            next_scan: 0.0,
            scan_complete: 0.0,
            prev_zones: 0,
            was_enabled: false,
            detected: None,
            scan_teams: Vec::new(),
            scan_zones: Vec::new(),
            last_refreshed: 0,
        }
    }

    fn selected_zones(&self) -> usize {
        self.zones.iter().filter(|z| **z).count()
    }
}

/// The server-side state of one SCP-079 (`Scp079Role` + its subroutines).
#[derive(Clone, Debug)]
pub struct Scp079 {
    /// `Scp079CurrentCameraSync._lastCam`'s SyncId.
    pub camera: u16,
    /// `Scp079TierManager.TotalExp` / `_accessTier`.
    total_exp: i32,
    tier: usize,
    exp_queue: VecDeque<ExpGain>,
    exp_dirty: bool,
    /// `Scp079AuxManager._aux` and the last floored value sent.
    aux: f32,
    aux_sent: u16,
    /// `Scp079LostSignalHandler._recoveryTime`.
    recovery_time: f64,
    /// `Scp079DoorLockChanger`: the locked door, when the lock started, the cooldown.
    pub locked_door: Option<u32>,
    lock_time: f64,
    lock_cooldown: AbilityCooldown,
    /// `Scp079LockdownRoomAbility`: `_nextUseTime`, the room and its doors.
    lockdown_next_use: f64,
    pub lockdown_room: Option<usize>,
    lockdown_doors: Vec<u32>,
    /// `Scp079BlackoutRoomAbility._blackoutCooldowns` by light controller net id.
    pub blackout_cooldowns: HashMap<u32, f64>,
    /// `Scp079BlackoutZoneAbility`.
    zone_blackout_cooldown: AbilityCooldown,
    zone_blackout_sync: i32,
    /// `Scp079TeslaAbility._nextUseTime`.
    tesla_next_use: f64,
    /// `Scp079PingAbility` rate limiter.
    ping_last: Option<f64>,
    ping_window: VecDeque<f64>,
    /// `Scp079MapToggler.SyncState` and `Scp079MapGui.SyncVars`.
    pub map_open: bool,
    map_sync: Vec3,
    /// `Scp079SpeakerAbility._syncUsing`.
    speaker_using: bool,
    /// `Scp079RewardManager._markedRooms`.
    marked_rooms: HashMap<usize, f64>,
    scanner: Scanner,
}

impl Scp079 {
    /// `SpawnObject` of every subroutine: full tier-0 aux, no exp, the default camera.
    pub fn spawn(p: &Params, default_camera: u16) -> Self {
        Self {
            camera: default_camera,
            total_exp: 0,
            tier: 0,
            exp_queue: VecDeque::new(),
            exp_dirty: true,
            aux: p.aux_max(0),
            aux_sent: u16::MAX,
            recovery_time: 0.0,
            locked_door: None,
            lock_time: 0.0,
            lock_cooldown: AbilityCooldown::default(),
            lockdown_next_use: 0.0,
            lockdown_room: None,
            lockdown_doors: Vec::new(),
            blackout_cooldowns: HashMap::new(),
            zone_blackout_cooldown: AbilityCooldown::default(),
            zone_blackout_sync: zone::NONE,
            tesla_next_use: 0.0,
            ping_last: None,
            ping_window: VecDeque::new(),
            map_open: false,
            map_sync: [0.0; 3],
            speaker_using: false,
            marked_rooms: HashMap::new(),
            scanner: Scanner::new(p.scanner_teams.len()),
        }
    }

    pub fn tier(&self) -> usize {
        self.tier
    }

    pub fn total_exp(&self) -> i32 {
        self.total_exp
    }

    pub fn aux(&self) -> f32 {
        self.aux
    }

    pub fn aux_floored(&self) -> i32 {
        self.aux.floor() as i32
    }

    pub fn max_aux(&self, p: &Params) -> f32 {
        p.aux_max(self.tier)
    }

    pub fn lost(&self, now: f64) -> bool {
        self.recovery_time > now
    }

    pub fn map_open(&self) -> bool {
        self.map_open
    }

    /// `Scp079TierManager.ServerGrantExperience`.
    pub fn grant_exp(&mut self, p: &Params, amount: i32, reason: u8, subject: i8) {
        if amount <= 0 {
            return;
        }
        self.exp_queue.push_back(ExpGain {
            amount: amount.clamp(0, 65535) as u16,
            reason,
            subject,
        });
        self.set_total_exp(p, self.total_exp + amount);
    }

    /// `Scp079TierManager.TotalExp` setter (also the `setexperience` command).
    pub fn set_total_exp(&mut self, p: &Params, value: i32) {
        self.total_exp = value;
        let thresholds = p.absolute_thresholds();
        let tier = thresholds.iter().take_while(|&&t| value >= t).count();
        if tier != self.tier {
            self.tier = tier;
        }
        self.exp_dirty = true;
    }

    /// `Scp079AuxManager.CurrentAux` setter.
    fn set_aux(&mut self, p: &Params, value: f32) {
        self.aux = value.clamp(0.0, self.max_aux(p));
    }

    /// `Scp079RewardManager.MarkRoom(s)`.
    pub fn mark_rooms(&mut self, rooms: &[usize], now: f64) {
        for &room in rooms {
            self.marked_rooms.insert(room, now);
        }
    }

    /// `Scp079RewardManager.CheckForRoomInteractions`.
    pub fn room_marked(&self, room: usize, now: f64) -> bool {
        self.marked_rooms
            .get(&room)
            .is_some_and(|&t| now - t <= MARK_DURATION)
    }

    /// `TerminationRewards.TryGetBaseReward`: the base experience by the victim's team.
    pub fn termination_base_reward(victim_role: i8, victim_team: i32) -> Option<i32> {
        match victim_team as u8 {
            team::CHAOS_INSURGENCY => Some(50),
            team::CLASS_D => Some(30),
            team::SCIENTISTS => Some(40),
            team::OTHER_ALIVE => Some(50),
            team::FOUNDATION_FORCES => Some(if victim_role == role::FACILITY_GUARD {
                30
            } else {
                50
            }),
            team::FLAMINGOS => Some(15),
            _ => None,
        }
    }

    /// `TerminationRewards.GainReward`: a first person player died. `tesla` marks the Tesla
    /// translation (the only direct-termination handler), `attacker_team` the attacker's team
    /// (`None` for handlers without one), `self_kill` the attacker being the victim.
    #[allow(clippy::too_many_arguments)]
    pub fn termination_reward(
        &mut self,
        p: &Params,
        victim_role: i8,
        victim_team: i32,
        victim_room: Option<usize>,
        camera_room: Option<usize>,
        tesla: bool,
        attacker_team: Option<i32>,
        self_kill: bool,
        now: f64,
    ) -> Vec<Action> {
        if !crate::roles::is_fpc(victim_role) {
            return Vec::new();
        }
        let Some(base) = Self::termination_base_reward(victim_role, victim_team) else {
            return Vec::new();
        };
        let marked = victim_room.is_some_and(|room| self.room_marked(room, now));
        let witnessed = victim_room.is_some() && victim_room == camera_room;
        // EvaluateGainReason.
        let (reason, amount) = if tesla {
            if !marked {
                return Vec::new();
            }
            (hud::EXP_GAIN_TERMINATION_DIRECT, base * 2)
        } else {
            let assist = match attacker_team {
                Some(team) => team == team::SCPS as i32 || self_kill,
                None => true,
            };
            if !assist {
                return Vec::new();
            }
            if marked {
                (hud::EXP_GAIN_TERMINATION_ASSIST, base)
            } else if witnessed {
                (hud::EXP_GAIN_TERMINATION_WITNESS, base / 2)
            } else {
                return Vec::new();
            }
        };
        self.grant_exp(p, amount, reason, victim_role);
        Vec::new()
    }

    /// `Scp079LostSignalHandler.ServerLoseSignal`.
    pub fn lose_signal(&mut self, p: &Params, now: f64) -> Action {
        self.recovery_time = now
            + f64::from(if self.lost(now) {
                0.0
            } else {
                p.ghostlight_lockout
            });
        let mut w = NetworkWriter::new();
        w.write_f64(self.recovery_time);
        Action::Rpc {
            index: p.lost_signal,
            payload: w.into_bytes(),
            to: Recipients::All,
        }
    }

    /// The RPCs a newly ready client needs (`OnPlayerAdded` of the subroutines).
    pub fn initial_rpcs(&self, p: &Params) -> Vec<Action> {
        let mut out = Vec::new();
        let mut w = NetworkWriter::new();
        w.write_u8(switch_state::NONE)
            .write_u16(self.camera)
            .write_u8(hud::NONE);
        out.push(Action::Rpc {
            index: p.camera,
            payload: w.into_bytes(),
            to: Recipients::All,
        });
        out.push(self.tier_rpc(p, Recipients::All));
        let mut w = NetworkWriter::new();
        w.write_u16(self.aux.floor().min(65535.0) as u16);
        out.push(Action::Rpc {
            index: p.aux,
            payload: w.into_bytes(),
            to: Recipients::OwnerAndSpectators,
        });
        let mut w = NetworkWriter::new();
        w.write_f64(self.recovery_time);
        out.push(Action::Rpc {
            index: p.lost_signal,
            payload: w.into_bytes(),
            to: Recipients::All,
        });
        out.push(self.lock_rpc(p));
        let mut w = NetworkWriter::new();
        w.write_f64(self.lockdown_next_use)
            .write_bool(self.lockdown_room.is_some());
        out.push(Action::Rpc {
            index: p.lockdown,
            payload: w.into_bytes(),
            to: Recipients::All,
        });
        out.push(self.blackout_room_rpc(p, None));
        let mut w = NetworkWriter::new();
        w.write_u8(self.zone_blackout_sync as u8);
        self.zone_blackout_cooldown.write(&mut w);
        out.push(Action::Rpc {
            index: p.blackout_zone,
            payload: w.into_bytes(),
            to: Recipients::All,
        });
        let mut w = NetworkWriter::new();
        w.write_f64(self.tesla_next_use);
        out.push(Action::Rpc {
            index: p.tesla,
            payload: w.into_bytes(),
            to: Recipients::All,
        });
        let mut w = NetworkWriter::new();
        w.write_bool(self.map_open);
        if self.map_open {
            for v in self.map_sync {
                w.write_f32(v);
            }
        }
        out.push(Action::Rpc {
            index: p.map,
            payload: w.into_bytes(),
            to: Recipients::All,
        });
        let mut w = NetworkWriter::new();
        w.write_bool(self.scanner.menu_open);
        out.push(Action::Rpc {
            index: p.scanner_menu,
            payload: w.into_bytes(),
            to: Recipients::All,
        });
        out.push(Action::Rpc {
            index: p.scanner_zones,
            payload: bool_array(&self.scanner.zones),
            to: Recipients::All,
        });
        out.push(Action::Rpc {
            index: p.scanner_team_filter,
            payload: bool_array(&self.scanner.teams),
            to: Recipients::All,
        });
        let mut w = NetworkWriter::new();
        w.write_bool(self.speaker_using);
        out.push(Action::Rpc {
            index: p.speaker,
            payload: w.into_bytes(),
            to: Recipients::All,
        });
        out
    }

    fn tier_rpc(&self, p: &Params, to: Recipients) -> Action {
        let mut w = NetworkWriter::new();
        w.write_u16(self.total_exp.clamp(0, 65535) as u16);
        for gain in &self.exp_queue {
            w.write_u16(gain.amount)
                .write_u8(gain.reason)
                .write_i8(gain.subject);
        }
        Action::Rpc {
            index: p.tier,
            payload: w.into_bytes(),
            to,
        }
    }

    fn lock_rpc(&self, p: &Params) -> Action {
        let mut w = NetworkWriter::new();
        self.lock_cooldown.write(&mut w);
        match self.locked_door {
            Some(door) => {
                w.write_u32(door).write_u8(0);
            }
            None => {
                w.write_u32(0).write_u8(0);
            }
        }
        Action::Rpc {
            index: p.door_lock,
            payload: w.into_bytes(),
            to: Recipients::All,
        }
    }

    fn blackout_room_rpc(&self, p: &Params, successful: Option<u32>) -> Action {
        let mut w = NetworkWriter::new();
        match successful {
            Some(controller) => w.write_u32(controller).write_u8(0),
            None => w.write_u32(0).write_u8(0),
        };
        let mut entries: Vec<(u32, f64)> = self
            .blackout_cooldowns
            .iter()
            .map(|(&id, &t)| (id, t))
            .collect();
        entries.sort_unstable_by_key(|(id, _)| *id);
        w.write_u8(entries.len() as u8);
        for (id, t) in entries {
            w.write_u32(id).write_f64(t);
        }
        Action::Rpc {
            index: p.blackout_room,
            payload: w.into_bytes(),
            to: Recipients::All,
        }
    }

    /// `Scp079LockdownRoomAbility.RemainingLockdownDuration`.
    pub fn lockdown_remaining(&self, p: &Params, now: f64) -> f32 {
        (self.lockdown_next_use - f64::from(p.lockdown_cooldown) - now).max(0.0) as f32
    }

    /// `Scp079LockdownRoomAbility.RemainingCooldown`.
    pub fn lockdown_cooldown_remaining(&self, now: f64) -> f32 {
        (self.lockdown_next_use - now).max(0.0) as f32
    }

    /// `IScp079AuxRegenModifier.AuxRegenMultiplier` of every ability, multiplied.
    fn regen_multiplier(&self, p: &Params, now: f64, speaking: bool) -> f32 {
        let mut m = 1.0;
        if self.locked_door.is_some() {
            m *= 0.0;
        }
        if self.lockdown_remaining(p, now) > 0.0 {
            let index = self.tier.min(p.lockdown_regen.len() - 1);
            m *= p.lockdown_regen[index];
        }
        if speaking {
            m *= p.speaker_regen_multiplier;
        }
        m /= (1u32 << self.scanner.selected_zones()) as f32;
        m
    }

    /// The per-frame update of the subroutines (`Update` of the aux manager, the lock changer,
    /// the lockdown, the speaker ability and the tier manager's dirty flush).
    pub fn update(&mut self, p: &Params, ctx: &UpdateContext) -> Vec<Action> {
        let now = ctx.now;
        let dt = ctx.dt;
        let mut out = Vec::new();
        // Scp079LostSignalHandler.Update: aux is forced to zero while lost.
        if self.lost(now) {
            self.set_aux(p, 0.0);
            // Scp079DoorLockChanger: the lost signal releases the lock.
            if self.locked_door.is_some() {
                out.extend(self.server_unlock(p, now));
            }
        }
        // Scp079DoorLockChanger.Update: the closed locked door drains aux.
        if self.locked_door.is_some()
            && let Some(view) = &ctx.locked_door
        {
            if view.open {
                self.lock_time = now;
            } else {
                let closed = (now - self.lock_time) as f32;
                let drain =
                    ((closed * p.lock_cost_per_sec).powf(p.lock_cost_pow) + p.lock_base_drain) * dt;
                self.set_aux(p, self.aux - drain);
            }
            let valid = validate_door(DoorAction::Locked, view.view_in(ctx.camera_room));
            if self.aux <= 0.0 || !valid {
                out.extend(self.server_unlock(p, now));
            }
        }
        // Scp079LockdownRoomAbility.Update: lock the room's doors as they close, end on time.
        if self.lockdown_room.is_some() {
            if self.lockdown_remaining(p, now) <= 0.0 {
                out.extend(self.cancel_lockdown(p, now));
            } else {
                for door in ctx.lockdown_doors {
                    if self.lockdown_doors.contains(&door.net_id) {
                        continue;
                    }
                    let view = door.view.view_in(ctx.camera_room);
                    if !validate_door(DoorAction::Closed, view)
                        || !validate_door(DoorAction::Locked, view)
                    {
                        continue;
                    }
                    if door.view.open && door.exact_state >= p.lockdown_min_state {
                        continue;
                    }
                    out.push(Action::DoorSetOpen {
                        door: door.net_id,
                        open: false,
                    });
                    out.push(Action::DoorLock {
                        door: door.net_id,
                        reason: crate::doors::lock::LOCKDOWN_079,
                        state: true,
                    });
                    if self.locked_door == Some(door.net_id) {
                        out.extend(self.server_unlock(p, now));
                    }
                    out.push(Action::MarkRooms {
                        rooms: door.view.rooms.clone(),
                    });
                    self.mark_rooms(&door.view.rooms, now);
                    self.lockdown_doors.push(door.net_id);
                }
            }
        }
        // Scp079AuxManager.Regenerate.
        let regen = p.aux_regen(self.tier) * self.regen_multiplier(p, now, ctx.speaking);
        if !self.lost(now) {
            self.set_aux(p, self.aux + dt * regen);
        }
        // Scp079SpeakerAbility.Update: the using flag is synced on change.
        let using = ctx.speaking && !self.lost(now);
        if using != self.speaker_using {
            self.speaker_using = using;
            let mut w = NetworkWriter::new();
            w.write_bool(using);
            out.push(Action::Rpc {
                index: p.speaker,
                payload: w.into_bytes(),
                to: Recipients::All,
            });
        }
        // Scp079AuxManager.SyncValues: only when the floored value changed.
        let floored = self.aux.floor().min(65535.0) as u16;
        if floored != self.aux_sent {
            self.aux_sent = floored;
            let mut w = NetworkWriter::new();
            w.write_u16(floored);
            out.push(Action::Rpc {
                index: p.aux,
                payload: w.into_bytes(),
                to: Recipients::OwnerAndSpectators,
            });
        }
        // Scp079TierManager.Update.
        if self.exp_dirty {
            self.exp_dirty = false;
            out.push(self.tier_rpc(p, Recipients::All));
            self.exp_queue.clear();
        }
        out.extend(self.update_scanner(p, ctx));
        out
    }

    /// `Scp079DoorLockChanger.ServerUnlock`.
    fn server_unlock(&mut self, p: &Params, now: f64) -> Vec<Action> {
        let Some(door) = self.locked_door.take() else {
            return Vec::new();
        };
        let closed = (now - self.lock_time).max(0.0) as f32;
        self.lock_cooldown.trigger(
            f64::from(p.lock_cooldown_baseline + closed * p.lock_cooldown_per_time),
            now,
        );
        vec![
            Action::DoorLock {
                door,
                reason: crate::doors::lock::REGULAR_079,
                state: false,
            },
            self.lock_rpc(p),
        ]
    }

    /// `Scp079LockdownRoomAbility.ServerCancelLockdown`.
    fn cancel_lockdown(&mut self, p: &Params, now: f64) -> Vec<Action> {
        self.lockdown_room = None;
        self.lockdown_next_use = now + f64::from(p.lockdown_cooldown);
        let mut out: Vec<Action> = self
            .lockdown_doors
            .drain(..)
            .map(|door| Action::DoorLock {
                door,
                reason: crate::doors::lock::LOCKDOWN_079,
                state: false,
            })
            .collect();
        let mut w = NetworkWriter::new();
        w.write_f64(self.lockdown_next_use).write_bool(false);
        out.push(Action::Rpc {
            index: p.lockdown,
            payload: w.into_bytes(),
            to: Recipients::All,
        });
        out
    }

    /// `ResetObject`: release the locks (the session applies the door actions).
    pub fn reset(&mut self, p: &Params, now: f64) -> Vec<Action> {
        let mut out = self.server_unlock(p, now);
        if self.lockdown_room.is_some() {
            out.extend(self.cancel_lockdown(p, now));
        }
        out
    }

    /// `Scp079LockClosedDoorCost` at the current tier.
    pub fn lock_closed_cost(&self, p: &Params) -> i32 {
        p.lock_closed_cost(self.max_aux(p))
    }

    /// `HumanBlockingRewards.ProcessBlockage`: a 079 door interaction closed a door with an
    /// SCP moving toward it and a human ahead of that SCP within 20 m. The session supplies
    /// the players in the door's rooms: (team, position, move direction).
    pub fn blocking_reward(
        &mut self,
        p: &Params,
        door_position: Vec3,
        players: &[(i32, Vec3, Vec3)],
        last_block: &mut f64,
        now: f64,
    ) -> bool {
        if now - *last_block < BLOCKING_COOLDOWN {
            return false;
        }
        let normalize_y = |v: Vec3| crate::geometry::normalized([v[0], 0.0, v[2]]);
        let scps = players.iter().filter(|(t, _, _)| *t == team::SCPS as i32);
        let humans: Vec<_> = players
            .iter()
            .filter(|(t, _, _)| crate::roles::is_human_team(*t))
            .collect();
        if humans.is_empty() {
            return false;
        }
        for (_, scp_pos, scp_dir) in scps {
            let dir = normalize_y(*scp_dir);
            let to_door = normalize_y(crate::geometry::sub(door_position, *scp_pos));
            if crate::geometry::dot(dir, to_door) < 0.5 {
                continue;
            }
            for (_, human_pos, _) in &humans {
                let to_human = crate::geometry::sub(*human_pos, *scp_pos);
                if sqr_distance(*human_pos, *scp_pos) > 400.0 {
                    continue;
                }
                if crate::geometry::dot(dir, normalize_y(to_human)) >= 0.5 {
                    self.grant_exp(p, BLOCKING_REWARD, hud::EXP_GAIN_BLOCKING_HUMAN, role::NONE);
                    *last_block = now;
                    return true;
                }
            }
        }
        false
    }

    /// `Scp079CurrentCameraSync.ServerProcessCmd`: a camera switch request.
    #[allow(clippy::too_many_arguments)]
    pub fn cmd_camera(
        &mut self,
        p: &Params,
        cameras: &Cameras,
        room_of: impl Fn(u16) -> (Option<usize>, i32, [i32; 3]),
        target: u16,
        state: u8,
        now: f64,
        spectators: Vec<ConnectionId>,
    ) -> Vec<Action> {
        let mut out = Vec::new();
        if state != switch_state::NONE {
            // The client's switching animation: echoed to spectators only.
            let mut w = NetworkWriter::new();
            w.write_u8(state).write_u16(target);
            out.push(Action::Rpc {
                index: p.camera,
                payload: w.into_bytes(),
                to: Recipients::Only(spectators),
            });
            return out;
        }
        let error = if cameras.any_camera(target).is_none() {
            hud::INVALID_CAMERA
        } else if self.lost(now) {
            hud::SIGNAL_LOST
        } else {
            let (_, from_zone, from_coords) = room_of(self.camera);
            let (_, to_zone, to_coords) = room_of(target);
            let from = cameras.position_of(self.camera).unwrap_or([0.0; 3]);
            let to = cameras.position_of(target).unwrap_or([0.0; 3]);
            let cost = switch_cost(from, from_zone, from_coords, to, to_zone, to_coords);
            if cost as f32 > self.aux {
                hud::NOT_ENOUGH_AUX
            } else {
                self.set_aux(p, self.aux - cost as f32);
                if target != self.camera {
                    self.camera = target;
                    out.push(Action::CameraChanged);
                }
                hud::NONE
            }
        };
        let mut w = NetworkWriter::new();
        w.write_u8(switch_state::NONE)
            .write_u16(self.camera)
            .write_u8(error);
        out.push(Action::Rpc {
            index: p.camera,
            payload: w.into_bytes(),
            to: Recipients::All,
        });
        out
    }

    /// `Scp079CameraRotationSync.ServerProcessCmd`: the axes of the current camera.
    pub fn cmd_rotation(
        &mut self,
        p: &Params,
        cameras: &mut Cameras,
        payload: &[u8],
        now: f64,
    ) -> Result<Vec<Action>, ReadError> {
        let mut r = NetworkReader::new(payload);
        let id = r.read_u16()?;
        if id != self.camera || self.lost(now) {
            return Ok(Vec::new());
        }
        let Some(camera) = cameras.camera_mut(id) else {
            return Ok(Vec::new());
        };
        camera.apply_axes(&mut r)?;
        let mut w = NetworkWriter::new();
        w.write_u16(id);
        camera.write_axes(&mut w);
        Ok(vec![Action::Rpc {
            index: p.rotation,
            payload: w.into_bytes(),
            to: Recipients::All,
        }])
    }

    /// `Scp079DoorStateChanger.ServerProcessCmd`: open or close the highlighted door. The
    /// session runs `ServerInteract` when this returns the action; `door_toggled` pays once
    /// the state actually changed. `interactable` is the door's `AllowInteracting` class
    /// check (only BasicDoor subclasses accept the interaction).
    pub fn cmd_door_state(
        &mut self,
        door: u32,
        view: DoorView,
        required_permissions: u16,
        interactable: bool,
        p: &Params,
        now: f64,
    ) -> Vec<Action> {
        if self.lost(now) || !interactable {
            return Vec::new();
        }
        let action = if view.open {
            DoorAction::Closed
        } else {
            DoorAction::Opened
        };
        if !validate_door(action, view) {
            return Vec::new();
        }
        let closing_locked = self.locked_door == Some(door) && action == DoorAction::Closed;
        let cost = p.door_cost(required_permissions, closing_locked, self.max_aux(p));
        if cost as f32 > self.aux {
            return Vec::new();
        }
        vec![Action::DoorInteract { door }]
    }

    /// After `DoorInteract` changed the door's state: pay the cost, mark the rooms, confirm.
    pub fn door_toggled(
        &mut self,
        p: &Params,
        door: u32,
        rooms: &[usize],
        required_permissions: u16,
        now_open: bool,
        now: f64,
    ) -> Vec<Action> {
        let closing_locked = self.locked_door == Some(door) && !now_open;
        let cost = p.door_cost(required_permissions, closing_locked, self.max_aux(p));
        self.set_aux(p, self.aux - cost as f32);
        self.mark_rooms(rooms, now);
        vec![
            Action::MarkRooms {
                rooms: rooms.to_vec(),
            },
            Action::Rpc {
                index: p.door_state,
                payload: Vec::new(),
                to: Recipients::All,
            },
        ]
    }

    /// `Scp079DoorLockChanger.ServerProcessCmd`: lock or unlock the highlighted door.
    pub fn cmd_door_lock(
        &mut self,
        p: &Params,
        door: u32,
        view: DoorView,
        locked_down: bool,
        now: f64,
    ) -> Vec<Action> {
        if self.tier < p.lock_min_tier.max(0) as usize {
            return Vec::new();
        }
        let unlocking = view.locks & crate::doors::lock::REGULAR_079 != 0;
        if unlocking {
            if self.locked_door != Some(door) {
                return Vec::new();
            }
            return self.server_unlock(p, now);
        }
        if self.lost(now)
            || self.locked_door.is_some()
            || locked_down
            || !self.lock_cooldown.is_ready(now)
            || !validate_door(DoorAction::Locked, view)
        {
            return Vec::new();
        }
        let cost = if view.open {
            p.lock_open_cost
        } else {
            self.lock_closed_cost(p)
        };
        if cost as f32 > self.aux {
            return Vec::new();
        }
        self.lock_time = now;
        self.locked_door = Some(door);
        self.set_aux(p, self.aux - cost as f32);
        vec![
            Action::DoorLock {
                door,
                reason: crate::doors::lock::REGULAR_079,
                state: true,
            },
            self.lock_rpc(p),
        ]
    }

    /// `Scp079DoorLockReleaser.ServerProcessCmd`.
    pub fn cmd_lock_release(&mut self, p: &Params, now: f64) -> Vec<Action> {
        self.server_unlock(p, now)
    }

    /// `Scp079LockdownRoomAbility.ServerProcessCmd`.
    pub fn cmd_lockdown(
        &mut self,
        p: &Params,
        room: usize,
        doors: &[DoorState],
        camera_room: Option<usize>,
        now: f64,
    ) -> Vec<Action> {
        let any_valid = doors.iter().any(|d| {
            let view = d.view.view_in(camera_room);
            validate_door(DoorAction::Closed, view) && validate_door(DoorAction::Locked, view)
        });
        if self.tier < p.lockdown_min_tier.max(0) as usize
            || !any_valid
            || self.lockdown_cooldown_remaining(now) > 0.0
            || (self.aux_floored() < p.lockdown_cost)
            || self.lost(now)
        {
            // The native handler still sends the RPC (the client plays the end sound).
            let mut w = NetworkWriter::new();
            w.write_f64(self.lockdown_next_use)
                .write_bool(self.lockdown_room.is_some());
            return vec![Action::Rpc {
                index: p.lockdown,
                payload: w.into_bytes(),
                to: Recipients::All,
            }];
        }
        self.set_aux(p, self.aux - p.lockdown_cost as f32);
        self.lockdown_next_use = now + f64::from(p.lockdown_duration + p.lockdown_cooldown);
        self.lockdown_room = Some(room);
        self.lockdown_doors.clear();
        let mut w = NetworkWriter::new();
        w.write_f64(self.lockdown_next_use).write_bool(true);
        vec![Action::Rpc {
            index: p.lockdown,
            payload: w.into_bytes(),
            to: Recipients::All,
        }]
    }

    /// `Scp079BlackoutRoomAbility.ServerProcessCmd`. The session resolves the room's light
    /// controller (within 50 m of the camera) and whether its lights are on.
    pub fn cmd_blackout_room(
        &mut self,
        p: &Params,
        controller: Option<(u32, bool)>,
        camera_zone: i32,
        now: f64,
    ) -> Vec<Action> {
        let cost = if camera_zone == zone::SURFACE {
            p.blackout_surface_cost
        } else {
            p.blackout_cost
        };
        let capacity = p.blackout_capacity(self.tier);
        let on_cooldown = self
            .blackout_cooldowns
            .values()
            .filter(|&&t| t >= now)
            .count() as i32;
        let ready = controller.is_some_and(|(id, lights_on)| {
            lights_on
                && self.blackout_cooldowns.get(&id).is_none_or(|&t| t < now)
                && on_cooldown < capacity
                && self.aux_floored() >= cost
        }) && !self.lost(now);
        if !ready {
            return vec![self.blackout_room_rpc(p, None)];
        }
        let (id, _) = controller.expect("ready implies a controller");
        self.set_aux(p, self.aux - cost as f32);
        self.blackout_cooldowns
            .insert(id, now + f64::from(p.blackout_cooldown));
        vec![
            Action::BlackoutRoom {
                seconds: p.blackout_duration,
            },
            self.blackout_room_rpc(p, Some(id)),
        ]
    }

    /// `Scp079BlackoutZoneAbility.ServerProcessCmd`.
    pub fn cmd_blackout_zone(&mut self, p: &Params, zone_requested: i32, now: f64) -> Vec<Action> {
        if self.lost(now)
            || self.tier < p.zone_blackout_min_tier.max(0) as usize
            || !p.zone_blackout_zones.contains(&zone_requested)
            || !self.zone_blackout_cooldown.is_ready(now)
            || self.aux_floored() < p.zone_blackout_cost
        {
            return Vec::new();
        }
        self.zone_blackout_sync = zone_requested;
        self.zone_blackout_cooldown
            .trigger(f64::from(p.zone_blackout_cooldown), now);
        self.set_aux(p, self.aux - p.zone_blackout_cost as f32);
        let mut w = NetworkWriter::new();
        w.write_u8(zone_requested as u8);
        self.zone_blackout_cooldown.write(&mut w);
        vec![
            Action::BlackoutZone {
                zone: zone_requested,
                seconds: p.zone_blackout_duration,
            },
            Action::Rpc {
                index: p.blackout_zone,
                payload: w.into_bytes(),
                to: Recipients::All,
            },
        ]
    }

    /// `Scp079ElevatorStateChanger.ServerProcessCmd`: the session validates the chamber and
    /// the camera-room door, then calls this to pay and confirm.
    pub fn cmd_elevator(
        &mut self,
        p: &Params,
        group: i32,
        rooms: &[usize],
        owner: ConnectionId,
        now: f64,
    ) -> Vec<Action> {
        if self.aux < p.elevator_cost as f32 || self.lost(now) {
            return Vec::new();
        }
        self.set_aux(p, self.aux - p.elevator_cost as f32);
        self.mark_rooms(rooms, now);
        vec![
            Action::ElevatorSend { group },
            Action::MarkRooms {
                rooms: rooms.to_vec(),
            },
            Action::Rpc {
                index: p.elevator,
                payload: Vec::new(),
                to: Recipients::Only(vec![owner]),
            },
        ]
    }

    /// `Scp079TeslaAbility.ServerProcessCmd`: the session found the gate in the camera's cell.
    pub fn cmd_tesla(
        &mut self,
        p: &Params,
        room: Option<usize>,
        owner: ConnectionId,
        now: f64,
    ) -> Vec<Action> {
        if self.lost(now) || self.aux < p.tesla_cost as f32 || self.tesla_next_use >= now {
            return Vec::new();
        }
        if let Some(room) = room {
            self.mark_rooms(&[room], now);
        }
        self.set_aux(p, self.aux - p.tesla_cost as f32);
        self.tesla_next_use = now + f64::from(p.tesla_cooldown);
        let mut w = NetworkWriter::new();
        w.write_f64(self.tesla_next_use);
        vec![
            Action::TeslaBurst,
            Action::Rpc {
                index: p.tesla,
                payload: w.into_bytes(),
                to: Recipients::Only(vec![owner]),
            },
        ]
    }

    /// `Scp079PingAbility.ServerProcessCmd`.
    pub fn cmd_ping(
        &mut self,
        p: &Params,
        payload: &[u8],
        waypoints: &crate::waypoints::Waypoints,
        now: f64,
    ) -> Result<Vec<Action>, ReadError> {
        let mut r = NetworkReader::new(payload);
        let processor = r.read_u8()?;
        let position = RelativePosition::read(&mut r)?;
        let normal = [r.read_f32()?, r.read_f32()?, r.read_f32()?];
        if processor as usize >= PING_RANGES.len() || !normal.iter().all(|v| v.is_finite()) {
            return Ok(Vec::new());
        }
        // RateLimiter: the instant cooldown and the sliding window.
        if self
            .ping_last
            .is_some_and(|t| now - t < f64::from(p.ping_instant_cooldown))
        {
            return Ok(Vec::new());
        }
        while self
            .ping_window
            .front()
            .is_some_and(|&t| now - t >= f64::from(p.ping_group_cooldown))
        {
            self.ping_window.pop_front();
        }
        if self.ping_window.len() >= p.ping_group_size {
            return Ok(Vec::new());
        }
        if self.aux < p.ping_cost as f32 || self.lost(now) {
            return Ok(Vec::new());
        }
        let world = waypoints.world(&position);
        self.set_aux(p, self.aux - p.ping_cost as f32);
        self.ping_last = Some(now);
        self.ping_window.push_back(now);
        let mut w = NetworkWriter::new();
        w.write_u8(processor);
        position.write(&mut w);
        for v in normal {
            w.write_f32(v);
        }
        Ok(vec![Action::Rpc {
            index: p.ping,
            payload: w.into_bytes(),
            to: Recipients::Ping {
                position: world,
                processor,
            },
        }])
    }

    /// `Scp079MapToggler.ServerProcessCmd`: open/close, or the pan/zoom sync while open.
    pub fn cmd_map(&mut self, p: &Params, payload: &[u8]) -> Result<Vec<Action>, ReadError> {
        let mut out = Vec::new();
        if payload.is_empty() {
            self.map_open = false;
            let mut w = NetworkWriter::new();
            w.write_bool(false);
            out.push(Action::Rpc {
                index: p.map,
                payload: w.into_bytes(),
                to: Recipients::EveryoneButOwner,
            });
            return Ok(out);
        }
        let mut r = NetworkReader::new(payload);
        // The base toggler writes a bool; the map toggler overrides it with a Vector3 while
        // open. A single byte is the bool form, 12 bytes the pan/zoom sync.
        if payload.len() == 1 {
            self.map_open = r.read_bool()?;
            let mut w = NetworkWriter::new();
            w.write_bool(self.map_open);
            out.push(Action::Rpc {
                index: p.map,
                payload: w.into_bytes(),
                to: Recipients::All,
            });
            return Ok(out);
        }
        let sync = [r.read_f32()?, r.read_f32()?, r.read_f32()?];
        if !sync.iter().all(|v| v.is_finite()) {
            return Err(ReadError::InvalidData("non-finite map sync"));
        }
        self.map_open = true;
        self.map_sync = sync;
        let mut w = NetworkWriter::new();
        w.write_bool(true);
        for v in sync {
            w.write_f32(v);
        }
        out.push(Action::Rpc {
            index: p.map,
            payload: w.into_bytes(),
            to: Recipients::Spectators,
        });
        Ok(out)
    }

    /// `Scp079ScannerMenuToggler.ServerProcessCmd`.
    pub fn cmd_scanner_menu(&mut self, p: &Params, open: bool) -> Vec<Action> {
        self.scanner.menu_open = open;
        let mut w = NetworkWriter::new();
        w.write_bool(open);
        vec![Action::Rpc {
            index: p.scanner_menu,
            payload: w.into_bytes(),
            to: Recipients::All,
        }]
    }

    /// `Scp079ScannerZoneSelector.ServerProcessCmd`.
    pub fn cmd_scanner_zones(
        &mut self,
        p: &Params,
        payload: &[u8],
    ) -> Result<Vec<Action>, ReadError> {
        let mut r = NetworkReader::new(payload);
        read_bool_array(&mut r, &mut self.scanner.zones)?;
        Ok(vec![Action::Rpc {
            index: p.scanner_zones,
            payload: bool_array(&self.scanner.zones),
            to: Recipients::All,
        }])
    }

    /// `Scp079ScannerTeamFilterSelector.ServerProcessCmd`.
    pub fn cmd_scanner_teams(
        &mut self,
        p: &Params,
        payload: &[u8],
    ) -> Result<Vec<Action>, ReadError> {
        let mut r = NetworkReader::new(payload);
        read_bool_array(&mut r, &mut self.scanner.teams)?;
        Ok(vec![Action::Rpc {
            index: p.scanner_team_filter,
            payload: bool_array(&self.scanner.teams),
            to: Recipients::All,
        }])
    }

    /// `Scp079ScannerTracker` + `Scp079ScannerSequence`: one tracked player refreshed per
    /// frame, then the sequence step.
    fn update_scanner(&mut self, p: &Params, ctx: &UpdateContext) -> Vec<Action> {
        let now = ctx.now;
        let scanner = &mut self.scanner;
        // Keep the tracked list in sync with the humans in the round.
        scanner.tracked.retain(|t| {
            t.as_ref()
                .is_some_and(|t| ctx.humans.iter().any(|h| h.conn == t.conn))
        });
        for human in ctx.humans {
            if !scanner
                .tracked
                .iter()
                .any(|t| t.as_ref().is_some_and(|t| t.conn == human.conn))
            {
                scanner.tracked.push(Some(TrackedPlayer {
                    conn: human.conn,
                    center: human.position,
                    reset_at: now,
                    camping: false,
                    last_zone: human.zone,
                }));
            }
        }
        // One refresh per frame (the native tracker round-robins the array).
        if !scanner.tracked.is_empty() {
            let count = scanner.tracked.len();
            for _ in 0..count {
                scanner.last_refreshed = (scanner.last_refreshed + 1) % count;
                if let Some(tracked) = scanner.tracked[scanner.last_refreshed].as_mut()
                    && let Some(human) = ctx.humans.iter().find(|h| h.conn == tracked.conn)
                {
                    tracked.last_zone = human.zone;
                    let enemies = ctx
                        .humans
                        .iter()
                        .filter(|h| {
                            h.conn != human.conn
                                && crate::roles::is_enemy(h.team, human.team)
                                && sqr_distance(h.position, human.position) < SCANNER_ENEMY_PROX_SQR
                        })
                        .count()
                        .max(1) as f32;
                    let radius = p.scanner_baseline_radius + p.scanner_additive_radius / enemies;
                    if sqr_distance(human.position, tracked.center) > radius * radius {
                        tracked.center = human.position;
                        tracked.reset_at = now;
                        tracked.camping = false;
                    }
                    tracked.camping = now - tracked.reset_at > f64::from(p.scanner_max_camping);
                    break;
                }
            }
        }
        let possible = self.tier >= p.scanner_min_tier.max(0) as usize
            && scanner.selected_zones() > 0
            && scanner.teams.iter().any(|&t| t);
        let mut message = tracker_message::NONE;
        let mut payload = Vec::new();
        match scanner.step {
            ScanStep::Init => {
                if !possible {
                    if scanner.was_enabled {
                        scanner.was_enabled = false;
                        message = tracker_message::DISABLED;
                    }
                } else {
                    scanner.next_scan = now + f64::from(p.scanner_sequence_time);
                    scanner.prev_zones = scanner.selected_zones();
                    scanner.was_enabled = true;
                    scanner.step = ScanStep::CountingDown;
                    message = tracker_message::TIME_SYNC;
                    let mut w = NetworkWriter::new();
                    w.write_f64(scanner.next_scan);
                    payload = w.into_bytes();
                }
            }
            ScanStep::CountingDown => {
                if !possible {
                    scanner.step = ScanStep::Init;
                } else if now >= scanner.next_scan {
                    scanner.scan_teams = p
                        .scanner_teams
                        .iter()
                        .zip(&scanner.teams)
                        .filter(|(_, on)| **on)
                        .map(|(&team, _)| team)
                        .collect();
                    scanner.scan_zones = (0..6)
                        .filter(|&i| scanner.zones[i])
                        .map(|i| i as i32)
                        .collect();
                    scanner.step = ScanStep::FindTarget;
                } else {
                    let selected = scanner.selected_zones();
                    if selected > scanner.prev_zones {
                        scanner.next_scan =
                            (now + SCAN_COUNTDOWN).min(scanner.next_scan + SCAN_ADD_ZONE_PENALTY);
                        message = tracker_message::TIME_SYNC;
                        let mut w = NetworkWriter::new();
                        w.write_f64(scanner.next_scan);
                        payload = w.into_bytes();
                    }
                    scanner.prev_zones = selected;
                }
            }
            ScanStep::FindTarget => {
                scanner.scan_complete = now + SCAN_TIME;
                let candidates: Vec<usize> = scanner
                    .tracked
                    .iter()
                    .enumerate()
                    .filter_map(|(i, t)| {
                        let t = t.as_ref()?;
                        let human = ctx.humans.iter().find(|h| h.conn == t.conn)?;
                        (t.camping
                            && scanner.scan_zones.contains(&t.last_zone)
                            && scanner.scan_teams.contains(&human.team))
                        .then_some(i)
                    })
                    .collect();
                if candidates.is_empty() {
                    scanner.step = ScanStep::FailedCooldown;
                } else {
                    let pick = candidates[rand::thread_rng().gen_range(0..candidates.len())];
                    scanner.detected = Some(pick);
                    scanner.step = ScanStep::UpdateTarget;
                    if let Some(tracked) = scanner.tracked[pick].as_ref() {
                        return vec![Action::ScanEffect {
                            target: tracked.conn,
                            duration: SCANNED_EFFECT_DURATION,
                        }];
                    }
                }
            }
            ScanStep::FailedCooldown => {
                if now >= scanner.scan_complete {
                    scanner.step = ScanStep::Init;
                    message = tracker_message::NO_RESULTS;
                    payload = vec![if possible { SCAN_COUNTDOWN as u8 } else { 0 }];
                }
            }
            ScanStep::UpdateTarget => {
                let valid = scanner
                    .detected
                    .and_then(|i| scanner.tracked.get(i))
                    .and_then(|t| t.as_ref())
                    .is_some_and(|t| t.last_zone != zone::OTHER);
                if !valid {
                    scanner.step = ScanStep::FindTarget;
                } else if now >= scanner.scan_complete {
                    scanner.step = ScanStep::Init;
                    message = tracker_message::SUCCESSFUL;
                    let tracked = scanner
                        .detected
                        .and_then(|i| scanner.tracked.get(i))
                        .and_then(|t| t.as_ref())
                        .expect("valid detected player");
                    let human = ctx
                        .humans
                        .iter()
                        .find(|h| h.conn == tracked.conn)
                        .expect("tracked human");
                    let center = (ctx.room_center)(human.position);
                    let target = [center[0], human.position[1], center[2]];
                    let mut w = NetworkWriter::new();
                    write_player_id(&mut w, (ctx.player_of)(tracked.conn));
                    w.write_u8(SCAN_COUNTDOWN as u8);
                    (ctx.relative)(target).write(&mut w);
                    payload = w.into_bytes();
                }
            }
        }
        if message == tracker_message::NONE {
            return Vec::new();
        }
        vec![Action::Rpc {
            index: p.scanner,
            payload: [vec![message], payload].concat(),
            to: Recipients::All,
        }]
    }
}

/// `WriteBoolArray`: packed bits, least significant first.
fn bool_array(values: &[bool]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut byte = 0u8;
    for (i, &v) in values.iter().enumerate() {
        if v {
            byte |= 1 << (i % 8);
        }
        if i % 8 == 7 {
            out.push(byte);
            byte = 0;
        }
    }
    if !values.len().is_multiple_of(8) {
        out.push(byte);
    }
    out
}

/// `ReadBoolArray` into a fixed-size array.
fn read_bool_array(r: &mut NetworkReader, values: &mut [bool]) -> Result<(), ReadError> {
    let mut byte = 0u8;
    for (i, v) in values.iter_mut().enumerate() {
        if i % 8 == 0 {
            byte = r.read_u8()?;
        }
        *v = byte & (1 << (i % 8)) != 0;
    }
    Ok(())
}

/// A door as the update loop sees it.
#[derive(Clone, Debug)]
pub struct DoorState {
    pub net_id: u32,
    /// The shared validation fields; `visible` is filled per camera room by the session.
    pub view: DoorViewRooms,
    /// `GetExactState` (the animation progress).
    pub exact_state: f32,
}

impl DoorViewRooms {
    /// The `DoorView` for a camera in `room`.
    pub fn view_in(&self, room: Option<usize>) -> DoorView {
        DoorView {
            locks: self.locks,
            open: self.open,
            destroyed: self.destroyed,
            checkpoint: self.checkpoint,
            ignore_lockdowns: self.ignore_lockdowns,
            visible: room.is_some_and(|r| self.rooms.contains(&r)),
        }
    }
}

/// What the per-frame update reads from the facility.
pub struct UpdateContext<'a> {
    pub now: f64,
    pub dt: f32,
    /// The camera's room (map cameras only; toys resolve through `Rooms`).
    pub camera_room: Option<usize>,
    /// The locked door's current state, when there is one.
    pub locked_door: Option<DoorViewRooms>,
    /// Every door of the lockdown room.
    pub lockdown_doors: &'a [DoorState],
    /// `Scp079SpeakerAbility.IsUsingSpeaker` (voice on Proximity, not muted).
    pub speaking: bool,
    /// The humans the scanner tracks: (connection, team, position, zone).
    pub humans: &'a [ScannerHuman],
    /// The room-center positions for the scan result (`RoomUtils.CoordsToCenterPos`).
    pub room_center: &'a dyn Fn(Vec3) -> Vec3,
    /// The owner's player id (`WriteReferenceHub` in the scan result).
    pub player_of: &'a dyn Fn(ConnectionId) -> i32,
    /// `Waypoints.relative` for the scan result position.
    pub relative: &'a dyn Fn(Vec3) -> RelativePosition,
}

/// A `DoorView` with its rooms.
#[derive(Clone, Debug)]
pub struct DoorViewRooms {
    pub locks: u16,
    pub open: bool,
    pub destroyed: bool,
    pub checkpoint: bool,
    pub ignore_lockdowns: bool,
    pub rooms: Vec<usize>,
}

/// A human the breach scanner tracks.
#[derive(Clone, Copy, Debug)]
pub struct ScannerHuman {
    pub conn: ConnectionId,
    pub team: i32,
    pub position: Vec3,
    pub zone: i32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> Params {
        // The 14.2.9 prefab values (roles.json); the test does not need the file.
        Params {
            tier: 1,
            aux: 2,
            rewards: 3,
            lost_signal: 4,
            rotation: 5,
            camera: 6,
            map: 11,
            scanner_menu: 12,
            scanner_team_filter: 13,
            scanner_zones: 14,
            scanner: 15,
            ping: 18,
            speaker: 19,
            blackout_room: 20,
            blackout_zone: 21,
            lockdown: 22,
            lock_release: 23,
            door_state: 24,
            door_lock: 25,
            elevator: 26,
            tesla: 27,
            levelup_thresholds: vec![80, 130, 250, 500],
            aux_max: vec![100.0, 110.0, 125.0, 150.0, 200.0],
            aux_regen: vec![1.9, 2.5, 4.1, 5.1, 6.9],
            ghostlight_lockout: 10.0,
            door_default_cost: 5,
            door_costsheet: vec![
                (1, 10),
                (2, 80),
                (4, 30),
                (16, 50),
                (32, 40),
                (64, 110),
                (128, 50),
                (256, 60),
                (512, 70),
            ],
            lock_min_tier: 2,
            lock_open_cost: 10,
            lock_cost_max_percent: 0.2,
            lock_cost_rounding: 5,
            lock_cooldown_baseline: 3.0,
            lock_cooldown_per_time: 0.5,
            lock_cost_per_sec: 1.0,
            lock_cost_pow: 1.6,
            lock_base_drain: 0.0,
            lockdown_min_tier: 3,
            lockdown_regen: vec![0.0, 0.0, 0.0, 0.0, 0.5],
            lockdown_duration: 7.0,
            lockdown_cooldown: 10.0,
            lockdown_cost: 100,
            lockdown_min_state: 0.7,
            blackout_capacity: vec![0, 1, 2, 3],
            blackout_duration: 10.0,
            blackout_cooldown: 17.0,
            blackout_cost: 40,
            blackout_surface_cost: 80,
            zone_blackout_cost: 200,
            zone_blackout_duration: 60.0,
            zone_blackout_cooldown: 120.0,
            zone_blackout_min_tier: 4,
            zone_blackout_zones: vec![1, 2, 3],
            elevator_cost: 15,
            tesla_cost: 40,
            tesla_cooldown: 5.0,
            ping_cost: 0,
            ping_instant_cooldown: 0.5,
            ping_group_cooldown: 8.0,
            ping_group_size: 3,
            speaker_regen_multiplier: 0.5,
            scanner_min_tier: 3,
            scanner_teams: vec![4, 3, 1, 2],
            scanner_sequence_time: 20.0,
            scanner_max_camping: 15.0,
            scanner_baseline_radius: 10.0,
            scanner_additive_radius: 40.0,
        }
    }

    #[test]
    fn lost_signal_keeps_aux_at_zero_until_recovery() {
        let p = params();
        let mut s = Scp079::spawn(&p, 1);
        let _ = s.lose_signal(&p, 10.0);
        let context = |now| UpdateContext {
            now,
            dt: 1.0,
            camera_room: None,
            locked_door: None,
            lockdown_doors: &[],
            speaking: false,
            humans: &[],
            room_center: &|p| p,
            player_of: &|_| 0,
            relative: &|_| RelativePosition::NONE,
        };
        s.update(&p, &context(10.0));
        assert_eq!(s.aux, 0.0);
        s.update(&p, &context(10.0 + f64::from(p.ghostlight_lockout) + 1.0));
        assert!(s.aux > 0.0);
    }

    #[test]
    fn scanner_uses_the_sequence_constants_not_the_tracker_serialization() {
        let p = params();
        let mut s = Scp079::spawn(&p, 1);
        s.tier = p.scanner_min_tier.max(0) as usize;
        s.scanner.menu_open = true;
        s.scanner.zones[crate::zones::zone::HEAVY_CONTAINMENT as usize] = true;
        let humans = [ScannerHuman {
            conn: 2,
            team: crate::roles::team::CLASS_D as i32,
            position: [0.0, 0.9, 0.0],
            zone: crate::zones::zone::HEAVY_CONTAINMENT,
        }];
        let context = |now: f64| UpdateContext {
            now,
            dt: 0.0,
            camera_room: None,
            locked_door: None,
            lockdown_doors: &[],
            speaking: false,
            humans: &humans,
            room_center: &|p| p,
            player_of: &|_| 0,
            relative: &|_| RelativePosition::NONE,
        };

        s.update_scanner(&p, &context(0.0));
        assert!(s.update_scanner(&p, &context(20.0)).is_empty());
        assert_eq!(
            s.update_scanner(&p, &context(20.0)),
            vec![Action::ScanEffect {
                target: 2,
                duration: 7.5
            }],
            "Scp079ScannerSequence hardcodes ScannedEffectDuration = 7.5f"
        );
        let out = s.update_scanner(&p, &context(24.0));
        let payload = out
            .iter()
            .find_map(|a| match a {
                Action::Rpc { payload, .. } => Some(payload),
                _ => None,
            })
            .expect("the successful scan sends an RPC");
        assert_eq!(payload[0], tracker_message::SUCCESSFUL);
        assert_eq!(
            payload[2], SCAN_COUNTDOWN as u8,
            "the RPC carries the hardcoded 20, not an extracted timer"
        );
    }

    #[test]
    fn switch_costs_follow_the_native_formula() {
        // Same room, same floor: free.
        assert_eq!(
            switch_cost(
                [0.0, 0.0, 0.0],
                zone::HEAVY_CONTAINMENT,
                [0, 0, 0],
                [5.0, 0.0, 5.0],
                zone::HEAVY_CONTAINMENT,
                [0, 0, 0]
            ),
            0
        );
        // Same zone, adjacent cell (one grid step along x), cross-floor: the floor cost only.
        assert_eq!(
            switch_cost(
                [0.0, 0.0, 0.0],
                zone::HEAVY_CONTAINMENT,
                [0, 0, 0],
                [15.0, 100.0, 0.0],
                zone::HEAVY_CONTAINMENT,
                [1, 1, 0]
            ),
            5 + 3
        );
        // Adjacent along one axis only: the floor cost replaces the horizontal one.
        assert_eq!(
            switch_cost(
                [0.0, 0.0, 0.0],
                zone::HEAVY_CONTAINMENT,
                [0, 0, 0],
                [3.0, 100.0, 0.0],
                zone::HEAVY_CONTAINMENT,
                [0, 1, 0]
            ),
            5
        );
        // Same zone, far cell, same floor: ceil(distance * 0.16).
        assert_eq!(
            switch_cost(
                [0.0, 0.0, 0.0],
                zone::LIGHT_CONTAINMENT,
                [0, 0, 0],
                [100.0, 0.0, 0.0],
                zone::LIGHT_CONTAINMENT,
                [7, 0, 0]
            ),
            16
        );
        // Cross-zone neighbours: base + 10.
        assert_eq!(
            switch_cost(
                [0.0, 0.0, 0.0],
                zone::HEAVY_CONTAINMENT,
                [0, 0, 0],
                [10.0, 0.0, 0.0],
                zone::LIGHT_CONTAINMENT,
                [1, 0, 0]
            ),
            2 + 10
        );
        // Surface to LCZ skips two zones: base + 10 + 40.
        assert_eq!(
            switch_cost(
                [0.0, 300.0, 0.0],
                zone::SURFACE,
                [0, 3, 0],
                [0.0, 0.0, 0.0],
                zone::LIGHT_CONTAINMENT,
                [0, 0, 0]
            ),
            5 + 10 + 40
        );
    }

    #[test]
    fn hid_stopped_reward_needs_a_teammate_a_marked_room_and_readiness() {
        let p = params();
        let mut s = Scp079::spawn(&p, 1);
        let mut available = true;
        let human = [0.0, 0.0, 0.0];
        let teammate = [10.0, 0.0, 0.0];
        let grant = |s: &mut Scp079,
                     room: Option<usize>,
                     readiness: f32,
                     teammates: &[[f32; 3]],
                     available: &mut bool,
                     cooldown: f64,
                     now: f64| {
            hid_stopped_reward(
                s, &p, human, room, readiness, teammates, available, cooldown, now,
            )
        };
        // No room, no marked room, too little wind-up, no nearby SCP: all refused.
        assert!(!grant(
            &mut s,
            None,
            1.0,
            &[teammate],
            &mut available,
            f64::NEG_INFINITY,
            100.0
        ));
        assert!(!grant(
            &mut s,
            Some(3),
            1.0,
            &[teammate],
            &mut available,
            f64::NEG_INFINITY,
            100.0
        ));
        s.mark_rooms(&[3], 100.0);
        assert!(!grant(
            &mut s,
            Some(3),
            0.74,
            &[teammate],
            &mut available,
            f64::NEG_INFINITY,
            100.0
        ));
        assert!(!grant(
            &mut s,
            Some(3),
            1.0,
            &[],
            &mut available,
            f64::NEG_INFINITY,
            100.0
        ));
        // `ScpMinProximitySqr` 600: 30 m is too far.
        assert!(!grant(
            &mut s,
            Some(3),
            1.0,
            &[[30.0, 0.0, 0.0]],
            &mut available,
            f64::NEG_INFINITY,
            100.0
        ));
        // Micro-HID damage within 10 s blocks the reward.
        assert!(!grant(
            &mut s,
            Some(3),
            1.0,
            &[teammate],
            &mut available,
            110.0,
            100.0
        ));
        assert!(grant(
            &mut s,
            Some(3),
            1.0,
            &[teammate],
            &mut available,
            f64::NEG_INFINITY,
            100.0
        ));
        assert_eq!(s.total_exp(), HID_REWARD);
        assert!(!available, "once per 079 life");
        // A marked room expires after `MarkDuration` (12 s).
        let mut available = true;
        assert!(!grant(
            &mut s,
            Some(3),
            1.0,
            &[teammate],
            &mut available,
            f64::NEG_INFINITY,
            113.0
        ));
    }

    #[test]
    fn tiers_follow_the_absolute_thresholds() {
        let p = params();
        let mut s = Scp079::spawn(&p, 1);
        assert_eq!(s.tier(), 0);
        s.grant_exp(&p, 80, hud::EXP_GAIN_ADMIN_COMMAND, role::NONE);
        assert_eq!(s.tier(), 1);
        s.grant_exp(&p, 130, hud::EXP_GAIN_ADMIN_COMMAND, role::NONE);
        assert_eq!(s.tier(), 2);
        assert_eq!(s.max_aux(&p), 125.0);
        s.set_total_exp(&p, 0);
        assert_eq!(s.tier(), 0);
    }

    #[test]
    fn aux_clamps_and_regen_stops_while_a_door_is_locked() {
        let p = params();
        let mut s = Scp079::spawn(&p, 1);
        assert_eq!(s.aux(), 100.0);
        s.locked_door = Some(7);
        s.lock_time = 100.0;
        let ctx = UpdateContext {
            now: 100.0,
            dt: 1.0,
            camera_room: Some(0),
            locked_door: Some(DoorViewRooms {
                locks: crate::doors::lock::REGULAR_079,
                open: true,
                destroyed: false,
                checkpoint: false,
                ignore_lockdowns: false,
                rooms: vec![0],
            }),
            lockdown_doors: &[],
            speaking: false,
            humans: &[],
            room_center: &|p| p,
            player_of: &|_| 0,
            relative: &|_| RelativePosition::NONE,
        };
        s.update(&p, &ctx);
        assert_eq!(s.aux(), 100.0, "no regen while locked");
    }

    #[test]
    fn lock_closed_cost_matches_the_native_quirk() {
        let p = params();
        // MaxAux 100 * 0.2 = 20; 20 % 5 = 0 → 20. At tier 1 (110): 22 + 2 = 24.
        assert_eq!(p.lock_closed_cost(100.0), 20);
        assert_eq!(p.lock_closed_cost(110.0), 24);
        assert_eq!(p.lock_closed_cost(125.0), 25);
    }

    #[test]
    fn door_costs_use_the_cost_sheet() {
        let p = params();
        assert_eq!(p.door_cost(0, false, 100.0), 5);
        assert_eq!(
            p.door_cost(crate::doors::permission::CHECKPOINTS, false, 100.0),
            10
        );
        assert_eq!(
            p.door_cost(crate::doors::permission::EXIT_GATES, false, 100.0),
            80
        );
        assert_eq!(
            p.door_cost(
                crate::doors::permission::CONTAINMENT_LEVEL_THREE,
                false,
                100.0
            ),
            110
        );
        // Closing the door locked by 079 adds closed(20) - open(10).
        assert_eq!(p.door_cost(0, true, 100.0), 15);
    }

    #[test]
    fn door_validation_matches_the_lock_modes() {
        use crate::doors::lock;
        let base = DoorView {
            locks: 0,
            open: false,
            destroyed: false,
            checkpoint: false,
            ignore_lockdowns: false,
            visible: true,
        };
        assert!(validate_door(DoorAction::Opened, base));
        assert!(validate_door(DoorAction::Locked, base));
        assert!(!validate_door(
            DoorAction::Locked,
            DoorView {
                checkpoint: true,
                ..base
            }
        ));
        assert!(!validate_door(
            DoorAction::Opened,
            DoorView {
                locks: lock::WARHEAD,
                ..base
            }
        ));
        assert!(!validate_door(
            DoorAction::Closed,
            DoorView {
                locks: lock::ISOLATION,
                ..base
            }
        ));
        // 079's own locks allow everything (ScpOverride).
        assert!(validate_door(
            DoorAction::Opened,
            DoorView {
                locks: lock::REGULAR_079,
                ..base
            }
        ));
        assert!(!validate_door(
            DoorAction::Opened,
            DoorView {
                locks: lock::NO_POWER,
                ..base
            }
        ));
        assert!(!validate_door(
            DoorAction::Opened,
            DoorView {
                ignore_lockdowns: true,
                ..base
            }
        ));
        assert!(!validate_door(
            DoorAction::Opened,
            DoorView {
                visible: false,
                ..base
            }
        ));
        assert!(!validate_door(
            DoorAction::Opened,
            DoorView {
                destroyed: true,
                ..base
            }
        ));
    }

    #[test]
    fn bool_array_packs_bits() {
        assert_eq!(bool_array(&[true, false, true]), vec![0b101]);
        let zones = [true, false, true, false, true, false];
        let packed = bool_array(&zones);
        let mut r = NetworkReader::new(&packed);
        let mut out = [false; 6];
        read_bool_array(&mut r, &mut out).unwrap();
        assert_eq!(out, zones);
    }

    #[test]
    fn initial_rpcs_carry_the_camera_and_full_aux() {
        let p = params();
        let s = Scp079::spawn(&p, 42);
        let rpcs = s.initial_rpcs(&p);
        let camera = rpcs
            .iter()
            .find_map(|a| match a {
                Action::Rpc { index, payload, .. } if *index == p.camera => Some(payload),
                _ => None,
            })
            .expect("camera rpc");
        assert_eq!(camera, &[switch_state::NONE, 42, 0, hud::NONE]);
        let aux = rpcs
            .iter()
            .find_map(|a| match a {
                Action::Rpc { index, payload, .. } if *index == p.aux => Some(payload),
                _ => None,
            })
            .expect("aux rpc");
        assert_eq!(aux, &100u16.to_le_bytes());
    }
}
