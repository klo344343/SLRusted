//! Role spawnpoints: `RoomRoleSpawnpoint` (a grid of positions in a box placed in every matching
//! room), `BoundsRoleSpawnpoint` and the handlers human roles use (`StandardSpawnpointHandler`,
//! `RoundConsistentSpawnpointHandler`). Unseeded `UnityEngine.Random` calls are made with `rand`.

use std::collections::HashMap;

use rand::Rng;
use rand::seq::SliceRandom;
use serde::Deserialize;
use sl_mapgen::{Facility, SpawnedRoom};

use crate::motor::{FallDamage, Speeds};

/// `RoomRoleSpawnpoint.ExcludedRooms`: `HczCheckpointToEntranceZone`.
const EXCLUDED_ROOMS: [i32; 1] = [13];

#[derive(Clone, Debug, Deserialize)]
pub struct RoomSpawnpointData {
    pub room: i32,
    pub zone: i32,
    pub shape: i32,
    pub local_point: [f32; 3],
    pub look_angle: f32,
    pub angle_variation: f32,
    pub width: f32,
    pub length: f32,
    pub width_points: i32,
    pub length_points: i32,
    #[serde(default)]
    pub require_distance_from: Vec<i32>,
    #[serde(default)]
    pub distance_required: i32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SpawnpointHandlerData {
    pub script: String,
    pub spawnpoints: Vec<RoomSpawnpointData>,
}

/// A human role prefab (`roles.json` from `tools/asset-extract`).
#[derive(Clone, Debug, Deserialize)]
pub struct HumanRoleData {
    pub role: i32,
    pub team: i32,
    pub object: String,
    pub active: bool,
    pub spawnpoint_handler: Option<SpawnpointHandlerData>,
    /// FpcStandardScp: `_maxHealth`.
    #[serde(default)]
    pub max_health: Option<f32>,
    /// `IArmoredRole` SCPs: `_armorEfficacy`.
    #[serde(default)]
    pub armor_efficacy: Option<i32>,
    #[serde(default)]
    pub hume_shield: Option<HumeShieldData>,
    /// The `FirstPersonMovementModule`.
    #[serde(default)]
    pub movement: Option<MovementData>,
    /// The `BasicRagdoll` prefab.
    #[serde(default)]
    pub ragdoll: Option<RagdollPrefabData>,
    /// `SubroutineManagerModule.AllSubroutines` (`SyncIndex` - 1 order).
    #[serde(default)]
    pub subroutines: Vec<SubroutineData>,
    /// `HumanRole._roleColor` (`PlayerRoleBase.RoleColor`), RGBA floats.
    #[serde(default)]
    pub role_color: Option<[f32; 4]>,
    /// `Scp096CharacterModel.Head` in the model root's space (the face point).
    #[serde(default)]
    pub head_point: Option<[f32; 3]>,
    /// `Scp953Role.RegularDisguisedDamageScale`.
    #[serde(default)]
    pub disguised_damage_scale: Option<f32>,
    /// `Scp953Role.RoundStartDisguiseDamageScale`.
    #[serde(default)]
    pub round_start_disguised_damage_scale: Option<f32>,
}

/// A `FirstPersonMovementModule` and its `CharacterControllerSettingsPreset`.
#[derive(Clone, Debug, Deserialize)]
pub struct MovementData {
    pub script: String,
    #[serde(default)]
    pub crouch_speed: f32,
    #[serde(default)]
    pub sneak_speed: f32,
    pub walk_speed: f32,
    pub sprint_speed: f32,
    #[serde(default)]
    pub jump_speed: f32,
    /// The `FallDamageSettings` asset.
    #[serde(default)]
    pub fall_damage: Option<FallDamage>,
    #[serde(default = "default_radius")]
    pub radius: f32,
    #[serde(default = "default_height")]
    pub height: f32,
    /// `FirstPersonMovementModule.CrouchHeightRatio`.
    #[serde(default = "default_crouch_height_ratio")]
    pub crouch_height_ratio: f32,
    /// `CharacterControllerSettingsPreset.SlopeLimit`.
    #[serde(default = "default_slope_limit")]
    pub slope_limit: f32,
    /// `CharacterControllerSettingsPreset.StepOffset` and `SkinWidth`.
    #[serde(default = "default_step_offset")]
    pub step_offset: f32,
    #[serde(default = "default_skin_width")]
    pub skin_width: f32,
    /// `CharacterModel.Hitboxes`: the `HitboxType` of each.
    #[serde(default)]
    pub hitboxes: Vec<u8>,
    /// The model's hitbox colliders.
    #[serde(default)]
    pub model: Option<crate::hitboxes::ModelData>,
    #[serde(default)]
    pub footsteps: Option<FootstepData>,
    #[serde(default)]
    pub flamingo_relocation: Option<FlamingoRelocationData>,
    /// `Scp106MovementModule._stalkSpeed`: the speed while submerged.
    #[serde(default)]
    pub stalk_speed: Option<f32>,
}

/// Serialized `Scp1507Model` relocation thresholds.
#[derive(Clone, Debug, Deserialize)]
pub struct FlamingoRelocationData {
    pub(crate) min_position: f32,
    pub(crate) min_angle: f32,
    pub(crate) speed: f32,
}

/// `AnimatedCharacterModel` phase markers and the walk layer's forward blend samples.
#[derive(Clone, Debug, Deserialize)]
pub struct FootstepData {
    pub(crate) phases: Vec<f64>,
    pub(crate) range: f32,
    cycles: Vec<FootstepCycle>,
    #[serde(default)]
    speed_scale: Option<sl_mapgen::data::AnimationCurveData>,
}

#[derive(Clone, Debug, Deserialize)]
struct FootstepCycle {
    speed: f32,
    seconds: f32,
}

impl FootstepData {
    /// Approximate walk-layer duration from the forward clips and its `Speed` multiplier.
    pub(crate) fn cycle_seconds(&self, normalized_speed: f32) -> Option<f64> {
        let first = self.cycles.first()?;
        let last = self.cycles.last()?;
        let seconds = self
            .cycles
            .windows(2)
            .find(|pair| normalized_speed > pair[0].speed && normalized_speed <= pair[1].speed)
            .map_or_else(
                || {
                    if normalized_speed <= first.speed {
                        first.seconds
                    } else {
                        last.seconds
                    }
                },
                |pair| {
                    let t = (normalized_speed - pair[0].speed) / (pair[1].speed - pair[0].speed);
                    pair[0].seconds + (pair[1].seconds - pair[0].seconds) * t
                },
            );
        let speed_scale = sl_mapgen::curve::AnimationCurve::new(self.speed_scale.as_ref()?)
            .ok()?
            .evaluate(normalized_speed);
        let duration = seconds / speed_scale;
        (duration.is_finite() && duration > 0.0).then_some(f64::from(duration))
    }
}

fn default_radius() -> f32 {
    0.5
}

fn default_height() -> f32 {
    2.5
}

fn default_crouch_height_ratio() -> f32 {
    1.0
}

fn default_slope_limit() -> f32 {
    45.0
}

/// `CharacterControllerSettingsPreset` defaults.
fn default_step_offset() -> f32 {
    0.3
}

fn default_skin_width() -> f32 {
    0.08
}

/// A role's ragdoll prefab and the Transform offset it is spawned with.
#[derive(Clone, Debug, Deserialize)]
pub struct RagdollPrefabData {
    pub script: String,
    pub object: String,
    #[serde(default)]
    pub local_position: [f32; 3],
    #[serde(default = "identity")]
    pub local_rotation: [f32; 4],
    #[serde(default = "one")]
    pub local_scale: [f32; 3],
}

fn identity() -> [f32; 4] {
    [0.0, 0.0, 0.0, 1.0]
}

fn one() -> [f32; 3] {
    [1.0; 3]
}

/// A subroutine of an SCP role with its serialized fields (object references left out).
#[derive(Clone, Debug, Deserialize)]
pub struct SubroutineData {
    pub script: String,
    #[serde(default)]
    pub fields: serde_json::Value,
}

/// The data of a role's main prefab (no holiday variant).
pub fn base_role(roles: &[HumanRoleData], role: i32) -> Option<&HumanRoleData> {
    roles.iter().find(|r| {
        r.role == role
            && r.active
            && !r.object.contains("Halloween")
            && !r.object.contains("Christmas")
    })
}

/// Whether every base `Scp1507Role` has its model relocation thresholds.
pub fn has_flamingo_relocation_metadata(roles: &[HumanRoleData]) -> bool {
    use crate::roles::role;
    [
        role::FLAMINGO,
        role::ALPHA_FLAMINGO,
        role::ZOMBIE_FLAMINGO,
        role::NTF_FLAMINGO,
        role::CHAOS_FLAMINGO,
    ]
    .iter()
    .all(|&id| {
        base_role(roles, i32::from(id))
            .and_then(|r| r.movement.as_ref())
            .and_then(|m| m.flamingo_relocation.as_ref())
            .is_some()
    })
}

#[cfg(test)]
mod metadata_tests {
    use super::*;

