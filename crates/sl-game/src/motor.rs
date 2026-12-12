//! The server side of first person movement: `FpcStateProcessor.UpdateMovementState` (stamina
//! and the movement state others see), how far `FpcMotor.DesiredMove` lets the server's copy of
//! a player follow the position the client sends, and `FpcMotor.UpdateGrounded`'s fall damage.
//!
//! The original moves a `CharacterController` toward the received position every frame. Here the
//! server's position follows the received one horizontally at the role's speed and stops at walls
//! (a linecast at the capsule's center); vertically it falls with gravity, jumps when the client
//! asks to and stands on what a sphere cast below the capsule finds, stepping up as far as the
//! controller's step offset allows.

use serde::Deserialize;
use sl_mapgen::data::{AnimationCurveData, KeyframeData};

use crate::geometry::Vec3;

/// `PlayerMovementState`.
pub mod state {
    pub const CROUCHING: u8 = 0;
    pub const SNEAKING: u8 = 1;
    pub const WALKING: u8 = 2;
    pub const SPRINTING: u8 = 3;
}

/// `FpcGravityController.DefaultGravity`.
pub const DEFAULT_GRAVITY: Vec3 = [0.0, -GRAVITY, 0.0];
/// `FpcGravityController.DefaultGravity` (the y component).
pub const GRAVITY: f32 = 19.6;
/// `FpcMotor.MinMoveDiff`.
const MIN_MOVE_DIFF: f32 = 0.03;
/// `FpcMotor.DesiredMove`: how much farther than its speed the received position may be.
const MOVE_TOLERANCE: f32 = 0.5;
/// `FpcMotor.PositionOverrideCooldown`.
pub const OVERRIDE_COOLDOWN: f64 = 0.4_f32 as f64;
/// `FpcJumpController.StickToGroundForce`: the downward speed of a grounded controller.
const STICK_TO_GROUND: f32 = 10.0;
/// `FpcMotor.JumpToStepOffsetRatio` and `StepDiffMultiplier`.
const JUMP_TO_STEP_OFFSET: f32 = 0.35;
const STEP_DIFF_MULTIPLIER: f32 = 1.6;

/// A `FallDamageSettings` asset.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
pub struct FallDamage {
    pub enabled: bool,
    pub min_velocity: f32,
    pub power: f32,
    pub multiplier: f32,
    pub absolute: f32,
    pub immunity_time: f32,
    pub max_damage: f32,
}

impl FallDamage {
    /// `FallDamageSettings.CalculateDamage`.
    pub fn damage(&self, speed: f32) -> f32 {
        (speed.powf(self.power) * self.multiplier + self.absolute).clamp(0.0, self.max_damage)
    }

    /// `FpcMotor.UpdateGrounded`: the damage of landing at `speed`, if any. `since_immunity` is
    /// the time since the role spawned or the server last moved it.
    pub fn on_landing(&self, speed: f32, since_immunity: f64) -> Option<f32> {
        (self.enabled && speed > self.min_velocity && since_immunity >= self.immunity_time as f64)
            .then(|| self.damage(speed - self.min_velocity))
    }
}

/// Combined `IMovementSpeedModifier`, `IStaminaModifier` and `IMovementInputModifier` values
/// contributed by an equipped item or active status effect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MobilityModifiers {
    /// `IMovementSpeedModifier.MovementSpeedMultiplier` (multiplicative across sources).
    pub movement_speed_multiplier: f32,
    /// `IMovementSpeedModifier.MovementSpeedLimit` (`min` across sources).
    pub movement_speed_limit: f32,
    /// `ISprintSpeedModifier.SprintSpeedMultiplier` (multiplicative across sources).
    pub sprint_speed_multiplier: f32,
    /// `IStaminaModifier.StaminaUsageMultiplier` (multiplicative across sources).
    pub stamina_usage_multiplier: f32,
    /// `IStaminaModifier.StaminaRegenMultiplier` (multiplicative across sources).
    pub stamina_regen_multiplier: f32,
    /// `IStaminaModifier.SprintingDisabled` (`or` across sources).
    pub sprinting_disabled: bool,
    /// `IMovementInputModifier` (`JailbirdItem`: forced horizontal forward direction during charge).
    pub override_direction: Option<Vec3>,
}

impl Default for MobilityModifiers {
    fn default() -> Self {
        Self {
            movement_speed_multiplier: 1.0,
            movement_speed_limit: f32::MAX,
            sprint_speed_multiplier: 1.0,
            stamina_usage_multiplier: 1.0,
            stamina_regen_multiplier: 1.0,
            sprinting_disabled: false,
            override_direction: None,
        }
    }
}

impl MobilityModifiers {
    /// Combines another active modifier source using `Inventory.UpdateMovementModifiers` /
    /// `FirstPersonMovementModule` aggregation rules.
    pub fn combine(&mut self, other: Self) {
        self.movement_speed_multiplier *= other.movement_speed_multiplier;
        self.movement_speed_limit = self.movement_speed_limit.min(other.movement_speed_limit);
        self.sprint_speed_multiplier *= other.sprint_speed_multiplier;
        self.stamina_usage_multiplier *= other.stamina_usage_multiplier;
        self.stamina_regen_multiplier *= other.stamina_regen_multiplier;
        self.sprinting_disabled |= other.sprinting_disabled;
        if other.override_direction.is_some() {
            self.override_direction = other.override_direction;
        }
    }
}

/// The speeds of a `FirstPersonMovementModule`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Speeds {
    pub crouch: f32,
    pub sneak: f32,
    pub walk: f32,
    pub sprint: f32,
    pub jump: f32,
}

impl Speeds {
    /// `ValidateMovementState`: states without a speed fall back to walking.
    pub fn validate(&self, s: u8) -> u8 {
        let speed = match s {
            state::CROUCHING => self.crouch,
            state::SNEAKING => self.sneak,
            state::SPRINTING => self.sprint,
            state::WALKING => return s,
            _ => 0.0,
        };
        if speed != 0.0 { s } else { state::WALKING }
    }

    /// `VelocityForState(state, applyCrouch: false)` without inventory and effect modifiers
    /// (they only slow down the roles ported so far).
    pub fn for_state(&self, s: u8) -> f32 {
        match self.validate(s) {
            state::CROUCHING => self.crouch,
            state::SNEAKING => self.sneak,
            state::SPRINTING => self.sprint,
            _ => self.walk,
        }
    }
}

/// `Scp096MovementModule`: SCP-096's docile speed (`UpdateSpeedAndOverrides`, default case).
const SCP096_NORMAL_SPEED: f32 = 3.9;
/// `Scp173MovementModule.ServerStopTime`: how long the server still lets SCP-173 move once it
/// is observed.
pub const SCP173_STOP_TIME: f64 = 0.4;

