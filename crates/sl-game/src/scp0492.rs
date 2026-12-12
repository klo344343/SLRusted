//! SCP-049-2 (`ZombieRole` and its subroutines): the claw attack (`ZombieAttackAbility` on
//! `SingleTargetAttackAbility`), corpse consumption (`ZombieConsumeAbility` on
//! `RagdollAbilityBase`) and the bloodlust that speeds the zombie up while it sees a human
//! (`ZombieBloodlustAbility` + `ZombieMovementModule`).
//!
//! The attack's detection sphere runs against the collision world and the players' hitbox
//! models; without a collision world (no colliders.json) walls do not block it.

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};
use sl_net::ConnectionId;

use crate::fpc::read_player_id;
use crate::geometry::{Camera, Vec3, add, dot, move_towards, normalized, scale, sqr_distance, sub};
use crate::roles::{is_human, role};
use crate::scp049::Corpse;
use crate::scp173::{Recipients, is_enemy_of_scps};
use crate::spawnpoints::{HumanRoleData, base_role};
use crate::subroutines::AbilityCooldown;
use crate::vision::{Vision, is_looking};
use crate::waypoints::{RelativePosition, Waypoints};

/// `ZombieAttackAbility` (`ScpAttackAbilityBase`).
const ATTACK_DAMAGE: f32 = 40.0;
const ATTACK_COOLDOWN: f64 = 1.3;
/// `TolerantAbilityCooldown`'s default tolerance.
const ATTACK_TOLERANCE: f64 = 0.2;
/// `ZombieConsumeAbility`.
const CONSUME_HEAL: f32 = 100.0;
const CONSUME_DURATION: f64 = 7.0;
const CONSUME_RANGE_SQR: f32 = 3.3;
/// `ZombieBloodlustAbility` / `ZombieMovementModule`.
const BLOODLUST_MAX_TARGET_TIME: f32 = 5.0;
const BLOODLUST_MIN_TARGET_TIME: f32 = 1.0;
const BLOODLUST_SPEED_PER_TICK: f32 = 0.05;
const BLOODLUST_SPEED_DOWN_PER_TICK: f32 = 0.1;

/// `ScpAttackAbilityBase.AttackResult`.
pub mod attack_result {
    pub const NONE: u8 = 0;
    pub const ATTACKED_OBJECT: u8 = 1;
    pub const ATTACKED_PLAYER: u8 = 2;
    pub const KILLED_PLAYER: u8 = 6;
}

/// `ZombieConsumeAbility.ConsumeError`.
pub mod consume_error {
    pub const NONE: u8 = 0;
    pub const CANNOT_CANCEL: u8 = 1;
    pub const ALREADY_CONSUMED: u8 = 2;
    pub const TARGET_NOT_VALID: u8 = 3;
    pub const FULL_HEALTH: u8 = 8;
    pub const BEING_CONSUMED: u8 = 9;
}

/// SCP-049-2's prefab data: subroutine sync indices and serialized settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Scp0492Params {
    pub audio: u8,
    pub indicators: u8,
    pub attack: u8,
    pub consume: u8,
    pub bloodlust: u8,
    /// `ScpAttackAbilityBase._detectionRadius` / `_detectionOffset`.
    pub detection_radius: f32,
    pub detection_offset: f32,
    /// `ZombieBloodlustAbility._maxViewDistance`.
    pub max_view_distance: f32,
    /// `ZombieMovementModule`'s normal (walk) and bloodlust (sprint) speeds.
    pub normal_speed: f32,
    pub bloodlust_speed: f32,
}

impl Scp0492Params {
    pub fn from_roles(roles: &[HumanRoleData]) -> Option<Self> {
        let data = base_role(roles, i32::from(role::SCP_049_2))?;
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
        let attack = fields(".ZombieAttackAbility")?;
        let bloodlust = fields(".ZombieBloodlustAbility")?;
        let movement = data.movement.as_ref()?;
        Some(Self {
            audio: index(".ZombieAudioPlayer")?,
            indicators: index(".ZombieIndicatorTracker")?,
            attack: index(".ZombieAttackAbility")?,
            consume: index(".ZombieConsumeAbility")?,
            bloodlust: index(".ZombieBloodlustAbility")?,
            detection_radius: float(&attack["_detectionRadius"])?,
            detection_offset: float(&attack["_detectionOffset"])?,
            max_view_distance: float(&bloodlust["_maxViewDistance"])?,
            normal_speed: movement.walk_speed,
            bloodlust_speed: movement.sprint_speed,
        })
    }
}