    #[test]
    fn old_role_exports_report_missing_flamingo_relocation() {
        let ids = [
            crate::roles::role::FLAMINGO,
            crate::roles::role::ALPHA_FLAMINGO,
            crate::roles::role::ZOMBIE_FLAMINGO,
            crate::roles::role::NTF_FLAMINGO,
            crate::roles::role::CHAOS_FLAMINGO,
        ];
        let make = |with_metadata: bool| {
            ids.iter().map(|id| {
                let mut movement = serde_json::json!({"script":"movement", "walk_speed":1.0, "sprint_speed":1.0});
                if with_metadata { movement["flamingo_relocation"] = serde_json::json!({"min_position":0.5,"min_angle":15.0,"speed":5.0}); }
                serde_json::from_value::<HumanRoleData>(serde_json::json!({"role":id,"team":0,"object":"Flamingo","active":true,"spawnpoint_handler":null,"movement":movement})).unwrap()
            }).collect::<Vec<_>>()
        };
        assert!(!has_flamingo_relocation_metadata(&make(false)));
        let mut current = make(true);
        assert!(has_flamingo_relocation_metadata(&current));
        current.pop();
        assert!(!has_flamingo_relocation_metadata(&current));
    }
}

/// A `DynamicHumeShieldController`.
#[derive(Clone, Debug, Deserialize)]
pub struct HumeShieldData {
    #[serde(default)]
    pub script: String,
    pub curve: Option<sl_mapgen::data::AnimationCurveData>,
    pub regeneration_rate: f32,
    pub regeneration_cooldown: f32,
    #[serde(default)]
    pub shield_break_sound: bool,
}

impl HumeShieldData {
    pub(crate) fn dynamic(&self) -> bool {
        matches!(
            self.script.rsplit('.').next(),
            Some(
                "DynamicHumeShieldController"
                    | "PercentageHumeShieldController"
                    | "Scp106HumeShieldController"
                    | "Scp3114HumeShieldController"
                    | "ZombieShieldController"
            )
        )
    }

