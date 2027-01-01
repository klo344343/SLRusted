//! SCP-939 (`Scp939Role` and its subroutines): the claw attack (`Scp939ClawAbility` on
//! `ScpAttackAbilityBase`), the focus that slows and aims the lunge (`Scp939FocusAbility` +
//! `Scp939FocusKeySync`), the lunge (`Scp939LungeAbility`), the amnestic cloud
//! (`Scp939AmnesticCloudAbility` + `Scp939AmnesticCloudInstance`) and the damaged effect
//! (`Scp939DamagedEffect`).
//!
//! The attack's detection sphere and the lunge's line of sight run against the collision world
//! and the players' hitbox models; without one (no colliders.json) walls do not block them.
//! Mimicry and surface ripples are integrated separately by the session.

use std::collections::HashMap;

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};
use rand::Rng;
use sl_mapgen::data::AnimationCurveData;
use sl_net::ConnectionId;

use crate::damage::scp939_damage;
use crate::fpc::read_player_id;
use crate::geometry::{Bounds, Camera, Vec3, add, normalized, rotate, scale, sqr_distance, sub};
use crate::roles::role;
use crate::scp173::{Recipients, is_enemy_of_scps};
use crate::spawnpoints::{HumanRoleData, base_role};
use crate::subroutines::AbilityCooldown;
use crate::waypoints::{RelativePosition, Waypoints};

/// `Scp939ClawAbility` (`BaseCooldown` 0.72f).
const CLAW_DAMAGE: f32 = 40.0;
const CLAW_COOLDOWN: f64 = 0.72;
const ATTACK_TOLERANCE: f64 = 0.2;
/// `Scp939LungeAbility`.
pub const LUNGE_DAMAGE: f32 = 120.0;
pub const LUNGE_SECONDARY_DAMAGE: f32 = 30.0;
/// `Scp939FocusAbility`.
const FOCUS_RESEND_COOLDOWN: f64 = 1.5;
const FOCUS_ANGLE_SYNC_ACCURACY: f32 = 64.0;
/// `Scp939Motor`.
const FOCUS_TOLERANCE_OFFSET: f32 = 0.13;
const FOCUS_TIME_TOLERANCE: f32 = 3.5;
/// `Scp939DamagedEffect`.
const DAMAGED_ABSOLUTE_COOLDOWN: f64 = 3.0;
const DAMAGED_HIGH_COOLDOWN: f64 = 10.0;
const DAMAGED_HIGH_THRESHOLD: f32 = 90.0;
const DAMAGED_HIGH_DECAY: f32 = 80.0;
/// `Scp939LungeState`.
pub mod lunge_state {
    pub const NONE: u8 = 0;
    pub const TRIGGERED: u8 = 1;
    pub const LAND_HIT: u8 = 2;
    pub const LAND_REGULAR: u8 = 3;
    pub const LAND_HARSH: u8 = 4;
}
/// `ScpAttackAbilityBase.AttackResult`.
pub mod attack_result {
    pub const NONE: u8 = 0;
    pub const ATTACKED_OBJECT: u8 = 1;
    pub const ATTACKED_PLAYER: u8 = 2;
    pub const KILLED_PLAYER: u8 = 6;
}
/// `Scp939AmnesticCloudInstance.CloudState`.
pub mod cloud_state {
    pub const SPAWNING: u8 = 0;
    pub const CREATED: u8 = 1;
    pub const DESTROYED: u8 = 2;
}

/// SCP-939's prefab data: subroutine sync indices and serialized settings.
#[derive(Clone, Debug)]
pub struct Scp939Params {
    pub claw: u8,
    pub focus: u8,
    pub focus_key: u8,
    pub lunge: u8,
    pub damaged: u8,
    pub cloud: u8,
    pub(crate) recorder: Option<u8>,
    pub(crate) transmitter: Option<u8>,
    pub(crate) mimic_point: Option<u8>,
    pub(crate) mimic_point_max_distance: Option<f32>,
    pub(crate) environmental: Option<u8>,
    pub(crate) environmental_cooldown: Option<f64>,
    pub(crate) environmental_sequences: usize,
    pub(crate) surface_ripple: Option<u8>,
    pub(crate) firearm_ripple: Option<u8>,
    pub(crate) footstep_ripple: Option<u8>,
    pub(crate) pickup_ripple: Option<u8>,
    /// `Scp939ClawAbility._detectionRadius` / `_detectionOffset`.
    pub detection_radius: f32,
    pub detection_offset: f32,
    /// `Scp939FocusAbility._transitionSpeed`.
    pub focus_transition_speed: f32,
    /// `Scp939LungeAbility` tolerances and curves.
    pub harsh_landing_height: f32,
    pub lunge_angle_limit: f32,
    pub overall_tolerance: f32,
    pub bottom_tolerance: f32,
    pub secondary_range_sqr: f32,
    pub jump_speed_over_pitch: AnimationCurveData,
    pub forward_speed_over_pitch: AnimationCurveData,
    /// `Scp939AmnesticCloudAbility._failedCooldown` / `_placedCooldown`.
    pub cloud_failed_cooldown: f64,
    pub cloud_placed_cooldown: f64,
    /// The cloud instance's balance (`Scp939AmnesticCloudInstance`).
    pub cloud_min_hold: f32,
    pub cloud_max_hold: f32,
    pub cloud_amnesia_duration: f32,
    pub cloud_pause_duration: f32,
    pub cloud_destroy_time: f32,
    pub cloud_max_height_distance: f32,
    pub cloud_source_offset: Vec3,
    pub cloud_range_over_held: AnimationCurveData,
    pub cloud_duration_over_held: AnimationCurveData,
    /// The movement speeds.
    pub walk_speed: f32,
    pub sprint_speed: f32,
    pub radius: f32,
    pub height: f32,
}

impl Scp939Params {
    pub fn from_roles(roles: &[HumanRoleData]) -> Option<Self> {
        let data = base_role(roles, i32::from(role::SCP_939))?;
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
        let claw = fields(".Scp939ClawAbility")?;
        let focus = fields(".Scp939FocusAbility")?;
        let lunge = fields(".Scp939LungeAbility")?;
        let cloud = fields(".Scp939AmnesticCloudAbility")?;
        let instance = &cloud["instance"];
        let movement = data.movement.as_ref()?;
        Some(Self {
            claw: index(".Scp939ClawAbility")?,
            focus: index(".Scp939FocusAbility")?,
            focus_key: index(".Scp939FocusKeySync")?,
            lunge: index(".Scp939LungeAbility")?,
            // 15.0 removed `Scp939DamagedEffect` from the role entirely; 0 disables its RPC.
            damaged: index(".Scp939DamagedEffect").unwrap_or(0),
            cloud: index(".Scp939AmnesticCloudAbility")?,
            recorder: index(".MimicryRecorder"),
            transmitter: index(".MimicryTransmitter"),
            mimic_point: index(".MimicPointController"),
            mimic_point_max_distance: fields(".MimicPointController")
                .and_then(|f| float(&f["<MaxDistance>k__BackingField"])),
            environmental: index(".EnvironmentalMimicry"),
            environmental_cooldown: fields(".EnvironmentalMimicry")
                .and_then(|f| f["_activationCooldown"].as_f64()),
            environmental_sequences: fields(".EnvironmentalMimicry")
                .and_then(|f| f["sequence_count"].as_u64())
                .unwrap_or(0) as usize,
            surface_ripple: index(".SurfaceRippleTrigger"),
            firearm_ripple: index(".FirearmRippleTrigger"),
            footstep_ripple: index(".FootstepRippleTrigger"),
            pickup_ripple: index(".PickupRippleTrigger"),
            detection_radius: float(&claw["_detectionRadius"])?,
            detection_offset: float(&claw["_detectionOffset"])?,
            focus_transition_speed: float(&focus["_transitionSpeed"])?,
            harsh_landing_height: float(&lunge["_harshLandingHeight"])?,
            lunge_angle_limit: float(&lunge["_lungeAngleLimit"])?,
            overall_tolerance: float(&lunge["_overallTolerance"])?,
            bottom_tolerance: float(&lunge["_bottomTolerance"])?,
            secondary_range_sqr: float(&lunge["_secondaryRangeSqr"])?,
            jump_speed_over_pitch: curve(&lunge["_jumpSpeedOverPitch"])?,
            forward_speed_over_pitch: curve(&lunge["_forwardSpeedOverPitch"])?,
            cloud_failed_cooldown: cloud["_failedCooldown"].as_f64()?,
            cloud_placed_cooldown: cloud["_placedCooldown"].as_f64()?,
            cloud_min_hold: float(&instance["_minHoldTime"])?,
            cloud_max_hold: float(&instance["_maxHoldTime"])?,
            cloud_amnesia_duration: float(&instance["_amnesiaDuration"])?,
            cloud_pause_duration: float(&instance["_pauseDuration"])?,
            cloud_destroy_time: float(&instance["_destroyTime"])?,
            cloud_max_height_distance: float(&instance["<MaxHeightDistance>k__BackingField"])?,
            cloud_source_offset: [
                float(&instance["<SourceOffset>k__BackingField"]["x"])?,
                float(&instance["<SourceOffset>k__BackingField"]["y"])?,
                float(&instance["<SourceOffset>k__BackingField"]["z"])?,
            ],
            cloud_range_over_held: curve(&instance["_rangeOverHeldTime"])?,
            cloud_duration_over_held: curve(&instance["_durationOverHeldTime"])?,
            walk_speed: movement.walk_speed,
            sprint_speed: movement.sprint_speed,
            radius: movement.radius,
            height: movement.height,
        })
    }
}

