//! SCP-173 (`Scp173Role` and its subroutines): who is looking at it (`Scp173ObserversTracker`),
//! the blink it may teleport with while observed (`Scp173BlinkTimer`, `Scp173TeleportAbility`),
//! the neck snap (`Scp173SnapAbility`), breakneck speeds and its sounds.
//!
//! Line of sight, the teleport destination and what a snap hits are checked against the
//! collision world (`sl-physics`); without one (no colliders.json) walls do not hide SCP-173 and
//! a teleport lands on the floor height it stands on. Player hitboxes are upright capsules.

use std::collections::HashSet;

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};
use sl_net::ConnectionId;
use sl_physics::PhysicsWorld;

use crate::fpc::read_player_id;
use crate::geometry::{
    Bounds, Camera, Vec3, add, angle_2d, dot, length, move_towards, normalize_quaternion,
    normalized, ray_capsule, rotate, scale, sub,
};
use crate::roles::role;
use crate::spawnpoints::{HumanRoleData, base_role};
use crate::subroutines::AbilityCooldown;
use crate::waypoints::Waypoints;

pub const ROLE: i8 = 0;

/// `AspectRatioSync.YScreenEdge` with the default 70° field of view.
pub const Y_SCREEN_EDGE: f32 = 35.0;
/// `AspectRatioSync.XScreenEdge` before a client reports its aspect ratio.
pub const DEFAULT_X_SCREEN_EDGE: f32 = 35.0;

/// `AspectRatioSync.CmdSetAspectRatio`: the horizontal half angle of the view.
pub fn x_screen_edge(aspect_ratio: f32) -> f32 {
    let aspect = if aspect_ratio < 1.0 {
        1.0
    } else {
        aspect_ratio
    };
    let tan = (70.0f32.to_radians() * 0.5).tan();
    (tan * aspect).atan() * 57.29578
}

/// `Scp173ObserversTracker.WidthMultiplier`.
const WIDTH_MULTIPLIER: f32 = 0.2;
/// `VisionInformation.SameFloorDistanceThreshold`.
const SAME_FLOOR: f32 = 50.0;
/// Surface positions are above the facility zones (the surface room is at y 300).
const SURFACE_MIN_Y: f32 = 200.0;
/// `Scp173BlinkTimer`.
const COOLDOWN_BASELINE: f32 = 3.0;
const BREAKNECK_COOLDOWN_MULTIPLIER: f32 = 0.5;
const SUSTAIN_TIME: f64 = 2.0;
/// `Scp173TeleportAbility`.
const BLINK_DISTANCE: f32 = 8.0;
const BREAKNECK_DISTANCE_MULTIPLIER: f32 = 1.8;
/// `Scp173TeleportAbility.GlassDestroyRadius`.
const GLASS_DESTROY_RADIUS: f32 = 0.8;
const KILL_RADIUS_SQR: f32 = 1.66;
const KILL_HEIGHT: f32 = 2.2;
const CLIENT_DISTANCE_ADDITION: f32 = 0.1;
/// `Scp173MovementModule.RaycastCcRadiusMultiplier`.
const CC_RADIUS_MULTIPLIER: f32 = 1.2;
/// `Scp173SnapAbility`.
const SNAP_RAY_DISTANCE: f32 = 1.5;
pub const TARGET_BACKTRACKING: f64 = 0.4;
pub const OWNER_BACKTRACKING: f64 = 0.1;
/// Hitboxes are a little wider than the character controller.
const HITBOX_MARGIN: f32 = 0.15;
/// `Scp173BreakneckSpeedsAbility`.
const RECHARGE_TIME: f64 = 40.0;
const STARE_LIMIT: f32 = 10.0;
const MINIMAL_TIME: f32 = 1.0;
/// `Scp173TantrumAbility`.
const TANTRUM_COOLDOWN: f64 = 30.0;
const TANTRUM_RAY_DISTANCE: f32 = 3.0;
const TANTRUM_HEIGHT: f32 = 1.25;
const STAINED_KILL_REWARD: f32 = 400.0;
const STAINED_KILL_REWARD_REDUCED: f32 = 100.0;

/// `Scp173MovementModule` teleport checks.
const RAYCAST_FLOOR_HEIGHT: f32 = 3.6;
const RAYCAST_CEIL_HEIGHT: f32 = 3.6 * 2.0;
const RAYCAST_PILOT_RADIUS: f32 = 0.025;
const RAYCAST_FLOOR_DOT: f32 = 0.15;
const RAYCAST_STABILITY_RADIUS_RATIO: f32 = 0.5;
const RAYCAST_STABILITY_DISTANCE: f32 = 0.6;

/// The collision world with the layer masks the SCP abilities query.
#[derive(Clone, Copy)]
pub struct Collisions<'a> {
    pub world: &'a PhysicsWorld,
    /// PB1 `Scp173ObserversTracker.CheckLineOfSight` uses `VisionLayerMaskScp`.
    pub vision: u32,
    /// `Scp173MovementModule.TpMask`: what collides with players.
    pub teleport: u32,
    /// `PlayerRolesUtils.AttackMask`.
    pub attack: u32,
    /// `Scp173SnapAbility.SnapMask` without the hitboxes (players are tested separately).
    pub snap: u32,
}

impl<'a> Collisions<'a> {
    pub fn new(world: &'a PhysicsWorld) -> Self {
        let l = &world.layers();
        let teleport = l
            .index("Player")
            .map_or(l.mask(&["Default"]), |p| l.colliding_with(p));
        Self {
            world,
            vision: l.mask(&["Door", "Default", "VisionBlocker"]),
            teleport,
            attack: l.mask(&["Default", "Door", "Glass"]),
            snap: l.mask(&["Default", "Glass", "Door"]),
        }
    }
}

/// What SCP-173's checks run against.
#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub waypoints: &'a Waypoints,
    pub collisions: Option<Collisions<'a>>,
    pub now: f64,
}

/// `CmdTeleportData.WantsToTeleport` (`Aiming` is 1).
const WANTS_TO_TELEPORT: u8 = 2;

