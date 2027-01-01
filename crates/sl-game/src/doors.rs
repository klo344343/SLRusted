//! Door interactions: `InteractionCoordinator.CmdServerInteract` on a door, then
//! `DoorVariant.ServerInteract` (locks, permissions, the animation cooldown) and the doors'
//! denial RPCs.
//!
//! Permissions come from the keycard the player holds; bypass mode opens everything.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use mirror_proto::{NetworkReader, NetworkWriter, RemoteCall, function_hash};
use sl_net::server::RELIABLE;
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer};
use sl_physics::math::Affine;
use sl_proto::{ObjectTemplate, Schema};

use crate::geometry::Vec3;

// The roller evaluator is not yet connected to live collision ownership.
pub(crate) mod crusher;
mod emergency;
#[cfg(test)]
mod roller;

/// `BasicDoor._consideredOpenThreshold` (serialized default).
const CONSIDERED_OPEN: f32 = 0.7;
/// `BasicDoor._anticheatPassableThreshold` (serialized default).
const ANTICHEAT_PASSABLE: f32 = 0.2;
/// `BasicDoor.AnimationInterruptThreshold` (virtual default).
const INTERRUPT_BASIC: f32 = 0.85;
/// `PryableDoor.AnimationInterruptThreshold`.
const INTERRUPT_PRYABLE: f32 = 0.98;
/// `ElevatorDoor.AnimationInterruptThreshold`.
const INTERRUPT_ELEVATOR: f32 = 0.0;

pub const CMD_SERVER_INTERACT: &str = "System.Void Interactables.InteractionCoordinator::CmdServerInteract(Mirror.NetworkIdentity,System.Byte)";
const BEEP: &str = "System.Void Interactables.Interobjects.BasicDoor::RpcPlayBeepSound()";
const DENIED_ANIMS: &str = "System.Void Interactables.Interobjects.BasicDoor::PlayDeniedButtonAnims(Interactables.Interobjects.DoorUtils.DoorPermissionFlags)";
const CHECKPOINT_BEEP: &str =
    "System.Void Interactables.Interobjects.CheckpointDoor::RpcPlayDeniedBeep()";
const CHECKPOINT_DENIED_ANIMS: &str = "System.Void Interactables.Interobjects.CheckpointDoor::PlayDeniedButtonAnims(Interactables.Interobjects.DoorUtils.DoorPermissionFlags)";
const AIRLOCK_ALARM: &str = "System.Void Interactables.Interobjects.AirlockController::RpcAlarm()";
const PRY_GATE: &str = "System.Void Interactables.Interobjects.PryableDoor::RpcPryGate()";
const WALLABLE_CONNECTOR: &str = "MapGeneration.RoomConnectors.WallableSmallNodeRoomConnector";

/// `DoorPermissionFlags` (`All = 0x7FF` in 15.0).
pub mod permission {
    pub const ALL: u16 = 0x7FF;
    pub const CHECKPOINTS: u16 = 1;
    pub const EXIT_GATES: u16 = 2;
    pub const INTERCOM: u16 = 4;
    pub const ALPHA_WARHEAD: u16 = 8;
    pub const CONTAINMENT_LEVEL_ONE: u16 = 16;
    pub const CONTAINMENT_LEVEL_TWO: u16 = 32;
    pub const CONTAINMENT_LEVEL_THREE: u16 = 64;
    pub const ARMORY_LEVEL_ONE: u16 = 128;
    pub const ARMORY_LEVEL_TWO: u16 = 256;
    pub const ARMORY_LEVEL_THREE: u16 = 512;
    pub const SCP_OVERRIDE: u16 = 1024;
}

/// `DoorLockReason`.
pub mod lock {
    pub const REGULAR_079: u16 = 1;
    pub const LOCKDOWN_079: u16 = 2;
    pub const WARHEAD: u16 = 4;
    pub const ADMIN_COMMAND: u16 = 8;
    pub const DECONT_LOCKDOWN: u16 = 16;
    pub const DECONT_EVACUATE: u16 = 32;
    pub const SPECIAL_DOOR_FEATURE: u16 = 64;
    pub const NO_POWER: u16 = 128;
    pub const ISOLATION: u16 = 256;
    pub const LOCKDOWN_2176: u16 = 512;
}

/// `DoorDamageType` flag values from schema.
pub mod damage_type {
    pub const NONE: u8 = 1;
    pub const SERVER_COMMAND: u8 = 2;
    pub const GRENADE: u8 = 4;
    pub const WEAPON: u8 = 8;
    pub const SCP096: u8 = 16;
    pub const PARTICLE_DISRUPTOR: u8 = 32;
}

/// `DoorEventOpenerExtension.OpenerEventType` variants handled by `trigger_event`.
/// The two warhead variants are driven separately by `warhead_event`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenerEvent {
    DeconEvac,
    DeconFinish,
    DeconReset,
}

/// `StandardDistanceVerification`: 2.42 m, with lag compensation.
pub(crate) const MAX_DISTANCE: f32 = 2.42 * 1.4;

/// `SLRUSTED_INTERACT_TRACE=1`: log why a door or locker interaction was accepted or rejected
/// (off by default), for reproducing a client report without a debugger.
pub(crate) fn interact_trace() -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| {
        std::env::var("SLRUSTED_INTERACT_TRACE").is_ok_and(|v| !v.is_empty() && v != "0")
    })
}
/// `DoorVariant.DeniedCooldown`.
const DENIED_COOLDOWN: f32 = 1.0;

/// `DoorLockReason` bits by `DoorLockUtils.GetMode`.
const FULL_LOCK: u16 = lock::ADMIN_COMMAND
    | lock::DECONT_LOCKDOWN
    | lock::SPECIAL_DOOR_FEATURE
    | lock::NO_POWER
    | lock::LOCKDOWN_2176;
const SCP_OVERRIDE: u16 = lock::REGULAR_079 | lock::LOCKDOWN_079;
const CAN_OPEN_ONLY: u16 = lock::WARHEAD | lock::DECONT_EVACUATE;
const CAN_CLOSE_ONLY: u16 = lock::ISOLATION;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// BasicDoor and its kin (breakable, pryable, gates).
    Basic,
    Checkpoint,
    /// Doors players cannot use directly (elevator doors, dummies, airlock-driven...).
    NoInteraction,
}

/// One animated panel of a door: its colliders' group offset at full open, in world space.
/// The collision world rides these offsets by the door's animation progress.
#[derive(Clone, Debug)]
pub struct PanelMotion {
    /// Hierarchy path from the door's identity root (matches collider paths below it).
    pub path: String,
    /// World-space translation of the panel at full open (identity-root delta rotated to world).
    pub delta: Vec3,
}

/// A door's animation model, built from the extracted `DoorAnimation`. The exact Unity curve
/// shape lives in the compressed `m_StreamedClip` and is not decoded: progress interpolates
/// linearly between the confirmed closed and open poses. Endpoints and timings are exact; the
/// in-between trajectory is an approximation of the original curve.
#[derive(Clone, Debug)]
pub struct DoorAnim {
    pub open_time: f32,
    pub close_time: f32,
    /// Panels in the order the collision world registered them (index + 1 = `Instance::panel`).
    pub panels: Vec<PanelMotion>,
    /// `GetExactState` inputs, identity-root space rotated to world.
    pub moveable_rest: Vec3,
    pub stator_rest: Vec3,
    pub drive_delta: Vec3,
    pub min_dis: f32,
    pub max_dis: f32,
    /// `AnimationInterruptThreshold` for this door's class.
    pub interrupt: f32,
    /// The prefab's authored pose is the open pose (the door's serialized `TargetState` is 1,
    /// e.g. the SCP-914 doors), so the extracted moveable rest must be shifted back by one
    /// closed -> open delta to reach the closed pose.
    pub rest_is_open: bool,
    native: Option<NativeDoorAnimation>,
    pry: Option<NativePryAnimation>,
    pry_moveable: String,
}

#[derive(Clone, Debug)]
struct NativePryAnimation {
    root: Affine,
    close: sl_proto::templates::DoorCompiledClip,
    data: sl_proto::templates::DoorPryAnimation,
}

impl NativePryAnimation {
    fn pry_rate(&self) -> f32 {
        self.data.clip.speed / self.data.clip.clip_duration
    }

    fn close_rate(&self) -> f32 {
        self.close.speed / self.close.clip_duration
    }

    fn duration(&self) -> f32 {
        self.data.exit_time / self.pry_rate()
            + self
                .data
                .exit_duration
                .max((1.0 - self.data.close_offset) / self.close_rate())
    }

    /// The stock ordinary Gate has only translation bindings in both clips.
    /// Convert that local translation to an authored-relative world motion.
    fn delta(&self, elapsed: f32, path: &str) -> Option<Vec3> {
        use crate::door_curves::{blend, position};

        let close = &self.close;
        let pry = &self.data.clip;
        let binding = close
            .bindings
            .iter()
            .find(|b| b.path == path && b.attribute == 1)?;
        let p = binding.parent_matrix;
        let parent = Affine([p[0], p[1], p[2]]);
        let rest = position(close, path, 1.0)?;
        if elapsed >= self.duration() {
            return Some([0.0; 3]);
        }
        let pry_time = elapsed * self.pry_rate();
        let pried = position(pry, path, pry_time)?;
        let exit = self.data.exit_time / self.pry_rate();
        let pose = if elapsed >= exit {
            let since_exit = elapsed - exit;
            let closed = position(
                close,
                path,
                self.data.close_offset + self.close_rate() * since_exit,
            )?;
            let weight = if self.data.exit_duration > 0.0 {
                (since_exit / self.data.exit_duration).min(1.0)
            } else {
                1.0
            };
            blend(pried, closed, weight)?
        } else {
            let weight = if pry.transition_duration > 0.0 {
                (elapsed / pry.transition_duration).min(1.0)
            } else {
                1.0
            };
            blend(rest, pried, weight)?
        };
        let delta = std::array::from_fn(|i| pose[i] - rest[i]);
        Some(self.root.then(&parent).vector(delta))
    }
}

#[derive(Clone, Debug)]
struct NativeDoorAnimation {
    curves: sl_proto::templates::DoorCompiledCurves,
    root: Affine,
    moveable_path: String,
    moveable_rest: Vec3,
    stator_rest: Vec3,
}

impl DoorAnim {
    /// The animation progress of the closed/open pose (0 = closed, 1 = open).
    pub fn pose(&self, open: bool) -> f32 {
        if open { 1.0 } else { 0.0 }
    }

    /// The exact state at animation progress `p`, `BasicDoor.GetExactState` with the moveable
    /// displaced from its closed pose by `p * drive_delta` (closed -> open). The extracted panel
    /// travel is normalized to the serialized `_stateMaxDis` so the open pose reads fully open
    /// (the compressed clip's exact scale is not decoded); the L1 geometry still shapes the
    /// intermediate phases. This is an approximation of the original curve, not a copy.
    pub fn exact_state(&self, p: f32) -> f32 {
        // The authored rest is the open pose for doors that spawn open: shift it to closed.
        let rest_shift = if self.rest_is_open { -1.0 } else { 0.0 };
        let l1 = |t: f32| {
            let mv = [
                self.moveable_rest[0] + self.drive_delta[0] * (t + rest_shift),
                self.moveable_rest[1] + self.drive_delta[1] * (t + rest_shift),
                self.moveable_rest[2] + self.drive_delta[2] * (t + rest_shift),
            ];
            (0..3)
                .map(|i| (mv[i] - self.stator_rest[i]).abs())
                .sum::<f32>()
        };
        let open_l1 = l1(1.0);
        if self.max_dis <= self.min_dis || open_l1 <= 0.0 {
            return if p > 0.0 { 1.0 } else { 0.0 };
        }
        let value = l1(p) * (self.max_dis / open_l1);
        ((value - self.min_dis) / (self.max_dis - self.min_dis)).clamp(0.0, 1.0)
    }
}

struct Door {
    kind: Kind,
    permissions: u16,
    require_all: bool,
    cooldown: f32,
    anim_cooldown: f32,
    denied_cooldown: f32,
    /// `PryableDoor._blockPryingMask`: lock reasons that refuse a pry attempt.
    pry_block_mask: u16,
    /// `PryableDoor._pryAnimDuration`: the pry cooldown and animation length.
    pry_anim_duration: f32,
    /// `PryableDoor._openOnPrying`: a successful pry also opens the door.
    open_on_prying: bool,
    /// `PryableDoor._preventedRoles`: role ids `TryPryGate` refuses outright.
    prevented_roles: Vec<i8>,
    /// `PryableDoor.PryPositions` count (the transforms themselves are client-side).
    pry_positions: usize,
    /// `PryableDoor._remainingPryCooldown`.
    pry_cooldown: f32,
    /// `PryableDoor._isBeingPried`.
    is_being_pried: bool,
    /// Separate Animator time: a pry can move the panels without changing TargetState.
    pry_elapsed: Option<f32>,
    /// Seconds since the door was last told to open, while it stays open.
    open_for: Option<f32>,
    /// Has a `DoorEventOpenerExtension`.
    event_opener: bool,
    /// `RequiredPermissions.Bypass2176`.
    bypass_2176: bool,
    /// `INonInteractableDoor.IgnoreLockdowns`.
    ignore_lockdowns: bool,
    /// `IScp106PassableDoor`: SCP-106 may pass through this door's colliders.
    scp106_passable: bool,
    /// `BreakableDoor._restrict106WhileLocked`: passable only while unlocked or open.
    scp106_restrict_locked: bool,
    /// World position of the door's object.
    position: [f32; 3],
    /// World position of the `DoorVariant` transform used by `RegisterRooms`.
    portal_position: [f32; 3],
    /// The object's `transform.forward`.
    forward: [f32; 3],
    max_health: Option<f32>,
    ignored_damage_sources: u32,
    damageable: bool,
    /// The animation model, when the prefab has extracted panel motion.
    anim: Option<DoorAnim>,
    /// The serialized initial `TargetState` (the authored pose): doors like SCP-914 spawn open.
    spawn_open: bool,
    /// Current animation progress toward `anim_target` (in the model's `pose` convention).
    progress: f32,
    /// The pose the animation is heading to (`TargetState`), or `None` before the first change.
    anim_target: Option<bool>,
    playback: Option<crate::door_curves::Playback>,
    /// SyncVar indices of the two values the idle cache watches. `None` when the prefab has no
    /// such SyncVar (for example a non-breakable door has no `_destroyed`).
    target_state_index: Option<usize>,
    destroyed_index: Option<usize>,
    /// Last encoded SyncVar bytes observed in the world. Compared by value every tick so an
    /// external mutation through `SyncVars::set` or a direct `sync_vars` replacement is detected.
    cached_target_bytes: Option<Vec<u8>>,
    cached_destroyed_bytes: Option<Vec<u8>>,
    /// Values decoded from those bytes. Kept in sync by the mutators and by `poll_sync_state`.
    target: bool,
    destroyed: bool,
    /// `DoorVariant._collidersActivationPending`: closing keeps the colliders triggers until
    /// `AnticheatPassageApproved` stops approving passage.
    closing_trigger: bool,
    /// `BasicDoor._animationNeedsRefreshing`: the target changed but the interrupt threshold
    /// has not been reached yet; `Update` retries applying the animation.
    anim_pending: bool,
    /// Normalized state timing for a Roller with no usable Animator model.
    roller_timing: Option<RollerTiming>,
}

struct RollerTiming {
    open: f32,
    close: f32,
}

impl RollerTiming {
    fn from_behaviour(behaviour: &sl_proto::templates::BehaviourTemplate) -> Option<Self> {
        if behaviour.script != "Interactables.Interobjects.PryableDoor" {
            return None;
        }
        let timing = behaviour.settings.get("roller_transition_seconds")?;
        let seconds = |key| {
            let value = timing.get(key)?.as_f64()? as f32;
            (value.is_finite() && value > 0.0).then_some(value)
        };
        Some(Self {
            open: seconds("open")?,
            close: seconds("close")?,
        })
    }

    fn advance(&self, progress: f32, target: bool, dt: f32) -> f32 {
        if !dt.is_finite() || dt <= 0.0 {
            return progress;
        }
        let duration = if target { self.open } else { self.close };
        let step = dt / duration;
        // Continue from the current normalized state on an accepted reversal.
        if target {
            (progress + step).min(1.0)
        } else {
            (progress - step).max(0.0)
        }
    }
}

