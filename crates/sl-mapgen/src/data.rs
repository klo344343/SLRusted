//! Input data of the generator: `data/world/mapgen.json`, produced by `tools/asset-extract`.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

/// `MapGeneration.RoomName.HczCheckpointToEntranceZone`.
pub const ROOM_NAME_HCZ_CHECKPOINT_TO_ENTRANCE: i32 = 13;
/// `MapGeneration.RoomShape.Straight`.
pub const ROOM_SHAPE_STRAIGHT: i32 = 2;

/// `MapGeneration.Holidays.HolidayType`. The 14.2.9 build has `None` compiled in
/// (`GameCore.Version.ActiveHoliday`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum Holiday {
    #[default]
    None = 0,
    Christmas = 1,
    Halloween = 2,
    AprilFools = 3,
}

#[derive(Debug, Deserialize)]
pub struct MapGenData {
    pub pair_definitions: Vec<GlyphShapePair>,
    pub generators: Vec<GeneratorData>,
    /// `SpawnableRoom` prefabs keyed by a stable asset id.
    pub rooms: BTreeMap<String, RoomData>,
    /// Registered room connectors, in registration order.
    pub connectors: Vec<ConnectorTemplate>,
    pub structures: StructureSettings,
    pub item_scenarios: BTreeMap<String, ItemScenarioData>,
}