/// `Scp173AudioPlayer.Scp173SoundId`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    Hit = 0,
    Teleport = 1,
    Snap = 2,
}

/// SCP-173's prefab data: subroutine sync indices and serialized settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Scp173Params {
    pub audio: u8,
    pub blink: u8,
    pub observers: u8,
    pub snap: u8,
    pub tantrum: u8,
    pub breakneck: u8,
    pub teleport: u8,
    pub model_width: f32,
    pub max_view_distance: f32,
    /// `_visibilityReferencePoints`, for the line of sight checks once there are collisions.
    pub reference_points: Vec<[f32; 2]>,
    /// `MaxDistance` by sound id.
    pub sound_distances: [f32; 3],
    pub radius: f32,
    pub height: f32,
}

impl Scp173Params {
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
        let observers = fields(".Scp173ObserversTracker")?;
        let float = |v: &serde_json::Value| v.as_f64().map(|f| f as f32);
        let reference_points = observers["_visibilityReferencePoints"]
            .as_array()?
            .iter()
            .filter_map(|p| Some([float(&p["x"])?, float(&p["y"])?]))
            .collect();
        let mut sound_distances = [0.0; 3];
        for s in fields(".Scp173AudioPlayer")?["_sounds"].as_array()? {
            if let (Some(id), Some(d)) = (s["Id"].as_u64(), float(&s["MaxDistance"]))
                && (id as usize) < 3
            {
                sound_distances[id as usize] = d;
            }
        }
        let movement = data.movement.as_ref()?;
        Some(Self {
            audio: index(".Scp173AudioPlayer")?,
            blink: index(".Scp173BlinkTimer")?,
            observers: index(".Scp173ObserversTracker")?,
            snap: index(".Scp173SnapAbility")?,
            tantrum: index(".Scp173TantrumAbility")?,
            breakneck: index(".Scp173BreakneckSpeedsAbility")?,
            teleport: index(".Scp173TeleportAbility")?,
            model_width: float(&observers["_modelWidth"])?,
            max_view_distance: float(&observers["_maxViewDistance"])?,
            reference_points,
            sound_distances,
            radius: movement.radius,
            height: movement.height,
        })
    }
}

/// Another player as SCP-173's abilities see it.
#[derive(Clone, Debug, PartialEq)]
pub struct Viewer {
    pub conn: ConnectionId,
    pub player_id: i32,
    /// `PlayerRoles.Team`.
    pub team: i32,
    /// Whether the role is a first person one (has a position).
    pub fpc: bool,
    pub position: Vec3,
    pub camera: Camera,
    /// `AspectRatioSync.XScreenEdge`.
    pub x_screen_edge: f32,
    /// Where the player has been over the last `TARGET_BACKTRACKING` seconds (the teleport kill
    /// backtracks as far).
    pub recent: Bounds,
    pub radius: f32,
    pub height: f32,
}

/// `HitboxIdentity.IsEnemy(Team.SCPs, team)`: everyone alive outside the SCPs.
pub fn is_enemy_of_scps(team: i32) -> bool {
    // Team.SCPs = 0, Team.Dead = 5.
    team != 0 && team != 5
}

/// SCP-173 itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Me {
    pub player_id: i32,
    pub position: Vec3,
    /// Where SCP-173 has been over the last `OWNER_BACKTRACKING` seconds.
    pub recent: Bounds,
}

/// Who a subroutine RPC goes to.
#[derive(Clone, Debug, PartialEq)]
pub enum Recipients {
    /// `NetworkServer.SendToReady`.
    All,
    Only(Vec<ConnectionId>),
    /// `Scp173AudioPlayer`: players without a body, and those within the distance.
    Near {
        position: Vec3,
        distance: f32,
    },
}

/// What the session does for SCP-173.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Rpc {
        index: u8,
        payload: Vec<u8>,
        to: Recipients,
    },
    /// `ServerOverridePosition`.
    Teleport(Vec3),
    /// `DealDamage(ScpDamageHandler)` with an instant kill.
    Kill(ConnectionId),
    /// `Hitmarker.SendHitmarkerDirectly(owner, 1)`.
    Hitmarker,
    /// `Scp173TeleportAbility`: `BreakableWindow.Damage(component.health, ...)` on every window
    /// within `GlassDestroyRadius` of the landing position.
    BreakWindowsNear { position: Vec3, radius: f32 },
    /// `Scp173TantrumAbility`: spawn a TantrumEnvironmentalHazard at the ground point + 1.25.
    Tantrum(Vec3),
}

/// The server-side state of one SCP-173.
#[derive(Clone, Debug)]
pub struct Scp173 {
    pub observers: HashSet<ConnectionId>,
    current_observers: i32,
    total_cooldown: f32,
    initial_stop_time: f64,
    end_sustain_time: f64,
    /// When breakneck speeds were turned on.
    breakneck_since: Option<f64>,
    disable_time: f32,
    breakneck_cooldown: AbilityCooldown,
    cmd_data: u8,
    /// `Scp173TantrumAbility.Cooldown`.
    tantrum_cooldown: AbilityCooldown,
    /// `Scp173ObserversTracker.SimulatedStare`: an artificial observer for the given time.
    simulated_stare_until: f64,
    /// `Scp173ObserversTracker._simulatedTargets`, 0 or 1.
    simulated_targets: i32,
}

impl Scp173 {
    /// `ResetObject` and `SpawnObject`: breakneck speeds start recharging.
    pub fn spawn(now: f64) -> Self {
        let mut breakneck_cooldown = AbilityCooldown::default();
        breakneck_cooldown.trigger(RECHARGE_TIME, now);
        Self {
            observers: HashSet::new(),
            current_observers: 0,
            total_cooldown: 0.0,
            initial_stop_time: 0.0,
            end_sustain_time: 0.0,
            breakneck_since: None,
            simulated_stare_until: 0.0,
            simulated_targets: 0,
            disable_time: 0.0,
            breakneck_cooldown,
            cmd_data: 0,
            tantrum_cooldown: AbilityCooldown::default(),
        }
    }