impl Door {
    /// `BasicDoor.TryApplyNewStateAnimation`: apply a new target to the animation when the
    /// interrupt threshold allows it. Returns whether the animation was applied.
    fn try_apply_animation(&mut self, target: bool, destroyed: bool) -> bool {
        if self.anim_target == Some(target) {
            return true;
        }
        // BreakableDoor.TargetStateChanged ignores changes while destroyed.
        if destroyed {
            return false;
        }
        let interrupt = self
            .anim
            .as_ref()
            .map(|animation| animation.interrupt)
            .or_else(|| self.roller_timing.as_ref().map(|_| INTERRUPT_PRYABLE));
        if let Some(interrupt) = interrupt
            && self.anim_target.is_some()
        {
            let exact = self.exact_state(false);
            if target {
                if exact > 1.0 - interrupt {
                    return false;
                }
            } else if exact < interrupt {
                return false;
            }
        }
        self.anim_target = Some(target);
        if let Some(playback) = &mut self.playback {
            playback.begin(target);
        }
        self.anim_cooldown = self.cooldown;
        // DoorVariant.Update: closing turns the colliders into triggers until passage is no
        // longer approved; opening clears the closing reason and keeps them solid.
        self.closing_trigger = !target;
        true
    }
    /// `BasicDoor.GetExactState` at the current animation progress (destroyed doors read 1).
    fn exact_state(&self, destroyed: bool) -> f32 {
        if destroyed {
            return 1.0;
        }
        if self.roller_timing.is_some() {
            return self.progress;
        }
        if let Some((a, pry, elapsed)) = self.pry_pose()
            && a.max_dis > a.min_dis
            && let Some(delta) = pry.delta(elapsed, &a.pry_moveable)
        {
            let distance = (0..3)
                .map(|i| (a.moveable_rest[i] + delta[i] - a.stator_rest[i]).abs())
                .sum::<f32>();
            return ((distance - a.min_dis) / (a.max_dis - a.min_dis)).clamp(0.0, 1.0);
        }
        match &self.anim {
            Some(a) => self
                .native_exact_state(a)
                .unwrap_or_else(|| a.exact_state(self.progress)),
            // No extracted motion: the target state stands in for the settled pose.
            None => {
                if self.anim_target.unwrap_or(false) {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }

    fn pry_pose(&self) -> Option<(&DoorAnim, &NativePryAnimation, f32)> {
        let animation = self.anim.as_ref()?;
        Some((animation, animation.pry.as_ref()?, self.pry_elapsed?))
    }

    fn native_exact_state(&self, animation: &DoorAnim) -> Option<f32> {
        if animation.max_dis <= animation.min_dis {
            return None;
        }
        let native = animation.native.as_ref()?;
        let playback = self.playback.as_ref()?;
        let (source_open, source_time, target_open, target_time, weight) =
            playback.state(&native.curves);
        let source = if source_open {
            &native.curves.open
        } else {
            &native.curves.close
        };
        let target = if target_open {
            &native.curves.open
        } else {
            &native.curves.close
        };
        let motion = crate::door_curves::leaf_motion(
            native.root,
            &native.curves.close,
            source,
            source_time,
            target,
            target_time,
            weight,
            &native.moveable_path,
        )?;
        let moveable = motion.point(native.root.point(native.moveable_rest));
        let stator = native.root.point(native.stator_rest);
        let distance = (0..3).map(|i| (moveable[i] - stator[i]).abs()).sum::<f32>();
        Some(
            ((distance - animation.min_dis) / (animation.max_dis - animation.min_dis))
                .clamp(0.0, 1.0),
        )
    }

    /// `BasicDoor.IsConsideredOpen`.
    fn considered_open(&self, destroyed: bool) -> bool {
        self.exact_state(destroyed) > CONSIDERED_OPEN
    }

    /// `BasicDoor.AnticheatPassageApproved`: open enough, or still closing with the panel far
    /// enough from the frame that a player can pass.
    fn passage_approved(&self, destroyed: bool) -> bool {
        let exact = self.exact_state(destroyed);
        if exact > CONSIDERED_OPEN {
            return true;
        }
        if !self.anim_target.unwrap_or(false) {
            return exact > ANTICHEAT_PASSABLE;
        }
        false
    }

    /// One `BasicDoor.Update` animation step: retry a pending target change, advance the
    /// progress toward the target pose and maintain the closing trigger phase
    /// (`DoorVariant.Update`'s `_collidersActivationPending`).
    fn step_animation(&mut self, dt: f32, pending_target: Option<bool>, destroyed: bool) {
        if let Some((_, pry, elapsed)) = self.pry_pose() {
            let end = pry.duration();
            if elapsed < end {
                // Commit the closed sample before dropping the transient: standstill progress
                // would otherwise leave the last animated affine in the physics cache.
                self.pry_elapsed = Some((elapsed + dt.max(0.0)).min(end));
                return;
            }
            self.pry_elapsed = None;
        }
        if self.anim_pending
            && let Some(target) = pending_target
            && self.try_apply_animation(target, destroyed)
        {
            self.anim_pending = false;
        }
        let Some(target) = self.anim_target else {
            return;
        };
        if let Some(a) = &self.anim {
            if let (Some(native), Some(playback)) = (&a.native, &mut self.playback) {
                playback.advance(&native.curves, dt);
                let (_, _, target_open, time, _) = playback.state(&native.curves);
                self.progress = if target_open {
                    time.clamp(0.0, 1.0)
                } else {
                    1.0 - time.clamp(0.0, 1.0)
                };
            } else {
                let goal = a.pose(target);
                let duration = if target { a.open_time } else { a.close_time };
                let step = dt / duration;
                if self.progress < goal {
                    self.progress = (self.progress + step).min(goal);
                } else if self.progress > goal {
                    self.progress = (self.progress - step).max(goal);
                }
            }
        } else if let Some(roller) = &self.roller_timing {
            self.progress = roller.advance(self.progress, target, dt);
        } else {
            self.progress = if target { 1.0 } else { 0.0 };
        }
        // The closing trigger phase ends once passage is no longer approved (panel near frame).
        if self.closing_trigger && !self.passage_approved(false) {
            self.closing_trigger = false;
        }
    }

    /// Whether `Update` still has animation work for this door. Timers are advanced for every
    /// door in `Doors::update`, so a settled door only has to skip `step_animation` here.
    fn needs_update(&self) -> bool {
        if self.destroyed {
            // BreakableDoor.TargetStateChanged does nothing while destroyed. Ignoring the pose
            // mismatch here prevents a destroyed closed door from staying active forever.
            return self.anim_cooldown > 0.0
                || self.denied_cooldown > 0.0
                || self.pry_cooldown > 0.0;
        }
        let target = self.anim_target.unwrap_or(self.target);
        let goal = self
            .anim
            .as_ref()
            .map_or(if target { 1.0 } else { 0.0 }, |a| a.pose(target));
        self.anim_cooldown > 0.0
            || self.denied_cooldown > 0.0
            || self.pry_cooldown > 0.0
            || self.pry_elapsed.is_some()
            || self.anim_pending
            || self.closing_trigger
            || self.anim_target != Some(self.target)
            || self.progress != goal
            || self
                .playback
                .as_ref()
                .is_some_and(|p| !p.settled_at_target())
    }

    /// Whether the door's colliders are triggers right now (`DoorVariant.SetColliders`).
    fn colliders_trigger(&self, destroyed: bool) -> bool {
        // A destroyed door's panels are gone; the group is disabled separately.
        !destroyed && self.closing_trigger
    }
}

/// `BlastDoor` (the surface gates' blast doors): a plain `NetworkBehaviour`, not a `DoorVariant`.
/// Its Animator's `IsOpen` bool holds the two leaves apart or slides them shut; the colliders are
/// always solid and only move, and the prefab authors them at the closed pose.
#[derive(Clone, Debug)]
struct BlastDoor {
    /// The `BlastDoor` component on the object.
    component: usize,
    anim: BlastDoorAnim,
    /// `_isOpen`: the pose the animator is heading to.
    open: bool,
    /// 0 = closed pose, 1 = open pose.
    progress: f32,
}

/// `BlastDoor`'s animation model: the clip lengths and the leaves' travel.
#[derive(Clone, Debug)]
struct BlastDoorAnim {
    open_time: f32,
    close_time: f32,
    panels: Vec<PanelMotion>,
}

/// A `PryableDoor` named by a `WriteNetworkBehaviour` command payload. The command is validated
/// against the server's door state before the pry is allowed.
#[derive(Clone, Debug, PartialEq)]
pub struct PryableGate {
    pub net_id: u32,
    pub component: u8,
    /// `DoorVariant.transform.position`.
    pub position: [f32; 3],
    /// `NetworkTargetState` (`TargetState`).
    pub target_state: bool,
    /// `BasicDoor.GetExactState()` at this instant.
    pub exact_state: f32,
    /// `PryableDoor.TryPryGate` would accept this door right now: its block mask allows the
    /// interaction and neither its pry nor animation cooldown is running.
    pub can_pry: bool,
    /// `PryableDoor.PryPositions` count (0 keeps SCP-096 out of PryingGate state).
    pub pry_positions: usize,
    /// `PryableDoor._preventedRoles` (used by the deferred pry path's gate).
    pub prevented_roles: Vec<i8>,
}

/// A door as the Remote Admin door commands see it (`DoorVariant.AllDoors`).
#[derive(Clone, Debug, PartialEq)]
pub struct DoorInfo {
    pub net_id: u32,
    pub component: usize,
    /// `DoorNametagExtension.GetName` of the door's object.
    pub name: Option<String>,
    /// The component sits on the object itself (not a checkpoint's sub door).
    pub main: bool,
    pub open: bool,
    pub locks: u16,
    /// `RequiredPermissions.RequiredPermissions > 0`.
    pub card_required: bool,
    pub position: [f32; 3],
    pub forward: [f32; 3],
    /// `BreakableDoor.Rooms`: the room (prefab instance index) of the door.
    pub room: Option<usize>,
    /// `IDamageableDoor`: the door can be destroyed and repaired.
    pub damageable: bool,
}

/// A door the SCP-106 pocket exit finder may pick (`SafeLocationFinder` with `ValidateDoor`).
#[derive(Clone, Debug, PartialEq)]
pub struct ExitDoor {
    /// `DoorVariant.transform.position` (the component's transform, not the object root).
    pub position: [f32; 3],
    /// `DoorVariant.transform.forward` (the object root's; door components carry no extracted
    /// local rotation).
    pub forward: [f32; 3],
    /// `DoorVariant.Rooms`, as `RegisterRooms` probes them (grid cells, then raycasts).
    pub rooms: Vec<usize>,
}

/// `CheckpointDoor.SequenceState`.
const IDLE: u8 = 0;
const GRANTED: u8 = 1;
const OPEN_LOOP: u8 = 2;
const CLOSING_WARNING: u8 = 3;

/// A checkpoint's `CheckpointSequenceController`.
struct Checkpoint {
    /// Component indices of the sub doors, in the same object.
    sub_doors: Vec<usize>,
    open_loop_time: f32,
    warning_time: f32,
    remaining: f32,
    sequence: u8,
}

/// State owned by `AirlockController` for its two door leaves.
#[derive(Clone)]
struct Airlock {
    controller: (u32, usize),
    doors: [Vec<(u32, usize)>; 2],
    duration: f32,
    cooldown: f32,
    timer: f32,
    target_a: bool,
    doors_locked: bool,
    warhead_in_progress: bool,
    disabled: bool,
}

/// An `InteractableCollider` of a spawned identity: the verification point in world space and
/// the interactable it names.
#[derive(Clone, Debug)]
struct InteractCollider {
    id: u8,
    script: String,
    object: String,
    point: [f32; 3],
}

/// An interactable collider in the world.
struct Collider {
    id: u8,
    /// The door component it belongs to.
    component: usize,
    point: [f32; 3],
}

/// The player interacting: where it stands, whether it is alive and the door permissions it
/// holds (the keycard in hand).
#[derive(Clone, Copy, Debug)]
pub struct Interactor {
    pub position: [f32; 3],
    pub alive: bool,
    /// `GetCombinedPermissions`: `All` in bypass mode.
    pub permissions: u16,
    /// `ServerRoles.BypassMode`: locks do not stop the player (`TryResolveLock`).
    pub bypass: bool,
}

/// What an interaction did, for logs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Interaction {
    Opened(u32),
    Closed(u32),
    Denied(u32),
    Locked(u32),
    AirlockAlarm(u32),
    /// Ignored: no door, too far, busy, or the player cannot interact.
    Ignored,
}

/// `DoorPermissionsPolicy`'s callback, emitted only when the door actually invokes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionFeedback {
    pub required: u16,
    pub success: bool,
    /// The original requester's serialized display signature, when available.
    pub requester: Option<String>,
}

pub struct Doors {
    schema: std::sync::Arc<Schema>,
    /// By (net id, component index).
    /// By net id and component, so the doors of one object are next to each other.
    doors: BTreeMap<(u32, usize), Door>,
    colliders: HashMap<u32, Vec<Collider>>,
    templates: HashMap<u32, ObjectTemplate>,
    releases: HashMap<u32, emergency::Release>,
    crushers: BTreeMap<(u32, usize), crusher::DoorCrusher>,
    checkpoints: HashMap<(u32, usize), Checkpoint>,
    hash: u16,
    /// How many animation visits `update` has performed. Diagnostic for the idle regression test.
    door_update_steps: u64,
    /// Doors with pending animation work. Sorted by `(net_id, component)` so physics writes keep
    /// the same stable order as `Session::sync_door_physics`.
    active_doors: BTreeSet<(u32, usize)>,
    /// Door objects whose `TargetState` changed since `take_changed`.
    changed: Vec<u32>,
    /// The two leaf identities of an airlock; parent copies share the same scene components.
    airlocks: Vec<Airlock>,
    names: HashMap<u32, String>,
    /// The room (prefab instance index) of a door's object.
    rooms: HashMap<u32, usize>,
    room_names: HashMap<u32, String>,
    /// The object's hierarchy path from its prefab instance root (`MapObject::path`). Door
    /// panel paths are emitted relative to this so they match the collision world's collider
    /// paths (which are relative to the room/connector root, not the door's identity root).
    object_paths: HashMap<u32, String>,
    remaining_health: HashMap<(u32, usize), f32>,
    /// Bidirectional `(parent_net_id, child_comp) <-> (child_net_id, root_comp)` links for nested
    /// child `NetworkIdentity` doors (`Checkpoint` sub-doors, `Airlock` leaves).
    mirrors: HashMap<(u32, usize), (u32, usize)>,
    /// `DoorScheduledUnlocker.Entries`: `(remaining_seconds, flags_to_unset)` per door component.
    scheduled_unlocks: HashMap<(u32, usize), (f32, u16)>,
    /// The surface gates' `BlastDoor`s by net id.
    blast: HashMap<u32, BlastDoor>,
    /// Runtime `IScp106PassableDoor.IsScp106Passable` overrides, set by SCP-079's recontainer.
    scp106_passable: HashMap<u32, bool>,
    /// `InteractableCollider.AllInstances` keyed by the door it targets: a collider belongs to
    /// the interactive object, not to the identity that contains it. A panel can therefore sit
    /// on a sibling object (the SCP-330 chamber's panel is on the control desk) and a nested
    /// door's colliders stay reachable through the child identity the client sends. Filled by
    /// `initialize_links`, which needs every spawn's net id.
    colliders_by_door: HashMap<(u32, u8), [f32; 3]>,
    /// Every interact collider of every spawned identity, in world space: its id, the
    /// `InteractableCollider.Target` script and object name, and the verification point.
    /// `rebuild_collider_owners` resolves these onto the door they belong to.
    interact_colliders: HashMap<u32, Vec<InteractCollider>>,
}

/// Result of applying the game's `BreakableDoor.ServerDamage` rules.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DoorDamageResult {
    Ignored,
    Damaged { remaining: f32 },
    Destroyed,
}

/// A door object's collision state, applied to its physics group.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DoorPhysics {
    /// The group's colliders exist (false when every door component is destroyed).
    pub enabled: bool,
    /// `DoorVariant.SetColliders`: closing keeps the colliders triggers until passage is no
    /// longer approved.
    pub trigger: bool,
    /// Animation progress of the most-open leaf (0 = closed pose, 1 = open pose).
    pub progress: f32,
    /// `DoorVariant.GetExactState` of the most-open leaf (destroyed doors read 1).
    /// SCP-096's `CheckDoorHit` skips breakable doors whose exact state is 1 even
    /// while the animation progress is still below 1.
    pub exact: f32,
    // Invalidates the panel pose cache even when exact state and target progress are unchanged.
    pub(crate) pry_elapsed: Option<f32>,
}

/// Deferred door operation queued during `Session` gameplay updates (when `Doors` is owned by the
/// caller of `Session` and flushed immediately afterwards).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DoorOp {
    DamageByNetId {
        net_id: u32,
        damage: f32,
        damage_type: u8,
    },
    ForceOpenBreakable {
        net_id: u32,
    },
    LockdownRoom2176 {
        room: usize,
        lockdown_duration: f32,
    },
    /// `IScp106PassableDoor.IsScp106Passable` on a door object.
    SetScp106Passable {
        door: u32,
        passable: bool,
    },
    /// `DoorVariant.ServerChangeLock` queued by SCP-079's abilities and the recontainer.
    ChangeLock {
        door: u32,
        reason: u16,
        state: bool,
    },
    /// `DoorVariant.ServerChangeLock` on the single component that `TryGetComponent` resolves
    /// (SCP-079's targeted door ability). Unlike a room-wide lock it must not touch the other
    /// leaves of an airlock or the mirrored child of a nested door.
    ChangeLockSingle {
        door: u32,
        reason: u16,
        state: bool,
    },
    /// `DoorVariant.NetworkTargetState` queued by SCP-079's lockdown and the recontainer.
    SetOpen {
        door: u32,
        open: bool,
    },
    /// `Scp079DoorStateChanger`: `DoorVariant.ServerInteract(hub, 0)` with All permissions.
    Scp079Interact {
        owner: ConnectionId,
        door: u32,
    },
    /// `PryableDoor.TryPryGate`: start the pry animation and the door's pry cooldown.
    /// `role` is the prying player's role id (`_preventedRoles` refusal).
    PryGate {
        door: (u32, usize),
        role: i8,
        conn: Option<ConnectionId>,
    },
}

fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let [x, y, z, w] = q;
    let [vx, vy, vz] = v;
    let (tx, ty, tz) = (
        2.0 * (y * vz - z * vy),
        2.0 * (z * vx - x * vz),
        2.0 * (x * vy - y * vx),
    );
    [
        vx + w * tx + (y * tz - z * ty),
        vy + w * ty + (z * tx - x * tz),
        vz + w * tz + (x * ty - y * tx),
    ]
}

/// A translation authored in an identity root's space, in world space: the root scales its
/// children's local positions, so the clip's local travel must be scaled before it is rotated.
fn world_delta(rotation: [f32; 4], scale: [f32; 3], delta: [f32; 3]) -> [f32; 3] {
    rotate(
        rotation,
        [
            delta[0] * scale[0],
            delta[1] * scale[1],
            delta[2] * scale[2],
        ],
    )
}

fn kind_of(schema: &Schema, script: &str) -> Kind {
    let chain: Vec<&str> = schema
        .hierarchy(script)
        .iter()
        .map(|b| b.name.as_str())
        .collect();
    if chain.contains(&"Interactables.Interobjects.CheckpointDoor") {
        Kind::Checkpoint
    } else if chain.contains(&"Interactables.Interobjects.ElevatorDoor")
        || chain.contains(&"Interactables.Interobjects.DummyDoor")
    {
        Kind::NoInteraction
    } else if chain.contains(&"Interactables.Interobjects.BasicDoor") {
        Kind::Basic
    } else {
        Kind::NoInteraction
    }
}

/// `AnimationInterruptThreshold` of the door's class (BasicDoor 0.85, PryableDoor 0.98,
/// ElevatorDoor 0).
fn interrupt_of(schema: &Schema, script: &str) -> f32 {
    let chain: Vec<&str> = schema
        .hierarchy(script)
        .iter()
        .map(|b| b.name.as_str())
        .collect();
    if chain.contains(&"Interactables.Interobjects.ElevatorDoor") {
        INTERRUPT_ELEVATOR
    } else if chain.contains(&"Interactables.Interobjects.PryableDoor") {
        INTERRUPT_PRYABLE
    } else {
        INTERRUPT_BASIC
    }
}

/// Builds the world-space animation model from the extracted identity-root-space data.
/// `spawn_open` is the serialized initial `TargetState`: the authored pose is the open pose for
/// doors that spawn open (SCP-914), so the moveable rest is shifted back to the closed pose.
#[allow(clippy::too_many_arguments)]
fn build_anim(
    schema: &Schema,
    script: &str,
    d: &sl_proto::templates::DoorData,
    world_position: [f32; 3],
    world_rotation: [f32; 4],
    world_scale: [f32; 3],
    spawn_open: bool,
    native_lcz: bool,
) -> Option<DoorAnim> {
    let a = d.animation.as_ref()?;
    let rot = |v: [f32; 3]| world_delta(world_rotation, world_scale, v);
    let state = a.state.as_ref()?;
    Some(DoorAnim {
        open_time: a.open_time.max(0.001),
        close_time: a.close_time.max(0.001),
        panels: a
            .panels
            .iter()
            .map(|p| PanelMotion {
                path: p.path.clone(),
                delta: rot(p.delta),
            })
            .collect(),
        moveable_rest: rot(state.moveable_rest),
        stator_rest: rot(state.stator_rest),
        drive_delta: rot(state.drive_delta),
        min_dis: state.min_dis,
        max_dis: state.max_dis,
        interrupt: interrupt_of(schema, script),
        rest_is_open: spawn_open,
        pry_moveable: state.moveable.clone(),
        pry: if !spawn_open && !d.open_on_prying {
            let root = Affine::from_pose(world_position, world_rotation)
                .then(&Affine::scaling(world_scale));
            a.pry.as_ref().and_then(|pry| {
                let close = &a.compiled_curves.as_ref()?.close;
                let usable_clip = |clip: &sl_proto::templates::DoorCompiledClip| {
                    clip.clip_duration.is_finite()
                        && clip.clip_duration > 0.0
                        && clip.speed.is_finite()
                        && clip.speed > 0.0
                        && clip.bindings.iter().all(|b| b.attribute == 1)
                };
                if !usable_clip(close)
                    || !usable_clip(&pry.clip)
                    || !pry.clip.transition_duration.is_finite()
                    || pry.clip.transition_duration < 0.0
                    || !pry.exit_time.is_finite()
                    || !(0.0..=1.0).contains(&pry.exit_time)
                    || !pry.exit_duration.is_finite()
                    || pry.exit_duration < 0.0
                    || !pry.close_offset.is_finite()
                    || !(0.0..=1.0).contains(&pry.close_offset)
                    || a.panels.is_empty()
                {
                    return None;
                }
                let motion = NativePryAnimation {
                    root,
                    close: close.clone(),
                    data: pry.clone(),
                };
                let end = motion.duration();
                (end.is_finite()
                    && end > 0.0
                    && a.panels
                        .iter()
                        .all(|panel| motion.delta(0.0, &panel.path).is_some()))
                .then_some(motion)
            })
        } else {
            None
        },
        native: if native_lcz && !spawn_open {
            a.compiled_curves.as_ref().and_then(|curves| {
                let path = &state.moveable;
                let supported = [&curves.open, &curves.close].iter().all(|clip| {
                    a.panels.iter().all(|panel| {
                        crate::door_curves::position(clip, &panel.path, 0.0).is_some()
                            && crate::door_curves::rotation(clip, &panel.path, 0.0).is_some()
                    })
                });
                supported.then(|| NativeDoorAnimation {
                    curves: curves.clone(),
                    root: Affine::from_pose(world_position, world_rotation)
                        .then(&Affine::scaling(world_scale)),
                    moveable_path: path.clone(),
                    moveable_rest: state.moveable_rest,
                    stator_rest: state.stator_rest,
                })
            })
        } else {
            None
        },
    })
}

/// A door's spawn-placement candidate (`CompatibleDoors` for the pinata).
#[derive(Clone, Copy, Debug)]
pub struct BreakableDoor {
    /// The `DoorVariant` transform position.
    pub position: [f32; 3],
    /// `transform.forward`.
    pub forward: [f32; 3],
    /// `transform.right`.
    pub right: [f32; 3],
    /// The room (prefab instance index) of the door's object.
    pub room: Option<usize>,
}

impl Doors {
    pub fn new(schema: std::sync::Arc<Schema>) -> Self {
        Self {
            schema,
            doors: BTreeMap::new(),
            colliders: HashMap::new(),
            templates: HashMap::new(),
            releases: HashMap::new(),
            crushers: BTreeMap::new(),
            checkpoints: HashMap::new(),
            hash: function_hash(CMD_SERVER_INTERACT),
            door_update_steps: 0,
            active_doors: BTreeSet::new(),
            changed: Vec::new(),
            airlocks: Vec::new(),
            names: HashMap::new(),
            rooms: HashMap::new(),
            room_names: HashMap::new(),
            object_paths: HashMap::new(),
            remaining_health: HashMap::new(),
            mirrors: HashMap::new(),
            scheduled_unlocks: HashMap::new(),
            blast: HashMap::new(),
            scp106_passable: HashMap::new(),
            colliders_by_door: HashMap::new(),
            interact_colliders: HashMap::new(),
        }
    }

    /// The command this module handles.
    pub fn command_hash(&self) -> u16 {
        self.hash
    }

    pub fn set_names(&mut self, names: HashMap<u32, String>) {
        self.names = names;
    }

    /// `WallableSmallNodeRoomConnector.Network_syncBitmask`: the wall panels `ServerDetectWalls`
    /// activated. The SyncVar hook `UpdateMask` shows/hides the panels on the client.
    pub fn set_wall_bitmask(&mut self, world: &mut World, net_id: u32, bitmask: u8) {
        let Some(t) = self.templates.get(&net_id) else {
            return;
        };
        let Some(component) = t.behaviour_index(WALLABLE_CONNECTOR) else {
            return;
        };
        self.set_var(world, net_id, component, "_syncBitmask", vec![bitmask]);
    }

