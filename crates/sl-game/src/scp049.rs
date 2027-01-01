//! SCP-049 (`Scp049Role` and its subroutines): the cardiac-arrest attack
//! (`Scp049AttackAbility`), the sense that marks a target (`Scp049SenseAbility`), Doctor's Call
//! (`Scp049CallAbility`) and the resurrection of corpses (`Scp049ResurrectAbility` on
//! `RagdollAbilityBase`). The corpse indicators (`Scp049ResurrectIndicators`) are a client-side
//! overlay fed by `RagdollIndicatorsBase` RPCs.
//!
//! Distances, line of sight and the resurrection ground check run against the collision world
//! (`sl-physics`); without one (no colliders.json) walls do not block the abilities.

use std::collections::HashSet;

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};
use sl_net::ConnectionId;

use crate::damage::{KILL, scp049_attack};
use crate::fpc::read_player_id;
use crate::geometry::{Bounds, Camera, Vec3, sqr_distance};
use crate::roles::{is_human, role};
use crate::scp173::{Recipients, is_enemy_of_scps};
use crate::spawnpoints::{HumanRoleData, base_role};
use crate::subroutines::AbilityCooldown;
use crate::vision::{Vision, is_looking};
use crate::waypoints::Waypoints;

/// `Scp049AttackAbility`.
const ATTACK_COOLDOWN: f64 = 1.5;
const ATTACK_DISTANCE: f32 = 1.728;
/// `FpcBacktracker` time the attack validates the target's position over
/// (`Tracer.GenerateBounds(0.4f)`).
pub const ATTACK_BACKTRACKING: f64 = 0.4;
/// `Scp049SenseAbility`.
const SENSE_LOST_COOLDOWN: f64 = 25.0;
const SENSE_FAIL_COOLDOWN: f64 = 2.5;
const SENSE_DURATION: f64 = 20.0;
/// `Scp049CallAbility`.
const CALL_COOLDOWN: f64 = 45.0;
const CALL_DURATION: f64 = 20.0;
/// `Scp049ResurrectAbility`.
pub const MAX_RESURRECTIONS: u32 = 2;
const TARGET_CORPSE_DURATION: f64 = 18.0;
const HUMAN_CORPSE_DURATION: f64 = 12.0;
const RESURRECT_TARGET_REWARD: f32 = 200.0;
const RESURRECT_RANGE_SQR: f32 = 3.5;
const RESURRECT_DURATION: f64 = 7.0;
/// `MaxRespawnGroundDistance`, raycast on the `Default` layer.
const RESPAWN_GROUND_DISTANCE: f32 = 1.0;
/// `RagdollIndicatorsBase.ListSyncRpcType`.
const INDICATOR_FULL_RESYNC: u8 = 0;
const INDICATOR_ADD: u8 = 1;
const INDICATOR_REMOVE: u8 = 2;

/// `ZombieConfirmationBox.ScpReviveBlockMessage`: the empty client->server message a
/// revived player sends to block further resurrections.
pub const REVIVE_BLOCK_MESSAGE: &str =
    "PlayerRoles.PlayableScps.Scp049.Zombies.ZombieConfirmationBox+ScpReviveBlockMessage";

/// `Scp049ResurrectAbility.ResurrectError`.
pub mod resurrect_error {
    pub const NONE: u8 = 0;
    pub const TARGET_NULL: u8 = 1;
    pub const EXPIRED: u8 = 2;
    pub const MAX_REACHED: u8 = 3;
    pub const REFUSED: u8 = 4;
    pub const TARGET_INVALID: u8 = 5;
}

/// SCP-049's prefab data: subroutine sync indices and serialized settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Scp049Params {
    pub indicators: u8,
    pub attack: u8,
    pub resurrect: u8,
    pub sense: u8,
    pub call: u8,
    /// `Scp049AttackAbility._statusEffectDuration`.
    pub status_effect_duration: f32,
    /// `Scp049SenseAbility._dotThreshold` / `_distanceThreshold`.
    pub sense_dot_threshold: f32,
    pub sense_distance_threshold: f32,
    /// `Scp049ResurrectIndicators._showDelay`.
    pub indicator_show_delay: f32,
}

impl Scp049Params {
    pub fn from_roles(roles: &[HumanRoleData]) -> Option<Self> {
        let data = base_role(roles, i32::from(role::SCP_049))?;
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
        let attack = fields(".Scp049AttackAbility")?;
        let sense = fields(".Scp049SenseAbility")?;
        let indicators = fields(".Scp049ResurrectIndicators")?;
        Some(Self {
            indicators: index(".Scp049ResurrectIndicators")?,
            attack: index(".Scp049AttackAbility")?,
            resurrect: index(".Scp049ResurrectAbility")?,
            sense: index(".Scp049SenseAbility")?,
            call: index(".Scp049CallAbility")?,
            status_effect_duration: float(&attack["_statusEffectDuration"])?,
            sense_dot_threshold: float(&sense["_dotThreshold"])?,
            sense_distance_threshold: float(&sense["_distanceThreshold"])?,
            indicator_show_delay: float(&indicators["_showDelay"])?,
        })
    }
}

/// The collision world with the masks SCP-049's abilities query.
#[derive(Clone, Copy)]
pub struct Collisions<'a> {
    pub world: &'a sl_physics::PhysicsWorld,
    /// `FpcStateProcessor.Mask`: what collides with players (the attack's line of sight).
    attack: u32,
    /// `LayerMask.GetMask("Default")` for the resurrection ground check.
    ground: u32,
    vision: Vision<'a>,
}

impl<'a> Collisions<'a> {
    pub fn new(world: &'a sl_physics::PhysicsWorld) -> Self {
        let l = &world.layers();
        let attack = l
            .index("Player")
            .map_or(l.mask(&["Default"]), |p| l.colliding_with(p));
        Self {
            world,
            attack,
            ground: l.mask(&["Default"]),
            vision: Vision::new(world),
        }
    }
}

/// What SCP-049's checks run against.
#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub waypoints: &'a Waypoints,
    pub collisions: Option<Collisions<'a>>,
    /// Optional SCP-244 visibility check for Sense, against the active map objects.
    pub fog_blocks_sight: Option<&'a dyn Fn(Vec3, Vec3) -> bool>,
    pub now: f64,
}

/// SCP-049 itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Me {
    pub player_id: i32,
    pub position: Vec3,
    pub camera: Camera,
    /// `AspectRatioSync.XScreenEdge` (the sense's server-side view check).
    pub x_screen_edge: f32,
}

