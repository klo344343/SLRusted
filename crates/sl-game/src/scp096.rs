//! SCP-096 (`Scp096Role` and its subroutines): the face detection (`Scp096TargetsTracker`),
//! the rage cycle (`Scp096RageCycleAbility` + `Scp096RageManager` + `Scp096StateController`),
//! the slap attack (`Scp096AttackAbility`), the charge (`Scp096ChargeAbility`) and Try Not To
//! Cry (`Scp096TryNotToCryAbility`).
//!
//! The face point comes from the extracted `Scp096CharacterModel.Head`; the attack's sphere
//! and the charge's box run against the collision world and the players' hitbox models.

use std::collections::HashSet;

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};
use sl_net::ConnectionId;

use crate::damage::scp096_attack;
use crate::fpc::read_player_id;
use crate::geometry::{Camera, Vec3, add, dot, normalized, rotate, scale, sqr_distance, sub};
use crate::roles::role;
use crate::scp173::{Recipients, is_enemy_of_scps};
use crate::spawnpoints::{HumanRoleData, base_role};
use crate::subroutines::AbilityCooldown;
use crate::vision::{Vision, is_looking};
use crate::waypoints::{RelativePosition, Waypoints};

/// `Scp096RageState`.
pub mod rage_state {
    pub const DOCILE: u8 = 0;
    pub const DISTRESSED: u8 = 1;
    pub const ENRAGED: u8 = 2;
    pub const CALMING: u8 = 3;
}

/// `Scp096AbilityState`.
pub mod ability_state {
    pub const NONE: u8 = 0;
    pub const TRYING_NOT_TO_CRY: u8 = 1;
    pub const ATTACKING: u8 = 2;
    pub const CHARGING: u8 = 3;
    pub const PRYING_GATE: u8 = 4;
}

/// `Scp096HitResult`.
pub mod hit_result {
    pub const NONE: u8 = 0;
    pub const WINDOW: u8 = 1;
    pub const DOOR: u8 = 2;
    pub const HUMAN: u8 = 4;
    pub const LETHAL: u8 = 12;
}

/// `Scp096TargetsTracker`.
const VISION_INNER_ANGLE: f32 = 0.52;
const VISION_TRIGGER_DISTANCE: f32 = 50.0;
const HEAD_SIZE: f32 = 0.02;
const POST_RAGE_COOLDOWN: f64 = 6.0;
/// `Scp096RageManager`.
const MAX_RAGE_TIME: f32 = 30.0;
const MINIMUM_ENRAGE_TIME: f32 = 20.0;
const TIME_PER_EXTRA_TARGET: f32 = 3.0;
/// `Scp096RageCycleAbility`.
const ENRAGING_TIME: f32 = 6.1;
const CALMING_TIME: f32 = 5.0;
const ACTIVATION_DURATION: f64 = 10.0;
/// `Scp096AttackAbility`.
const ATTACK_COOLDOWN: f64 = 0.6_f32 as f64;
const ATTACK_TOLERANCE: f64 = 0.2;
const HUMAN_DAMAGE: f32 = 60.0;
const CONCUSSION_DURATION: f32 = 2.5;
const DOOR_DAMAGE: f32 = 250.0;
const WINDOW_DAMAGE: f32 = 500.0;
const LEFT_ATTACK_SYNC_CODE: u8 = 64;
/// `Scp096ChargeAbility`.
const CHARGE_COOLDOWN: f64 = 5.0;
const CHARGE_DURATION: f64 = 1.0;
const CHARGE_DAMAGE_OBJECTS: f32 = 750.0;
const CHARGE_DAMAGE_TARGET: f32 = 90.0;
const CHARGE_DAMAGE_NON_TARGET: f32 = 35.0;
const CHARGE_CONCUSSION_TARGET: f32 = 10.0;
const CHARGE_CONCUSSION_NON_TARGET: f32 = 4.0;
/// `Scp096PrygateAbility`.
const PRY_GATE_DURATION: f64 = 2.0;
const PRY_DOOR_MAX_DISTANCE_SQR: f32 = 8.12;
pub const PRY_DOOR_KILL_HEIGHT: f32 = 1.5;
pub const PRY_DOOR_KILL_RADIUS: f32 = 0.2;
const PRY_DOOR_KILL_DAMAGE: f32 = 200.0;
/// `Scp096MovementModule` (`UpdateSpeedAndOverrides`).
pub const DOCILE_SPEED: f32 = 4.2;
pub const SLOWED_SPEED: f32 = 3.3;
pub const RAGE_SPEED: f32 = 7.5;
/// `Scp096CharacterModel.HitboxRageMultiplier`: while enraged, every capsule hitbox
/// scales radius and height by this factor about its own center.
pub const HITBOX_RAGE_MULTIPLIER: f32 = 1.5;
pub const CHARGE_SPEED: f32 = 18.5;
pub const PRYING_SPEED: f32 = DOCILE_SPEED;

/// SCP-096's prefab data: subroutine sync indices and serialized settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Scp096Params {
    pub state: u8,
    pub audio: u8,
    pub targets: u8,
    pub attack: u8,
    pub charge: u8,
    pub rage: u8,
    pub prygate: u8,
    pub rage_cycle: u8,
    pub try_not_to_cry: u8,
    /// `Scp096AttackAbility._sphereHitboxRadius` / `_sphereHitboxOffset`.
    pub sphere_radius: f32,
    pub sphere_offset: f32,
    /// `Scp096ChargeAbility._detectionOffset` / `_detectionExtents`.
    pub charge_offset: Vec3,
    pub charge_extents: Vec3,
    /// `Scp096TryNotToCryAbility` tolerances.
    pub server_dot_tolerance: f32,
    pub server_dis_tolerance: f32,
    pub max_vertical_angle: f32,
    pub max_distance: f32,
    pub min_width: f32,
    pub side_offset: f32,
    pub ground_level_max_diff: f32,
    /// `Scp096CharacterModel.Head` in the model root's space.
    pub head_point: Vec3,
    /// The model root's local position under the player.
    pub model_local_position: Vec3,
    pub radius: f32,
    pub height: f32,
    /// `_jumpSpeedRage`.
    pub jump_speed_rage: f32,
    /// `Scp096AudioPlayer._rageStatesAudioClips`: `MaxDistance` by rage state.
    pub audio_distances: [f32; 4],
}

impl Scp096Params {
    pub fn from_roles(roles: &[HumanRoleData]) -> Option<Self> {
        let data = base_role(roles, i32::from(role::SCP_096))?;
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
        let vec3 = |v: &serde_json::Value| -> Option<Vec3> {
            Some([float(&v["x"])?, float(&v["y"])?, float(&v["z"])?])
        };
        let attack = fields(".Scp096AttackAbility")?;
        let charge = fields(".Scp096ChargeAbility")?;
        let cry = fields(".Scp096TryNotToCryAbility")?;
        let movement = data.movement.as_ref()?;
        let model = movement.model.as_ref()?;
        Some(Self {
            state: index(".Scp096StateController")?,
            audio: index(".Scp096AudioPlayer")?,
            targets: index(".Scp096TargetsTracker")?,
            attack: index(".Scp096AttackAbility")?,
            charge: index(".Scp096ChargeAbility")?,
            rage: index(".Scp096RageManager")?,
            prygate: index(".Scp096PrygateAbility")?,
            rage_cycle: index(".Scp096RageCycleAbility")?,
            try_not_to_cry: index(".Scp096TryNotToCryAbility")?,
            sphere_radius: float(&attack["_sphereHitboxRadius"])?,
            sphere_offset: float(&attack["_sphereHitboxOffset"])?,
            charge_offset: vec3(&charge["_detectionOffset"])?,
            charge_extents: vec3(&charge["_detectionExtents"])?,
            server_dot_tolerance: float(&cry["_serverDotTolerance"])?,
            server_dis_tolerance: float(&cry["_serverDisTolerance"])?,
            // Client-only (`isLocalPlayer` branch of `ValidateWall`); a missing key
            // must not disable the whole role server-side.
            max_vertical_angle: float(&cry["_maxVerticalAngle"]).unwrap_or(40.0),
            max_distance: float(&cry["_maxDistance"])?,
            min_width: float(&cry["_minWidth"])?,
            side_offset: float(&cry["_sideOffset"])?,
            ground_level_max_diff: float(&cry["_groundLevelMaxDiff"])?,
            head_point: data.head_point?,
            model_local_position: model.local_position,
            radius: movement.radius,
            height: movement.height,
            jump_speed_rage: movement.jump_speed_rage?,
            // Data without them leaves SCP-096 with the range of everybody else.
            audio_distances: std::array::from_fn(|state| {
                fields(".Scp096AudioPlayer")
                    .and_then(|audio| audio.get("_rageStatesAudioClips")?.as_array())
                    .and_then(|clips| {
                        clips
                            .iter()
                            .find(|clip| clip["State"].as_u64() == Some(state as u64))
                    })
                    .and_then(|clip| float(&clip["MaxDistance"]))
                    .unwrap_or(0.0)
            }),
        })
    }
}

/// The collision world with the masks SCP-096's abilities query.
#[derive(Clone, Copy)]
pub struct Collisions<'a> {
    pub world: &'a sl_physics::PhysicsWorld,
    /// `Scp096HitHandler.SolidObjectMask` (`Default`, `Door`, `Glass`).
    solid: u32,
    window_blockers: u32,
    /// `Scp096TryNotToCryAbility.Mask` (`Door`, `Glass`, `Default`).
    cry: u32,
    vision: Vision<'a>,
}