/// The collision world with the masks SCP-049-2's abilities query.
#[derive(Clone, Copy)]
pub struct Collisions<'a> {
    pub world: &'a sl_physics::PhysicsWorld,
    /// `ScpAttackAbilityBase`'s `PlayerRolesUtils.AttackMask` for the destructible LoS.
    attack: u32,
    vision: Vision<'a>,
}

impl<'a> Collisions<'a> {
    pub fn new(world: &'a sl_physics::PhysicsWorld) -> Self {
        let l = &world.layers();
        Self {
            world,
            attack: l.mask(&["Default", "Door", "Glass"]),
            vision: Vision::new(world),
        }
    }
}

/// What SCP-049-2's checks run against.
#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub waypoints: &'a Waypoints,
    pub collisions: Option<Collisions<'a>>,
    pub now: f64,
}

/// SCP-049-2 itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Me {
    pub player_id: i32,
    pub position: Vec3,
    pub camera: Camera,
    pub x_screen_edge: f32,
    /// `HealthStat.NormalizedValue` (for the consume's full-health check).
    pub health_fraction: f32,
    /// Where the zombie has been recently (the attack's `FpcBacktracker` clamp).
    pub recent: crate::geometry::Bounds,
}

/// Another player as SCP-049-2's abilities see it.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub conn: ConnectionId,
    pub player_id: i32,
    pub team: i32,
    pub role: i8,
    pub fpc: bool,
    pub position: Vec3,
    /// The player's look yaw (for the hitbox model).
    pub yaw: f32,
    pub radius: f32,
    pub height: f32,
    /// `Invisible` effect is on (bloodlust ignores invisible humans).
    pub invisible: bool,
    /// The claimed position the client sent for this target (backtracking).
    pub claim: Option<Vec3>,
    /// Where the target has been recently (the attack's `FpcBacktracker` clamp).
    pub recent: crate::geometry::Bounds,
    /// Whether the attack's detection sphere overlaps this player's hitboxes
    /// (`Physics.OverlapSphere` on the `Hitbox` layer; the session computes it from the model).
    pub hitbox_hit: bool,
}

/// A destructible the attack's sphere found (a window or a damageable door).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Destructible {
    pub net_id: u32,
    pub center: Vec3,
    pub is_window: bool,
}

/// What the session does for SCP-049-2.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Rpc {
        index: u8,
        payload: Vec<u8>,
        to: Recipients,
    },
    /// `DealDamage(Scp049DamageHandler(Owner, damage, Scp0492))`.
    Damage { target: ConnectionId, damage: f32 },
    /// `IDestructible.Damage` on a window or door.
    DamageDestructible { net_id: u32, damage: f32 },
    /// `Hitmarker.PlayHitmarker(1)` (the owner's own client plays it from the RPC).
    Hitmarker,
    /// `HealthStat.ServerHeal(ConsumeHeal)`.
    Heal(f32),
    /// The corpse was consumed (`ConsumedRagdolls.Add`).
    MarkConsumed(u32),
}

/// The server-side state of one SCP-049-2.
#[derive(Clone, Debug)]
pub struct Scp0492 {
    /// `ScpAttackAbilityBase._serverCooldown` (tolerant).
    attack_cooldown: AbilityCooldown,
    /// `AttackTriggered`: the client's first message only triggers the animation.
    attack_triggered: bool,
    attack_result: u8,
    /// `ZombieConsumeAbility` (`RagdollAbilityBase`).
    consume_ragdoll: Option<u32>,
    consume_completion: f64,
    consume_error: u8,
    /// `ZombieBloodlustAbility.LookingAtTarget` / `SimulatedStare`.
    looking_at_target: bool,
    simulated_stare_until: f64,
    /// `ZombieMovementModule._lookingTimer` / `_bloodlustActive` / speed.
    looking_timer: f32,
    bloodlust_active: bool,
    speed: f32,
    speed_tick_timer: f32,
}