    /// `AbilityCooldownReset` for SCP-173: `Scp173BreakneckSpeedsAbility.Cooldown.Clear()`
    /// and `Scp173TantrumAbility.Cooldown.Clear()`.
    pub fn clear_cooldowns(&mut self, now: f64) {
        self.breakneck_cooldown.clear_remaining(now);
        self.tantrum_cooldown.clear_remaining(now);
    }

    /// `AbilityCooldownReset.CanBeGranted` for SCP-173: either cooldown still running.
    pub fn breakneck_or_tantrum_on_cooldown(&self, now: f64) -> bool {
        !self.breakneck_cooldown.is_ready(now) || !self.tantrum_cooldown.is_ready(now)
    }

    /// `AbilityCooldownReset` for SCP-173: clear both cooldowns and send each
    /// subroutine's confirmation (`ServerWriteRpc` payloads, as in `UpdateCooldown`).
    pub fn cooldown_reset_actions(&mut self, p: &Scp173Params, now: f64) -> Vec<Action> {
        self.clear_cooldowns(now);
        vec![self.breakneck_rpc(p, now), self.tantrum_rpc(p)]
    }

    pub fn is_observed(&self) -> bool {
        self.current_observers > 0
    }

    pub fn current_observers(&self) -> i32 {
        self.current_observers
    }

    pub fn breakneck_active(&self) -> bool {
        self.breakneck_since.is_some()
    }

    fn breakneck_elapsed(&self, now: f64) -> f32 {
        self.breakneck_since.map_or(0.0, |s| (now - s) as f32)
    }

    fn total_cooldown_server(&self) -> f32 {
        self.total_cooldown
            * if self.breakneck_active() {
                BREAKNECK_COOLDOWN_MULTIPLIER
            } else {
                1.0
            }
    }

    fn remaining_sustain_percent(&self, now: f64) -> f32 {
        if self.end_sustain_time != -1.0 {
            ((self.end_sustain_time - now) as f32).clamp(0.0, SUSTAIN_TIME as f32)
                / SUSTAIN_TIME as f32
        } else {
            1.0
        }
    }

    fn remaining_blink_cooldown(&self, now: f64) -> f32 {
        ((self.initial_stop_time + self.total_cooldown_server() as f64 - now) as f32).max(0.0)
    }

    /// `Scp173BlinkTimer.AbilityReady`.
    pub fn blink_ready(&self, now: f64) -> bool {
        self.remaining_sustain_percent(now) > 0.0 && self.remaining_blink_cooldown(now) <= 0.0
    }

    fn effective_blink_distance(&self) -> f32 {
        BLINK_DISTANCE
            * if self.breakneck_active() {
                BREAKNECK_DISTANCE_MULTIPLIER
            } else {
                1.0
            }
    }

    fn blink_rpc(&self, p: &Scp173Params) -> Action {
        let mut w = NetworkWriter::new();
        w.write_f64(self.initial_stop_time)
            .write_f64(self.end_sustain_time)
            .write_f32(self.total_cooldown_server());
        Action::Rpc {
            index: p.blink,
            payload: w.into_bytes(),
            to: Recipients::All,
        }
    }

    /// PB1 `Scp173BreakneckSpeedsAbility.ServerWriteRpc`: the active form always
    /// includes a u16 countdown in milliseconds, zero until the first stare.
    fn breakneck_rpc(&self, p: &Scp173Params, now: f64) -> Action {
        let mut w = NetworkWriter::new();
        let active = self.breakneck_active();
        w.write_bool(active);
        if active {
            let ms = if self.disable_time > 0.0 {
                (self.disable_time - self.breakneck_elapsed(now)) * 1000.0
            } else {
                0.0
            };
            w.write_u16(ms.clamp(0.0, u16::MAX as f32).round_ties_even() as u16);
        } else {
            self.breakneck_cooldown.write(&mut w);
        }
        Action::Rpc {
            index: p.breakneck,
            payload: w.into_bytes(),
            to: Recipients::All,
        }
    }

    fn tantrum_rpc(&self, p: &Scp173Params) -> Action {
        let mut w = NetworkWriter::new();
        self.tantrum_cooldown.write(&mut w);
        Action::Rpc {
            index: p.tantrum,
            payload: w.into_bytes(),
            to: Recipients::All,
        }
    }

    fn sound(
        &self,
        p: &Scp173Params,
        sound: Sound,
        position: Vec3,
        waypoints: &Waypoints,
    ) -> Action {
        let mut w = NetworkWriter::new();
        w.write_u8(sound as u8);
        waypoints.relative(position).write(&mut w);
        Action::Rpc {
            index: p.audio,
            payload: w.into_bytes(),
            to: Recipients::Near {
                position,
                distance: p.sound_distances[sound as usize],
            },
        }
    }

    /// Stock SCP-173's damage callback plays the authored stone impact.
    pub(crate) fn firearm_hit_sound(
        &self,
        p: &Scp173Params,
        position: Vec3,
        waypoints: &Waypoints,
    ) -> Option<Action> {
        let distance = p.sound_distances[Sound::Hit as usize];
        (distance.is_finite() && distance > 0.0)
            .then(|| self.sound(p, Sound::Hit, position, waypoints))
    }

    /// `Scp173BlinkTimer.OnObserversChanged`.
    fn on_observers_changed(
        &mut self,
        p: &Scp173Params,
        prev: i32,
        current: i32,
        now: f64,
    ) -> Action {
        if prev == 0 && self.remaining_sustain_percent(now) == 0.0 {
            self.initial_stop_time = now;
            self.total_cooldown = COOLDOWN_BASELINE;
        }
        self.end_sustain_time = if current > 0 {
            -1.0
        } else {
            now + SUSTAIN_TIME
        };
        self.blink_rpc(p)
    }

    fn set_observers(&mut self, p: &Scp173Params, value: i32, now: f64, out: &mut Vec<Action>) {
        if value != self.current_observers {
            let prev = self.current_observers;
            self.current_observers = value;
            out.push(self.on_observers_changed(p, prev, value, now));
        }
    }