/// Another player as SCP-049's abilities see it (`ReferenceHub` with an `FpcStandardRoleBase`).
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub conn: ConnectionId,
    pub player_id: i32,
    /// `PlayerRoles.Team`.
    pub team: i32,
    /// The role has an FPC body (`FpcStandardRoleBase`).
    pub fpc: bool,
    pub position: Vec3,
    /// `FpcStandardRoleBase.CameraPosition`.
    pub camera_position: Vec3,
    /// `FpcModule.CharController.radius`.
    pub radius: f32,
    /// `AspectRatioSync.XScreenEdge` of this player (for the sense's per-frame validation).
    pub x_screen_edge: f32,
    /// Where the player has been over the last `ATTACK_BACKTRACKING` seconds.
    pub recent: Bounds,
    /// `CardiacArrest.IsEnabled`.
    pub cardiac_arrest: bool,
    /// `Scp049Role.VisibilityController.ValidateVisibility` from SCP-049: in sight of its camera.
    pub visible: bool,
}

/// A corpse as the resurrection sees it (`BasicRagdoll.Info`).
#[derive(Clone, Debug, PartialEq)]
pub struct Corpse {
    pub net_id: u32,
    /// `Info.OwnerHub`'s connection; `None` once the player left.
    pub owner: Option<ConnectionId>,
    pub owner_player_id: i32,
    pub role: i8,
    pub position: Vec3,
    pub creation_time: f64,
    /// `Info.Handler is AttackerDamageHandler`.
    pub attacker_handler: bool,
}

/// What the session keeps per corpse for the resurrection rules
/// (`Scp049ResurrectAbility`'s static sets and `ZombieConsumeAbility.ConsumedRagdolls`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CorpseFlags {
    /// The owner died as a zombie (`DeadZombies`).
    pub dead_zombie: bool,
    /// A zombie already consumed this corpse (`ConsumedRagdolls`).
    pub consumed: bool,
    /// SCP-3114 is putting on this skin, wears it, or already stole it.
    pub scp3114_conflict: bool,
}

/// What the session does for SCP-049.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Rpc {
        index: u8,
        payload: Vec<u8>,
        to: Recipients,
    },
    /// `CardiacArrest.SetAttacker` + `Intensity = 1` + `ServerChangeDuration`.
    CardiacArrest { target: ConnectionId, duration: f32 },
    /// `DealDamage(Scp049DamageHandler)`.
    Damage {
        target: ConnectionId,
        damage: f32,
        attack_type: u8,
    },
    /// `Hitmarker.SendHitmarkerDirectly(owner, 1, playAudio: false)`.
    Hitmarker,
    /// `ServerComplete`: the owner becomes SCP-049-2 at SCP-049's position.
    Revive {
        net_id: u32,
        owner: ConnectionId,
        position: Vec3,
        /// The corpse was a sense `DeadTarget`: +200 hume shield for SCP-049.
        reward: bool,
        /// No ground within `MaxRespawnGroundDistance`: `TryOverridePosition` after the spawn.
        override_position: bool,
    },
}

/// The server-side state of one SCP-049.
#[derive(Clone, Debug)]
pub struct Scp049 {
    attack_cooldown: AbilityCooldown,
    /// `Scp049AttackAbility._isInstaKillAttack` / `_isTarget` of the last attack.
    attack_instakill: bool,
    attack_is_target: bool,
    sense_cooldown: AbilityCooldown,
    sense_duration: AbilityCooldown,
    sense_target: Option<ConnectionId>,
    /// `DeadTargets`: sense targets that died while marked.
    pub dead_targets: HashSet<ConnectionId>,
    /// `SpecialZombies`: revived sense targets (600 HP zombies).
    pub special_zombies: HashSet<ConnectionId>,
    call_cooldown: AbilityCooldown,
    call_duration: AbilityCooldown,
    call_triggered: bool,
    /// `RagdollAbilityBase.CurRagdoll` / `_completionTime` / `_errorCode`.
    resurrect_ragdoll: Option<u32>,
    resurrect_completion: f64,
    resurrect_error: u8,
    /// `RagdollIndicatorsBase._availableRagdolls`.
    indicators: HashSet<u32>,
}

impl Scp049 {
    /// `SpawnObject` / `ResetObject`: every cooldown cleared.
    pub fn spawn() -> Self {
        Self {
            attack_cooldown: AbilityCooldown::default(),
            attack_instakill: false,
            attack_is_target: false,
            sense_cooldown: AbilityCooldown::default(),
            sense_duration: AbilityCooldown::default(),
            sense_target: None,
            dead_targets: HashSet::new(),
            special_zombies: HashSet::new(),
            call_cooldown: AbilityCooldown::default(),
            call_duration: AbilityCooldown::default(),
            call_triggered: false,
            resurrect_ragdoll: None,
            resurrect_completion: 0.0,
            resurrect_error: resurrect_error::NONE,
            indicators: HashSet::new(),
        }
    }

    pub fn resurrect_in_progress(&self) -> bool {
        self.resurrect_completion != 0.0
    }

    /// `AbilityCooldownReset` for SCP-049: `Scp049SenseAbility.Cooldown.Clear()` and
    /// `Scp049CallAbility.Cooldown.Clear()`.
    pub fn clear_sense_call_cooldowns(&mut self, now: f64) {
        self.sense_cooldown.clear_remaining(now);
        self.call_cooldown.clear_remaining(now);
    }

    /// `AbilityCooldownReset.CanBeGranted` for SCP-049: either cooldown still running.
    pub fn sense_or_call_on_cooldown(&self, now: f64) -> bool {
        !self.sense_cooldown.is_ready(now) || !self.call_cooldown.is_ready(now)
    }

    /// `AbilityCooldownReset` for SCP-049: clear sense/call cooldowns and send each
    /// subroutine's confirmation (`ServerWriteRpc` payloads, as in `UpdateCooldown`).
    pub fn sense_call_cooldown_reset_actions(
        &mut self,
        p: &Scp049Params,
        now: f64,
        sense_target_id: i32,
    ) -> Vec<Action> {
        self.clear_sense_call_cooldowns(now);
        vec![self.sense_rpc_player(p, sense_target_id), self.call_rpc(p)]
    }

    pub fn sense_target_conn(&self) -> Option<ConnectionId> {
        self.sense_target
    }

    /// `Scp049MovementModule`: the sprint speed while a sense target is held.
    pub fn sense_active(&self) -> bool {
        self.sense_target.is_some()
    }

    /// `Scp049CallAbility.IsMarkerShown` (the server's view).
    pub fn call_marker_shown(&self, now: f64) -> bool {
        self.call_triggered && !self.call_duration.is_ready(now)
    }

    /// `Scp049SenseAbility.IsTarget`.
    pub fn is_sense_target(&self, conn: ConnectionId) -> bool {
        self.sense_target == Some(conn)
    }

    fn rpc(&self, index: u8, payload: Vec<u8>) -> Action {
        Action::Rpc {
            index,
            payload,
            to: Recipients::All,
        }
    }

    fn attack_rpc(&self, p: &Scp049Params) -> Action {
        let mut w = NetworkWriter::new();
        self.attack_cooldown.write(&mut w);
        w.write_bool(self.attack_instakill)
            .write_bool(self.attack_is_target);
        self.rpc(p.attack, w.into_bytes())
    }