    /// `DoorEventOpenerExtension.Trigger`: warhead events apply throughout the facility
    /// except `WarheadStart`, which PB2 skips for doors in `FacilityZone.Surface`.
    pub fn warhead_event(
        &mut self,
        world: &mut World,
        start: bool,
        isolate: bool,
        lock_gates: bool,
        zone_of: impl Fn([f32; 3]) -> i32,
    ) {
        let keys: Vec<_> = self
            .doors
            .iter()
            .filter(|(_, d)| d.event_opener)
            .map(|(k, _)| *k)
            .collect();
        for key in keys {
            if self.locks_of(world, key) & lock::SPECIAL_DOOR_FEATURE != 0 {
                continue;
            }
            if !start {
                self.change_lock_of(world, key, lock::WARHEAD, false);
                self.change_lock_of(world, key, lock::ISOLATION, false);
                continue;
            }
            if self
                .doors
                .get(&key)
                .is_some_and(|d| zone_of(d.position) == crate::zones::zone::SURFACE)
            {
                continue;
            }
            if isolate
                && self
                    .doors
                    .get(&key)
                    .is_some_and(|d| d.kind == Kind::Checkpoint)
            {
                self.change_lock_of(world, key, lock::ISOLATION, true);
                continue;
            }
            let pryable = self
                .templates
                .get(&key.0)
                .and_then(|t| t.behaviours.get(key.1))
                .is_some_and(|b| {
                    self.schema
                        .hierarchy(&b.script)
                        .iter()
                        .any(|c| c.name == "Interactables.Interobjects.PryableDoor")
                });
            let gate = self.names.get(&key.0).is_some_and(|s| s.contains("GATE"));
            if lock_gates || !pryable || !gate {
                self.set_target_state(world, key, true);
                self.change_lock_of(world, key, lock::WARHEAD, true);
            }
        }
        for index in 0..self.airlocks.len() {
            self.airlocks[index].warhead_in_progress = start;
            let doors = self.airlocks[index].doors.clone();
            let target_a = if start {
                self.airlocks[index].target_a
            } else {
                !self.airlocks[index].target_a
            };
            self.airlocks[index].target_a = target_a;
            for (side, keys) in doors.iter().enumerate() {
                for &key in keys {
                    self.change_lock_of(world, key, lock::WARHEAD, start);
                    if start {
                        self.set_target_state(world, key, true);
                    } else {
                        let target = if side == 0 { !target_a } else { target_a };
                        self.set_target_state(world, key, target);
                    }
                }
            }
        }
    }

    /// `AlphaWarheadController.OnConfigReloaded`: while the countdown runs, every pryable
    /// gate follows the new `lock_gates_on_countdown` (locked open, or unlocked).
    pub fn warhead_gates_reloaded(&mut self, world: &mut World, lock_gates: bool) {
        let keys: Vec<_> = self
            .doors
            .keys()
            .copied()
            .filter(|(id, i)| {
                self.templates
                    .get(id)
                    .and_then(|t| t.behaviours.get(*i))
                    .is_some_and(|b| {
                        self.schema
                            .hierarchy(&b.script)
                            .iter()
                            .any(|c| c.name == "Interactables.Interobjects.PryableDoor")
                    })
            })
            .collect();
        for key in keys {
            if lock_gates {
                self.set_target_state(world, key, true);
            }
            self.change_lock_of(world, key, lock::WARHEAD, lock_gates);
        }
    }

    /// `AlphaWarheadController.Detonate`: lift doors retain the Warhead opening lock.
    pub fn lock_elevators_for_warhead(&mut self, world: &mut World) {
        let keys: Vec<_> = self
            .doors
            .keys()
            .copied()
            .filter(|(id, i)| {
                self.templates
                    .get(id)
                    .and_then(|t| t.behaviours.get(*i))
                    .is_some_and(|b| b.elevator.is_some())
            })
            .collect();
        for key in keys {
            self.change_lock_of(world, key, lock::WARHEAD, true);
        }
    }

    /// `AirlockController.EventTriggerred(DeconFinish)` closes and permanently locks both leaves.
    pub fn decontamination_finished(&mut self, world: &mut World) {
        for index in 0..self.airlocks.len() {
            let doors = self.airlocks[index].doors.clone();
            self.airlocks[index].doors_locked = true;
            self.airlocks[index].timer = 65535.0;
            for key in doors.iter().flatten().copied() {
                self.change_lock_of(world, key, lock::DECONT_LOCKDOWN, true);
                self.set_target_state(world, key, false);
            }
        }
    }

    /// Registers the doors and colliders of a spawned map object.
    pub fn add(
        &mut self,
        net_id: u32,
        t: &ObjectTemplate,
        world_position: [f32; 3],
        world_rotation: [f32; 4],
    ) {
        let mut any = false;
        for (i, b) in t.behaviours.iter().enumerate() {
            let Some(d) = &b.door else { continue };
            any = true;
            // `BasicDoor.Start` applies the serialized TargetState to the Animator immediately,
            // so a door spawns settled at its initial pose (no opening animation on spawn).
            let target_state_index = b.sync_var_index("TargetState");
            let destroyed_index = b.sync_var_index("_destroyed");
            let cached_target_bytes = target_state_index
                .filter(|&idx| idx < b.state.sync_vars.len())
                .map(|idx| b.state.sync_vars.get(idx).to_vec());
            let cached_destroyed_bytes = destroyed_index
                .filter(|&idx| idx < b.state.sync_vars.len())
                .map(|idx| b.state.sync_vars.get(idx).to_vec());
            let initial_open = cached_target_bytes
                .as_deref()
                .is_some_and(|bytes| bytes.first().is_some_and(|v| *v != 0));
            let initial_destroyed = cached_destroyed_bytes
                .as_deref()
                .is_some_and(|bytes| bytes.first() == Some(&1));
            let anim = build_anim(
                &self.schema,
                &b.script,
                d,
                world_position,
                world_rotation,
                t.local_scale,
                initial_open,
                t.object == "LCZ BreakableDoor",
            );
            // Never drop existing animation or collider motion for the timing fallback.
            let roller_timing = if anim.is_none() {
                RollerTiming::from_behaviour(b)
            } else {
                None
            };
            let playback = anim
                .as_ref()
                .and_then(|a| a.native.as_ref())
                .map(|_| crate::door_curves::Playback::settled(initial_open));
            self.doors.insert(
                (net_id, i),
                Door {
                    kind: kind_of(&self.schema, &b.script),
                    permissions: d.permissions,
                    require_all: d.require_all,
                    cooldown: d.cooldown,
                    anim_cooldown: 0.0,
                    denied_cooldown: 0.0,
                    pry_block_mask: d.pry_block_mask,
                    pry_anim_duration: d.pry_anim_duration,
                    open_on_prying: d.open_on_prying,
                    prevented_roles: d.prevented_roles.clone(),
                    pry_positions: d.pry_positions,
                    pry_cooldown: 0.0,
                    is_being_pried: false,
                    pry_elapsed: None,
                    open_for: initial_open.then_some(f32::INFINITY),
                    event_opener: d.event_opener,
                    bypass_2176: d.bypass_2176,
                    ignore_lockdowns: d.ignore_lockdowns,
                    scp106_passable: d.scp106_passable,
                    scp106_restrict_locked: d.scp106_restrict_locked,
                    position: world_position,
                    portal_position: crate::geometry::add(
                        world_position,
                        rotate(world_rotation, d.local_position),
                    ),
                    forward: rotate(world_rotation, [0.0, 0.0, 1.0]),
                    max_health: d.max_health,
                    ignored_damage_sources: d.ignored_damage_sources,
                    damageable: d.damageable,
                    anim,
                    spawn_open: initial_open,
                    progress: if initial_open { 1.0 } else { 0.0 },
                    anim_target: Some(initial_open),
                    playback,
                    target_state_index,
                    destroyed_index,
                    cached_target_bytes,
                    cached_destroyed_bytes,
                    target: initial_open,
                    destroyed: initial_destroyed,
                    closing_trigger: false,
                    anim_pending: false,
                    roller_timing,
                },
            );
            self.register_crusher(
                (net_id, i),
                b,
                world_position,
                world_rotation,
                t.local_scale,
            );
            if !d.sub_doors.is_empty() {
                let prefix = format!("{}/", b.path);
                let sub_doors = d
                    .sub_doors
                    .iter()
                    .filter_map(|name| {
                        t.behaviours.iter().position(|s| {
                            s.door.is_some()
                                && s.path.starts_with(&prefix)
                                && s.path.rsplit('/').next() == Some(name.as_str())
                        })
                    })
                    .collect();
                self.checkpoints.insert(
                    (net_id, i),
                    Checkpoint {
                        sub_doors,
                        open_loop_time: d.open_loop_time,
                        warning_time: d.warning_time,
                        remaining: 0.0,
                        sequence: IDLE,
                    },
                );
            }
        }
        for (i, b) in t.behaviours.iter().enumerate() {
            let Some(blast) = &b.blast else { continue };
            // An ancestor identity lists the same component below its root; only the identity
            // that owns it (path == its own name) drives the leaves.
            if b.path.contains('/') || self.blast.contains_key(&net_id) {
                continue;
            }
            // `BlastDoor` declares `_isOpen = true`: the gates spawn open between rounds.
            let open = b
                .sync_var_index("_isOpen")
                .and_then(|idx| b.state.sync_vars.get(idx).first().copied())
                .is_some_and(|v| v != 0);
            self.blast.insert(
                net_id,
                BlastDoor {
                    component: i,
                    anim: BlastDoorAnim {
                        open_time: blast.open_time.max(0.001),
                        close_time: blast.close_time.max(0.001),
                        panels: blast
                            .panels
                            .iter()
                            .map(|p| PanelMotion {
                                path: p.path.clone(),
                                delta: world_delta(world_rotation, t.local_scale, p.delta),
                            })
                            .collect(),
                    },
                    open,
                    progress: if open { 1.0 } else { 0.0 },
                },
            );
            any = true;
        }
        if !any {
            return;
        }
        // `InteractableCollider.transform.position`: the extracted point is in identity-root
        // space with the root's scale ignored, so the local scale applies before the rotation.
        let world_point = |p: [f32; 3]| -> [f32; 3] {
            let scaled = [
                p[0] * t.local_scale[0],
                p[1] * t.local_scale[1],
                p[2] * t.local_scale[2],
            ];
            let offset = rotate(world_rotation, scaled);
            std::array::from_fn(|k| world_position[k] + offset[k])
        };
        let collider_id = |c: &sl_proto::templates::ColliderData| {
            c.elevator_panel
                .as_ref()
                .filter(|panel| !panel.internal)
                .map_or(c.collider_id, |panel| {
                    crate::elevators::exterior_panel_id(world_point(panel.position)[1])
                })
        };
        let colliders = t
            .colliders
            .iter()
            .filter_map(|c| {
                let target = c.target.as_ref()?;
                let component = t.behaviours.iter().position(|b| {
                    b.script == target.script
                        && b.path.rsplit('/').next() == Some(target.object.as_str())
                })?;
                Some(Collider {
                    id: collider_id(c),
                    component,
                    point: world_point(c.point),
                })
            })
            .collect();
        self.colliders.insert(net_id, colliders);
        let interact: Vec<InteractCollider> = t
            .colliders
            .iter()
            .filter_map(|c| {
                let target = c.target.as_ref()?;
                Some(InteractCollider {
                    id: collider_id(c),
                    script: target.script.clone(),
                    object: target.object.clone(),
                    point: world_point(c.point),
                })
            })
            .collect();
        self.interact_colliders.insert(net_id, interact);
        self.templates.insert(net_id, t.clone());
    }

    /// The room (prefab instance index) of a door object, for `RoomTPCommand`.
    pub fn set_room(&mut self, net_id: u32, room: usize) {
        self.rooms.insert(net_id, room);
    }

    /// `DoorVariant.RequesterLogSignature` uses the registered room enum when unnamed.
    pub fn set_room_name(&mut self, net_id: u32, name: &str) {
        self.room_names.insert(net_id, name.to_owned());
    }

    /// The object's hierarchy path from its prefab instance root (`MapObject::path`), so door
    /// panel paths can be emitted relative to the same root the collision world uses.
    pub fn set_object_path(&mut self, net_id: u32, path: String) {
        self.object_paths.insert(net_id, path);
    }

    /// Apply `BreakableDoor.ServerDamage` (or `CheckpointDoor.ServerDamage` forwarding to its
    /// `SubDoors`); `damage_type` is a `DoorDamageType` flag from schema.
    pub fn apply_damage(
        &mut self,
        world: &mut World,
        net_id: u32,
        component: usize,
        damage: f32,
        damage_type: u8,
    ) -> DoorDamageResult {
        let key = (net_id, component);
        if let Some(sub_doors) = self.checkpoints.get(&key).map(|c| c.sub_doors.clone()) {
            let mut any_damaged = false;
            for &sub in &sub_doors {
                any_damaged |= self.apply_damage_leaf(world, (net_id, sub), damage, damage_type)
                    != DoorDamageResult::Ignored;
            }
            if !any_damaged {
                return DoorDamageResult::Ignored;
            }
            if sub_doors
                .iter()
                .all(|&sub| self.destroyed(world, (net_id, sub)))
            {
                return DoorDamageResult::Destroyed;
            }
            // CheckpointDoor.RemainingHealth averages every damageable child, not just
            // the doors hit by this damage source. Destroyed leaves retain overkill.
            let (total, count) = sub_doors
                .into_iter()
                .filter_map(|sub| {
                    let child = (net_id, sub);
                    let max = self.doors.get(&child)?.max_health?;
                    Some(self.remaining_health.get(&child).copied().unwrap_or(max))
                })
                .fold((0.0, 0), |(sum, count), hp| (sum + hp, count + 1));
            return DoorDamageResult::Damaged {
                remaining: total / count as f32,
            };
        }
        self.apply_damage_leaf(world, key, damage, damage_type)
    }

    fn apply_damage_leaf(
        &mut self,
        world: &mut World,
        key: (u32, usize),
        damage: f32,
        damage_type: u8,
    ) -> DoorDamageResult {
        let (net_id, component) = key;
        let Some(door) = self.doors.get(&key) else {
            return DoorDamageResult::Ignored;
        };
        let Some(max_health) = door.max_health.filter(|_| door.damageable) else {
            return DoorDamageResult::Ignored;
        };
        if !damage.is_finite()
            || damage <= 0.0
            || damage_type == 0
            || door.ignored_damage_sources & u32::from(damage_type) != 0
            || self
                .get_var(world, net_id, component, "_destroyed")
                .is_some_and(|v| v.first() == Some(&1))
        {
            return DoorDamageResult::Ignored;
        }
        let next_hp = {
            let hp = self
                .remaining_health
                .entry(key)
                .or_insert_with(|| max_health);
            *hp -= damage;
            *hp
        };
        let peer = self.mirrors.get(&key).copied();
        if let Some(peer) = peer {
            self.remaining_health.insert(peer, next_hp);
        }
        if next_hp <= 0.0 {
            self.mark_destroyed(world, key);
            if let Some(peer) = peer {
                self.mark_destroyed(world, peer);
            }
            DoorDamageResult::Destroyed
        } else {
            DoorDamageResult::Damaged { remaining: next_hp }
        }
    }

    fn mark_destroyed(&mut self, world: &mut World, key: (u32, usize)) {
        self.set_var(world, key.0, key.1, "_destroyed", vec![1]);
        if !self.changed.contains(&key.0) {
            self.changed.push(key.0);
        }
        // The broken door's panels are gone: the pose reads fully open and nothing triggers.
        // `poll_sync_state` mirrors the byte into the cache and applies exactly those rules.
        self.poll_sync_state(world, key);
        for airlock in &mut self.airlocks {
            if airlock.doors.iter().flatten().any(|&door| door == key) {
                airlock.disabled = true;
            }
        }
    }

    /// Apply `BreakableDoor.ServerRepair` (or `CheckpointDoor.ServerRepair`); destroyed doors
    /// return to their extracted maximum health.
    pub fn repair(&mut self, world: &mut World, net_id: u32, component: usize) -> bool {
        let key = (net_id, component);
        if let Some(sub_doors) = self.checkpoints.get(&key).map(|c| c.sub_doors.clone()) {
            let mut any = false;
            for sub in sub_doors {
                any |= self.repair_leaf(world, (net_id, sub));
            }
            return any;
        }
        self.repair_leaf(world, key)
    }

    fn repair_leaf(&mut self, world: &mut World, key: (u32, usize)) -> bool {
        let (net_id, component) = key;
        let Some(door) = self.doors.get(&key) else {
            return false;
        };
        let Some(max_health) = door.max_health.filter(|_| door.damageable) else {
            return false;
        };
        if !self
            .get_var(world, net_id, component, "_destroyed")
            .is_some_and(|v| v.first() == Some(&1))
        {
            return false;
        }
        self.mark_repaired(world, key, max_health);
        if let Some(&peer) = self.mirrors.get(&key) {
            self.mark_repaired(world, peer, max_health);
        }
        // AirlockController.AirlockDisabled belongs to the scene and survives
        // BreakableDoor.ServerRepair, even when both leaves are healthy again.
        true
    }

    fn mark_repaired(&mut self, world: &mut World, key: (u32, usize), max_health: f32) {
        self.set_var(world, key.0, key.1, "_destroyed", vec![0]);
        if !self.changed.contains(&key.0) {
            self.changed.push(key.0);
        }
        self.remaining_health.insert(key, max_health);
        // The repaired door returns to its target pose; a target that was ignored while broken
        // is retried by `poll_sync_state` re-arming `anim_pending`.
        self.poll_sync_state(world, key);
    }

    /// Damage the root `IDamageableDoor` component on `net_id` (used by physics collider `owner`
    /// hits from firearms, `ParticleDisruptor`, `Jailbird` and explosions).
    pub fn damage_by_net_id(
        &mut self,
        world: &mut World,
        net_id: u32,
        damage: f32,
        damage_type: u8,
    ) -> DoorDamageResult {
        let Some(component) = self.root_door_component(net_id) else {
            return DoorDamageResult::Ignored;
        };
        self.apply_damage(world, net_id, component, damage, damage_type)
    }

    /// `ChargeFireModeModule`: hitting a `BreakableDoor` forces `NetworkTargetState = true`.
    pub fn force_open_breakable(&mut self, world: &mut World, net_id: u32) -> bool {
        let Some(component) = self.root_door_component(net_id) else {
            return false;
        };
        let is_breakable = self
            .templates
            .get(&net_id)
            .and_then(|t| t.behaviours.get(component))
            .is_some_and(|b| {
                self.schema
                    .hierarchy(&b.script)
                    .iter()
                    .any(|c| c.name == "Interactables.Interobjects.BreakableDoor")
            });
        if !is_breakable || self.destroyed(world, (net_id, component)) {
            return false;
        }
        self.set_target_state(world, (net_id, component), true);
        true
    }

    fn root_door_component(&self, net_id: u32) -> Option<usize> {
        self.templates
            .get(&net_id)?
            .behaviours
            .iter()
            .position(|b| b.door.is_some() && !b.path.contains('/'))
    }

    /// `DoorScheduledUnlocker.UnlockLater(time, flagsToUnlock)`.
    pub fn unlock_later(&mut self, key: (u32, usize), time: f32, flags_to_unset: u16) {
        if self.doors.contains_key(&key) {
            let entry = (time.max(0.0), flags_to_unset);
            self.scheduled_unlocks.insert(key, entry);
            if let Some(&peer) = self.mirrors.get(&key) {
                self.scheduled_unlocks.insert(peer, entry);
            }
        }
    }

    /// `Scp2176Projectile.ServerLockdown` for all doors belonging to `room` (`DoorVariant.DoorsByRoom`
    /// probes the 4 `[±1, 1, 0]` / `[0, 1, ±1]` offsets around each root door's position).
    pub fn lockdown_room_2176(
        &mut self,
        world: &mut World,
        room: usize,
        lockdown_duration: f32,
        warhead_in_progress: bool,
        room_at: impl Fn([f32; 3]) -> Option<usize>,
    ) {
        const REGISTER_OFFSETS: [[f32; 3]; 4] = [
            [1.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0],
            [0.0, 1.0, 1.0],
            [0.0, 1.0, -1.0],
        ];
        let mut keys: Vec<(u32, usize)> = self
            .doors
            .iter()
            .filter_map(|(&key, door)| {
                let main = self
                    .templates
                    .get(&key.0)
                    .and_then(|t| t.behaviours.get(key.1))
                    .is_some_and(|b| !b.path.contains('/'));
                if !main || door.ignore_lockdowns {
                    return None;
                }
                let in_room = self.rooms.get(&key.0) == Some(&room)
                    || REGISTER_OFFSETS.iter().any(|off| {
                        room_at(std::array::from_fn(|k| door.position[k] + off[k])) == Some(room)
                    });
                in_room.then_some(key)
            })
            .collect();
        keys.sort_unstable();
        for key in keys {
            let active = self.locks_of(world, key);
            let open = self.target_state(world, key);
            let bypass_2176 = self.doors[&key].bypass_2176;
            if !open && active & (lock::LOCKDOWN_079 | lock::LOCKDOWN_2176 | lock::REGULAR_079) != 0
            {
                self.unlock_later(key, 0.0, lock::LOCKDOWN_2176);
                if !bypass_2176 {
                    self.set_target_state(world, key, true);
                }
                continue;
            }
            // DoorLockUtils.GetMode: CanClose or ScpOverride (i.e. None, Isolation, Regular079, Lockdown079).
            let can_lock_2176 = active == 0
                || (active & FULL_LOCK == 0
                    && (active & SCP_OVERRIDE != 0
                        || (active & CAN_OPEN_ONLY == 0 && active & CAN_CLOSE_ONLY != 0)));
            if can_lock_2176 {
                self.change_lock_of(world, key, lock::LOCKDOWN_2176, true);
                self.unlock_later(key, lockdown_duration, lock::LOCKDOWN_2176);
                if !warhead_in_progress {
                    self.set_target_state(world, key, false);
                }
            }
        }
    }

    /// Links nested child door behaviours on parent `NetworkIdentity` objects to their spawned
    /// child `NetworkIdentity` counterparts so `TargetState`, `ActiveLocks`, `_destroyed` and
    /// `remaining_health` stay synchronized regardless of which `net_id` is targeted.
    pub fn initialize_links(&mut self, owners: &HashMap<(usize, String), u32>) {
        for ((instance, path), net_id) in owners {
            let Some(t) = self.templates.get(net_id) else {
                continue;
            };
            let prefix = format!("{}/", t.object);
            for (i, b) in t.behaviours.iter().enumerate() {
                if b.door.is_none() {
                    continue;
                }
                let Some(suffix) = b.path.strip_prefix(&prefix) else {
                    continue;
                };
                if let Some(&leaf) = owners.get(&(*instance, format!("{path}/{suffix}")))
                    && let Some(lt) = self.templates.get(&leaf)
                    && let Some(leaf_i) = lt
                        .behaviours
                        .iter()
                        .position(|lb| lb.door.is_some() && !lb.path.contains('/'))
                {
                    self.mirrors.insert((*net_id, i), (leaf, leaf_i));
                    self.mirrors.insert((leaf, leaf_i), (*net_id, i));
                }
            }
        }
        self.rebuild_collider_owners();
    }

