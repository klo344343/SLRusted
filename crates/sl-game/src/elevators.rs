//! Elevators (`ElevatorManager`, `ElevatorChamber`, `ElevatorDoor`, `ElevatorPanel`): one chamber
//! per group that has floor doors, spawned after the map. A panel sends the door interaction
//! command with the floor door (outside) or the chamber (inside) as its target; the chamber then
//! closes the door it stands at, travels and opens the next one. Clients move the chamber
//! themselves from its destination SyncVar; the server follows the same sequence for the doors
//! and for the chamber's waypoint (`ElevatorWaypoint`), which positions inside it are relative to.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;
use serde_json::json;
use sl_mapgen::curve::AnimationCurve;
use sl_mapgen::data::AnimationCurveData;
use sl_net::MirrorServer;
use sl_net::world::World;
use sl_proto::{ObjectTemplate, Schema, Templates};

use crate::collision::DoorPanelMap;
use crate::doors::Doors;
use crate::geometry::{Vec3, add, rotate};
use crate::objects::{instantiate, set_sync_var};
use crate::waypoints::Waypoints;

const CHAMBER: &str = "Interactables.Interobjects.ElevatorChamber";
/// 15.0 made `ElevatorChamber` abstract; concrete chamber prefabs carry a
/// subclass script instead. The chamber SyncVars live on the base class and
/// are flattened into each subclass template by the schema hierarchy.
const CHAMBER_SCRIPTS: [&str; 4] = [
    "Interactables.Interobjects.StandardElevatorChamber",
    "Interactables.Interobjects.MiniwaveElevatorChamber",
    "Interactables.Interobjects.DiagonalCargoElevatorChamber",
    CHAMBER,
];

fn chamber_script(template: &ObjectTemplate) -> Option<&'static str> {
    CHAMBER_SCRIPTS
        .iter()
        .find(|script| template.behaviour_index(script).is_some())
        .copied()
}
/// `ElevatorGroup` (schema.json).
pub mod group {
    pub const GATE_A01: i32 = 0;
    pub const GATE_B: i32 = 1;
    pub const LCZ_A01: i32 = 2;
    pub const LCZ_A02: i32 = 3;
    pub const LCZ_B01: i32 = 4;
    pub const LCZ_B02: i32 = 5;
    pub const NUKE_01: i32 = 6;
    pub const SCP_049: i32 = 7;
    pub const NUKE_02: i32 = 8;
    pub const SERVER_ROOM: i32 = 9;
    pub const GATE_A02: i32 = 10;
    pub const SCP_914: i32 = 11;
    pub const LCZ_C01: i32 = 12;
    pub const LCZ_C02: i32 = 13;
    pub const SZ_MINIWAVE_SPAWN_01: i32 = 14;
    pub const SZ_MINIWAVE_SPAWN_02: i32 = 15;
    pub const SZ_MINIWAVE_SPAWN_03: i32 = 16;
    pub const SZ_MINIWAVE_SPAWN_04: i32 = 17;
    pub const SZ_MINIWAVE_SPAWN_05: i32 = 18;
    pub const ALL: [i32; 19] = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18,
    ];
}

/// `ElevatorGroup`'s display name (`EnumUtils<ElevatorGroup>.Values[i].ToString()`).
pub fn group_name(group: i32) -> String {
    GROUP_NAMES
        .get(group.max(0) as usize)
        .map_or_else(|| group.to_string(), |name| (*name).to_owned())
}

/// `ElevatorGroup` names (`EnumUtils<ElevatorGroup>.Values`), by value.
pub const GROUP_NAMES: [&str; 19] = [
    "GateA01",
    "GateB",
    "LczA01",
    "LczA02",
    "LczB01",
    "LczB02",
    "Nuke01",
    "Scp049",
    "Nuke02",
    "ServerRoom",
    "GateA02",
    "Scp914",
    "LczC01",
    "LczC02",
    "SzMiniwaveSpawn01",
    "SzMiniwaveSpawn02",
    "SzMiniwaveSpawn03",
    "SzMiniwaveSpawn04",
    "SzMiniwaveSpawn05",
];

/// `ElevatorCommand.TryParseGroup`: a number that is a defined group, or a group name
/// ignoring case.
pub fn parse_group(text: &str) -> Option<i32> {
    if let Ok(value) = text.parse::<i32>() {
        return group::ALL.contains(&value).then_some(value);
    }
    GROUP_NAMES
        .iter()
        .position(|name| name.eq_ignore_ascii_case(text))
        .map(|index| index as i32)
}

/// `ElevatorPanel.GetHashFromHeight`: the id assigned to an outside panel after map generation.
pub(crate) fn exterior_panel_id(world_height: f32) -> u8 {
    (((world_height + 200.0).abs() * 0.3).round_ties_even() as i32 + 1) as u8
}

