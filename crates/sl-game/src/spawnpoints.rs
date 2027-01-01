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
    #[serde(default)]
    pub conditional_spawnpoints: Vec<ConditionalSpawnpointData>,
}

/// Conditional role-reason metadata from the role prefab; older extracts contain
/// only standard points. Do not invent a sequence when a pack omits the metadata.
#[derive(Clone, Debug, Deserialize)]
pub struct ConditionalSpawnpointData {
    pub reason: u8,
    pub elevator_groups: Vec<i32>,
    pub bulkhead_names: Vec<String>,
    pub helicopter_count: usize,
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
    /// PB2 `CharacterControllerSettingsPreset.CameraOffset`, below capsule top.
    #[serde(default)]
    pub camera_offset: Option<f32>,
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
    /// `AntiWallclipSubcontroller` copy distances (only models carrying the
    /// subcontroller serialize it; today only SCP-953's reveal model has one).
    #[serde(default)]
    pub antiwallclip: Option<AntiwallclipData>,
    /// `Scp106Model` submerge/appear model-offset curves.
    #[serde(default)]
    pub submerge_curves: Option<SubmergeCurveData>,
    /// `Scp106MovementModule._stalkSpeed`: the speed while submerged.
    #[serde(default)]
    pub stalk_speed: Option<f32>,
    /// Scp096MovementModule._jumpSpeedRage.
    #[serde(default)]
    pub jump_speed_rage: Option<f32>,
}

/// Serialized `Scp1507Model` relocation thresholds.
#[derive(Clone, Debug, Deserialize)]
pub struct FlamingoRelocationData {
    pub(crate) min_position: f32,
    pub(crate) min_angle: f32,
    pub(crate) speed: f32,
}

/// `AntiWallclipSubcontroller` serialized copy distances.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
pub struct AntiwallclipData {
    pub forward: f32,
    pub back: f32,
}

/// `Scp106Model` serialized model-offset curves (Y over submerge progress).
#[derive(Clone, Debug, Deserialize)]
pub struct SubmergeCurveData {
    pub submerge: sl_mapgen::data::AnimationCurveData,
    pub appear: sl_mapgen::data::AnimationCurveData,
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
    fn role_camera_height_uses_pb2_preset_and_retains_legacy_fallback() {
        use crate::roles::{role, team};

        let mut data = serde_json::json!({
            "role": role::SCP_096, "team": team::SCPS, "object": "Test model", "active": true,
            "movement": {"script": "Scp096MovementModule", "height": 1.95, "radius": 0.36,
                         "walk_speed": 4.2, "sprint_speed": 7.5}
        });
        let runtime_height = |source| {
            let roles = [serde_json::from_value::<HumanRoleData>(source).unwrap()];
            RoleSpawnpoints::new(&roles, &Default::default(), &mut rand::thread_rng())
                .stats(i32::from(role::SCP_096))
                .unwrap()
                .camera_height()
        };
        let legacy = runtime_height(data.clone());
        assert!((legacy - 0.703).abs() < 1e-6);
        data["movement"]["camera_offset"] = serde_json::json!(0.20);
        let pb2 = runtime_height(data);
        assert!((pb2 - 0.775).abs() < 1e-6);
        assert!((pb2 - legacy - 0.072).abs() < 1e-6);
    }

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
    /// PB2 authored camera offset; earlier exports use the legacy formula.
    pub camera_offset: Option<f32>,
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
    /// `AntiWallclipSubcontroller` copy distances, when the model carries one.
    pub antiwallclip: Option<AntiwallclipData>,
}

impl RoleStats {
    /// `FirstPersonMovementModule.UpdateCameraOffset`: standing camera pivot.
    pub fn camera_height(&self) -> f32 {
        match self.camera_offset.filter(|offset| offset.is_finite()) {
            Some(offset) => self.height / 2.0 - offset,
            None => self.height / 2.0 - self.radius + 0.088,
        }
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
    conditional: Vec<ConditionalSpawnpointData>,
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
            conditional: data.conditional_spawnpoints.clone(),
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

/// One custom-world spawn pose: a world position and a yaw in degrees (the unit
/// `SpawnpointHandler::get` returns).
#[derive(Clone, Copy, Debug, Deserialize)]
pub struct CustomSpawnPose {
    pub position: [f32; 3],
    pub yaw: f32,
}

/// Operator-authored spawnpoints for a custom world without a generated facility
/// (`world/custom-spawnpoints.json` in the data folder):
/// `{ "fallback": {...}, "roles": { "<role id>": [{...}, ...] } }`. Roles without an entry
/// use the fallback; per-role lists cycle deterministically.
#[derive(Clone, Debug, Deserialize)]
pub struct CustomSpawnpoints {
    pub fallback: CustomSpawnPose,
    #[serde(default)]
    pub roles: HashMap<String, Vec<CustomSpawnPose>>,
}

impl CustomSpawnpoints {
    pub fn load(path: &std::path::Path) -> Result<Self, Box<dyn std::error::Error>> {
        let text = std::fs::read_to_string(path).map_err(|e| {
            format!(
                "{}: {e} (a disabled-generation world requires custom spawnpoints; \
                 see world/custom-spawnpoints.json in the data folder)",
                path.display()
            )
        })?;
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()).into())
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let custom: Self = serde_json::from_str(text).map_err(|e| e.to_string())?;
        custom.validate()?;
        Ok(custom)
    }

