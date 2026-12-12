//! SCP-1507 (`Scp1507Role` and its subroutines): the flamingo role family, the peck attack
//! (`Scp1507AttackAbility`), the vocalize/scream (`Scp1507VocalizeAbility`) and the swarm
//! (`Scp1507SwarmAbility`: flock size, regeneration and the speed boost). The tape-triggered
//! spawner (`Scp1507Spawner`) lives in the session adapter.
//!
//! The flamingo roles are seasonal (`IHolidayRole.TargetHolidays` = Christmas, AprilFools);
//! 14.2.9 compiles ActiveHoliday=None, so they only appear through the server's holiday
//! override. They are not `ISpawnableScp`: never picked at round start.

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};
use sl_net::ConnectionId;

use crate::damage::{Attacker, DamageHandler, Kind};
use crate::geometry::{Vec3, add, scale, sqr_distance, sub};
use crate::roles::role;
use crate::scp173::{Context, Recipients, Viewer};
use crate::spawnpoints::{HumanRoleData, base_role};
use crate::subroutines::{AbilityCooldown, TolerantAbilityCooldown};

/// `Scp1507AttackAbility` constants.
const PECK_BASE_COOLDOWN: f64 = 0.6;
const PECK_ATTACK_DISTANCE: f32 = 1.728;
const PECK_DOOR_DAMAGE: f32 = 20.0;
const PECK_SCP_MULTIPLIER: f32 = 2.0;
/// `Scp1507VocalizeAbility` constants.
const VOCALIZE_COOLDOWN: f64 = 5.0;
const VOCALIZE_CONCUSSION_DURATION: f32 = 2.0;
const VOCALIZE_CONCUSSION_MAX_DISTANCE_SQR: f32 = 9.0;
/// `Scp1507SwarmAbility` constants.
const SWARM_EFFECT_RANGE_SQR: f32 = 56.25;
const SWARM_REGEN_COMBAT_COOLDOWN: f32 = 0.7;
const SWARM_BASE_REGEN_RATE: f32 = 1.0;
const SWARM_ADJUST_SPEED: f32 = 0.6;
/// `Scp1507MovementModule.SpeedPerSwarmAlly` and its cap.
const SPEED_PER_ALLY: f32 = 0.2;
const SPEED_BOOST_CAP: f32 = 1.4;

/// `Scp1507DamageHandler` (`DamageHandlers.DefinedConstructors` index 15).
pub const SCP1507_DAMAGE_HANDLER: u8 = 15;
/// `DeathTranslations.Scp1507Peck`.
pub const TRANSLATION_SCP1507_PECK: u8 = 29;

/// SCP-1507's prefab data: subroutine sync indices and serialized settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Scp1507Params {
    pub attack: u8,
    pub peck_audio: u8,
    pub vocalize: u8,
    pub swarm: u8,
    pub peck_damage: f32,
    /// Alpha flamingo peck damage: its `Scp1507AttackAbility._damage` differs from
    /// the base role's in the 15.0 role registry (25 vs 20).
    pub alpha_peck_damage: f32,
    pub detection_radius: f32,
    pub detection_offset: f32,
}

impl Scp1507Params {
    pub fn from_roles(roles: &[HumanRoleData]) -> Option<Self> {
        let data = base_role(roles, role::FLAMINGO as i32)?;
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
        let attack = fields(".Scp1507AttackAbility")?;
        let peck_damage = float(&attack["_damage"])?;
        // The alpha variant carries its own `_damage`; fall back to the base
        // role's when the registry extract has no alpha entry.
        let alpha_peck_damage = base_role(roles, role::ALPHA_FLAMINGO as i32)
            .and_then(|alpha| {
                alpha
                    .subroutines
                    .iter()
                    .find(|s| s.script.ends_with(".Scp1507AttackAbility"))
            })
            .and_then(|s| float(&s.fields["_damage"]))
            .unwrap_or(peck_damage);
        Some(Self {
            attack: index(".Scp1507AttackAbility")?,
            peck_audio: index(".Scp1507PeckAudio")?,
            vocalize: index(".Scp1507VocalizeAbility")?,
            swarm: index(".Scp1507SwarmAbility")?,
            peck_damage,
            alpha_peck_damage,
            detection_radius: float(&attack["_detectionRadius"])?,
            detection_offset: float(&attack["_detectionOffset"])?,
        })
    }

    /// Peck damage for a flamingo variant (`Scp1507AttackAbility._damage`).
    pub fn peck_damage_for(&self, role: i8) -> f32 {
        if role == crate::roles::role::ALPHA_FLAMINGO {
            self.alpha_peck_damage
        } else {
            self.peck_damage
        }
    }
}