    pub(crate) fn percentage(&self) -> bool {
        self.script.ends_with(".PercentageHumeShieldController")
    }

    pub(crate) fn shield_over_health(&self, fraction: f32) -> Option<f32> {
        let curve = sl_mapgen::curve::AnimationCurve::new(self.curve.as_ref()?).ok()?;
        Some(curve.evaluate(fraction))
    }
}

/// What a role's stats start at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoleStats {
    pub max_health: f32,
    /// `ShieldOverHealth.Evaluate(1)` for hume shielded roles (the shield starts full).
    pub hume_shield: Option<f32>,
    /// The character controller.
    pub radius: f32,
    pub height: f32,
    /// `FirstPersonMovementModule.CrouchHeightRatio`.
    pub crouch_height_ratio: f32,
    /// `CharacterControllerSettingsPreset.SlopeLimit`.
    pub slope_limit: f32,
    pub step_offset: f32,
    pub skin_width: f32,
    /// SCP armor efficacy (every hitbox).
    pub armor: Option<i32>,
    /// The index in `CharacterModel.Hitboxes` of the first hitbox of each `HitboxType` (body,
    /// limb, head), 0 when the model has none.
    pub hitbox_index: [u8; 3],
    /// The movement module's speeds.
    pub speeds: Speeds,
    pub fall_damage: Option<FallDamage>,
    /// `PlayerRoleBase.RoleColor` (RGBA); `None` when not extracted.
    pub role_color: Option<[f32; 4]>,
}