impl Scp0492 {
    /// `SpawnObject` / `ResetObject`.
    pub fn spawn(p: &Scp0492Params) -> Self {
        Self {
            attack_cooldown: AbilityCooldown::default(),
            attack_triggered: false,
            attack_result: attack_result::NONE,
            consume_ragdoll: None,
            consume_completion: 0.0,
            consume_error: consume_error::NONE,
            looking_at_target: false,
            simulated_stare_until: 0.0,
            looking_timer: 0.0,
            bloodlust_active: false,
            speed: p.normal_speed,
            speed_tick_timer: 0.0,
        }
    }

    pub fn consume_in_progress(&self) -> bool {
        self.consume_completion != 0.0
    }

    /// `RagdollAbilityBase.CurRagdoll`'s net id.
    pub fn consume_ragdoll(&self) -> Option<u32> {
        self.consume_ragdoll
    }

    /// `ZombieMovementModule.MovementSpeed`: the current bloodlust-adjusted speed.
    pub fn speed(&self) -> f32 {
        self.speed
    }

    /// `ZombieBloodlustAbility.LookingAtTarget`.
    pub fn looking_at_target(&self) -> bool {
        self.looking_at_target
    }

    /// `ZombieBloodlustAbility.SimulatedStare` setter (`StareCommand` for SCP-049-2).
    pub fn set_simulated_stare(&mut self, duration: f32, now: f64) {
        self.simulated_stare_until = now + f64::from(duration);
    }

    fn rpc(&self, index: u8, payload: Vec<u8>) -> Action {
        Action::Rpc {
            index,
            payload,
            to: Recipients::All,
        }
    }

    /// `ScpAttackAbilityBase.ServerWriteRpc`.
    fn attack_rpc(&self, p: &Scp0492Params) -> Action {
        let mut w = NetworkWriter::new();
        if !self.attack_triggered {
            w.write_u8(self.attack_result);
        }
        self.rpc(p.attack, w.into_bytes())
    }

    /// `RagdollAbilityBase.ServerWriteRpc`; the error code is consumed by the write.
    fn consume_rpc(&mut self, p: &Scp0492Params) -> Action {
        let mut w = NetworkWriter::new();
        match self.consume_ragdoll {
            Some(net_id) => {
                w.write_u32(net_id).write_u8(0);
            }
            None => {
                w.write_u32(0);
            }
        }
        w.write_f64(self.consume_completion)
            .write_u8(self.consume_error);
        self.consume_error = consume_error::NONE;
        self.rpc(p.consume, w.into_bytes())
    }

    /// `ZombieBloodlustAbility.RefreshChaseState` sends the RPC every frame (the server's
    /// `ServerSendRpc(toAll: true)` runs in `Update` unconditionally).
    fn bloodlust_rpc(&self, p: &Scp0492Params) -> Action {
        let mut w = NetworkWriter::new();
        w.write_bool(self.looking_at_target);
        self.rpc(p.bloodlust, w.into_bytes())
    }