/// What the session does for SCP-1507.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Rpc {
        index: u8,
        payload: Vec<u8>,
        to: Recipients,
    },
    /// The peck's primary target damage (`Scp1507DamageHandler`, x2 vs SCPs).
    Damage {
        victim: ConnectionId,
        handler: DamageHandler,
    },
    /// `TryAttackDoor`: damage a breakable door or open an interactable one.
    DoorAttack { groups: Vec<u32> },
    /// `ServerScream`: Concussed on enemies within 3 m.
    Concuss { victims: Vec<ConnectionId> },
    /// `Scp1507Ragdoll.OnVocalize`: revival progress on nearby flamingo ragdolls.
    ReviveProgress { vocalizer: ConnectionId },
}

/// SCP-1507 itself as its abilities see it.
#[derive(Clone, Debug)]
pub struct Me {
    pub conn: ConnectionId,
    pub player_id: i32,
    pub net_id: u32,
    pub nickname: String,
    pub role: i8,
    pub team: i32,
    pub position: Vec3,
    pub camera: crate::geometry::Camera,
}

impl Me {
    fn attacker(&self) -> Attacker {
        Attacker {
            net_id: self.net_id,
            player_id: self.player_id,
            nickname: self.nickname.clone(),
            role: self.role,
            unit_name_id: 0,
        }
    }
}

/// The server-side state of one SCP-1507.
#[derive(Clone, Debug)]
pub struct Scp1507 {
    attack_cooldown: TolerantAbilityCooldown,
    attack_triggered: bool,
    last_attack_result: u8,
    vocalize_cooldown: AbilityCooldown,
    /// `Scp1507SwarmAbility._flockSize` and the smoothed `Multiplier`.
    pub flock_size: u8,
    multiplier: f32,
    regen_cooldown: f32,
    /// Whether this flamingo was revived (`AlreadyRevived`, half max health).
    pub revived: bool,
}

impl Scp1507 {
    pub fn spawn(revived: bool) -> Self {
        Self {
            attack_cooldown: TolerantAbilityCooldown::default(),
            attack_triggered: false,
            last_attack_result: crate::scp3114::attack_result::NONE,
            vocalize_cooldown: AbilityCooldown::default(),
            flock_size: 0,
            multiplier: 0.0,
            regen_cooldown: 0.0,
            revived,
        }
    }

    fn rpc(&self, index: u8, payload: Vec<u8>) -> Action {
        Action::Rpc {
            index,
            payload,
            to: Recipients::All,
        }
    }

    /// `Scp1507MovementModule.SpeedBoost`.
    pub fn speed_boost(&self) -> f32 {
        (f32::from(self.flock_size) * SPEED_PER_ALLY).min(SPEED_BOOST_CAP)
    }

    /// A `SubroutineMessage` from a SCP-1507.
    pub fn on_command(
        &mut self,
        p: &Scp1507Params,
        ctx: &Context,
        index: u8,
        payload: &[u8],
        me: &Me,
        viewers: &[Viewer],
    ) -> Result<Vec<Action>, ReadError> {
        let mut r = NetworkReader::new(payload);
        let mut out = Vec::new();
        if index == p.attack {
            self.on_attack(p, ctx, &mut r, me, viewers, &mut out)?;
        } else if index == p.vocalize {
            self.on_vocalize(p, ctx, me, viewers, &mut out);
        }
        Ok(out)
    }

    /// `Scp1507AttackAbility.ServerProcessCmd` (ScpAttackAbilityBase, SelfRepeating=false).
    fn on_attack(
        &mut self,
        p: &Scp1507Params,
        ctx: &Context,
        r: &mut NetworkReader,
        me: &Me,
        viewers: &[Viewer],
        out: &mut Vec<Action>,
    ) -> Result<(), ReadError> {
        let position = crate::waypoints::RelativePosition::read(r)?;
        let now = ctx.now;
        if position.waypoint == 0 {
            self.attack_triggered = true;
            out.push(self.rpc(p.attack, Vec::new()));
            return Ok(());
        }
        if !self.attack_cooldown.tolerant_is_ready(now) {
            return Ok(());
        }
        self.attack_triggered = false;
        let _rotation = [r.read_i8()?, r.read_i8()?, r.read_i8()?, r.read_i8()?];
        while r.remaining() > 0 {
            let _id = crate::fpc::read_player_id(r)?;
            let _pos = crate::waypoints::RelativePosition::read(r)?;
        }
        // Detect the primary target in the peck sphere, then the door raycast.
        let (primary, groups) = self.detect_peck(p, ctx, me, viewers);
        if let Some(victim) = primary {
            let victim_scp = viewers
                .iter()
                .find(|v| v.conn == victim)
                .is_some_and(|v| v.team == crate::roles::team::SCPS as i32);
            let base_damage = p.peck_damage_for(me.role);
            let damage = if victim_scp {
                base_damage * PECK_SCP_MULTIPLIER
            } else {
                base_damage
            };
            let handler = DamageHandler {
                attacker: Some(me.attacker()),
                damage,
                kind: Kind::Scp1507,
            };
            out.push(Action::Damage { victim, handler });
        } else if !groups.is_empty() {
            out.push(Action::DoorAttack { groups });
        }
        self.attack_cooldown.trigger(PECK_BASE_COOLDOWN, now);
        Ok(())
    }