    fn validate(&self) -> Result<(), String> {
        let finite = |pose: &CustomSpawnPose| {
            pose.position.iter().all(|v| v.is_finite()) && pose.yaw.is_finite()
        };
        if !finite(&self.fallback) {
            return Err("fallback spawn pose must be finite".into());
        }
        for (role, poses) in &self.roles {
            match role.parse::<i32>() {
                Ok(id) if id >= 0 && id.to_string() == *role => {}
                _ => return Err(format!("role key {role:?} is not a canonical role id")),
            }
            if poses.is_empty() {
                return Err(format!("role {role} has no spawn poses"));
            }
            if !poses.iter().all(finite) {
                return Err(format!("role {role} has a non-finite spawn pose"));
            }
        }
        Ok(())
    }
}

/// Spawnpoint handlers of every human role (base variants: no holiday is active), for one map.
pub struct RoleSpawnpoints {
    handlers: HashMap<i32, SpawnpointHandler>,
    /// Custom-world spawnpoints replacing the room handlers when generation is disabled.
    custom: Option<CustomSpawnpoints>,
    custom_next: HashMap<i32, usize>,
    teams: HashMap<i32, i32>,
    stats: HashMap<i32, RoleStats>,
    shields: HashMap<i32, HumeShieldData>,
    models: HashMap<i32, std::sync::Arc<crate::hitboxes::ModelHitboxes>>,
    footsteps: HashMap<i32, FootstepData>,
    flamingo_relocations: HashMap<i32, FlamingoRelocationData>,
    heads: HashMap<i32, [f32; 3]>,
}