impl MapGenData {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, LoadError> {
        let text = std::fs::read_to_string(path)?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn room(&self, key: &str) -> &RoomData {
        &self.rooms[key]
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("cannot read map generation data: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid map generation data: {0}")]
    Json(#[from] serde_json::Error),
}

/// `MapGeneration.GlyphShapePair`.
#[derive(Debug, Deserialize)]
pub struct GlyphShapePair {
    pub color: [u8; 4],
    pub center_offset: [i32; 2],
    pub shape: i32,
    pub specific_rooms: Vec<i32>,
    pub rotations: Vec<f32>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum GeneratorData {
    /// `AtlasZoneGenerator`.
    Atlas(AtlasGeneratorData),
    /// `LightContainmentZoneGenerator`: an atlas generator that also relabels rooms (visual only).
    Lcz(AtlasGeneratorData),
    /// `EntranceZoneGenerator`: an atlas generator aligned to the HCZ checkpoints.
    Ez {
        #[serde(flatten)]
        atlas: AtlasGeneratorData,
        /// Index of the HCZ generator in `MapGenData::generators`.
        hcz_generator: usize,
        hard_position_offset: [f32; 3],
        hard_rotation_offset: f32,
    },
    /// `SingleRoomZoneGenerator`.
    Single {
        object: Option<String>,
        target_zone: i32,
        room: String,
        position: [f32; 3],
        rotation: [f32; 4],
    },
}

#[derive(Debug, Deserialize)]
pub struct AtlasGeneratorData {
    pub object: Option<String>,
    pub target_zone: i32,
    pub zone_height: f32,
    pub atlases: Vec<AtlasData>,
    /// Keys into `MapGenData::rooms`, in the generator's order.
    pub compatible_rooms: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct AtlasData {
    pub name: String,
    pub width: usize,
    pub height: usize,
    /// Hex RGBA rows; row 0 is the bottom row (Unity texture orientation).
    pub rows: Vec<String>,
}

/// `MapGeneration.SpawnableRoom` together with its `RoomIdentifier`.
#[derive(Debug, Deserialize)]
pub struct RoomData {
    pub prefab: String,
    pub name: i32,
    pub shape: i32,
    pub zone: i32,
    /// Each active `MeshRenderer`'s box in the room frame: center, then three half-axes.
    #[serde(default)]
    pub renderer_bounds: Vec<[[f32; 3]; 4]>,
    pub min_amount: i32,
    pub max_amount: i32,
    pub chance_multiplier: f32,
    pub adjacent_chance_multiplier: f32,
    pub first_chance_multiplier: f32,
    pub special_room: bool,
    pub holiday_variants: Vec<HolidayVariant>,
    /// Active cameras and speakers registered by `Scp079InteractableBase.RegisterIds`.
    #[serde(default)]
    pub scp079_interactables: Option<u16>,
    /// `Scp079Camera`s of the room prefab (active ones), in hierarchy order.
    #[serde(default)]
    pub scp079_cameras: Vec<Scp079CameraData>,
    /// `Scp079Speaker`s of the room prefab (active ones), in hierarchy order.
    #[serde(default)]
    pub scp079_speakers: Vec<Scp079SpeakerData>,
    /// `Scp079Recontainer` of the room (HCZ_079), when present.
    #[serde(default)]
    pub scp079_recontainer: Option<Scp079RecontainerData>,
    /// Networked children in `GetComponentsInChildren<NetworkIdentity>(true)` order.
    pub identities: Vec<IdentityData>,
    /// Room connector spawnpoints in hierarchy (wake-up) order.
    pub connector_spawnpoints: Vec<SpawnpointData>,
    /// `StructureSpawnpoint`s (lockers, generators, workstations...).
    pub structure_spawnpoints: Vec<StructureSpawnpointData>,
    /// `DoorNametagExtension`s of doors inside the room.
    pub door_nametags: Vec<DoorNametagData>,
    /// Item spawnpoints used by the `ItemDistributor`.
    pub item_spawnpoints: Vec<ItemSpawnpointData>,
    /// Lockers built into the room (they fill themselves like spawned locker structures).
    pub lockers: Vec<RoomLockerData>,
    /// `HazardSpawnpointBase`s (sinkholes) used by the `HazardsDistributor`.
    pub hazard_spawnpoints: Vec<HazardSpawnpointData>,
}

/// A facility camera (`PlayerRoles.PlayableScps.Scp079.Cameras.Scp079Camera`) inside a room
/// prefab. Its `SyncId` is assigned by `Scp079InteractableBase.RegisterIds` after the map is
/// generated, by sorting every active camera and speaker by world position.
#[derive(Clone, Debug, Deserialize)]
pub struct Scp079CameraData {
    pub path: String,
    pub local_position: [f32; 3],
    pub local_rotation: [f32; 4],
    pub label: String,
    pub is_main: bool,
    pub vertical: Scp079AxisData,
    pub horizontal: Scp079AxisData,
    pub zoom: Scp079AxisData,
}

/// A `CameraAxisBase`: the constraint range and the pivot's initial local rotation (the axis
/// target starts at the pivot's Euler angle normalized into the range; zoom starts at 0).
#[derive(Clone, Debug, Deserialize)]
pub struct Scp079AxisData {
    pub min: f32,
    pub max: f32,
    #[serde(default = "identity_rotation")]
    pub pivot_rotation: [f32; 4],
}

/// A facility speaker (`Scp079Speaker`) inside a room prefab.
#[derive(Clone, Debug, Deserialize)]
pub struct Scp079SpeakerData {
    pub path: String,
    pub local_position: [f32; 3],
    pub local_rotation: [f32; 4],
}

/// `Scp079Recontainer` inside the SCP-079 containment room prefab.
#[derive(Clone, Debug, Deserialize)]
pub struct Scp079RecontainerData {
    pub path: String,
    /// Hierarchy paths (from the room root) of the containment gate doors.
    pub containment_gates: Vec<String>,
    /// Hierarchy path of the activator's `BreakableWindow`.
    pub activator_glass: Option<String>,
    pub lockdown_duration: f32,
    pub announcement_progress: String,
    pub announcement_all_activated: String,
    pub announcement_countdown: String,
    pub announcement_success: String,
    pub announcement_failure: String,
}

/// A `HazardSpawnpointBase` inside a room prefab.
#[derive(Clone, Debug, Deserialize)]
pub struct HazardSpawnpointData {
    pub script: String,
    pub path: String,
    pub active: bool,
    pub local_position: [f32; 3],
    pub local_rotation: [f32; 4],
    pub hazard_prefab: String,
    pub hazard_script: String,
    pub asset_id: Option<u32>,
    pub scale: [f32; 3],
}

/// A locker placed directly in a room prefab.
#[derive(Clone, Debug, Deserialize)]
pub struct RoomLockerData {
    pub path: String,
    pub active: bool,
    pub local_position: [f32; 3],
    pub local_rotation: [f32; 4],
    pub locker: LockerData,
}

/// A Transform inside a prefab, relative to the prefab root.
#[derive(Clone, Debug, Deserialize)]
pub struct LocalTransform {
    pub path: String,
    pub local_position: [f32; 3],
    pub local_rotation: [f32; 4],
}

/// `ItemSpawnpointBase` (Random, Group or Predefined) inside a room prefab.
#[derive(Clone, Debug, Deserialize)]
pub struct ItemSpawnpointData {
    pub path: String,
    pub active: bool,
    pub trigger_door_name: String,
    /// Percent chance (0-100) that the spawnpoint stays empty.
    pub spawn_empty_chance: i32,
    pub max_uses: i32,
    /// Key into `MapGenData::item_scenarios`.
    pub scenario: Option<String>,
    #[serde(flatten)]
    pub kind: ItemSpawnpointKind,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ItemSpawnpointKind {
    /// `RandomItemSpawnpoint`: one weighted preset, at one of its positions.
    Random { presets: Vec<RandomItemPreset> },
    /// `RandomItemGroupSpawnpoint`: one weighted group, every item at its own position.
    Group { groups: Vec<ItemGroup> },
    /// `PredefinedItemSpawnpoint`: a fixed item at one of the positions.
    Predefined {
        item: i32,
        positions: Vec<LocalTransform>,
    },
}

#[derive(Clone, Debug, Deserialize)]
pub struct RandomItemPreset {
    pub item: i32,
    pub chance: f32,
    pub positions: Vec<LocalTransform>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ItemGroup {
    pub chance: f32,
    pub items: Vec<GroupItem>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct GroupItem {
    pub item: i32,
    pub position: LocalTransform,
}

/// `MapGeneration.Scenarios.DistributorScenario`: picks some of its spawnpoints each round.
#[derive(Clone, Debug, Deserialize)]
pub struct ItemScenarioData {
    pub name: String,
    pub min_selections: f32,
    pub max_selections: f32,
    pub blacklisted_attachments: Vec<i32>,
}

/// `Locker` (and subclasses) on a structure prefab.
#[derive(Clone, Debug, Deserialize)]
pub struct LockerData {
    pub script: String,
    pub loot: Vec<LockerLootData>,
    pub min_chambers_to_fill: i32,
    pub max_chambers_to_fill: i32,
    /// `ExperimentalWeaponLocker._globalLimits`: per round, across all such lockers.
    pub global_limits: Vec<GlobalLimit>,
    pub chambers: Vec<ChamberData>,
    /// `MicroHIDPedestal._hidDoor`: the path (in the room) of the door whose opening unlocks the
    /// Micro-HID.
    #[serde(default)]
    pub hid_door: Option<String>,
}

impl LockerData {
    pub fn is_experimental(&self) -> bool {
        self.script == "MapGeneration.Distributors.ExperimentalWeaponLocker"
    }

    /// `MicroHIDPedestal`: always one locked Micro-HID in its single chamber.
    pub fn is_micro_hid_pedestal(&self) -> bool {
        self.script == "InventorySystem.Items.MicroHID.MicroHIDPedestal"
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct LockerLootData {
    pub item: i32,
    pub remaining_uses: i32,
    pub max_per_chamber: i32,
    pub probability_points: i32,
    pub min_per_chamber: i32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct GlobalLimit {
    pub item: i32,
    pub limit: i32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ChamberData {
    pub script: String,
    pub path: String,
    /// Empty means any item.
    pub acceptable_items: Vec<i32>,
    pub required_permissions: i64,
    /// Items are network-spawned only when the chamber is first opened.
    pub spawn_on_first_opening: bool,
    /// Chambers without a door animator count as opened right away: their items are unlocked
    /// and spawned immediately.
    pub has_animator: bool,
    pub use_multiple_spawnpoints: bool,
    /// `_animationTime`: seconds before the chamber can be toggled again.
    #[serde(default = "one")]
    pub animation_time: f32,
    pub spawnpoint: Option<LocalTransform>,
    pub spawnpoints: Vec<LocalTransform>,
    /// `PrecisionLockerChamber._spawnpointOverrides`. All chamber transforms are relative to
    /// the locker's own GameObject.
    pub spawnpoint_overrides: Vec<SpawnpointOverride>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SpawnpointOverride {
    pub items: Vec<i32>,
    pub spawnpoint: LocalTransform,
}

/// `MapGeneration.Distributors.StructureSpawnpoint` inside a room prefab.
#[derive(Clone, Debug, Deserialize)]
pub struct StructureSpawnpointData {
    pub path: String,
    pub active: bool,
    pub local_position: [f32; 3],
    pub local_rotation: [f32; 4],
    /// `StructureType` values this spawnpoint accepts.
    pub compatible: Vec<i32>,
    /// When it names an existing door, the structure is only spawned once that door opens.
    pub trigger_door_name: String,
}

/// `DoorNametagExtension` of a door inside a room prefab.
#[derive(Clone, Debug, Deserialize)]
pub struct DoorNametagData {
    pub path: String,
    pub active: bool,
    pub nametag: String,
}

/// `SpawnablesDistributorSettings` as used by the `StructureDistributor`.
#[derive(Clone, Debug, Deserialize)]
pub struct StructureSettings {
    /// Seconds after generation before structures are placed.
    pub spawner_delay: f32,
    pub unfreeze_delay: f32,
    pub templates: Vec<StructureTemplate>,
}

/// `MapGeneration.Distributors.SpawnableStructure` prefab.
#[derive(Clone, Debug, Deserialize)]
pub struct StructureTemplate {
    pub prefab: String,
    pub script: String,
    pub asset_id: Option<u32>,
    pub structure_type: i32,
    /// Locker contents, for `Locker` structures.
    pub locker: Option<LockerData>,
    /// `MinMaxProbability`: amount to spawn, read at a random point in [0, 1].
    pub curve: AnimationCurveData,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AnimationCurveData {
    pub keys: Vec<KeyframeData>,
    pub pre_infinity: i32,
    pub post_infinity: i32,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyframeData {
    pub time: f32,
    pub value: f32,
    #[serde(deserialize_with = "float_or_infinity")]
    pub in_slope: f32,
    #[serde(deserialize_with = "float_or_infinity")]
    pub out_slope: f32,
    pub weighted_mode: i32,
    pub in_weight: f32,
    pub out_weight: f32,
}

/// `RoomConnectorSpawnpointBase` (Simple or Advanced) inside a room prefab.
#[derive(Clone, Debug, Deserialize)]
pub struct SpawnpointData {
    pub kind: SpawnpointKind,
    pub path: String,
    /// `activeInHierarchy` within the prefab; inactive spawnpoints never wake up.
    pub active: bool,
    pub local_position: [f32; 3],
    pub local_rotation: [f32; 4],
    pub desired_nametag: String,
    pub connector_priority: i32,
    pub spawn_priority: i32,
    pub fallback_type: u8,
    /// Simple: `RoomConnectorTypes`.
    #[serde(default)]
    pub types: Vec<u8>,
    /// Advanced: `Connectors`.
    #[serde(default)]
    pub connectors: Vec<ChancePair>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpawnpointKind {
    Simple,
    Advanced,
}

/// `AdvancedRoomConnectorSpawnpoint.ConnectorTypesChancePair`.
#[derive(Clone, Debug, Deserialize)]
pub struct ChancePair {
    pub chance: f32,
    pub types: Vec<u8>,
}

/// An entry of `RoomConnectorDistributorSettings.RegisteredConnectors`.
#[derive(Clone, Debug, Deserialize)]
pub struct ConnectorTemplate {
    pub prefab: String,
    pub script: String,
    pub asset_id: Option<u32>,
    /// The template carries a `DoorVariant` (it receives the spawnpoint's nametag).
    pub is_door: bool,
    #[serde(rename = "type")]
    pub connector_type: u8,
    pub min_instances: i32,
    pub max_instances: i32,
    pub min_percent: f32,
    pub max_percent: f32,
}

/// A `NetworkIdentity` inside a room prefab.
#[derive(Debug, Deserialize)]
pub struct IdentityData {
    /// Hierarchy path from the room root, e.g. `LCZ_ClassDSpawn/NewDoors/Prison BreakableDoor (14)`.
    pub path: String,
    /// Serialized Unity component identity, distinguishing same-name siblings.
    #[serde(default)]
    pub source_key: Option<String>,
    pub object: String,
    /// Position relative to the room root (root rotation/position not applied).
    pub local_position: [f32; 3],
    /// Rotation relative to the room root.
    #[serde(default = "identity_rotation")]
    pub local_rotation: [f32; 4],
    /// Accumulated (lossy) scale relative to the room root: the product of the object's own scale
    /// and its ancestors'. `StaticBaker` reparents extracted objects to a scale-1 root keeping their
    /// world pose, so their spawn `localScale` is this, not their own prefab scale.
    #[serde(default = "identity_scale")]
    pub local_scale: [f32; 3],
    /// `GameObject.activeSelf` in the prefab.
    #[serde(default = "yes")]
    pub active_self: bool,
    /// Active in the hierarchy of the prefab: Awake and Start only run on active objects.
    #[serde(default = "yes")]
    pub active: bool,
    /// Moved out of the room by `StaticBaker` (keeping its world pose): its local transform is
    /// then its world transform.
    #[serde(default)]
    pub extracted: bool,
}

fn yes() -> bool {
    true
}

fn identity_rotation() -> [f32; 4] {
    [0.0, 0.0, 0.0, 1.0]
}

fn identity_scale() -> [f32; 3] {
    [1.0, 1.0, 1.0]
}

#[derive(Debug, Deserialize)]
pub struct HolidayVariant {
    pub holiday: i32,
    pub room: String,
}

/// A float that may be written as `"Infinity"` / `"-Infinity"` (JSON has no infinities).
fn float_or_infinity<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Repr {
        Number(f32),
        Text(String),
    }
    match Repr::deserialize(d)? {
        Repr::Number(v) => Ok(v),
        Repr::Text(t) if t == "Infinity" => Ok(f32::INFINITY),
        Repr::Text(t) if t == "-Infinity" => Ok(f32::NEG_INFINITY),
        Repr::Text(t) => Err(serde::de::Error::custom(format!("invalid float {t:?}"))),
    }
}

fn one() -> f32 {
    1.0
}