/// The horizontal speed and the jump speed a role's movement module gives a movement state on
/// the server. `scp173` is (observed, breakneck speeds active, seconds since it was last not
/// observed) for SCP-173.
pub fn role_speed(
    role: i8,
    speeds: &Speeds,
    s: u8,
    scp173: Option<(bool, bool, f64)>,
    crouch_percent: f32,
) -> (f32, f32) {
    use crate::roles::role;
    let (speed, jump) = match role {
        // Scp049MovementModule, ZombieMovementModule and Scp106MovementModule set one speed for
        // every state: the walk speed without a sense target, bloodlust, stalking or a speed
        // boost (none of those abilities are ported).
        role::SCP_049 | role::SCP_049_2 | role::SCP_106 => (speeds.walk, speeds.jump),
        // Scp096MovementModule: docile (rage is not ported).
        role::SCP_096 => (SCP096_NORMAL_SPEED, speeds.jump),
        role::SCP_173 => {
            let (observed, breakneck, since_free) = scp173.unwrap_or((false, false, 0.0));
            // TargetSpeed, then ServerSpeed's grace period after being seen.
            let target = if observed {
                0.0
            } else if breakneck {
                speeds.sprint
            } else {
                speeds.walk
            };
            let speed = if target > 0.0 {
                target
            } else if since_free < SCP173_STOP_TIME {
                speeds.walk
            } else {
                0.0
            };
            // MovementSpeed: no jumping slower than the normal speed.
            (
                speed,
                if speed < speeds.walk {
                    0.0
                } else {
                    speeds.jump
                },
            )
        }
        _ => (speeds.for_state(s), speeds.jump),
    };
    // `VelocityForState`: the speed blends into the crouch speed as the character lowers.
    let crouch = crouch_percent.clamp(0.0, 1.0);
    (speed + (speeds.crouch - speed) * crouch, jump)
}

/// `FpcStateProcessor.DefaultRegenSpeed`: 0.126 * `stamina_balance_regen_speed`.
const STAMINA_REGEN_SPEED: f32 = 0.126;
/// `FpcStateProcessor.DefaultRampupTime`.
const STAMINA_RAMPUP_TIME: f32 = 3.11;

/// The `stamina_balance_*` config values of `FpcStateProcessor`'s default constructor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StaminaSettings {
    /// `stamina_balance_use`: stamina per second of sprinting.
    pub use_rate: f32,
    /// `stamina_balance_immunity`: seconds after spawning without any use.
    pub spawn_immunity: f32,
    /// `stamina_balance_regen_cd`: seconds after sprinting before regeneration starts.
    pub regen_cooldown: f32,
    /// `stamina_balance_regen_speed`: a multiplier of the 0.126 per second.
    pub regen_speed: f32,
}

impl Default for StaminaSettings {
    /// The config defaults (`DefaultUseRate`, `DefaultSpawnImmunity`, ...).
    fn default() -> Self {
        Self {
            use_rate: 0.05,
            spawn_immunity: 3.0,
            regen_cooldown: 1.0,
            regen_speed: 1.0,
        }
    }
}

/// `new FpcStateProcessor(...)`: regeneration is 0 for the cooldown, then ramps up.
fn regeneration_curve(settings: &StaminaSettings) -> AnimationCurveData {
    let key = |time, value, slope| KeyframeData {
        time,
        value,
        in_slope: slope,
        out_slope: slope,
        weighted_mode: 0,
        in_weight: 0.0,
        out_weight: 0.0,
    };
    AnimationCurveData {
        keys: vec![
            key(0.0, 0.0, 0.0),
            key(settings.regen_cooldown, 0.0, 0.0),
            key(
                STAMINA_RAMPUP_TIME + settings.regen_cooldown,
                STAMINA_REGEN_SPEED * settings.regen_speed,
                0.00926,
            ),
        ],
        // A new AnimationCurve clamps both ends (WrapMode.ClampForever).
        pre_infinity: 2,
        post_infinity: 2,
    }
}

/// A player's `StaminaStat` and the `FpcStateProcessor` that drains and regenerates it.
#[derive(Clone, Debug)]
pub struct Stamina {
    pub value: f32,
    /// 0 for non-human roles, whose state processor leaves stamina alone.
    use_rate: f32,
    spawn_immunity: f64,
    /// `_regenStopwatch` was last restarted at this time.
    regen_since: f64,
    curve: AnimationCurveData,
}

impl Stamina {
    /// `FpcStateProcessor` of a newly spawned role; `StaminaStat.ClassChanged` fills it.
    pub fn new(human: bool, settings: &StaminaSettings, now: f64) -> Self {
        Self {
            value: 1.0,
            use_rate: if human { settings.use_rate } else { 0.0 },
            spawn_immunity: settings.spawn_immunity as f64,
            regen_since: now,
            curve: regeneration_curve(settings),
        }
    }

    /// SCP-953's movement module runs the human stamina system (`Scp953MovementModule`
    /// passes the baseline use rate even for an SCP role).
    pub(crate) fn set_use_rate(&mut self, use_rate: f32) {
        self.use_rate = use_rate;
    }

    /// `StaminaStat.ToByte`, what is synced.
    pub fn synced(&self) -> u8 {
        (self.value.clamp(0.0, 1.0) * 255.0).round_ties_even() as u8
    }

    /// `ConfigFile.ReloadGameConfigs`: `FpcStateProcessor` reads the stamina defaults on
    /// every access, so a reload changes the rates of living players too. The current value
    /// and the regen stopwatch are kept.
    pub fn reload_settings(&mut self, human: bool, settings: &StaminaSettings) {
        self.use_rate = if human { settings.use_rate } else { 0.0 };
        self.spawn_immunity = settings.spawn_immunity as f64;
        self.curve = regeneration_curve(settings);
    }

    /// `UpdateMovementState`: the state others see (`SyncMovementState`). `active_time` is
    /// the role's; `usage_multiplier` combines the active `IStaminaModifier`s.
    pub fn update(
        &mut self,
        s: u8,
        dt: f32,
        active_time: f64,
        usage_multiplier: f32,
        sprinting_disabled: bool,
        now: f64,
    ) -> u8 {
        self.update_with_regen(
            s,
            dt,
            active_time,
            usage_multiplier,
            1.0,
            sprinting_disabled,
            now,
        )
    }