    /// `ScpAttackAbilityBase.ServerProcessCmd`: the first message (waypoint 0) only triggers;
    /// the second carries the position, the camera rotation and the nearby targets.
    #[allow(clippy::too_many_arguments)]
    fn on_attack(
        &mut self,
        p: &Scp0492Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        targets: &[Target],
        destructibles: &[Destructible],
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let now = ctx.now;
        let position = RelativePosition::read(r)?;
        if position.waypoint == 0 {
            self.attack_triggered = true;
            out.push(self.attack_rpc(p));
            return Ok(());
        }
        // TolerantIsReady: the cooldown minus the 0.2 s tolerance.
        if now < self.attack_cooldown.next_use - ATTACK_TOLERANCE {
            return Ok(());
        }
        self.attack_triggered = false;
        let claimed = ctx.waypoints.world(&position);
        // ScpAttackAbilityBase writes a LowPrecisionQuaternion (4 x i8 / 127), not 4 x f32.
        let rotation = crate::geometry::read_low_precision_quaternion(r)?;
        let forward = normalized(crate::geometry::rotate(rotation, [0.0, 0.0, 1.0]));
        // The client's claimed positions of the nearby targets, read to the end.
        let mut claims: Vec<(i32, Vec3)> = Vec::new();
        while r.remaining() > 0 {
            let id = read_player_id(r)?;
            let rel = RelativePosition::read(r)?;
            claims.push((id, ctx.waypoints.world(&rel)));
        }
        // FpcBacktracker: the claimed positions clamped to what the server has seen recently.
        let owner_position = me.recent.closest_point(claimed);
        let camera = add(
            owner_position,
            [0.0, me.camera.position[1] - me.position[1], 0.0],
        );
        let origin = add(camera, scale(forward, p.detection_offset));
        self.attack_result = attack_result::NONE;
        // DetectDestructibles: windows and doors in the sphere, with the LoS check.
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
                damage: ATTACK_DAMAGE,
            });
            self.attack_result |= attack_result::ATTACKED_OBJECT;
        }
        // The players whose hitboxes the sphere overlaps.
        let mut detected: Vec<(&Target, Vec3)> = Vec::new();
        for t in targets {
            if !t.fpc || !is_enemy_of_scps(t.team) {
                continue;
            }
            let claim = claims
                .iter()
                .find(|(id, _)| *id == t.player_id)
                .map(|(_, p)| *p)
                .or(t.claim);
            let center = match claim {
                Some(c) => t.recent.closest_point(c),
                None => t.position,
            };
            // The session computed the hitbox model overlap at the detection sphere's origin;
            // without a model the capsule fallback stands in.
            let hit = t.hitbox_hit
                || sphere_hits_capsule(origin, p.detection_radius, center, t.height, t.radius);
            if hit {
                detected.push((t, center));
            }
        }
        // SingleTargetAttackAbility.DamagePlayers: the primary target by GetDot.
        if let Some((primary, _)) = detected.iter().copied().max_by(|a, b| {
            let da = get_dot(&me.camera, a.1, a.0.radius, a.0.height);
            let db = get_dot(&me.camera, b.1, b.0.radius, b.0.height);
            da.total_cmp(&db)
        }) {
            out.push(Action::Damage {
                target: primary.conn,
                damage: ATTACK_DAMAGE,
            });
            self.attack_result |= attack_result::ATTACKED_PLAYER;
            // KilledPlayer is set by the session when the damage kills.
        }
        // TolerantAbilityCooldown.Trigger: extend when not ready, restart when ready.
        if self.attack_cooldown.is_ready(now) {
            self.attack_cooldown.trigger(ATTACK_COOLDOWN, now);
        } else {
            self.attack_cooldown.next_use += ATTACK_COOLDOWN;
        }
        out.push(self.attack_rpc(p));
        if self.attack_result != attack_result::NONE {
            out.push(Action::Hitmarker);
        }
        let _ = claims;
        Ok(())
    }

    /// `ZombieConsumeAbility.ServerValidateBegin`.
    fn validate_consume_begin(
        &self,
        me: &Me,
        corpse: &Corpse,
        consumed: bool,
        being_consumed: bool,
    ) -> u8 {
        if consumed {
            return consume_error::ALREADY_CONSUMED;
        }
        if !is_human(corpse.role) {
            return consume_error::TARGET_NOT_VALID;
        }
        if (me.health_fraction - 1.0).abs() < 1e-4 {
            return consume_error::FULL_HEALTH;
        }
        if being_consumed {
            return consume_error::BEING_CONSUMED;
        }
        consume_error::NONE
    }

    /// `RagdollAbilityBase.ServerProcessCmd` for the consume.
    #[allow(clippy::too_many_arguments)]
    fn on_consume(
        &mut self,
        p: &Scp0492Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        corpses: &[Corpse],
        consumed: &dyn Fn(u32) -> bool,
        being_consumed: &dyn Fn(u32) -> bool,
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let net_id = r.read_u32()?;
        if net_id != 0 {
            let _component = r.read_u8()?;
        }
        if net_id == 0 {
            if self.consume_in_progress() {
                // ServerValidateCancel: the consume cannot be cancelled.
                self.consume_error = consume_error::CANNOT_CANCEL;
                out.push(self.consume_rpc(p));
            }
            return Ok(());
        }
        if self.consume_in_progress() {
            return Ok(());
        }
        let Some(corpse) = corpses.iter().find(|c| c.net_id == net_id) else {
            return Ok(());
        };
        if sqr_distance(me.position, corpse.position) >= CONSUME_RANGE_SQR {
            return Ok(());
        }
        self.consume_ragdoll = Some(net_id);
        let error =
            self.validate_consume_begin(me, corpse, consumed(net_id), being_consumed(net_id));
        if error != consume_error::NONE {
            self.consume_ragdoll = None;
            self.consume_error = error;
            out.push(self.consume_rpc(p));
            return Ok(());
        }
        self.consume_completion = ctx.now + CONSUME_DURATION;
        // OnProgressSet: ForceBloodlustSpeed and SimulatedStare = Duration.
        self.speed = p.bloodlust_speed;
        self.simulated_stare_until = ctx.now + CONSUME_DURATION;
        out.push(self.consume_rpc(p));
        Ok(())
    }

    /// `ZombieConsumeAbility.ServerComplete`.
    fn complete_consume(
        &mut self,
        corpses: &[Corpse],
        consumed: &dyn Fn(u32) -> bool,
        out: &mut Vec<Action>,
    ) {
        let Some(net_id) = self.consume_ragdoll else {
            return;
        };
        if corpses.iter().any(|c| c.net_id == net_id) {
            let already = consumed(net_id);
            out.push(Action::MarkConsumed(net_id));
            if already {
                return;
            }
        }
        out.push(Action::Heal(CONSUME_HEAL));
    }

    /// `ZombieBloodlustAbility.RefreshChaseState` + `ZombieMovementModule.UpdateBloodlustState`
    /// and `UpdateSpeed`, every frame.
    fn update_bloodlust(
        &mut self,
        p: &Scp0492Params,
        ctx: &Context,
        me: &Me,
        targets: &[Target],
        dt: f32,
        out: &mut Vec<Action>,
    ) {
        let now = ctx.now;
        let simulated = now < self.simulated_stare_until;
        let vision = ctx.collisions.map(|c| c.vision);
        let any = targets.iter().any(|t| {
            t.fpc
                && is_human(t.role)
                && !t.invisible
                && is_looking(
                    &me.camera,
                    me.position,
                    me.x_screen_edge,
                    t.position,
                    t.radius,
                    p.max_view_distance,
                    true,
                    vision,
                )
        });
        let looking = simulated || any;
        // RefreshChaseState sends the confirmation every frame.
        self.looking_at_target = looking;
        out.push(self.bloodlust_rpc(p));
        // UpdateBloodlustState.
        let delta = if looking { dt } else { -dt };
        self.looking_timer = (self.looking_timer + delta).clamp(0.0, BLOODLUST_MAX_TARGET_TIME);
        if self.looking_timer > BLOODLUST_MIN_TARGET_TIME {
            self.bloodlust_active = true;
        } else if self.looking_timer == 0.0 {
            self.bloodlust_active = false;
        }
        // UpdateSpeed: one tick per second.
        self.speed_tick_timer += dt;
        if self.speed_tick_timer >= 1.0 {
            self.speed_tick_timer = 0.0;
            let step = if self.bloodlust_active {
                BLOODLUST_SPEED_PER_TICK
            } else {
                -BLOODLUST_SPEED_DOWN_PER_TICK
            };
            self.speed = (self.speed + step).clamp(p.normal_speed, p.bloodlust_speed);
        }
    }

    /// The per-frame update.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        p: &Scp0492Params,
        ctx: &Context,
        me: &Me,
        targets: &[Target],
        corpses: &[Corpse],
        consumed: &dyn Fn(u32) -> bool,
        dt: f32,
    ) -> Vec<Action> {
        let now = ctx.now;
        let mut out = Vec::new();
        self.update_bloodlust(p, ctx, me, targets, dt, &mut out);
        // RagdollAbilityBase.Update for the consume (ServerValidateAny is always true).
        if self.consume_in_progress() && now >= self.consume_completion {
            self.complete_consume(corpses, consumed, &mut out);
            self.consume_completion = 0.0;
            out.push(self.consume_rpc(p));
        }
        out
    }

    /// A `SubroutineMessage` from SCP-049-2's owner.
    #[allow(clippy::too_many_arguments)]
    pub fn on_command(
        &mut self,
        p: &Scp0492Params,
        ctx: &Context,
        index: u8,
        payload: &[u8],
        me: &Me,
        targets: &[Target],
        corpses: &[Corpse],
        destructibles: &[Destructible],
        consumed: &dyn Fn(u32) -> bool,
        being_consumed: &dyn Fn(u32) -> bool,
    ) -> Result<Vec<Action>, ReadError> {
        let mut r = NetworkReader::new(payload);
        let mut out = Vec::new();
        if index == p.attack {
            self.on_attack(p, ctx, &mut r, me, targets, destructibles, &mut out)?;
        } else if index == p.consume {
            self.on_consume(
                p,
                ctx,
                &mut r,
                me,
                corpses,
                consumed,
                being_consumed,
                &mut out,
            )?;
        }
        Ok(out)
    }

    /// The session marks the attack's kill (`AttackResult.KilledPlayer`).
    pub fn mark_killed(&mut self) {
        self.attack_result |= attack_result::KILLED_PLAYER;
    }
}