/// An inner chamber leaf animated by `_doorAnimator`, in chamber-root space. The path matches a
/// collider in `colliders.json`; the gate chambers' animated `MovingPart` has no collider and is
/// harmless here.
#[derive(Clone, Debug, Deserialize)]
pub struct ChamberPanel {
    pub path: String,
    pub delta: Vec3,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ChamberData {
    pub asset_id: u32,
    pub object: String,
    #[serde(default)]
    pub chamber_kind: String,
    pub door_panels: Vec<ChamberPanel>,
    pub bounds_center: Vec3,
    pub bounds_size: f32,
    pub bounds_height: f32,
    pub door_open_time: f32,
    pub door_close_time: f32,
    pub animation_time: f32,
    #[serde(default)]
    pub travel_time: f32,
    #[serde(default)]
    pub teleport_relative_time: f32,
    pub rotation_time: f32,
    pub lag_compensation: f32,
    /// Standard and Miniwave use one translation curve; DiagonalCargo uses a curve per shaft.
    #[serde(default)]
    pub translation_curve: Option<AnimationCurveData>,
    #[serde(default)]
    pub rotation_curve: Option<AnimationCurveData>,
    #[serde(default)]
    pub departure_translation_curve: Option<AnimationCurveData>,
    #[serde(default)]
    pub arrival_translation_curve: Option<AnimationCurveData>,
    #[serde(default)]
    pub bounds_length_scale: Option<f32>,
    #[serde(default)]
    pub spawnpoint_destination_level: Option<usize>,
}

#[derive(Clone, Debug, Deserialize)]
struct CustomChamber {
    group: i32,
    chamber: ChamberData,
}

/// `elevators.json` (from `tools/asset-extract`).
#[derive(Clone, Debug, Deserialize)]
pub struct ElevatorData {
    default: ChamberData,
    custom: Vec<CustomChamber>,
}

impl ElevatorData {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn parse(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|e| {
            if e.to_string().contains("missing field `door_panels`") {
                format!("outdated elevators.json: missing door_panels; regenerate it with tools/asset-extract/extract.py ... identities ({e})")
            } else {
                e.to_string()
            }
        })
    }

    fn chamber(&self, group: i32) -> &ChamberData {
        self.custom
            .iter()
            .find(|c| c.group == group)
            .map_or(&self.default, |c| &c.chamber)
    }
}

#[cfg(test)]
mod data_tests {
    use super::ElevatorData;

    #[test]
    fn outdated_elevator_data_reports_regeneration() {
        let error =
            ElevatorData::parse(r#"{"default":{"asset_id":0,"object":"test"},"custom":[]}"#)
                .unwrap_err();
        assert!(error.contains("missing door_panels"), "{error}");
        assert!(error.contains("regenerate"), "{error}");
    }
}

/// `ElevatorChamber.ElevatorSequence`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sequence {
    StartingSequence,
    DoorClosing,
    MovingAway,
    Arriving,
    DoorOpening,
    Ready,
}

/// Expected stock-client material, derived from the chamber phase and the target door's locks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelDisplay {
    Locked,
    Floor(usize),
    MovingUp,
    MovingDown,
}