impl<'a> Collisions<'a> {
    pub fn new(world: &'a sl_physics::PhysicsWorld) -> Self {
        let l = &world.layers();
        Self {
            world,
            solid: l.mask(&["Default", "Door", "Glass"]),
            window_blockers: l.mask(&["Default", "Door"]),
            cry: l.mask(&["Door", "Glass", "Default"]),
            vision: Vision::scp(world),
        }
    }
}

/// What SCP-096's checks run against.
#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub waypoints: &'a Waypoints,
    pub collisions: Option<Collisions<'a>>,
    pub now: f64,
}

/// SCP-096 itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Me {
    pub position: Vec3,
    pub camera: Camera,
    pub x_screen_edge: f32,
    pub grounded: bool,
    pub recent: crate::geometry::Bounds,
}

impl Me {
    /// `Scp096CharacterModel.Head.position`: the model root under the player, turned by the
    /// hub's yaw, plus the head point.
    pub fn head_position(&self, p: &Scp096Params) -> Vec3 {
        let yaw_rot = crate::geometry::yaw_rotation(self.camera.yaw);
        let root = add(self.position, rotate(yaw_rot, p.model_local_position));
        add(root, rotate(yaw_rot, p.head_point))
    }
}

/// Another player as SCP-096's abilities see it.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub conn: ConnectionId,
    pub player_id: i32,
    pub team: i32,
    pub fpc: bool,
    pub spawn_protected: bool,
    pub position: Vec3,
    pub camera: Camera,
    pub x_screen_edge: f32,
    /// World `CenterOfMass` of each of this player's hitbox colliders the attack volume
    /// overlaps (session-computed; empty when it overlaps none). SCP-096's hit handler
    /// linecasts to each collider's own center, like `Scp096HitHandler.ProcessHits`.
    pub hit_centers: Vec<Vec3>,
    /// `Scp244Utils.CheckVisibility` blocks the face check (dense fog on the segment).
    pub fog_blocked: bool,
    /// `VisionInformation.CheckIsInDarkness`: 096's head is in a darkened room and the
    /// viewer has neither a light-emitting held item nor NightVision.
    pub darkness_blocked: bool,
}

/// A destructible the attack found (a window or a damageable door).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Destructible {
    pub net_id: u32,
    pub center: Vec3,
    pub is_window: bool,
}

/// The `PryableDoor` a `Scp096PrygateAbility` command referred to, after server-side validation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gate {
    pub net_id: u32,
    pub component: u8,
    /// `DoorVariant.transform.position`.
    pub position: Vec3,
    /// `NetworkTargetState`.
    pub target_state: bool,
    /// `BasicDoor.GetExactState()` at command time.
    pub exact_state: f32,
    /// `PryableDoor.PryPositions` count (0: pried, but no PryingGate state).
    pub pry_positions: usize,
}

/// What the session does for SCP-096.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Rpc {
        index: u8,
        payload: Vec<u8>,
        to: Recipients,
    },
    /// `DealDamage(Scp096DamageHandler)`; `concussion` is the Concussed duration.
    Damage {
        target: ConnectionId,
        damage: f32,
        attack_type: u8,
        concussion: f32,
    },
    DamageDestructible {
        net_id: u32,
        damage: f32,
        is_window: bool,
    },
    /// Serialize only after DealDamage has supplied the actual hit result.
    FinishSlap,
    /// `Hitmarker.SendHitmarkerDirectly(owner, 1)`.
    Hitmarker,
    /// `PryableDoor.TryPryGate` for the validated door reference.
    PryGate { gate: Gate },
    /// The hume shield is blocked while enraged (`Scp096RageManager`).
    BlockShield(bool),
}

/// Pooled carryover of a dropped SCP-096 state (see [`Scp096::pool_state`]).
pub type PoolState = (AbilityCooldown, AbilityCooldown, AbilityCooldown, bool);

/// The server-side state of one SCP-096.
#[derive(Clone, Debug)]
pub struct Scp096 {
    pub rage: u8,
    pub ability: u8,
    /// `Scp096TargetsTracker.Targets`.
    pub targets: HashSet<ConnectionId>,
    targets_dirty: bool,
    post_rage_cooldown: AbilityCooldown,
    /// `Scp096RageManager`.
    enraged_time_left: f32,
    total_rage_time: f32,
    /// `Scp096RageCycleAbility._activationTime` / `_timeToChangeState`.
    activation: AbilityCooldown,
    time_to_change_state: f32,
    /// `Scp096AttackAbility`.
    attack_cooldown: AbilityCooldown,
    left_attack: bool,
    hit_result: u8,
    /// `Scp096ChargeAbility`.
    charge_cooldown: AbilityCooldown,
    charge_duration: AbilityCooldown,
    charge_hit: HashSet<u32>,
    charge_players: HashSet<ConnectionId>,
    /// `Scp096PrygateAbility._syncDoor` and its 2 s movement-module duration.
    pry_gate: Option<Gate>,
    pry_duration: AbilityCooldown,
    /// `Scp096HitHandler._hitNetIDs` for the gate-kill sphere (players hit this pry).
    pry_hit: HashSet<ConnectionId>,
    /// Scp096TryNotToCryAbility._syncPoint and _syncRot stay relative to the waypoint.
    cry_pose: Option<(RelativePosition, [f32; 4])>,
}

impl Scp096 {
    /// `SpawnObject` / `ResetObject`.
    pub fn spawn() -> Self {
        Self {
            rage: rage_state::DOCILE,
            ability: ability_state::NONE,
            targets: HashSet::new(),
            targets_dirty: false,
            post_rage_cooldown: AbilityCooldown::default(),
            enraged_time_left: 0.0,
            total_rage_time: 0.0,
            activation: AbilityCooldown::default(),
            time_to_change_state: 0.0,
            attack_cooldown: AbilityCooldown::default(),
            left_attack: false,
            hit_result: hit_result::NONE,
            // A fresh `AbilityCooldown` is (0, 0); `Clear()` (the Rust default) is
            // (next=1), which the first charge RPC must not write. Pooled reuse in
            // vanilla would carry the previous life's pair; not replicated here.
            charge_cooldown: AbilityCooldown {
                initial_time: 0.0,
                next_use: 0.0,
            },
            charge_duration: AbilityCooldown::default(),
            charge_hit: HashSet::new(),
            charge_players: HashSet::new(),
            pry_gate: None,
            pry_duration: AbilityCooldown::default(),
            pry_hit: HashSet::new(),
            cry_pose: None,
        }
    }

    /// `Scp096StateController.RageState`.
    pub fn rage(&self) -> u8 {
        self.rage
    }

    /// `Scp096StateController.AbilityState`.
    pub fn ability(&self) -> u8 {
        self.ability
    }