/// `FpcExtensionMethods.GetDot`: the target's position in the camera's frame, its radius and
/// half-height moved toward the center, then the normalized z.
fn get_dot(camera: &Camera, target: Vec3, radius: f32, height: f32) -> f32 {
    let mut local = camera.inverse_transform_point(target);
    local[0] = move_towards(local[0], 0.0, radius * 0.5);
    local[1] = move_towards(local[1], 0.0, height * 0.5);
    normalized(local)[2]
}

/// The fallback capsule test for the attack's detection sphere (the session replaces it with
/// the hitbox model overlap when the model is extracted).
fn sphere_hits_capsule(
    center: Vec3,
    radius: f32,
    target: Vec3,
    height: f32,
    target_radius: f32,
) -> bool {
    let half = height / 2.0;
    let a = add(target, [0.0, -(half - target_radius).max(0.0), 0.0]);
    let b = add(target, [0.0, (half - target_radius).max(0.0), 0.0]);
    // Closest point on the segment.
    let ab = sub(b, a);
    let len2 = dot(ab, ab);
    let t = if len2 <= 0.0 {
        0.0
    } else {
        (dot(sub(center, a), ab) / len2).clamp(0.0, 1.0)
    };
    let closest = add(a, scale(ab, t));
    sqr_distance(center, closest) <= (radius + target_radius) * (radius + target_radius)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Bounds;
    use crate::scp173::x_screen_edge;

    static W: std::sync::LazyLock<Waypoints> = std::sync::LazyLock::new(Waypoints::default);

    fn params() -> Scp0492Params {
        Scp0492Params {
            audio: 1,
            indicators: 2,
            attack: 3,
            consume: 4,
            bloodlust: 5,
            detection_radius: 0.7,
            detection_offset: 0.5,
            max_view_distance: 350.0,
            normal_speed: 4.9,
            bloodlust_speed: 5.4,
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
            player_id: 1,
            position: [0.0, 0.9, 0.0],
            camera: Camera {
                position: [0.0, 1.528, 0.0],
                yaw: 0.0,
                pitch: 0.0,
            },
            x_screen_edge: x_screen_edge(16.0 / 9.0),
            health_fraction: 0.5,
            recent: Bounds::point([0.0, 0.9, 0.0]),
        }
    }

    fn target(conn: ConnectionId, position: Vec3) -> Target {
        Target {
            conn,
            player_id: conn + 1,
            team: 4,
            role: role::CLASS_D,
            fpc: true,
            position,
            yaw: 0.0,
            radius: 0.36,
            height: 1.8,
            invisible: false,
            claim: None,
            recent: Bounds::point(position),
            hitbox_hit: false,
        }
    }

    fn corpse(net_id: u32, role_id: i8) -> Corpse {
        Corpse {
            net_id,
            owner: Some(5),
            owner_player_id: 6,
            role: role_id,
            position: [0.0, 0.0, 1.0],
            creation_time: 0.0,
            attacker_handler: true,
        }
    }

    fn attack_payload(position: RelativePosition, rotation: [f32; 4]) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        position.write(&mut w);
        // ScpAttackAbilityBase.ClientWriteCmd: the trigger message is just the position.
        if position.waypoint != 0 {
            crate::geometry::write_low_precision_quaternion(&mut w, rotation);
        }
        w.into_bytes()
    }

    #[test]
    fn attack_triggers_then_damages_the_primary_target() {
        let p = params();
        let mut s = Scp0492::spawn(&p);
        // The trigger message: waypoint 0.
        let out = s
            .on_command(
                &p,
                &ctx(1.0),
                p.attack,
                &attack_payload(RelativePosition::NONE, [0.0, 0.0, 0.0, 1.0]),
                &me(),
                &[target(5, [0.0, 0.9, 1.0])],
                &[],
                &[],
                &|_| false,
                &|_| false,
            )
            .unwrap();
        assert!(
            out.iter()
                .any(|a| matches!(a, Action::Rpc { index: 3, payload, .. } if payload.is_empty()))
        );
        // The attack message: a real position and the target in front.
        let pos = RelativePosition {
            waypoint: 32,
            x: 0,
            y: 0,
            z: 0,
            out_of_range: false,
        };
        let out = s
            .on_command(
                &p,
                &ctx(1.1),
                p.attack,
                &attack_payload(pos, [0.0, 0.0, 0.0, 1.0]),
                &me(),
                &[target(5, [0.0, 0.9, 1.0])],
                &[],
                &[],
                &|_| false,
                &|_| false,
            )
            .unwrap();
        assert!(out.contains(&Action::Damage {
            target: 5,
            damage: 40.0
        }));
        assert!(out.contains(&Action::Hitmarker));
        let rpc = out
            .iter()
            .find_map(|a| match a {
                Action::Rpc {
                    index: 3, payload, ..
                } => Some(payload.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(rpc, vec![attack_result::ATTACKED_PLAYER]);
        // The cooldown refuses a second attack.
        let out = s
            .on_command(
                &p,
                &ctx(1.5),
                p.attack,
                &attack_payload(pos, [0.0, 0.0, 0.0, 1.0]),
                &me(),
                &[target(5, [0.0, 0.9, 1.0])],
                &[],
                &[],
                &|_| false,
                &|_| false,
            )
            .unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn attack_refuses_far_targets() {
        let p = params();
        let mut s = Scp0492::spawn(&p);
        let pos = RelativePosition {
            waypoint: 32,
            x: 0,
            y: 0,
            z: 0,
            out_of_range: false,
        };
        let out = s
            .on_command(
                &p,
                &ctx(1.0),
                p.attack,
                &attack_payload(pos, [0.0, 0.0, 0.0, 1.0]),
                &me(),
                &[target(5, [0.0, 0.9, 5.0])],
                &[],
                &[],
                &|_| false,
                &|_| false,
            )
            .unwrap();
        assert!(!out.contains(&Action::Damage {
            target: 5,
            damage: 40.0
        }));
    }

    #[test]
    fn consume_heals_and_marks_the_corpse() {
        let p = params();
        let mut s = Scp0492::spawn(&p);
        let mut payload = NetworkWriter::new();
        payload.write_u32(90).write_u8(0);
        let out = s
            .on_command(
                &p,
                &ctx(1.0),
                p.consume,
                payload.as_bytes(),
                &me(),
                &[],
                &[corpse(90, role::CLASS_D)],
                &[],
                &|_| false,
                &|_| false,
            )
            .unwrap();
        assert!(s.consume_in_progress());
        assert_eq!(out.len(), 1);
        // The consume cannot be cancelled.
        let mut cancel = NetworkWriter::new();
        cancel.write_u32(0);
        let out = s
            .on_command(
                &p,
                &ctx(2.0),
                p.consume,
                cancel.as_bytes(),
                &me(),
                &[],
                &[corpse(90, role::CLASS_D)],
                &[],
                &|_| false,
                &|_| false,
            )
            .unwrap();
        assert!(s.consume_in_progress());
        let rpc = out
            .iter()
            .find_map(|a| match a {
                Action::Rpc {
                    index: 4, payload, ..
                } => Some(payload.clone()),
                _ => None,
            })
            .unwrap();
        let mut r = NetworkReader::new(&rpc);
        assert_eq!(r.read_u32().unwrap(), 90);
        assert_eq!(r.read_u8().unwrap(), 0);
        assert!(r.read_f64().unwrap() > 0.0);
        assert_eq!(r.read_u8().unwrap(), consume_error::CANNOT_CANCEL);
        // Completion heals and marks.
        let out = s.update(
            &p,
            &ctx(8.5),
            &me(),
            &[],
            &[corpse(90, role::CLASS_D)],
            &|_| false,
            0.5,
        );
        assert!(!s.consume_in_progress());
        assert!(out.contains(&Action::Heal(100.0)));
        assert!(out.contains(&Action::MarkConsumed(90)));
    }

    #[test]
    fn consume_refuses_full_health_and_consumed_corpses() {
        let p = params();
        let mut s = Scp0492::spawn(&p);
        let mut full = me();
        full.health_fraction = 1.0;
        let mut payload = NetworkWriter::new();
        payload.write_u32(90).write_u8(0);
        let out = s
            .on_command(
                &p,
                &ctx(1.0),
                p.consume,
                payload.as_bytes(),
                &full,
                &[],
                &[corpse(90, role::CLASS_D)],
                &[],
                &|_| false,
                &|_| false,
            )
            .unwrap();
        assert!(!s.consume_in_progress());
        let rpc = out
            .iter()
            .find_map(|a| match a {
                Action::Rpc {
                    index: 4, payload, ..
                } => Some(payload.clone()),
                _ => None,
            })
            .unwrap();
        let mut r = NetworkReader::new(&rpc);
        r.read_u32().unwrap();
        r.read_f64().unwrap();
        assert_eq!(r.read_u8().unwrap(), consume_error::FULL_HEALTH);
        // An already consumed corpse.
        let out = s
            .on_command(
                &p,
                &ctx(2.0),
                p.consume,
                payload.as_bytes(),
                &me(),
                &[],
                &[corpse(90, role::CLASS_D)],
                &[],
                &|_| true,
                &|_| false,
            )
            .unwrap();
        assert!(!s.consume_in_progress());
        let rpc = out
            .iter()
            .find_map(|a| match a {
                Action::Rpc {
                    index: 4, payload, ..
                } => Some(payload.clone()),
                _ => None,
            })
            .unwrap();
        let mut r = NetworkReader::new(&rpc);
        r.read_u32().unwrap();
        r.read_f64().unwrap();
        assert_eq!(r.read_u8().unwrap(), consume_error::ALREADY_CONSUMED);
    }

    #[test]
    fn bloodlust_ramps_the_speed_while_a_human_is_seen() {
        let p = params();
        let mut s = Scp0492::spawn(&p);
        let targets = [target(5, [0.0, 0.9, 5.0])];
        // Two seconds of looking: the timer passes 1 s and the speed starts ramping.
        for i in 0..4 {
            s.update(
                &p,
                &ctx(1.0 + f64::from(i)),
                &me(),
                &targets,
                &[],
                &|_| false,
                1.0,
            );
        }
        assert!(s.looking_at_target());
        assert!(s.speed() > p.normal_speed);
        // Looking away for long enough drops the speed back.
        for i in 0..10 {
            s.update(
                &p,
                &ctx(10.0 + f64::from(i)),
                &me(),
                &[],
                &[],
                &|_| false,
                1.0,
            );
        }
        assert!(!s.looking_at_target());
        assert!((s.speed() - p.normal_speed).abs() < 1e-4);
    }

    #[test]
    fn consume_forces_the_bloodlust_speed() {
        let p = params();
        let mut s = Scp0492::spawn(&p);
        let mut payload = NetworkWriter::new();
        payload.write_u32(90).write_u8(0);
        s.on_command(
            &p,
            &ctx(1.0),
            p.consume,
            payload.as_bytes(),
            &me(),
            &[],
            &[corpse(90, role::CLASS_D)],
            &[],
            &|_| false,
            &|_| false,
        )
        .unwrap();
        assert!((s.speed() - p.bloodlust_speed).abs() < 1e-4);
        // The simulated stare keeps the bloodlust on during the consume.
        s.update(
            &p,
            &ctx(2.0),
            &me(),
            &[],
            &[corpse(90, role::CLASS_D)],
            &|_| false,
            1.0,
        );
        assert!(s.looking_at_target());
    }
}