    /// The peck detection: the sphere on Hitbox|Glass for the primary enemy, and the
    /// 1.728 m raycast for doors (`TryAttackDoor`).
    fn detect_peck(
        &self,
        p: &Scp1507Params,
        ctx: &Context,
        me: &Me,
        viewers: &[Viewer],
    ) -> (Option<ConnectionId>, Vec<u32>) {
        let origin = add(
            me.camera.position,
            scale(me.camera.forward(), p.detection_offset),
        );
        let radius = p.detection_radius;
        let mut best: Option<(f32, ConnectionId)> = None;
        for v in viewers {
            if !v.fpc || !crate::scp173::is_enemy_of_scps(v.team) {
                continue;
            }
            let closest = closest_point_on_capsule(origin, v.position, v.height, v.radius);
            if sqr_distance(origin, closest) > radius * radius {
                continue;
            }
            if let Some(c) = ctx.collisions
                && c.world
                    .linecast(me.camera.position, v.camera.position, c.attack)
            {
                continue;
            }
            let d = sqr_distance(me.camera.position, v.position);
            if best.is_none_or(|(b, _)| d < b) {
                best = Some((d, v.conn));
            }
        }
        let mut groups = Vec::new();
        if best.is_none()
            && let Some(c) = ctx.collisions
            && let Some(hit) = c.world.raycast(
                me.camera.position,
                me.camera.forward(),
                PECK_ATTACK_DISTANCE,
                c.world.layers().mask(&["Default", "Door", "Glass"]),
            )
            && hit.group != 0
        {
            groups.push(hit.group);
        }
        (best.map(|(_, c)| c), groups)
    }

    /// After the session dealt the peck damage: the result RPC and the peck audio.
    pub fn finish_attack(
        &mut self,
        p: &Scp1507Params,
        flags: u8,
        attacked_door: bool,
        missed: bool,
    ) -> Vec<Action> {
        let mut out = Vec::new();
        self.last_attack_result = flags;
        out.push(self.rpc(p.attack, vec![flags]));
        if attacked_door || missed {
            out.push(self.rpc(p.peck_audio, vec![attacked_door as u8]));
        }
        out
    }

    /// `Scp1507VocalizeAbility.ServerProcessCmd` / `ServerScream`.
    fn on_vocalize(
        &mut self,
        p: &Scp1507Params,
        ctx: &Context,
        me: &Me,
        viewers: &[Viewer],
        out: &mut Vec<Action>,
    ) {
        let now = ctx.now;
        if !self.vocalize_cooldown.is_ready(now) {
            return;
        }
        self.vocalize_cooldown.trigger(VOCALIZE_COOLDOWN, now);
        let victims: Vec<ConnectionId> = viewers
            .iter()
            .filter(|v| {
                v.fpc
                    && crate::roles::is_enemy(me.team, v.team)
                    && sqr_distance(me.position, v.position) <= VOCALIZE_CONCUSSION_MAX_DISTANCE_SQR
            })
            .map(|v| v.conn)
            .collect();
        if !victims.is_empty() {
            out.push(Action::Concuss { victims });
        }
        out.push(Action::ReviveProgress { vocalizer: me.conn });
        let mut w = NetworkWriter::new();
        self.vocalize_cooldown.write(&mut w);
        ctx.waypoints.relative(me.position).write(&mut w);
        out.push(self.rpc(p.vocalize, w.into_bytes()));
    }