/// The collision world with the masks SCP-939's abilities query.
#[derive(Clone, Copy)]
pub struct Collisions<'a> {
    pub world: &'a sl_physics::PhysicsWorld,
    /// `PlayerRolesUtils.AttackMask` for the lunge's line of sight.
    pub attack: u32,
}

impl<'a> Collisions<'a> {
    pub fn new(world: &'a sl_physics::PhysicsWorld) -> Self {
        let l = &world.layers();
        Self {
            world,
            attack: l.mask(&["Default", "Door", "Glass"]),
        }
    }
}

/// What SCP-939's checks run against.
#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub waypoints: &'a Waypoints,
    pub collisions: Option<Collisions<'a>>,
    pub now: f64,
    pub simulation_now: f64,
}

/// SCP-939 itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Me {
    pub conn: ConnectionId,
    pub player_id: i32,
    pub position: Vec3,
    pub camera: Camera,
    pub grounded: bool,
    /// The hub's yaw (the lunge freezes the focus rotation).
    pub yaw: f32,
    pub recent: Bounds,
    /// `HealthStat.CurValue` / `HumeShieldStat.CurValue` (the damaged effect).
    pub health: f32,
    pub hume_shield: f32,
    /// `HealthStat.MaxValue` (the damaged effect normalizes the health for the shield curve).
    pub max_health: f32,
}

/// Another player as SCP-939's abilities see it.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub conn: ConnectionId,
    pub player_id: i32,
    pub team: i32,
    pub fpc: bool,
    /// `IsFlamingo()` excludes every SCP-1507 form from the cloud, regardless of team.
    pub flamingo: bool,
    pub position: Vec3,
    pub yaw: f32,
    pub radius: f32,
    pub height: f32,
    /// Whether the claw's detection sphere overlaps this player's hitboxes (session-computed).
    pub hitbox_hit: bool,
    pub recent: Bounds,
    /// `Invigorated.IsEnabled` (the cloud does not amnesia an invigorated player).
    pub invigorated: bool,
}

/// A destructible the claw found (a window or a damageable door).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Destructible {
    pub net_id: u32,
    pub center: Vec3,
    pub is_window: bool,
}

/// What the session does for SCP-939.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Rpc {
        index: u8,
        payload: Vec<u8>,
        to: Recipients,
    },
    /// `DealDamage(Scp939DamageHandler)`. `hit_position` is the lunge's claimed owner position
    /// (`_hitPos`, serialized as a `RelativePosition` for `LungeSecondary`).
    Damage {
        target: ConnectionId,
        damage: f32,
        damage_type: u8,
        hit_position: RelativePosition,
    },
    DamageDestructible {
        net_id: u32,
        damage: f32,
        is_window: bool,
    },
    /// `Hitmarker.SendHitmarkerDirectly(owner, size)`.
    Hitmarker(f32),
    /// `EnableEffect<AmnesiaVision>(duration)` on a player in the cloud.
    Amnesia {
        target: ConnectionId,
        duration: f32,
    },
    /// `AmnesiaVision.IsEnabled = false` (the cloud paused).
    ClearAmnesia {
        target: ConnectionId,
    },
    /// The cloud hazard object spawns / is destroyed (the session manages the object).
    SpawnCloud {
        position: Vec3,
        /// `_syncHoldTime` at creation: always 0 (the instance syncs it as the key is held).
        hold_byte: u8,
    },
    /// The successfully placed hazard announces its audio/model cue once.
    PlayCloudCreateSound,
    DestroyCloud,
    RetireCloud(Box<Cloud>),
}

/// The server-side state of one SCP-939.
#[derive(Clone, Debug)]
pub struct Scp939 {
    pub(crate) mimicry: crate::scp939_mimicry::Mimicry,
    pub(crate) hearing_footsteps: HashMap<ConnectionId, f64>,
    /// `Scp939ClawAbility` (`ScpAttackAbilityBase`).
    claw_cooldown: AbilityCooldown,
    claw_triggered: bool,
    claw_result: u8,
    /// `Scp939FocusKeySync.FocusKeyHeld`.
    pub focus_key_held: bool,
    /// `Scp939FocusAbility`.
    pub focus_state: f32,
    focus_target: bool,
    focus_frozen_rot: f32,
    focus_frozen_waypoint: u8,
    focus_frozen_relative_rot: f32,
    focus_frozen_at: f64,
    focus_send_cooldown: AbilityCooldown,
    /// `Scp939LungeAbility`.
    pub lunge_state: u8,
    lunge_trigger_pos: Vec3,
    lunge_pitch: f32,
    lunge_was_airborne: bool,
    /// `Scp939AmnesticCloudAbility`.
    pub cloud_target: bool,
    cloud_cooldown: AbilityCooldown,
    cloud_hold_start: f64,
    cloud_send_duration: f32,
    /// The active cloud instance (one at a time per SCP-939).
    pub cloud: Option<Cloud>,
    /// `Scp939DamagedEffect`.
    damaged_last: f64,
    damaged_total: f32,
}

/// A spawned amnestic cloud (`Scp939AmnesticCloudInstance`).
#[derive(Clone, Debug, PartialEq)]
pub struct Cloud {
    pub position: Vec3,
    pub state: u8,
    /// `_syncHoldTime` as the instance writes it: `RoundToInt(NormalizedHoldTime * 255)`, where
    /// `NormalizedHoldTime = Clamp01(HoldDuration / _maxHoldTime)`.
    pub hold_byte: u8,
    pub hold_time: f32,
    pub range: f32,
    pub duration: f32,
    pub elapsed: f32,
    last_simulation_time: f64,
    /// The players inside (`AffectedPlayers`).
    pub affected: Vec<ConnectionId>,
    /// `_overallCooldown` (the pause after an attack).
    pub pause_until: f64,
    /// `_individualCooldown`, keyed by `AttackerDamageHandler.Attacker.NetId`. Rust effects are
    /// keyed by connection, so the net id is mapped to its local connection.
    pub individual_until: HashMap<ConnectionId, f64>,
    /// `Scp939AmnesticCloudInstance.ServerUpdateDestroyed`: the network object outlives the
    /// hazard by `_destroyTime` while the client fades it.
    pub destroy_at: Option<f64>,
}

impl Cloud {
    pub(crate) fn begin_fade(&mut self, simulation_now: f64, duration: f32) {
        self.state = cloud_state::DESTROYED;
        self.affected.clear();
        self.individual_until.clear();
        self.destroy_at = Some(simulation_now + f64::from(duration));
    }

    /// `TemporaryHazard.Update`, `Scp939AmnesticCloudInstance.OnStay` and the fade deadline.
    pub(crate) fn advance(
        &mut self,
        p: &Scp939Params,
        now: f64,
        simulation_now: f64,
        targets: &[Target],
        out: &mut Vec<Action>,
    ) -> bool {
        if self.state == cloud_state::CREATED {
            self.elapsed += (simulation_now - self.last_simulation_time).max(0.0) as f32;
            self.last_simulation_time = simulation_now;
            if self.elapsed > self.duration {
                self.begin_fade(simulation_now, p.cloud_destroy_time);
            } else {
                self.affected.clear();
                self.individual_until.retain(|_, until| now < *until);
                let source = add(self.position, p.cloud_source_offset);
                for t in targets {
                    let dx = t.position[0] - source[0];
                    let dz = t.position[2] - source[2];
                    if !t.fpc
                        || t.flamingo
                        || !is_enemy_of_scps(t.team)
                        || (t.position[1] - source[1]).abs() > p.cloud_max_height_distance
                        || dx * dx + dz * dz > self.range * self.range
                    {
                        continue;
                    }
                    self.affected.push(t.conn);
                    if !t.invigorated
                        && now >= self.pause_until
                        && !self.individual_until.contains_key(&t.conn)
                    {
                        out.push(Action::Amnesia {
                            target: t.conn,
                            duration: p.cloud_amnesia_duration,
                        });
                    }
                }
            }
        }
        self.destroy_at.is_some_and(|at| simulation_now >= at)
    }

    pub(crate) fn forget_player(&mut self, conn: ConnectionId) {
        self.affected.retain(|&target| target != conn);
        self.individual_until.remove(&conn);
    }
}