    /// `Scp096RageState`'s name (`EnumUtils<Scp096RageState>`).
    pub fn rage_name(&self) -> &'static str {
        match self.rage {
            rage_state::DISTRESSED => "Distressed",
            rage_state::ENRAGED => "Enraged",
            rage_state::CALMING => "Calming",
            _ => "Docile",
        }
    }

    /// `Scp096AbilityState`'s name (`EnumUtils<Scp096AbilityState>`).
    pub fn ability_name(&self) -> &'static str {
        match self.ability {
            ability_state::TRYING_NOT_TO_CRY => "TryingNotToCry",
            ability_state::ATTACKING => "Attacking",
            ability_state::CHARGING => "Charging",
            ability_state::PRYING_GATE => "PryingGate",
            _ => "None",
        }
    }

    pub fn is_enraged(&self) -> bool {
        self.rage == rage_state::ENRAGED
    }

    pub fn is_charging(&self) -> bool {
        self.ability == ability_state::CHARGING
    }

    pub fn is_trying_not_to_cry(&self) -> bool {
        self.ability == ability_state::TRYING_NOT_TO_CRY
    }

    /// The original waypoint-relative wall pose, revalidated while the ability
    /// is active with the same owner backtracker used for its initial command.
    pub(crate) fn active_cry_claim(&self) -> Option<RelativePosition> {
        self.cry_pose
            .filter(|_| self.is_trying_not_to_cry())
            .map(|(point, _)| point)
    }

    /// The gate whose kill sphere runs each frame while prying (`Scp096PrygateAbility._syncDoor`).
    pub fn pry_gate(&self) -> Option<Gate> {
        if self.ability == ability_state::PRYING_GATE {
            self.pry_gate
        } else {
            None
        }
    }

    /// `Scp096MovementModule.SetTargetGate` / `Scp096PrygateAbility.ServerSendRpc`: the door was
    /// accepted by `TryPryGate`, so enter the pry state and tell every client which gate to use.
    pub fn confirm_pry_gate(
        &mut self,
        p: &Scp096Params,
        gate: Gate,
        now: f64,
        out: &mut Vec<Action>,
    ) {
        if self.ability == ability_state::PRYING_GATE {
            return;
        }
        self.pry_hit.clear();
        // Vanilla wire order: the pry-gate RPC, then the ability-state RPC from
        // `SetTargetGate` (the door's own RpcPryGate already went out inside
        // `TryPryGate`, before both).
        out.push(self.pry_rpc(p, gate));
        if gate.pry_positions == 0 {
            // `SetTargetGate` returns before `SetAbilityState` when the door has
            // no pry positions: the door is pried and clients got the pry RPC,
            // but no PryingGate state (and no kill sphere) follows.
            return;
        }
        self.pry_gate = Some(gate);
        self.pry_duration.trigger(PRY_GATE_DURATION, now);
        self.set_ability(p, ability_state::PRYING_GATE, out);
    }

    /// `Scp096MovementModule.UpdateSpeedAndOverrides`.
    pub fn speed(&self) -> f32 {
        match self.ability {
            ability_state::CHARGING => CHARGE_SPEED,
            ability_state::PRYING_GATE => PRYING_SPEED,
            _ => match self.rage {
                rage_state::DISTRESSED | rage_state::CALMING => SLOWED_SPEED,
                rage_state::ENRAGED => RAGE_SPEED,
                _ => DOCILE_SPEED,
            },
        }
    }

    /// Pooled carryover captured when this state is dropped: the charge cooldown
    /// pair, the post-rage cooldown and the slap side. Vanilla pool reuse never
    /// clears them (`Scp096ChargeAbility` has no cooldown reset,
    /// `Scp096TargetsTracker.ResetObject` keeps `PostRageCooldown`,
    /// `Scp096AttackAbility.ResetObject` keeps `LeftAttack`).
    pub fn pool_state(&self) -> PoolState {
        (
            self.charge_cooldown,
            self.charge_duration,
            self.post_rage_cooldown,
            self.left_attack,
        )
    }

    pub fn restore_pool_state(&mut self, state: PoolState) {
        (
            self.charge_cooldown,
            self.charge_duration,
            self.post_rage_cooldown,
            self.left_attack,
        ) = state;
    }

    /// Whether to hold the server motor. Only TryNotToCry registers a server-side
    /// movement lock (`Scp096TryNotToCryAbility.SpawnObject`); the pry/charging locks
    /// in `Scp096MovementModule` are local-player-only, and the dedicated server
    /// motor follows the received pose (the pry curve at `PRYING_SPEED`).
    pub fn movement_locked(&self) -> bool {
        self.ability == ability_state::TRYING_NOT_TO_CRY
    }

    /// The current ability state byte.
    pub fn ability_state(&self) -> u8 {
        self.ability
    }

    fn rpc(&self, index: u8, payload: Vec<u8>) -> Action {
        Action::Rpc {
            index,
            payload,
            to: Recipients::All,
        }
    }

    /// `Scp096StateController.ServerWriteRpc`.
    fn state_rpc(&self, p: &Scp096Params) -> Action {
        self.rpc(p.state, self.state_payload())
    }

    pub(crate) fn state_payload(&self) -> Vec<u8> {
        vec![self.rage, self.ability]
    }

    /// `Scp096PrygateAbility.ServerWriteRpc`: a `WriteNetworkBehaviour` door reference.
    fn pry_rpc(&self, p: &Scp096Params, gate: Gate) -> Action {
        let mut w = NetworkWriter::new();
        w.write_u32(gate.net_id).write_u8(gate.component);
        self.rpc(p.prygate, w.into_bytes())
    }

    fn set_rage(&mut self, p: &Scp096Params, state: u8, now: f64, out: &mut Vec<Action>) {
        if self.rage == state {
            return;
        }
        self.rage = state;
        // Scp096RageCycleAbility.OnRageUpdate.
        match state {
            rage_state::CALMING => self.time_to_change_state = CALMING_TIME,
            rage_state::DISTRESSED => self.time_to_change_state = ENRAGING_TIME,
            _ => {}
        }
        // Scp096RageManager.OnRageUpdate.
        match state {
            rage_state::ENRAGED => out.push(Action::BlockShield(true)),
            rage_state::CALMING => {
                self.total_rage_time = 0.0;
                out.push(Action::BlockShield(false));
            }
            _ => out.push(Action::BlockShield(false)),
        }
        // Scp096TargetsTracker.OnRageUpdate: calming clears the targets and starts the cooldown.
        if state == rage_state::CALMING {
            self.post_rage_cooldown.trigger(POST_RAGE_COOLDOWN, now);
            self.targets.clear();
            self.targets_dirty = true;
        }
        out.push(self.state_rpc(p));
    }

    fn set_ability(&mut self, p: &Scp096Params, state: u8, out: &mut Vec<Action>) {
        if self.ability == state {
            return;
        }
        if state != ability_state::TRYING_NOT_TO_CRY {
            self.cry_pose = None;
        }
        self.ability = state;
        out.push(self.state_rpc(p));
    }

    /// `Scp096HitHandler.ProcessHits` line of sight: clear when any overlapped hitbox
    /// collider's own `CenterOfMass` is visible from the camera (a blocked collider
    /// does not consume the player; the next collider is tried).
    fn los_clear(ctx: &Context, from: Vec3, centers: &[Vec3]) -> bool {
        ctx.collisions
            .is_none_or(|c| centers.iter().any(|p| !c.world.linecast(from, *p, c.solid)))
    }

    /// `Scp096TargetsTracker.IsObservedBy`: the viewer's camera sees the face point, and the
    /// face is toward the viewer (the inner angle dot).
    fn is_observed_by(&self, p: &Scp096Params, ctx: &Context, me: &Me, viewer: &Target) -> bool {
        if viewer.spawn_protected || viewer.fog_blocked || viewer.darkness_blocked {
            return false;
        }
        let head = me.head_position(p);
        let to_viewer = normalized(sub(viewer.camera.position, head));
        if dot(to_viewer, me.camera.forward()) < VISION_INNER_ANGLE {
            return false;
        }
        if self.ability == ability_state::CHARGING {
            return false;
        }
        let vision = ctx.collisions.map(|c| c.vision);
        is_looking(
            &viewer.camera,
            viewer.position,
            viewer.x_screen_edge,
            head,
            HEAD_SIZE,
            VISION_TRIGGER_DISTANCE,
            true,
            vision,
        )
    }

    /// `Scp096TargetsTracker.AddTarget`.
    fn add_target(
        &mut self,
        p: &Scp096Params,
        ctx: &Context,
        conn: ConnectionId,
        out: &mut Vec<Action>,
    ) {
        if self.targets.insert(conn) {
            self.targets_dirty = true;
            // Scp096RageManager.OnTargetAdded: +3 s per extra target.
            self.increase_duration(p, TIME_PER_EXTRA_TARGET, out);
            // Scp096RageCycleAbility.AddTarget: enable the input.
            self.try_enable_input(p, ctx, out);
        }
    }

    fn remove_target(&mut self, conn: ConnectionId) {
        if self.targets.remove(&conn) {
            self.targets_dirty = true;
        }
    }

    /// `Scp096RageManager.ServerIncreaseDuration`.
    fn increase_duration(&mut self, p: &Scp096Params, added: f32, out: &mut Vec<Action>) {
        let added = added.min(MAX_RAGE_TIME - self.total_rage_time);
        // ServerIncreaseDuration also syncs the initial timer and capped additions.
        self.total_rage_time += added;
        self.enraged_time_left += added;
        out.push(self.rage_rpc(p));
    }

    fn rage_rpc(&self, p: &Scp096Params) -> Action {
        let mut w = NetworkWriter::new();
        w.write_f32(self.enraged_time_left);
        self.rpc(p.rage, w.into_bytes())
    }

    /// `Scp096RageManager.ServerEnrage`.
    fn enrage(&mut self, p: &Scp096Params, ctx: &Context, out: &mut Vec<Action>) {
        self.enraged_time_left = MINIMUM_ENRAGE_TIME;
        self.total_rage_time = MINIMUM_ENRAGE_TIME;
        self.set_rage(p, rage_state::DISTRESSED, ctx.now, out);
        let extra = (self.targets.len() as f32 - 3.0).max(0.0);
        self.increase_duration(p, extra, out);
        let _ = ctx;
    }

    /// `Scp096RageManager.ServerEndEnrage`. With `clear_time`, the vanilla
    /// `EnragedTimeLeft = 0` assignment re-enters this method through the setter
    /// (sending the state change and one rage RPC), then the outer call sends the
    /// rage RPC a second time; the timeout path (`clear_time = false`) sends one.
    fn end_enrage(&mut self, p: &Scp096Params, clear_time: bool, now: f64, out: &mut Vec<Action>) {
        if clear_time {
            self.enraged_time_left = 0.0;
            self.set_rage(p, rage_state::CALMING, now, out);
            out.push(self.rage_rpc(p));
        }
        self.set_rage(p, rage_state::CALMING, now, out);
        out.push(self.rage_rpc(p));
    }

    /// `AbilityCooldownReset` for SCP-096: `Scp096ChargeAbility.Cooldown.Clear()`.
    pub fn clear_charge_cooldown(&mut self, now: f64) {
        self.charge_cooldown.clear_remaining(now);
    }

    /// `AbilityCooldownReset.CanBeGranted` for SCP-096: the charge cooldown still running.
    pub fn charge_on_cooldown(&self, now: f64) -> bool {
        !self.charge_cooldown.is_ready(now)
    }

    /// `AbilityCooldownReset` for SCP-096: clear the charge cooldown and send its
    /// confirmation (`ServerWriteRpc` payload, as in `UpdateCooldown`).
    pub fn charge_cooldown_reset_actions(&mut self, p: &Scp096Params, now: f64) -> Vec<Action> {
        self.clear_charge_cooldown(now);
        vec![self.charge_rpc(p)]
    }

    /// `Scp096RageCycleAbility.ServerTryEnableInput`.
    pub fn server_try_enable_input(
        &mut self,
        p: &Scp096Params,
        duration: f64,
        now: f64,
    ) -> Vec<Action> {
        let mut out = Vec::new();
        self.try_enable_input_for(p, duration, now, &mut out);
        out
    }

    fn try_enable_input(&mut self, p: &Scp096Params, ctx: &Context, out: &mut Vec<Action>) {
        self.try_enable_input_for(p, ACTIVATION_DURATION, ctx.now, out);
    }

    fn try_enable_input_for(
        &mut self,
        p: &Scp096Params,
        duration: f64,
        now: f64,
        out: &mut Vec<Action>,
    ) {
        self.activation.trigger(duration, now);
        let mut w = NetworkWriter::new();
        self.activation.write(&mut w);
        out.push(self.rpc(p.rage_cycle, w.into_bytes()));
    }

    /// `Scp096TargetsTracker.ServerCheckTargets` + `Scp096RageCycleAbility.UpdateServerside`.
    fn update_targets(
        &mut self,
        p: &Scp096Params,
        ctx: &Context,
        me: &Me,
        viewers: &[Target],
        out: &mut Vec<Action>,
    ) {
        let now = ctx.now;
        // ServerCheckTargets defers even the empty list until the cooldown expires.
        let tracking = self.rage != rage_state::CALMING && self.post_rage_cooldown.is_ready(now);
        if tracking {
            for v in viewers {
                // `Scp096TargetsTracker.UpdateTarget` gates only on team;
                // `GetObservationStatus` requires FPC of 096 itself, not the viewer.
                if !is_enemy_of_scps(v.team) {
                    self.remove_target(v.conn);
                } else if self.ability != ability_state::CHARGING
                    && self.is_observed_by(p, ctx, me, v)
                {
                    self.add_target(p, ctx, v.conn, out);
                }
            }
        }
        // RageCycleAbility.UpdateServerside: while docile, a target still looking enables input.
        if self.rage == rage_state::DOCILE {
            for v in viewers {
                if self.targets.contains(&v.conn) && self.is_observed_by(p, ctx, me, v) {
                    self.try_enable_input(p, ctx, out);
                }
            }
            if self.activation.is_ready(now) && !self.targets.is_empty() {
                self.targets.clear();
                self.targets_dirty = true;
                let mut w = NetworkWriter::new();
                self.activation.write(&mut w);
                out.push(self.rpc(p.rage_cycle, w.into_bytes()));
            }
        }
        if tracking && self.targets_dirty {
            self.targets_dirty = false;
            out.push(self.targets_rpc(p, viewers));
        }
    }

    /// `Scp096TargetsTracker.ServerWriteRpc`: the target player ids.
    fn targets_rpc(&self, p: &Scp096Params, viewers: &[Target]) -> Action {
        let mut w = NetworkWriter::new();
        let mut ids: Vec<i32> = self
            .targets
            .iter()
            .filter_map(|c| viewers.iter().find(|v| v.conn == *c).map(|v| v.player_id))
            .collect();
        ids.sort_unstable();
        for id in ids {
            crate::fpc::write_player_id(&mut w, id);
        }
        self.rpc(p.targets, w.into_bytes())
    }

    /// `Scp096AttackAbility.ServerProcessCmd`.
    #[allow(clippy::too_many_arguments)]
    fn on_attack(
        &mut self,
        p: &Scp096Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        viewers: &[Target],
        destructibles: &[Destructible],
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let now = ctx.now;
        if now < self.attack_cooldown.next_use - ATTACK_TOLERANCE
            || self.rage != rage_state::ENRAGED
            || self.ability != ability_state::NONE
        {
            return Ok(());
        }
        let position = RelativePosition::read(r)?;
        crate::geometry::read_claim_rotation(r)?;
        // Victim claims were already applied to the session's hitbox centers.
        let mut _claims: Vec<(i32, Vec3)> = Vec::new();
        while r.remaining() > 0 {
            let id = read_player_id(r)?;
            let rel = RelativePosition::read(r)?;
            _claims.push((id, ctx.waypoints.world(&rel)));
        }
        let claimed = ctx.waypoints.world(&position);
        let owner_position = me.recent.closest_point(claimed);

        let camera = add(
            owner_position,
            [0.0, me.camera.position[1] - me.position[1], 0.0],
        );

        // ServerAttack.
        self.left_attack = !self.left_attack;
        self.set_ability(p, ability_state::ATTACKING, out);
        self.hit_result = hit_result::NONE;
        let attack_type = if self.left_attack {
            scp096_attack::SLAP_LEFT
        } else {
            scp096_attack::SLAP_RIGHT
        };
        // Scp096HitHandler.ProcessHits: doors first, then windows and players with the LoS.
        let mut hit_ids: HashSet<u32> = HashSet::new();
        for d in destructibles {
            if !d.is_window {
                if hit_ids.insert(d.net_id) {
                    out.push(Action::DamageDestructible {
                        net_id: d.net_id,
                        damage: DOOR_DAMAGE,
                        is_window: false,
                    });
                }
                continue;
            }
            let blocked = ctx
                .collisions
                .is_some_and(|c| c.world.linecast(camera, d.center, c.window_blockers));
            if blocked || !hit_ids.insert(d.net_id) {
                continue;
            }
            out.push(Action::DamageDestructible {
                net_id: d.net_id,
                damage: WINDOW_DAMAGE,
                is_window: true,
            });
        }
        for v in viewers {
            if !v.fpc || !is_enemy_of_scps(v.team) || v.hit_centers.is_empty() {
                continue;
            }
            // The session backtracked this victim's hitboxes to its claimed pose.
            if !Self::los_clear(ctx, camera, &v.hit_centers) {
                continue;
            }
            // Only targets take the slap damage (humanNontargetDamage is 0).
            if !self.targets.contains(&v.conn) {
                continue;
            }
            out.push(Action::Damage {
                target: v.conn,
                damage: HUMAN_DAMAGE,
                attack_type,
                concussion: CONCUSSION_DURATION,
            });
        }
        // TolerantAbilityCooldown.Trigger.
        if self.attack_cooldown.is_ready(now) {
            self.attack_cooldown.trigger(ATTACK_COOLDOWN, now);
        } else {
            self.attack_cooldown.next_use += ATTACK_COOLDOWN;
        }
        out.push(Action::FinishSlap);
        Ok(())
    }

    pub(crate) fn attack_rpc(&self, p: &Scp096Params) -> Action {
        let mut w = NetworkWriter::new();
        let mut b = self.hit_result;
        if self.left_attack {
            b |= LEFT_ATTACK_SYNC_CODE;
        }
        w.write_u8(b);
        self.rpc(p.attack, w.into_bytes())
    }

    pub(crate) fn record_hit(&mut self, result: u8) {
        self.hit_result |= result;
    }

    pub(crate) fn hit_result(&self) -> u8 {
        self.hit_result
    }

    /// Same stock eligibility is used by the command and its opt-in trace.
    pub(crate) fn charge_refusal(&self, now: f64) -> Option<&'static str> {
        if self.rage != rage_state::ENRAGED {
            Some("not-enraged")
        } else if self.ability != ability_state::NONE {
            Some("ability-in-progress")
        } else if !self.charge_cooldown.is_ready(now) {
            Some("cooldown")
        } else {
            None
        }
    }

    /// `Scp096ChargeAbility.ServerProcessCmd`.
    fn on_charge(&mut self, p: &Scp096Params, ctx: &Context, out: &mut Vec<Action>) {
        if self.charge_refusal(ctx.now).is_some() {
            return;
        }
        self.charge_hit.clear();
        self.charge_players.clear();
        self.charge_duration.trigger(CHARGE_DURATION, ctx.now);
        self.set_ability(p, ability_state::CHARGING, out);
        out.push(self.charge_rpc(p));
    }

    fn charge_rpc(&self, p: &Scp096Params) -> Action {
        let mut w = NetworkWriter::new();
        self.charge_cooldown.write(&mut w);
        self.charge_duration.write(&mut w);
        self.rpc(p.charge, w.into_bytes())
    }

    /// `Scp096PrygateAbility.ServerProcessCmd`. The session resolves the door reference to a
    /// `Gate` snapshot; the door's own `TryPryGate` checks happen after this returns `PryGate`.
    fn on_pry_gate(
        &mut self,
        gate: Option<Gate>,
        r: &mut NetworkReader,
        me: &Me,
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        if self.rage != rage_state::ENRAGED || self.ability == ability_state::PRYING_GATE {
            return Ok(());
        }
        // Mirror's `ReadNetworkBehaviour<T>` writes zero alone for a null reference.
        let net_id = r.read_u32()?;
        if net_id == 0 {
            return Ok(());
        }
        let component = r.read_u8()?;
        if r.remaining() != 0 {
            return Err(ReadError::InvalidData("trailing bytes in pry gate command"));
        }
        let Some(gate) = gate else {
            return Ok(());
        };
        if gate.net_id != net_id || gate.component != component {
            return Ok(());
        }
        if gate.target_state || gate.exact_state > 0.0 {
            return Ok(());
        }
        if sqr_distance(me.position, gate.position) > PRY_DOOR_MAX_DISTANCE_SQR {
            return Ok(());
        }
        out.push(Action::PryGate { gate });
        Ok(())
    }

    /// `Scp096PrygateAbility.Update`: the 0.2 m sphere at the gate, `door.transform.position +
    /// Vector3.up * 1.5`. Its hit handler has 200 damage for both target and non-target humans.
    fn update_pry_gate(
        &mut self,
        ctx: &Context,
        me: &Me,
        viewers: &[Target],
        out: &mut Vec<Action>,
    ) {
        if self.pry_gate().is_none() {
            return;
        }
        // The session precomputes `Target::hit_centers` at the gate sphere above.
        self.hit_result = hit_result::NONE;
        let mut hit_any = false;
        for v in viewers {
            if !v.fpc
                || !is_enemy_of_scps(v.team)
                || v.hit_centers.is_empty()
                || self.pry_hit.contains(&v.conn)
            {
                continue;
            }
            if !Self::los_clear(ctx, me.camera.position, &v.hit_centers) {
                continue;
            }
            self.pry_hit.insert(v.conn);
            out.push(Action::Damage {
                target: v.conn,
                damage: PRY_DOOR_KILL_DAMAGE,
                attack_type: scp096_attack::GATE_KILL,
                concussion: 0.0,
            });
            hit_any = true;
        }
        if hit_any {
            out.push(Action::Hitmarker);
        }
    }

    /// `Scp096ChargeAbility.UpdateServer`: the box damage each frame while charging.
    fn update_charge(
        &mut self,
        p: &Scp096Params,
        ctx: &Context,
        me: &Me,
        viewers: &[Target],
        destructibles: &[Destructible],
        out: &mut Vec<Action>,
    ) {
        let now = ctx.now;
        if self.charge_duration.is_ready(now) || self.rage != rage_state::ENRAGED {
            self.set_ability(p, ability_state::NONE, out);
            self.charge_cooldown.trigger(CHARGE_COOLDOWN, now);
            out.push(self.charge_rpc(p));
            return;
        }
        // Session has already tested each collider against the oriented box.
        self.hit_result = hit_result::NONE;
        let mut hit_any = false;
        for d in destructibles {
            if !d.is_window {
                if self.charge_hit.insert(d.net_id) {
                    out.push(Action::DamageDestructible {
                        net_id: d.net_id,
                        damage: CHARGE_DAMAGE_OBJECTS,
                        is_window: false,
                    });
                    hit_any = true;
                }
                continue;
            }
            let blocked = ctx.collisions.is_some_and(|c| {
                c.world
                    .linecast(me.camera.position, d.center, c.window_blockers)
            });
            if blocked || !self.charge_hit.insert(d.net_id) {
                continue;
            }
            out.push(Action::DamageDestructible {
                net_id: d.net_id,
                damage: CHARGE_DAMAGE_OBJECTS,
                is_window: true,
            });
            hit_any = true;
        }
        for v in viewers {
            if !v.fpc || !is_enemy_of_scps(v.team) || v.hit_centers.is_empty() {
                continue;
            }
            if !Self::los_clear(ctx, me.camera.position, &v.hit_centers)
                || !self.charge_players.insert(v.conn)
            {
                continue;
            }
            let is_target = self.targets.contains(&v.conn);
            out.push(Action::Damage {
                target: v.conn,
                damage: if is_target {
                    CHARGE_DAMAGE_TARGET
                } else {
                    CHARGE_DAMAGE_NON_TARGET
                },
                attack_type: scp096_attack::CHARGE,
                concussion: if is_target {
                    CHARGE_CONCUSSION_TARGET
                } else {
                    CHARGE_CONCUSSION_NON_TARGET
                },
            });
            hit_any = true;
        }
        if hit_any {
            out.push(Action::Hitmarker);
        }
    }

    /// `Scp096TryNotToCryAbility.ServerProcessCmd`.
    fn on_try_not_to_cry(
        &mut self,
        p: &Scp096Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        self.cry_pose = if r.remaining() == 0 {
            None
        } else {
            let point = RelativePosition::read(r)?;
            let rotation = crate::geometry::read_claim_rotation(r)?;
            if r.remaining() != 0 {
                return Err(ReadError::InvalidData("trailing TryNotToCry data"));
            }
            Some((point, rotation))
        };
        if self.validate_cry_pose(p, ctx, me) {
            self.set_ability(p, ability_state::TRYING_NOT_TO_CRY, out);
        } else if self.is_trying_not_to_cry() {
            self.set_ability(p, ability_state::NONE, out);
        }
        Ok(())
    }

    /// Scp096TryNotToCryAbility.ServerValidate backtracks the original claim every frame.
    fn validate_cry_pose(&self, p: &Scp096Params, ctx: &Context, me: &Me) -> bool {
        let Some((point, rotation)) = self.cry_pose else {
            return false;
        };
        if !ctx.waypoints.has(point.waypoint) {
            return false;
        }
        let rotation = ctx.waypoints.world_rotation(point.waypoint, rotation);
        let mut pose = *me;
        pose.camera.yaw = crate::geometry::yaw_of(rotation);
        pose.camera.pitch = crate::geometry::pitch_of(rotation);
        self.validate_cry_point(
            p,
            ctx,
            &pose,
            me.recent.closest_point(ctx.waypoints.world(&point)),
        )
    }

    /// `Scp096TryNotToCryAbility.ValidatePoint`: grounded, level ground and a flat wall ahead.
    fn validate_cry_point(&self, p: &Scp096Params, ctx: &Context, me: &Me, position: Vec3) -> bool {
        if self.rage != rage_state::DOCILE || !me.grounded {
            return false;
        }
        let Some(c) = ctx.collisions else {
            // Without a collision world the wall check cannot run; the original would refuse.
            return false;
        };
        let camera = add(position, [0.0, me.camera.position[1] - me.position[1], 0.0]);
        let mut forward = me.camera.forward();
        forward[1] = 0.0;
        let len = crate::geometry::length(forward);
        if len == 0.0 {
            return false;
        }
        forward = scale(forward, 1.0 / len);
        // ValidateGround: four rays around the capsule.
        let right = me.camera.right();
        let num = p.radius * 0.9;
        let points = [
            add(position, scale(forward, num)),
            add(position, scale(right, num)),
            sub(position, scale(forward, num)),
            sub(position, scale(right, num)),
        ];
        let mut min = f32::MAX;
        let mut max = 0.0f32;
        for point in points {
            let Some(hit) = c.world.raycast(point, [0.0, -1.0, 0.0], p.height, c.cry) else {
                return false;
            };
            min = min.min(hit.distance);
            max = max.max(hit.distance);
            if max - min > p.ground_level_max_diff {
                return false;
            }
        }
        // ValidateWall: a wall within maxDistance, facing the camera.
        let Some(hit) = c.world.raycast(camera, forward, p.max_distance, c.cry) else {
            return false;
        };
        if dot(forward, hit.normal) > p.server_dot_tolerance {
            return false;
        }
        // The capsule check beside the wall.
        let vector = add(camera, scale(hit.normal, p.min_width));
        let start = add(vector, [0.0, -p.side_offset, 0.0]);
        let end = add(vector, [0.0, -0.9 + p.side_offset, 0.0]);
        if capsule_overlaps(c.world, start, end, p.side_offset, c.cry) {
            return false;
        }
        // The three-height, three-direction ray grid.
        let offsets = [
            [0.0; 3], // Offsets has a final zero entry after the two rotated samples.
            rotate(crate::geometry::yaw_rotation(90.0), hit.normal),
            rotate(crate::geometry::yaw_rotation(-90.0), hit.normal),
        ];
        let heights = [0.0f32, -0.4, -0.9];
        let mut min = f32::MAX;
        let mut max = 0.0f32;
        for off in offsets {
            for h in heights {
                let origin = add(
                    add(add(camera, scale(off, p.side_offset)), hit.normal),
                    [0.0, h, 0.0],
                );
                let Some(hit2) =
                    c.world
                        .raycast(origin, scale(hit.normal, -1.0), p.max_distance, c.cry)
                else {
                    return false;
                };
                min = min.min(hit2.distance);
                max = max.max(hit2.distance);
                if max - min > p.server_dis_tolerance {
                    return false;
                }
            }
        }
        true
    }

    /// The per-frame update.
    pub fn update(
        &mut self,
        p: &Scp096Params,
        ctx: &Context,
        me: &Me,
        viewers: &[Target],
        destructibles: &[Destructible],
        dt: f32,
    ) -> Vec<Action> {
        let now = ctx.now;
        let mut out = Vec::new();
        // Scp096RageCycleAbility.UpdateServerside: the state timers.
        match self.rage {
            rage_state::DISTRESSED | rage_state::CALMING => {
                self.time_to_change_state -= dt;
                if self.time_to_change_state < 0.0 {
                    let next = if self.rage == rage_state::DISTRESSED {
                        rage_state::ENRAGED
                    } else {
                        rage_state::DOCILE
                    };
                    self.set_rage(p, next, now, &mut out);
                }
            }
            _ => {}
        }
        // Scp096RageManager.UpdateRage.
        if self.rage == rage_state::ENRAGED {
            self.enraged_time_left -= dt;
            if self.enraged_time_left <= 0.0 {
                self.enraged_time_left = 0.0;
                self.end_enrage(p, false, now, &mut out);
            }
        }
        // Scp096AttackAbility.Update: the attacking state ends with the cooldown.
        if self.ability == ability_state::ATTACKING && self.attack_cooldown.is_ready(now) {
            self.set_ability(p, ability_state::NONE, &mut out);
        }
        // Scp096TryNotToCryAbility.Update: revalidate.
        if self.ability == ability_state::TRYING_NOT_TO_CRY && !self.validate_cry_pose(p, ctx, me) {
            self.set_ability(p, ability_state::NONE, &mut out);
        }
        self.update_targets(p, ctx, me, viewers, &mut out);
        if self.ability == ability_state::CHARGING {
            self.update_charge(p, ctx, me, viewers, destructibles, &mut out);
        }
        if self.ability == ability_state::PRYING_GATE {
            // Scp096MovementModule.UpdateGatePrying: the server clears the state after 2 s.
            if now > self.pry_duration.next_use {
                self.set_ability(p, ability_state::NONE, &mut out);
            } else {
                self.update_pry_gate(ctx, me, viewers, &mut out);
            }
        }
        out
    }

    /// `Scp096TargetsTracker.AddTargetOnDamage`: an attacker becomes a target. The target list
    /// RPC is sent on the next update (the tracker's `_sendTargetsNextFrame`).
    pub fn on_damaged_by(
        &mut self,
        p: &Scp096Params,
        ctx: &Context,
        attacker: ConnectionId,
        out: &mut Vec<Action>,
    ) {
        if self.rage != rage_state::CALMING {
            self.add_target(p, ctx, attacker, out);
            // OnTargetAttacked also fires when the attacker is already tracked.
            self.try_enable_input(p, ctx, out);
        }
    }

    /// `ReferenceHub.OnPlayerRemoved`.
    pub fn on_player_removed(&mut self, conn: ConnectionId) {
        self.remove_target(conn);
    }

    /// A `SubroutineMessage` from SCP-096's owner.
    #[allow(clippy::too_many_arguments)]
    pub fn on_command(
        &mut self,
        p: &Scp096Params,
        ctx: &Context,
        index: u8,
        payload: &[u8],
        gate: Option<Gate>,
        me: &Me,
        viewers: &[Target],
        destructibles: &[Destructible],
    ) -> Result<Vec<Action>, ReadError> {
        let mut r = NetworkReader::new(payload);
        let mut out = Vec::new();
        if (index == p.rage_cycle || index == p.charge) && !payload.is_empty() {
            return Err(ReadError::InvalidData("unexpected SCP-096 command data"));
        }
        if index == p.rage_cycle {
            // CanStartCycle / CanEndCycle.
            if !self.activation.is_ready(ctx.now) && self.rage == rage_state::DOCILE {
                self.enrage(p, ctx, &mut out);
            } else if self.rage == rage_state::ENRAGED {
                self.end_enrage(p, true, ctx.now, &mut out);
            }
        } else if index == p.attack {
            self.on_attack(p, ctx, &mut r, me, viewers, destructibles, &mut out)?;
        } else if index == p.charge {
            self.on_charge(p, ctx, &mut out);
        } else if index == p.prygate {
            self.on_pry_gate(gate, &mut r, me, &mut out)?;
        } else if index == p.try_not_to_cry {
            self.on_try_not_to_cry(p, ctx, &mut r, me, &mut out)?;
        }
        Ok(out)
    }
}