    fn sense_rpc(&self, p: &Scp049Params, targets: &[Target]) -> Action {
        let id = self
            .sense_target
            .and_then(|c| targets.iter().find(|t| t.conn == c))
            .map_or(0, |t| t.player_id);
        self.sense_rpc_player(p, id)
    }

    fn sense_rpc_player(&self, p: &Scp049Params, id: i32) -> Action {
        let mut w = NetworkWriter::new();
        crate::fpc::write_player_id(&mut w, id);
        self.sense_cooldown.write(&mut w);
        self.sense_duration.write(&mut w);
        self.rpc(p.sense, w.into_bytes())
    }

    fn call_rpc(&self, p: &Scp049Params) -> Action {
        let mut w = NetworkWriter::new();
        self.call_cooldown.write(&mut w);
        self.call_duration.write(&mut w);
        self.rpc(p.call, w.into_bytes())
    }

    /// `RagdollAbilityBase.ServerWriteRpc`; the error code is consumed by the write.
    fn resurrect_rpc(&mut self, p: &Scp049Params) -> Action {
        let mut w = NetworkWriter::new();
        // WriteNetworkBehaviour: the ragdoll's net id and its component index (the ragdoll
        // prefabs carry a single NetworkBehaviour).
        match self.resurrect_ragdoll {
            Some(net_id) => {
                w.write_u32(net_id).write_u8(0);
            }
            None => {
                w.write_u32(0);
            }
        }
        w.write_f64(self.resurrect_completion)
            .write_u8(self.resurrect_error);
        self.resurrect_error = resurrect_error::NONE;
        self.rpc(p.resurrect, w.into_bytes())
    }

    fn indicator_rpc(&self, p: &Scp049Params, kind: u8, net_id: u32, to: Recipients) -> Action {
        let mut w = NetworkWriter::new();
        w.write_u8(kind);
        if kind != INDICATOR_FULL_RESYNC {
            w.write_u32(net_id);
        } else {
            let mut ids: Vec<u32> = self.indicators.iter().copied().collect();
            ids.sort_unstable();
            for id in ids {
                w.write_u32(id);
            }
        }
        Action::Rpc {
            index: p.indicators,
            payload: w.into_bytes(),
            to,
        }
    }

    /// `Scp049AttackAbility.IsTargetValid`: an enemy with a body, within `AttackDistance` of the
    /// backtracked position and in line of sight on the player collision mask.
    fn attack_target_valid(&self, ctx: &Context, me: &Me, target: &Target) -> bool {
        if !target.fpc || !is_enemy_of_scps(target.team) {
            return false;
        }
        let closest = target.recent.closest_point(me.position);
        if sqr_distance(me.position, closest) >= ATTACK_DISTANCE * ATTACK_DISTANCE {
            return false;
        }
        ctx.collisions
            .is_none_or(|c| !c.world.linecast(me.position, closest, c.attack))
    }

    /// `Scp049AttackAbility.ServerProcessCmd`.
    fn on_attack(
        &mut self,
        p: &Scp049Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        targets: &[Target],
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let now = ctx.now;
        if !self.attack_cooldown.is_ready(now) || self.resurrect_in_progress() {
            return Ok(());
        }
        let id = read_player_id(r)?;
        let Some(target) = targets.iter().find(|t| t.player_id == id && id != 0) else {
            return Ok(());
        };
        if !self.attack_target_valid(ctx, me, target) {
            return Ok(());
        }
        self.attack_instakill = target.cardiac_arrest;
        self.attack_is_target = self.is_sense_target(target.conn);
        self.attack_cooldown.trigger(ATTACK_COOLDOWN, now);
        if self.attack_instakill {
            out.push(Action::Damage {
                target: target.conn,
                damage: KILL,
                attack_type: scp049_attack::INSTAKILL,
            });
        } else {
            out.push(Action::CardiacArrest {
                target: target.conn,
                duration: p.status_effect_duration,
            });
        }
        // OnServerHit: attacking anyone but the sense target loses it.
        if self.sense_target.is_some() && !self.is_sense_target(target.conn) {
            self.server_lose_target(p, ctx, targets, out);
        }
        out.push(self.attack_rpc(p));
        out.push(Action::Hitmarker);
        Ok(())
    }

    /// `Scp049SenseAbility.ServerLoseTarget`.
    fn server_lose_target(
        &mut self,
        p: &Scp049Params,
        ctx: &Context,
        targets: &[Target],
        out: &mut Vec<Action>,
    ) {
        self.sense_target = None;
        self.sense_cooldown.trigger(SENSE_LOST_COOLDOWN, ctx.now);
        // `Scp049SenseAbility.ServerLoseTarget` also clears the channeled `Duration`
        // (`AbilityCooldown.Clear`: initial 0, next use 1) before sending the RPC.
        self.sense_duration = AbilityCooldown::default();
        out.push(self.sense_rpc(p, targets));
    }

    /// `Scp049SenseAbility.ServerProcessCmd`.
    fn on_sense(
        &mut self,
        p: &Scp049Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        targets: &[Target],
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let now = ctx.now;
        if !self.sense_cooldown.is_ready(now) || !self.sense_duration.is_ready(now) {
            return Ok(());
        }
        self.sense_target = None;
        let id = read_player_id(r)?;
        if id == 0 {
            self.sense_cooldown.trigger(SENSE_FAIL_COOLDOWN, now);
            out.push(self.sense_rpc(p, targets));
            return Ok(());
        }
        let Some(target) = targets.iter().find(|t| t.player_id == id) else {
            return Ok(());
        };
        if !is_enemy_of_scps(target.team) || !target.fpc {
            return Ok(());
        }
        let vision = ctx.collisions.map(|c| c.vision);
        if !is_looking(
            &me.camera,
            me.position,
            me.x_screen_edge,
            target.camera_position,
            target.radius,
            p.sense_distance_threshold,
            true,
            vision,
        ) || ctx
            .fog_blocks_sight
            .is_some_and(|fog| fog(me.camera.position, target.camera_position))
        {
            return Ok(());
        }
        self.sense_target = Some(target.conn);
        self.sense_duration.trigger(SENSE_DURATION, now);
        out.push(self.sense_rpc(p, targets));
        Ok(())
    }

    /// `Scp049CallAbility.ServerProcessCmd`.
    fn on_call(&mut self, p: &Scp049Params, ctx: &Context, out: &mut Vec<Action>) {
        let now = ctx.now;
        if self.call_triggered || !self.call_cooldown.is_ready(now) {
            return;
        }
        self.call_duration.trigger(CALL_DURATION, now);
        self.call_triggered = true;
        out.push(self.call_rpc(p));
    }