impl Scp939 {
    /// `SpawnObject` / `ResetObject`.
    pub fn spawn(now: f64) -> Self {
        Self {
            mimicry: Default::default(),
            hearing_footsteps: HashMap::new(),
            claw_cooldown: AbilityCooldown::default(),
            claw_triggered: false,
            claw_result: attack_result::NONE,
            focus_key_held: false,
            focus_state: 0.0,
            focus_target: false,
            focus_frozen_rot: 0.0,
            focus_frozen_waypoint: 0,
            focus_frozen_relative_rot: 0.0,
            focus_frozen_at: now,
            focus_send_cooldown: AbilityCooldown::default(),
            lunge_state: lunge_state::NONE,
            lunge_trigger_pos: [0.0; 3],
            lunge_pitch: 0.0,
            lunge_was_airborne: false,
            cloud_target: false,
            cloud_cooldown: AbilityCooldown::default(),
            cloud_hold_start: 0.0,
            cloud_send_duration: 0.0,
            cloud: None,
            damaged_last: now,
            damaged_total: 0.0,
        }
    }

    /// `Scp939FocusAbility.AngularDeviation`.
    pub fn angular_deviation(&self, yaw: f32) -> f32 {
        if self.focus_state <= 0.0 {
            return 0.0;
        }
        let mut d = (yaw - self.focus_frozen_rot) % 360.0;
        if d > 180.0 {
            d -= 360.0;
        }
        if d < -180.0 {
            d += 360.0;
        }
        d
    }

    /// `Scp939LungeAbility.IsReady`.
    pub fn lunge_ready(&self, p: &Scp939Params, yaw: f32) -> bool {
        self.focus_state >= 1.0
            && self.lunge_state == lunge_state::NONE
            && self.angular_deviation(yaw).abs() < p.lunge_angle_limit
    }

    /// `Scp939Motor.UpdateGrounded`: a received jump starts a ready lunge before movement.
    pub(crate) fn start_grounded_lunge(
        &mut self,
        p: &Scp939Params,
        yaw: f32,
        pitch: f32,
        position: Vec3,
    ) -> Option<(f32, Action)> {
        if !self.lunge_ready(p, yaw) {
            return None;
        }
        let speed = sl_mapgen::curve::AnimationCurve::new(&p.jump_speed_over_pitch)
            .ok()?
            .evaluate(pitch);
        self.lunge_trigger_pos = position;
        self.lunge_pitch = pitch;
        self.lunge_was_airborne = false;
        self.lunge_state = lunge_state::TRIGGERED;
        if Self::lunge_trace_enabled() {
            eprintln!("scp939 lunge QA: motor-triggered, owner={position:?}");
        }
        Some((speed, self.lunge_rpc(p)))
    }

    /// `Scp939Motor.UpdateFloating`: full focus outside a triggered lunge clamps the
    /// existing vertical velocity downward using the authored captured-pitch jump speed.
    pub(crate) fn full_focus_floating_clamp(&self, p: &Scp939Params) -> Option<f32> {
        if self.focus_state != 1.0 || self.lunge_state == lunge_state::TRIGGERED {
            return None;
        }
        let speed = sl_mapgen::curve::AnimationCurve::new(&p.jump_speed_over_pitch)
            .ok()?
            .evaluate(self.lunge_pitch);
        (speed.is_finite() && speed > 0.0).then_some(-speed)
    }

    /// `Scp939Motor.Speed`: the focus slows, the lunge overrides, the cloud hold slows.
    pub fn speed(&self, p: &Scp939Params, base_speed: f32, now: f64) -> f32 {
        if self.lunge_state == lunge_state::TRIGGERED {
            return sl_mapgen::curve::AnimationCurve::new(&p.forward_speed_over_pitch)
                .map(|c| c.evaluate(self.lunge_pitch))
                .unwrap_or(base_speed);
        }
        if self.cloud_target {
            let hold = (now - self.cloud_hold_start) as f32;
            return base_speed * (1.0 - hold).clamp(0.0, 1.0);
        }
        let mut num = self.focus_state;
        if self.focus_target {
            if (now - self.focus_frozen_at) as f32 > FOCUS_TIME_TOLERANCE {
                return 0.0;
            }
            num -= FOCUS_TOLERANCE_OFFSET;
        }
        base_speed * (1.0 - num).clamp(0.0, 1.0)
    }

    fn rpc(&self, index: u8, payload: Vec<u8>) -> Action {
        Action::Rpc {
            index,
            payload,
            to: Recipients::All,
        }
    }

    fn claw_rpc(&self, p: &Scp939Params) -> Action {
        let mut w = NetworkWriter::new();
        if !self.claw_triggered {
            w.write_u8(self.claw_result);
        }
        self.rpc(p.claw, w.into_bytes())
    }

    fn focus_rpc(&self, p: &Scp939Params) -> Action {
        self.rpc(p.focus, self.focus_rpc_payload())
    }