impl RoleStats {
    /// `FpcStateProcessor`: the camera pivot above the position, standing.
    pub fn camera_height(&self) -> f32 {
        self.height / 2.0 - self.radius + 0.088
    }
}

/// `BoundsRoleSpawnpoint`: shuffled grid positions handed out in turn, and a yaw range.
#[derive(Clone, Debug)]
struct BoundsSpawnpoint {
    positions: Vec<[f32; 3]>,
    last_index: usize,
    rot_min: f32,
    rot_max: f32,
}

impl BoundsSpawnpoint {
    fn new(
        center: [f32; 3],
        size: [f32; 3],
        rot_min: f32,
        rot_max: f32,
        grid: [i32; 3],
        rng: &mut impl Rng,
    ) -> Self {
        // `new Bounds(center, size)` keeps the sign of the size.
        let min: [f32; 3] = std::array::from_fn(|i| center[i] - size[i] * 0.5);
        let max: [f32; 3] = std::array::from_fn(|i| center[i] + size[i] * 0.5);
        let step: [f32; 3] = std::array::from_fn(|i| 1.0 / grid[i] as f32);
        let mut all = Vec::new();
        for x in 0..grid[0] {
            for y in 0..grid[1] {
                for z in 0..grid[2] {
                    let t = [
                        step[0] * x as f32 + step[0] / 2.0,
                        step[1] * y as f32 + step[1] / 2.0,
                        step[2] * z as f32 + step[2] / 2.0,
                    ];
                    all.push(std::array::from_fn(|i| {
                        min[i] + (max[i] - min[i]) * t[i].clamp(0.0, 1.0)
                    }));
                }
            }
        }
        // PullRandomItem until empty: a random permutation.
        let mut positions = Vec::with_capacity(all.len());
        while !all.is_empty() {
            positions.push(all.swap_remove(rng.gen_range(0..all.len())));
        }
        Self {
            positions,
            last_index: 0,
            rot_min,
            rot_max,
        }
    }