    /// `Scp049ResurrectAbility.CheckBeginConditions`. `flags` are the session's
    /// per-corpse records; `resurrections` is
    /// `GetResurrectionsNumber(owner)`.
    #[allow(clippy::too_many_arguments)]
    fn check_begin_conditions(
        &self,
        p: &Scp049Params,
        ctx: &Context,
        corpse: &Corpse,
        flags: CorpseFlags,
        resurrections: u32,
        owner_spawnable: bool,
    ) -> u8 {
        let _ = p;
        let now = ctx.now;
        if corpse.role == role::SCP_049_2 {
            if corpse.owner.is_none() || !flags.dead_zombie {
                return resurrect_error::TARGET_NULL;
            }
            if !corpse.attacker_handler {
                return resurrect_error::TARGET_INVALID;
            }
        } else {
            let marked = corpse.owner.is_some_and(|c| self.dead_targets.contains(&c));
            let max_age = if marked {
                TARGET_CORPSE_DURATION
            } else {
                HUMAN_CORPSE_DURATION
            };
            if now - corpse.creation_time > max_age {
                return resurrect_error::EXPIRED;
            }
            // PB1 IsResurrectableRole admits both humans and all flamingo role variants.
            if !is_human(corpse.role) && !crate::roles::is_flamingo(corpse.role) {
                return resurrect_error::TARGET_INVALID;
            }
            if corpse.owner.is_none() || flags.scp3114_conflict {
                return resurrect_error::TARGET_NULL;
            }
            if !owner_spawnable {
                return resurrect_error::TARGET_INVALID;
            }
        }
        match resurrections {
            n if n < MAX_RESURRECTIONS => resurrect_error::NONE,
            MAX_RESURRECTIONS => resurrect_error::MAX_REACHED,
            _ => resurrect_error::REFUSED,
        }
    }

    /// `RagdollAbilityBase.ServerValidateAny` + `Scp049ResurrectAbility.ServerValidateAny`: the
    /// corpse still exists, its owner is a spawnable spectator below the resurrection limit and
    /// SCP-049 is still close enough.
    fn validate_any(
        &self,
        me: &Me,
        corpses: &[Corpse],
        corpse_flags: &dyn Fn(u32) -> CorpseFlags,
        resurrections: &dyn Fn(ConnectionId) -> u32,
        owner_spawnable: &dyn Fn(ConnectionId) -> bool,
    ) -> bool {
        let Some(net_id) = self.resurrect_ragdoll else {
            return false;
        };
        let Some(corpse) = corpses.iter().find(|c| c.net_id == net_id) else {
            return false;
        };
        let Some(owner) = corpse.owner else {
            return false;
        };
        if sqr_distance(me.position, corpse.position) >= RESURRECT_RANGE_SQR {
            return false;
        }
        owner_spawnable(owner)
            && resurrections(owner) < MAX_RESURRECTIONS
            && !corpse_flags(net_id).scp3114_conflict
    }

    /// `RagdollAbilityBase.ServerProcessCmd` and `Scp049ResurrectAbility.ServerValidateBegin`.
    #[allow(clippy::too_many_arguments)]
    fn on_resurrect(
        &mut self,
        p: &Scp049Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        corpses: &[Corpse],
        corpse_flags: &dyn Fn(u32) -> CorpseFlags,
        resurrections: &dyn Fn(ConnectionId) -> u32,
        owner_spawnable: &dyn Fn(ConnectionId) -> bool,
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let net_id = r.read_u32()?;
        if net_id != 0 {
            // ReadNetworkBehaviour: the component index byte follows.
            let _component = r.read_u8()?;
        }
        if net_id == 0 {
            if self.resurrect_in_progress() {
                // ServerValidateCancel: resurrection may always be cancelled.
                self.resurrect_completion = 0.0;
                out.push(self.resurrect_rpc(p));
            }
            return Ok(());
        }
        if self.resurrect_in_progress() {
            return Ok(());
        }
        let Some(corpse) = corpses.iter().find(|c| c.net_id == net_id) else {
            return Ok(());
        };
        if sqr_distance(me.position, corpse.position) >= RESURRECT_RANGE_SQR {
            return Ok(());
        }
        self.resurrect_ragdoll = Some(net_id);
        let flags = corpse_flags(net_id);
        let count = corpse.owner.map_or(0, resurrections);
        let spawnable = corpse.owner.is_some_and(owner_spawnable);
        let error = self.check_begin_conditions(p, ctx, corpse, flags, count, spawnable);
        // `Scp049ResurrectAbility.ServerValidateBegin`: `ServerValidateAny` runs after
        // the begin checks and *unconditionally* replaces the error with TargetNull
        // when it fails (a corpse at MaxReached therefore reports TargetNull, not
        // MaxReached); with no plugin/event layer in between, that byte is what the
        // client receives.
        let error = if !self.validate_any(me, corpses, corpse_flags, resurrections, owner_spawnable)
        {
            resurrect_error::TARGET_NULL
        } else {
            error
        };
        if error != resurrect_error::NONE {
            self.resurrect_ragdoll = None;
            self.resurrect_error = error;
            out.push(self.resurrect_rpc(p));
            return Ok(());
        }
        self.resurrect_completion = ctx.now + RESURRECT_DURATION;
        out.push(self.resurrect_rpc(p));
        Ok(())
    }

    /// `Scp049ResurrectAbility.ServerComplete`: the reward, the role change, the ground check
    /// and the corpse's destruction. The session performs the role change and the shield reward.
    fn complete_resurrect(
        &mut self,
        ctx: &Context,
        me: &Me,
        corpses: &[Corpse],
        out: &mut Vec<Action>,
    ) {
        let Some(net_id) = self.resurrect_ragdoll else {
            return;
        };
        let Some(corpse) = corpses.iter().find(|c| c.net_id == net_id) else {
            return;
        };
        let Some(owner) = corpse.owner else {
            return;
        };
        let reward = self.dead_targets.contains(&owner);
        // Physics.Raycast(position, down, MaxRespawnGroundDistance, Default).
        let grounded = ctx.collisions.is_none_or(|c| {
            c.world
                .raycast(
                    me.position,
                    [0.0, -1.0, 0.0],
                    RESPAWN_GROUND_DISTANCE,
                    c.ground,
                )
                .is_some()
        });
        out.push(Action::Revive {
            net_id,
            owner,
            position: me.position,
            reward,
            override_position: !grounded,
        });
        let _ = RESURRECT_TARGET_REWARD; // applied by the session on Action::Revive { reward }.
    }

    /// `Scp049SenseAbility.ServerProcessKilledPlayer` (`Scp049DamageHandler.ApplyDamage` calls it
    /// on every SCP-049 when its damage kills).
    pub fn on_killed_player(
        &mut self,
        p: &Scp049Params,
        ctx: &Context,
        victim: ConnectionId,
        targets: &[Target],
        out: &mut Vec<Action>,
    ) {
        if self.sense_target == Some(victim) {
            self.dead_targets.insert(victim);
            self.special_zombies.insert(victim);
            self.sense_cooldown.trigger(SENSE_LOST_COOLDOWN, ctx.now);
            self.sense_target = None;
            out.push(self.sense_rpc(p, targets));
        }
    }