    /// Native focus start orientation is relative to the waypoint frame, not
    /// a world yaw paired with a relative waypoint identifier.
    pub fn focus_rpc_payload(&self) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        let mut num = (self.focus_frozen_relative_rot * FOCUS_ANGLE_SYNC_ACCURACY).round_ties_even()
            as i32
            + 1;
        if !self.focus_target {
            num *= -1;
        }
        w.write_i16(num as i16);
        w.write_u8(self.focus_frozen_waypoint);
        w.into_bytes()
    }

    fn lunge_rpc(&self, p: &Scp939Params) -> Action {
        let mut w = NetworkWriter::new();
        w.write_u8(self.lunge_state);
        self.rpc(p.lunge, w.into_bytes())
    }

    fn cloud_rpc(&self, p: &Scp939Params) -> Action {
        let mut w = NetworkWriter::new();
        w.write_bool(self.cloud_target);
        if !self.cloud_target {
            self.cloud_cooldown.write(&mut w);
            w.write_f32(self.cloud_send_duration);
        }
        self.rpc(p.cloud, w.into_bytes())
    }

    /// `Scp939FocusKeySync.ServerProcessCmd`.
    fn on_focus_key(&mut self, r: &mut NetworkReader) -> Result<(), ReadError> {
        self.focus_key_held = r.read_bool()?;
        Ok(())
    }

    /// `Scp939ClawAbility.ServerProcessCmd` (the two-step `ScpAttackAbilityBase` protocol).
    #[allow(clippy::too_many_arguments)]
    fn on_claw(
        &mut self,
        p: &Scp939Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        targets: &[Target],
        destructibles: &[Destructible],
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let now = ctx.now;
        // The claw is refused while focused or deploying the cloud.
        if self.focus_state != 0.0 || self.cloud_target {
            return Ok(());
        }
        let position = RelativePosition::read(r)?;
        if position.waypoint == 0 {
            self.claw_triggered = true;
            out.push(self.claw_rpc(p));
            return Ok(());
        }
        if now < self.claw_cooldown.next_use - ATTACK_TOLERANCE {
            return Ok(());
        }
        self.claw_triggered = false;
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
        let origin = add(camera, scale(forward, p.detection_offset));
        self.claw_result = attack_result::NONE;
        // DetectDestructibles.
        for d in destructibles {
            if sqr_distance(origin, d.center) > p.detection_radius * p.detection_radius {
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
                damage: CLAW_DAMAGE,
                is_window: d.is_window,
            });
            self.claw_result |= attack_result::ATTACKED_OBJECT;
        }
        // The detected players.
        let mut detected: Vec<(&Target, Vec3)> = Vec::new();
        for t in targets {
            if !t.fpc || !is_enemy_of_scps(t.team) || !t.hitbox_hit {
                continue;
            }
            let claim = claims
                .iter()
                .find(|(id, _)| *id == t.player_id)
                .map(|(_, p)| *p);
            let center = match claim {
                Some(c) => t.recent.closest_point(c),
                None => t.position,
            };
            detected.push((t, center));
        }
        // DamagePlayers: the primary target takes the full damage, the rest split it.
        let num = (detected.len() as f32 - 1.0).max(0.0);
        if let Some((primary, _)) = detected.iter().copied().max_by(|a, b| {
            let da = get_dot(&me.camera, a.1, a.0.radius, a.0.height);
            let db = get_dot(&me.camera, b.1, b.0.radius, b.0.height);
            da.total_cmp(&db)
        }) {
            for (t, _) in &detected {
                let damage = if t.conn == primary.conn {
                    CLAW_DAMAGE
                } else if num > 0.0 {
                    CLAW_DAMAGE / num
                } else {
                    CLAW_DAMAGE
                };
                out.push(Action::Damage {
                    target: t.conn,
                    damage,
                    damage_type: scp939_damage::CLAW,
                    hit_position: position,
                });
                self.claw_result |= attack_result::ATTACKED_PLAYER;
            }
        }
        if self.claw_cooldown.is_ready(now) {
            self.claw_cooldown.trigger(CLAW_COOLDOWN, now);
        } else {
            self.claw_cooldown.next_use += CLAW_COOLDOWN;
        }
        out.push(self.claw_rpc(p));
        if self.claw_result != attack_result::NONE {
            out.push(Action::Hitmarker(1.0));
            // `ScpAttackAbilityBase.OnAttacked` is raised only by ClientProcessRpc.
        }
        Ok(())
    }

    /// Native FpcBacktracker uses the guarded forward prediction of the remote
    /// SCP-939 motor while lunging (not its vertical jump velocity).
    fn lunge_owner_position(
        &self,
        p: &Scp939Params,
        ctx: &Context,
        me: &Me,
        claimed: Vec3,
    ) -> Vec3 {
        let mut bounds = me.recent;
        let blocked = ctx.collisions.is_some_and(|c| {
            let vision = c.world.layers().mask(&["Door", "Default"]);
            c.world.linecast(me.camera.position, claimed, vision)
        });
        if !blocked {
            let (sin, cos) = me.yaw.to_radians().sin_cos();
            let forward = [sin, 0.0, cos];
            let speed = self.speed(p, p.walk_speed, ctx.now);
            bounds.encapsulate(add(me.position, scale(forward, speed * 0.15)));
        }
        bounds.closest_point(claimed)
    }

    /// Optional local QA of an ordinary original-client lunge. No account or
    /// connection identifiers, raw message bytes, or authorization information.
    fn lunge_trace_enabled() -> bool {
        std::env::var_os("SLRUSTED_SCP939_LUNGE_TRACE").is_some_and(|value| value == "1")
    }

    fn trace_lunge(&self, reason: &str, me: &Me, target: Option<Vec3>) {
        if Self::lunge_trace_enabled() {
            eprintln!(
                "scp939 lunge QA: {reason}, state={}, grounded={}, owner={:?}, target={target:?}",
                self.lunge_state, me.grounded, me.position
            );
        }
    }

    /// `Scp939LungeAbility.ServerProcessCmd`.
    #[allow(clippy::too_many_arguments)]
    fn on_lunge(
        &mut self,
        p: &Scp939Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        targets: &[Target],
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let now = ctx.now;
        let position = RelativePosition::read(r)?;
        let id = read_player_id(r)?;
        let target_rel = RelativePosition::read(r)?;
        // A stock hit command is the result of a motor-triggered jump, not the
        // start of one. Keep the existing motor/grounded readiness as authority.
        if self.lunge_state != lunge_state::TRIGGERED {
            self.trace_lunge("not-in-flight", me, None);
            return Ok(());
        }
        if id == 0 {
            return Ok(());
        }
        let Some(target) = targets.iter().find(|t| t.player_id == id) else {
            self.trace_lunge("target-unavailable", me, None);
            return Ok(());
        };
        if !target.fpc || !is_enemy_of_scps(target.team) {
            self.trace_lunge("target-ineligible", me, Some(target.position));
            return Ok(());
        }
        // FpcBacktracker(target, claimed) and FpcBacktracker(owner, target position).
        let claimed_target = ctx.waypoints.world(&target_rel);
        let target_position = target.recent.closest_point(claimed_target);
        let owner_position = self.lunge_owner_position(p, ctx, me, target_position);
        let v = sub(target_position, owner_position);
        let flat_sqr = v[0] * v[0] + v[2] * v[2];
        if flat_sqr > p.overall_tolerance * p.overall_tolerance
            || v[1] > p.overall_tolerance
            || v[1] < -p.bottom_tolerance
        {
            self.trace_lunge("contact-not-confirmed", me, Some(target.position));
            return Ok(());
        }
        let claimed_owner = ctx.waypoints.world(&position);
        let owner_position = self.lunge_owner_position(p, ctx, me, claimed_owner);
        let blocked = ctx
            .collisions
            .is_some_and(|c| c.world.linecast(owner_position, target_position, c.attack));
        self.trace_lunge(
            if blocked {
                "contact-obstructed"
            } else {
                "contact-confirmed"
            },
            me,
            Some(target.position),
        );
        let mut hit = false;
        let mut hitmarker = 0.0f32;
        if !blocked {
            out.push(Action::Damage {
                target: target.conn,
                damage: LUNGE_DAMAGE,
                damage_type: scp939_damage::LUNGE_TARGET,
                hit_position: position,
            });
            hit = true;
            hitmarker = 1.0;
        }
        // The secondary targets within the range.
        let vector = [owner_position[0], target_position[1], owner_position[2]];
        for t in targets {
            if t.conn == target.conn || !t.fpc || !is_enemy_of_scps(t.team) {
                continue;
            }
            if sqr_distance(t.position, vector) > p.secondary_range_sqr {
                continue;
            }
            let blocked = ctx
                .collisions
                .is_some_and(|c| c.world.linecast(t.position, owner_position, c.attack));
            if blocked {
                // Vanilla ServerProcessCmd exits the whole secondary sweep here.
                // Earlier damage remains queued, but no later secondary, final
                // hitmarker or LandHit is produced by this aborted sweep.
                return Ok(());
            }
            out.push(Action::Damage {
                target: t.conn,
                damage: LUNGE_SECONDARY_DAMAGE,
                damage_type: scp939_damage::LUNGE_SECONDARY,
                hit_position: position,
            });
            hit = true;
            hitmarker = hitmarker.max(0.6);
        }
        if hit {
            out.push(Action::Hitmarker(hitmarker));
            // `Scp939LungeAbility.OnLungeStateChanged(LandHit)`: `PauseAll`.
            self.pause_all(p, now, out);
        }
        self.lunge_state = lunge_state::LAND_HIT;
        out.push(self.lunge_rpc(p));
        Ok(())
    }

    /// `Scp939AmnesticCloudAbility.ServerProcessCmd`.
    fn on_cloud(
        &mut self,
        p: &Scp939Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let now = ctx.now;
        let target = r.read_bool()?;
        if target {
            if self.cloud_cooldown.is_ready(now)
                && self.focus_state == 0.0
                && self
                    .cloud
                    .as_ref()
                    .is_none_or(|c| c.state == cloud_state::DESTROYED)
            {
                if let Some(old) = self.cloud.take() {
                    out.push(Action::RetireCloud(Box::new(old)));
                }
                self.cloud_target = true;
                self.cloud_hold_start = now;
                self.cloud_cooldown.trigger(p.cloud_failed_cooldown, now);
                self.cloud = Some(Cloud {
                    position: me.camera.position,
                    state: cloud_state::SPAWNING,
                    hold_byte: 0,
                    hold_time: 0.0,
                    range: 0.0,
                    duration: 0.0,
                    elapsed: 0.0,
                    last_simulation_time: ctx.simulation_now,
                    affected: Vec::new(),
                    pause_until: 0.0,
                    individual_until: HashMap::new(),
                    destroy_at: None,
                });
                out.push(Action::SpawnCloud {
                    position: me.camera.position,
                    hold_byte: 0,
                });
                out.push(self.cloud_rpc(p));
            }
        } else if self.cloud_target {
            // `OnKeyUp`: the ability only stops tracking the key. Placement is the instance's job
            // (`ServerUpdateSpawning` in `update`): it needs the instance's own hold timing, and
            // a release before `_minHoldTime` fails only when the cooldown is not ready.
            self.cloud_target = false;
            out.push(self.cloud_rpc(p));
        }
        Ok(())
    }

    /// `Scp939AmnesticCloudInstance.ServerUpdateSpawning`, run every frame while the cloud is
    /// spawning: follow the owner's camera, sync the hold byte, then place the cloud at max hold
    /// or after the key is released.
    fn update_cloud_spawning(
        &mut self,
        p: &Scp939Params,
        now: f64,
        simulation_now: f64,
        me: &Me,
        out: &mut Vec<Action>,
    ) -> bool {
        let Some(cloud) = &mut self.cloud else {
            return false;
        };
        if cloud.state != cloud_state::SPAWNING {
            return false;
        }
        // RefreshPosition(owner): the instance rides the owner's camera.
        cloud.position = me.camera.position;
        if self.cloud_target {
            // PB1 samples HoldDuration and its normalized byte only while the key is held.
            cloud.hold_time = (now - self.cloud_hold_start) as f32;
            cloud.hold_byte = if p.cloud_max_hold > 0.0 {
                ((cloud.hold_time / p.cloud_max_hold).clamp(0.0, 1.0) * 255.0).round_ties_even()
                    as u8
            } else {
                255
            };
            if cloud.hold_time < p.cloud_max_hold {
                return true;
            }
        }
        let hold = cloud.hold_time;
        // `_lastHoldTime < _minHoldTime && !_cloud.Cooldown.IsReady` fails the placement. Holding
        // to the max always places (the server just spent the failed cooldown on the key down).
        if hold < p.cloud_min_hold && !self.cloud_cooldown.is_ready(now) {
            if let Some(cloud) = &mut self.cloud {
                cloud.begin_fade(simulation_now, p.cloud_destroy_time);
            }
            self.cloud_send_duration = -128.0;
            self.cloud_cooldown.trigger(p.cloud_failed_cooldown, now);
            out.push(self.cloud_rpc(p));
            return false;
        }
        let duration = sl_mapgen::curve::AnimationCurve::new(&p.cloud_duration_over_held)
            .map(|c| c.evaluate(hold))
            .unwrap_or(0.0);
        let range = sl_mapgen::curve::AnimationCurve::new(&p.cloud_range_over_held)
            .map(|c| c.evaluate(hold))
            .unwrap_or(0.0);
        if let Some(cloud) = &mut self.cloud {
            cloud.state = cloud_state::CREATED;
            cloud.duration = duration;
            cloud.range = range;
            cloud.elapsed = 0.0;
            cloud.last_simulation_time = simulation_now;
        }
        self.cloud_send_duration = duration;
        self.cloud_target = false;
        self.cloud_cooldown.trigger(p.cloud_placed_cooldown, now);
        // ClientProcessRpc shifts the placed cooldown's initial time by the duration.
        self.cloud_cooldown.initial_time += f64::from(duration);
        out.push(self.cloud_rpc(p));
        out.push(Action::PlayCloudCreateSound);
        true
    }

    /// `Scp939AmnesticCloudInstance.PauseAll`: clear every affected player's `AmnesiaVision` and
    /// trigger `_overallCooldown` for `_pauseDuration`.
    fn pause_all(&mut self, p: &Scp939Params, now: f64, out: &mut Vec<Action>) {
        let Some(cloud) = self
            .cloud
            .as_mut()
            .filter(|c| c.state == cloud_state::CREATED)
        else {
            return;
        };
        cloud.pause_until = now + f64::from(p.cloud_pause_duration);
        for &target in &cloud.affected {
            out.push(Action::ClearAmnesia { target });
        }
    }

    /// `Scp939AmnesticCloudInstance.OnAnyPlayerDamaged`: a hit on the cloud owner pauses only the
    /// attacker, by `AttackerDamageHandler.Attacker.NetId`, and clears that attacker's amnesia.
    fn pause_for_attacker(
        &mut self,
        p: &Scp939Params,
        now: f64,
        attacker: ConnectionId,
        out: &mut Vec<Action>,
    ) {
        let Some(cloud) = self
            .cloud
            .as_mut()
            .filter(|c| c.state == cloud_state::CREATED)
        else {
            return;
        };
        cloud
            .individual_until
            .insert(attacker, now + f64::from(p.cloud_pause_duration));
        if cloud.affected.contains(&attacker) {
            out.push(Action::ClearAmnesia { target: attacker });
        }
    }

    /// PB1 `Scp939FocusAbility.TargetState`: a triggered lunge stays focused even after
    /// the held-key target switches off. The Focus RPC still serializes the latter.
    pub fn focus_target(&self) -> bool {
        self.focus_target || self.lunge_state == lunge_state::TRIGGERED
    }

    /// The per-frame update: the focus state, the lunge landing, the cloud and the damaged decay.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        p: &Scp939Params,
        ctx: &Context,
        me: &Me,
        targets: &[Target],
        dt: f32,
        out: &mut Vec<Action>,
    ) {
        self.update_focus_motion(p, ctx, me, dt, out);
        self.update_cloud(p, ctx, me, targets, out);
    }

    pub(crate) fn update_focus_motion(
        &mut self,
        p: &Scp939Params,
        ctx: &Context,
        me: &Me,
        dt: f32,
        out: &mut Vec<Action>,
    ) {
        let now = ctx.now;
        // The native Update first advances the state using the previous target,
        // then computes the next target. This is a simulation-frame timer, not
        // a position-distribution timer.
        let previous_focus_state = self.focus_state;
        self.focus_state = (self.focus_state
            + dt * if self.focus_target() {
                p.focus_transition_speed
            } else {
                -p.focus_transition_speed
            })
        .clamp(0.0, 1.0);
        if previous_focus_state < 1.0 && self.focus_state == 1.0 && Self::lunge_trace_enabled() {
            eprintln!(
                "scp939 lunge QA: focus-ready, now={now:.3}, sim={:.3}, grounded={}",
                ctx.simulation_now, me.grounded
            );
        }
        if self.focus_target() {
            self.focus_frozen_rot = ctx
                .waypoints
                .world_yaw(self.focus_frozen_waypoint, self.focus_frozen_relative_rot);
        }
        let available = me.grounded;
        let target = available
            && self.focus_key_held
            && self.claw_cooldown.is_ready(now)
            && (self.focus_target || self.focus_state == 0.0)
            && self.lunge_state != lunge_state::TRIGGERED;
        if target != self.focus_target {
            if target && self.focus_state == 0.0 {
                self.focus_frozen_rot = me.yaw;
                self.focus_frozen_waypoint = ctx.waypoints.relative(me.position).waypoint;
                self.focus_frozen_relative_rot = ctx
                    .waypoints
                    .relative_yaw(self.focus_frozen_waypoint, me.yaw);
                self.focus_frozen_at = now;
            }
            self.focus_target = target;
            if Self::lunge_trace_enabled() {
                eprintln!(
                    "scp939 lunge QA: focus-target={target}, now={now:.3}, sim={:.3}, grounded={}",
                    ctx.simulation_now, me.grounded
                );
            }
            self.focus_send_cooldown = AbilityCooldown::default();
        }
        if self.focus_target() {
            let waypoint = ctx.waypoints.relative(me.position).waypoint;
            if waypoint != self.focus_frozen_waypoint {
                self.focus_frozen_relative_rot =
                    ctx.waypoints.relative_yaw(waypoint, self.focus_frozen_rot);
                self.focus_frozen_waypoint = waypoint;
                self.focus_send_cooldown = AbilityCooldown::default();
            }
        }
        if self.focus_send_cooldown.is_ready(now) {
            out.push(self.focus_rpc(p));
            self.focus_send_cooldown.trigger(FOCUS_RESEND_COOLDOWN, now);
        }
        // Scp939LungeAbility.OnGrounded: the landing is a grounded transition,
        // not an already-grounded frame while the jump is being established.
        if self.lunge_state == lunge_state::TRIGGERED && !me.grounded && !self.lunge_was_airborne {
            self.lunge_was_airborne = true;
            self.trace_lunge("airborne", me, None);
        }
        if self.lunge_state == lunge_state::TRIGGERED && self.lunge_was_airborne && me.grounded {
            let harsh = me.position[1] < self.lunge_trigger_pos[1] - p.harsh_landing_height;
            self.lunge_state = if harsh {
                lunge_state::LAND_HARSH
            } else {
                lunge_state::LAND_REGULAR
            };
            self.trace_lunge("landed", me, None);
            out.push(self.lunge_rpc(p));
        }
        // OnFocusStateChanged: the lunge resets when the focus drops.
        if self.focus_state <= 0.0 && self.lunge_state != lunge_state::NONE {
            self.lunge_state = lunge_state::NONE;
            out.push(self.lunge_rpc(p));
        }
        // Scp939DamagedEffect.Update: the damage total decays.
        if self.damaged_total > 0.0 {
            self.damaged_total =
                (self.damaged_total - dt * DAMAGED_HIGH_DECAY).clamp(0.0, DAMAGED_HIGH_THRESHOLD);
        }
    }

    pub(crate) fn update_cloud(
        &mut self,
        p: &Scp939Params,
        ctx: &Context,
        me: &Me,
        targets: &[Target],
        out: &mut Vec<Action>,
    ) {
        let now = ctx.now;
        // Scp939AmnesticCloudInstance.Update -> ServerUpdateSpawning: the instance, not the
        // ability command, decides when the cloud is placed.
        if !self.update_cloud_spawning(p, now, ctx.simulation_now, me, out)
            && self
                .cloud
                .as_mut()
                .is_some_and(|cloud| cloud.advance(p, now, ctx.simulation_now, targets, out))
        {
            out.push(Action::DestroyCloud);
            self.cloud = None;
        }
    }

    /// `Scp939DamagedEffect.CheckDamagedConditions`: the shield matches the curve at the
    /// pre-damage health, or it broke, or the high-damage total. `me.health`/`me.hume_shield`
    /// are the values BEFORE the damage (the session calls this before committing the stats).
    #[allow(clippy::too_many_arguments)]
    pub fn on_damaged(
        &mut self,
        p: &Scp939Params,
        now: f64,
        attacker: Option<ConnectionId>,
        total_damage: f32,
        health_dealt: f32,
        hume_dealt: f32,
        me: &Me,
        shield_over_health: Option<&AnimationCurveData>,
        out: &mut Vec<Action>,
    ) {
        // `Scp939AmnesticCloudInstance.OnAnyPlayerDamaged` is a separate subscription: it fires
        // for every attacker hit on the cloud owner, even on lethal damage or during the damaged
        // effect's cooldown.
        if let Some(attacker) = attacker {
            self.pause_for_attacker(p, now, attacker, out);
        }
        // _hpStat.CurValue <= 0 after the damage: the effect does not fire on death.
        if me.health - health_dealt <= 0.0 {
            return;
        }
        self.damaged_total += total_damage;
        if now - self.damaged_last < DAMAGED_ABSOLUTE_COOLDOWN {
            return;
        }
        // CheckDamagedConditions: Mathf.Approximately(HsCurrent + AbsorbedHumeDamage,
        // ShieldOverHealth.Evaluate(CurValue + DealtHealthDamage)). The curve is keyed by the
        // normalized health (HsMax evaluates it at NormalizedValue), so normalize here too.
        let curve_match = shield_over_health
            .and_then(|data| sl_mapgen::curve::AnimationCurve::new(data).ok())
            .is_some_and(|curve| {
                // a is the PRE-damage shield: me.hume_shield is read before the stats commit,
                // so it already equals HsCurrent + AbsorbedHumeDamage.
                let a = me.hume_shield;
                let normalized = if me.max_health > 0.0 {
                    (me.health + health_dealt) / me.max_health
                } else {
                    0.0
                };
                let b = curve.evaluate(normalized);
                (a - b).abs() < f32::EPSILON.max((a.abs().max(b.abs())) * 1e-6)
            });
        let shield_broke = hume_dealt > 0.0 && me.hume_shield - hume_dealt <= 0.0;
        let high = now - self.damaged_last > DAMAGED_HIGH_COOLDOWN
            && self.damaged_total >= DAMAGED_HIGH_THRESHOLD;
        if p.damaged != 0 && (curve_match || shield_broke || high) {
            let mut w = NetworkWriter::new();
            // Random.Range(0, 255): 0..254 inclusive.
            w.write_u8(rand::thread_rng().gen_range(0..255));
            out.push(self.rpc(p.damaged, w.into_bytes()));
            self.damaged_last = now;
        }
    }

    /// The session marks a claw kill (`AttackResult.KilledPlayer`).
    pub fn mark_killed(&mut self) {
        self.claw_result |= attack_result::KILLED_PLAYER;
    }

    /// A `SubroutineMessage` from SCP-939's owner.
    #[allow(clippy::too_many_arguments)]
    pub fn on_command(
        &mut self,
        p: &Scp939Params,
        ctx: &Context,
        index: u8,
        payload: &[u8],
        me: &Me,
        targets: &[Target],
        destructibles: &[Destructible],
    ) -> Result<Vec<Action>, ReadError> {
        let mut r = NetworkReader::new(payload);
        let mut out = Vec::new();
        if index == p.focus_key {
            self.on_focus_key(&mut r)?;
        } else if index == p.claw {
            self.on_claw(p, ctx, &mut r, me, targets, destructibles, &mut out)?;
        } else if index == p.lunge {
            self.on_lunge(p, ctx, &mut r, me, targets, &mut out)?;
        } else if index == p.cloud {
            self.on_cloud(p, ctx, &mut r, me, &mut out)?;
        }
        Ok(out)
    }
}

