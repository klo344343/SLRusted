//! Networked object templates: the NetworkBehaviours of every scene object and prefab with their
//! initial SyncVar values (`data/world/identities.json` from `tools/asset-extract`, plus the
//! schema). A template is what an object holds right after it is instantiated, before server
//! code changes it.

use std::collections::HashMap;
use std::path::Path;

use mirror_proto::NetworkWriter;
use mirror_proto::component::{ComponentState, SyncDirection, SyncMode, SyncVars};
use serde::Deserialize;
use serde_json::Value;

use crate::schema::{LoadError, Schema};
use crate::values::{EncodeError, encode};

#[derive(Clone, Debug, Deserialize)]
struct RawBehaviour {
    script: String,
    path: String,
    #[serde(default = "enabled")]
    enabled: bool,
    #[serde(default)]
    sync_mode: u8,
    #[serde(default)]
    sync_direction: u8,
    #[serde(default)]
    sync_interval: f64,
    #[serde(default)]
    sync_vars: HashMap<String, Value>,
    #[serde(default)]
    effects: Vec<EffectSlot>,
    #[serde(default)]
    settings: HashMap<String, Value>,
    #[serde(default)]
    door: Option<DoorData>,
    #[serde(default)]
    blast: Option<BlastDoorAnimation>,
    #[serde(default)]
    elevator: Option<ElevatorDoorData>,
    #[serde(default)]
    airlock: Option<AirlockData>,
    #[serde(default)]
    decontamination: Vec<DecontaminationPhase>,
}