fn panel_display_for(
    sequence: Sequence,
    going_up: bool,
    destination: usize,
    locks: u16,
) -> PanelDisplay {
    if matches!(sequence, Sequence::DoorOpening | Sequence::Ready) {
        if locks != 0 {
            PanelDisplay::Locked
        } else {
            PanelDisplay::Floor(destination)
        }
    } else if going_up {
        PanelDisplay::MovingUp
    } else {
        PanelDisplay::MovingDown
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct FloorDoor {
    net_id: u32,
    /// World positions of the chamber's stop and the shaft's ends, and the door's rotation.
    target: Vec3,
    top: Vec3,
    bottom: Vec3,
    rotation: [f32; 4],
    local_scale: Vec3,
}

impl FloorDoor {
    fn shaft_end(&self, towards_top: bool) -> Vec3 {
        if towards_top { self.top } else { self.bottom }
    }
}

#[derive(Clone, Debug)]
struct Chamber {
    group: i32,
    net_id: u32,
    template: ObjectTemplate,
    waypoint: u8,
    data: ChamberData,
    // Miniwave caches the spawnpoint floor's scale, not that of the current destination.
    bounds_size: Vec3,
    doors: Vec<FloorDoor>,
    destination: usize,
    last_set: Option<usize>,
    last_arrived: Option<usize>,
    queued: Option<usize>,
    sequence: Sequence,
    started: f64,
    /// How far the inner chamber door is open (0 closed, 1 open), for its animated colliders.
    door_progress: f32,
    /// `ElevatorChamber.DynamicAdminLock`: every floor but the destination is locked with
    /// the AdminCommand reason and follows the chamber.
    dynamic_lock: bool,
    going_up: bool,
    pending_relocation: bool,
    position: Vec3,
    rotation: [f32; 4],
}

/// `Quaternion.Lerp`: normalized linear interpolation along the shorter arc.
fn qlerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let t = t.clamp(0.0, 1.0);
    let d: f32 = (0..4).map(|i| a[i] * b[i]).sum();
    let sign = if d < 0.0 { -1.0 } else { 1.0 };
    let q: [f32; 4] = std::array::from_fn(|i| a[i] + (b[i] * sign - a[i]) * t);
    let m = q.iter().map(|c| c * c).sum::<f32>().sqrt();
    if m < 1e-9 { a } else { q.map(|c| c / m) }
}

fn lerp(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn inverse_lerp(a: f32, b: f32, v: f32) -> f32 {
    if a == b {
        0.0
    } else {
        ((v - a) / (b - a)).clamp(0.0, 1.0)
    }
}

fn evaluate(curve: &AnimationCurveData, t: f32) -> f32 {
    AnimationCurve::new(curve).map_or(t, |c| c.evaluate(t))
}

fn evaluate_opt(curve: &Option<AnimationCurveData>, t: f32) -> f32 {
    curve.as_ref().map_or(t, |c| evaluate(c, t))
}

impl ChamberData {
    fn phase_duration(&self, arriving: bool) -> f32 {
        // 14.x stored a duration per half. 15.0 stores the whole trip and its split point.
        if self.teleport_relative_time <= 0.0 || self.travel_time <= 0.0 {
            return (self.animation_time - self.lag_compensation).max(0.01);
        }
        let fraction = if arriving {
            1.0 - self.teleport_relative_time
        } else {
            self.teleport_relative_time
        };
        ((self.travel_time - self.lag_compensation) * fraction).max(0.01)
    }

    fn travel_pose(
        &self,
        last: FloorDoor,
        dest: FloorDoor,
        going_up: bool,
        arriving: bool,
        f: f32,
    ) -> (Vec3, [f32; 4]) {
        let door = if arriving { dest } else { last };
        let shaft_end = door.shaft_end(going_up != arriving);
        if self.chamber_kind == "Interactables.Interobjects.DiagonalCargoElevatorChamber" {
            // DiagonalCargo.Path.Sample: both paths start at their floor door's target.
            // The arrival curve itself goes from 1 to 0; never mirror it or blend door rotations.
            let curve = if arriving {
                &self.arrival_translation_curve
            } else {
                &self.departure_translation_curve
            };
            let t = curve
                .as_ref()
                .and_then(|c| AnimationCurve::new(c).ok())
                .map_or(if arriving { 1.0 - f } else { f }, |c| c.evaluate(f));
            return (lerp(door.target, shaft_end, t), door.rotation);
        }
        let position = if arriving {
            lerp(
                shaft_end,
                door.target,
                evaluate_opt(&self.translation_curve, f),
            )
        } else {
            let t = 1.0 - evaluate_opt(&self.translation_curve, 1.0 - f);
            lerp(door.target, shaft_end, t)
        };
        // 15.0 `StandardElevatorChamber.GetTargetRotation`: one window over the
        // whole trip by AbsoluteProgress (elapsed since MovingAway / _travelTime),
        // not the 14.x per-half mapping. Legacy extracts keep the old mapping.
        let r = if self.travel_time > 0.0 && self.rotation_time < 0.5 {
            let trip = (self.travel_time - self.lag_compensation).max(0.01);
            let split = self.teleport_relative_time.clamp(0.0, 1.0);
            let elapsed = trip
                * if arriving {
                    split + f * (1.0 - split)
                } else {
                    f * split
                };
            inverse_lerp(
                self.rotation_time,
                1.0 - self.rotation_time,
                elapsed / self.travel_time,
            )
        } else {
            inverse_lerp(
                self.rotation_time,
                2.0 - self.rotation_time,
                if arriving { f + 1.0 } else { f },
            )
        };
        (
            position,
            qlerp(
                last.rotation,
                dest.rotation,
                evaluate_opt(&self.rotation_curve, r),
            ),
        )
    }

    fn waypoint_size(&self, doors: &[FloorDoor]) -> Vec3 {
        let Some(length_scale) = self.bounds_length_scale else {
            return [self.bounds_size, self.bounds_height, self.bounds_size];
        };
        // Miniwave caches localScale from the spawn handler's configured arrival floor.
        // Existing 15.0 extracts omit the level; all five stock groups use the same level-1 prefab.
        let level = self.spawnpoint_destination_level.unwrap_or(1);
        let [x, y, z] = doors.get(level).map_or([0.0; 3], |d| d.local_scale);
        [
            self.bounds_size * (x * length_scale),
            self.bounds_height * y,
            self.bounds_size * z,
        ]
    }
}

impl Chamber {
    fn ready_for_input(&self) -> bool {
        self.sequence == Sequence::Ready && self.queued.is_none()
    }

    /// `ElevatorChamber.UpdateDynamicLock`: apply it on arrival or an explicit admin toggle.
    fn sync_dynamic_lock(&self, world: &mut World, doors: &mut Doors) {
        for (i, door) in self.doors.iter().enumerate() {
            let locked = self.dynamic_lock && i != self.destination;
            doors.change_lock(
                world,
                door.net_id,
                crate::doors::lock::ADMIN_COMMAND,
                locked,
            );
        }
    }

    fn next_level(&self) -> usize {
        (self.destination + 1) % self.doors.len()
    }

    /// `ElevatorChamber.SetInnerDoor`: the leaves stay open through `StartingSequence`, close
    /// while `DoorClosing`, remain shut through the travel and open again at `DoorOpening`. The
    /// original uses the same `_doorAnimator` bool, whose clips last `_doorCloseTime` and
    /// `_doorOpenTime`, so the collider progress follows those serialized timings.
    fn inner_door_progress(&self, elapsed: f32) -> f32 {
        match self.sequence {
            Sequence::Ready | Sequence::StartingSequence => 1.0,
            Sequence::DoorClosing => {
                1.0 - (elapsed / self.data.door_close_time.max(f32::EPSILON)).clamp(0.0, 1.0)
            }
            Sequence::MovingAway | Sequence::Arriving => 0.0,
            Sequence::DoorOpening => {
                (elapsed / self.data.door_open_time.max(f32::EPSILON)).clamp(0.0, 1.0)
            }
        }
    }
}

/// What the server knows of the elevators.
#[derive(Default)]
pub struct Elevators {
    data: Option<ElevatorData>,
    /// Floor doors by group (`ElevatorDoor.GetDoorsForGroup`, ascending by stop height).
    doors: BTreeMap<i32, Vec<FloorDoor>>,
    chambers: Vec<Chamber>,
    relocations: Vec<ChamberRelocation>,
}

/// The two halves of a ride are in different shafts. The change of origin is discontinuous.
pub(crate) struct ChamberRelocation {
    pub net_id: u32,
    pub offset: Vec3,
}

/// A chamber's gameplay pose and the waypoint followed by its passengers.
#[derive(Clone, Copy)]
pub(crate) struct ChamberFrame {
    pub group: i32,
    pub net_id: u32,
    pub waypoint: u8,
    pub position: Vec3,
    pub rotation: [f32; 4],
    pub sequence: Sequence,
    pub destination: usize,
}

impl Elevators {
    pub fn new(data: ElevatorData) -> Self {
        Self {
            data: Some(data),
            ..Default::default()
        }
    }

    /// Registers the elevator doors of a spawned map object.
    pub fn add_door(
        &mut self,
        net_id: u32,
        template: &ObjectTemplate,
        position: Vec3,
        rotation: [f32; 4],
    ) {
        for b in &template.behaviours {
            let Some(e) = &b.elevator else {
                continue;
            };
            let at = |local: [f32; 3]| add(position, rotate(rotation, local));
            let door = FloorDoor {
                net_id,
                target: at(e.target_position),
                top: at(e.top_position),
                bottom: at(e.bottom_position),
                rotation,
                local_scale: template.local_scale,
            };
            // ElevatorDoor.Awake: inserted before the first door with a higher stop.
            let list = self.doors.entry(e.group).or_default();
            let index = list
                .iter()
                .position(|d| door.target[1] < d.target[1])
                .unwrap_or(list.len());
            list.insert(index, door);
        }
    }

    pub fn chamber_count(&self) -> usize {
        self.chambers.len()
    }

    /// `ElevatorManager.SpawnAllChambers`: a chamber for every group with doors, in group order;
    /// each takes the next free waypoint id (`ElevatorWaypoint.ServerAssignId`, from 1) and
    /// `Start` picks a random floor.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_chambers(
        &mut self,
        schema: &Schema,
        templates: &Templates,
        world: &mut World,
        server: &mut MirrorServer,
        rng: &mut impl rand::Rng,
        now: f64,
    ) -> Vec<String> {
        let mut warnings = Vec::new();
        let Some(data) = &self.data else {
            return warnings;
        };
        for (&group, doors) in &self.doors {
            if doors.is_empty() {
                continue;
            }
            let chamber = data.chamber(group).clone();
            let Some(template) = templates.prefabs.get(&chamber.asset_id) else {
                warnings.push(format!(
                    "no template for elevator chamber {}",
                    chamber.object
                ));
                continue;
            };
            // Miniwave/DiagonalCargo chambers carry no extracted internal panel
            // in identities (their panel/resizer structure differs); the panel
            // check only applies to standard chambers until that rework.
            if (chamber.chamber_kind.is_empty()
                || chamber.chamber_kind.ends_with("StandardElevatorChamber"))
                && !template
                    .colliders
                    .iter()
                    .any(|c| c.elevator_panel.as_ref().is_some_and(|p| p.internal))
            {
                warnings.push(format!("elevator chamber {} has no extracted internal panel; regenerate data/world/identities.json", chamber.object));
            }
            let waypoint = self.chambers.len() as u8 + 1;
            let mut object = instantiate(template);
            object.position = template.local_position;
            object.rotation = template.local_rotation;
            for (name, value) in [
                ("AssignedGroup", json!(group)),
                ("_waypointId", json!(waypoint)),
            ] {
                let result = match chamber_script(template) {
                    Some(script) => {
                        set_sync_var(schema, template, &mut object, script, name, value)
                    }
                    None => Err(crate::objects::ObjectError::MissingComponent(
                        template.object.clone(),
                        CHAMBER.into(),
                    )),
                };
                if let Err(e) = result {
                    warnings.push(format!("elevator chamber: {e}"));
                }
            }
            let net_id = world.spawn(server, object, None, now);
            let destination = rng.gen_range(0..doors.len());
            let first = doors[destination];
            self.chambers.push(Chamber {
                group,
                net_id,
                template: template.clone(),
                waypoint,
                bounds_size: chamber.waypoint_size(doors),
                data: chamber,
                doors: doors.clone(),
                destination,
                last_set: None,
                last_arrived: None,
                queued: None,
                sequence: Sequence::Ready,
                started: now,
                door_progress: 1.0,
                dynamic_lock: false,
                going_up: false,
                pending_relocation: false,
                position: first.target,
                rotation: first.rotation,
            });
        }
        // Start: the destination SyncVar of each chamber.
        for i in 0..self.chambers.len() {
            let level = self.chambers[i].destination;
            self.set_destination_var(schema, world, i, level);
        }
        warnings
    }

    fn set_destination_var(&self, schema: &Schema, world: &mut World, index: usize, level: usize) {
        let c = &self.chambers[index];
        if let Some(object) = world.get_mut(c.net_id)
            && let Some(script) = chamber_script(&c.template)
        {
            let _ = set_sync_var(
                schema,
                &c.template,
                object,
                script,
                "_syncDestinationLevel",
                json!(level),
            );
        }
    }

    /// The chamber a door interaction targets: a floor door's group's chamber (only while its
    /// door is unlocked) or a chamber itself.
    fn chamber_for(&self, net_id: u32) -> Option<(usize, Option<u32>)> {
        if let Some(i) = self.chambers.iter().position(|c| c.net_id == net_id) {
            return Some((i, None));
        }
        self.chambers
            .iter()
            .position(|c| c.doors.iter().any(|d| d.net_id == net_id))
            .map(|i| (i, Some(net_id)))
    }

    /// Diagnostic equivalent of ElevatorPanel.RefreshPanel. The stock client derives
    /// this material locally from the destination and ActiveLocks; there is no material RPC.
    pub fn panel_display(&self, world: &World, doors: &Doors, net_id: u32) -> Option<PanelDisplay> {
        let (index, floor_door) = self.chamber_for(net_id)?;
        let c = &self.chambers[index];
        let door = floor_door.or_else(|| c.doors.get(c.destination).map(|d| d.net_id))?;
        Some(panel_display_for(
            c.sequence,
            c.going_up,
            c.destination,
            doors.locks(world, door),
        ))
    }

    /// Whether a door interaction is about an elevator.
    pub fn handles(&self, net_id: u32) -> bool {
        self.chamber_for(net_id).is_some()
    }

    /// `ElevatorDoor.ServerInteract` / `ElevatorChamber.ServerInteract`: the chamber goes to the
    /// next floor when it is ready and its destination door is unlocked. Returns whether it set
    /// off.
    #[allow(clippy::too_many_arguments)]
    pub fn interact(
        &mut self,
        schema: &Schema,
        world: &mut World,
        doors: &Doors,
        net_id: u32,
        player: Vec3,
        collider_id: Option<u8>,
        now: Option<f64>,
        trace: bool,
    ) -> bool {
        let Some((i, floor_door)) = self.chamber_for(net_id) else {
            return false;
        };
        let c = &self.chambers[i];
        // `ElevatorPanel.AssignChamber` makes the panel target the floor door or the moving
        // chamber. Resolve the actual collider id and transform its verification point.
        let internal_point = |id| {
            let panel = c.template.colliders.iter().find(|entry| {
                entry.collider_id == id && entry.elevator_panel.as_ref().is_some_and(|p| p.internal)
            })?;
            let local =
                std::array::from_fn(|axis| panel.point[axis] * c.template.local_scale[axis]);
            Some(add(c.position, rotate(c.rotation, local)))
        };
        let selected = collider_id.or_else(|| match floor_door {
            Some(door) => doors.nearest_interaction_id(door, player),
            None => c
                .template
                .colliders
                .iter()
                .filter(|entry| entry.elevator_panel.as_ref().is_some_and(|p| p.internal))
                .filter_map(|entry| {
                    internal_point(entry.collider_id).map(|point| (entry.collider_id, point))
                })
                .min_by(|a, b| {
                    crate::geometry::sqr_distance(player, a.1)
                        .total_cmp(&crate::geometry::sqr_distance(player, b.1))
                })
                .map(|(id, _)| id),
        });
        let near = selected.and_then(|id| match floor_door {
            Some(door) => doors.interaction_point(door, id),
            None => internal_point(id),
        });
        let Some(near) = near else {
            if trace {
                eprintln!(
                    "interact trace: elevator target={net_id} collider={collider_id:?} chamber={} reason=unknown_collider",
                    c.net_id
                );
            }
            return false;
        };
        let distance = (0..3)
            .map(|k| (player[k] - near[k]).powi(2))
            .sum::<f32>()
            .sqrt();
        let floor_locks = floor_door.map_or(0, |d| doors.locks(world, d));
        let destination_locks = doors.locks(world, c.doors[c.destination].net_id);
        let reason = if distance > crate::doors::MAX_DISTANCE {
            "out_of_reach"
        } else if floor_locks != 0 {
            "floor_locked"
        } else if !c.ready_for_input() {
            "not_ready"
        } else if destination_locks != 0 {
            "destination_locked"
        } else {
            "accepted"
        };
        if trace {
            let verification_point = Some(near);
            let verification_distance = verification_point.map(|point| {
                (0..3)
                    .map(|k| (player[k] - point[k]).powi(2))
                    .sum::<f32>()
                    .sqrt()
            });
            let wire = |name| {
                let component = c.template.behaviour_index(chamber_script(&c.template)?)?;
                let index = c.template.behaviours[component].sync_var_index(name)?;
                let object = world.get(c.net_id)?;
                Some(
                    object
                        .components
                        .get(component)?
                        .state()
                        .sync_vars
                        .get(index)
                        .to_vec(),
                )
            };
            eprintln!(
                "interact trace: elevator target={net_id} dispatch_now={now:?} chamber={} group={} current={:?} target_level={} phase={:?} phase_elapsed={:?} ready={} queued={:?} floor_locks={floor_locks:#06x} destination_locks={destination_locks:#06x} distance={distance:.3} point={near:?} verification_point={verification_point:?} verification_distance={verification_distance:?} player={player:?} cooldown=none wire_group={:?} wire_destination={:?} wire_waypoint={:?} expected_panel={:?} reason={reason}",
                c.net_id,
                c.group,
                c.last_arrived,
                c.destination,
                c.sequence,
                now.map(|time| time - c.started),
                c.ready_for_input(),
                c.queued,
                wire("AssignedGroup"),
                wire("_syncDestinationLevel"),
                wire("_waypointId"),
                self.panel_display(world, doors, net_id)
            );
        }
        if reason != "accepted" {
            return false;
        }
        let next = c.next_level();
        self.chambers[i].destination = next;
        self.set_destination_var(schema, world, i, next);
        true
    }

    /// `ElevatorChamber.ServerLockAllDoors` for the group's chamber: every floor door.
    pub fn lock_group(
        &self,
        world: &mut World,
        doors: &mut Doors,
        group: i32,
        reason: u16,
        state: bool,
    ) {
        for c in self.chambers.iter().filter(|c| c.group == group) {
            for d in &c.doors {
                doors.change_lock(world, d.net_id, reason, state);
            }
        }
    }

    /// The group's chamber's `DestinationLevel`.
    pub fn destination(&self, group: i32) -> Option<usize> {
        self.chambers
            .iter()
            .find(|c| c.group == group)
            .map(|c| c.destination)
    }

    /// `ElevatorChamber.IsReadyForUserInput` of the group's chamber.
    pub fn chamber_ready(&self, group: i32) -> bool {
        self.chambers
            .iter()
            .find(|c| c.group == group)
            .is_some_and(|c| c.ready_for_input())
    }

    /// `ElevatorChamber.NextLevel` of the group's chamber.
    pub fn next_level(&self, group: i32) -> Option<usize> {
        self.chambers
            .iter()
            .find(|c| c.group == group)
            .map(|c| c.next_level())
    }

    /// The group's floor doors: (net id, stop position).
    pub fn group_doors(&self, group: i32) -> Vec<(u32, Vec3)> {
        self.doors
            .get(&group)
            .map(|doors| doors.iter().map(|d| (d.net_id, d.target)).collect())
            .unwrap_or_default()
    }

    /// `ElevatorChamber.ServerSetDestination` for the group's chamber: a busy chamber queues the
    /// level when `allow_queueing`.
    pub fn set_destination(
        &mut self,
        schema: &Schema,
        world: &mut World,
        group: i32,
        level: usize,
        allow_queueing: bool,
    ) {
        let Some(i) = self
            .chambers
            .iter()
            .position(|c| c.group == group && level < c.doors.len())
        else {
            return;
        };
        let c = &mut self.chambers[i];
        if c.sequence == Sequence::Ready || !allow_queueing {
            c.destination = level;
            c.queued = None;
            self.set_destination_var(schema, world, i, level);
        } else {
            c.queued = Some(level);
        }
    }

    /// The start of `UpdateDestination`: a queued level is taken once the chamber is ready.
    pub fn apply_queued(&mut self, schema: &Schema, world: &mut World) {
        for i in 0..self.chambers.len() {
            let c = &mut self.chambers[i];
            if c.sequence != Sequence::Ready {
                continue;
            }
            let Some(level) = c.queued.take() else {
                continue;
            };
            c.destination = level;
            self.set_destination_var(schema, world, i, level);
        }
    }

    /// `ElevatorChamber.Update` of every chamber: the destination, the sequence and the movement;
    /// floor doors open and close through `doors`, and the chamber waypoints follow.
    pub fn update(
        &mut self,
        world: &mut World,
        doors: &mut Doors,
        waypoints: &mut Waypoints,
        now: f64,
    ) {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::ELEVATORS);
        for c in &mut self.chambers {
            // UpdateDestination.
            if c.last_set != Some(c.destination) {
                let dest = c.doors[c.destination];
                match c.last_arrived {
                    Some(last) => {
                        doors.set_open(world, c.doors[last].net_id, false);
                        c.going_up = c.doors[last].target[1] < dest.target[1];
                        c.sequence = Sequence::StartingSequence;
                        c.started = now;
                    }
                    None => {
                        doors.set_open(world, dest.net_id, true);
                        c.position = dest.target;
                        c.rotation = dest.rotation;
                        c.last_arrived = Some(c.destination);
                        c.sequence = Sequence::Ready;
                        if c.dynamic_lock {
                            c.sync_dynamic_lock(world, doors);
                        }
                    }
                }
                c.last_set = Some(c.destination);
            }
            let elapsed = (now - c.started) as f32;
            let lag = c.data.lag_compensation;
            match c.sequence {
                Sequence::StartingSequence if elapsed >= lag => {
                    c.sequence = Sequence::DoorClosing;
                    c.started = now;
                }
                Sequence::DoorClosing if elapsed >= c.data.door_close_time => {
                    c.sequence = Sequence::MovingAway;
                    c.started = now;
                }
                Sequence::MovingAway | Sequence::Arriving => {
                    let arriving = c.sequence == Sequence::Arriving;
                    let dest = c.doors[c.destination];
                    let last = c.doors[c.last_arrived.unwrap_or(c.destination)];
                    let f = (elapsed / c.data.phase_duration(arriving)).clamp(0.0, 1.0);
                    let (position, rotation) =
                        c.data.travel_pose(last, dest, c.going_up, arriving, f);
                    if arriving {
                        let from = dest.shaft_end(!c.going_up);
                        if std::mem::take(&mut c.pending_relocation) {
                            self.relocations.push(ChamberRelocation {
                                net_id: c.net_id,
                                offset: std::array::from_fn(|i| from[i] - c.position[i]),
                            });
                        }
                        if f >= 1.0 {
                            doors.set_open(world, dest.net_id, true);
                            c.last_arrived = Some(c.destination);
                            if c.dynamic_lock {
                                c.sync_dynamic_lock(world, doors);
                            }
                            c.sequence = Sequence::DoorOpening;
                            c.started = now;
                        }
                    } else if f >= 1.0 {
                        c.sequence = Sequence::Arriving;
                        c.started = now;
                        c.pending_relocation = true;
                    }
                    c.position = position;
                    c.rotation = rotation;
                }
                Sequence::DoorOpening if elapsed >= c.data.door_open_time + lag => {
                    c.sequence = Sequence::Ready;
                }
                _ => {}
            }
            c.door_progress = c.inner_door_progress((now - c.started) as f32);
            // RelativeBounds of the chamber for its waypoint.
            waypoints.set_movable(
                c.waypoint,
                c.position,
                c.rotation,
                c.data.bounds_center,
                c.bounds_size,
            );
        }
    }

    /// `ElevatorChamber.TryGetChamber`: the group has a spawned chamber.
    pub fn has_chamber(&self, group: i32) -> bool {
        self.chambers.iter().any(|c| c.group == group)
    }

    /// `ElevatorChamber.DynamicAdminLock` of the group's chamber.
    pub fn dynamic_lock(&self, group: i32) -> Option<bool> {
        self.chambers
            .iter()
            .find(|c| c.group == group)
            .map(|c| c.dynamic_lock)
    }

    /// `ElevatorChamber.DynamicAdminLock` setter (`ElevatorLockCommand`'s dynamic lock).
    pub fn set_dynamic_lock(
        &mut self,
        world: &mut World,
        doors: &mut Doors,
        group: i32,
        state: bool,
    ) {
        let Some(c) = self.chambers.iter_mut().find(|c| c.group == group) else {
            return;
        };
        c.dynamic_lock = state;
        c.sync_dynamic_lock(world, doors);
    }

    /// `ElevatorDoor.GetDoorsForGroup(group).Count`.
    pub fn level_count(&self, group: i32) -> usize {
        self.doors.get(&group).map_or(0, Vec::len)
    }

    /// The group's chamber index (0-based, in spawn order).
    pub fn chamber_index(&self, group: i32) -> Option<usize> {
        self.chambers.iter().position(|c| c.group == group)
    }

    /// Every chamber's net id and prefab name (its collision body).
    pub fn chamber_prefabs(&self) -> Vec<(u32, String)> {
        self.chambers
            .iter()
            .map(|c| (c.net_id, c.data.object.clone()))
            .collect()
    }

    /// The inner-door leaves of every spawned chamber, keyed by the chamber's net id so
    /// `build_collisions` can animate the leaves of its body only (never the whole model).
    pub fn chamber_panel_motions(&self) -> DoorPanelMap {
        self.chambers
            .iter()
            .map(|c| {
                (
                    c.net_id,
                    c.data
                        .door_panels
                        .iter()
                        .map(|p| (p.path.clone(), p.delta, [0.0; 3]))
                        .collect(),
                )
            })
            .collect()
    }

    /// Every chamber's net id, position and rotation.
    pub fn chamber_poses(&self) -> impl Iterator<Item = (u32, Vec3, [f32; 4])> + '_ {
        self.chambers
            .iter()
            .map(|c| (c.net_id, c.position, c.rotation))
    }

    pub(crate) fn chamber_frames(&self) -> impl Iterator<Item = ChamberFrame> + '_ {
        self.chambers.iter().map(|c| ChamberFrame {
            group: c.group,
            net_id: c.net_id,
            waypoint: c.waypoint,
            position: c.position,
            rotation: c.rotation,
            sequence: c.sequence,
            destination: c.destination,
        })
    }

    pub(crate) fn take_relocations(&mut self) -> impl Iterator<Item = ChamberRelocation> + '_ {
        self.relocations.drain(..)
    }

    pub(crate) fn chamber_waypoints(&self) -> impl Iterator<Item = (u32, u8, Vec3, Vec3)> + '_ {
        self.chambers
            .iter()
            .map(|c| (c.net_id, c.waypoint, c.data.bounds_center, c.bounds_size))
    }

    /// The floor door a chamber is headed to (or stands at), and the chamber's position.
    pub fn chamber(&self, index: usize) -> Option<(u32, Vec3)> {
        let c = self.chambers.get(index)?;
        Some((c.doors[c.destination].net_id, c.position))
    }

    /// The chamber object's own net id (its in-cabin panel), for inspection and tests.
    pub fn chamber_net_id(&self, index: usize) -> Option<u32> {
        self.chambers.get(index).map(|c| c.net_id)
    }

    pub(crate) fn squish_component(&self, group: u32) -> Option<(u32, u8)> {
        self.chambers.iter().find_map(|chamber| {
            (crate::collision::elevator_pit_group(chamber.net_id) == group)
                .then(|| {
                    chamber
                        .template
                        .behaviour_index("Interactables.Interobjects.ElevatorSquish")
                        .and_then(|index| u8::try_from(index).ok())
                        .map(|index| (chamber.net_id, index))
                })
                .flatten()
        })
    }

    /// (group, sequence, destination) of every chamber, for logs and tests.
    pub fn states(&self) -> Vec<(i32, Sequence, usize)> {
        self.chambers
            .iter()
            .map(|c| (c.group, c.sequence, c.destination))
            .collect()
    }

    /// (chamber net id, inner-door progress) of every chamber, for logs and tests.
    pub fn chamber_door_states(&self) -> Vec<(u32, f32)> {
        self.chambers
            .iter()
            .map(|c| (c.net_id, c.door_progress))
            .collect()
    }
}