    fn next(&mut self, rng: &mut impl Rng) -> Option<([f32; 3], f32)> {
        let rot = if self.rot_min < self.rot_max {
            rng.gen_range(self.rot_min..=self.rot_max)
        } else {
            self.rot_min
        };
        if self.positions.is_empty() {
            return None;
        }
        self.last_index += 1;
        if self.last_index >= self.positions.len() {
            self.last_index = 0;
        }
        Some((self.positions[self.last_index], rot))
    }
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

/// `Transform.rotation.eulerAngles.y` for a room (rooms only turn about Y).
fn yaw(q: [f32; 4]) -> f32 {
    let [x, y, z, w] = q;
    let a = (2.0 * (x * z + w * y))
        .atan2(1.0 - 2.0 * (x * x + y * y))
        .to_degrees();
    if a < -0.0001 { a + 360.0 } else { a }
}

/// `RoomRoleSpawnpoint` with its per-room spawnpoints (built for the current map).
#[derive(Clone, Debug)]
pub struct RoomSpawnpoint {
    rooms: Vec<BoundsSpawnpoint>,
}

impl RoomSpawnpoint {
    /// `RefreshSpawnpoints` + `FilterSpawnpointsByDistance`.
    pub fn new(data: &RoomSpawnpointData, facility: &Facility, rng: &mut impl Rng) -> Self {
        let matches = |r: &SpawnedRoom| {
            (data.room == 0 || r.name == data.room)
                && (data.zone == 0 || r.zone == data.zone)
                && (data.shape == 0 || r.shape == data.shape)
        };
        let mut rooms: Vec<BoundsSpawnpoint> = facility
            .rooms
            .iter()
            .filter(|r| matches(r) && !EXCLUDED_ROOMS.contains(&r.name))
            .map(|r| {
                let local = rotate(r.rotation, data.local_point);
                let center = std::array::from_fn(|i| r.position[i] + local[i]);
                let size = rotate(r.rotation, [data.width, 0.0, data.length]);
                let grid = rotate(
                    r.rotation,
                    [data.width_points as f32, 0.0, data.length_points as f32],
                );
                let grid = [
                    grid[0].abs().round_ties_even() as i32,
                    1,
                    grid[2].abs().round_ties_even() as i32,
                ];
                let look = yaw(r.rotation) + data.look_angle;
                BoundsSpawnpoint::new(
                    center,
                    size,
                    look - data.angle_variation,
                    look + data.angle_variation,
                    grid,
                    rng,
                )
            })
            .collect();
        if data.distance_required > 0 && !data.require_distance_from.is_empty() {
            let anchors: Vec<[f32; 3]> = facility
                .rooms
                .iter()
                .filter(|r| data.require_distance_from.contains(&r.name))
                .map(|r| r.position)
                .collect();
            let limit = (data.distance_required * data.distance_required) as f32;
            // Keeps the spawnpoints close to one of the anchors; sampling one advances it.
            rooms.retain_mut(|b| {
                b.next(rng).is_some_and(|(p, _)| {
                    anchors
                        .iter()
                        .any(|a| (0..3).map(|i| (a[i] - p[i]).powi(2)).sum::<f32>() < limit)
                })
            });
        }
        Self { rooms }
    }

    pub fn room_amount(&self) -> usize {
        self.rooms.len()
    }

    pub fn get(&mut self, rng: &mut impl Rng) -> Option<([f32; 3], f32)> {
        let n = self.rooms.len();
        if n == 0 {
            return None;
        }
        self.rooms[rng.gen_range(0..n)].next(rng)
    }