    /// `InteractableCollider.AllInstances`: every interact collider is reachable through the door
    /// it targets. A collider on a nested door that sits outside that door's own identity (the
    /// SCP-330 chamber's control-desk panel) is re-keyed onto the child identity, which is the
    /// net id the client sends (`InteractionCoordinator.ClientInteract` addresses
    /// `component.Target.netIdentity`, not the object that carries the collider).
    fn rebuild_collider_owners(&mut self) {
        self.colliders_by_door.clear();
        let mut own: Vec<((u32, u8), [f32; 3])> = Vec::new();
        let mut mirrored: Vec<((u32, u8), [f32; 3])> = Vec::new();
        let mut ids: Vec<u32> = self.interact_colliders.keys().copied().collect();
        ids.sort_unstable();
        for net_id in ids {
            // The template and its colliders are read together: the registry must not borrow
            // `self` mutably while walking them.
            let Some(t) = self.templates.get(&net_id) else {
                continue;
            };
            let behaviours = t.behaviours.clone();
            for c in self.interact_colliders.get(&net_id).into_iter().flatten() {
                let Some(component) = behaviours.iter().position(|b| {
                    b.door.is_some()
                        && b.script == c.script
                        && b.path.rsplit('/').next() == Some(c.object.as_str())
                }) else {
                    continue;
                };
                // The authoritative object is the nested identity's own spawn when the door is
                // listed below another identity's root; the parent's copy only fills gaps, so a
                // nested door keeps its own recorded point.
                if behaviours[component].path.contains('/') {
                    if let Some(&leaf) = self.mirrors.get(&(net_id, component)) {
                        mirrored.push(((leaf.0, c.id), c.point));
                    }
                } else {
                    own.push(((net_id, c.id), c.point));
                }
            }
        }
        // `AllInstances[key][id] = this`: a later collider wins for the same id. The door's own
        // copy is inserted last, so a collider listed under both the door's identity and an
        // ancestor keeps the point recorded on the door itself.
        for (key, point) in mirrored.into_iter().chain(own) {
            self.colliders_by_door.insert(key, point);
        }
    }

    /// Connect each controller to its leaf identities and initialize complementary states.
    pub fn initialize_airlocks(
        &mut self,
        world: &mut World,
        owners: &HashMap<(usize, String), u32>,
    ) {
        self.initialize_links(owners);
        for ((instance, path), net_id) in owners {
            let Some(t) = self.templates.get(net_id) else {
                continue;
            };
            for b in &t.behaviours {
                let Some(a) = &b.airlock else { continue };
                let Some((duration, cooldown)) = a.lockdown_duration.zip(a.lockdown_cooldown)
                else {
                    continue;
                };
                let Some(controller_component) = t
                    .behaviours
                    .iter()
                    .position(|candidate| candidate.script == b.script && candidate.path == b.path)
                else {
                    continue;
                };
                let mut pair: [Vec<(u32, usize)>; 2] = Default::default();
                for (side, name) in a.doors.iter().enumerate() {
                    if let Some(&leaf) = owners.get(&(*instance, format!("{path}/{name}")))
                        && let Some(lt) = self.templates.get(&leaf)
                        && let Some(i) = lt
                            .behaviours
                            .iter()
                            .position(|b| b.door.is_some() && !b.path.contains('/'))
                    {
                        pair[side].push((leaf, i));
                    }
                    if let Some(i) = t
                        .behaviours
                        .iter()
                        .position(|b| b.door.is_some() && b.path == format!("{}/{name}", t.object))
                    {
                        pair[side].push((*net_id, i));
                    }
                }
                if pair.iter().all(|side| side.len() == 2) {
                    self.airlocks.push(Airlock {
                        controller: (*net_id, controller_component),
                        doors: pair,
                        duration: duration.abs(),
                        cooldown: cooldown.abs(),
                        timer: 0.0,
                        target_a: false,
                        doors_locked: false,
                        warhead_in_progress: false,
                        disabled: false,
                    });
                }
            }
        }
        // AirlockController.Update starts with A open and B closed.
        for airlock in self.airlocks.clone() {
            for (side, keys) in airlock.doors.iter().enumerate() {
                for &key in keys {
                    self.set_target_state(world, key, side == 0);
                }
            }
        }
    }

    /// The world point the server verifies an interact collider against, when the collider is
    /// registered by the door it targets (diagnostics and tests).
    pub fn interaction_point(&self, net_id: u32, collider_id: u8) -> Option<[f32; 3]> {
        self.colliders_by_door
            .get(&(net_id, collider_id))
            .copied()
            .or_else(|| {
                self.colliders
                    .get(&net_id)?
                    .iter()
                    .find(|c| c.id == collider_id)
                    .map(|c| c.point)
            })
    }

    pub(crate) fn nearest_interaction_id(&self, net_id: u32, player: [f32; 3]) -> Option<u8> {
        self.colliders_by_door
            .iter()
            .filter_map(|(&(owner, id), &point)| (owner == net_id).then_some((id, point)))
            .chain(
                self.colliders
                    .get(&net_id)
                    .into_iter()
                    .flatten()
                    .map(|c| (c.id, c.point)),
            )
            .min_by(|a, b| {
                crate::geometry::sqr_distance(player, a.1)
                    .total_cmp(&crate::geometry::sqr_distance(player, b.1))
            })
            .map(|(id, _)| id)
    }

    /// Reads the `(net id, component)` written by `NetworkWriterExtensions.WriteNetworkBehaviour`.
    /// A null reference or trailing bytes are refused.
    pub fn pry_gate_ref(payload: &[u8]) -> Option<(u32, usize)> {
        let mut r = NetworkReader::new(payload);
        let net_id = r.read_u32().ok()?;
        if net_id == 0 {
            return None;
        }
        let component = r.read_u8().ok()?;
        if r.remaining() != 0 {
            return None;
        }
        Some((net_id, usize::from(component)))
    }

    /// Snapshot of a spawned `PryableDoor` for the `Scp096PrygateAbility` command and its
    /// `TryPryGate` call. The caller holds `Session`, not `Doors`, so it validates against this.
    pub fn pryable_gate_at(&self, world: &World, key: (u32, usize)) -> Option<PryableGate> {
        let door = self.doors.get(&key)?;
        let behaviour = self.templates.get(&key.0)?.behaviours.get(key.1)?;
        if !self
            .schema
            .hierarchy(&behaviour.script)
            .iter()
            .any(|c| c.name == "Interactables.Interobjects.PryableDoor")
        {
            return None;
        }
        Some(PryableGate {
            net_id: key.0,
            component: key.1 as u8,
            position: door.position,
            target_state: self.target_state(world, key),
            exact_state: door.exact_state(self.destroyed(world, key)),
            can_pry: self.can_pry_gate(world, key),
            pry_positions: door.pry_positions,
            prevented_roles: door.prevented_roles.clone(),
        })
    }

    /// Every spawned `PryableDoor`, for the `Session` cache used by SCP-096's pry command.
    pub fn pryable_gates<'a>(&'a self, world: &'a World) -> impl Iterator<Item = PryableGate> + 'a {
        self.doors
            .keys()
            .filter_map(|&key| self.pryable_gate_at(world, key))
    }

    /// Resolve a `PryableDoor` reference written by `NetworkWriterExtensions.WriteNetworkBehaviour`
    /// and snapshot the state `Scp096PrygateAbility.ServerProcessCmd` validates. A null reference,
    /// a wrong component index, a non-pryable door or trailing bytes are refused.
    pub fn pryable_gate(&self, world: &World, payload: &[u8]) -> Option<PryableGate> {
        Self::pry_gate_ref(payload).and_then(|key| self.pryable_gate_at(world, key))
    }

    fn can_pry_gate(&self, world: &World, key: (u32, usize)) -> bool {
        let Some(door) = self.doors.get(&key) else {
            return false;
        };
        if door.pry_block_mask != 0 && self.locks_of(world, key) & door.pry_block_mask != 0 {
            return false;
        }
        // PryableDoor.AllowInteracting defers to BasicDoor while its own cooldown is idle;
        // BasicDoor also requires no pending (blocked) animation refresh.
        door.pry_cooldown <= 0.0 && door.anim_cooldown <= 0.0 && !door.anim_pending
    }

    /// `PryableDoor.TryPryGate`: refuse prevented roles, check the serialized
    /// block mask and `AllowInteracting(null, 0)`, then send `RpcPryGate`,
    /// start the pry cooldown, and open the door when `_openOnPrying` is set.
    pub fn try_pry_gate(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        key: (u32, usize),
        now: f64,
        player_role: i8,
    ) -> bool {
        let Some(door) = self.doors.get(&key) else {
            return false;
        };
        if door.prevented_roles.contains(&player_role) {
            return false;
        }
        if !self.can_pry_gate(world, key) {
            return false;
        }
        let duration = door.pry_anim_duration;
        let open = door.open_on_prying;
        self.rpc(world, server, key, PRY_GATE, Vec::new(), now);
        let Some(door) = self.doors.get_mut(&key) else {
            return false;
        };
        door.pry_cooldown = duration;
        door.is_being_pried = true;
        if open {
            self.set_target_state(world, key, true);
        } else if !door.destroyed
            && !door.target
            && door.anim.as_ref().is_some_and(|a| a.pry.is_some())
        {
            door.pry_elapsed = Some(0.0);
        }
        true
    }

    /// Doors with these permissions: net id, collider id, and verification point.
    pub fn interaction_points(&self, permissions: u16) -> Vec<(u32, u8, [f32; 3])> {
        let mut out = Vec::new();
        for (net_id, t) in &self.templates {
            let Some(component) = t
                .behaviours
                .iter()
                .position(|b| b.door.is_some() && !b.path.contains('/'))
            else {
                continue;
            };
            let Some(door) = self.doors.get(&(*net_id, component)) else {
                continue;
            };
            if door.permissions != permissions || door.kind == Kind::NoInteraction {
                continue;
            }
            if let Some(c) = self
                .colliders
                .get(net_id)
                .and_then(|cs| cs.iter().find(|c| c.component == component))
            {
                out.push((*net_id, c.id, c.point));
            }
        }
        out.sort_by_key(|(id, _, _)| *id);
        out
    }

    /// Alarm-button colliders for registered airlock controllers.
    pub fn airlock_interaction_points(&self) -> Vec<(u32, u8, [f32; 3])> {
        self.airlocks
            .iter()
            .filter_map(|a| {
                self.colliders
                    .get(&a.controller.0)?
                    .iter()
                    .find(|c| c.component == a.controller.1)
                    .map(|c| (a.controller.0, c.id, c.point))
            })
            .collect()
    }

    /// The sequence of the checkpoint on an object (`CheckpointDoor.CurSequence`).
    pub fn checkpoint_sequence(&self, net_id: u32) -> Option<u8> {
        self.checkpoints
            .iter()
            .find(|((n, _), _)| *n == net_id)
            .map(|(_, c)| c.sequence)
    }

    /// The `TargetState` of the door named by a `CmdServerInteract` payload, for card
    /// providers whose permissions depend on the requester. `None` for an unknown door.
    pub fn interaction_target_state(&self, world: &World, payload: &[u8]) -> Option<bool> {
        let mut r = NetworkReader::new(payload);
        let net_id = r.read_u32().ok()?;
        let _ = r.read_u8().ok()?;
        if r.remaining() != 0 {
            return None;
        }
        let component = self
            .templates
            .get(&net_id)?
            .behaviours
            .iter()
            .position(|b| b.door.is_some() && !b.path.contains('/'))?;
        Some(self.target_state(world, (net_id, component)))
    }

    /// `TargetState` of every door component of an object.
    pub fn target_states(&self, world: &World, net_id: u32) -> Vec<bool> {
        let mut keys: Vec<(u32, usize)> = self.keys_of(net_id).collect();
        keys.sort();
        keys.into_iter()
            .map(|k| self.target_state(world, k))
            .collect()
    }

    /// Opens or closes every door component of an object (`NetworkTargetState`), e.g. elevator
    /// floor doors moved by their chamber.
    pub fn set_open(&mut self, world: &mut World, net_id: u32, open: bool) {
        let keys: Vec<(u32, usize)> = self.keys_of(net_id).collect();
        for k in keys {
            self.set_target_state(world, k, open);
        }
    }

    /// Every door component, ordered by object and component.
    pub fn ra_doors(&self, world: &World) -> Vec<DoorInfo> {
        let mut keys: Vec<(u32, usize)> = self.doors.keys().copied().collect();
        keys.sort_unstable();
        keys.into_iter()
            .map(|key| {
                let d = &self.doors[&key];
                let main = self
                    .templates
                    .get(&key.0)
                    .and_then(|t| t.behaviours.get(key.1))
                    .is_some_and(|b| !b.path.contains('/'));
                DoorInfo {
                    net_id: key.0,
                    component: key.1,
                    name: self.names.get(&key.0).cloned(),
                    main,
                    open: self.target_state(world, key),
                    locks: self.locks_of(world, key),
                    card_required: d.permissions > 0,
                    position: d.position,
                    forward: d.forward,
                    room: self.rooms.get(&key.0).copied(),
                    damageable: d.damageable && d.max_health.is_some(),
                }
            })
            .collect()
    }

    /// The doors `SafeLocationFinder.GetLocations` may offer as pocket exits
    /// (`Scp106PocketExitFinder.ValidateDoor`): a `BasicDoor` whose nametag is not
    /// `ESCAPE_FINAL`, that needs no permissions and has at least two interactable colliders.
    /// `room_at` is `RoomUtils.TryGetRoom`, for the `RegisterRooms` probes.
    pub fn exit_finder_doors(&self, room_at: impl Fn(Vec3) -> Option<usize>) -> Vec<ExitDoor> {
        /// `DoorVariant.RegisterRooms` probes.
        const REGISTER_OFFSETS: [[f32; 3]; 4] = [
            [1.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0],
            [0.0, 1.0, 1.0],
            [0.0, 1.0, -1.0],
        ];
        let mut keys: Vec<(u32, usize)> = self.doors.keys().copied().collect();
        keys.sort_unstable();
        keys.into_iter()
            .filter_map(|key| {
                let door = &self.doors[&key];
                // `dv is BasicDoor`: checkpoints derive from `DoorVariant`, so they are out.
                if door.kind != Kind::Basic {
                    return None;
                }
                if self
                    .names
                    .get(&key.0)
                    .is_some_and(|name| name == "ESCAPE_FINAL")
                {
                    return None;
                }
                if door.permissions != 0 {
                    return None;
                }
                let colliders = self.colliders.get(&key.0).map_or(0, |list| {
                    list.iter().filter(|c| c.component == key.1).count()
                });
                if colliders < 2 {
                    return None;
                }
                let mut rooms: Vec<usize> = self.rooms.get(&key.0).copied().into_iter().collect();
                for offset in REGISTER_OFFSETS {
                    let probe: Vec3 = std::array::from_fn(|i| door.portal_position[i] + offset[i]);
                    if let Some(room) = room_at(probe)
                        && !rooms.contains(&room)
                    {
                        rooms.push(room);
                    }
                }
                Some(ExitDoor {
                    position: door.portal_position,
                    forward: door.forward,
                    rooms,
                })
            })
            .collect()
    }

    /// `DoorVariant.NetworkTargetState` of one door component.
    pub fn set_component_open(&mut self, world: &mut World, key: (u32, usize), open: bool) {
        if self.doors.contains_key(&key) {
            self.set_target_state(world, key, open);
        }
    }

    /// `DoorVariant.ServerChangeLock` of one door component.
    pub fn change_component_lock(
        &mut self,
        world: &mut World,
        key: (u32, usize),
        reason: u16,
        state: bool,
    ) {
        if self.doors.contains_key(&key) {
            self.change_lock_of(world, key, reason, state);
        }
    }