    /// The frame update: the swarm's flock size, smoothed multiplier and regeneration.
    /// Returns the health to regenerate this frame (the session applies it).
    pub fn update(
        &mut self,
        p: &Scp1507Params,
        me: &Me,
        flamingos: &[(ConnectionId, i32, Vec3)],
        dt: f32,
    ) -> (Vec<Action>, f32) {
        let mut out = Vec::new();
        // ServerUpdateNearby + ServerUpdateFlock: two hops of same-team flamingos.
        let nearby: Vec<usize> = flamingos
            .iter()
            .enumerate()
            .filter(|(_, (_, team, pos))| {
                *team == me.team && sqr_distance(me.position, *pos) <= SWARM_EFFECT_RANGE_SQR
            })
            .map(|(i, _)| i)
            .collect();
        let mut flock: Vec<usize> = nearby.clone();
        for &i in &nearby {
            let (_, team, pos) = &flamingos[i];
            for (j, (_, t2, p2)) in flamingos.iter().enumerate() {
                if t2 == team
                    && sqr_distance(*pos, *p2) <= SWARM_EFFECT_RANGE_SQR
                    && !flock.contains(&j)
                {
                    flock.push(j);
                }
            }
        }
        let size = flock.len().saturating_sub(1).min(255) as u8;
        if size != self.flock_size {
            self.flock_size = size;
            out.push(self.rpc(p.swarm, vec![size]));
        }
        // UpdateMultiplier: MoveTowards the flock size.
        self.multiplier = crate::geometry::move_towards(
            self.multiplier,
            f32::from(self.flock_size),
            SWARM_ADJUST_SPEED * dt,
        );
        // ServerUpdateHealthRegen.
        let heal = if self.regen_cooldown >= SWARM_REGEN_COMBAT_COOLDOWN {
            self.regen_cooldown -= dt;
            0.0
        } else {
            self.multiplier * SWARM_BASE_REGEN_RATE * dt
        };
        (out, heal)
    }

    /// `Scp1507SwarmAbility.OnPlayerDamaged`: combat pauses the regeneration.
    pub fn on_damaged(&mut self) {
        self.regen_cooldown = SWARM_REGEN_COMBAT_COOLDOWN;
    }

    /// The vocalize concussion duration (the session enables the effect).
    pub fn concussion_duration() -> f32 {
        VOCALIZE_CONCUSSION_DURATION
    }

    /// The peck door damage.
    pub fn door_damage() -> f32 {
        PECK_DOOR_DAMAGE
    }
}