    /// `UpdateMovementState` with `IStaminaModifier.StaminaRegenMultiplier`.
    ///
    /// The calculation lives in `systems::stamina::advance`; this method only applies the result
    /// and keeps the regeneration stopwatch. Splitting the two lets the calculation run away
    /// from the owner without changing the sequential order or the float operations.
    #[allow(clippy::too_many_arguments)]
    pub fn update_with_regen(
        &mut self,
        s: u8,
        dt: f32,
        active_time: f64,
        usage_multiplier: f32,
        regen_multiplier: f32,
        sprinting_disabled: bool,
        now: f64,
    ) -> u8 {
        // The stopwatch restarts on a sprint with stamina left *before* this frame's drain,
        // even when that drain empties the stat on this very tick.
        let sprint_drained = s == state::SPRINTING
            && self.use_rate != 0.0
            && self.value > 0.0
            && !sprinting_disabled;
        let planned = crate::systems::stamina::advance(crate::systems::stamina::StaminaInput {
            value: self.value,
            curve: &self.curve,
            state: s,
            dt,
            active_time,
            usage_multiplier,
            regen_multiplier,
            sprinting_disabled,
            use_rate: self.use_rate,
            spawn_immunity: self.spawn_immunity,
            regen_since: self.regen_since,
            now,
        });
        self.value = planned.value;
        if sprint_drained {
            self.regen_since = now;
        }
        planned.state
    }
}

/// What following the received position did this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Follow {
    /// Moved (or stayed) at this position.
    Moved(Vec3),
    /// The received position is too far: the server keeps its position and corrects the client
    /// (`ServerOverridePosition`) unless it did within the cooldown.
    Rejected,
}

/// `FpcMotor.DesiredMove` and `GetFrameMove` on the server: the server's position `current`
/// moves toward the client's `target` by at most `max_speed * dt` horizontally, unless the
/// target is farther than `max_speed + 0.5` m, rises or drops more than allowed (the jump speed
/// or the current fall speed). `sweep` moves the capsule from one position toward another and
/// returns where it ends (`CharacterController.Move` against walls, see `sweep`).
pub fn follow(
    current: Vec3,
    target: Vec3,
    max_speed: f32,
    vertical_limit: f32,
    dt: f32,
    mut sweep: impl FnMut(Vec3, Vec3) -> Vec3,
) -> Follow {
    if !target.iter().all(|v| v.is_finite()) {
        return Follow::Rejected;
    }
    let (dx, dy, dz) = (
        target[0] - current[0],
        target[1] - current[1],
        target[2] - current[2],
    );
    let horizontal = (dx * dx + dz * dz).sqrt();
    // `FpcMotor.DesiredMove` checks its horizontal dead zone before override tolerances.
    // With no horizontal input the server keeps its own height and integrates gravity normally.
    if horizontal < MIN_MOVE_DIFF {
        return Follow::Moved(current);
    }
    if horizontal - MOVE_TOLERANCE >= max_speed || dy.abs() >= vertical_limit {
        return Follow::Rejected;
    }
    let step = (max_speed * dt).min(horizontal) / horizontal;
    let next = [current[0] + dx * step, current[1], current[2] + dz * step];
    Follow::Moved(sweep(current, next))
}

/// How many times a horizontal move slides along what it hits.
const SLIDE_ITERATIONS: usize = 3;

/// The horizontal part of `CharacterController.Move`: the capsule centered at `from` moves
/// toward `to` (same height), stopping a skin width short of what it hits and sliding along it.
/// `cast` sweeps a sphere of the capsule's radius from an origin along a direction within a
/// distance and returns the hit distance and normal. The lowest sphere is swept from the step
/// offset up, so steps and the floor do not stop the move (the vertical step climbs them).
pub fn sweep(
    from: Vec3,
    to: Vec3,
    capsule: &Capsule,
    step_offset: f32,
    slope_limit: f32,
    mut cast: impl FnMut(Vec3, Vec3, f32) -> Option<(f32, Vec3)>,
) -> Vec3 {
    let half = capsule.half();
    let mut p = from;
    let mut d = [to[0] - from[0], 0.0, to[2] - from[2]];
    for _ in 0..SLIDE_ITERATIONS {
        let dist = (d[0] * d[0] + d[2] * d[2]).sqrt();
        if dist < 1e-5 {
            break;
        }
        let dir = [d[0] / dist, 0.0, d[2] / dist];
        let low = (step_offset).min(2.0 * half);
        let origins = [[p[0], p[1] - half + low, p[2]], [p[0], p[1] + half, p[2]]];
        let walkable = slope_limit.to_radians().cos();
        let hit = origins
            .iter()
            .filter_map(|&o| cast(o, dir, dist + capsule.skin_width))
            // Floors and slopes within the limit are climbed by the vertical step, not walled
            // off here.
            .filter(|(_, normal)| normal[1] < walkable)
            .min_by(|a, b| a.0.total_cmp(&b.0));
        let Some((t, normal)) = hit else {
            p = [p[0] + d[0], p[1], p[2] + d[2]];
            break;
        };
        let travel = (t - capsule.skin_width).clamp(0.0, dist);
        p = [p[0] + dir[0] * travel, p[1], p[2] + dir[2] * travel];
        // Keep only horizontal tangential motion. This prevents climbing a steep slope but
        // permits sliding along it, including near-vertical walls with a slightly tilted normal.
        let n_len = (normal[0] * normal[0] + normal[2] * normal[2]).sqrt();
        let left = dist - travel;
        if n_len < 1e-5 || left < 1e-5 {
            break;
        }
        let n = [normal[0] / n_len, 0.0, normal[2] / n_len];
        let rest = [dir[0] * left, 0.0, dir[2] * left];
        let into = rest[0] * n[0] + rest[2] * n[2];
        d = if into < 0.0 {
            [rest[0] - n[0] * into, 0.0, rest[2] - n[2] * into]
        } else {
            rest
        };
    }
    p
}

/// A role's `CharacterController` (`CharacterControllerSettingsPreset`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Capsule {
    pub radius: f32,
    pub height: f32,
    pub step_offset: f32,
    pub skin_width: f32,
}

impl Capsule {
    /// From the capsule's center to the center of its lowest (and highest) sphere.
    fn half(&self) -> f32 {
        (self.height / 2.0 - self.radius).max(0.0)
    }

    /// Downward stick-to-ground query, starting above the contact so the cast can see a
    /// surface already touching the bottom sphere.
    pub(crate) fn ground_probe(&self, position: Vec3, step_offset: f32, dt: f32) -> (Vec3, f32) {
        (
            [
                position[0],
                position[1] - self.half() + step_offset,
                position[2],
            ],
            step_offset + STICK_TO_GROUND * dt + self.skin_width,
        )
    }

    /// `FpcMotor.DesiredMove` on the server: the step offset grows while the client is above
    /// the server's position, up to the height.
    pub fn step_offset(&self, target_rise: f32, jump_speed: f32) -> f32 {
        let extra =
            (target_rise * STEP_DIFF_MULTIPLIER).clamp(0.0, JUMP_TO_STEP_OFFSET * jump_speed);
        (self.step_offset + extra).min(self.height)
    }
}

/// `FpcStateProcessor.CrouchPercent`: how far the character has lowered, smoothed the same way
/// the original does (`UpdateCrouching`, `IncreasedCrouch`, `DecreasedCrouch`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Crouch {
    pub percent: f32,
}