    /// `IsObservedBy`: whether the viewer's camera has SCP-173 in view (`VisionInformation`
    /// without fog and line of sight) and one of the reference points is unobstructed both ways.
    fn is_observed_by(&self, p: &Scp173Params, ctx: &Context, me: Vec3, viewer: &Viewer) -> bool {
        if !Self::in_view(p, me, viewer) {
            return false;
        }
        let Some(c) = ctx.collisions else {
            return true;
        };
        let cam = viewer.camera.position;
        let right = viewer.camera.right();
        p.reference_points.iter().any(|r| {
            let point = add(
                add(me, scale(right, r[0] * WIDTH_MULTIPLIER)),
                [0.0, r[1], 0.0],
            );
            !c.world.linecast(point, cam, c.vision) && !c.world.linecast(me, point, c.vision)
        })
    }

    /// `VisionInformation.GetVisionInformation(...).IsLooking` without line of sight and
    /// darkness.
    fn in_view(p: &Scp173Params, me: Vec3, viewer: &Viewer) -> bool {
        let mut max_distance = p.max_view_distance;
        if me[1] > SURFACE_MIN_Y {
            max_distance *= 2.0;
        }
        let cam = &viewer.camera;
        if (cam.position[1] - me[1]).abs() >= SAME_FLOOR {
            return false;
        }
        let magnitude = length(sub(me, cam.position));
        if magnitude > max_distance {
            return false;
        }
        if magnitude < p.model_width {
            return dot(cam.body_forward(), normalized(sub(me, viewer.position))) > 0.0;
        }
        // TargetInCustomViewDirection.
        let mut local = cam.inverse_transform_point(me);
        local[0] = move_towards(local[0], 0.0, p.model_width);
        local[1] = move_towards(local[1], 0.0, p.model_width);
        angle_2d([0.0, 1.0], [local[0], local[2]]) < viewer.x_screen_edge
            && angle_2d([0.0, 1.0], [local[1], local[2]]) < Y_SCREEN_EDGE
    }

    /// `UpdateObservers`: +1/-1 per viewer that started or stopped looking.
    pub fn update_observers(
        &mut self,
        p: &Scp173Params,
        ctx: &Context,
        me: Vec3,
        viewers: &[Viewer],
        out: &mut Vec<Action>,
    ) {
        let now = ctx.now;
        let mut count = self.current_observers;
        // `Scp173ObserversTracker.SimulatedStare`: a fake observer while the timer runs.
        let simulated = i32::from(now < self.simulated_stare_until);
        if simulated != self.simulated_targets {
            count += simulated - self.simulated_targets;
            self.simulated_targets = simulated;
        }
        for v in viewers {
            if !is_enemy_of_scps(v.team) || !v.fpc {
                if self.observers.remove(&v.conn) {
                    count -= 1;
                }
                continue;
            }
            let looking = self.is_observed_by(p, ctx, me, v);
            let known = self.observers.contains(&v.conn);
            if looking && !known {
                self.observers.insert(v.conn);
                count += 1;
            } else if !looking && known {
                self.observers.remove(&v.conn);
                count -= 1;
            }
        }
        self.set_observers(p, count, now, out);
    }

    /// `Scp173ObserversTracker.SimulatedStare` setter (`StareCommand` for SCP-173).
    pub fn set_simulated_stare(&mut self, duration: f32, now: f64) {
        self.simulated_stare_until = now + f64::from(duration);
    }

    /// `ReferenceHub.OnPlayerRemoved`.
    pub fn on_player_removed(
        &mut self,
        p: &Scp173Params,
        conn: ConnectionId,
        now: f64,
    ) -> Vec<Action> {
        let mut out = Vec::new();
        if self.observers.remove(&conn) {
            self.set_observers(p, self.current_observers - 1, now, &mut out);
        }
        out
    }

    fn set_breakneck(&mut self, p: &Scp173Params, active: bool, now: f64, out: &mut Vec<Action>) {
        if active == self.breakneck_active() {
            return;
        }
        if active {
            self.breakneck_since = Some(now);
            self.disable_time = 0.0;
        } else {
            self.breakneck_since = None;
            self.breakneck_cooldown.trigger(RECHARGE_TIME, now);
        }
        out.push(self.breakneck_rpc(p, now));
        // OnToggled: the blink timer's cooldown depends on it.
        out.push(self.blink_rpc(p));
    }

    /// The frame update: observers (and their count to everyone), then breakneck speeds running
    /// out under a stare.
    pub fn update(
        &mut self,
        p: &Scp173Params,
        ctx: &Context,
        me: &Me,
        viewers: &[Viewer],
    ) -> Vec<Action> {
        let now = ctx.now;
        let mut out = Vec::new();
        self.update_observers(p, ctx, me.position, viewers, &mut out);
        out.push(Action::Rpc {
            index: p.observers,
            payload: vec![self.current_observers.clamp(0, 255) as u8],
            to: Recipients::All,
        });
        if self.breakneck_active() {
            let elapsed = self.breakneck_elapsed(now);
            if self.disable_time > 0.0 {
                if elapsed >= self.disable_time {
                    self.set_breakneck(p, false, now, &mut out);
                }
            } else if self.is_observed() {
                self.disable_time = elapsed + STARE_LIMIT;
                // Arm the countdown once without re-toggling the ability.
                out.push(self.breakneck_rpc(p, now));
            }
        }
        out
    }

    /// A `SubroutineMessage` from SCP-173's owner.
    pub fn on_command(
        &mut self,
        p: &Scp173Params,
        ctx: &Context,
        index: u8,
        payload: &[u8],
        me: &Me,
        viewers: &[Viewer],
    ) -> Result<Vec<Action>, ReadError> {
        let now = ctx.now;
        let mut r = NetworkReader::new(payload);
        let mut out = Vec::new();
        if index == p.teleport {
            self.on_teleport(p, ctx, &mut r, me, viewers, &mut out)?;
        } else if index == p.snap {
            self.on_snap(p, ctx, &mut r, me, viewers, &mut out)?;
        } else if index == p.breakneck {
            if self.breakneck_active() {
                if self.breakneck_elapsed(now) >= MINIMAL_TIME {
                    self.set_breakneck(p, false, now, &mut out);
                }
            } else if self.breakneck_cooldown.is_ready(now) {
                self.set_breakneck(p, true, now, &mut out);
            }
        } else if index == p.tantrum {
            self.on_tantrum(p, ctx, me, &mut out);
        }
        Ok(out)
    }