/// The closest point on an upright capsule to a query point.
fn closest_point_on_capsule(point: Vec3, center: Vec3, height: f32, radius: f32) -> Vec3 {
    let half_segment = (height / 2.0 - radius).max(0.0);
    let y = point[1].clamp(center[1] - half_segment, center[1] + half_segment);
    let axis_point = [center[0], y, center[2]];
    let d = sub(point, axis_point);
    let len = crate::geometry::length(d);
    if len <= radius {
        point
    } else {
        add(axis_point, scale(d, radius / len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_parse_from_roles() {
        let json = serde_json::json!({
            "role": role::FLAMINGO, "team": 7, "object": "Scp1507", "active": true,
            "subroutines": [
                {"script": "PlayerRoles.PlayableScps.Scp1507.Scp1507Indicators", "fields": {}},
                {"script": "PlayerRoles.PlayableScps.Scp1507.Scp1507SwarmAbility", "fields": {}},
                {"script": "PlayerRoles.PlayableScps.Scp1507.Scp1507HostileVision", "fields": {}},
                {"script": "PlayerRoles.PlayableScps.Scp1507.Scp1507AttackAbility",
                 "fields": {"_damage": 20.0, "_detectionRadius": 0.7, "_detectionOffset": 0.5}},
                {"script": "PlayerRoles.PlayableScps.Scp1507.Scp1507PeckAudio", "fields": {}},
                {"script": "PlayerRoles.PlayableScps.Scp1507.Scp1507VocalizeAbility", "fields": {}}
            ]
        });
        // The alpha variant's registry entry carries its own `_damage` (25 in 15.0).
        let alpha = serde_json::json!({
            "role": role::ALPHA_FLAMINGO, "team": 7, "object": "Scp1507Alpha", "active": true,
            "subroutines": [
                {"script": "PlayerRoles.PlayableScps.Scp1507.Scp1507AttackAbility",
                 "fields": {"_damage": 25.0, "_detectionRadius": 0.7, "_detectionOffset": 0.5}}
            ]
        });
        let roles: Vec<HumanRoleData> =
            serde_json::from_value(serde_json::json!([json, alpha])).unwrap();
        let p = Scp1507Params::from_roles(&roles).expect("params");
        assert_eq!(p.attack, 4);
        assert_eq!(p.peck_audio, 5);
        assert_eq!(p.vocalize, 6);
        assert_eq!(p.swarm, 2);
        assert_eq!(p.peck_damage, 20.0);
        assert_eq!(p.alpha_peck_damage, 25.0);
        assert_eq!(p.peck_damage_for(role::ALPHA_FLAMINGO), 25.0);
        assert_eq!(p.peck_damage_for(role::FLAMINGO), 20.0);
    }

    /// The alpha/base damage split at the real attack entry point: params parsed
    /// from registry-shaped role data drive `on_command`, and the resulting
    /// peck damage is 25 for the alpha flamingo and 20 for the base role.
    #[test]
    fn alpha_peck_damage_reaches_the_attack_entry_point() {
        let base = serde_json::json!({
            "role": role::FLAMINGO, "team": 7, "object": "Scp1507", "active": true,
            "subroutines": [
                {"script": "PlayerRoles.PlayableScps.Scp1507.Scp1507Indicators", "fields": {}},
                {"script": "PlayerRoles.PlayableScps.Scp1507.Scp1507SwarmAbility", "fields": {}},
                {"script": "PlayerRoles.PlayableScps.Scp1507.Scp1507HostileVision", "fields": {}},
                {"script": "PlayerRoles.PlayableScps.Scp1507.Scp1507AttackAbility",
                 "fields": {"_damage": 20.0, "_detectionRadius": 0.7, "_detectionOffset": 0.5}},
                {"script": "PlayerRoles.PlayableScps.Scp1507.Scp1507PeckAudio", "fields": {}},
                {"script": "PlayerRoles.PlayableScps.Scp1507.Scp1507VocalizeAbility", "fields": {}}
            ]
        });
        let alpha = serde_json::json!({
            "role": role::ALPHA_FLAMINGO, "team": 7, "object": "Scp1507Alpha", "active": true,
            "subroutines": [
                {"script": "PlayerRoles.PlayableScps.Scp1507.Scp1507AttackAbility",
                 "fields": {"_damage": 25.0, "_detectionRadius": 0.7, "_detectionOffset": 0.5}}
            ]
        });
        let roles: Vec<HumanRoleData> =
            serde_json::from_value(serde_json::json!([base, alpha])).unwrap();
        let p = Scp1507Params::from_roles(&roles).expect("params");

        let camera = crate::geometry::Camera {
            position: [0.0, 1.0, 0.0],
            yaw: 0.0,
            pitch: 0.0,
        };
        let victim_camera = crate::geometry::Camera {
            position: [0.0, 1.0, 0.5],
            yaw: 0.0,
            pitch: 0.0,
        };
        let viewer = Viewer {
            conn: 2,
            player_id: 2,
            team: crate::roles::team::FOUNDATION_FORCES as i32,
            fpc: true,
            position: [0.0, 1.0, 0.5],
            camera: victim_camera,
            x_screen_edge: 0.0,
            recent: crate::geometry::Bounds::point([0.0, 1.0, 0.5]),
            radius: 0.3,
            height: 1.8,
        };
        let waypoints = crate::waypoints::Waypoints::default();
        let ctx = Context {
            waypoints: &waypoints,
            collisions: None,
            now: 10.0,
        };
        // A peck command payload: a nonzero-waypoint position, then the
        // rotation quaternion bytes the attack command carries.
        let mut payload = NetworkWriter::new();
        crate::waypoints::RelativePosition {
            waypoint: 32,
            x: 0,
            y: 0,
            z: 0,
            out_of_range: false,
        }
        .write(&mut payload);
        for _ in 0..4 {
            payload.write_i8(0);
        }
        let peck_damage = |attacking_role: i8| {
            let me = Me {
                conn: 1,
                player_id: 1,
                net_id: 1,
                nickname: "flamingo".into(),
                role: attacking_role,
                team: crate::roles::team::FLAMINGOS as i32,
                position: [0.0, 1.0, 0.0],
                camera,
            };
            let mut attacker = Scp1507::spawn(false);
            let actions = attacker
                .on_command(
                    &p,
                    &ctx,
                    p.attack,
                    payload.as_bytes(),
                    &me,
                    std::slice::from_ref(&viewer),
                )
                .expect("peck command");
            actions
                .iter()
                .find_map(|action| match action {
                    Action::Damage { handler, .. } => Some(handler.damage),
                    _ => None,
                })
                .expect("peck must damage the victim in front")
        };
        assert_eq!(peck_damage(role::ALPHA_FLAMINGO), 25.0);
        assert_eq!(peck_damage(role::FLAMINGO), 20.0);
    }

    #[test]
    fn speed_boost_caps_at_seven_allies() {
        let mut s = Scp1507::spawn(false);
        s.flock_size = 3;
        assert!((s.speed_boost() - 0.6).abs() < 1e-6);
        s.flock_size = 10;
        assert!((s.speed_boost() - 1.4).abs() < 1e-6);
    }
}