    /// The door components of an object, in component order.
    fn keys_of(&self, net_id: u32) -> impl Iterator<Item = (u32, usize)> + '_ {
        self.doors
            .range((net_id, 0)..=(net_id, usize::MAX))
            .map(|(&key, _)| key)
    }

    /// `ActiveLocks` of every door component of an object, in component order.
    pub fn component_locks(&self, world: &World, net_id: u32) -> Vec<u16> {
        let mut keys: Vec<(u32, usize)> = self.keys_of(net_id).collect();
        keys.sort_unstable_by_key(|k| k.1);
        keys.into_iter()
            .map(|key| self.locks_of(world, key))
            .collect()
    }

    /// `ActiveLocks` of an object's doors, combined.
    pub fn locks(&self, world: &World, net_id: u32) -> u16 {
        self.keys_of(net_id)
            .map(|key| self.locks_of(world, key))
            .fold(0, |a, b| a | b)
    }

    /// One door component's state for SCP-079's validation (`Scp079DoorAbility`): the locks,
    /// the target state, destroyed, checkpoint, `IgnoreLockdowns` and the rooms it belongs to
    /// (`DoorVariant.Rooms`: the object's room plus the ±1-offset probes of `RegisterRooms`).
    pub fn scp079_view(
        &self,
        world: &World,
        net_id: u32,
        room_at: impl Fn([f32; 3]) -> Option<usize>,
    ) -> Option<crate::scp079::DoorViewRooms> {
        const REGISTER_OFFSETS: [[f32; 3]; 4] = [
            [1.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0],
            [0.0, 1.0, 1.0],
            [0.0, 1.0, -1.0],
        ];
        let key = self.keys_of(net_id).min()?;
        let door = &self.doors[&key];
        let mut rooms: Vec<usize> = self.rooms.get(&net_id).copied().into_iter().collect();
        for off in REGISTER_OFFSETS {
            if let Some(room) = room_at(std::array::from_fn(|k| door.position[k] + off[k]))
                && !rooms.contains(&room)
            {
                rooms.push(room);
            }
        }
        Some(crate::scp079::DoorViewRooms {
            locks: self.locks_of(world, key),
            open: self.target_state(world, key),
            destroyed: self.destroyed(world, key),
            checkpoint: door.kind == Kind::Checkpoint,
            ignore_lockdowns: door.ignore_lockdowns,
            rooms,
        })
    }

    /// The door's required permission flags and animation state (`Scp079DoorStateChanger`
    /// costs and the lockdown's `GetExactState` check).
    pub fn scp079_door_info(&self, world: &World, net_id: u32) -> Option<(u16, f32)> {
        let key = self.keys_of(net_id).min()?;
        let door = &self.doors[&key];
        Some((
            door.permissions,
            door.exact_state(self.destroyed(world, key)),
        ))
    }

    /// Every door object with its SCP-079 view (the lockdown and the recontainer iterate these).
    pub fn scp079_doors(
        &self,
        world: &World,
        room_at: impl Fn([f32; 3]) -> Option<usize> + Copy,
    ) -> Vec<(u32, crate::scp079::DoorViewRooms, f32)> {
        let mut ids: Vec<u32> = self.doors.keys().map(|(n, _)| *n).collect();
        ids.sort_unstable();
        ids.dedup();
        ids.into_iter()
            .filter_map(|id| {
                let view = self.scp079_view(world, id, room_at)?;
                let (_, exact) = self.scp079_door_info(world, id)?;
                Some((id, view, exact))
            })
            .collect()
    }

    /// The object's `transform.forward` of a door (the protection reward's local z axis).
    pub fn door_forward(&self, net_id: u32) -> Option<[f32; 3]> {
        let key = self.keys_of(net_id).min()?;
        Some(self.doors[&key].forward)
    }

    /// `Scp079DoorStateChanger`: only `BasicDoor` subclasses accept `ServerInteract` (the
    /// native handler resolves the `DoorVariant` on the identity's own GameObject; elevator
    /// doors and dummies are `NoInteraction`).
    pub fn scp079_interactable(&self, net_id: u32) -> bool {
        self.keys_of(net_id)
            .any(|key| self.doors[&key].kind == Kind::Basic)
    }

    /// `Scp079DoorStateChanger`: `DoorVariant.ServerInteract(hub, 0)` with SCP-079's All
    /// permissions, without the distance check (the camera is the viewpoint). Returns the
    /// interaction; the caller pays the cost only when the state changed.
    pub fn scp079_interact(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        net_id: u32,
        now: f64,
    ) -> Interaction {
        let Some(t) = self.templates.get(&net_id) else {
            return Interaction::Ignored;
        };
        let Some(component) = t
            .behaviours
            .iter()
            .position(|b| b.door.is_some() && !b.path.contains('/'))
        else {
            return Interaction::Ignored;
        };
        self.server_interact(
            world,
            server,
            (net_id, component),
            permission::ALL,
            false,
            true,
            now,
        )
    }

    /// `Timed173PryableDoor`: after `TimeMark` (25 s) of the round the special lock is lifted,
    /// and with SCP-173 in the round (`SmartOpen`) the door opens. Returns the doors opened.
    pub fn unlock_timed_173(&mut self, world: &mut World, scp173_alive: bool) -> usize {
        let keys: Vec<(u32, usize)> = self
            .templates
            .iter()
            .flat_map(|(n, t)| {
                t.behaviours
                    .iter()
                    .enumerate()
                    .filter(|(_, b)| b.script == "Interactables.Interobjects.Timed173PryableDoor")
                    .map(move |(i, _)| (*n, i))
            })
            .collect();
        let mut opened = 0;
        for (net_id, component) in keys {
            let locks = self.locks_of(world, (net_id, component));
            self.set_var(
                world,
                net_id,
                component,
                "ActiveLocks",
                (locks & !lock::SPECIAL_DOOR_FEATURE).to_le_bytes().to_vec(),
            );
            if scp173_alive {
                self.set_target_state(world, (net_id, component), true);
                opened += 1;
            }
        }
        opened
    }

    /// The room (prefab instance index) of a door's object, for the elevator list.
    pub fn room(&self, net_id: u32) -> Option<usize> {
        self.rooms.get(&net_id).copied()
    }

    /// `IScp106PassableDoor.IsScp106Passable` on a door object: the recontainer sets this on the
    /// containment gates when every generator is engaged.
    pub fn set_scp106_passable(&mut self, net_id: u32, passable: bool) {
        self.scp106_passable.insert(net_id, passable);
    }

    /// `DoorVariant.ServerChangeLock` on every door component of an object.
    pub fn change_lock(&mut self, world: &mut World, net_id: u32, reason: u16, state: bool) {
        let keys: Vec<(u32, usize)> = self.keys_of(net_id).collect();
        for key in keys {
            self.change_lock_of(world, key, reason, state);
        }
    }

    /// `DoorVariant.ServerChangeLock` on the first `DoorVariant` of an object, as the game's
    /// `TryGetComponent<DoorVariant>` resolves SCP-079's targeted door. No mirror propagation:
    /// the native handler changes only that component's `NetworkActiveLocks`.
    pub fn change_lock_single_first(
        &mut self,
        world: &mut World,
        net_id: u32,
        reason: u16,
        state: bool,
    ) {
        if let Some(key) = self.keys_of(net_id).min_by_key(|k| k.1) {
            self.change_lock_single(world, key, reason, state);
        }
    }

    fn change_lock_of(&mut self, world: &mut World, key: (u32, usize), reason: u16, state: bool) {
        self.change_lock_single(world, key, reason, state);
        if let Some(&peer) = self.mirrors.get(&key) {
            self.change_lock_single(world, peer, reason, state);
        }
    }

    fn change_lock_single(
        &mut self,
        world: &mut World,
        key: (u32, usize),
        reason: u16,
        state: bool,
    ) {
        let locks = self.locks_of(world, key);
        let new = if state {
            locks | reason
        } else {
            locks & !reason
        };
        if new != locks {
            self.set_var(
                world,
                key.0,
                key.1,
                "ActiveLocks",
                new.to_le_bytes().to_vec(),
            );
        }
    }

    /// `DoorEventOpenerExtension.TriggerAction`: every door with the extension reacts, unless
    /// a special feature locks it. `zone_of` is `Vector3.GetZone`.
    pub fn trigger_event(
        &mut self,
        world: &mut World,
        event: OpenerEvent,
        zone_of: impl Fn([f32; 3]) -> i32,
    ) {
        let mut keys: Vec<(u32, usize)> = self
            .doors
            .iter()
            .filter(|(_, d)| d.event_opener)
            .map(|(k, _)| *k)
            .collect();
        keys.sort();
        for key in keys {
            if self.locks_of(world, key) & lock::SPECIAL_DOOR_FEATURE != 0 {
                continue;
            }
            let Some(door) = self.doors.get(&key) else {
                continue;
            };
            if zone_of(door.position) != crate::zones::zone::LIGHT_CONTAINMENT {
                continue;
            }
            let checkpoint = door.kind == Kind::Checkpoint;
            match event {
                OpenerEvent::DeconEvac => {
                    self.set_target_state(world, key, true);
                    if checkpoint {
                        self.change_lock_of(world, key, lock::DECONT_EVACUATE, true);
                    }
                }
                OpenerEvent::DeconFinish => {
                    self.set_target_state(world, key, false);
                    self.change_lock_of(world, key, lock::DECONT_EVACUATE, false);
                    self.change_lock_of(world, key, lock::DECONT_LOCKDOWN, true);
                }
                OpenerEvent::DeconReset => {
                    self.change_lock_of(world, key, lock::DECONT_EVACUATE, false);
                    self.change_lock_of(world, key, lock::DECONT_LOCKDOWN, false);
                }
            }
        }
    }

    /// Door objects whose state changed since the last call, and whether they are open now.
    pub fn take_changed(&mut self, world: &World) -> Vec<(u32, bool)> {
        let changed = std::mem::take(&mut self.changed);
        changed
            .into_iter()
            .map(|n| {
                let destroyed = self
                    .doors
                    .keys()
                    .filter(|(net_id, _)| *net_id == n)
                    .any(|&key| self.destroyed(world, key));
                (
                    n,
                    destroyed || self.target_states(world, n).into_iter().any(|o| o),
                )
            })
            .collect()
    }

    /// Every door object and whether it is open (any of its door components).
    pub fn open_states(&self, world: &World) -> Vec<(u32, bool)> {
        let mut states: HashMap<u32, bool> = HashMap::new();
        for &key in self.doors.keys() {
            let open = self.destroyed(world, key) || self.target_state(world, key);
            *states.entry(key.0).or_default() |= open;
        }
        states.into_iter().collect()
    }

    /// The animated panels of every door object: `(panel hierarchy path from the identity root,
    /// closed -> open world translation, authored-pose offset from closed)`. The collision world
    /// matches these against its colliders' paths to ride the panels with the animation progress.
    /// Doors that spawn open (SCP-914) carry a `-delta` base so progress 0 is the closed pose.
    pub fn panel_motions(&self) -> HashMap<u32, Vec<(String, Vec3, Vec3)>> {
        let mut out: HashMap<u32, Vec<(String, Vec3, Vec3)>> = HashMap::new();
        for (&(net_id, component), door) in &self.doors {
            let Some(anim) = &door.anim else { continue };
            // A nested identity and its parent can both carry the same leaf; only the copy on
            // the object itself contributes panels (the mirror shares the same colliders).
            let duplicate = self.mirrors.get(&(net_id, component)).is_some_and(|_| {
                self.templates[&net_id].behaviours[component]
                    .path
                    .contains('/')
            });
            if duplicate {
                continue;
            }
            let Some(t) = self.templates.get(&net_id) else {
                continue;
            };
            let behaviour_path = &t.behaviours[component].path;
            // Collider paths are relative to the prefab instance (room/connector) root, while
            // the behaviour path is relative to the door's identity root. Rebase it onto the
            // object's full identity path (its parent in the room) so the panel paths match the
            // colliders. For a connector door the identity path is just the object name, so the
            // behaviour path is already correct.
            let prefix = match self
                .object_paths
                .get(&net_id)
                .and_then(|p| p.rsplit_once('/'))
            {
                Some((parent, _)) => format!("{parent}/{behaviour_path}"),
                None => behaviour_path.clone(),
            };
            let entry = out.entry(net_id).or_default();
            for panel in &anim.panels {
                let full = format!("{prefix}/{}", panel.path);
                // Doors that spawn open author their colliders at the open pose: shift the
                // closed pose back by one delta so progress 0 places them closed.
                let panel_base = if door.spawn_open {
                    [-panel.delta[0], -panel.delta[1], -panel.delta[2]]
                } else {
                    [0.0; 3]
                };
                if !entry.iter().any(|(p, _, _)| *p == full) {
                    entry.push((full, panel.delta, panel_base));
                }
            }
        }
        for (&net_id, blast) in &self.blast {
            let Some(t) = self.templates.get(&net_id) else {
                continue;
            };
            let behaviour_path = &t.behaviours[blast.component].path;
            let prefix = match self
                .object_paths
                .get(&net_id)
                .and_then(|p| p.rsplit_once('/'))
            {
                Some((parent, _)) => format!("{parent}/{behaviour_path}"),
                None => behaviour_path.clone(),
            };
            let entry = out.entry(net_id).or_default();
            for panel in &blast.anim.panels {
                let full = format!("{prefix}/{}", panel.path);
                // The prefab authors the leaves at the closed pose, so no base offset: progress
                // 0 is the authored pose and progress 1 slides them into their pockets.
                if !entry.iter().any(|(p, _, _)| *p == full) {
                    entry.push((full, panel.delta, [0.0; 3]));
                }
            }
        }
        out
    }

    /// Evaluated panel motions, when complete locally extracted native curves are available.
    pub fn native_panel_affines(&self, net_id: u32) -> Option<Vec<(String, Affine)>> {
        let (&key, door) = self.doors.iter().find(|((id, _), door)| {
            *id == net_id && (door.pry_elapsed.is_some() || door.playback.is_some())
        })?;
        let anim = door.anim.as_ref()?;
        let template = self.templates.get(&net_id)?;
        let behaviour_path = &template.behaviours[key.1].path;
        let prefix = match self
            .object_paths
            .get(&net_id)
            .and_then(|p| p.rsplit_once('/'))
        {
            Some((parent, _)) => format!("{parent}/{behaviour_path}"),
            None => behaviour_path.clone(),
        };
        anim.panels
            .iter()
            .map(|panel| {
                let motion = if let Some((_, pry, elapsed)) = door.pry_pose() {
                    Affine::translation(pry.delta(elapsed, &panel.path)?)
                } else {
                    let native = anim.native.as_ref()?;
                    let (source_open, source_time, target_open, target_time, weight) =
                        door.playback.as_ref()?.state(&native.curves);
                    let clip = |open| {
                        if open {
                            &native.curves.open
                        } else {
                            &native.curves.close
                        }
                    };
                    crate::door_curves::leaf_motion(
                        native.root,
                        &native.curves.close,
                        clip(source_open),
                        source_time,
                        clip(target_open),
                        target_time,
                        weight,
                        &panel.path,
                    )?
                };
                Some((format!("{prefix}/{}", panel.path), motion))
            })
            .collect()
    }

    /// One door object's collision state for the physics world: whether its panels are triggers
    /// (closing), its animation progress, and whether the whole group is disabled (destroyed).
    /// A checkpoint combines its sub doors: the most-open leaf drives the shared panels.
    pub fn physics_state(&self, world: &World, net_id: u32) -> DoorPhysics {
        if let Some(blast) = self.blast.get(&net_id) {
            // The leaves are always solid; only their pose animates. No closing trigger phase:
            // `BlastDoor` has no `SetColliders`.
            return DoorPhysics {
                enabled: true,
                trigger: false,
                progress: blast.progress,
                exact: blast.progress,
                pry_elapsed: None,
            };
        }
        let mut progress: f32 = 0.0;
        let mut exact: f32 = 0.0;
        let mut trigger = false;
        let mut any = false;
        let mut all_destroyed = true;
        let mut pry_elapsed = None::<f32>;
        let mut keys: Vec<(u32, usize)> = self.keys_of(net_id).collect();
        keys.sort();
        for key in keys {
            let Some(door) = self.doors.get(&key) else {
                continue;
            };
            // The parent copy of a nested leaf shares the child's colliders; skip it so the
            // child's own animation drives the panels.
            if self
                .mirrors
                .get(&key)
                .is_some_and(|_| self.templates[&key.0].behaviours[key.1].path.contains('/'))
            {
                continue;
            }
            let destroyed = self.destroyed(world, key);
            any = true;
            all_destroyed &= destroyed;
            progress = progress.max(door.progress);
            exact = exact.max(door.exact_state(destroyed));
            trigger |= door.colliders_trigger(destroyed);
            if let Some(elapsed) = door.pry_elapsed {
                pry_elapsed = Some(pry_elapsed.map_or(elapsed, |current| current.max(elapsed)));
            }
        }
        DoorPhysics {
            enabled: !any || !all_destroyed,
            trigger,
            progress,
            exact,
            pry_elapsed,
        }
    }

    pub(crate) fn fog_portals(&self) -> impl Iterator<Item = ((u32, usize), [f32; 3])> + '_ {
        self.doors.iter().filter_map(|(&key, door)| {
            // A nested network identity and its parent can both carry the same leaf.
            let duplicate = self
                .mirrors
                .get(&key)
                .is_some_and(|_| self.templates[&key.0].behaviours[key.1].path.contains('/'));
            (!duplicate).then_some((key, door.portal_position))
        })
    }

    /// Whether SCP-244 fog passes through a door: `DoorVariant.IsConsideredOpen()`, the same gate
    /// `Scp244DeployablePickup.UpdateConditions` uses. A leaf that has just left the frame holds
    /// the fog back until it clears the considered-open threshold.
    pub fn fog_portal_open(&self, world: &World, key: (u32, usize)) -> bool {
        // `CheckpointDoor.IsConsideredOpen`: any sub door. A checkpoint's own component carries
        // the sub doors, so resolve it first.
        if let Some(checkpoint) = self.checkpoints.get(&key) {
            return checkpoint
                .sub_doors
                .iter()
                .any(|&index| self.fog_portal_open(world, (key.0, index)));
        }
        let Some(door) = self.doors.get(&key) else {
            return false;
        };
        door.considered_open(self.destroyed(world, key))
    }

    /// `IScp106PassableDoor.IsScp106Passable` of a door object: passable unless it restricts
    /// SCP-106 while locked (`_restrict106WhileLocked && ActiveLocks != 0` → `TargetState`).
    fn scp106_passable_now(&self, world: &World, key: (u32, usize), door: &Door) -> bool {
        // The recontainer only sets `IsScp106Passable` on doors implementing the
        // interface; the runtime override never applies to other door types.
        if !door.scp106_passable {
            return false;
        }
        if let Some(&passable) = self.scp106_passable.get(&key.0) {
            return passable;
        }
        if door.scp106_restrict_locked && self.locks_of(world, key) != 0 {
            return self.target_state(world, key);
        }
        true
    }

    /// The passable doors (`SafeLocationFinder.GetLocations` over `IScp106PassableDoor`s):
    /// `(net id, portal position, room)` for the atlas destination search. Nested duplicates
    /// are skipped like `fog_portals`.
    pub fn passable_106_doors(&self, world: &World) -> Vec<(u32, [f32; 3], usize)> {
        let mut out = Vec::new();
        for (&key, door) in &self.doors {
            let duplicate = self
                .mirrors
                .get(&key)
                .is_some_and(|_| self.templates[&key.0].behaviours[key.1].path.contains('/'));
            if duplicate || !self.scp106_passable_now(world, key, door) {
                continue;
            }
            if let Some(&room) = self.rooms.get(&key.0) {
                out.push((key.0, door.portal_position, room));
            }
        }
        out.sort_by_key(|&(net_id, _, room)| (net_id, room));
        out.dedup_by_key(|entry| (entry.0, entry.2));
        out
    }

    /// `Scp106MovementModule.GetSlowdownFromCollider` for a door object: `Some(exact state)`
    /// when the door is passable for SCP-106 right now, else `None` (the collider blocks).
    pub fn passable_106_exact_state(&self, world: &World, net_id: u32) -> Option<f32> {
        let mut best: Option<f32> = None;
        for (&key, door) in &self.doors {
            if key.0 != net_id || !self.scp106_passable_now(world, key, door) {
                continue;
            }
            let exact = door.exact_state(self.destroyed(world, key));
            best = Some(best.map_or(exact, |b: f32| b.max(exact)));
        }
        best
    }

    /// Hunter's Atlas door candidates for one destination room
    /// (`Scp106HuntersAtlasAbility.ValidateDestinationDoor`): passable doors whose
    /// `DoorVariant.Rooms` (the `RegisterRooms` probes 1 m either side of the portal)
    /// contain the room. Returns (net id, portal position) in component order.
    pub fn atlas_candidate_doors(
        &self,
        world: &World,
        room: usize,
        room_at: impl Fn([f32; 3]) -> Option<usize>,
    ) -> Vec<(u32, [f32; 3])> {
        let mut keys: Vec<(u32, usize)> = self.doors.keys().copied().collect();
        keys.sort_unstable();
        let mut out: Vec<(u32, [f32; 3])> = Vec::new();
        for key in keys {
            let Some(door) = self.doors.get(&key) else {
                continue;
            };
            if self
                .mirrors
                .get(&key)
                .is_some_and(|_| self.templates[&key.0].behaviours[key.1].path.contains('/'))
            {
                continue;
            }
            if !self.scp106_passable_now(world, key, door) {
                continue;
            }
            let probes = [
                [1.0, 0.0, 0.0],
                [-1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.0, -1.0],
            ];
            let registered = probes
                .iter()
                .any(|off| room_at(crate::geometry::add(door.portal_position, *off)) == Some(room));
            if registered && !out.iter().any(|(id, _)| *id == key.0) {
                out.push((key.0, door.portal_position));
            }
        }
        out
    }

    /// Whether any door component is registered under this net id (the
    /// `TryGetComponentInParent<DoorVariant>` test of a collider's group).
    pub fn has_door(&self, net_id: u32) -> bool {
        self.keys_of(net_id).next().is_some()
    }

    /// Damageable door components and positions for firearm/explosion collision routing.
    pub fn damageable_components(&self) -> Vec<(u32, usize, [f32; 3])> {
        self.doors
            .iter()
            .filter_map(|(&(net_id, component), door)| {
                (door.damageable && door.max_health.is_some()).then_some((
                    net_id,
                    component,
                    door.position,
                ))
            })
            .collect()
    }

    /// `Scp956Pinata.TryGetSpawnPos`'s `CompatibleDoors`: every intact breakable door with its
    /// `DoorVariant` transform pose and room.
    pub fn breakables(&self, world: &World) -> Vec<BreakableDoor> {
        self.doors
            .iter()
            .filter(|((net_id, component), door)| {
                door.damageable
                    && door.max_health.is_some()
                    && !self.destroyed(world, (*net_id, *component))
            })
            .map(|((net_id, _), door)| {
                let forward = door.forward;
                BreakableDoor {
                    position: door.portal_position,
                    forward,
                    // transform.right = forward rotated -90 degrees about y.
                    right: [forward[2], 0.0, -forward[0]],
                    room: self.rooms.get(net_id).copied(),
                }
            })
            .collect()
    }

    pub fn len(&self) -> usize {
        self.doors.len()
    }

    /// Every door object's net id (with duplicates removed by the caller).
    pub fn object_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.doors
            .keys()
            .map(|(n, _)| *n)
            .chain(self.blast.keys().copied())
    }

    /// The surface gates' blast doors: net id, `BlastDoor.IsOpen` and animation progress.
    pub fn blast_doors(&self) -> Vec<(u32, bool, f32)> {
        let mut out: Vec<(u32, bool, f32)> = self
            .blast
            .iter()
            .map(|(&net_id, blast)| (net_id, blast.open, blast.progress))
            .collect();
        out.sort_unstable_by_key(|b| b.0);
        out
    }

    /// Drives every blast door's `IsOpen` bool. Only the warhead uses it in a round (it shuts
    /// them before the detonation, and they spawn open again next round); the animator reaches
    /// both poses, so the same call opens them again.
    pub fn set_blast_doors_open(&mut self, open: bool) {
        for blast in self.blast.values_mut() {
            blast.open = open;
        }
    }

    /// `AlphaWarheadController.ServerUpdateDetonationTime` shuts every `BlastDoor` two seconds
    /// before the detonation. `warhead::Panels` writes the `_isOpen` SyncVar (the client's
    /// animator follows it); this starts the server-side travel of the leaves' colliders.
    pub fn close_blast_doors(&mut self) {
        self.set_blast_doors_open(false);
    }

    /// One door component's animation state: `(progress, exact state, colliders are triggers)`.
    /// For tests and diagnostics.
    pub fn animation_state(&self, world: &World, key: (u32, usize)) -> Option<(f32, f32, bool)> {
        let door = self.doors.get(&key)?;
        let destroyed = self.destroyed(world, key);
        Some((
            door.progress,
            door.exact_state(destroyed),
            door.colliders_trigger(destroyed),
        ))
    }

    /// The animation model of a door component (timings and panel travel), for tests.
    pub fn animation(&self, key: (u32, usize)) -> Option<&DoorAnim> {
        self.doors.get(&key)?.anim.as_ref()
    }

    /// Diagnostic counter: how many doors were visited for animation work by `update`.
    pub fn door_update_steps(&self) -> u64 {
        self.door_update_steps
    }

    pub fn is_empty(&self) -> bool {
        self.doors.is_empty()
    }

    /// Refresh the cached `TargetState`/`_destroyed` from encoded SyncVar bytes. Comparing bytes
    /// rather than dirty bits covers every mutation path: the generated setters, direct writes to
    /// the public `sync_vars` field and a full `SyncVars` replacement all change the bytes.
    fn poll_sync_state(&mut self, world: &World, key: (u32, usize)) -> bool {
        let indices = self
            .doors
            .get(&key)
            .map(|d| (d.target_state_index, d.destroyed_index));
        let (Some((target_index, destroyed_index)), Some(object)) = (indices, world.get(key.0))
        else {
            return false;
        };
        let Some(component) = object.components.get(key.1) else {
            return false;
        };
        let vars = &component.state().sync_vars;
        let target_bytes = target_index
            .filter(|&i| i < vars.len())
            .map(|i| vars.get(i));
        let destroyed_bytes = destroyed_index
            .filter(|&i| i < vars.len())
            .map(|i| vars.get(i));
        let target = target_bytes.is_some_and(|b| b.first().is_some_and(|v| *v != 0));
        let destroyed = destroyed_bytes.is_some_and(|b| b.first() == Some(&1));

        let mut woke = false;
        if let Some(d) = self.doors.get_mut(&key) {
            if d.cached_target_bytes.as_deref() != target_bytes {
                d.cached_target_bytes = target_bytes.map(<[u8]>::to_vec);
            }
            if d.cached_destroyed_bytes.as_deref() != destroyed_bytes {
                d.cached_destroyed_bytes = destroyed_bytes.map(<[u8]>::to_vec);
            }
            if d.target != target {
                d.target = target;
                woke = true;
                d.open_for = target.then_some(0.0);
                if d.anim_target != Some(target) {
                    d.anim_pending = true;
                }
            }
            if d.destroyed != destroyed {
                d.destroyed = destroyed;
                woke = true;
                if destroyed {
                    d.pry_elapsed = None;
                    // BreakableDoor.TargetStateChanged ignores changes while destroyed.
                    d.progress = d.anim.as_ref().map_or(1.0, |a| a.pose(true));
                    d.closing_trigger = false;
                    d.anim_pending = false;
                } else {
                    // Back from the dead: retry a target that was ignored during destruction.
                    let pose = d.anim_target.unwrap_or(false);
                    d.progress = d
                        .anim
                        .as_ref()
                        .map_or(if pose { 1.0 } else { 0.0 }, |a| a.pose(pose));
                    d.closing_trigger = false;
                    if d.anim_target != Some(d.target) {
                        d.anim_pending = true;
                    }
                }
            }
        }
        if woke {
            self.active_doors.insert(key);
        }
        woke
    }

    /// Timers (`Update`): scheduled unlocks, animation and denial cooldowns.
    pub fn update(&mut self, world: &mut World, dt: f32) {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::DOORS);
        self.tick_releases(world, dt);
        if !self.scheduled_unlocks.is_empty() {
            let mut due = Vec::new();
            self.scheduled_unlocks.retain(|&key, (remaining, flags)| {
                *remaining -= dt;
                if *remaining <= 0.0 {
                    due.push((key, *flags));
                    false
                } else {
                    true
                }
            });
            due.sort_by_key(|(key, _)| *key);
            for (key, flags) in due {
                self.change_lock_of(world, key, flags, false);
            }
        }
        let keys: Vec<(u32, usize)> = self.doors.keys().copied().collect();
        for key in keys {
            self.poll_sync_state(world, key);
            let Some(d) = self.doors.get_mut(&key) else {
                continue;
            };
            // Timers keep running for every door: a cooldown or `open_for` must not freeze just
            // because the animation has settled.
            d.anim_cooldown = (d.anim_cooldown - dt).max(0.0);
            d.denied_cooldown = (d.denied_cooldown - dt).max(0.0);
            // PryableDoor.Update only clears the flag when a positive cooldown expires.
            // A zero-duration pry still sets the flag, but it does not keep animation active.
            if d.pry_cooldown > 0.0 {
                d.pry_cooldown = (d.pry_cooldown - dt).max(0.0);
                if d.pry_cooldown == 0.0 {
                    d.is_being_pried = false;
                }
            }
            if let Some(t) = &mut d.open_for {
                *t += dt;
            }
            if d.needs_update() {
                self.active_doors.insert(key);
            } else {
                self.active_doors.remove(&key);
            }
        }
        let anim_keys: Vec<(u32, usize)> = self.active_doors.iter().copied().collect();
        for key in anim_keys {
            self.door_update_steps += 1;
            let Some(d) = self.doors.get_mut(&key) else {
                self.active_doors.remove(&key);
                continue;
            };
            let (target, destroyed) = (d.target, d.destroyed);
            if !destroyed {
                d.step_animation(dt, Some(target), destroyed);
            }
            if !d.needs_update() {
                self.active_doors.remove(&key);
            }
        }
        // `BlastDoor` has no `TargetState`: its leaves move whenever `_isOpen` differs from the
        // pose they reached. The warhead only ever shuts them (until the round restarts).
        for blast in self.blast.values_mut() {
            let target = if blast.open { 1.0 } else { 0.0 };
            let duration = if blast.open {
                blast.anim.open_time
            } else {
                blast.anim.close_time
            };
            let step = dt / duration;
            if blast.progress < target {
                blast.progress = (blast.progress + step).min(target);
            } else if blast.progress > target {
                blast.progress = (blast.progress - step).max(target);
            }
        }
        let keys: Vec<(u32, usize)> = self.checkpoints.keys().copied().collect();
        for key in keys {
            self.update_checkpoint(world, key, dt);
        }
        for index in 0..self.airlocks.len() {
            let keys_to_unlock = {
                let airlock = &mut self.airlocks[index];
                if airlock.timer > -airlock.cooldown {
                    airlock.timer -= dt;
                    if airlock.doors_locked && airlock.timer <= 0.0 {
                        airlock.doors_locked = false;
                        Some((airlock.doors.clone(), airlock.target_a))
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some((doors, target_a)) = keys_to_unlock {
                for (side, keys) in doors.iter().enumerate() {
                    for key in keys.iter().copied() {
                        self.change_lock_of(world, key, lock::SPECIAL_DOOR_FEATURE, false);
                        self.set_target_state(
                            world,
                            key,
                            if side == 0 { target_a } else { !target_a },
                        );
                    }
                }
            }
        }
    }

    pub(crate) fn target_state(&self, world: &World, (net_id, component): (u32, usize)) -> bool {
        self.get_var(world, net_id, component, "TargetState")
            .is_some_and(|b| b[0] != 0)
    }

    fn locks_of(&self, world: &World, (net_id, component): (u32, usize)) -> u16 {
        self.get_var(world, net_id, component, "ActiveLocks")
            .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
    }

    /// `NetworkTargetState = value`; the animation then blocks interaction for its cooldown
    /// (`TryApplyNewStateAnimation`).
    fn set_target_state(&mut self, world: &mut World, key: (u32, usize), value: bool) {
        self.set_target_state_single(world, key, value);
        if let Some(&peer) = self.mirrors.get(&key) {
            self.set_target_state_single(world, peer, value);
        }
    }

    fn set_target_state_single(
        &mut self,
        world: &mut World,
        (net_id, component): (u32, usize),
        value: bool,
    ) {
        if self.target_state(world, (net_id, component)) == value {
            // A no-op still has to notice an external write that changed only the cached bytes.
            self.poll_sync_state(world, (net_id, component));
            return;
        }
        self.set_var(world, net_id, component, "TargetState", vec![value as u8]);
        if !self.changed.contains(&net_id) {
            self.changed.push(net_id);
        }
        self.poll_sync_state(world, (net_id, component));
        if let Some(d) = self.doors.get_mut(&(net_id, component)) {
            // `BasicDoor.TargetStateChanged` defers to Update's TryApplyNewStateAnimation;
            // applying it here matches the same-frame Update order. `poll_sync_state` armed
            // `anim_pending`; a successful application consumes it.
            d.anim_pending = !d.try_apply_animation(value, d.destroyed);
        }
        self.active_doors.insert((net_id, component));
    }

    /// `CheckpointSequenceController.UpdateSequence`.
    fn update_checkpoint(&mut self, world: &mut World, key: (u32, usize), dt: f32) {
        let (net_id, parent) = key;
        let c = &self.checkpoints[&key];
        let doors: Vec<(u32, usize)> = c
            .sub_doors
            .iter()
            .map(|&s| (net_id, s))
            .chain([key])
            .collect();
        let any_open = doors.iter().any(|d| self.target_state(world, *d));
        let any_closed = doors.iter().any(|d| !self.target_state(world, *d));
        let locks = doors.iter().fold(0, |l, d| l | self.locks_of(world, *d));
        let can_close = lock_allows(locks, true);
        // `CheckpointSequenceController.UpdateGranted`: every sub door IsConsideredOpen
        // (its animated panel past the considered-open threshold).
        let subs_open = c.sub_doors.iter().all(|&s| {
            self.doors
                .get(&(net_id, s))
                .is_some_and(|d| d.considered_open(self.destroyed(world, (net_id, s))))
        });
        let (sequence, mut remaining) = (c.sequence, c.remaining);
        let mut set_all = None;
        let next = if sequence == IDLE {
            if any_open {
                set_all = Some(true);
                GRANTED
            } else {
                IDLE
            }
        } else if any_closed {
            set_all = Some(false);
            IDLE
        } else {
            match sequence {
                GRANTED if subs_open => {
                    remaining = c.open_loop_time;
                    OPEN_LOOP
                }
                GRANTED => GRANTED,
                OPEN_LOOP => {
                    remaining -= dt;
                    if remaining > 0.0 || !can_close {
                        OPEN_LOOP
                    } else {
                        remaining = c.warning_time;
                        CLOSING_WARNING
                    }
                }
                _ if !can_close => OPEN_LOOP,
                _ => {
                    remaining -= dt;
                    if remaining > 0.0 {
                        CLOSING_WARNING
                    } else {
                        set_all = Some(false);
                        IDLE
                    }
                }
            }
        };
        if let Some(state) = set_all {
            for d in &doors {
                self.set_target_state(world, *d, state);
            }
        }
        let c = self.checkpoints.get_mut(&key).unwrap();
        c.remaining = remaining;
        if c.sequence != next {
            c.sequence = next;
            self.set_var(world, net_id, parent, "_curSequence", vec![next]);
        }
    }

    fn get_var(&self, world: &World, net_id: u32, component: usize, name: &str) -> Option<Vec<u8>> {
        let t = self.templates.get(&net_id)?;
        let i = t.behaviours[component].sync_var_index(name)?;
        Some(
            world.get(net_id)?.components[component]
                .state()
                .sync_vars
                .get(i)
                .to_vec(),
        )
    }

    fn destroyed(&self, world: &World, (net_id, component): (u32, usize)) -> bool {
        self.get_var(world, net_id, component, "_destroyed")
            .is_some_and(|bytes| bytes.first() == Some(&1))
    }

    fn set_var(
        &self,
        world: &mut World,
        net_id: u32,
        component: usize,
        name: &str,
        value: Vec<u8>,
    ) {
        let Some(t) = self.templates.get(&net_id) else {
            return;
        };
        let Some(i) = t.behaviours[component].sync_var_index(name) else {
            return;
        };
        if let Some(o) = world.get_mut(net_id) {
            o.components[component].state_mut().sync_vars.set(i, value);
        }
    }

    fn rpc(
        &self,
        world: &World,
        server: &mut MirrorServer,
        (net_id, component): (u32, usize),
        signature: &str,
        payload: Vec<u8>,
        now: f64,
    ) {
        let call = RemoteCall {
            net_id,
            component_index: component as u8,
            function_hash: function_hash(signature),
            payload,
        };
        world.send_rpc(server, call, true, RELIABLE, now);
    }

    /// `CmdServerInteract(target, colliderId)`, including the permission-provider callback.
    pub fn interact_with_feedback(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        payload: &[u8],
        player: Interactor,
        now: f64,
    ) -> (Interaction, Option<PermissionFeedback>) {
        self.interact_with_feedback_for_team(
            world,
            server,
            payload,
            player,
            i32::from(crate::roles::team::DEAD),
            now,
        )
    }

    /// A physical player's door interaction with their team for `DoorLockMode.ScpOverride`.
    pub fn interact_with_feedback_for_team(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        payload: &[u8],
        player: Interactor,
        team: i32,
        now: f64,
    ) -> (Interaction, Option<PermissionFeedback>) {
        let metadata = if payload.len() == 5 && !player.bypass {
            let net_id = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
            self.templates.get(&net_id).and_then(|template| {
                let component = template
                    .behaviours
                    .iter()
                    .position(|b| b.door.is_some() && !b.path.contains('/'))?;
                let door = self.doors.get(&(net_id, component))?;
                let requester = self
                    .names
                    .get(&net_id)
                    .or_else(|| self.room_names.get(&net_id))
                    .map_or_else(|| "Door_UNKNOWN".to_owned(), |name| format!("Door_{name}"));
                Some((door.permissions, door.denied_cooldown <= 0.0, requester))
            })
        } else {
            None
        };
        let scp = team == i32::from(crate::roles::team::SCPS);
        let result = self.interact_as(world, server, payload, player, scp, now);
        let feedback = metadata.and_then(|(required, denial_ready, requester)| {
            if required == 0 {
                return None;
            }
            let success = match result {
                Interaction::Opened(_) | Interaction::Closed(_) => true,
                Interaction::Denied(_) | Interaction::Locked(_) if denial_ready => false,
                _ => return None,
            };
            Some(PermissionFeedback {
                required,
                success,
                requester: Some(requester),
            })
        });
        (result, feedback)
    }

    /// `CmdServerInteract(target, colliderId)` from a player.
    pub fn interact(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        payload: &[u8],
        player: Interactor,
        now: f64,
    ) -> Interaction {
        self.interact_as(world, server, payload, player, false, now)
    }

    fn interact_as(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        payload: &[u8],
        player: Interactor,
        scp: bool,
        now: f64,
    ) -> Interaction {
        let Interactor {
            position,
            alive,
            permissions,
            bypass,
        } = player;
        let mut r = NetworkReader::new(payload);
        let (Ok(net_id), Ok(collider_id)) = (r.read_u32(), r.read_u8()) else {
            if interact_trace() {
                eprintln!("interact trace: malformed {payload:?}");
            }
            return Interaction::Ignored;
        };
        let deny = |reason: &str| -> Interaction {
            if interact_trace() {
                eprintln!("interact trace: refused net={net_id} collider={collider_id} ({reason})");
            }
            Interaction::Ignored
        };
        if !alive {
            return deny("the player is not alive");
        }
        // The IServerInteractable on the identity's own GameObject.
        let Some(t) = self.templates.get(&net_id) else {
            return deny("no template for the identity");
        };
        let airlock_controller = t.behaviours.iter().position(|b| {
            b.script == "Interactables.Interobjects.AirlockController" && !b.path.contains('/')
        });
        if let Some(component) = airlock_controller {
            let Some(c) = self.colliders.get(&net_id).and_then(|cs| {
                cs.iter()
                    .find(|c| c.component == component && c.id == collider_id)
            }) else {
                return deny("the airlock controller has no such collider");
            };
            let distance = (0..3)
                .map(|k| (position[k] - c.point[k]).powi(2))
                .sum::<f32>()
                .sqrt();
            if distance > MAX_DISTANCE {
                return deny("the player is out of reach of the airlock button");
            }
            return self.trigger_airlock_lockdown(world, server, net_id, now);
        }
        // The IServerInteractable the client addressed: the door on this identity, or the nested
        // door identity whose collider the player actually used.
        let Some(component) = t
            .behaviours
            .iter()
            .position(|b| b.door.is_some() && !b.path.contains('/'))
        else {
            return deny("the identity has no door of its own");
        };
        // InteractableCollider.TryGetCollider + StandardDistanceVerification. The collider is
        // looked up by the door it belongs to (see `colliders_by_door`); an identity without
        // such an entry falls back to its own colliders.
        let point = self
            .colliders_by_door
            .get(&(net_id, collider_id))
            .copied()
            .or_else(|| {
                self.colliders.get(&net_id).and_then(|cs| {
                    cs.iter()
                        .find(|c| c.component == component && c.id == collider_id)
                        .map(|c| c.point)
                })
            });
        let Some(point) = point else {
            return deny("the door has no collider with that id");
        };
        let distance = (0..3)
            .map(|k| (position[k] - point[k]).powi(2))
            .sum::<f32>()
            .sqrt();
        if distance > MAX_DISTANCE {
            if interact_trace() {
                eprintln!(
                    "interact trace: out of reach net={net_id} collider={collider_id} distance={distance:.3} point={point:?} player={position:?}"
                );
            }
            return Interaction::Ignored;
        }
        self.server_interact(
            world,
            server,
            (net_id, component),
            permissions,
            bypass,
            scp,
            now,
        )
    }

    pub fn trigger_airlock_lockdown(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        controller_net_id: u32,
        now: f64,
    ) -> Interaction {
        let Some(index) = self
            .airlocks
            .iter()
            .position(|a| a.controller.0 == controller_net_id)
        else {
            return Interaction::Ignored;
        };
        let controller = self.airlocks[index].controller;
        let airlock = &self.airlocks[index];
        if airlock.disabled || airlock.timer > -airlock.cooldown {
            return Interaction::Ignored;
        }
        let doors = airlock.doors.clone();
        let duration = airlock.duration;
        self.airlocks[index].timer = duration;
        self.airlocks[index].doors_locked = true;
        for key in doors.iter().flatten().copied() {
            self.change_lock_of(world, key, lock::SPECIAL_DOOR_FEATURE, true);
            self.set_target_state(world, key, false);
        }
        self.rpc(world, server, controller, AIRLOCK_ALARM, Vec::new(), now);
        Interaction::AirlockAlarm(controller.0)
    }

    /// Only the owner-side physics reader contact path calls this. Revalidate
    /// the addressed door, reader ID, permissions, lock bits and ordinary
    /// interaction gates; do not model a remote player click.
    pub(crate) fn thrown_keycard_contact(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        net_id: u32,
        collider_id: u8,
        permissions: u16,
        now: f64,
    ) -> Interaction {
        let Some(component) = self.templates.get(&net_id).and_then(|template| {
            template
                .behaviours
                .iter()
                .position(|b| b.door.is_some() && !b.path.contains('/'))
        }) else {
            return Interaction::Ignored;
        };
        let key = (net_id, component);
        let owns_reader = self.colliders_by_door.contains_key(&(net_id, collider_id))
            || self.colliders.get(&net_id).is_some_and(|colliders| {
                colliders.iter().any(|c| c.component == component && c.id == collider_id)
            });
        if world.get(net_id).is_none()
            || !owns_reader
            || !self.get_var(world, net_id, component, "ActiveLocks")
                .is_some_and(|locks| locks == [0, 0])
            || !self.allows_activation(world, key)
        {
            return Interaction::Ignored;
        }
        let Some(door) = self.doors.get(&key) else {
            return Interaction::Ignored;
        };
        if !check_permissions(door.permissions, door.require_all, permissions) {
            return Interaction::Denied(net_id);
        }
        self.server_interact(world, server, key, permissions, false, false, now)
    }

    /// `DoorVariant.ServerInteract`.
    #[allow(clippy::too_many_arguments)]
    fn server_interact(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        (net_id, component): (u32, usize),
        held: u16,
        bypass: bool,
        scp: bool,
        now: f64,
    ) -> Interaction {
        let locks = self
            .get_var(world, net_id, component, "ActiveLocks")
            .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
        let open = self
            .get_var(world, net_id, component, "TargetState")
            .is_some_and(|b| b[0] != 0);
        let destroyed = self
            .get_var(world, net_id, component, "_destroyed")
            .is_some_and(|b| b[0] != 0);
        let door = &self.doors[&(net_id, component)];
        let kind = door.kind;
        // RequiredPermissions.CheckPermissions with the held keycard.
        let can_open = check_permissions(door.permissions, door.require_all, held);
        let (beep, anims) = if kind == Kind::Checkpoint {
            (CHECKPOINT_BEEP, CHECKPOINT_DENIED_ANIMS)
        } else {
            (BEEP, DENIED_ANIMS)
        };

        if locks > 0 && !bypass && !lock_allows_for_interactor(locks, open, scp) {
            let door = self.doors.get_mut(&(net_id, component)).unwrap();
            if door.denied_cooldown <= 0.0 {
                door.denied_cooldown = DENIED_COOLDOWN;
                // LockBypassDenied: the beep (dummy doors stay silent).
                if kind != Kind::NoInteraction {
                    self.rpc(world, server, (net_id, component), beep, Vec::new(), now);
                }
            }
            return Interaction::Locked(net_id);
        }
        let allowed = !destroyed && self.allows_activation(world, (net_id, component));
        if !allowed {
            if interact_trace() {
                eprintln!(
                    "interact trace: door busy net={net_id} component={component} kind={kind:?} destroyed={destroyed} cooldown={:?} locks={locks}",
                    self.doors
                        .get(&(net_id, component))
                        .map(|d| d.anim_cooldown)
                );
            }
            return Interaction::Ignored;
        }
        if can_open {
            if let Some((index, pair)) = self
                .airlocks
                .iter()
                .enumerate()
                // PB1 AirlockController.OnDoorAction stops coupling the leaves after
                // destruction. The intact door still uses the normal interaction below.
                .find(|(_, airlock)| {
                    !airlock.disabled
                        && airlock
                            .doors
                            .iter()
                            .flatten()
                            .any(|k| *k == (net_id, component))
                })
                .map(|(i, airlock)| (i, airlock.doors.clone()))
            {
                // The controller reacts to either leaf's action and toggles both. Validate
                // both before changing either, including animation cooldowns and locks.
                if pair.iter().flatten().any(|key| {
                    self.doors[key].anim_cooldown > 0.0 || self.locks_of(world, *key) != 0
                }) {
                    if interact_trace() {
                        let busy: Vec<_> = pair
                            .iter()
                            .flatten()
                            .map(|key| {
                                (
                                    *key,
                                    self.locks_of(world, *key),
                                    self.doors[key].anim_cooldown,
                                )
                            })
                            .collect();
                        eprintln!(
                            "interact trace: airlock busy net={net_id} component={component} members={busy:?}"
                        );
                    }
                    return Interaction::Ignored;
                }
                let a_open = self.target_state(world, pair[0][0]);
                let next_a = !a_open;
                for (side, keys) in pair.iter().enumerate() {
                    for &key in keys {
                        self.set_target_state(world, key, if side == 0 { next_a } else { !next_a });
                    }
                }
                self.airlocks[index].target_a = next_a;
                return if open {
                    Interaction::Closed(net_id)
                } else {
                    Interaction::Opened(net_id)
                };
            }
            self.set_target_state(world, (net_id, component), !open);
            return if open {
                Interaction::Closed(net_id)
            } else {
                Interaction::Opened(net_id)
            };
        }
        let door = self.doors.get_mut(&(net_id, component)).unwrap();
        if door.denied_cooldown <= 0.0 {
            door.denied_cooldown = DENIED_COOLDOWN;
            // PermissionsDenied: the beep, then the buttons show the player's permissions.
            self.rpc(world, server, (net_id, component), beep, Vec::new(), now);
            let mut w = NetworkWriter::new();
            w.write_u16(held);
            self.rpc(
                world,
                server,
                (net_id, component),
                anims,
                w.into_bytes(),
                now,
            );
        }
        Interaction::Denied(net_id)
    }
}

/// `DoorPermissionsPolicy.CheckPermissions(flags)`.
pub(crate) fn check_permissions(required: u16, require_all: bool, held: u16) -> bool {
    let ok = if require_all {
        held & required == required
    } else {
        held & required != 0
    };
    ok || required == 0
}

/// `DoorVariant.TryResolveLock`: the SCP team can also use doors in `ScpOverride` mode.
fn lock_allows_for_interactor(locks: u16, open: bool, scp: bool) -> bool {
    lock_allows(locks, open) || (scp && locks & FULL_LOCK == 0 && locks & SCP_OVERRIDE != 0)
}

/// What the lock mode allows without an actor-specific override.
fn lock_allows(locks: u16, open: bool) -> bool {
    let (can_open, can_close) = if locks & FULL_LOCK != 0 || locks & SCP_OVERRIDE != 0 {
        (false, false)
    } else if locks & CAN_OPEN_ONLY != 0 {
        (true, false)
    } else if locks & CAN_CLOSE_ONLY != 0 {
        (false, true)
    } else {
        (true, true)
    };
    (can_close && open) || (can_open && !open)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use mirror_proto::component::{ComponentState, SyncVars};
    use sl_net::ServerConfig;
    use sl_proto::schema::Behaviour;
    use sl_proto::templates::{BehaviourTemplate, DoorData};
    use sl_proto::{ObjectTemplate, Schema};

    use super::*;

    fn test_schema() -> Arc<Schema> {
        Arc::new(Schema {
            game_version: None,
            messages: Vec::new(),
            behaviours: Vec::new(),
            writers: HashMap::new(),
            generated_writers: HashMap::new(),
            status_effects: HashMap::new(),
            central_master_key_pem: None,
            enums: Vec::new(),
        })
    }

    fn roller_template(initial_open: bool) -> ObjectTemplate {
        let mut template = test_template();
        let behaviour = &mut template.behaviours[0];
        behaviour.script = "Interactables.Interobjects.PryableDoor".into();
        behaviour.settings.insert(
            "roller_transition_seconds".into(),
            serde_json::json!({ "open": 5.0, "close": 5.0 }),
        );
        behaviour.state = ComponentState::new(
            SyncVars::new(vec![3], vec![vec![u8::from(initial_open)], vec![0, 0], vec![0]]),
            0,
        );
        template
    }

    fn assert_roller_progress(door: &Door, expected: f32) {
        let exact = door.exact_state(false);
        assert!((exact - expected).abs() < 1e-5, "{exact} != {expected}");
        assert!((door.progress - expected).abs() < 1e-5);
    }

    #[test]
    fn pb2_roller_reports_normalized_target_transition() {
        let mut doors = Doors::new(test_schema());
        doors.add(1, &roller_template(false), [0.0; 3], [0.0, 0.0, 0.0, 1.0]);
        let door = doors.doors.get_mut(&(1, 0)).unwrap();

        assert!(door.try_apply_animation(true, false));
        assert_roller_progress(door, 0.0);
        door.step_animation(1.0, None, false);
        assert_roller_progress(door, 0.2);
        assert!(!door.considered_open(false));
        assert!(!door.try_apply_animation(false, false));
        door.step_animation(4.0, None, false);
        assert_roller_progress(door, 1.0);

        assert!(door.try_apply_animation(false, false));
        door.step_animation(1.0, None, false);
        assert_roller_progress(door, 0.8);
        assert!(door.passage_approved(false));
        door.step_animation(4.0, None, false);
        assert_roller_progress(door, 0.0);
        assert!(!door.passage_approved(false));
    }

    #[test]
    fn pb2_roller_pending_reversal_preserves_progress() {
        let mut doors = Doors::new(test_schema());
        doors.add(1, &roller_template(false), [0.0; 3], [0.0, 0.0, 0.0, 1.0]);
        let door = doors.doors.get_mut(&(1, 0)).unwrap();

        assert!(door.try_apply_animation(true, false));
        door.step_animation(4.0, None, false);
        assert_roller_progress(door, 0.8);
        assert!(!door.try_apply_animation(false, false));
        door.anim_pending = true;
        door.step_animation(0.95, Some(false), false);
        assert!(door.anim_pending);
        assert_roller_progress(door, 0.99);
        door.step_animation(0.0, Some(false), false);
        assert!(!door.anim_pending);
        assert_eq!(door.anim_target, Some(false));
        assert_roller_progress(door, 0.99);

        door.step_animation(4.9, None, false);
        assert_roller_progress(door, 0.01);
        assert!(door.try_apply_animation(true, false));
        assert_roller_progress(door, 0.01);
        door.step_animation(1.0, None, false);
        assert_roller_progress(door, 0.21);
    }

    #[test]
    fn pb2_roller_spawn_and_same_target_are_settled_or_continuous() {
        let mut doors = Doors::new(test_schema());
        doors.add(1, &roller_template(true), [0.0; 3], [0.0, 0.0, 0.0, 1.0]);
        let door = doors.doors.get_mut(&(1, 0)).unwrap();
        assert_roller_progress(door, 1.0);
        assert!(!door.needs_update());
        assert!(door.try_apply_animation(true, false));
        assert_roller_progress(door, 1.0);
        assert!(!door.needs_update());

        assert!(door.try_apply_animation(false, false));
        door.step_animation(1.0, None, false);
        assert_roller_progress(door, 0.8);
        assert!(door.try_apply_animation(false, false));
        assert_roller_progress(door, 0.8);
        door.step_animation(1.0, None, false);
        assert_roller_progress(door, 0.6);
        door.step_animation(10.0, None, false);
        assert_roller_progress(door, 0.0);
    }

    #[test]
    fn pb2_roller_timing_does_not_replace_existing_animation() {
        use sl_proto::templates::{DoorAnimation, DoorPanel, DoorStateTransforms};

        let mut template = roller_template(false);
        template.behaviours[0].door.as_mut().unwrap().animation = Some(DoorAnimation {
            open_time: 2.0,
            close_time: 4.0,
            open_reverse: false,
            close_reverse: false,
            panels: vec![DoorPanel {
                path: "Panel".into(),
                delta: [2.0, 0.0, 0.0],
            }],
            compiled_curves: None,
            pry: None,
            state: Some(DoorStateTransforms {
                moveable: "Panel".into(),
                stator: "Frame".into(),
                moveable_rest: [0.0; 3],
                stator_rest: [0.0; 3],
                min_dis: 0.0,
                max_dis: 2.0,
                drive_delta: [2.0, 0.0, 0.0],
            }),
        });

        let mut control_template = template.clone();
        control_template.behaviours[0].settings.remove("roller_transition_seconds");
        let mut doors = Doors::new(test_schema());
        doors.add(1, &template, [0.0; 3], [0.0, 0.0, 0.0, 1.0]);
        doors.add(2, &control_template, [0.0; 3], [0.0, 0.0, 0.0, 1.0]);
        let motions = doors.panel_motions();
        assert_eq!(motions[&1], motions[&2]);
        assert_eq!(motions[&1][0].1, [2.0, 0.0, 0.0]);
        for id in [1, 2] {
            let door = doors.doors.get_mut(&(id, 0)).unwrap();
            assert!(door.anim.is_some());
            assert!(door.try_apply_animation(true, false));
            door.step_animation(1.0, None, false);
            assert_roller_progress(door, 0.5);
            door.step_animation(1.0, None, false);
            assert_roller_progress(door, 1.0);
            assert!(door.try_apply_animation(false, false));
            door.step_animation(1.0, None, false);
            assert_roller_progress(door, 0.75);
        }
    }

    #[test]
    fn pb2_roller_invalid_or_unrelated_timing_keeps_no_clip_default() {
        for timing in [
            serde_json::json!({ "open": 0.0, "close": 5.0 }),
            serde_json::json!({ "open": 5.0, "close": -1.0 }),
            serde_json::json!({ "open": "5", "close": 5.0 }),
            serde_json::json!({ "open": 5.0 }),
            serde_json::json!({ "open": 1e100, "close": 5.0 }),
        ] {
            let mut template = roller_template(false);
            template.behaviours[0].settings.insert("roller_transition_seconds".into(), timing);
            let mut doors = Doors::new(test_schema());
            doors.add(1, &template, [0.0; 3], [0.0, 0.0, 0.0, 1.0]);
            let door = doors.doors.get_mut(&(1, 0)).unwrap();
            assert!(door.try_apply_animation(true, false));
            assert_eq!(door.exact_state(false), 1.0);
        }

        let mut template = roller_template(false);
        template.behaviours[0].script = "TestDoor".into();
        let mut doors = Doors::new(test_schema());
        doors.add(1, &template, [0.0; 3], [0.0, 0.0, 0.0, 1.0]);
        let door = doors.doors.get_mut(&(1, 0)).unwrap();
        assert!(door.try_apply_animation(true, false));
        assert_eq!(door.exact_state(false), 1.0);
    }

    /// A synthetic `BasicDoor` with no extracted animation: one step reaches the target pose.
    fn test_template() -> ObjectTemplate {
        let sync_vars = vec![
            ("TargetState".to_owned(), "bool".to_owned()),
            ("ActiveLocks".to_owned(), "ushort".to_owned()),
            ("_destroyed".to_owned(), "bool".to_owned()),
        ];
        let values = vec![vec![0], vec![0, 0], vec![0]];
        let behaviour = BehaviourTemplate {
            script: "TestDoor".to_owned(),
            path: "Door".to_owned(),
            enabled: true,
            state: ComponentState::new(SyncVars::new(vec![3], values), 0),
            custom_serialize: None,
            unset: Vec::new(),
            sync_vars,
            effects: Vec::new(),
            settings: HashMap::new(),
            door: Some(DoorData {
                max_health: Some(100.0),
                ignored_damage_sources: 0,
                damageable: true,
                permissions: 0,
                require_all: false,
                cooldown: 1.0,
                local_position: [0.0; 3],
                open_loop_time: 0.0,
                warning_time: 0.0,
                sub_doors: Vec::new(),
                event_opener: false,
                bypass_2176: false,
                ignore_lockdowns: false,
                animation: None,
                scp106_passable: false,
                scp106_restrict_locked: false,
                pry_block_mask: 0,
                pry_anim_duration: 0.0,
                open_on_prying: false,
                prevented_roles: Vec::new(),
                pry_positions: 1,
            }),
            blast: None,
            elevator: None,
            airlock: None,
            decontamination: Vec::new(),
        };
        ObjectTemplate {
            scene_id: 0,
            asset_id: 0,
            server_only: false,
            object: "TestDoor".to_owned(),
            local_scale: [1.0; 3],
            local_position: [0.0; 3],
            local_rotation: [0.0, 0.0, 0.0, 1.0],
            net_id_waypoint: false,
            colliders: Vec::new(),
            behaviours: vec![behaviour],
        }
    }

    fn fixture() -> (Doors, World, u32, (u32, usize)) {
        let schema = test_schema();
        let template = test_template();
        let mut server = sl_net::MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let id = world.spawn(
            &mut server,
            crate::objects::instantiate(&template),
            None,
            0.0,
        );
        let mut doors = Doors::new(schema);
        doors.add(id, &template, [0.0; 3], [0.0, 0.0, 0.0, 1.0]);
        (doors, world, id, (id, 0))
    }

    #[test]
    fn checkpoint_damage_uses_mean_including_destroyed_and_ignored_leaves() {
        let mut template = test_template();
        let mut left = template.behaviours[0].clone();
        let mut right = left.clone();
        let root = template.behaviours[0].door.as_mut().unwrap();
        root.max_health = None;
        root.damageable = false;
        root.sub_doors = vec!["Left".into(), "Right".into()];
        left.path = "Door/Left".into();
        right.path = "Door/Right".into();
        let right_data = right.door.as_mut().unwrap();
        right_data.max_health = Some(80.0);
        right_data.ignored_damage_sources = u32::from(damage_type::GRENADE);
        template.behaviours.extend([left, right]);
        let mut world = World::new();
        let mut server = MirrorServer::new(ServerConfig::default());
        let id = world.spawn(
            &mut server,
            crate::objects::instantiate(&template),
            None,
            0.0,
        );
        let mut doors = Doors::new(test_schema());
        doors.add(id, &template, [0.0; 3], [0.0, 0.0, 0.0, 1.0]);

        assert_eq!(
            doors.apply_damage(&mut world, id, 0, 40.0, damage_type::GRENADE),
            DoorDamageResult::Damaged { remaining: 70.0 }
        );
        assert_eq!(
            doors.apply_damage(&mut world, id, 0, 70.0, damage_type::WEAPON),
            DoorDamageResult::Damaged { remaining: 0.0 }
        );
        assert!(doors.destroyed(&world, (id, 1)));
        assert!(!doors.destroyed(&world, (id, 2)));
        assert_eq!(
            doors.apply_damage(&mut world, id, 0, 10.0, damage_type::WEAPON),
            DoorDamageResult::Destroyed
        );
    }

    #[test]
    fn authored_door_crusher_only_hits_new_contacts_in_its_closing_window() {
        use crate::roles::role;
        let mut template = roller_template(false);
        template.behaviours[0].settings.insert(
            "crusher".into(),
            serde_json::json!({
                "min": 0.035, "max": 0.3, "damage": 200.0, "ignore_scps": false,
                "center": [0.0, 1.5, 0.0], "size": [1.0, 3.0, 0.36]
            }),
        );
        let mut world = World::new();
        let mut server = MirrorServer::new(ServerConfig::default());
        let id = world.spawn(
            &mut server,
            crate::objects::instantiate(&template),
            None,
            0.0,
        );
        let mut doors = Doors::new(test_schema());
        doors.add(
            id,
            &template,
            [4.0, 0.0, 0.0],
            crate::geometry::yaw_rotation(90.0),
        );
        let key = (id, 0);
        let player = |conn, role, center| crusher::PlayerCapsule {
            conn,
            role,
            center,
            life: 1,
            radius: 0.25,
            height: 1.5,
        };
        let mut players = [
            player(1, role::CLASS_D, [4.0, 1.1, 0.4]),
            player(2, role::SCP_173, [4.0, 1.1, 0.0]),
            player(3, role::SCP_106, [4.0, 1.1, 0.0]),
            player(4, role::CLASS_D, [4.5, 1.1, 0.0]),
        ];

        assert!(doors.has_crushers());
        for boundary in [0.035, 0.3] {
            doors.doors.get_mut(&key).unwrap().progress = boundary;
            assert!(doors.crusher_entries(&world, &players).is_empty());
        }
        let leaf = doors.doors.get_mut(&key).unwrap();
        leaf.progress = 0.15;
        leaf.target = true;
        assert!(doors.crusher_entries(&world, &players).is_empty());
        let leaf = doors.doors.get_mut(&key).unwrap();
        leaf.target = false;
        leaf.is_being_pried = true;
        assert!(doors.crusher_entries(&world, &players).is_empty());
        doors.doors.get_mut(&key).unwrap().is_being_pried = false;
        assert_eq!(
            doors.crusher_entries(&world, &players),
            vec![(1, crate::damage::KILL), (2, 200.0)]
        );
        assert!(doors.crusher_entries(&world, &players).is_empty());

        // The reused connection's new life can enter even if it starts in the same box.
        players[0].life += 1;
        assert_eq!(
            doors.crusher_entries(&world, &players),
            vec![(1, crate::damage::KILL)]
        );
        doors.doors.get_mut(&key).unwrap().progress = 0.0;
        assert!(doors.crusher_entries(&world, &players).is_empty());
        doors.doors.get_mut(&key).unwrap().progress = 0.15;
        assert_eq!(
            doors.crusher_entries(&world, &players),
            vec![(1, crate::damage::KILL), (2, 200.0)]
        );
    }

    /// Direct replacement of the whole `SyncVars` value: no generated setter, no dirty bit.
    fn replace_sync_vars(world: &mut World, id: u32, target: u8, destroyed: u8) {
        let vars = SyncVars::new(vec![3], vec![vec![target], vec![0, 0], vec![destroyed]]);
        world.get_mut(id).unwrap().components[0]
            .state_mut()
            .sync_vars = vars;
    }

    #[test]
    fn thrown_card_preserves_registered_reader_permissions_and_locks() {
        let (mut doors, mut world, id, key) = fixture();
        doors.doors.get_mut(&key).unwrap().kind = Kind::Basic;
        doors.doors.get_mut(&key).unwrap().permissions = 4;
        doors.colliders_by_door.insert((id, 11), [0.0; 3]);
        let mut server = MirrorServer::new(ServerConfig::default());
        assert_eq!(
            doors.thrown_keycard_contact(&mut world, &mut server, id, 99, 4, 0.0),
            Interaction::Ignored
        );
        assert_eq!(
            doors.thrown_keycard_contact(&mut world, &mut server, id, 11, 1, 0.0),
            Interaction::Denied(id)
        );
        assert!(!doors.target_state(&world, key));
        doors.change_lock(&mut world, id, lock::SPECIAL_DOOR_FEATURE, true);
        assert_eq!(
            doors.thrown_keycard_contact(&mut world, &mut server, id, 11, 4, 0.0),
            Interaction::Ignored
        );
        assert!(!doors.target_state(&world, key));
        doors.change_lock(&mut world, id, lock::SPECIAL_DOOR_FEATURE, false);
        assert_eq!(
            doors.thrown_keycard_contact(&mut world, &mut server, id, 11, 4, 0.0),
            Interaction::Opened(id)
        );
        assert!(doors.target_state(&world, key));
    }

    #[test]
    fn pb2_emergency_release_binds_by_room_and_rearms_after_close() {
        let (mut doors, mut world, id, key) = fixture();
        // The synthetic TestDoor has no schema hierarchy.
        doors.doors.get_mut(&key).unwrap().kind = Kind::Basic;
        let mut server = MirrorServer::new(ServerConfig::default());
        let data =
            br#"{"button":{"target":"door","door":0,"component":0,"timer":60.0,"collider":1}}"#;
        let mut owners = HashMap::from([
            ((3, "button".to_owned()), 999),
            ((2, "door".to_owned()), id),
        ]);
        let positions = HashMap::from([(999, [1.0; 3])]);
        assert!(doors.bind_releases(data, &owners, &positions).is_err());
        owners.insert((3, "door".to_owned()), id);
        assert_eq!(doors.bind_releases(data, &owners, &positions).unwrap(), 1);
        assert!(doors.release_point(999, 0).is_none());
        assert_eq!(doors.release_point(999, 1), Some([1.0; 3]));
        doors.update(&mut world, 59.0);
        assert_eq!(
            doors.press_release(999, &mut world, &mut server, false, false, 59.0),
            Interaction::Ignored
        );
        doors.update(&mut world, 1.0);
        doors.change_lock(&mut world, id, lock::ADMIN_COMMAND, true);
        assert_eq!(
            doors.press_release(999, &mut world, &mut server, true, false, 60.0),
            Interaction::Locked(id)
        );
        doors.change_lock(&mut world, id, lock::ADMIN_COMMAND, false);
        assert_eq!(
            doors.press_release(999, &mut world, &mut server, false, false, 60.0),
            Interaction::Opened(id)
        );
        assert!(doors.target_state(&world, key));
        doors.update(&mut world, 61.0);
        doors.set_target_state(&mut world, key, false);
        doors.update(&mut world, 10.0);
        assert_eq!(
            doors.press_release(999, &mut world, &mut server, false, false, 131.0),
            Interaction::Ignored
        );
        doors.update(&mut world, 51.0);
        assert_eq!(
            doors.press_release(999, &mut world, &mut server, false, false, 182.0),
            Interaction::Opened(id)
        );
    }

    /// `EmergencyDoorRelease.ServerInteract` defers to `_controlledDoor.AllowInteracting`:
    /// a blocked target change (`BasicDoor._animationNeedsRefreshing`) or a running pry
    /// animation (`PryableDoor.AllowInteracting`) refuses the click even when the animation
    /// cooldown has elapsed.
    #[test]
    fn pb2_release_waits_for_the_controlled_door_allow_interacting() {
        let (mut doors, mut world, id, key) = fixture();
        doors.doors.get_mut(&key).unwrap().kind = Kind::Basic;
        let mut server = MirrorServer::new(ServerConfig::default());
        let data =
            br#"{"button":{"target":"door","door":0,"component":0,"timer":60.0,"collider":1}}"#;
        let mut owners = HashMap::from([
            ((3, "button".to_owned()), 999),
            ((2, "door".to_owned()), id),
        ]);
        let positions = HashMap::from([(999, [1.0; 3])]);
        // `bind_releases` resolves a button's target within the button's room.
        owners.insert((3, "door".to_owned()), id);
        assert_eq!(doors.bind_releases(data, &owners, &positions).unwrap(), 1);

        // Arm the release and settle the door before either refusal. A refused
        // click must not restart this 60-second timer or change TargetState.
        doors.update(&mut world, 60.0);
        assert!(doors.active_doors.is_empty());
        assert!(!doors.target_state(&world, key));
        let door = doors.doors.get_mut(&key).unwrap();
        assert_eq!(door.anim_cooldown, 0.0);
        door.anim_pending = true;
        assert_eq!(
            doors.press_release(999, &mut world, &mut server, false, false, 60.0),
            Interaction::Ignored
        );

        assert!(!doors.target_state(&world, key));
        let door = doors.doors.get_mut(&key).unwrap();
        door.anim_pending = false;
        // Synthetic non-opening pry: exercise the real PryableDoor timer,
        // not an injected cooldown or an assumption about a PB2 door prefab.
        door.pry_anim_duration = 2.0;
        door.open_on_prying = false;
        assert!(doors.try_pry_gate(
            &mut world,
            &mut server,
            key,
            60.0,
            crate::roles::role::SCP_096,
        ));
        assert!(doors.doors[&key].is_being_pried);
        assert_eq!(doors.doors[&key].pry_cooldown, 2.0);
        assert!(!doors.target_state(&world, key));
        assert_eq!(
            doors.press_release(999, &mut world, &mut server, false, false, 60.0),
            Interaction::Ignored
        );

        doors.update(&mut world, 0.75);
        assert_eq!(doors.doors[&key].pry_cooldown, 1.25);
        assert!(doors.doors[&key].is_being_pried);
        assert!(!doors.target_state(&world, key));
        assert_eq!(
            doors.press_release(999, &mut world, &mut server, false, false, 60.75),
            Interaction::Ignored
        );

        doors.update(&mut world, 1.25);
        assert_eq!(doors.doors[&key].pry_cooldown, 0.0);
        assert!(!doors.doors[&key].is_being_pried);
        assert!(!doors.target_state(&world, key));
        assert_eq!(
            doors.press_release(999, &mut world, &mut server, false, false, 62.0),
            Interaction::Opened(id)
        );
        assert!(doors.target_state(&world, key));
        assert_eq!(
            doors.press_release(999, &mut world, &mut server, false, false, 62.0),
            Interaction::Ignored
        );
        assert!(doors.target_state(&world, key));
    }

    #[test]
    fn scp079_can_open_another_scp079s_locked_door() {
        let (mut doors, mut world, id, key) = fixture();
        doors.doors.get_mut(&key).unwrap().kind = Kind::Basic;
        let mut server = MirrorServer::new(ServerConfig::default());

        doors.change_lock_of(&mut world, key, lock::REGULAR_079, true);
        assert_eq!(
            doors.scp079_interact(&mut world, &mut server, id, 1.0),
            Interaction::Opened(id)
        );
        assert!(doors.target_state(&world, key));

        doors.change_lock_of(&mut world, key, lock::ADMIN_COMMAND, true);
        assert_eq!(
            doors.scp079_interact(&mut world, &mut server, id, 2.0),
            Interaction::Locked(id)
        );
        assert!(doors.target_state(&world, key));
    }

    #[test]
    fn player_door_scp_override_preserves_full_locks_and_keycard_checks() {
        use crate::roles::team;

        for (actor_team, locks, open, required, held, expected) in [
            (
                team::SCPS,
                lock::REGULAR_079,
                false,
                0,
                0,
                Interaction::Opened(0),
            ),
            (
                team::SCPS,
                lock::LOCKDOWN_079,
                true,
                0,
                0,
                Interaction::Closed(0),
            ),
            (
                team::SCIENTISTS,
                lock::LOCKDOWN_079,
                false,
                0,
                permission::ALL,
                Interaction::Locked(0),
            ),
            (
                team::SCPS,
                lock::ADMIN_COMMAND | lock::REGULAR_079,
                false,
                0,
                0,
                Interaction::Locked(0),
            ),
            (
                team::SCPS,
                lock::REGULAR_079,
                false,
                permission::CHECKPOINTS,
                0,
                Interaction::Denied(0),
            ),
        ] {
            let (mut doors, mut world, id, key) = fixture();
            let door = doors.doors.get_mut(&key).unwrap();
            door.kind = Kind::Basic;
            door.permissions = required;
            replace_sync_vars(&mut world, id, u8::from(open), 0);
            doors.change_lock_of(&mut world, key, locks, true);
            doors.colliders.insert(
                id,
                vec![Collider {
                    id: 1,
                    component: 0,
                    point: [0.0; 3],
                }],
            );

            let mut server = MirrorServer::new(ServerConfig::default());
            let mut payload = NetworkWriter::new();
            payload.write_u32(id).write_u8(1);
            let player = Interactor {
                position: [0.0; 3],
                alive: true,
                permissions: held,
                bypass: false,
            };
            let (result, _) = doors.interact_with_feedback_for_team(
                &mut world,
                &mut server,
                payload.as_bytes(),
                player,
                i32::from(actor_team),
                1.0,
            );
            let expected = match expected {
                Interaction::Opened(_) => Interaction::Opened(id),
                Interaction::Closed(_) => Interaction::Closed(id),
                Interaction::Locked(_) => Interaction::Locked(id),
                Interaction::Denied(_) => Interaction::Denied(id),
                _ => unreachable!(),
            };
            assert_eq!(
                result, expected,
                "team={actor_team}, locks={locks}, open={open}"
            );
            let target = match expected {
                Interaction::Opened(_) => true,
                Interaction::Closed(_) => false,
                _ => open,
            };
            assert_eq!(doors.target_state(&world, key), target);
        }
    }

    #[test]
    fn lock_modes() {
        assert!(lock_allows(0, false));
        assert!(!lock_allows(lock::SPECIAL_DOOR_FEATURE, false));
        assert!(lock_allows(lock::WARHEAD, false) && !lock_allows(lock::WARHEAD, true));
        assert!(!lock_allows(lock::ISOLATION, false) && lock_allows(lock::ISOLATION, true));
        assert!(!lock_allows(lock::REGULAR_079, false));
        // Decontamination: evacuation keeps doors open, the lockdown keeps them shut.
        assert!(lock_allows(lock::DECONT_EVACUATE, false));
        assert!(!lock_allows(lock::DECONT_EVACUATE, true));
        assert!(!lock_allows(lock::DECONT_LOCKDOWN, false));
    }

    /// A settled door must cost no animation steps on later ticks. Each legitimate state change
    /// (target, destruction, repair) wakes it before the next update.
    #[test]
    fn settled_doors_skip_updates_until_a_state_change_wakes_them() {
        let (mut doors, mut world, id, key) = fixture();

        doors.update(&mut world, 10.0);
        let settled = doors.door_update_steps();
        assert!(doors.active_doors.is_empty());
        for _ in 0..600 {
            doors.update(&mut world, 1.0 / 60.0);
        }
        assert_eq!(
            doors.door_update_steps(),
            settled,
            "a settled door must not be stepped on idle ticks"
        );

        doors.set_open(&mut world, id, true);
        assert!(
            doors.active_doors.contains(&key),
            "TargetState must wake the door"
        );
        assert_eq!(doors.target_states(&world, id), vec![true]);
        doors.update(&mut world, 10.0);
        let after_target = doors.door_update_steps();
        assert!(after_target > settled);
        for _ in 0..600 {
            doors.update(&mut world, 1.0 / 60.0);
        }
        assert_eq!(doors.door_update_steps(), after_target);

        assert_eq!(
            doors.apply_damage(&mut world, id, 0, 100.0, damage_type::PARTICLE_DISRUPTOR),
            DoorDamageResult::Destroyed
        );
        assert!(
            doors.active_doors.contains(&key),
            "destruction must wake the door"
        );
        doors.update(&mut world, 10.0);
        assert!(
            doors.active_doors.is_empty(),
            "a destroyed door settles too"
        );

        assert!(doors.repair(&mut world, id, 0));
        assert!(
            doors.active_doors.contains(&key),
            "repair must wake the door"
        );
        doors.update(&mut world, 10.0);
        assert!(doors.active_doors.is_empty());
    }

    /// Cached `TargetState`/`_destroyed` must follow every public mutation.
    #[test]
    fn cached_door_state_follows_the_network_state() {
        let (mut doors, mut world, id, key) = fixture();

        assert!(!doors.doors[&key].target);
        assert!(!doors.doors[&key].destroyed);
        doors.set_open(&mut world, id, true);
        assert!(doors.doors[&key].target);
        assert!(doors.target_state(&world, key));
        assert_eq!(doors.take_changed(&world), vec![(id, true)]);

        doors.apply_damage(&mut world, id, 0, 100.0, damage_type::WEAPON);
        assert!(doors.doors[&key].destroyed);
        assert!(doors.destroyed(&world, key));
        assert_eq!(doors.take_changed(&world), vec![(id, true)]);

        doors.repair(&mut world, id, 0);
        assert!(!doors.doors[&key].destroyed);
        assert!(!doors.destroyed(&world, key));
        assert_eq!(doors.take_changed(&world), vec![(id, true)]);
    }

    /// A destroyed closed door has a pose mismatch (broken panels read fully open) but no
    /// animation work to do. Treating that mismatch as pending would keep it active forever.
    #[test]
    fn destroyed_closed_door_does_not_stay_active() {
        let (mut doors, mut world, id, key) = fixture();
        assert_eq!(
            doors.apply_damage(&mut world, id, 0, 100.0, damage_type::WEAPON),
            DoorDamageResult::Destroyed
        );
        doors.update(&mut world, 10.0);
        let settled = doors.door_update_steps();
        assert!(doors.active_doors.is_empty());
        for _ in 0..600 {
            doors.update(&mut world, 1.0 / 60.0);
        }
        assert_eq!(doors.door_update_steps(), settled);
        assert!(!doors.doors[&key].closing_trigger);
    }

    /// External SyncVar writes must wake a settled door. Replacing the whole `SyncVars` value
    /// bypasses dirty bits, so only byte polling can see it.
    #[test]
    fn external_door_syncvar_changes_wake_the_cache() {
        let (mut doors, mut world, id, key) = fixture();
        doors.update(&mut world, 10.0);
        let settled = doors.door_update_steps();

        replace_sync_vars(&mut world, id, 1, 0);
        doors.update(&mut world, 0.1);
        assert!(doors.doors[&key].target);
        assert_eq!(doors.target_states(&world, id), vec![true]);
        assert!(doors.door_update_steps() > settled);
        for _ in 0..600 {
            doors.update(&mut world, 1.0 / 60.0);
        }
        assert!(doors.active_doors.is_empty());

        // A closed door ignores a target change while broken; the external repair must retry it.
        let (mut doors, mut world, id, key) = fixture();
        doors.update(&mut world, 10.0);
        replace_sync_vars(&mut world, id, 0, 1);
        doors.update(&mut world, 0.1);
        assert!(doors.doors[&key].destroyed);
        assert!(!doors.physics_state(&world, id).enabled);
        replace_sync_vars(&mut world, id, 1, 1);
        doors.update(&mut world, 0.1);
        assert!(doors.doors[&key].target);
        assert_eq!(doors.doors[&key].anim_target, Some(false));
        let before_repair = doors.door_update_steps();
        replace_sync_vars(&mut world, id, 1, 0);
        doors.update(&mut world, 0.1);
        assert!(!doors.doors[&key].destroyed);
        assert_eq!(doors.doors[&key].anim_target, Some(true));
        assert!(doors.door_update_steps() > before_repair);
    }

    /// A schema that lets `pryable_gate` resolve a `PryableDoor` component by class chain.
    fn pryable_schema() -> Arc<Schema> {
        let behaviour = |name: &str, base: Option<&str>| Behaviour {
            name: name.to_owned(),
            base: base.map(str::to_owned),
            is_abstract: false,
            overrides_on_serialize: false,
            overrides_serialize_sync_vars: false,
            sync_vars: Vec::new(),
            sync_objects: Vec::new(),
            remote_calls: Vec::new(),
        };
        Arc::new(Schema {
            game_version: None,
            messages: Vec::new(),
            behaviours: vec![
                behaviour("Mirror.NetworkBehaviour", None),
                behaviour(
                    "Interactables.Interobjects.BasicDoor",
                    Some("Mirror.NetworkBehaviour"),
                ),
                behaviour(
                    "Interactables.Interobjects.PryableDoor",
                    Some("Interactables.Interobjects.BasicDoor"),
                ),
            ],
            writers: HashMap::new(),
            generated_writers: HashMap::new(),
            status_effects: HashMap::new(),
            central_master_key_pem: None,
            enums: Vec::new(),
        })
    }

    #[test]
    fn locked_basic_non_interactable_door_beeps_but_dummy_does_not() {
        use mirror_proto::{Message, unbatch};
        use sl_net::world::NetObject;

        let mut schema = pryable_schema();
        let base = Arc::get_mut(&mut schema).unwrap();
        let template_behaviour = base.behaviours[1].clone();
        for (name, parent) in [
            (
                "BasicNonInteractableDoor",
                "Interactables.Interobjects.BasicDoor",
            ),
            ("DummyDoor", "Mirror.NetworkBehaviour"),
        ] {
            let mut behaviour = template_behaviour.clone();
            behaviour.name = format!("Interactables.Interobjects.{name}");
            behaviour.base = Some(parent.into());
            base.behaviours.push(behaviour);
        }

        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        server.on_connected(1, 0.0);
        world.add_player(&mut server, 1, NetObject::new(0, 1, vec![]), 0.0);
        let mut doors = Doors::new(schema);
        let mut ids = Vec::new();
        for name in ["BasicNonInteractableDoor", "DummyDoor"] {
            let mut template = test_template();
            template.behaviours[0].script = format!("Interactables.Interobjects.{name}");
            let id = world.spawn(
                &mut server,
                crate::objects::instantiate(&template),
                None,
                0.0,
            );
            doors.add(id, &template, [0.0; 3], [0.0, 0.0, 0.0, 1.0]);
            let key = (id, 0);
            doors.change_lock_of(&mut world, key, lock::ADMIN_COMMAND, true);
            assert_eq!(
                doors.server_interact(&mut world, &mut server, key, 0, false, false, 1.0),
                Interaction::Locked(id)
            );
            assert!(!doors.target_state(&world, key));
            ids.push(id);
        }

        server.broadcast(1.0, |_| vec![]);
        let mut beeps = Vec::new();
        while let Some(transmit) = server.poll_transmit() {
            for message in unbatch(&transmit.data).unwrap().1 {
                if let Ok(Some(Message::Rpc(call))) = Message::decode(message)
                    && call.function_hash == function_hash(BEEP)
                {
                    beeps.push(call.net_id);
                }
            }
        }
        assert_eq!(beeps, vec![ids[0]]);
    }

    /// `PryableDoor.TryPryGate`: the serialized block mask and the two cooldowns both refuse.
    #[test]
    fn pry_gate_respects_the_block_mask_and_cooldown() {
        let (mut doors, mut world, _id, key) = fixture();
        let mut server = sl_net::MirrorServer::new(sl_net::ServerConfig::default());
        doors.doors.get_mut(&key).unwrap().pry_anim_duration = 2.0;

        assert!(doors.try_pry_gate(
            &mut world,
            &mut server,
            key,
            1.0,
            crate::roles::role::SCP_096
        ));
        assert!(doors.doors[&key].is_being_pried);
        assert_eq!(doors.doors[&key].pry_cooldown, 2.0);
        assert!(!doors.try_pry_gate(
            &mut world,
            &mut server,
            key,
            1.1,
            crate::roles::role::SCP_096
        ));

        doors.update(&mut world, 2.0);
        assert_eq!(doors.doors[&key].pry_cooldown, 0.0);
        assert!(!doors.doors[&key].is_being_pried);
        assert!(doors.try_pry_gate(
            &mut world,
            &mut server,
            key,
            3.1,
            crate::roles::role::SCP_096
        ));

        let (mut doors, mut world, _id, key) = fixture();
        let mut server = sl_net::MirrorServer::new(sl_net::ServerConfig::default());
        doors.doors.get_mut(&key).unwrap().pry_block_mask = lock::WARHEAD;
        doors.change_lock_of(&mut world, key, lock::WARHEAD, true);
        assert!(!doors.try_pry_gate(
            &mut world,
            &mut server,
            key,
            1.0,
            crate::roles::role::SCP_096
        ));
    }

    #[test]
    fn zero_duration_pry_retains_server_state_without_scheduling_animation() {
        let (mut doors, mut world, _id, key) = fixture();
        let mut server = MirrorServer::new(ServerConfig::default());

        assert_eq!(doors.doors[&key].pry_anim_duration, 0.0);
        assert!(doors.try_pry_gate(
            &mut world,
            &mut server,
            key,
            1.0,
            crate::roles::role::SCP_096,
        ));
        assert!(doors.doors[&key].is_being_pried);
        doors.update(&mut world, 1.0);
        assert!(doors.doors[&key].is_being_pried);
        assert_eq!(doors.doors[&key].pry_cooldown, 0.0);
        assert!(!doors.active_doors.contains(&key));
    }

    /// `PryableDoor._preventedRoles` refuses outright; `_openOnPrying` opens on success.
    #[test]
    fn pry_gate_respects_prevented_roles_and_open_on_prying() {
        let (mut doors, mut world, _id, key) = fixture();
        let mut server = sl_net::MirrorServer::new(sl_net::ServerConfig::default());
        doors.doors.get_mut(&key).unwrap().prevented_roles = vec![crate::roles::role::SCP_096];
        assert!(
            !doors.try_pry_gate(
                &mut world,
                &mut server,
                key,
                1.0,
                crate::roles::role::SCP_096
            ),
            "SCP-096 is on this door's prevented list"
        );
        assert_eq!(
            doors.doors[&key].pry_cooldown, 0.0,
            "a refusal starts no pry cooldown"
        );
        assert!(
            !doors.doors[&key].is_being_pried,
            "a refusal does not mark the door as being pried"
        );
        assert!(
            doors.try_pry_gate(
                &mut world,
                &mut server,
                key,
                1.0,
                crate::roles::role::CLASS_D
            ),
            "other roles are not refused"
        );

        let (mut doors, mut world, _id, key) = fixture();
        let mut server = sl_net::MirrorServer::new(sl_net::ServerConfig::default());
        doors.doors.get_mut(&key).unwrap().open_on_prying = true;
        assert!(!doors.target_state(&world, key));
        assert!(doors.try_pry_gate(
            &mut world,
            &mut server,
            key,
            1.0,
            crate::roles::role::SCP_096
        ));
        assert!(
            doors.target_state(&world, key),
            "_openOnPrying opens the door on a successful pry"
        );

        // Without `_openOnPrying` a successful pry leaves the target state alone.
        let (mut doors, mut world, _id, key) = fixture();
        let mut server = sl_net::MirrorServer::new(sl_net::ServerConfig::default());
        assert!(doors.try_pry_gate(
            &mut world,
            &mut server,
            key,
            1.0,
            crate::roles::role::SCP_096
        ));
        assert!(
            !doors.target_state(&world, key),
            "no _openOnPrying: the door stays shut"
        );
    }

    /// A `WriteNetworkBehaviour` payload must name a live pryable door exactly.
    #[test]
    fn pryable_gate_validates_the_network_behaviour_reference() {
        let schema = pryable_schema();
        let template = test_template();
        let mut server = sl_net::MirrorServer::new(sl_net::ServerConfig::default());
        let mut world = World::new();
        let id = world.spawn(
            &mut server,
            crate::objects::instantiate(&template),
            None,
            0.0,
        );
        let mut doors = Doors::new(schema);
        doors.add(id, &template, [1.0, 2.0, 3.0], [0.0, 0.0, 0.0, 1.0]);

        let mut w = NetworkWriter::new();
        w.write_u32(id).write_u8(0);
        let payload = w.into_bytes();
        assert!(
            doors.pryable_gate(&world, &payload).is_none(),
            "not a PryableDoor"
        );

        let mut pry_template = template.clone();
        pry_template.behaviours[0].script = "Interactables.Interobjects.PryableDoor".to_owned();
        let mut doors = Doors::new(pryable_schema());
        doors.add(id, &pry_template, [1.0, 2.0, 3.0], [0.0, 0.0, 0.0, 1.0]);
        doors.doors.get_mut(&(id, 0)).unwrap().pry_anim_duration = 2.0;
        let gate = doors.pryable_gate(&world, &payload).unwrap();
        assert_eq!(gate.net_id, id);
        assert_eq!(gate.position, [1.0, 2.0, 3.0]);
        assert!(!gate.target_state);
        assert_eq!(gate.exact_state, 0.0);
        assert!(gate.can_pry);
        assert!(doors.pryable_gates(&world).eq([gate]));

        assert!(doors.try_pry_gate(
            &mut world,
            &mut server,
            (id, 0),
            1.0,
            crate::roles::role::SCP_096
        ));
        assert!(!doors.pryable_gate_at(&world, (id, 0)).unwrap().can_pry);
        doors.update(&mut world, 3.0);
        assert!(doors.pryable_gate_at(&world, (id, 0)).unwrap().can_pry);
        doors.doors.get_mut(&(id, 0)).unwrap().pry_block_mask = lock::WARHEAD;
        doors.change_lock_of(&mut world, (id, 0), lock::WARHEAD, true);
        assert!(!doors.pryable_gate_at(&world, (id, 0)).unwrap().can_pry);

        let mut wrong = NetworkWriter::new();
        wrong.write_u32(id).write_u8(1);
        assert!(doors.pryable_gate(&world, wrong.as_bytes()).is_none());
        let mut null = NetworkWriter::new();
        null.write_u32(0);
        assert!(doors.pryable_gate(&world, null.as_bytes()).is_none());
        let mut trailing = NetworkWriter::new();
        trailing.write_u32(id).write_u8(0).write_u8(0);
        assert!(doors.pryable_gate(&world, trailing.as_bytes()).is_none());
    }

    /// `DoorEventOpenerExtension.Trigger`: `WarheadStart` skips doors in `FacilityZone.Surface`,
    /// while `WarheadCancel` still clears the lock for every opener door.
    #[test]
    fn warhead_start_skips_surface_event_openers_only() {
        use crate::zones::zone;

        let (mut doors, mut world, id, key) = fixture();
        doors.doors.get_mut(&key).unwrap().event_opener = true;

        doors.warhead_event(&mut world, true, false, false, |_| zone::SURFACE);
        assert_eq!(doors.target_states(&world, id), vec![false]);
        assert_eq!(doors.locks(&world, id) & lock::WARHEAD, 0);

        doors.warhead_event(&mut world, true, false, false, |_| zone::LIGHT_CONTAINMENT);
        assert_eq!(doors.target_states(&world, id), vec![true]);
        assert_ne!(doors.locks(&world, id) & lock::WARHEAD, 0);

        doors.warhead_event(&mut world, false, false, false, |_| zone::SURFACE);
        assert_eq!(doors.locks(&world, id) & lock::WARHEAD, 0);
    }
}