impl Crouch {
    /// One `FpcStateProcessor.UpdateMovementState` crouch step. `crouch_speed` is the role's
    /// `CrouchSpeed` (0 means the role cannot crouch at all), `height` its standing height,
    /// `crouch_height` the height at full crouch and `max_height` the result of `GetMaxHeight`
    /// at the current position. Returns whether the capsule changed.
    pub fn update(
        &mut self,
        crouching: bool,
        crouch_speed: f32,
        height: f32,
        crouch_height: f32,
        dt: f32,
        max_height: impl FnOnce() -> f32,
    ) -> bool {
        if self.percent <= 0.0 && !crouching {
            return false;
        }
        if crouching && crouch_height < height && crouch_speed != 0.0 {
            self.percent = self.increased(dt);
        } else {
            let max_height = max_height();
            let fit = inverse_lerp(height, crouch_height, max_height);
            self.percent = self.decreased(dt).max(fit);
        }
        true
    }

    fn decreased(&self, dt: f32) -> f32 {
        let t = (self.percent - 0.5).abs() * 2.0;
        let speed = 5.0 + (0.4 - 5.0) * t;
        (self.percent - dt * speed).max(0.0)
    }

    fn increased(&self, dt: f32) -> f32 {
        let speed = smooth_step(4.5, 0.8, self.percent);
        (self.percent + dt * speed).min(1.0)
    }

    /// The capsule height and how far its center moves down at the current percentage.
    pub fn capsule(&self, height: f32, crouch_height: f32) -> (f32, f32) {
        let p = self.percent.clamp(0.0, 1.0);
        let center = (height - crouch_height) / 2.0 * p;
        (height + (crouch_height - height) * p, center)
    }
}

pub(crate) fn inverse_lerp(a: f32, b: f32, value: f32) -> f32 {
    if a == b {
        return 0.0;
    }
    ((value - a) / (b - a)).clamp(0.0, 1.0)
}

/// `Mathf.SmoothStep(a, b, t)`.
fn smooth_step(a: f32, b: f32, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let t = t * t * (3.0 - 2.0 * t);
    a + (b - a) * t
}

/// The vertical motion of the server's character controller: `MoveDirection.y`, grounding and
/// `_maxFallSpeed` (`FpcMotor.UpdateGrounded` and `UpdateFloating`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vertical {
    pub velocity: f32,
    pub grounded: bool,
    max_fall: f32,
    /// `FpcJumpController.WantsToJump`: the client sent the jump bit.
    pub wants_jump: bool,
}

/// What a vertical step did.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VerticalStep {
    pub y: f32,
    /// The highest fall speed of a fall that just ended.
    pub landed: Option<f32>,
    /// A jump started this frame.
    pub jumped: bool,
}

impl Vertical {
    /// Forget the motion (the server moved the player): it falls until it finds the ground.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// The largest possible `|MoveDirection.y|` tolerance, including the grounded stick force.
    pub fn speed(&self) -> f32 {
        if self.grounded {
            STICK_TO_GROUND.max(self.velocity.abs())
        } else {
            self.velocity.abs()
        }
    }

    /// The follow tolerance for a received height change. `FpcJumpController.ProcessJump` sets
    /// `MoveDirection.y = -StickToGroundForce` while grounded: StickToGroundForce widens only the
    /// downward tolerance. A client claiming to be above the server still needs a jump.
    pub fn speed_for(&self, rise: f32) -> f32 {
        if self.grounded && rise < 0.0 {
            STICK_TO_GROUND.max(self.velocity.abs())
        } else {
            self.velocity.abs()
        }
    }