/// `FpcExtensionMethods.GetDot`.
fn get_dot(camera: &Camera, target: Vec3, radius: f32, height: f32) -> f32 {
    let mut local = camera.inverse_transform_point(target);
    local[0] = crate::geometry::move_towards(local[0], 0.0, radius * 0.5);
    local[1] = crate::geometry::move_towards(local[1], 0.0, height * 0.5);
    normalized(local)[2]
}

#[cfg(test)]
mod tests {
    use super::*;

    static W: std::sync::LazyLock<Waypoints> = std::sync::LazyLock::new(Waypoints::default);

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

    fn params() -> Scp939Params {
        Scp939Params {
            claw: 1,
            focus: 2,
            focus_key: 3,
            lunge: 4,
            damaged: 5,
            cloud: 6,
            recorder: None,
            transmitter: None,
            mimic_point: None,
            mimic_point_max_distance: None,
            environmental: None,
            environmental_cooldown: None,
            environmental_sequences: 0,
            surface_ripple: None,
            firearm_ripple: None,
            footstep_ripple: None,
            pickup_ripple: None,
            detection_radius: 1.0,
            detection_offset: 0.8,
            focus_transition_speed: 0.5,
            harsh_landing_height: 0.9,
            lunge_angle_limit: 45.0,
            overall_tolerance: 0.8,
            bottom_tolerance: 1.7,
            secondary_range_sqr: 6.5,
            jump_speed_over_pitch: curve(vec![(-13.0, 4.5), (10.0, 7.5)]),
            forward_speed_over_pitch: curve(vec![(-13.0, 15.0), (10.0, 12.0)]),
            cloud_failed_cooldown: 4.0,
            cloud_placed_cooldown: 80.0,
            cloud_min_hold: 1.2,
            cloud_max_hold: 3.2,
            cloud_amnesia_duration: 2.5,
            cloud_pause_duration: 1.2,
            cloud_destroy_time: 15.0,
            cloud_max_height_distance: 2.8,
            cloud_source_offset: [0.0, -0.2, 0.0],
            cloud_range_over_held: curve(vec![(0.0, 0.0), (1.0, 3.0), (4.0, 7.2)]),
            cloud_duration_over_held: curve(vec![(2.0, 40.0), (4.0, 60.0)]),
            walk_speed: 4.6,
            sprint_speed: 6.4,
            radius: 0.36,
            height: 1.8,
        }
    }