    /// `Scp049SenseAbility.OnRoleChanged`: a human or zombie role removes the dead target; a
    /// spectator becoming anything but a zombie removes the special zombie.
    pub fn on_role_changed(&mut self, conn: ConnectionId, prev: i8, new: i8) {
        if is_human(new) || new == role::SCP_049_2 {
            self.dead_targets.remove(&conn);
        }
        if prev == role::SPECTATOR && new != role::SCP_049_2 {
            self.special_zombies.remove(&conn);
        }
    }

    /// `ReferenceHub.OnPlayerRemoved` (`DeadZombies.Remove` is the session's).
    pub fn on_player_removed(&mut self, conn: ConnectionId) {
        self.dead_targets.remove(&conn);
        self.special_zombies.remove(&conn);
        if self.sense_target == Some(conn) {
            self.sense_target = None;
        }
    }

    /// The per-frame update: the sense target validation, Doctor's Call duration and the
    /// resurrection progress.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        p: &Scp049Params,
        ctx: &Context,
        me: &Me,
        targets: &[Target],
        corpses: &[Corpse],
        corpse_flags: &dyn Fn(u32) -> CorpseFlags,
        resurrections: &dyn Fn(ConnectionId) -> u32,
        owner_spawnable: &dyn Fn(ConnectionId) -> bool,
    ) -> Vec<Action> {
        let now = ctx.now;
        let mut out = Vec::new();
        // Scp049SenseAbility.Update.
        if let Some(conn) = self.sense_target {
            let target = targets.iter().find(|t| t.conn == conn);
            let valid = target.is_some_and(|t| {
                t.fpc && is_enemy_of_scps(t.team) && t.visible && !self.sense_duration.is_ready(now)
            });
            if !valid {
                self.server_lose_target(p, ctx, targets, &mut out);
            }
        }
        // Scp049CallAbility.ServerRefreshDuration.
        if self.call_triggered && self.call_duration.is_ready(now) {
            self.call_cooldown.trigger(CALL_COOLDOWN, now);
            self.call_triggered = false;
            out.push(self.call_rpc(p));
        }
        // RagdollAbilityBase.Update.
        if self.resurrect_in_progress() {
            if !self.validate_any(me, corpses, corpse_flags, resurrections, owner_spawnable) {
                self.resurrect_completion = 0.0;
                out.push(self.resurrect_rpc(p));
            } else if now >= self.resurrect_completion {
                self.complete_resurrect(ctx, me, corpses, &mut out);
                self.resurrect_completion = 0.0;
                out.push(self.resurrect_rpc(p));
            }
        }
        out
    }

    /// `RagdollIndicatorsBase.Update` + `OnRoleChanged`: the corpse list for the owner and the
    /// spectators. `spectators` are the connections that currently see a `SpectatorRole`.
    #[allow(clippy::too_many_arguments)]
    pub fn update_indicators(
        &mut self,
        p: &Scp049Params,
        ctx: &Context,
        corpses: &[Corpse],
        corpse_flags: &dyn Fn(u32) -> CorpseFlags,
        resurrections: &dyn Fn(ConnectionId) -> u32,
        owner_spawnable: &dyn Fn(ConnectionId) -> bool,
        owner: ConnectionId,
        spectators: &[ConnectionId],
    ) -> Vec<Action> {
        let mut out = Vec::new();
        let recipients = || {
            let mut list = spectators.to_vec();
            list.push(owner);
            list.sort_unstable();
            list.dedup();
            Recipients::Only(list)
        };
        // ServerCheckNew adds one corpse per frame; ServerRevalidateOld removes one.
        let to_add = corpses.iter().find(|c| {
            !self.indicators.contains(&c.net_id)
                && self.corpse_valid(p, ctx, c, corpse_flags, resurrections, owner_spawnable)
        });
        if let Some(corpse) = to_add {
            let net_id = corpse.net_id;
            self.indicators.insert(net_id);
            out.push(self.indicator_rpc(p, INDICATOR_ADD, net_id, recipients()));
        } else {
            let stale: Vec<u32> = self
                .indicators
                .iter()
                .copied()
                .filter(|id| {
                    corpses.iter().find(|c| c.net_id == *id).is_none_or(|c| {
                        !self.corpse_valid(p, ctx, c, corpse_flags, resurrections, owner_spawnable)
                    })
                })
                .collect();
            if let Some(&id) = stale.first() {
                self.indicators.remove(&id);
                out.push(self.indicator_rpc(p, INDICATOR_REMOVE, id, recipients()));
            }
        }
        out
    }

    /// `RagdollIndicatorsBase.ValidateRagdoll` for `Scp049ResurrectIndicators`: the resurrection
    /// conditions plus the `_showDelay` before a fresh corpse is shown.
    fn corpse_valid(
        &self,
        p: &Scp049Params,
        ctx: &Context,
        c: &Corpse,
        corpse_flags: &dyn Fn(u32) -> CorpseFlags,
        resurrections: &dyn Fn(ConnectionId) -> u32,
        owner_spawnable: &dyn Fn(ConnectionId) -> bool,
    ) -> bool {
        if ctx.now - c.creation_time <= f64::from(p.indicator_show_delay) {
            return false;
        }
        let flags = corpse_flags(c.net_id);
        let count = c.owner.map_or(0, resurrections);
        let spawnable = c.owner.is_some_and(owner_spawnable);
        self.check_begin_conditions(p, ctx, c, flags, count, spawnable) == resurrect_error::NONE
    }

    /// `RagdollIndicatorsBase.OnRoleChanged`: a full resync to a new spectator.
    pub fn indicators_resync(&self, p: &Scp049Params, to: ConnectionId) -> Action {
        self.indicator_rpc(p, INDICATOR_FULL_RESYNC, 0, Recipients::Only(vec![to]))
    }

    /// A `SubroutineMessage` from SCP-049's owner.
    #[allow(clippy::too_many_arguments)]
    pub fn on_command(
        &mut self,
        p: &Scp049Params,
        ctx: &Context,
        index: u8,
        payload: &[u8],
        me: &Me,
        targets: &[Target],
        corpses: &[Corpse],
        corpse_flags: &dyn Fn(u32) -> CorpseFlags,
        resurrections: &dyn Fn(ConnectionId) -> u32,
        owner_spawnable: &dyn Fn(ConnectionId) -> bool,
    ) -> Result<Vec<Action>, ReadError> {
        let mut r = NetworkReader::new(payload);
        let mut out = Vec::new();
        if index == p.attack {
            self.on_attack(p, ctx, &mut r, me, targets, &mut out)?;
        } else if index == p.sense {
            self.on_sense(p, ctx, &mut r, me, targets, &mut out)?;
        } else if index == p.call {
            self.on_call(p, ctx, &mut out);
        } else if index == p.resurrect {
            self.on_resurrect(
                p,
                ctx,
                &mut r,
                me,
                corpses,
                corpse_flags,
                resurrections,
                owner_spawnable,
                &mut out,
            )?;
        }
        Ok(out)
    }
}