/// `DecontaminationController.DecontaminationPhase`.
#[derive(Clone, Debug, Deserialize)]
pub struct DecontaminationPhase {
    /// `TimeTrigger` as serialized, in minutes.
    pub time_trigger: f32,
    /// `DecontaminationPhase.PhaseFunction`.
    pub function: u8,
    /// `AnnouncementLine` is set: the phase is announced (with subtitles).
    #[serde(default)]
    pub announcement: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AirlockData {
    pub doors: [String; 2],
    #[serde(default)]
    pub lockdown_duration: Option<f32>,
    #[serde(default)]
    pub lockdown_cooldown: Option<f32>,
}

/// An `ElevatorDoor`: its group and the chamber's stops, local to the door.
#[derive(Clone, Debug, Deserialize)]
pub struct ElevatorDoorData {
    pub group: i32,
    pub target_position: [f32; 3],
    pub top_position: [f32; 3],
    pub bottom_position: [f32; 3],
}

/// A door's animated panel: its hierarchy path from the identity root and the local translation
/// delta (closed -> open) in the identity root's space, from the clip's `m_ValueArrayDelta`.
#[derive(Clone, Debug, Deserialize)]
pub struct DoorPanel {
    pub path: String,
    pub delta: [f32; 3],
}

/// `BasicDoor.GetExactState`'s transforms: the moveable panel and the stator, as identity-root
/// paths, with their rest positions (identity-root space), the distance range the exact state
/// interpolates over, and the moveable's displacement per unit progress (its driving panel's
/// root-space delta).
#[derive(Clone, Debug, Deserialize)]
pub struct DoorStateTransforms {
    pub moveable: String,
    pub stator: String,
    pub moveable_rest: [f32; 3],
    pub stator_rest: [f32; 3],
    pub min_dis: f32,
    pub max_dis: f32,
    #[serde(default)]
    pub drive_delta: [f32; 3],
}

/// A door's animation settings, extracted from its AnimatorController and clips. The exact curve
/// shape lives in the compressed `m_StreamedClip` and is not decoded: the server interpolates
/// linearly between the confirmed closed and open poses (an approximation; endpoints and timings
/// are exact).
#[derive(Clone, Debug, Deserialize)]
pub struct DoorAnimation {
    /// Seconds from closed to fully open (clip length / |speed| + transition duration).
    pub open_time: f32,
    /// Seconds from open to fully closed.
    pub close_time: f32,
    /// The open state plays its clip backwards (negative Animator speed).
    #[serde(default)]
    pub open_reverse: bool,
    /// The closed state plays its clip backwards.
    #[serde(default)]
    pub close_reverse: bool,
    pub panels: Vec<DoorPanel>,
    /// Optional exact streamed transform keys. Older extracted data has no curves.
    #[serde(default)]
    pub compiled_curves: Option<DoorCompiledCurves>,
    #[serde(default)]
    pub state: Option<DoorStateTransforms>,
}

/// Native Animator clip data; private game-derived values are extracted locally.
#[derive(Clone, Debug, Deserialize)]
pub struct DoorCompiledCurves {
    pub open: DoorCompiledClip,
    pub close: DoorCompiledClip,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DoorCompiledClip {
    pub clip_duration: f32,
    pub speed: f32,
    pub transition_duration: f32,
    pub bindings: Vec<DoorCurveBinding>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DoorCurveBinding {
    pub path: String,
    pub attribute: u32,
    pub custom_type: u32,
    pub parent_matrix: [[f32; 4]; 4],
    /// Each streamed key is `[time, cubic, quadratic, linear, value]`.
    pub curves: Vec<Vec<[f32; 5]>>,
    /// The GameObject's authored local pose (locker data only).
    #[serde(default)]
    pub local: Option<TransformLocal>,
    /// The authored local poses from the identity root to this GameObject (locker data only).
    #[serde(default)]
    pub chain: Option<Vec<TransformChainNode>>,
}

/// A `Transform`'s authored local pose.
#[derive(Clone, Debug, Deserialize)]
pub struct TransformLocal {
    pub local_position: [f32; 3],
    pub local_rotation: [f32; 4],
    pub local_scale: [f32; 3],
}

/// One node of the authored hierarchy chain from an identity root to a clip binding.
#[derive(Clone, Debug, Deserialize)]
pub struct TransformChainNode {
    pub path: String,
    #[serde(flatten)]
    pub local: TransformLocal,
}

/// `BlastDoor`'s Animator: the networked `IsOpen` bool picks between the clip that holds the
/// leaves apart and the clip that slides them shut. There is no `DoorVariant`, so no
/// `GetExactState` and no collider trigger phase: the leaves are solid and only move.
#[derive(Clone, Debug, Deserialize)]
pub struct BlastDoorAnimation {
    /// Seconds from closed to open.
    pub open_time: f32,
    /// Seconds from open to closed.
    pub close_time: f32,
    /// The leaves' travel, in the identity root's space.
    pub panels: Vec<DoorPanel>,
}

/// A door's serialized settings (`DoorVariant.RequiredPermissions`, `BasicDoor._cooldownDuration`).
#[derive(Clone, Debug, Deserialize)]
pub struct DoorData {
    #[serde(default)]
    pub max_health: Option<f32>,
    #[serde(default)]
    pub ignored_damage_sources: u32,
    #[serde(default)]
    pub damageable: bool,
    pub permissions: u16,
    pub require_all: bool,
    pub cooldown: f32,
    /// Door component position relative to its network identity (including the root scale).
    #[serde(default)]
    pub local_position: [f32; 3],
    /// CheckpointDoor: `SequenceCtrl` timings and the sub doors' object names.
    #[serde(default)]
    pub open_loop_time: f32,
    #[serde(default)]
    pub warning_time: f32,
    #[serde(default)]
    pub sub_doors: Vec<String>,
    /// The door carries a `DoorEventOpenerExtension` (warhead and decontamination events).
    #[serde(default)]
    pub event_opener: bool,
    /// `DoorVariant.Bypass2176`: skipped by SCP-2176 room lockdown/unlock.
    #[serde(default)]
    pub bypass_2176: bool,
    /// `BreakableDoor._ignoreLockdowns`: ignores `Lockdown079` and `Lockdown2176`.
    #[serde(default)]
    pub ignore_lockdowns: bool,
    /// The door's animation timing and panel travel (BasicDoor and its kin).
    #[serde(default)]
    pub animation: Option<DoorAnimation>,
    /// `IScp106PassableDoor`: SCP-106 may pass through this door's colliders.
    #[serde(default)]
    pub scp106_passable: bool,
    /// `BreakableDoor._restrict106WhileLocked`: passable only while unlocked or open.
    #[serde(default)]
    pub scp106_restrict_locked: bool,
    /// `PryableDoor._blockPryingMask`: lock reasons that stop SCP-096 prying the door.
    #[serde(default)]
    pub pry_block_mask: u16,
    /// `PryableDoor._pryAnimDuration`: the pry animation and door cooldown length.
    #[serde(default)]
    pub pry_anim_duration: f32,
}

/// The interactable an `InteractableCollider` belongs to.
#[derive(Clone, Debug, Deserialize)]
pub struct ColliderTarget {
    pub script: String,
    pub object: String,
}

/// An `InteractableCollider` of a networked object.
#[derive(Clone, Debug, Deserialize)]
pub struct ColliderData {
    pub collider_id: u8,
    pub target: Option<ColliderTarget>,
    /// The point distance checks measure to, relative to the object's own transform.
    pub point: [f32; 3],
    /// Hierarchy path of the collider's GameObject in its prefab: which animated panel it rides
    /// (a locker flap carries its own button).
    #[serde(default)]
    pub path: String,
    /// `ElevatorPanel`: the target and external collider id are assigned at runtime.
    #[serde(default)]
    pub elevator_panel: Option<ElevatorPanelData>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ElevatorPanelData {
    pub internal: bool,
    pub position: [f32; 3],
}

#[derive(Clone, Debug, Deserialize)]
struct RawIdentity {
    scene_id: String,
    asset_id: u32,
    server_only: bool,
    object: String,
    local_scale: [f32; 3],
    #[serde(default)]
    local_position: [f32; 3],
    #[serde(default = "identity_rotation")]
    local_rotation: [f32; 4],
    #[serde(default)]
    net_id_waypoint: bool,
    #[serde(default)]
    colliders: Vec<ColliderData>,
    behaviours: Vec<RawBehaviour>,
}

fn enabled() -> bool {
    true
}

fn identity_rotation() -> [f32; 4] {
    [0.0, 0.0, 0.0, 1.0]
}

#[derive(Clone, Debug, Deserialize)]
struct RawIdentities {
    scene: Vec<RawIdentity>,
    prefabs: Vec<RawIdentity>,
    #[serde(default)]
    nested: Vec<RawNested>,
}

#[derive(Clone, Debug, Deserialize)]
struct RawNested {
    root: String,
    path: String,
    #[serde(default)]
    source_key: Option<String>,
    #[serde(flatten)]
    identity: RawIdentity,
}

#[derive(Clone, Debug)]
pub struct BehaviourTemplate {
    pub script: String,
    /// Hierarchy path of the GameObject the component sits on.
    pub path: String,
    /// `Behaviour.enabled` in the prefab; disabled components get no `Start`/`Update`.
    pub enabled: bool,
    pub state: ComponentState,
    /// The class in the hierarchy that overrides `OnSerialize`, which the game layer has to
    /// serialize by hand.
    pub custom_serialize: Option<String>,
    /// SyncVars whose default the game cannot serialize (e.g. `RagdollData` without a damage
    /// handler); game code sets them before the object is spawned.
    pub unset: Vec<String>,
    /// (name, C# type) of every SyncVar, in dirty-bit order.
    pub sync_vars: Vec<(String, String)>,
    /// Effects found under `effectsGameObject` (PlayerEffectsController only).
    pub effects: Vec<EffectSlot>,
    /// Selected serialized gameplay settings, extracted from the installed assets.
    pub settings: HashMap<String, Value>,
    /// Door settings, for doors.
    pub door: Option<DoorData>,
    /// `BlastDoor`'s animation, for the surface gates' blast doors.
    pub blast: Option<BlastDoorAnimation>,
    /// Elevator door settings.
    pub elevator: Option<ElevatorDoorData>,
    pub airlock: Option<AirlockData>,
    /// `DecontaminationController.DecontaminationPhases`.
    pub decontamination: Vec<DecontaminationPhase>,
}

/// A MonoBehaviour under a PlayerEffectsController's `effectsGameObject`.
#[derive(Clone, Debug, Deserialize)]
pub struct EffectSlot {
    pub script: String,
    pub active: bool,
    /// `TickingEffectBase.TimeBetweenTicks`, for ticking effects.
    #[serde(default)]
    pub time_between_ticks: Option<f32>,
    #[serde(default)]
    pub tick_damage: Option<f32>,
    #[serde(default)]
    pub parameters: Value,
    /// `CokeBase.StackMultipliers`, for the cola effects (`Scp207`, `AntiScp207`).
    #[serde(default)]
    pub cola_stacks: Option<Vec<CokeStack>>,
}

/// One `Scp207Stack`/`AntiScp207Stack` entry: the movement speed multiplier and the amount
/// the tick damages or heals.
#[derive(Clone, Copy, Debug, Deserialize)]
pub struct CokeStack {
    pub speed_multiplier: f32,
    #[serde(default)]
    pub damage_amount: f32,
    #[serde(default)]
    pub heal_amount: f32,
}

impl BehaviourTemplate {
    pub fn sync_var_index(&self, name: &str) -> Option<usize> {
        self.sync_vars.iter().position(|(n, _)| n == name)
    }
}

impl ObjectTemplate {
    pub fn behaviour_index(&self, script: &str) -> Option<usize> {
        self.behaviours.iter().position(|b| b.script == script)
    }
}

#[derive(Clone, Debug)]
pub struct ObjectTemplate {
    /// Non-zero for scene objects.
    pub scene_id: u64,
    pub asset_id: u32,
    pub server_only: bool,
    pub object: String,
    pub local_scale: [f32; 3],
    pub local_position: [f32; 3],
    pub local_rotation: [f32; 4],
    /// Carries a `NetIdWaypoint` (a relative positioning anchor at the object).
    pub net_id_waypoint: bool,
    pub colliders: Vec<ColliderData>,
    pub behaviours: Vec<BehaviourTemplate>,
}

#[derive(Clone, Debug, Default)]
pub struct Templates {
    pub scene: Vec<ObjectTemplate>,
    pub prefabs: HashMap<u32, ObjectTemplate>,
    /// Identities inside other prefabs (the networked objects of rooms), by root prefab name and
    /// hierarchy path from the root (root name included), as the map generator reports them.
    pub nested: HashMap<(String, String), ObjectTemplate>,
    /// Serialized Unity component identity, distinguishing same-name siblings.
    pub nested_by_source: HashMap<String, ObjectTemplate>,
}

#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    #[error(transparent)]
    Load(#[from] LoadError),
    #[error("{object}: {script}.{sync_var}: {error}")]
    Encode {
        object: String,
        script: String,
        sync_var: String,
        error: EncodeError,
    },
    #[error("{object}: {script} is not a NetworkBehaviour in the schema")]
    UnknownBehaviour { object: String, script: String },
}

impl Templates {
    pub fn load(schema: &Schema, path: &Path) -> Result<Self, TemplateError> {
        let name = path.display().to_string();
        let text = std::fs::read_to_string(path).map_err(|e| LoadError::Io(name.clone(), e))?;
        let raw: RawIdentities =
            serde_json::from_str(&text).map_err(|e| LoadError::Json(name, e))?;
        let scene = raw
            .scene
            .iter()
            .map(|i| build(schema, i))
            .collect::<Result<_, _>>()?;
        let prefabs = raw
            .prefabs
            .iter()
            .map(|i| build(schema, i).map(|t| (t.asset_id, t)))
            .collect::<Result<_, _>>()?;
        let mut nested = HashMap::new();
        let mut nested_by_source = HashMap::new();
        for n in &raw.nested {
            let template = build(schema, &n.identity)?;
            if let Some(key) = &n.source_key {
                nested_by_source.insert(key.clone(), template.clone());
            }
            nested.insert((n.root.clone(), n.path.clone()), template);
        }
        Ok(Self {
            scene,
            prefabs,
            nested,
            nested_by_source,
        })
    }
}

fn build(schema: &Schema, raw: &RawIdentity) -> Result<ObjectTemplate, TemplateError> {
    let behaviours = raw
        .behaviours
        .iter()
        .map(|b| behaviour(schema, raw, b))
        .collect::<Result<_, _>>()?;
    Ok(ObjectTemplate {
        scene_id: u64::from_str_radix(&raw.scene_id, 16).unwrap_or(0),
        asset_id: raw.asset_id,
        server_only: raw.server_only,
        object: raw.object.clone(),
        local_scale: raw.local_scale,
        local_position: raw.local_position,
        local_rotation: raw.local_rotation,
        net_id_waypoint: raw.net_id_waypoint,
        colliders: raw.colliders.clone(),
        behaviours,
    })
}

fn behaviour(
    schema: &Schema,
    identity: &RawIdentity,
    raw: &RawBehaviour,
) -> Result<BehaviourTemplate, TemplateError> {
    let chain = schema.hierarchy(&raw.script);
    if chain.is_empty() {
        return Err(TemplateError::UnknownBehaviour {
            object: identity.object.clone(),
            script: raw.script.clone(),
        });
    }
    let mut levels = Vec::new();
    let mut values = Vec::new();
    let mut unset = Vec::new();
    let mut names = Vec::new();
    for class in &chain {
        levels.push(class.sync_vars.len());
        for var in &class.sync_vars {
            names.push((var.name.clone(), var.ty.clone()));
            // Unity's deserialization runs after the constructor, so serialized values win.
            let value = raw
                .sync_vars
                .get(&var.name)
                .filter(|v| !v.is_null())
                .or(var.initializer.as_ref());
            let mut w = NetworkWriter::new();
            match encode(schema, &mut w, &var.ty, value) {
                Ok(()) => {}
                Err(EncodeError::UnsupportedWriter(_)) => unset.push(var.name.clone()),
                Err(error) => {
                    return Err(TemplateError::Encode {
                        object: identity.object.clone(),
                        script: raw.script.clone(),
                        sync_var: var.name.clone(),
                        error,
                    });
                }
            }
            values.push(w.into_bytes());
        }
    }
    let lists = chain.iter().map(|c| c.sync_objects.len()).sum();
    let mut state = ComponentState::new(SyncVars::new(levels, values), lists);
    state.sync_mode = if raw.sync_mode == 1 {
        SyncMode::Owner
    } else {
        SyncMode::Observers
    };
    state.sync_direction = if raw.sync_direction == 1 {
        SyncDirection::ClientToServer
    } else {
        SyncDirection::ServerToClient
    };
    // Unity stores the float; Mirror compares it as a double.
    state.sync_interval = raw.sync_interval as f32 as f64;
    let custom_serialize = chain
        .iter()
        .rev()
        .find(|c| c.overrides_on_serialize)
        .map(|c| c.name.clone());
    Ok(BehaviourTemplate {
        script: raw.script.clone(),
        path: raw.path.clone(),
        enabled: raw.enabled,
        state,
        custom_serialize,
        unset,
        sync_vars: names,
        effects: raw.effects.clone(),
        settings: raw.settings.clone(),
        decontamination: raw.decontamination.clone(),
        door: raw.door.clone(),
        blast: raw.blast.clone(),
        elevator: raw.elevator.clone(),
        airlock: raw.airlock.clone(),
    })
}