#[cfg(test)]
mod chamber_motion_tests {
    use super::*;
    use sl_mapgen::data::KeyframeData;

    fn chamber_data() -> ChamberData {
        serde_json::from_value(json!({
            "asset_id": 0, "object": "test", "door_panels": [],
            "bounds_center": [0,1,0], "bounds_size": 4, "bounds_height": 3,
            "door_open_time": 1, "door_close_time": 1, "animation_time": 5,
            "rotation_time": 0.25, "lag_compensation": 1
        }))
        .unwrap()
    }

    fn floor_door(y: f32, rotation: [f32; 4], local_scale: Vec3) -> FloorDoor {
        FloorDoor {
            net_id: 0,
            target: [0.0, y, 0.0],
            top: [8.0, y + 8.0, 0.0],
            bottom: [-8.0, y - 8.0, 0.0],
            rotation,
            local_scale,
        }
    }

    fn curve(values: [f32; 3]) -> AnimationCurveData {
        AnimationCurveData {
            keys: values
                .into_iter()
                .enumerate()
                .map(|(i, value)| KeyframeData {
                    time: i as f32 * 0.5,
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

    #[test]
    fn diagonal_cargo_uses_phase_curve_and_exact_door_rotation_in_both_directions() {
        let mut d = chamber_data();
        d.chamber_kind = "Interactables.Interobjects.DiagonalCargoElevatorChamber".into();
        d.departure_translation_curve = Some(curve([0.0, 0.125, 1.0]));
        d.arrival_translation_curve = Some(curve([1.0, 0.375, 0.0]));
        let lower = floor_door(0.0, [0.0, 0.0, 0.0, 1.0], [1.0; 3]);
        let upper = floor_door(80.0, [0.0, 1.0, 0.0, 0.0], [1.0; 3]);
        for (start, end, up, departure_end, arrival_start) in [
            (lower, upper, true, lower.top, upper.bottom),
            (upper, lower, false, upper.bottom, lower.top),
        ] {
            let pose = |arriving, f| d.travel_pose(start, end, up, arriving, f);
            assert_eq!(
                pose(false, 0.5),
                (lerp(start.target, departure_end, 0.125), start.rotation)
            );
            assert_eq!(pose(false, 1.0), (departure_end, start.rotation));
            assert_eq!(pose(true, 0.0), (arrival_start, end.rotation));
            assert_eq!(
                pose(true, 0.5),
                (lerp(end.target, arrival_start, 0.375), end.rotation)
            );
            assert_eq!(pose(true, 1.0), (end.target, end.rotation));
        }
    }

    #[test]
    fn miniwave_carry_bounds_use_the_configured_arrival_floor_on_all_axes() {
        let mut d = chamber_data();
        let normal = floor_door(0.0, [0.0, 0.0, 0.0, 1.0], [1.0; 3]);
        let arrival = floor_door(20.0, normal.rotation, [0.75, 2.0, 0.5]);
        let doors = [normal, arrival];
        assert_eq!(d.waypoint_size(&doors), [4.0, 3.0, 4.0]); // Standard.
        d.bounds_length_scale = Some(2.0);
        let size = d.waypoint_size(&doors); // Old 15.0 extract: stock arrival level 1.
        assert_eq!(size, [6.0, 6.0, 2.0]);
        let mut wp = Waypoints::from_net_ids(Vec::new());
        wp.set_movable(7, [0.0; 3], normal.rotation, d.bounds_center, size);
        assert_eq!(wp.relative([2.9, 3.9, 0.9]).waypoint, 7);
        assert_eq!(wp.relative([0.0, 1.0, 1.1]).waypoint, 0);
        d.spawnpoint_destination_level = Some(0);
        assert_eq!(d.waypoint_size(&doors), [8.0, 3.0, 4.0]);
    }

    #[test]
    fn lagged_standard_rotation_uses_absolute_progress_at_phase_split() {
        // Nonzero lag: at the phase split the whole-trip progress is
        // (travel-lag)*split/travel = 0.375, not the split-relative 0.5, and it
        // is exactly the rotation window start, so both sides of the split still
        // carry the departure rotation.
        let mut d = chamber_data();
        d.travel_time = 8.0;
        d.teleport_relative_time = 0.5;
        d.lag_compensation = 2.0;
        d.rotation_time = 0.375;
        d.rotation_curve = None;
        let last = floor_door(0.0, [0.0, 0.0, 0.0, 1.0], [1.0; 3]);
        let dest = floor_door(80.0, [0.0, 1.0, 0.0, 0.0], [1.0; 3]);
        let (_, rotation) = d.travel_pose(last, dest, true, false, 1.0);
        assert_eq!(rotation, last.rotation);
        let (_, rotation) = d.travel_pose(last, dest, true, true, 0.0);
        assert_eq!(rotation, last.rotation);
        let (_, rotation) = d.travel_pose(last, dest, true, true, 0.5);
        assert_eq!(rotation, qlerp(last.rotation, dest.rotation, 0.75));
    }

    #[test]
    fn legacy_per_half_time_and_15_total_time_do_not_collapse_arrival() {
        let mut d = chamber_data();
        assert_eq!(
            (d.phase_duration(false), d.phase_duration(true)),
            (4.0, 4.0)
        );
        d.travel_time = 9.0;
        d.teleport_relative_time = 0.25;
        assert_eq!(
            (d.phase_duration(false), d.phase_duration(true)),
            (2.0, 6.0)
        );
    }

    #[test]
    fn standard_rotation_uses_one_window_over_the_whole_trip() {
        // 15.0 `StandardElevatorChamber.GetTargetRotation` with the Gate A custom
        // parameters (travel 4, split 0.5, rotation_time 0.45): rotation happens
        // only inside [rotation_time, 1 - rotation_time] of the whole-trip
        // progress, so at 0.45 the cabin still has the departure rotation and
        // at 0.55 it already has the destination rotation; 14.x blended both.
        let mut d = chamber_data();
        d.travel_time = 4.0;
        d.teleport_relative_time = 0.5;
        d.lag_compensation = 0.0;
        d.rotation_time = 0.45;
        d.rotation_curve = Some(curve([0.0, 0.5, 1.0]));
        let last = floor_door(0.0, [0.0, 0.0, 0.0, 1.0], [1.0; 3]);
        let dest = floor_door(80.0, [0.0, 1.0, 0.0, 0.0], [1.0; 3]);
        let (_, rotation) = d.travel_pose(last, dest, true, false, 0.9);
        assert_eq!(rotation, last.rotation);
        let (_, rotation) = d.travel_pose(last, dest, true, true, 0.1);
        assert_eq!(rotation, dest.rotation);
    }
}

#[cfg(test)]
mod panel_display_tests {
    use super::*;

    #[test]
    fn stationary_panels_follow_their_door_locks_but_moving_panels_show_direction() {
        for phase in [Sequence::DoorOpening, Sequence::Ready] {
            assert_eq!(panel_display_for(phase, true, 1, 0), PanelDisplay::Floor(1));
            assert_eq!(panel_display_for(phase, false, 1, 1), PanelDisplay::Locked);
        }
        for phase in [
            Sequence::StartingSequence,
            Sequence::DoorClosing,
            Sequence::MovingAway,
            Sequence::Arriving,
        ] {
            assert_eq!(panel_display_for(phase, true, 1, 1), PanelDisplay::MovingUp);
            assert_eq!(
                panel_display_for(phase, false, 0, 0),
                PanelDisplay::MovingDown
            );
        }
    }
}