    /// `Scp173TantrumAbility.ServerProcessCmd`: not observed, no blink sustain, ground within
    /// 3 m; the tantrum spawns at the ground point + 1.25.
    fn on_tantrum(&mut self, p: &Scp173Params, ctx: &Context, me: &Me, out: &mut Vec<Action>) {
        let now = ctx.now;
        if !self.tantrum_cooldown.is_ready(now)
            || self.remaining_sustain_percent(now) > 0.0
            || self.is_observed()
        {
            return;
        }
        // Physics.Raycast(position, down, 3, _tantrumMask). The mask is the player collision
        // mask (the floor); without a collision world the ground is the feet height.
        let ground = match ctx.collisions {
            Some(c) => c
                .world
                .raycast(
                    me.position,
                    [0.0, -1.0, 0.0],
                    TANTRUM_RAY_DISTANCE,
                    c.teleport,
                )
                .map(|h| h.point),
            None => Some([
                me.position[0],
                me.position[1] - p.height / 2.0,
                me.position[2],
            ]),
        };
        let Some(ground) = ground else {
            return;
        };
        self.tantrum_cooldown.trigger(TANTRUM_COOLDOWN, now);
        out.push(self.tantrum_rpc(p));
        out.push(Action::Tantrum(add(ground, [0.0, TANTRUM_HEIGHT, 0.0])));
    }

    /// `Scp173TantrumAbility.CheckDeath`: a Stained victim killed by this SCP-173 rewards it.
    pub fn stained_kill_reward(&self, victim_role: i8) -> f32 {
        if matches!(
            victim_role,
            role::FLAMINGO | role::ALPHA_FLAMINGO | role::NTF_FLAMINGO | role::CHAOS_FLAMINGO
        ) {
            STAINED_KILL_REWARD_REDUCED
        } else {
            STAINED_KILL_REWARD
        }
    }

    fn on_teleport(
        &mut self,
        p: &Scp173Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        viewers: &[Viewer],
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let (now, waypoints) = (ctx.now, ctx.waypoints);
        let cmd = r.read_u8()?;
        self.cmd_data = cmd;
        if cmd & WANTS_TO_TELEPORT == 0 {
            out.push(Action::Rpc {
                index: p.teleport,
                payload: vec![cmd],
                to: Recipients::All,
            });
            return Ok(());
        }
        if !self.blink_ready(now) {
            return Ok(());
        }
        let mut prev_observers = self.observers.clone();
        out.push(Action::Rpc {
            index: p.teleport,
            payload: vec![0],
            to: Recipients::All,
        });
        let rotation = [r.read_f32()?, r.read_f32()?, r.read_f32()?, r.read_f32()?];
        let distance = r.read_f32()?;
        // TryBlink.
        let max = distance.clamp(0.0, self.effective_blink_distance());
        let Some(ground) = self.teleport_position(p, ctx, me.position, rotation, max) else {
            return Ok(());
        };
        let position = add(ground, [0.0, p.height / 2.0, 0.0]);
        // ServerBlink.
        let before = self.current_observers;
        out.push(Action::Teleport(position));
        self.initial_stop_time = now;
        self.update_observers(p, ctx, position, viewers, out);
        if before == self.current_observers {
            out.push(self.blink_rpc(p));
        }
        prev_observers.extend(self.observers.iter().copied());
        let mut w = NetworkWriter::new();
        w.write_u8(self.cmd_data);
        waypoints.relative(position).write(&mut w);
        out.push(Action::Rpc {
            index: p.teleport,
            payload: w.into_bytes(),
            to: Recipients::Only(prev_observers.into_iter().collect()),
        });
        out.push(self.sound(p, Sound::Teleport, position, waypoints));
        if self.breakneck_active() {
            return Ok(());
        }
        out.push(Action::BreakWindowsNear {
            position,
            radius: GLASS_DESTROY_RADIUS,
        });
        let target = read_player_id(r)?;
        let Some(victim) = viewers
            .iter()
            .find(|v| v.player_id == target && target != 0)
        else {
            return Ok(());
        };
        if !is_enemy_of_scps(victim.team) || !victim.fpc {
            return Ok(());
        }
        let mut bounds = victim.recent;
        bounds.encapsulate(add(victim.position, [0.0, KILL_HEIGHT / 2.0, 0.0]));
        bounds.encapsulate(add(victim.position, [0.0, -KILL_HEIGHT / 2.0, 0.0]));
        let blocked = ctx
            .collisions
            .is_some_and(|c| c.world.linecast(ground, victim.position, c.attack));
        if bounds.sqr_distance(position) <= KILL_RADIUS_SQR && !blocked {
            out.push(Action::Kill(victim.conn));
            out.push(Action::Hitmarker);
            out.push(self.sound(p, Sound::Snap, position, waypoints));
        }
        Ok(())
    }

    /// `TryGetTeleportPos`: the ground point SCP-173 lands on, looking along `rotation` for up
    /// to `max` metres.
    fn teleport_position(
        &self,
        p: &Scp173Params,
        ctx: &Context,
        position: Vec3,
        rotation: [f32; 4],
        max: f32,
    ) -> Option<Vec3> {
        let camera = add(position, [0.0, p.height / 2.0 - p.radius + 0.088, 0.0]);
        let forward = normalized(rotate(normalize_quaternion(rotation), [0.0, 0.0, 1.0]));
        if let Some(c) = ctx.collisions {
            return Self::check_teleport_position(p, c, camera, forward, max);
        }
        let feet = position[1] - p.height / 2.0;
        // The client adds ClientDistanceAddition to the distance of its own hit.
        let hit_something = max + 1e-3 < self.effective_blink_distance();
        let hit_distance = if hit_something {
            (max - CLIENT_DISTANCE_ADDITION).max(0.0)
        } else {
            max
        };
        let point = add(camera, scale(forward, hit_distance));
        if point[1] <= feet + 0.05 {
            // The floor (or a lower one) was hit.
            return Some(point);
        }
        let mut ground = [point[0], feet, point[2]];
        if hit_something {
            // A wall: CheckTeleportPosition backs off along its normal.
            let back = normalized([-forward[0], 0.0, -forward[2]]);
            ground = add(ground, scale(back, p.radius * CC_RADIUS_MULTIPLIER));
        }
        Some(ground)
    }