impl RoleSpawnpoints {
    /// Authored candidates for this role/reason only. A missing entry is a standard
    /// spawn (or an old extract); no synthetic Surface sequence is admitted.
    pub fn conditional_spawnpoints(
        &self,
        role: i32,
        reason: u8,
    ) -> Option<&ConditionalSpawnpointData> {
        self.handlers
            .get(&role)?
            .conditional
            .iter()
            .find(|row| row.reason == reason)
    }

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
                    camera_offset: r.movement.as_ref().and_then(|m| m.camera_offset),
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
                    antiwallclip: r.movement.as_ref().and_then(|m| m.antiwallclip),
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
            custom: None,
            custom_next: HashMap::new(),
            teams,
            stats,
            shields,
            models,
            footsteps,
            flamingo_relocations,
            heads,
        }
    }

    /// Replaces the room-based handlers with operator-authored custom-world spawnpoints.
    /// SCP-079 keeps the vanilla handling (parked by the session), so it never resolves here.
    pub fn with_custom_spawnpoints(mut self, custom: CustomSpawnpoints) -> Self {
        self.custom = Some(custom);
        self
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
        if let Some(custom) = &self.custom
            && role != i32::from(crate::roles::role::SCP_079)
        {
            // Listed roles always resolve; unlisted roles resolve only when a vanilla
            // handler exists for them. Handler-less roles (spectator-like) keep the
            // caller's position, exactly as the room-based path behaves.
            if let Some(poses) = custom
                .roles
                .get(&role.to_string())
                .filter(|poses| !poses.is_empty())
            {
                let next = self.custom_next.entry(role).or_insert(0);
                let pose = poses[*next % poses.len()];
                *next = next.wrapping_add(1);
                return Some((pose.position, pose.yaw));
            }
            if self.handlers.contains_key(&role) {
                let pose = custom.fallback;
                return Some((pose.position, pose.yaw));
            }
        }
        self.handlers.get_mut(&role)?.get(rng)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(role: i32, with_handler: bool) -> HumanRoleData {
        serde_json::from_value(serde_json::json!({
            "role": role,
            "team": 1,
            "object": "TestRole",
            "active": true,
            "spawnpoint_handler": with_handler.then_some(serde_json::json!({
                "script": "StandardSpawnpointHandler",
                "spawnpoints": [],
            })),
        }))
        .unwrap()
    }

    #[test]
    fn custom_spawnpoints_supply_fallback_and_role_points_without_rooms() {
        let roles = [
            role(1, true),
            role(2, false),
            role(3, true),
            role(i32::from(crate::roles::role::SCP_079), true),
        ];
        let mut spawnpoints =
            RoleSpawnpoints::new(&roles, &Facility::default(), &mut rand::thread_rng())
                .with_custom_spawnpoints(
                    CustomSpawnpoints::parse(
                        r#"{
                            "fallback": {"position": [1.0, 2.0, 3.0], "yaw": 90.0},
                            "roles": {"1": [
                                {"position": [4.0, 5.0, 6.0], "yaw": 10.0},
                                {"position": [7.0, 8.0, 9.0], "yaw": 20.0}
                            ]}
                        }"#,
                    )
                    .unwrap(),
                );
        let mut rng = rand::thread_rng();
        // Per-role points cycle deterministically; unlisted roles use the fallback.
        assert_eq!(spawnpoints.get(1, &mut rng), Some(([4.0, 5.0, 6.0], 10.0)));
        assert_eq!(spawnpoints.get(1, &mut rng), Some(([7.0, 8.0, 9.0], 20.0)));
        assert_eq!(spawnpoints.get(1, &mut rng), Some(([4.0, 5.0, 6.0], 10.0)));
        // Unlisted role with a vanilla handler resolves to the fallback; a handler-less
        // role (spectator-like) keeps the caller's position, as in the vanilla path.
        assert_eq!(spawnpoints.get(3, &mut rng), Some(([1.0, 2.0, 3.0], 90.0)));
        assert_eq!(spawnpoints.get(2, &mut rng), None);
        // SCP-079 keeps its vanilla park position handling in the session.
        assert_eq!(
            spawnpoints.get(i32::from(crate::roles::role::SCP_079), &mut rng),
            None
        );
    }

    #[test]
    fn custom_spawnpoints_reject_invalid_files() {
        // Missing fallback.
        assert!(CustomSpawnpoints::parse(r#"{"roles": {}}"#).is_err());
        // Empty per-role list.
        assert!(
            CustomSpawnpoints::parse(
                r#"{"fallback": {"position": [0.0, 0.0, 0.0], "yaw": 0.0}, "roles": {"1": []}}"#
            )
            .is_err()
        );
        // Unknown role id.
        assert!(CustomSpawnpoints::parse(
            r#"{"fallback": {"position": [0.0, 0.0, 0.0], "yaw": 0.0}, "roles": {"x": [{"position": [0.0, 0.0, 0.0], "yaw": 0.0}]}}"#
        )
        .is_err());
        // Non-canonical or negative role keys never match a lookup; reject them.
        for key in ["007", "+1", "-1"] {
            assert!(
                CustomSpawnpoints::parse(&format!(
                    r#"{{"fallback": {{"position": [0.0, 0.0, 0.0], "yaw": 0.0}}, "roles": {{"{key}": [{{"position": [0.0, 0.0, 0.0], "yaw": 0.0}}]}}}}"#
                ))
                .is_err(),
                "key {key}"
            );
        }
        // Non-finite coordinates (1e999 overflows f32/f64 parsing to infinity).
        assert!(
            CustomSpawnpoints::parse(
                r#"{"fallback": {"position": [1e999, 0.0, 0.0], "yaw": 0.0}}"#
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod conditional_data_tests {
    use super::*;
    #[test]
    fn conditional_spawn_data_preserves_reason_and_group_order() {
        let data: SpawnpointHandlerData = serde_json::from_value(serde_json::json!({
            "script":"ConditionalSpawnpointHandler",
            "spawnpoints":[],
            "conditional_spawnpoints":[
                {"reason":5,"elevator_groups":[21,22],"bulkhead_names":[],"helicopter_count":0},
                {"reason":3,"elevator_groups":[],"bulkhead_names":[],"helicopter_count":1}
            ]
        }))
        .unwrap();
        assert_eq!(data.conditional_spawnpoints[0].reason, 5);
        assert_eq!(data.conditional_spawnpoints[0].elevator_groups, [21, 22]);
        assert_eq!(data.conditional_spawnpoints[1].helicopter_count, 1);
        let old: SpawnpointHandlerData = serde_json::from_value(serde_json::json!({
            "script":"ConditionalSpawnpointHandler", "spawnpoints":[]
        }))
        .unwrap();
        assert!(old.conditional_spawnpoints.is_empty());
    }
}