/// The hume shield reward for resurrecting a sense `DeadTarget`
/// (`Scp049ResurrectAbility.ServerComplete`).
pub fn resurrect_reward() -> f32 {
    RESURRECT_TARGET_REWARD
}

/// `ZombieRole.SpawnObject`: the synced max health of a revived zombie — 600 for a sense target,
/// times `0.9` per previous resurrection, rounded to tens.
pub fn zombie_max_health(base_max: f32, special: bool, resurrections: u32) -> u16 {
    // `_specialMaxHp = 600`, `_revivesModifier = 0.9`.
    let mut max = if special { 600.0 } else { base_max };
    for _ in 0..resurrections {
        max *= 0.9;
    }
    ((max / 10.0).round() * 10.0).clamp(0.0, f32::from(u16::MAX)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::add;
    use crate::scp173::{DEFAULT_X_SCREEN_EDGE, x_screen_edge};

    static W: std::sync::LazyLock<Waypoints> = std::sync::LazyLock::new(Waypoints::default);

    fn params() -> Scp049Params {
        Scp049Params {
            indicators: 1,
            attack: 2,
            resurrect: 3,
            sense: 4,
            call: 5,
            status_effect_duration: 21.0,
            sense_dot_threshold: 0.88,
            sense_distance_threshold: 350.0,
            indicator_show_delay: 0.16,
        }
    }

    fn ctx(now: f64) -> Context<'static> {
        Context {
            waypoints: &W,
            collisions: None,
            fog_blocks_sight: None,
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
        }
    }

    fn target(conn: ConnectionId, position: Vec3) -> Target {
        Target {
            conn,
            player_id: conn + 1,
            team: 4,
            fpc: true,
            position,
            camera_position: add(position, [0.0, 0.628, 0.0]),
            radius: 0.36,
            x_screen_edge: x_screen_edge(16.0 / 9.0),
            recent: Bounds::point(position),
            cardiac_arrest: false,
            visible: true,
        }
    }

    fn corpse(net_id: u32, owner: ConnectionId, role_id: i8, creation: f64) -> Corpse {
        Corpse {
            net_id,
            owner: Some(owner),
            owner_player_id: owner + 1,
            role: role_id,
            position: [0.0, 0.0, 1.0],
            creation_time: creation,
            attacker_handler: true,
        }
    }

    fn no_flags(_: u32) -> CorpseFlags {
        CorpseFlags::default()
    }

    fn no_resurrections(_: ConnectionId) -> u32 {
        0
    }

    fn spawnable(_: ConnectionId) -> bool {
        true
    }

    fn cmd(s: &mut Scp049, p: &Scp049Params, index: u8, payload: &[u8], now: f64) -> Vec<Action> {
        s.on_command(
            p,
            &ctx(now),
            index,
            payload,
            &me(),
            &[target(5, [0.0, 0.9, 1.0])],
            &[corpse(90, 5, role::CLASS_D, now - 1.0)],
            &no_flags,
            &no_resurrections,
            &spawnable,
        )
        .unwrap()
    }

    #[test]
    fn attack_applies_cardiac_arrest_then_instakills() {
        let p = params();
        let mut s = Scp049::spawn();
        let mut payload = NetworkWriter::new();
        crate::fpc::write_player_id(&mut payload, 6);
        let out = cmd(&mut s, &p, p.attack, payload.as_bytes(), 1.0);
        assert!(out.contains(&Action::CardiacArrest {
            target: 5,
            duration: 21.0
        }));
        assert!(out.contains(&Action::Hitmarker));
        // The cooldown refuses a second attack.
        assert!(cmd(&mut s, &p, p.attack, payload.as_bytes(), 1.5).is_empty());
        // After the cooldown, a target already in cardiac arrest dies outright.
        let mut arrested = target(5, [0.0, 0.9, 1.0]);
        arrested.cardiac_arrest = true;
        let out = s
            .on_command(
                &p,
                &ctx(2.6),
                p.attack,
                payload.as_bytes(),
                &me(),
                &[arrested],
                &[],
                &no_flags,
                &no_resurrections,
                &spawnable,
            )
            .unwrap();
        assert!(out.contains(&Action::Damage {
            target: 5,
            damage: KILL,
            attack_type: scp049_attack::INSTAKILL,
        }));
    }

    #[test]
    fn attack_refuses_far_targets_and_wrong_states() {
        let p = params();
        let mut s = Scp049::spawn();
        let mut payload = NetworkWriter::new();
        crate::fpc::write_player_id(&mut payload, 6);
        let far = target(5, [0.0, 0.9, 3.0]);
        let out = s
            .on_command(
                &p,
                &ctx(1.0),
                p.attack,
                payload.as_bytes(),
                &me(),
                &[far],
                &[],
                &no_flags,
                &no_resurrections,
                &spawnable,
            )
            .unwrap();
        assert!(out.is_empty());
        // While resurrecting, the attack is refused.
        s.resurrect_completion = 10.0;
        let out = cmd(&mut s, &p, p.attack, payload.as_bytes(), 2.0);
        assert!(out.is_empty());
    }

    #[test]
    fn sense_marks_a_looked_at_target_and_loses_it_on_expiry() {
        let p = params();
        let mut s = Scp049::spawn();
        let mut payload = NetworkWriter::new();
        crate::fpc::write_player_id(&mut payload, 6);
        let out = cmd(&mut s, &p, p.sense, payload.as_bytes(), 1.0);
        assert!(s.sense_active());
        assert!(
            out.iter()
                .any(|a| matches!(a, Action::Rpc { index: 4, .. }))
        );
        // The duration runs out on the next update.
        let out = s.update(
            &p,
            &ctx(21.5),
            &me(),
            &[target(5, [0.0, 0.9, 1.0])],
            &[],
            &no_flags,
            &no_resurrections,
            &spawnable,
        );
        assert!(!s.sense_active());
        // `ServerLoseTarget` clears the channeled Duration (`AbilityCooldown.Clear`).
        assert_eq!(s.sense_duration, AbilityCooldown::default());
        assert!(
            out.iter()
                .any(|a| matches!(a, Action::Rpc { index: 4, .. }))
        );
        // The cooldown keeps the sense off for 25 s after the loss.
        assert!(cmd(&mut s, &p, p.sense, payload.as_bytes(), 30.0).is_empty());
    }

    #[test]
    fn sense_requires_a_clear_camera_to_camera_path_through_scp244_fog() {
        let p = params();
        let mut s = Scp049::spawn();
        let me = me();
        let targets = [target(5, [0.0, 0.9, 15.0])];
        let mut payload = NetworkWriter::new();
        crate::fpc::write_player_id(&mut payload, targets[0].player_id);
        let fog = |origin, destination| {
            assert_eq!(origin, me.camera.position);
            assert_eq!(destination, targets[0].camera_position);
            true
        };
        let blocked = Context {
            fog_blocks_sight: Some(&fog),
            ..ctx(1.0)
        };
        let mut out = Vec::new();
        s.on_sense(
            &p,
            &blocked,
            &mut NetworkReader::new(payload.as_bytes()),
            &me,
            &targets,
            &mut out,
        )
        .unwrap();
        assert!(!s.sense_active());
        assert!(out.is_empty());

        // With identical players and clear geometry, the ability works as soon as the fog clears.
        s.on_sense(
            &p,
            &ctx(2.0),
            &mut NetworkReader::new(payload.as_bytes()),
            &me,
            &targets,
            &mut out,
        )
        .unwrap();
        assert!(s.sense_active());
        assert_eq!(s.sense_target, Some(targets[0].conn));
        assert!(matches!(out.as_slice(), [Action::Rpc { index, .. }] if *index == p.sense));
    }

    #[test]
    fn sense_fail_triggers_the_short_cooldown() {
        let p = params();
        let mut s = Scp049::spawn();
        let mut payload = NetworkWriter::new();
        crate::fpc::write_player_id(&mut payload, 0);
        let out = cmd(&mut s, &p, p.sense, payload.as_bytes(), 1.0);
        assert!(!s.sense_active());
        assert_eq!(out.len(), 1);
        assert!(cmd(&mut s, &p, p.sense, payload.as_bytes(), 2.0).is_empty());
        assert!(!cmd(&mut s, &p, p.sense, payload.as_bytes(), 3.6).is_empty());
    }

    #[test]
    fn killed_sense_target_becomes_a_special_zombie() {
        let p = params();
        let mut s = Scp049::spawn();
        let mut payload = NetworkWriter::new();
        crate::fpc::write_player_id(&mut payload, 6);
        cmd(&mut s, &p, p.sense, payload.as_bytes(), 1.0);
        let mut out = Vec::new();
        s.on_killed_player(&p, &ctx(2.0), 5, &[target(5, [0.0, 0.9, 1.0])], &mut out);
        assert!(s.dead_targets.contains(&5));
        assert!(s.special_zombies.contains(&5));
        assert!(!s.sense_active());
        // The zombie's synced max health: 600 for the first revival, 540 for the second.
        assert_eq!(zombie_max_health(400.0, true, 0), 600);
        assert_eq!(zombie_max_health(400.0, true, 1), 540);
        assert_eq!(zombie_max_health(400.0, false, 0), 400);
        assert_eq!(zombie_max_health(400.0, false, 2), 320);
        // A human role clears the dead target; a spectator becoming a human also drops the
        // special zombie flag (Scp049SenseAbility.OnRoleChanged).
        s.on_role_changed(5, role::SPECTATOR, role::CLASS_D);
        assert!(!s.dead_targets.contains(&5));
        assert!(!s.special_zombies.contains(&5));
        // The real revival path keeps it: spectator -> zombie, zombie -> spectator.
        s.special_zombies.insert(5);
        s.on_role_changed(5, role::SPECTATOR, role::SCP_049_2);
        s.on_role_changed(5, role::SCP_049_2, role::SPECTATOR);
        assert!(s.special_zombies.contains(&5));
        s.on_role_changed(5, role::SPECTATOR, role::CLASS_D);
        assert!(!s.special_zombies.contains(&5));
    }

    #[test]
    fn call_runs_its_duration_then_cooldown() {
        let p = params();
        let mut s = Scp049::spawn();
        let out = cmd(&mut s, &p, p.call, &[], 1.0);
        assert_eq!(out.len(), 1);
        assert!(s.call_marker_shown(2.0));
        // Still active: a second command does nothing.
        assert!(cmd(&mut s, &p, p.call, &[], 2.0).is_empty());
        let out = s.update(
            &p,
            &ctx(21.5),
            &me(),
            &[],
            &[],
            &no_flags,
            &no_resurrections,
            &spawnable,
        );
        assert!(!s.call_marker_shown(21.5));
        assert_eq!(out.len(), 1);
        assert!(cmd(&mut s, &p, p.call, &[], 30.0).is_empty());
        assert!(!cmd(&mut s, &p, p.call, &[], 66.5).is_empty());
    }

    #[test]
    fn resurrection_completes_and_destroys_the_corpse() {
        let p = params();
        let mut s = Scp049::spawn();
        let mut payload = NetworkWriter::new();
        payload.write_u32(90).write_u8(0);
        let out = cmd(&mut s, &p, p.resurrect, payload.as_bytes(), 1.0);
        assert!(s.resurrect_in_progress());
        assert_eq!(out.len(), 1);
        let corpses = [corpse(90, 5, role::CLASS_D, 0.0)];
        let out = s.update(
            &p,
            &ctx(8.5),
            &me(),
            &[],
            &corpses,
            &no_flags,
            &no_resurrections,
            &spawnable,
        );
        assert!(!s.resurrect_in_progress());
        assert!(out.iter().any(|a| matches!(
            a,
            Action::Revive {
                owner: 5,
                net_id: 90,
                ..
            }
        )));
    }

    #[test]
    fn resurrection_refuses_expired_and_repeated_corpses() {
        let p = params();
        let mut s = Scp049::spawn();
        let mut payload = NetworkWriter::new();
        payload.write_u32(90).write_u8(0);
        // A 13 s old human corpse is expired (12 s without a sense mark).
        let old = [corpse(90, 5, role::CLASS_D, 0.0)];
        let out = s
            .on_command(
                &p,
                &ctx(13.0),
                p.resurrect,
                payload.as_bytes(),
                &me(),
                &[],
                &old,
                &no_flags,
                &no_resurrections,
                &spawnable,
            )
            .unwrap();
        assert!(!s.resurrect_in_progress());
        let rpc = out.iter().find_map(|a| match a {
            Action::Rpc {
                index: 3, payload, ..
            } => Some(payload.clone()),
            _ => None,
        });
        let payload = rpc.expect("error rpc");
        let mut r = NetworkReader::new(&payload);
        assert_eq!(r.read_u32().unwrap(), 0);
        assert_eq!(r.read_f64().unwrap(), 0.0);
        assert_eq!(r.read_u8().unwrap(), resurrect_error::EXPIRED);
        // Two resurrections already: `ServerValidateAny` fails on the limit and
        // unconditionally replaces the begin error with TargetNull.
        let out = s
            .on_command(
                &p,
                &ctx(1.0),
                p.resurrect,
                payload_empty_resurrect(90).as_slice(),
                &me(),
                &[],
                &[corpse(90, 5, role::CLASS_D, 0.0)],
                &no_flags,
                &|_| 2,
                &spawnable,
            )
            .unwrap();
        assert!(!s.resurrect_in_progress());
        assert!(!out.is_empty());
        let rpc = out.iter().find_map(|a| match a {
            Action::Rpc {
                index: 3, payload, ..
            } => Some(payload.clone()),
            _ => None,
        });
        let payload = rpc.expect("error rpc");
        let mut r = NetworkReader::new(&payload);
        assert_eq!(r.read_u32().unwrap(), 0);
        assert_eq!(r.read_f64().unwrap(), 0.0);
        assert_eq!(r.read_u8().unwrap(), resurrect_error::TARGET_NULL);
    }

    fn payload_empty_resurrect(net_id: u32) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        w.write_u32(net_id).write_u8(0);
        w.into_bytes()
    }

    #[test]
    fn resurrection_cancels_and_interrupts_on_walking_away() {
        let p = params();
        let mut s = Scp049::spawn();
        cmd(&mut s, &p, p.resurrect, &payload_empty_resurrect(90), 1.0);
        assert!(s.resurrect_in_progress());
        // The owner releases the key: a null ragdoll cancels.
        let mut cancel = NetworkWriter::new();
        cancel.write_u32(0);
        cmd(&mut s, &p, p.resurrect, cancel.as_bytes(), 2.0);
        assert!(!s.resurrect_in_progress());
        // Walking away interrupts an ongoing resurrection.
        cmd(&mut s, &p, p.resurrect, &payload_empty_resurrect(90), 3.0);
        let mut far_me = me();
        far_me.position = [10.0, 0.9, 0.0];
        let out = s.update(
            &p,
            &ctx(4.0),
            &far_me,
            &[],
            &[corpse(90, 5, role::CLASS_D, 2.0)],
            &no_flags,
            &no_resurrections,
            &spawnable,
        );
        assert!(!s.resurrect_in_progress());
        assert!(!out.is_empty());
    }

    #[test]
    fn zombie_corpse_needs_the_dead_zombie_record() {
        let p = params();
        let mut s = Scp049::spawn();
        let corpses = [corpse(90, 5, role::SCP_049_2, 0.0)];
        let out = s
            .on_command(
                &p,
                &ctx(1.0),
                p.resurrect,
                &payload_empty_resurrect(90),
                &me(),
                &[],
                &corpses,
                &no_flags,
                &no_resurrections,
                &spawnable,
            )
            .unwrap();
        assert!(!s.resurrect_in_progress());
        assert!(!out.is_empty());
        let flags = |_: u32| CorpseFlags {
            dead_zombie: true,
            ..Default::default()
        };
        let out = s
            .on_command(
                &p,
                &ctx(2.0),
                p.resurrect,
                &payload_empty_resurrect(90),
                &me(),
                &[],
                &corpses,
                &flags,
                &no_resurrections,
                &spawnable,
            )
            .unwrap();
        assert!(s.resurrect_in_progress());
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn scp3114_skin_conflict_refuses_or_cancels_resurrection() {
        let p = params();
        let mut s = Scp049::spawn();
        let corpses = [corpse(90, 5, role::CLASS_D, 0.0)];
        let conflict = |id| CorpseFlags {
            scp3114_conflict: id == 90,
            ..Default::default()
        };
        for (now, flags) in [
            (1.0, &conflict as &dyn Fn(u32) -> CorpseFlags),
            (2.0, &no_flags as &dyn Fn(u32) -> CorpseFlags),
        ] {
            s.on_command(
                &p,
                &ctx(now),
                p.resurrect,
                &payload_empty_resurrect(90),
                &me(),
                &[],
                &corpses,
                flags,
                &no_resurrections,
                &spawnable,
            )
            .unwrap();
            assert_eq!(s.resurrect_in_progress(), now == 2.0);
        }
        let out = s.update(
            &p,
            &ctx(3.0),
            &me(),
            &[],
            &corpses,
            &conflict,
            &no_resurrections,
            &spawnable,
        );
        assert!(!s.resurrect_in_progress());
        assert!(!out.iter().any(|a| matches!(a, Action::Revive { .. })));
    }

    #[test]
    fn indicators_add_and_remove_corpses() {
        let p = params();
        let mut s = Scp049::spawn();
        let corpses = [corpse(90, 5, role::CLASS_D, 0.0)];
        let out = s.update_indicators(
            &p,
            &ctx(1.0),
            &corpses,
            &no_flags,
            &no_resurrections,
            &spawnable,
            1,
            &[7],
        );
        assert_eq!(out.len(), 1);
        match &out[0] {
            Action::Rpc {
                index: 1,
                payload,
                to,
            } => {
                assert_eq!(payload[0], INDICATOR_ADD);
                assert_eq!(&payload[1..5], &90u32.to_le_bytes());
                assert!(
                    matches!(to, Recipients::Only(list) if list.contains(&7) && list.contains(&1))
                );
            }
            _ => panic!("expected an indicator rpc"),
        }
        // The corpse disappears: a remove follows.
        let out = s.update_indicators(
            &p,
            &ctx(2.0),
            &[],
            &no_flags,
            &no_resurrections,
            &spawnable,
            1,
            &[7],
        );
        assert_eq!(out.len(), 1);
        match &out[0] {
            Action::Rpc { payload, .. } => assert_eq!(payload[0], INDICATOR_REMOVE),
            _ => panic!("expected an indicator rpc"),
        }
    }

    #[test]
    fn sense_target_lost_when_its_owner_attacks_someone_else() {
        let p = params();
        let mut s = Scp049::spawn();
        let mut sense = NetworkWriter::new();
        crate::fpc::write_player_id(&mut sense, 6);
        cmd(&mut s, &p, p.sense, sense.as_bytes(), 1.0);
        assert!(s.sense_active());
        // Attack another player (player id 7, conn 6).
        let mut attack = NetworkWriter::new();
        crate::fpc::write_player_id(&mut attack, 7);
        let other = target(6, [0.0, 0.9, 1.0]);
        let out = s
            .on_command(
                &p,
                &ctx(2.0),
                p.attack,
                attack.as_bytes(),
                &me(),
                &[target(5, [0.0, 0.9, 30.0]), other],
                &[],
                &no_flags,
                &no_resurrections,
                &spawnable,
            )
            .unwrap();
        assert!(!s.sense_active());
        assert!(
            out.iter()
                .any(|a| matches!(a, Action::Rpc { index: 4, .. }))
        );
        let _ = DEFAULT_X_SCREEN_EDGE;
    }

    #[test]
    fn cooldown_reset_clears_sense_and_call() {
        let p = params();
        let mut s = Scp049::spawn();
        s.sense_cooldown.trigger(25.0, 100.0);
        s.call_cooldown.trigger(45.0, 100.0);
        assert!(s.sense_or_call_on_cooldown(101.0));
        let actions = s.sense_call_cooldown_reset_actions(&p, 101.0, 0);
        assert!(s.sense_cooldown.is_ready(101.0));
        assert!(s.call_cooldown.is_ready(101.0));
        assert!(!s.sense_or_call_on_cooldown(101.0));
        assert_eq!(actions, vec![s.sense_rpc(&p, &[]), s.call_rpc(&p)]);
    }
}