    /// `TryGetTeleportPos` and `CheckTeleportPosition` against the collision world: the ground
    /// point for a camera looking along `forward`, if SCP-173 fits there.
    pub fn check_teleport_position(
        p: &Scp173Params,
        c: Collisions,
        camera: Vec3,
        forward: Vec3,
        max: f32,
    ) -> Option<Vec3> {
        let w = c.world;
        let mask = c.teleport;
        let (point, normal) = match w.sphere_cast(camera, RAYCAST_PILOT_RADIUS, forward, max, mask)
        {
            Some(hit) => (hit.point, hit.normal),
            None => (add(camera, scale(forward, max)), [0.0, 1.0, 0.0]),
        };
        let radius = p.radius;
        let offset = radius * CC_RADIUS_MULTIPLIER;
        let center = add(point, scale(normal, offset));
        if w.check_sphere(center, radius, mask) {
            return None;
        }
        if w.raycast(point, normal, offset, mask).is_some() {
            return None;
        }
        let down = [0.0, -1.0, 0.0];
        let floor = w.sphere_cast(center, radius, down, RAYCAST_FLOOR_HEIGHT, mask)?;
        w.sphere_cast(
            center,
            radius * RAYCAST_STABILITY_RADIUS_RATIO,
            down,
            floor.distance + RAYCAST_STABILITY_DISTANCE,
            mask,
        )?;
        if floor.normal[1] < RAYCAST_FLOOR_DOT {
            return None;
        }
        let ceiling = w
            .sphere_cast(center, radius, [0.0, 1.0, 0.0], RAYCAST_CEIL_HEIGHT, mask)
            .map_or(add(center, [0.0, RAYCAST_CEIL_HEIGHT, 0.0]), |h| h.point);
        if (floor.point[1] - ceiling[1]).abs() < p.height {
            return None;
        }
        Some(add(floor.point, scale(add(floor.normal, down), radius)))
    }