    fn ctx(now: f64) -> Context<'static> {
        Context {
            waypoints: &W,
            collisions: None,
            now,
            simulation_now: now,
        }
    }

    fn me() -> Me {
        Me {
            conn: 1,
            player_id: 1,
            position: [0.0, 0.9, 0.0],
            camera: Camera {
                position: [0.0, 1.528, 0.0],
                yaw: 0.0,
                pitch: 0.0,
            },
            grounded: true,
            yaw: 0.0,
            recent: Bounds::point([0.0, 0.9, 0.0]),
            health: 2500.0,
            hume_shield: 500.0,
            max_health: 2500.0,
        }
    }

    fn target(conn: ConnectionId, position: Vec3) -> Target {
        Target {
            conn,
            player_id: conn + 1,
            team: 4,
            fpc: true,
            flamingo: false,
            position,
            yaw: 0.0,
            radius: 0.36,
            height: 1.8,
            hitbox_hit: true,
            recent: Bounds::point(position),
            invigorated: false,
        }
    }

    fn claw_payload(z: f32, targets: &[(i32, f32)]) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        RelativePosition {
            waypoint: 32,
            x: 0,
            y: 0,
            z: (z * 256.0) as i16,
            out_of_range: false,
        }
        .write(&mut w);
        for c in [0i8, 0, 0, 127] {
            w.write_i8(c);
        }
        for (id, tz) in targets {
            crate::fpc::write_player_id(&mut w, *id);
            RelativePosition {
                waypoint: 32,
                x: 0,
                y: 0,
                z: (tz * 256.0) as i16,
                out_of_range: false,
            }
            .write(&mut w);
        }
        w.into_bytes()
    }

    #[test]
    fn claw_damages_the_primary_target_and_splits_the_rest() {
        let p = params();
        let mut s = Scp939::spawn(0.0);
        let t1 = target(5, [0.0, 0.9, 1.0]);
        let t2 = target(6, [0.3, 0.9, 1.0]);
        let out = s
            .on_command(
                &p,
                &ctx(1.0),
                p.claw,
                &claw_payload(0.0, &[(6, 1.0), (7, 1.0)]),
                &me(),
                &[t1, t2],
                &[],
            )
            .unwrap();
        // The primary (closest to the camera forward) takes 40, the other 40/1.
        let damages: Vec<f32> = out
            .iter()
            .filter_map(|a| match a {
                Action::Damage { damage, .. } => Some(*damage),
                _ => None,
            })
            .collect();
        assert_eq!(damages.len(), 2);
        assert!(damages.contains(&40.0));
        assert!(out.contains(&Action::Hitmarker(1.0)));
    }

    #[test]
    fn claw_cooldown_is_the_base_cooldown() {
        // `Scp939ClawAbility.BaseCooldown` is 0.72 s; the 0.2 s tolerance belongs to the
        // readiness check (`TolerantIsReady`), not to the triggered duration.
        let p = params();
        let me = me();
        let ctx = ctx(100.0);
        let payload = claw_payload(0.0, &[]);
        let mut s = Scp939::spawn(0.0);
        s.on_command(&p, &ctx, p.claw, &payload, &me, &[], &[])
            .unwrap();
        assert!((s.claw_cooldown.next_use - 100.72).abs() < 1e-9);
    }

    #[test]
    fn claw_refused_while_focused() {
        let p = params();
        let mut s = Scp939::spawn(0.0);
        s.focus_state = 0.5;
        let out = s
            .on_command(
                &p,
                &ctx(1.0),
                p.claw,
                &claw_payload(0.0, &[(6, 1.0)]),
                &me(),
                &[target(5, [0.0, 0.9, 1.0])],
                &[],
            )
            .unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn focus_slows_and_the_lunge_needs_full_focus() {
        let p = params();
        let mut s = Scp939::spawn(0.0);
        s.focus_key_held = true;
        let mut now = 0.0;
        for _ in 0..30 {
            now += 0.1;
            let mut out = Vec::new();
            s.update(&p, &ctx(now), &me(), &[], 0.1, &mut out);
        }
        // A newly spawned role's claw timer initially gates focus. Native Update
        // selects TargetState only after advancing State, so at t=3.0 this
        // schedule still has just 19 focus increments (0.95).
        assert!(
            (s.focus_state - 0.95).abs() < 1e-5,
            "focus state at t={now}: {}",
            s.focus_state
        );
        assert!(!s.lunge_ready(&p, 0.0));
        now += 0.1;
        let mut out = Vec::new();
        s.update(&p, &ctx(now), &me(), &[], 0.1, &mut out);
        assert!(s.focus_state >= 1.0);
        // The focus slows the speed.
        assert!(s.speed(&p, 4.6, now) < 4.6);
        // The lunge is ready at full focus with no angular deviation.
        assert!(s.lunge_ready(&p, 0.0));
        // A large deviation refuses it.
        assert!(!s.lunge_ready(&p, 90.0));
        assert!(s.start_grounded_lunge(&p, 90.0, 0.0, [0.0; 3]).is_none());
        assert_eq!(s.lunge_state, lunge_state::NONE);
        let (jump, _) = s.start_grounded_lunge(&p, 0.0, 0.0, [0.0; 3]).unwrap();
        assert!(jump > 0.0);
        assert_eq!(s.lunge_state, lunge_state::TRIGGERED);
        assert!(s.speed(&p, 4.6, now) > 4.6);
    }

    #[test]
    fn pb1_lunge_keeps_focus_until_landing_even_when_key_is_released() {
        let p = params();
        let mut s = Scp939::spawn(0.0);
        let mut out = Vec::new();
        let mut now = 0.0;
        s.on_command(&p, &ctx(now), p.focus_key, &[1], &me(), &[], &[])
            .unwrap();
        // The default claw cooldown is not ready before t=1, and
        // normal grounded focusing then takes another two seconds.
        for _ in 0..40 {
            now += 0.1;
            s.update(&p, &ctx(now), &me(), &[], 0.1, &mut out);
            if s.lunge_ready(&p, me().yaw) {
                break;
            }
        }
        let (_, triggered) = s
            .start_grounded_lunge(&p, 0.0, 0.0, me().position)
            .expect("ready grounded lunge");
        assert!(matches!(triggered, Action::Rpc { index, payload, .. }
            if index == p.lunge && payload == [lunge_state::TRIGGERED]));

        s.on_command(&p, &ctx(now), p.focus_key, &[0], &me(), &[], &[])
            .unwrap();
        // A grounded sample immediately after the motor triggers is not a landing.
        s.update(&p, &ctx(now), &me(), &[], 0.01, &mut out);
        assert_eq!(s.lunge_state, lunge_state::TRIGGERED);
        let airborne = Me {
            grounded: false,
            ..me()
        };
        out.clear();
        // Longer than the normal focus fade, but not a landing.
        for _ in 0..25 {
            now += 0.1;
            s.update(&p, &ctx(now), &airborne, &[], 0.1, &mut out);
        }
        assert_eq!(s.lunge_state, lunge_state::TRIGGERED);
        assert!(
            s.focus_target(),
            "effective focus still mutes the soundtrack"
        );
        assert_eq!(s.focus_state, 1.0);
        let focus = s.focus_rpc_payload();
        assert!(NetworkReader::new(&focus).read_i16().unwrap() < 0);
        assert!(
            !out.iter()
                .any(|a| matches!(a, Action::Rpc { index, .. } if *index == p.lunge))
        );

        out.clear();
        now += 0.1;
        s.update(&p, &ctx(now), &me(), &[], 0.1, &mut out);
        assert_eq!(s.lunge_state, lunge_state::LAND_REGULAR);
        assert!(!s.focus_target());
        assert!(
            out.iter()
                .any(|a| matches!(a, Action::Rpc { index, payload, .. }
            if *index == p.lunge && payload == &[lunge_state::LAND_REGULAR]))
        );

        for _ in 0..25 {
            now += 0.1;
            s.update(&p, &ctx(now), &me(), &[], 0.1, &mut out);
        }
        assert_eq!(s.focus_state, 0.0);
        assert_eq!(s.lunge_state, lunge_state::NONE);
    }

    #[test]
    fn lunge_damages_the_target_and_secondary() {
        let p = params();
        let mut s = Scp939::spawn(0.0);
        s.focus_state = 1.0;
        s.focus_frozen_rot = 0.0;
        let t = target(5, [0.0, 0.9, 0.5]);
        let secondary = target(6, [0.5, 0.9, 0.5]);
        let mut payload = NetworkWriter::new();
        RelativePosition {
            waypoint: 32,
            x: 0,
            y: 0,
            z: 0,
            out_of_range: false,
        }
        .write(&mut payload);
        crate::fpc::write_player_id(&mut payload, 6);
        RelativePosition {
            waypoint: 32,
            x: 0,
            y: 0,
            z: 128,
            out_of_range: false,
        }
        .write(&mut payload);
        let before_jump = s
            .on_command(
                &p,
                &ctx(1.0),
                p.lunge,
                payload.as_bytes(),
                &me(),
                &[t.clone(), secondary.clone()],
                &[],
            )
            .unwrap();
        assert!(before_jump.is_empty());
        assert_eq!(s.lunge_state, lunge_state::NONE);
        s.start_grounded_lunge(&p, 0.0, 0.0, me().position).unwrap();
        let out = s
            .on_command(
                &p,
                &ctx(1.0),
                p.lunge,
                payload.as_bytes(),
                &Me {
                    grounded: false,
                    ..me()
                },
                &[t, secondary],
                &[],
            )
            .unwrap();
        assert!(out.iter().any(|a| matches!(
            a,
            Action::Damage {
                damage: 120.0,
                damage_type: 15,
                ..
            }
        )));
        assert!(out.iter().any(|a| matches!(
            a,
            Action::Damage {
                damage: 30.0,
                damage_type: 16,
                ..
            }
        )));
        assert_eq!(s.lunge_state, lunge_state::LAND_HIT);
    }

    #[test]
    fn cloud_deploys_and_amnesias_players_inside() {
        let p = params();
        let mut s = Scp939::spawn(0.0);
        // Deploy (hold).
        let mut hold = NetworkWriter::new();
        hold.write_bool(true);
        s.on_command(&p, &ctx(1.0), p.cloud, hold.as_bytes(), &me(), &[], &[])
            .unwrap();
        assert!(s.cloud_target);
        assert!(s.cloud.is_some());
        // Advance the final held frame, then release. Only the next spawning update can place.
        s.update(&p, &ctx(3.0), &me(), &[], 0.01, &mut Vec::new());
        let mut release = NetworkWriter::new();
        release.write_bool(false);
        s.on_command(
            &p,
            &ctx(3.001),
            p.cloud,
            release.as_bytes(),
            &me(),
            &[],
            &[],
        )
        .unwrap();
        assert!(!s.cloud_target);
        assert_eq!(
            s.cloud.as_ref().unwrap().state,
            cloud_state::SPAWNING,
            "the release does not place the cloud by itself"
        );
        let mut out = Vec::new();
        s.update(&p, &ctx(3.01), &me(), &[], 0.01, &mut out);
        let cloud = s.cloud.as_ref().unwrap();
        assert_eq!(cloud.state, cloud_state::CREATED);
        assert_eq!(cloud.hold_time, 2.0, "use the last frame still held");
        assert_eq!(cloud.duration, 40.0, "sample the duration curve at 2 s");
        assert!(cloud.range > 0.0);
        // The released update must not overwrite the normalized byte from the held frame:
        // RoundToInt(Clamp01(2.0 / 3.2) * 255) = 159, not the next frame's 160.
        assert_eq!(cloud.hold_byte, 159);
        // A player inside gets amnesia.
        let t = target(5, [0.0, 0.9, 1.0]);
        let mut out = Vec::new();
        s.update(&p, &ctx(3.1), &me(), &[t], 0.1, &mut out);
        assert!(
            out.iter()
                .any(|a| matches!(a, Action::Amnesia { target: 5, .. }))
        );
    }

    #[test]
    fn cloud_places_itself_at_the_max_hold() {
        // `ServerUpdateSpawning`: while the key is held, hold_time < _maxHoldTime returns; once
        // it reaches the max the cloud is placed without waiting for the release.
        let p = params();
        let mut s = Scp939::spawn(0.0);
        let mut hold = NetworkWriter::new();
        hold.write_bool(true);
        s.on_command(&p, &ctx(1.0), p.cloud, hold.as_bytes(), &me(), &[], &[])
            .unwrap();
        let mut out = Vec::new();
        s.update(&p, &ctx(2.0), &me(), &[], 1.0, &mut out);
        assert_eq!(
            s.cloud.as_ref().unwrap().state,
            cloud_state::SPAWNING,
            "1 s < 3.2 s max hold"
        );
        assert!(s.cloud_target, "the key is still held");
        let mut out = Vec::new();
        s.update(&p, &ctx(4.3), &me(), &[], 1.0, &mut out);
        assert_eq!(
            s.cloud.as_ref().unwrap().state,
            cloud_state::CREATED,
            "3.3 s >= 3.2 s: placed at the max hold"
        );
        assert_eq!(s.cloud.as_ref().unwrap().hold_byte, 255);
        assert!(!s.cloud_target, "the ability stops tracking the key");
    }

    #[test]
    fn cloud_released_below_minimum_still_fails_if_next_frame_passes_the_minimum() {
        let p = params();
        let mut s = Scp939::spawn(0.0);
        let mut hold = NetworkWriter::new();
        hold.write_bool(true);
        s.on_command(&p, &ctx(1.0), p.cloud, hold.as_bytes(), &me(), &[], &[])
            .unwrap();
        s.update(&p, &ctx(2.125), &me(), &[], 0.01, &mut Vec::new());
        let held = s.cloud.as_ref().unwrap();
        assert_eq!(held.hold_time, 1.125);
        assert!(held.hold_time < p.cloud_min_hold);
        let held_byte = held.hold_byte;

        let mut release = NetworkWriter::new();
        release.write_bool(false);
        s.on_command(&p, &ctx(2.15), p.cloud, release.as_bytes(), &me(), &[], &[])
            .unwrap();
        let mut out = Vec::new();
        s.update(&p, &ctx(2.25), &me(), &[], 0.1, &mut out);
        // `ServerFailPlacement` + `ServerDestroy`: the instance stays networked for
        // `_destroyTime` while the client fades it.
        let cloud = s.cloud.as_ref().expect("failed cloud is still fading");
        assert_eq!(cloud.state, cloud_state::DESTROYED);
        assert_eq!(cloud.hold_time, 1.125);
        assert_eq!(cloud.hold_byte, held_byte);
        assert!(!out.contains(&Action::DestroyCloud));
        let mut out = Vec::new();
        let expiry = 2.25 + f64::from(p.cloud_destroy_time);
        s.update(&p, &ctx(expiry), &me(), &[], 0.01, &mut out);
        assert!(s.cloud.is_none());
        assert!(out.contains(&Action::DestroyCloud));
    }

    fn created_cloud(affected: &[ConnectionId]) -> Cloud {
        Cloud {
            position: [0.0, 0.0, 0.0],
            state: cloud_state::CREATED,
            hold_byte: 255,
            hold_time: 3.2,
            range: 3.0,
            duration: 10.0,
            elapsed: 0.0,
            last_simulation_time: 0.0,
            affected: affected.to_vec(),
            pause_until: 0.0,
            individual_until: HashMap::new(),
            destroy_at: None,
        }
    }

    #[test]
    fn pause_all_clears_every_affected_player_for_the_prefab_duration() {
        let mut p = params();
        p.cloud_pause_duration = 1.7;
        let mut s = Scp939::spawn(0.0);
        s.cloud = Some(created_cloud(&[2, 3]));
        let mut out = Vec::new();
        s.pause_all(&p, 4.0, &mut out);
        assert_eq!(
            out,
            vec![
                Action::ClearAmnesia { target: 2 },
                Action::ClearAmnesia { target: 3 }
            ],
            "the claw and lunge clear every player inside the cloud"
        );
        assert!(
            (s.cloud.as_ref().unwrap().pause_until - 5.7).abs() < 1e-5,
            "the pause comes from the cloud instance's _pauseDuration"
        );
    }

    #[test]
    fn damaging_the_cloud_owner_pauses_only_the_attacker() {
        let p = params();
        let mut s = Scp939::spawn(0.0);
        s.cloud = Some(created_cloud(&[2, 3]));
        let mut out = Vec::new();
        s.on_damaged(
            &p,
            4.0,
            Some(2),
            40.0,
            0.0,
            40.0,
            &me(),
            Some(&curve(vec![(0.0, 0.0), (1.0, 500.0)])),
            &mut out,
        );
        assert!(
            out.contains(&Action::ClearAmnesia { target: 2 }),
            "the attacker's amnesia is cleared"
        );
        assert!(
            !out.contains(&Action::ClearAmnesia { target: 3 }),
            "other players inside the cloud keep their amnesia"
        );
        assert_eq!(
            s.cloud
                .as_ref()
                .unwrap()
                .individual_until
                .get(&2)
                .copied()
                .expect("the attacker got a cooldown"),
            4.0 + f64::from(p.cloud_pause_duration)
        );

        let humans = [target(2, [0.0, 0.9, 0.0]), target(3, [0.0, 0.9, 0.0])];
        let mut out = Vec::new();
        s.update(&p, &ctx(4.5), &me(), &humans, 0.01, &mut out);
        assert!(
            !out.iter()
                .any(|a| matches!(a, Action::Amnesia { target: 2, .. })),
            "the attacker is still on its individual cooldown"
        );
        assert!(
            out.iter()
                .any(|a| matches!(a, Action::Amnesia { target: 3, .. })),
            "another player inside the cloud is still amnesiaed"
        );
    }

    #[test]
    fn a_hit_on_the_cloud_owner_pauses_the_attacker_even_during_the_damaged_cooldown() {
        let p = params();
        let mut s = Scp939::spawn(0.0);
        s.cloud = Some(created_cloud(&[2]));
        s.damaged_last = 3.95;
        let mut victim = me();
        victim.health = 5.0;
        let mut out = Vec::new();
        s.on_damaged(
            &p,
            4.0,
            Some(2),
            10.0,
            10.0,
            0.0,
            &victim,
            Some(&curve(vec![(0.0, 0.0), (1.0, 500.0)])),
            &mut out,
        );
        assert!(
            out.contains(&Action::ClearAmnesia { target: 2 }),
            "OnAnyPlayerDamaged is independent of CheckDamagedConditions"
        );
        assert!(
            !out.iter()
                .any(|a| matches!(a, Action::Rpc { index: 5, .. })),
            "the damaged effect stays silent on lethal damage"
        );
    }

    #[test]
    fn damaged_effect_fires_when_the_shield_matches_the_curve() {
        // CheckDamagedConditions: the pre-damage shield (me.hume_shield, read before the stats
        // commit) == ShieldOverHealth.Evaluate(normalized pre-damage health). A shield-only hit
        // at full health satisfies it (500 == curve(1.0) == 500).
        let p = params();
        let mut s = Scp939::spawn(0.0);
        let curve = curve(vec![(0.0, 0.0), (1.0, 500.0)]);
        let mut out = Vec::new();
        s.on_damaged(
            &p,
            4.0,
            None,
            40.0,
            0.0,
            40.0,
            &me(),
            Some(&curve),
            &mut out,
        );
        assert!(
            out.iter().any(|a| matches!(a, Action::Rpc { index: 5, payload, .. } if payload.len() == 1 && payload[0] < 255)),
            "the damaged RPC fires on the curve match"
        );
    }

    #[test]
    fn damaged_effect_stays_silent_when_the_shield_is_off_curve() {
        // The shield (500) does not match the curve at full health (curve(1.0) = 400),
        // it did not break, and the total is below the threshold: no RPC.
        let p = params();
        let mut s = Scp939::spawn(0.0);
        let curve = curve(vec![(0.0, 0.0), (1.0, 400.0)]);
        let mut out = Vec::new();
        s.on_damaged(
            &p,
            4.0,
            None,
            40.0,
            0.0,
            40.0,
            &me(),
            Some(&curve),
            &mut out,
        );
        assert!(
            !out.iter()
                .any(|a| matches!(a, Action::Rpc { index: 5, .. })),
            "no RPC when none of the conditions hold"
        );
    }

    #[test]
    fn damaged_effect_fires_when_the_shield_breaks() {
        let p = params();
        let mut s = Scp939::spawn(0.0);
        let mut me = me();
        me.hume_shield = 30.0;
        let curve = curve(vec![(0.0, 0.0), (1.0, 400.0)]);
        let mut out = Vec::new();
        // 40 damage: 30 absorbed by the shield (it breaks), 10 to health.
        s.on_damaged(&p, 4.0, None, 40.0, 10.0, 30.0, &me, Some(&curve), &mut out);
        assert!(
            out.iter()
                .any(|a| matches!(a, Action::Rpc { index: 5, .. })),
            "the RPC fires when the shield breaks"
        );
    }

    #[test]
    fn damaged_effect_does_not_fire_on_lethal_damage() {
        let p = params();
        let mut s = Scp939::spawn(0.0);
        let mut me = me();
        me.health = 30.0;
        me.hume_shield = 0.0;
        let curve = curve(vec![(0.0, 0.0), (1.0, 0.0)]);
        let mut out = Vec::new();
        s.on_damaged(&p, 4.0, None, 40.0, 30.0, 0.0, &me, Some(&curve), &mut out);
        assert!(
            !out.iter()
                .any(|a| matches!(a, Action::Rpc { index: 5, .. })),
            "no RPC when the damage kills (_hpStat.CurValue <= 0)"
        );
    }
}