    /// One frame of a capsule centered at `position` (already moved horizontally). `cast`
    /// sweeps a sphere of the capsule's radius from an origin (the center of an end sphere) up
    /// (`1.0`) or down (`-1.0`) and returns the distance to the first surface.
    #[allow(clippy::too_many_arguments)]
    pub fn step(
        &mut self,
        position: Vec3,
        capsule: &Capsule,
        step_offset: f32,
        jump_speed: f32,
        gravity: Vec3,
        dt: f32,
        cast: impl Fn(Vec3, f32, f32) -> Option<f32>,
    ) -> VerticalStep {
        let half = capsule.half();
        let mut out = VerticalStep {
            y: position[1],
            landed: None,
            jumped: false,
        };
        if self.grounded {
            // FpcJumpController.ProcessJump.
            if self.wants_jump && jump_speed > 0.0 {
                self.wants_jump = false;
                self.grounded = false;
                self.velocity = jump_speed;
                out.jumped = true;
            } else {
                self.wants_jump = false;
                // Move with the stick-to-ground speed: the ground below (or a step up to the
                // step offset) keeps it grounded.
                let (origin, reach) = capsule.ground_probe(position, step_offset, dt);
                if let Some(t) = cast(origin, -1.0, reach) {
                    // Unity CharacterController maintains skinWidth between the capsule and a
                    // supporting surface. The sphere cast reports geometric contact instead.
                    out.y = origin[1] - t + half + capsule.skin_width;
                    self.velocity = 0.0;
                    return out;
                }
                // FpcMotor.UpdateGrounded moves with StickToGroundForce, then clears
                // vertical velocity when the controller loses its support. Gravity starts
                // on the next floating update.
                self.grounded = false;
                self.velocity = 0.0;
                out.y -= STICK_TO_GROUND * dt;
                return out;
            }
        }
        // UpdateFloating: `MoveDirection += 0.5 * dt * Gravity` before the move and again
        // after it. Only the y component moves the server's copy; the horizontal part belongs
        // to the client's `DesiredMove`.
        let half_g = 0.5 * dt * gravity[1];
        self.velocity += half_g;
        let dy = self.velocity * dt;
        if dy < 0.0 {
            let bottom = [position[0], position[1] - half, position[2]];
            match cast(bottom, -1.0, capsule.skin_width - dy) {
                Some(t) => {
                    out.y = position[1] - t + capsule.skin_width;
                    self.velocity += half_g;
                    let speed = self.max_fall.max(-self.velocity);
                    self.max_fall = 0.0;
                    self.velocity = 0.0;
                    self.grounded = true;
                    out.landed = Some(speed);
                    return out;
                }
                None => out.y = position[1] + dy,
            }
        } else if dy > 0.0 {
            let top = [position[0], position[1] + half, position[2]];
            match cast(top, 1.0, dy) {
                // A ceiling stops the rise.
                Some(t) => {
                    out.y = position[1] + t;
                    self.velocity = 0.0;
                }
                None => out.y = position[1] + dy,
            }
        }
        self.velocity += half_g;
        self.max_fall = self.max_fall.max(-self.velocity);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HUMAN: Speeds = Speeds {
        crouch: 0.0,
        sneak: 1.6,
        walk: 3.9,
        sprint: 5.4,
        jump: 4.9,
    };

    // Human Default Fall Damage Settings.
    const HUMAN_FALL: FallDamage = FallDamage {
        enabled: true,
        min_velocity: 14.5,
        power: 0.8,
        multiplier: 31.4,
        absolute: 10.0,
        immunity_time: 2.5,
        max_damage: 1_000_000.0,
    };

    #[test]
    fn scp_movement_modules_pick_their_speed() {
        use crate::roles::role;
        let scp173 = Speeds {
            crouch: 0.0,
            sneak: 0.0,
            walk: 7.3,
            sprint: 12.4,
            jump: 5.0,
        };
        let free = Some((false, false, 0.0));
        assert_eq!(role_speed(role::SCP_173, &scp173, 2, free, 0.0), (7.3, 5.0));
        assert_eq!(
            role_speed(role::SCP_173, &scp173, 2, Some((false, true, 0.0)), 0.0),
            (12.4, 5.0)
        );
        // Observed: the normal speed for 0.4 s, then nothing and no jumping.
        assert_eq!(
            role_speed(role::SCP_173, &scp173, 2, Some((true, false, 0.2)), 0.0),
            (7.3, 5.0)
        );
        assert_eq!(
            role_speed(role::SCP_173, &scp173, 2, Some((true, true, 0.5)), 0.0),
            (0.0, 0.0)
        );
        let scp049 = Speeds {
            crouch: 0.0,
            sneak: 0.0,
            walk: 4.6,
            sprint: 5.8,
            jump: 4.9,
        };
        assert_eq!(role_speed(role::SCP_049, &scp049, 3, None, 0.0), (4.6, 4.9));
        assert_eq!(role_speed(role::SCP_096, &scp049, 3, None, 0.0).0, 3.9);
        assert_eq!(role_speed(role::SCP_939, &scp049, 3, None, 0.0).0, 5.8);
        assert_eq!(role_speed(role::CLASS_D, &HUMAN, 3, None, 0.0), (5.4, 4.9));
    }

    #[test]
    fn states_without_speed_walk() {
        assert_eq!(HUMAN.validate(state::CROUCHING), state::WALKING);
        assert_eq!(HUMAN.validate(state::SNEAKING), state::SNEAKING);
        assert_eq!(HUMAN.validate(31), state::WALKING);
        assert_eq!(HUMAN.for_state(state::SPRINTING), 5.4);
        assert_eq!(HUMAN.for_state(state::CROUCHING), 3.9);
    }

    #[test]
    fn sprinting_drains_after_the_spawn_immunity_and_regenerates_after_a_second() {
        let mut s = Stamina::new(true, &StaminaSettings::default(), 0.0);
        // Spawn immunity: no drain, but the regeneration stopwatch restarts.
        assert_eq!(s.update(state::SPRINTING, 1.0, 2.0, 1.0, false, 2.0), 3);
        assert_eq!(s.value, 1.0);
        // 0.05 per second.
        for i in 0..10 {
            s.update(
                state::SPRINTING,
                1.0,
                4.0 + i as f64,
                1.0,
                false,
                4.0 + i as f64,
            );
        }
        assert!((s.value - 0.5).abs() < 1e-5);
        // Mathf.RoundToInt: 127.5 rounds to even.
        let mut half = s.clone();
        half.value = 0.5;
        assert_eq!(half.synced(), 128);
        // Invigorated: no drain.
        s.update(state::SPRINTING, 1.0, 20.0, 0.0, false, 14.0);
        assert!((s.value - 0.5).abs() < 1e-5);
        // Nothing during the regeneration cooldown, then up to 0.126 per second.
        s.update(state::WALKING, 0.5, 21.0, 1.0, false, 14.5);
        assert!((s.value - 0.5).abs() < 1e-5);
        s.update(state::WALKING, 1.0, 30.0, 1.0, false, 30.0);
        assert!((s.value - 0.626).abs() < 1e-4);
    }

    #[test]
    fn config_changes_use_immunity_and_regeneration() {
        let settings = StaminaSettings {
            use_rate: 0.1,
            spawn_immunity: 0.0,
            regen_cooldown: 2.0,
            regen_speed: 2.0,
        };
        let mut s = Stamina::new(true, &settings, 0.0);
        s.update(state::SPRINTING, 1.0, 1.0, 1.0, false, 1.0);
        assert!((s.value - 0.9).abs() < 1e-5);
        // Body armor: 1.2 times the use.
        s.update(state::SPRINTING, 1.0, 2.0, 1.2, false, 2.0);
        assert!((s.value - 0.78).abs() < 1e-5);
        // Still nothing 1.5 s later (2 s cooldown), then twice the usual regeneration.
        s.update(state::WALKING, 1.0, 3.5, 1.0, false, 3.5);
        assert!((s.value - 0.78).abs() < 1e-5);
        s.update(state::WALKING, 0.5, 20.0, 1.0, false, 20.0);
        assert!((s.value - (0.78 + 0.126)).abs() < 1e-4);
    }

    #[test]
    fn a_sprint_that_empties_stamina_still_restarts_the_regen_stopwatch() {
        let settings = StaminaSettings {
            use_rate: 1.0,
            spawn_immunity: 0.0,
            regen_cooldown: 1.0,
            regen_speed: 1.0,
        };
        let mut s = Stamina::new(true, &settings, 0.0);
        assert_eq!(s.update(state::SPRINTING, 1.0, 2.0, 1.0, false, 100.0), 3);
        assert_eq!(s.value, 0.0);
        assert_eq!(s.regen_since, 100.0);
        // One second after that tick is still inside the one-second cooldown; a stale
        // stopwatch would already have regenerated the full curve.
        s.update(state::WALKING, 1.0, 200.0, 1.0, false, 101.0);
        assert_eq!(s.value, 0.0);
    }

    #[test]
    fn exhausted_or_disabled_sprint_walks() {
        let defaults = StaminaSettings::default();
        let mut s = Stamina::new(true, &defaults, 0.0);
        s.value = 0.0;
        assert_eq!(s.update(state::SPRINTING, 0.1, 10.0, 1.0, false, 10.0), 2);
        let mut s = Stamina::new(true, &defaults, 0.0);
        assert_eq!(s.update(state::SPRINTING, 0.1, 10.0, 1.0, true, 10.0), 2);
        // SCPs keep whatever they send.
        let mut scp = Stamina::new(false, &defaults, 0.0);
        scp.value = 0.0;
        assert_eq!(scp.update(state::SPRINTING, 0.1, 10.0, 1.0, false, 10.0), 3);
    }

    #[test]
    fn a_grounded_follow_accepts_the_stick_to_ground_vertical_speed() {
        let open = |_: Vec3, to: Vec3| to;
        // `FpcJumpController.ProcessJump` sets `MoveDirection.y = -StickToGroundForce` while
        // grounded, so `FpcMotor.DesiredMove` allows a received position up to 10 m below the
        // server's even when the role's jump speed is lower. A teleport down that the original
        // accepts must not become an `FpcPositionOverrideMessage`.
        let vertical = Vertical {
            grounded: true,
            ..Default::default()
        };
        assert!(
            vertical.speed_for(-8.0) >= STICK_TO_GROUND,
            "grounded MoveDirection.y must include StickToGroundForce"
        );
        let limit = 4.9_f32.max(vertical.speed_for(-8.0));
        let Follow::Moved(p) = follow([0.0; 3], [1.0, -8.0, 0.0], 3.9, limit, 0.1, open) else {
            panic!("a legal grounded drop was rejected");
        };
        assert!((p[0] - 0.39).abs() < 1e-5 && p[1] == 0.0);
    }

    #[test]
    fn a_grounded_follow_still_rejects_an_upward_teleport() {
        let open = |_: Vec3, to: Vec3| to;
        // StickToGroundForce is negative: it must not let a grounded client claim a height
        // above the server without jumping.
        let vertical = Vertical {
            grounded: true,
            ..Default::default()
        };
        assert_eq!(vertical.speed_for(6.0), 0.0);
        let limit = 4.9_f32.max(vertical.speed_for(6.0));
        assert_eq!(
            follow([0.0; 3], [1.0, 6.0, 0.0], 3.9, limit, 0.1, open),
            Follow::Rejected
        );
    }

    #[test]
    fn a_height_only_claim_cannot_move_or_trigger_an_override() {
        let current = [0.0, 1.0, 0.0];
        assert_eq!(
            follow(current, [0.02, 12.0, 0.0], 3.9, 4.9, 0.02, |_, _| {
                panic!("a height-only claim must never reach the sweep")
            }),
            Follow::Moved(current)
        );
    }

    #[test]
    fn reducing_speed_can_turn_an_existing_offset_into_a_rejection() {
        let current = [0.0, 0.0, 0.0];
        let target = [4.695, 0.0, 0.0];
        assert!(matches!(
            follow(
                current,
                target,
                HUMAN.sprint,
                HUMAN.jump,
                1.0 / 60.0,
                |_, to| to
            ),
            Follow::Moved(_)
        ));
        assert_eq!(
            follow(
                current,
                target,
                HUMAN.walk,
                HUMAN.jump,
                1.0 / 60.0,
                |_, to| to
            ),
            Follow::Rejected
        );
    }

    #[test]
    fn follows_at_the_role_speed_and_rejects_jumps() {
        let open = |_: Vec3, to: Vec3| to;
        // 1 m away, 3.9 m/s for 0.1 s: 0.39 m; the height stays the server's.
        let Follow::Moved(p) = follow([0.0; 3], [1.0, 0.2, 0.0], 3.9, 4.9, 0.1, open) else {
            panic!("rejected");
        };
        assert!((p[0] - 0.39).abs() < 1e-5 && p[1] == 0.0);
        // Close enough to take as is.
        assert_eq!(
            follow([0.0; 3], [0.2, 0.0, 0.0], 3.9, 4.9, 0.1, open),
            Follow::Moved([0.2, 0.0, 0.0])
        );
        assert_eq!(
            follow([0.0; 3], [0.01, 3.0, 0.0], 3.9, 4.9, 0.1, open),
            Follow::Moved([0.0; 3])
        );
        // 4.4 m or more is too far for 3.9 m/s.
        assert_eq!(
            follow([0.0; 3], [4.4, 0.0, 0.0], 3.9, 4.9, 0.1, open),
            Follow::Rejected
        );
        assert_eq!(
            follow([0.0; 3], [0.2, 5.0, 0.0], 3.9, 4.9, 0.1, open),
            Follow::Rejected
        );
        assert_eq!(
            follow([0.0; 3], [f32::NAN, 0.0, 0.0], 3.9, 4.9, 0.1, open),
            Follow::Rejected
        );
        // A wall stops the server's copy, so the client falls behind and gets corrected.
        assert_eq!(
            follow([0.0; 3], [1.0, 0.0, 0.0], 3.9, 4.9, 0.1, |from, _| from),
            Follow::Moved([0.0; 3])
        );
    }

    /// A wall: the plane x = `x` facing -x, as a sphere cast of the capsule's radius sees it.
    fn wall_at(x: f32) -> impl Fn(Vec3, Vec3, f32) -> Option<(f32, Vec3)> {
        move |o: Vec3, dir: Vec3, max: f32| {
            if dir[0] <= 0.0 {
                return None;
            }
            let t = (x - CAPSULE.radius - o[0]) / dir[0];
            (t >= 0.0 && t <= max).then_some((t, [-1.0, 0.0, 0.0]))
        }
    }

    #[test]
    fn the_capsule_stops_at_walls_and_slides_along_them() {
        let free = |_: Vec3, _: Vec3, _: f32| None;
        assert_eq!(
            sweep([0.0; 3], [1.0, 0.0, 1.0], &CAPSULE, 0.22, 45.0, free),
            [1.0, 0.0, 1.0]
        );
        // Straight into a wall 1 m away: stops a skin width before the capsule touches it.
        let p = sweep(
            [0.0; 3],
            [2.0, 0.0, 0.0],
            &CAPSULE,
            0.22,
            45.0,
            wall_at(1.0),
        );
        assert!((p[0] - (1.0 - 0.36 - 0.06)).abs() < 1e-4, "{p:?}");
        // Diagonally along it: the x part stops, the z part goes on.
        let p = sweep(
            [0.5, 0.0, 0.0],
            [0.9, 0.0, 0.4],
            &CAPSULE,
            0.22,
            45.0,
            wall_at(1.0),
        );
        assert!(
            p[0] <= 1.0 - 0.36 + 1e-4 && (p[2] - 0.4).abs() < 0.1,
            "{p:?}"
        );
    }

    /// A concave room corner (solid x >= 0 and z >= 0) with both planes in contact: a legal
    /// client turn must never turn into `Follow::Rejected`. The two normals must each be used
    /// once — re-projecting the already projected vector drops the component along the second
    /// wall and makes the server fall behind.
    #[test]
    fn a_two_plane_corner_turn_never_rejects_a_legal_client() {
        let wall_x = wall_at(0.0);
        let wall_z = |o: Vec3, dir: Vec3, max: f32| {
            if dir[2] <= 0.0 {
                return None;
            }
            let t = (0.0 - CAPSULE.radius - o[2]) / dir[2];
            (t >= 0.0 && t <= max).then_some((t, [0.0, 0.0, -1.0]))
        };
        let cast = |o: Vec3, dir: Vec3, max: f32| match (wall_x(o, dir, max), wall_z(o, dir, max)) {
            (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
            (hit, None) => hit,
            (None, hit) => hit,
        };
        let mut client = [-1.0, 0.0, -CAPSULE.radius - CAPSULE.skin_width];
        let mut server = client;
        let dt = 1.0 / 30.0;
        let speed = 5.4;
        for step in 0..90 {
            let heading = if step < 30 {
                [1.0, 0.0, 0.0]
            } else if step < 60 {
                [0.0, 0.0, 1.0]
            } else {
                [-1.0, 0.0, 0.0]
            };
            let target = [
                client[0] + heading[0] * speed * dt,
                client[1],
                client[2] + heading[2] * speed * dt,
            ];
            client = sweep(client, target, &CAPSULE, CAPSULE.step_offset, 45.0, cast);
            match follow(server, client, speed, 4.9, dt, |from, to| {
                sweep(from, to, &CAPSULE, CAPSULE.step_offset, 45.0, cast)
            }) {
                Follow::Moved(p) => server = p,
                Follow::Rejected => panic!("step {step}: legal corner turn rejected"),
            }
            let lag = ((client[0] - server[0]).powi(2) + (client[2] - server[2]).powi(2)).sqrt();
            assert!(
                lag < 0.5,
                "step {step}: server fell {lag:.3} m behind at {client:?}"
            );
        }
    }

    const CAPSULE: Capsule = Capsule {
        radius: 0.36,
        height: 1.8,
        step_offset: 0.22,
        skin_width: 0.06,
    };

    /// A floor at `floor` (the capsule's end sphere touches it when its center is `half` above)
    /// and a ceiling at `ceiling`.
    fn room(floor: f32, ceiling: f32) -> impl Fn(Vec3, f32, f32) -> Option<f32> {
        move |o: Vec3, dir: f32, max: f32| {
            let t = if dir < 0.0 {
                o[1] - CAPSULE.radius - floor
            } else {
                ceiling - CAPSULE.radius - o[1]
            };
            (t >= 0.0 && t <= max).then_some(t)
        }
    }

    /// Steps until grounded: the frames, the height and the landing speed.
    fn fall(v: &mut Vertical, mut y: f32, floor: f32, jump: f32) -> (usize, f32, Option<f32>) {
        let cast = room(floor, 100.0);
        for frame in 1..2000 {
            let s = v.step(
                [0.0, y, 0.0],
                &CAPSULE,
                CAPSULE.step_offset,
                jump,
                DEFAULT_GRAVITY,
                1.0 / 60.0,
                &cast,
            );
            y = s.y;
            if s.landed.is_some() {
                return (frame, y, s.landed);
            }
        }
        (0, y, None)
    }

    #[test]
    fn leaving_support_uses_the_grounded_step_before_gravity() {
        let mut vertical = Vertical {
            grounded: true,
            ..Default::default()
        };
        let dt = 0.02;
        let start = [0.0, 5.0, 0.0];
        let no_collision = |_, _, _| None;
        let step = vertical.step(
            start,
            &CAPSULE,
            CAPSULE.step_offset,
            4.9,
            DEFAULT_GRAVITY,
            dt,
            no_collision,
        );
        assert!((step.y - (start[1] - STICK_TO_GROUND * dt)).abs() < 1e-6);
        assert!(!vertical.grounded);
        assert_eq!(vertical.velocity, 0.0);

        let falling = vertical.step(
            [start[0], step.y, start[2]],
            &CAPSULE,
            CAPSULE.step_offset,
            4.9,
            DEFAULT_GRAVITY,
            dt,
            no_collision,
        );
        assert!((falling.y - (step.y + 0.5 * DEFAULT_GRAVITY[1] * dt * dt)).abs() < 1e-6);
        assert!((vertical.velocity - DEFAULT_GRAVITY[1] * dt).abs() < 1e-6);
    }

    #[test]
    fn gravity_lands_on_the_floor_with_the_fall_speed() {
        // Unity keeps the configured skin gap between the capsule and its support.
        let half = CAPSULE.height / 2.0 + CAPSULE.skin_width;
        let mut v = Vertical::default();
        // 10 m above the floor: about 1.01 s, 19.8 m/s.
        let (frames, y, landed) = fall(&mut v, 10.0 + half, 0.0, 4.9);
        assert!((58..=62).contains(&frames), "{frames}");
        assert!((y - half).abs() < 1e-4, "{y}");
        let speed = landed.unwrap();
        assert!(
            (speed - (2.0 * GRAVITY * 10.0f32).sqrt()).abs() < 0.4,
            "{speed}"
        );
        assert!(v.grounded);
        let damage = HUMAN_FALL.on_landing(speed, 10.0).unwrap();
        assert!(damage > 100.0, "{damage}");
        // Spawn immunity.
        assert_eq!(HUMAN_FALL.on_landing(speed, 2.0), None);
        // Grounded, it stays on the floor and steps up a 0.2 m step.
        let floor = room(0.0, 100.0);
        let s = v.step(
            [0.0, half, 0.0],
            &CAPSULE,
            CAPSULE.step_offset,
            4.9,
            DEFAULT_GRAVITY,
            1.0 / 60.0,
            &floor,
        );
        assert_eq!((s.y, s.landed, v.grounded), (half, None, true));
        let step = room(0.2, 100.0);
        let s = v.step(
            [0.0, half, 0.0],
            &CAPSULE,
            CAPSULE.step_offset,
            4.9,
            DEFAULT_GRAVITY,
            1.0 / 60.0,
            &step,
        );
        assert!((s.y - (half + 0.2)).abs() < 1e-4 && v.grounded);
    }

    #[test]
    fn grounded_capsule_keeps_native_skin_separation() {
        // Independent Unity CharacterController capture: on a flat floor a grounded capsule
        // keeps its radius/half-height plus its configured skin width above the surface.
        let floor = room(0.0, 100.0);
        let mut vertical = Vertical {
            grounded: true,
            ..Default::default()
        };
        let expected = CAPSULE.height / 2.0 + CAPSULE.skin_width;
        let first = vertical.step(
            [0.0, 1.0, 0.0],
            &CAPSULE,
            CAPSULE.step_offset,
            4.9,
            DEFAULT_GRAVITY,
            1.0 / 60.0,
            &floor,
        );
        assert!(
            (first.y - expected).abs() < 1e-5,
            "grounded y={} expected={expected}",
            first.y
        );
        let again = vertical.step(
            [0.0, first.y, 0.0],
            &CAPSULE,
            CAPSULE.step_offset,
            4.9,
            DEFAULT_GRAVITY,
            1.0 / 60.0,
            &floor,
        );
        assert!((again.y - expected).abs() < 1e-5);
    }

    #[test]
    fn custom_gravity_changes_the_fall_and_zero_gravity_floats() {
        // `FpcGravityController.GetGravity` defaults to (0, -19.6, 0); a weaker one falls
        // slower and a zero one keeps the capsule in the air.
        let half = CAPSULE.height / 2.0;
        let weak = [0.0, -GRAVITY / 4.0, 0.0];
        let cast = room(0.0, 100.0);
        let mut v = Vertical::default();
        let mut y = half + 5.0;
        let mut frames = 0;
        for frame in 1..2000 {
            let s = v.step(
                [0.0, y, 0.0],
                &CAPSULE,
                CAPSULE.step_offset,
                4.9,
                weak,
                1.0 / 60.0,
                &cast,
            );
            y = s.y;
            if s.landed.is_some() {
                frames = frame;
                break;
            }
        }
        // 5 m at a quarter of the gravity takes twice as long (t ~ 1 / sqrt(g)): 86 frames
        // instead of 61.
        assert!((80..=95).contains(&frames), "{frames}");
        let mut v = Vertical::default();
        for _ in 0..60 {
            v.step(
                [0.0, half + 5.0, 0.0],
                &CAPSULE,
                CAPSULE.step_offset,
                4.9,
                [0.0, 0.0, 0.0],
                1.0 / 60.0,
                &cast,
            );
        }
        assert_eq!(v.velocity, 0.0);
        assert!(!v.grounded);
    }

    #[test]
    fn a_jump_needs_the_ground_and_a_ceiling_stops_it() {
        // Standing on the floor: the center is half the height above it.
        let half = CAPSULE.height / 2.0;
        let mut v = Vertical {
            grounded: true,
            wants_jump: true,
            ..Default::default()
        };
        let cast = room(0.0, 100.0);
        let s = v.step(
            [0.0, half, 0.0],
            &CAPSULE,
            CAPSULE.step_offset,
            4.9,
            DEFAULT_GRAVITY,
            1.0 / 60.0,
            &cast,
        );
        assert!(s.jumped && !v.grounded && v.velocity > 4.0);
        // The jump peaks at v^2 / 2g = 0.61 m and lands at about 4.9 m/s, under any damage.
        let (_, y, landed) = fall(&mut v, s.y, 0.0, 4.9);
        assert!((y - (half + CAPSULE.skin_width)).abs() < 1e-4);
        assert!((landed.unwrap() - 4.9).abs() < 0.4);
        assert_eq!(HUMAN_FALL.on_landing(landed.unwrap(), 10.0), None);
        // In the air a jump request waits for the ground.
        let mut v = Vertical {
            wants_jump: true,
            ..Default::default()
        };
        let s = v.step(
            [0.0, 5.0, 0.0],
            &CAPSULE,
            CAPSULE.step_offset,
            4.9,
            DEFAULT_GRAVITY,
            1.0 / 60.0,
            &cast,
        );
        assert!(!s.jumped && v.velocity < 0.0);
        // A low ceiling: the rise stops under it.
        let mut v = Vertical {
            grounded: true,
            wants_jump: true,
            ..Default::default()
        };
        // Leave enough space for the native ground skin so the initial pose is not overlapping.
        let low = room(0.0, CAPSULE.height + 0.20);
        let mut y = half;
        for _ in 0..10 {
            y = v
                .step(
                    [0.0, y, 0.0],
                    &CAPSULE,
                    CAPSULE.step_offset,
                    4.9,
                    DEFAULT_GRAVITY,
                    1.0 / 60.0,
                    &low,
                )
                .y;
        }
        assert!(y <= half + 0.20 + 1e-4, "{y}");
    }

    #[test]
    fn step_offset_grows_toward_a_higher_client() {
        assert_eq!(CAPSULE.step_offset(0.0, 4.9), 0.22);
        assert!((CAPSULE.step_offset(0.5, 4.9) - (0.22 + 0.8)).abs() < 1e-5);
        // 0.22 + 0.35 * 4.9 is above the height.
        assert_eq!(CAPSULE.step_offset(5.0, 4.9), CAPSULE.height);
    }

    #[test]
    fn crouch_lowers_the_capsule_and_blends_the_speed() {
        use crate::roles::role;
        let mut crouch = Crouch::default();
        assert!(!crouch.update(false, 1.5, 1.8, 1.0, 0.1, || 1.8));
        for _ in 0..200 {
            crouch.update(true, 1.5, 1.8, 1.0, 0.1, || 1.8);
        }
        assert_eq!(crouch.percent, 1.0);
        let (height, center) = crouch.capsule(1.8, 1.0);
        assert!((height - 1.0).abs() < 1e-6);
        assert!((center - 0.4).abs() < 1e-6);
        // A ceiling at 1.4 m only lets it stand up to `InverseLerp(1.8, 1.0, 1.4) = 0.5`.
        let mut under = Crouch { percent: 0.2 };
        under.update(false, 1.5, 1.8, 1.0, 0.1, || 1.4);
        assert!((under.percent - 0.5).abs() < 1e-6);

        let speeds = Speeds {
            crouch: 1.5,
            ..HUMAN
        };
        assert!(
            (role_speed(role::CLASS_D, &speeds, state::WALKING, None, 0.5).0 - 2.7).abs() < 1e-6
        );
        assert_eq!(
            role_speed(role::CLASS_D, &speeds, state::WALKING, None, 0.0).0,
            3.9
        );
    }

    #[test]
    fn nearly_vertical_wall_allows_tangential_motion_without_crossing() {
        // The extracted LCZ airlock collider in the owner trace had normal
        // (-0.99999845, 0.00175219, 0), i.e. a near-vertical wall.
        let wall = |origin: Vec3, dir: Vec3, max: f32| {
            if dir[0] <= 0.0 {
                return None;
            }
            let distance = (0.50 - origin[0]).max(0.0) / dir[0];
            (distance <= max).then_some((distance, [-0.99999845, 0.00175219, 0.0]))
        };
        let p = sweep([0.0; 3], [1.0, 0.0, 1.0], &CAPSULE, 0.22, 45.0, wall);
        assert!(p[0] <= 0.5, "must not cross the wall: {p:?}");
        assert!(p[2] > 0.9, "must slide along the wall: {p:?}");
    }

    #[test]
    fn slopes_within_the_limit_are_climbed_and_steeper_ones_stop_the_move() {
        // A 30 degree slope: walkable with a 45 degree limit, the vertical step climbs it.
        let gentle =
            |_: Vec3, dir: Vec3, _: f32| (dir[0] > 0.0).then_some((1.0, [-0.5, 0.866, 0.0]));
        assert_eq!(
            sweep([0.0; 3], [2.0, 0.0, 0.0], &CAPSULE, 0.22, 45.0, gentle),
            [2.0, 0.0, 0.0]
        );
        // A 60 degree slope is too steep: the move stops one skin width before the surface.
        let steep =
            |_: Vec3, dir: Vec3, _: f32| (dir[0] > 0.0).then_some((1.0, [-0.866, 0.5, 0.0]));
        let p = sweep([0.0; 3], [2.0, 0.0, 0.0], &CAPSULE, 0.22, 45.0, steep);
        assert!((p[0] - 0.94).abs() < 1e-5, "{p:?}");
        // With a 70 degree limit the same surface is walkable.
        assert_eq!(
            sweep([0.0; 3], [2.0, 0.0, 0.0], &CAPSULE, 0.22, 70.0, steep),
            [2.0, 0.0, 0.0]
        );
    }
}