    fn on_snap(
        &mut self,
        p: &Scp173Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        viewers: &[Viewer],
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let waypoints = ctx.waypoints;
        let target = read_player_id(r)?;
        if self.is_observed() || self.breakneck_active() {
            return Ok(());
        }
        let Some(target) = viewers
            .iter()
            .find(|v| v.player_id == target && target != 0 && v.fpc)
        else {
            return Ok(());
        };
        let target_claim = waypoints.world(&crate::waypoints::RelativePosition::read(r)?);
        let owner_claim = waypoints.world(&crate::waypoints::RelativePosition::read(r)?);
        let rotation = crate::geometry::read_low_precision_quaternion(r)?;
        // The positions both sides claim, within what the server has seen of them recently.
        let target_position = target.recent.closest_point(target_claim);
        let owner_position = me.recent.closest_point(owner_claim);
        let camera = add(
            owner_position,
            [0.0, p.height / 2.0 - p.radius + 0.088, 0.0],
        );
        let forward = normalized(rotate(rotation, [0.0, 0.0, 1.0]));
        // TryHitTarget: the first player body within SnapRayDistance, unless something is closer.
        let wall = ctx.collisions.and_then(|c| {
            c.world
                .raycast(camera, forward, SNAP_RAY_DISTANCE, c.snap)
                .map(|h| h.distance)
        });
        let reach = wall.unwrap_or(SNAP_RAY_DISTANCE);
        let mut best: Option<(f32, &Viewer)> = None;
        for v in viewers.iter().filter(|v| v.fpc && v.team != 5) {
            let center = if v.conn == target.conn {
                target_position
            } else {
                v.position
            };
            if let Some(d) = ray_capsule(
                camera,
                forward,
                reach,
                center,
                v.height / 2.0,
                v.radius + HITBOX_MARGIN,
            ) && best.is_none_or(|(b, _)| d < b)
            {
                best = Some((d, v));
            }
        }
        if let Some((_, hit)) = best
            && is_enemy_of_scps(hit.team)
        {
            out.push(Action::Kill(hit.conn));
            out.push(Action::Hitmarker);
            out.push(self.sound(p, Sound::Snap, me.position, waypoints));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static W: std::sync::LazyLock<Waypoints> = std::sync::LazyLock::new(Waypoints::default);

    fn ctx(waypoints: &Waypoints, now: f64) -> Context<'_> {
        Context {
            waypoints,
            collisions: None,
            now,
        }
    }

    fn params() -> Scp173Params {
        Scp173Params {
            audio: 1,
            blink: 2,
            observers: 3,
            snap: 4,
            tantrum: 5,
            breakneck: 6,
            teleport: 7,
            model_width: 1.44,
            max_view_distance: 28.8,
            reference_points: vec![[0.0, 1.08]],
            sound_distances: [55.0, 55.0, 80.0],
            radius: 0.36,
            height: 1.8,
        }
    }

    fn viewer(conn: ConnectionId, position: Vec3, yaw: f32) -> Viewer {
        Viewer {
            conn,
            player_id: conn + 1,
            team: 4,
            fpc: true,
            position,
            camera: Camera {
                position: add(position, [0.0, 0.628, 0.0]),
                yaw,
                pitch: 0.0,
            },
            x_screen_edge: x_screen_edge(16.0 / 9.0),
            recent: Bounds::point(position),
            radius: 0.36,
            height: 1.8,
        }
    }

    #[test]
    fn aspect_ratio_edges() {
        assert!((x_screen_edge(1.0) - 35.0).abs() < 1e-3);
        assert!((x_screen_edge(16.0 / 9.0) - 51.2).abs() < 0.1);
    }

    #[test]
    fn looking_freezes_and_starts_the_blink() {
        let p = params();
        let mut s = Scp173::spawn(0.0);
        let me = Me {
            player_id: 1,
            position: [0.0, 0.0, 10.0],
            recent: Bounds::point([0.0, 0.0, 10.0]),
        };
        // Facing SCP-173 (+z), then turned away.
        let facing = viewer(5, [0.0, 0.0, 0.0], 0.0);
        let actions = s.update(&p, &ctx(&W, 1.0), &me, std::slice::from_ref(&facing));
        assert!(s.is_observed());
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, Action::Rpc { index: 2, .. }))
        );
        assert!(!s.blink_ready(1.0));
        assert!(s.blink_ready(4.0));
        let away = viewer(5, [0.0, 0.0, 0.0], 180.0);
        s.update(&p, &ctx(&W, 5.0), &me, &[away]);
        assert!(!s.is_observed());
        // Two seconds of sustain after the last look.
        assert!(s.blink_ready(6.0));
        assert!(!s.blink_ready(7.5));
        // Out of range.
        let far = viewer(5, [0.0, 0.0, -30.0], 0.0);
        s.update(&p, &ctx(&W, 8.0), &me, &[far]);
        assert!(!s.is_observed());
        // Spectators do not count.
        let dead = Viewer {
            team: 5,
            ..viewer(5, [0.0, 0.0, 0.0], 0.0)
        };
        s.update(&p, &ctx(&W, 9.0), &me, &[dead]);
        assert!(!s.is_observed());
    }

    #[test]
    fn pb1_scp173_observation_honors_vision_blocker_without_blocking_glass() {
        use sl_physics::math::Affine;
        use sl_physics::{Layers, Shape};

        let p = params();
        let position = [0.0, 0.0, 10.0];
        let facing = viewer(5, [0.0, 0.0, 0.0], 0.0);
        let panel = Affine([
            [4.0, 0.0, 0.0, 0.0],
            [0.0, 4.0, 0.0, 1.0],
            [0.0, 0.0, 0.2, 5.0],
        ]);
        for (layer, observed) in [
            (None, true),
            (Some(0), false), // Default
            (Some(1), false), // Door
            (Some(2), false), // VisionBlocker, as in the PB1 HCZ deep corner
            (Some(3), true),  // Glass
        ] {
            let world = PhysicsWorld::new(
                Layers {
                    names: ["Default", "Door", "VisionBlocker", "Glass"]
                        .map(str::to_owned)
                        .into(),
                    collision_matrix: vec![0b1111; 4],
                },
                vec![],
                layer
                    .into_iter()
                    .map(|layer| (Shape::Box, panel, layer, false, 0, 0))
                    .collect(),
            );
            let ctx = Context {
                collisions: Some(Collisions::new(&world)),
                ..ctx(&W, 1.0)
            };
            let mut s = Scp173::spawn(0.0);
            s.update_observers(
                &p,
                &ctx,
                position,
                std::slice::from_ref(&facing),
                &mut Vec::new(),
            );
            assert_eq!(s.is_observed(), observed, "collider layer {layer:?}");
        }
    }

    #[test]
    fn teleport_kills_a_target_next_to_the_landing() {
        let p = params();
        let mut s = Scp173::spawn(0.0);
        let start = [0.0, 0.9, 0.0];
        let me = Me {
            player_id: 1,
            position: start,
            recent: Bounds::point(start),
        };
        // The victim stands 5 m ahead, looking at SCP-173.
        let victim = viewer(5, [0.0, 0.9, 5.0], 180.0);
        s.update(&p, &ctx(&W, 1.0), &me, std::slice::from_ref(&victim));
        let mut cmd = NetworkWriter::new();
        cmd.write_u8(WANTS_TO_TELEPORT)
            .write_f32(0.0)
            .write_f32(0.0)
            .write_f32(0.0)
            .write_f32(1.0)
            .write_f32(4.6)
            .write_u8(6);
        let out = s
            .on_command(
                &p,
                &ctx(&W, 4.5),
                p.teleport,
                cmd.as_bytes(),
                &me,
                std::slice::from_ref(&victim),
            )
            .unwrap();
        let landed = out.iter().find_map(|a| match a {
            Action::Teleport(p) => Some(*p),
            _ => None,
        });
        let landed = landed.expect("teleported");
        assert!((landed[1] - 0.9).abs() < 1e-4);
        assert!(landed[2] > 3.5 && landed[2] < 4.5);
        assert!(out.contains(&Action::Kill(5)));
    }

    /// A blink with no snap target. The command still ends with a player id: the original reads
    /// it after breaking glass.
    fn blink_actions(breakneck: bool) -> Vec<Action> {
        let p = params();
        let mut s = Scp173::spawn(0.0);
        let start = [0.0, 0.9, 0.0];
        let me = Me {
            player_id: 1,
            position: start,
            recent: Bounds::point(start),
        };
        let observer = viewer(5, [0.0, 0.9, 5.0], 180.0);
        s.update(&p, &ctx(&W, 1.0), &me, std::slice::from_ref(&observer));
        if breakneck {
            s.breakneck_since = Some(4.5);
        }
        let mut cmd = NetworkWriter::new();
        cmd.write_u8(WANTS_TO_TELEPORT)
            .write_f32(0.0)
            .write_f32(0.0)
            .write_f32(0.0)
            .write_f32(1.0)
            .write_f32(4.6);
        crate::fpc::write_player_id(&mut cmd, 0);
        s.on_command(
            &p,
            &ctx(&W, 4.5),
            p.teleport,
            cmd.as_bytes(),
            &me,
            std::slice::from_ref(&observer),
        )
        .unwrap()
    }

    #[test]
    fn ordinary_blink_breaks_nearby_glass_but_breakneck_teleport_does_not() {
        let out = blink_actions(false);
        let (position, radius) = out
            .iter()
            .find_map(|a| match a {
                Action::BreakWindowsNear { position, radius } => Some((*position, *radius)),
                _ => None,
            })
            .expect("the blink breaks glass near the landing");
        let landing = out
            .iter()
            .find_map(|a| match a {
                Action::Teleport(position) => Some(*position),
                _ => None,
            })
            .expect("the blink teleports");
        assert_eq!(
            position, landing,
            "the glass check follows the landing position"
        );
        assert_eq!(radius, 0.8, "GlassDestroyRadius");

        let out = blink_actions(true);
        assert!(
            !out.iter()
                .any(|a| matches!(a, Action::BreakWindowsNear { .. })),
            "breakneck speeds skip the glass break"
        );
    }

    #[test]
    fn snap_hits_the_body_in_front() {
        let p = params();
        let mut s = Scp173::spawn(0.0);
        let start = [0.0, 0.9, 0.0];
        let me = Me {
            player_id: 1,
            position: start,
            recent: Bounds::point(start),
        };
        let victim = viewer(5, [0.0, 0.9, 1.0], 0.0);
        let mut cmd = NetworkWriter::new();
        cmd.write_u8(6);
        crate::waypoints::RelativePosition::NONE.write(&mut cmd);
        crate::waypoints::RelativePosition::NONE.write(&mut cmd);
        cmd.write_bytes(&[0, 0, 0, 127]);
        let out = s
            .on_command(
                &p,
                &ctx(&W, 1.0),
                p.snap,
                cmd.as_bytes(),
                &me,
                std::slice::from_ref(&victim),
            )
            .unwrap();
        assert!(out.contains(&Action::Kill(5)));
        // Not while observed.
        let mut watched = Scp173::spawn(0.0);
        let facing = viewer(5, [0.0, 0.9, 1.0], 180.0);
        watched.update(&p, &ctx(&W, 1.0), &me, std::slice::from_ref(&facing));
        let out = watched
            .on_command(&p, &ctx(&W, 1.0), p.snap, cmd.as_bytes(), &me, &[facing])
            .unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn breakneck_toggles_after_recharging() {
        let p = params();
        let mut s = Scp173::spawn(0.0);
        let me = Me {
            player_id: 1,
            position: [0.0; 3],
            recent: Bounds::point([0.0; 3]),
        };
        assert!(
            s.on_command(&p, &ctx(&W, 10.0), p.breakneck, &[], &me, &[])
                .unwrap()
                .is_empty()
        );
        let on = s
            .on_command(&p, &ctx(&W, 40.0), p.breakneck, &[], &me, &[])
            .unwrap();
        assert!(s.breakneck_active());
        assert_eq!(on.len(), 2);
        s.on_command(&p, &ctx(&W, 41.5), p.breakneck, &[], &me, &[])
            .unwrap();
        assert!(!s.breakneck_active());
    }

    #[test]
    fn breakneck_broadcasts_one_countdown_from_first_stare() {
        let p = params();
        let mut s = Scp173::spawn(0.0);
        let me = Me {
            player_id: 1,
            position: [0.0, 0.0, 10.0],
            recent: Bounds::point([0.0, 0.0, 10.0]),
        };
        let messages = |actions: Vec<Action>| {
            actions
                .into_iter()
                .filter(|a| matches!(a, Action::Rpc { index, .. } if *index == p.breakneck))
                .collect::<Vec<_>>()
        };
        let broadcast = |payload| Action::Rpc {
            index: p.breakneck,
            payload,
            to: Recipients::All,
        };
        let toggle = |s: &mut Scp173, now| {
            messages(
                s.on_command(&p, &ctx(&W, now), p.breakneck, &[], &me, &[])
                    .unwrap(),
            )
        };
        let look = |s: &mut Scp173, now, yaw| {
            messages(s.update(&p, &ctx(&W, now), &me, &[viewer(5, [0.0; 3], yaw)]))
        };

        // Tantrum on cooldown makes a mid-countdown cooldown reset available.
        s.on_command(&p, &ctx(&W, 39.0), p.tantrum, &[], &me, &[])
            .unwrap();
        assert_eq!(toggle(&mut s, 40.0), [broadcast(vec![1, 0, 0])]);
        assert!(look(&mut s, 41.0, 180.0).is_empty());
        assert_eq!(look(&mut s, 42.0, 0.0), [broadcast(vec![1, 0x10, 0x27])]);
        assert!(look(&mut s, 43.0, 0.0).is_empty());
        assert!(look(&mut s, 44.0, 180.0).is_empty());

        // Looking away does not pause the deadline. 7812.5 ms rounds to even.
        assert!(s.breakneck_or_tantrum_on_cooldown(44.1875));
        assert_eq!(
            messages(s.cooldown_reset_actions(&p, 44.1875)),
            [broadcast(vec![1, 0x84, 0x1e])]
        );
        assert!(look(&mut s, 51.999, 0.0).is_empty());
        assert!(s.breakneck_active());
        let mut off = vec![0];
        off.extend(92.0f64.to_le_bytes());
        off.extend(52.0f64.to_le_bytes());
        assert_eq!(look(&mut s, 52.0, 180.0), [broadcast(off)]);
        assert!(!s.breakneck_active());
        assert!(toggle(&mut s, 91.999).is_empty());
        assert_eq!(toggle(&mut s, 92.0), [broadcast(vec![1, 0, 0])]);
    }

    #[test]
    fn cooldown_reset_clears_breakneck_and_tantrum() {
        let p = params();
        let mut s = Scp173::spawn(10.0);
        s.tantrum_cooldown.trigger(30.0, 10.0);
        assert!(s.breakneck_or_tantrum_on_cooldown(11.0));
        let actions = s.cooldown_reset_actions(&p, 11.0);
        assert!(s.breakneck_cooldown.is_ready(11.0));
        assert!(s.tantrum_cooldown.is_ready(11.0));
        assert!(!s.breakneck_or_tantrum_on_cooldown(11.0));
        assert_eq!(actions, vec![s.breakneck_rpc(&p, 11.0), s.tantrum_rpc(&p)]);
    }
}