    pub fn get_in(&mut self, room: usize, rng: &mut impl Rng) -> Option<([f32; 3], f32)> {
        self.rooms.get_mut(room)?.next(rng)
    }
}

/// A role's spawnpoint handler for the current map.
#[derive(Clone, Debug)]
pub struct SpawnpointHandler {
    kind: HandlerKind,
    spawnpoints: Vec<RoomSpawnpoint>,
    /// `RoundConsistentSpawnpointHandler`: the room picked for the round.
    consistent: Option<(usize, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HandlerKind {
    Standard,
    RoundConsistent,
    /// `ConditionalSpawnpointHandler` (respawn waves): not ported yet.
    Unsupported,
}

impl SpawnpointHandler {
    pub fn new(data: &SpawnpointHandlerData, facility: &Facility, rng: &mut impl Rng) -> Self {
        let kind = match data.script.rsplit('.').next() {
            // ScpStandardSpawnpoint has a single RoomRoleSpawnpoint: the same thing.
            // Console changes use the standard fallback of ConditionalSpawnpointHandler;
            // respawn-wave conditions are handled separately when waves are implemented.
            Some("StandardSpawnpointHandler")
            | Some("ScpStandardSpawnpoint")
            | Some("ConditionalSpawnpointHandler") => HandlerKind::Standard,
            Some("RoundConsistentSpawnpointHandler") => HandlerKind::RoundConsistent,
            _ => HandlerKind::Unsupported,
        };
        let spawnpoints = data
            .spawnpoints
            .iter()
            .map(|s| RoomSpawnpoint::new(s, facility, rng))
            .collect();
        Self {
            kind,
            spawnpoints,
            consistent: None,
        }
    }

    /// `TryGetSpawnpoint`: a position and a yaw in degrees.
    pub fn get(&mut self, rng: &mut impl Rng) -> Option<([f32; 3], f32)> {
        let valid: Vec<usize> = (0..self.spawnpoints.len())
            .filter(|&i| self.spawnpoints[i].room_amount() > 0)
            .collect();
        let &pick = valid.choose(rng)?;
        match self.kind {
            HandlerKind::Standard => self.spawnpoints[pick].get(rng),
            HandlerKind::RoundConsistent => {
                let (sp, room) = *self.consistent.get_or_insert_with(|| {
                    // Random.Range(0, amount - 1): the last room is never picked.
                    let amount = self.spawnpoints[pick].room_amount() as i32;
                    (
                        pick,
                        if amount - 1 > 0 {
                            rng.gen_range(0..amount - 1) as usize
                        } else {
                            0
                        },
                    )
                });
                self.spawnpoints[sp].get_in(room, rng)
            }
            HandlerKind::Unsupported => None,
        }
    }
}

/// Spawnpoint handlers of every human role (base variants: no holiday is active), for one map.
pub struct RoleSpawnpoints {
    handlers: HashMap<i32, SpawnpointHandler>,
    teams: HashMap<i32, i32>,
    stats: HashMap<i32, RoleStats>,
    shields: HashMap<i32, HumeShieldData>,
    models: HashMap<i32, std::sync::Arc<crate::hitboxes::ModelHitboxes>>,
    footsteps: HashMap<i32, FootstepData>,
    flamingo_relocations: HashMap<i32, FlamingoRelocationData>,
    heads: HashMap<i32, [f32; 3]>,
}

impl RoleSpawnpoints {
    pub fn new(roles: &[HumanRoleData], facility: &Facility, rng: &mut impl Rng) -> Self {
        let mut handlers = HashMap::new();
        let mut teams = HashMap::new();
        let mut stats = HashMap::new();
        let mut models = HashMap::new();
        let mut footsteps = HashMap::new();
        let mut flamingo_relocations = HashMap::new();
        let mut shields = HashMap::new();
        let mut heads = HashMap::new();
        for r in roles.iter().filter(|r| {
            r.active && !r.object.contains("Halloween") && !r.object.contains("Christmas")
        }) {
            teams.insert(r.role, r.team);
            // Scp079Role is not an IHealthbarRole: no health, no character controller.
            if r.role == i32::from(crate::roles::role::SCP_079) {
                continue;
            }
            if let Some(m) = r
                .movement
                .as_ref()
                .and_then(|m| m.model.as_ref())
                .and_then(crate::hitboxes::ModelHitboxes::new)
            {
                models.insert(r.role, std::sync::Arc::new(m));
            }
            if let Some(data) = r.movement.as_ref().and_then(|m| m.footsteps.as_ref()) {
                footsteps.insert(r.role, data.clone());
            }
            if let Some(data) = r
                .movement
                .as_ref()
                .and_then(|m| m.flamingo_relocation.as_ref())
            {
                flamingo_relocations.insert(r.role, data.clone());
            }
            let hume_shield = r.hume_shield.as_ref().and_then(|shield| {
                shields.insert(r.role, shield.clone());
                shield.shield_over_health(1.0)
            });
            // HumanRole.MaxHealth is 100.
            stats.insert(
                r.role,
                RoleStats {
                    max_health: r.max_health.unwrap_or(100.0),
                    hume_shield,
                    radius: r.movement.as_ref().map_or(0.36, |m| m.radius),
                    height: r.movement.as_ref().map_or(1.8, |m| m.height),
                    crouch_height_ratio: r.movement.as_ref().map_or(1.0, |m| m.crouch_height_ratio),
                    slope_limit: r.movement.as_ref().map_or(45.0, |m| m.slope_limit),
                    step_offset: r.movement.as_ref().map_or(0.3, |m| m.step_offset),
                    skin_width: r.movement.as_ref().map_or(0.08, |m| m.skin_width),
                    armor: r.armor_efficacy,
                    hitbox_index: std::array::from_fn(|t| {
                        r.movement
                            .as_ref()
                            .and_then(|m| m.hitboxes.iter().position(|&h| h as usize == t))
                            .unwrap_or(0) as u8
                    }),
                    speeds: r.movement.as_ref().map_or(
                        Speeds {
                            crouch: 0.0,
                            sneak: 0.0,
                            walk: 0.0,
                            sprint: 0.0,
                            jump: 0.0,
                        },
                        |m| Speeds {
                            crouch: m.crouch_speed,
                            sneak: m.sneak_speed,
                            walk: m.walk_speed,
                            sprint: m.sprint_speed,
                            jump: m.jump_speed,
                        },
                    ),
                    fall_damage: r.movement.as_ref().and_then(|m| m.fall_damage),
                    role_color: r.role_color,
                },
            );
            if let Some(h) = &r.spawnpoint_handler {
                handlers.insert(r.role, SpawnpointHandler::new(h, facility, rng));
            }
            if let Some(head) = r.head_point {
                heads.insert(r.role, head);
            }
        }
        Self {
            handlers,
            teams,
            stats,
            shields,
            models,
            footsteps,
            flamingo_relocations,
            heads,
        }
    }

    /// The role's model hitboxes, when extracted.
    pub fn model(&self, role: i32) -> Option<&crate::hitboxes::ModelHitboxes> {
        self.models.get(&role).map(|m| m.as_ref())
    }

    pub(crate) fn footsteps(&self, role: i8) -> Option<&FootstepData> {
        self.footsteps.get(&i32::from(role))
    }

    pub(crate) fn flamingo_relocation(&self, role: i8) -> Option<&FlamingoRelocationData> {
        self.flamingo_relocations.get(&i32::from(role))
    }

    /// `Scp096CharacterModel.Head` in the model root's space, when extracted.
    pub fn head_point(&self, role: i32) -> Option<[f32; 3]> {
        self.heads.get(&role).copied()
    }

    /// `IHealthbarRole.MaxHealth` and the hume shield of a role; `None` for roles without a
    /// health bar (spectators...).
    pub fn stats(&self, role: i32) -> Option<RoleStats> {
        self.stats.get(&role).copied()
    }

    /// Test hook: lets a test remove the precomputed shield of a role. Not used by the game.
    #[doc(hidden)]
    pub fn stats_mut(&mut self, role: i32) -> Option<&mut RoleStats> {
        self.stats.get_mut(&role)
    }

    pub(crate) fn shield(&self, role: i8) -> Option<&HumeShieldData> {
        self.shields.get(&i32::from(role))
    }

    /// Drops a role's hume-shield curve so the "controller without a curve" state can be
    /// reproduced in tests (the old raw-`m_Curve` roles.json produced it).
    #[doc(hidden)]
    pub fn clear_hume_curve(&mut self, role: i8) {
        if let Some(s) = self.shields.get_mut(&i32::from(role)) {
            s.curve = None;
        }
    }

    pub fn team(&self, role: i32) -> Option<i32> {
        self.teams.get(&role).copied()
    }

    pub fn get(&mut self, role: i32, rng: &mut impl Rng) -> Option<([f32; 3], f32)> {
        self.handlers.get_mut(&role)?.get(rng)
    }
}