/// Whether a point is inside an oriented box (`Physics.OverlapBox` with one point).
pub(crate) fn box_contains(
    center: Vec3,
    half_extents: Vec3,
    rotation: [f32; 4],
    point: Vec3,
) -> bool {
    let local = rotate(crate::geometry::conjugate(rotation), sub(point, center));
    (0..3).all(|i| local[i].abs() <= half_extents[i])
}

/// `Physics.CheckCapsule` against the collision world (a sphere sweep along the segment).
fn capsule_overlaps(
    world: &sl_physics::PhysicsWorld,
    a: Vec3,
    b: Vec3,
    radius: f32,
    mask: u32,
) -> bool {
    // Sample the segment; the original checks the exact capsule, but the segment is short.
    let steps = 8;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let p = add(a, scale(sub(b, a), t));
        if world.check_sphere(p, radius, mask) {
            return true;
        }
    }
    false
}

/// An owned in-memory enraged actor for session-level pry routing regressions.
/// Uses the existing synthetic role parameters; no extracted game data.
#[cfg(test)]
pub(crate) fn test_pry_gate_actor() -> (Scp096Params, Scp096) {
    let mut actor = Scp096::spawn();
    actor.rage = rage_state::ENRAGED;
    (tests::params(), actor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Bounds;
    use crate::scp173::x_screen_edge;

    static W: std::sync::LazyLock<Waypoints> = std::sync::LazyLock::new(Waypoints::default);

    pub(super) fn params() -> Scp096Params {
        Scp096Params {
            state: 1,
            audio: 2,
            targets: 3,
            attack: 4,
            charge: 5,
            rage: 6,
            prygate: 7,
            rage_cycle: 8,
            try_not_to_cry: 9,
            sphere_radius: 1.2,
            sphere_offset: 1.0,
            charge_offset: [0.0, 0.0, 0.5],
            charge_extents: [0.5, 0.9, 1.0],
            server_dot_tolerance: -0.2,
            server_dis_tolerance: 0.1,
            max_vertical_angle: 40.0,
            max_distance: 1.55,
            min_width: 0.4,
            side_offset: 0.36,
            ground_level_max_diff: 0.07,
            head_point: [0.0, 1.7514, 0.0948],
            model_local_position: [0.0, -0.97, 0.0],
            radius: 0.36,
            height: 1.8,
            jump_speed_rage: 7.7,
            audio_distances: [60.0, 125.0, 145.0, 90.0],
        }
    }

    fn ctx(now: f64) -> Context<'static> {
        Context {
            waypoints: &W,
            collisions: None,
            now,
        }
    }

    fn me() -> Me {
        Me {
            position: [0.0, 0.9, 0.0],
            camera: Camera {
                position: [0.0, 1.528, 0.0],
                yaw: 0.0,
                pitch: 0.0,
            },
            x_screen_edge: x_screen_edge(16.0 / 9.0),
            grounded: true,
            recent: Bounds::point([0.0, 0.9, 0.0]),
        }
    }

    fn viewer(conn: ConnectionId, position: Vec3, yaw: f32) -> Target {
        Target {
            conn,
            player_id: conn + 1,
            team: 4,
            fpc: true,
            spawn_protected: false,
            position,
            camera: Camera {
                position: add(position, [0.0, 0.628, 0.0]),
                yaw,
                pitch: 0.0,
            },
            x_screen_edge: x_screen_edge(16.0 / 9.0),
            hit_centers: Vec::new(),
            fog_blocked: false,
            darkness_blocked: false,
        }
    }

    #[test]
    fn looking_at_the_face_adds_a_target_and_enables_the_rage_input() {
        let p = params();
        let mut s = Scp096::spawn();
        // The viewer faces SCP-096's head (the head is at +z 0.0948, y 1.68 above feet).
        let v = viewer(5, [0.0, 0.9, 5.0], 180.0);
        let out = s.update(&p, &ctx(1.0), &me(), std::slice::from_ref(&v), &[], 0.1);
        assert!(s.targets.contains(&5));
        assert!(
            out.iter()
                .any(|a| matches!(a, Action::Rpc { index: 3, .. })),
            "the targets rpc"
        );
        assert!(
            out.iter()
                .any(|a| matches!(a, Action::Rpc { index: 8, .. })),
            "the rage cycle activation"
        );
    }

    #[test]
    fn face_detection_uses_the_original_angle_and_distance() {
        let p = params();
        // `VisionTriggerDistance = 50`; with fog the effective range is 25 m, so 24 m is in.
        let mut s = Scp096::spawn();
        let far = viewer(6, [0.0, 0.9, 24.0], 180.0);
        s.update(&p, &ctx(1.0), &me(), std::slice::from_ref(&far), &[], 0.1);
        assert!(s.targets.contains(&6), "within the fogged 25 m");
        let mut s = Scp096::spawn();
        let too_far = viewer(7, [0.0, 0.9, 26.0], 180.0);
        s.update(
            &p,
            &ctx(1.0),
            &me(),
            std::slice::from_ref(&too_far),
            &[],
            0.1,
        );
        assert!(!s.targets.contains(&7), "beyond the fogged 25 m");
        // `Vision096InnerAngle = 0.52`: the 14.1.3 wide cone no longer applies.
        let mut s = Scp096::spawn();
        let wide = viewer(8, [10.0, 0.9, 1.7], 261.0);
        s.update(&p, &ctx(1.0), &me(), std::slice::from_ref(&wide), &[], 0.1);
        assert!(!s.targets.contains(&8), "outside the 0.52 dot cone");
        // A viewer behind SCP-096 is not seen.
        let mut s = Scp096::spawn();
        let behind = viewer(9, [0.0, 0.9, -5.0], 0.0);
        s.update(
            &p,
            &ctx(1.0),
            &me(),
            std::slice::from_ref(&behind),
            &[],
            0.1,
        );
        assert!(!s.targets.contains(&9));
    }

    #[test]
    fn the_rage_cycle_runs_distressed_then_enraged_then_calming() {
        let p = params();
        let mut s = Scp096::spawn();
        let v = viewer(5, [0.0, 0.9, 5.0], 180.0);
        s.update(&p, &ctx(1.0), &me(), std::slice::from_ref(&v), &[], 0.1);
        // The owner presses R: enrage.
        let out = s
            .on_command(
                &p,
                &ctx(1.5),
                p.rage_cycle,
                &[],
                None,
                &me(),
                std::slice::from_ref(&v),
                &[],
            )
            .unwrap();
        assert_eq!(s.rage, rage_state::DISTRESSED);
        assert!(out.iter().any(|a| matches!(a, Action::Rpc { index: 1, payload, .. } if payload[0] == rage_state::DISTRESSED)));
        // 6.1 s later: enraged.
        let mut now = 1.5;
        for _ in 0..70 {
            now += 0.1;
            s.update(&p, &ctx(now), &me(), std::slice::from_ref(&v), &[], 0.1);
        }
        assert_eq!(s.rage, rage_state::ENRAGED);
        // The rage runs out after 20 s (+3 for the extra target beyond 3? only 1 target, so 20).
        for _ in 0..210 {
            now += 0.1;
            s.update(&p, &ctx(now), &me(), std::slice::from_ref(&v), &[], 0.1);
        }
        assert_eq!(s.rage, rage_state::CALMING);
        // 5 s later: docile.
        for _ in 0..60 {
            now += 0.1;
            s.update(&p, &ctx(now), &me(), &[], &[], 0.1);
        }
        assert_eq!(s.rage, rage_state::DOCILE);
        assert!(s.targets.is_empty());
    }

    #[test]
    fn the_slap_damages_only_targets_while_enraged() {
        let p = params();
        let mut s = Scp096::spawn();
        s.rage = rage_state::ENRAGED;
        s.targets.insert(5);
        let mut v = viewer(5, [0.0, 0.9, 1.0], 180.0);
        v.hit_centers = vec![v.position];
        let mut payload = NetworkWriter::new();
        RelativePosition {
            waypoint: 32,
            x: 0,
            y: 0,
            z: 0,
            out_of_range: false,
        }
        .write(&mut payload);
        for c in [0.0f32, 0.0, 0.0, 1.0] {
            payload.write_f32(c);
        }
        let out = s
            .on_command(
                &p,
                &ctx(1.0),
                p.attack,
                payload.as_bytes(),
                None,
                &me(),
                std::slice::from_ref(&v),
                &[],
            )
            .unwrap();
        assert!(out.iter().any(|a| matches!(
            a,
            Action::Damage {
                target: 5,
                damage: 60.0,
                ..
            }
        )));
        assert_eq!(s.ability, ability_state::ATTACKING);
        // A non-target takes no slap damage.
        let mut s2 = Scp096::spawn();
        s2.rage = rage_state::ENRAGED;
        let out = s2
            .on_command(
                &p,
                &ctx(1.0),
                p.attack,
                payload.as_bytes(),
                None,
                &me(),
                std::slice::from_ref(&v),
                &[],
            )
            .unwrap();
        assert!(!out.iter().any(|a| matches!(a, Action::Damage { .. })));
    }

    #[test]
    fn charge_deduplicates_players_separately_from_door_ids() {
        let p = params();
        let mut s = Scp096::spawn();
        s.rage = rage_state::ENRAGED;
        s.enraged_time_left = 30.0;
        s.targets.insert(5);
        let mut players = [
            viewer(5, [0.0, 0.9, 1.0], 180.0),
            viewer(6, [0.0, 0.9, 1.0], 180.0),
        ];
        for v in &mut players {
            v.hit_centers = vec![v.position];
        }
        let objects = [Destructible {
            net_id: 5,
            center: me().position,
            is_window: false,
        }];
        s.on_command(
            &p,
            &ctx(1.0),
            p.charge,
            &[],
            None,
            &me(),
            &players,
            &objects,
        )
        .unwrap();
        let hits = s.update(&p, &ctx(1.1), &me(), &players, &objects, 0.1);
        assert!(
            hits.iter()
                .any(|a| matches!(a, Action::DamageDestructible { damage: 750.0, .. }))
        );
        assert!(hits.iter().any(|a| matches!(
            a,
            Action::Damage {
                target: 5,
                damage: 90.0,
                concussion: 10.0,
                ..
            }
        )));
        assert!(hits.iter().any(|a| matches!(
            a,
            Action::Damage {
                target: 6,
                damage: 35.0,
                concussion: 4.0,
                ..
            }
        )));
        let repeat = s.update(&p, &ctx(1.2), &me(), &players, &objects, 0.1);
        assert!(
            !repeat
                .iter()
                .any(|a| matches!(a, Action::Damage { .. } | Action::DamageDestructible { .. }))
        );
    }

    #[test]
    fn the_charge_runs_and_cools_down() {
        let p = params();
        let mut s = Scp096::spawn();
        s.rage = rage_state::ENRAGED;
        s.enraged_time_left = 30.0;
        let out = s
            .on_command(&p, &ctx(1.0), p.charge, &[], None, &me(), &[], &[])
            .unwrap();
        assert_eq!(s.ability, ability_state::CHARGING);
        assert!(
            out.iter()
                .any(|a| matches!(a, Action::Rpc { index: 5, .. }))
        );
        assert_eq!(s.speed(), CHARGE_SPEED);
        // A second charge is refused.
        assert!(
            s.on_command(&p, &ctx(1.2), p.charge, &[], None, &me(), &[], &[])
                .unwrap()
                .is_empty()
        );
        // After 1 s the charge ends and the cooldown starts (5 s from 2.1).
        let out = s.update(&p, &ctx(2.1), &me(), &[], &[], 0.1);
        assert_eq!(s.ability, ability_state::NONE);
        assert!(
            out.iter()
                .any(|a| matches!(a, Action::Rpc { index: 5, .. }))
        );
        assert!(
            s.on_command(&p, &ctx(3.0), p.charge, &[], None, &me(), &[], &[])
                .unwrap()
                .is_empty()
        );
        assert!(
            !s.on_command(&p, &ctx(7.2), p.charge, &[], None, &me(), &[], &[])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn rage_start_cap_repeat_damage_and_post_rage_boundary() {
        let p = params();
        let mut s = Scp096::spawn();
        let mut out = Vec::new();
        s.on_damaged_by(&p, &ctx(1.0), 5, &mut out);
        s.on_damaged_by(&p, &ctx(9.0), 5, &mut out);
        assert_eq!(s.activation.next_use, 19.0);
        out.clear();
        s.enrage(&p, &ctx(10.0), &mut out);
        assert!(out.iter().any(|a|matches!(a,Action::Rpc{index,payload,..} if *index==p.rage && payload==&20f32.to_le_bytes())));
        for id in 6..11 {
            s.add_target(&p, &ctx(11.0), id, &mut out);
        }
        assert_eq!(s.enraged_time_left, 30.0);
        s.end_enrage(&p, true, 12.0, &mut out);
        let early = s.update(&p, &ctx(17.99), &me(), &[], &[], 5.99);
        assert!(
            !early
                .iter()
                .any(|a| matches!(a,Action::Rpc{index,..} if *index==p.targets))
        );
        let due = s.update(&p, &ctx(18.0), &me(), &[], &[], 0.01);
        assert!(due.iter().any(
            |a| matches!(a,Action::Rpc{index,payload,..} if *index==p.targets && payload.is_empty())
        ));
    }

    #[test]
    fn damaging_scp096_adds_the_attacker_as_a_target() {
        let p = params();
        let mut s = Scp096::spawn();
        let mut out = Vec::new();
        s.on_damaged_by(&p, &ctx(1.0), 5, &mut out);
        assert!(s.targets.contains(&5));
        // While calming, no new targets.
        let mut s2 = Scp096::spawn();
        s2.rage = rage_state::CALMING;
        let mut out = Vec::new();
        s2.on_damaged_by(&p, &ctx(1.0), 5, &mut out);
        assert!(!s2.targets.contains(&5));
    }

    #[test]
    fn cry_revalidates_replaced_claim_and_rejects_bad_rotation() {
        let p = params();
        let mut s = Scp096::spawn();
        s.ability = ability_state::TRYING_NOT_TO_CRY;
        let mut w = NetworkWriter::new();
        RelativePosition::NONE.write(&mut w);
        w.write_quaternion([0.0, 0.0, 0.0, 1.0]);
        s.on_command(
            &p,
            &ctx(1.0),
            p.try_not_to_cry,
            w.as_bytes(),
            None,
            &me(),
            &[],
            &[],
        )
        .unwrap();
        assert_eq!(s.ability, ability_state::NONE);
        let mut w = NetworkWriter::new();
        RelativePosition::NONE.write(&mut w);
        w.write_quaternion([f32::NAN, 0.0, 0.0, 1.0]);
        assert!(
            s.on_command(
                &p,
                &ctx(2.0),
                p.try_not_to_cry,
                w.as_bytes(),
                None,
                &me(),
                &[],
                &[]
            )
            .is_err()
        );
        for index in [p.rage_cycle, p.charge] {
            assert!(
                s.on_command(&p, &ctx(2.0), index, &[1], None, &me(), &[], &[])
                    .is_err()
            );
        }
    }

    #[test]
    fn the_face_check_needs_the_face_toward_the_viewer() {
        let p = params();
        let s = Scp096::spawn();
        // The viewer is behind SCP-096 (the face points +z, the viewer is at -z).
        let behind = viewer(5, [0.0, 0.9, -5.0], 0.0);
        assert!(!s.is_observed_by(&p, &ctx(1.0), &me(), &behind));
        // In front, looking at the face.
        let front = viewer(5, [0.0, 0.9, 5.0], 180.0);
        assert!(s.is_observed_by(&p, &ctx(1.0), &me(), &front));
        // In front but looking away.
        let away = viewer(5, [0.0, 0.9, 5.0], 0.0);
        assert!(!s.is_observed_by(&p, &ctx(1.0), &me(), &away));
    }

    fn gate(net_id: u32, component: u8, position: Vec3) -> Gate {
        Gate {
            net_id,
            component,
            position,
            target_state: false,
            exact_state: 0.0,
            pry_positions: 1,
        }
    }

    fn gate_payload(gate: Gate) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        w.write_u32(gate.net_id).write_u8(gate.component);
        w.into_bytes()
    }

    #[test]
    fn pry_gate_without_positions_sends_the_rpc_but_never_enters_the_state() {
        // `SetTargetGate` returns early on an empty PryPositions list: the door
        // was pried and clients got the pry RPC, but no PryingGate state follows.
        let p = params();
        let mut g = gate(42, 1, [0.0, 0.0, 0.0]);
        g.pry_positions = 0;
        let mut s = Scp096::spawn();
        s.rage = rage_state::ENRAGED;
        let mut out = Vec::new();
        s.confirm_pry_gate(&p, g, 1.0, &mut out);
        assert_eq!(
            s.ability,
            ability_state::NONE,
            "no state without pry positions"
        );
        assert!(
            out.iter().any(|a| matches!(
                a,
                Action::Rpc { index: 7, payload, .. } if payload == &[42, 0, 0, 0, 1]
            )),
            "the pry RPC still goes out: {out:?}"
        );
        assert!(
            !out.iter()
                .any(|a| matches!(a, Action::Rpc { index: 1, .. })),
            "no ability-state RPC either: {out:?}"
        );
    }

    #[test]
    fn pry_gate_requires_an_enraged_closed_and_nearby_gate() {
        let p = params();
        let g = gate(42, 1, [1.0, 0.0, 0.0]);
        let payload = gate_payload(g);
        let mut s = Scp096::spawn();
        assert!(
            s.on_command(&p, &ctx(1.0), p.prygate, &payload, Some(g), &me(), &[], &[],)
                .unwrap()
                .is_empty(),
            "a docile 096 cannot pry"
        );

        s.rage = rage_state::ENRAGED;
        let out = s
            .on_command(&p, &ctx(1.1), p.prygate, &payload, Some(g), &me(), &[], &[])
            .unwrap();
        assert!(out.iter().any(|a| matches!(
            a,
            Action::PryGate { gate } if *gate == g
        )));
        assert_eq!(
            s.ability,
            ability_state::NONE,
            "the door still has to accept"
        );

        let open = Gate {
            target_state: true,
            ..g
        };
        assert!(
            s.on_command(
                &p,
                &ctx(1.2),
                p.prygate,
                &payload,
                Some(open),
                &me(),
                &[],
                &[],
            )
            .unwrap()
            .is_empty()
        );
        let moving = Gate {
            exact_state: 0.1,
            ..g
        };
        assert!(
            s.on_command(
                &p,
                &ctx(1.3),
                p.prygate,
                &payload,
                Some(moving),
                &me(),
                &[],
                &[],
            )
            .unwrap()
            .is_empty()
        );
        let far = gate(42, 1, [100.0, 0.0, 0.0]);
        assert!(
            s.on_command(
                &p,
                &ctx(1.4),
                p.prygate,
                &gate_payload(far),
                Some(far),
                &me(),
                &[],
                &[],
            )
            .unwrap()
            .is_empty()
        );

        let mut trailing = NetworkWriter::from_buffer(payload.clone());
        trailing.write_u8(0);
        let trailing = trailing.into_bytes();
        assert!(
            s.on_command(
                &p,
                &ctx(1.5),
                p.prygate,
                &trailing,
                Some(g),
                &me(),
                &[],
                &[],
            )
            .is_err(),
            "a malformed command must be refused"
        );
    }

    #[test]
    fn a_confirmed_pry_gate_hits_each_enemy_once_and_ends_after_two_seconds() {
        let p = params();
        let g = gate(42, 1, [0.0, 0.0, 0.0]);
        let mut s = Scp096::spawn();
        s.rage = rage_state::ENRAGED;
        let mut out = Vec::new();
        s.confirm_pry_gate(&p, g, 1.0, &mut out);
        assert_eq!(s.ability, ability_state::PRYING_GATE);
        assert_eq!(s.speed(), PRYING_SPEED);
        assert!(out.iter().any(|a| matches!(
            a,
            Action::Rpc { index: 7, payload, .. }
                if payload == &[42, 0, 0, 0, 1]
        )));

        let mut v = viewer(5, [0.0, 0.9, 0.0], 180.0);
        v.hit_centers = vec![v.position];
        let out = s.update(&p, &ctx(1.1), &me(), std::slice::from_ref(&v), &[], 0.1);
        assert!(out.iter().any(|a| matches!(
            a,
            Action::Damage {
                target: 5,
                damage: 200.0,
                attack_type: scp096_attack::GATE_KILL,
                concussion: 0.0,
            }
        )));
        assert!(out.iter().any(|a| matches!(a, Action::Hitmarker)));
        let out = s.update(&p, &ctx(1.2), &me(), std::slice::from_ref(&v), &[], 0.1);
        assert!(!out.iter().any(|a| matches!(a, Action::Damage { .. })));

        s.update(&p, &ctx(3.0), &me(), &[], &[], 0.1);
        assert_eq!(s.ability, ability_state::PRYING_GATE);
        let out = s.update(&p, &ctx(3.1), &me(), &[], &[], 0.1);
        assert_eq!(s.ability, ability_state::NONE);
        assert!(out.iter().any(|a| matches!(
            a,
            Action::Rpc { index: 1, payload, .. } if payload[1] == ability_state::NONE
        )));
    }
    #[test]
    fn movement_speeds_and_locks_match_the_movement_module() {
        let mut s = Scp096::spawn();
        assert_eq!((DOCILE_SPEED, RAGE_SPEED, PRYING_SPEED), (4.2, 7.5, 4.2));
        assert_eq!(s.speed(), DOCILE_SPEED);
        assert!(!s.movement_locked());
        s.rage = rage_state::DISTRESSED;
        assert_eq!(s.speed(), SLOWED_SPEED);
        s.rage = rage_state::CALMING;
        assert_eq!(s.speed(), SLOWED_SPEED);
        s.rage = rage_state::ENRAGED;
        assert_eq!(s.speed(), RAGE_SPEED);
        s.ability = ability_state::CHARGING;
        assert_eq!(s.speed(), CHARGE_SPEED);
        assert!(
            !s.movement_locked(),
            "the client forward override still drives the server motor"
        );
        s.ability = ability_state::PRYING_GATE;
        assert_eq!(s.speed(), PRYING_SPEED);
        assert!(
            !s.movement_locked(),
            "the pry lock is local-player only; the server motor follows the curve"
        );
        s.ability = ability_state::TRYING_NOT_TO_CRY;
        assert!(s.movement_locked(), "the cry ability locks movement");
        s.ability = ability_state::ATTACKING;
        s.rage = rage_state::ENRAGED;
        assert_eq!(s.speed(), RAGE_SPEED);
        assert!(!s.movement_locked(), "a slap does not lock movement");
    }

    #[test]
    fn charge_is_refused_outside_enraged() {
        let p = params();
        let mut s = Scp096::spawn();
        for rage in [
            rage_state::DOCILE,
            rage_state::DISTRESSED,
            rage_state::CALMING,
        ] {
            s.rage = rage;
            let out = s
                .on_command(&p, &ctx(1.0), p.charge, &[], None, &me(), &[], &[])
                .unwrap();
            assert_eq!(s.ability, ability_state::NONE, "rage {rage}");
            assert!(out.is_empty(), "rage {rage}: {out:?}");
        }
    }

    #[test]
    fn cry_rejects_trailing_bytes() {
        let p = params();
        let mut s = Scp096::spawn();
        let mut w = NetworkWriter::new();
        RelativePosition::NONE.write(&mut w);
        w.write_quaternion([0.0, 0.0, 0.0, 1.0]);
        w.write_u8(1);
        assert!(
            s.on_command(
                &p,
                &ctx(1.0),
                p.try_not_to_cry,
                w.as_bytes(),
                None,
                &me(),
                &[],
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn pooled_cooldowns_and_slap_side_survive_a_respawn() {
        // Pooled reuse never clears the charge pair or the post-rage cooldown
        // (no ResetObject for them), and the slap side persists too.
        let mut a = Scp096::spawn();
        a.charge_cooldown.trigger(5.0, 10.0);
        a.charge_duration.trigger(1.0, 12.0);
        a.post_rage_cooldown.trigger(6.0, 20.0);
        a.left_attack = true;

        let mut b = Scp096::spawn();
        b.restore_pool_state(a.pool_state());
        assert_eq!(b.charge_cooldown, a.charge_cooldown);
        assert_eq!(b.charge_duration, a.charge_duration);
        assert_eq!(b.post_rage_cooldown, a.post_rage_cooldown);
        assert!(b.left_attack);
        // The stale charge cooldown still gates charging after the respawn.
        assert!(!b.charge_cooldown.is_ready(14.0));
        assert!(b.charge_cooldown.is_ready(15.0));
    }

    #[test]
    fn cooldown_reset_clears_charge() {
        let p = params();
        let mut s = Scp096::spawn();
        s.charge_cooldown.trigger(5.0, 100.0);
        assert!(s.charge_on_cooldown(101.0));
        let actions = s.charge_cooldown_reset_actions(&p, 101.0);
        assert!(s.charge_cooldown.is_ready(101.0));
        assert!(!s.charge_on_cooldown(101.0));
        assert_eq!(actions, vec![s.charge_rpc(&p)]);
    }
}
