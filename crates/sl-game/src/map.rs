//! The networked objects of the generated facility: those inside rooms
//! (`SpawnableRoom.SetupNetIdHandlers`) and the room connectors (doors, hallways, clutter).
//!
//! Clients build the rooms themselves from the seed and resolve room objects by asset id to their
//! own copy; the spawn message then sets the object's *local* transform, so room objects carry
//! the transform they have relative to their parent in the room prefab.

use std::collections::HashMap;

use serde_json::json;
use sl_mapgen::Facility;
use sl_net::world::NetObject;
use sl_proto::{ObjectTemplate, Schema, Templates};

use crate::objects::{ObjectError, instantiate, set_sync_var};

const DOOR_VARIANT: &str = "Interactables.Interobjects.DoorUtils.DoorVariant";
/// `DoorLockReason.SpecialDoorFeature`.
const SPECIAL_DOOR_FEATURE: u16 = 0x40;

/// A networked object of the map, before it is spawned.
pub struct MapObject {
    pub object: NetObject,
    /// World position, for logs and comparisons (the spawn message carries the local one).
    pub world_position: [f32; 3],
    pub world_rotation: [f32; 4],
    /// Room prefab and path, or connector prefab.
    pub source: String,
    /// The prefab instance the object belongs to: a room (its index in `Facility::rooms`) or a
    /// connector (the room count + its index in `Facility::connectors`). With a component's own
    /// path this names the component instance, which nested identities share.
    pub instance: usize,
    /// Hierarchy path of the object in its instance.
    pub path: String,
    /// Serialized identity component key, when present in the local extracts.
    pub source_key: Option<String>,
    pub template: ObjectTemplate,
}

/// Room objects first (rooms in generation order), then connectors, like the server spawns them.
/// Objects without a template are reported in the second list.
pub fn map_objects(facility: &Facility, templates: &Templates) -> (Vec<MapObject>, Vec<String>) {
    let mut objects = Vec::new();
    let mut missing = Vec::new();
    for (room_index, room) in facility.rooms.iter().enumerate() {
        let mut path_counts = HashMap::new();
        for identity in &room.identities {
            *path_counts.entry(identity.path.as_str()).or_insert(0usize) += 1;
        }
        for identity in &room.identities {
            // Older extracts have only paths. A duplicated path cannot select the correct
            // sibling safely; require both extracts with source keys for those objects.
            let ambiguous = path_counts[identity.path.as_str()] > 1;
            let Some(template) = identity
                .source_key
                .as_ref()
                .and_then(|key| templates.nested_by_source.get(key))
                .or_else(|| {
                    (!ambiguous)
                        .then(|| {
                            templates
                                .nested
                                .get(&(room.prefab.clone(), identity.path.clone()))
                        })
                        .flatten()
                })
            else {
                missing.push(format!(
                    "{} / {}{}",
                    room.prefab,
                    identity.path,
                    if ambiguous {
                        " (ambiguous; regenerate identities.json and mapgen.json)"
                    } else {
                        ""
                    }
                ));
                continue;
            };
            let mut object = instantiate(template);
            object.asset_id = identity.asset_id;
            // StaticBaker moved extracted objects (doors, lockers...) to a root container
            // keeping their world pose; the others keep their place under their parent.
            if identity.extracted {
                object.position = identity.position;
                object.rotation = identity.rotation;
                // Reparented to a scale-1 root, the spawn localScale is the accumulated (lossy)
                // scale, not the object's own prefab scale (`NetworkServer.SendSpawnMessage`).
                object.scale = identity.scale;
            } else {
                object.position = template.local_position;
                object.rotation = template.local_rotation;
            }
            objects.push(MapObject {
                object,
                world_position: identity.position,
                world_rotation: identity.rotation,
                source: format!("{}/{}", room.prefab, identity.path),
                instance: room_index,
                path: identity.path.clone(),
                source_key: identity.source_key.clone(),
                template: template.clone(),
            });
        }
    }
    for (connector_index, connector) in facility.connectors.iter().enumerate() {
        let Some(asset_id) = connector.asset_id else {
            continue;
        };
        let Some(template) = templates.prefabs.get(&asset_id) else {
            missing.push(format!("connector {} ({asset_id})", connector.prefab));
            continue;
        };
        let mut object = instantiate(template);
        object.position = connector.position;
        object.rotation = connector.rotation;
        objects.push(MapObject {
            object,
            world_position: connector.position,
            world_rotation: connector.rotation,
            source: connector.prefab.clone(),
            instance: facility.rooms.len() + connector_index,
            path: template.object.clone(),
            source_key: None,
            template: template.clone(),
        });
    }
    (objects, missing)
}

/// `Transform.eulerAngles.y` in degrees, [0, 360) (Unity's Z-X-Y Euler order).
fn euler_y(q: [f32; 4]) -> f32 {
    let [x, y, z, w] = q;
    let yaw = (2.0 * (x * z + w * y))
        .atan2(1.0 - 2.0 * (x * x + y * y))
        .to_degrees();
    // Quaternion.Internal_MakePositive: tiny negative angles stay as they are.
    const NEGATIVE_FLIP: f32 = -0.0001;
    if yaw < NEGATIVE_FLIP {
        yaw + 360.0
    } else if yaw > 360.0 + NEGATIVE_FLIP {
        yaw - 360.0
    } else {
        yaw
    }
}

/// What server code sets on the map's objects between their instantiation and their spawn
/// (`Awake`/`Start`), in the order the objects woke up. `door_id_clock` is
/// `DoorVariant._serverDoorIdClock`, which carries over between rounds.
pub fn apply_spawn_state(
    schema: &Schema,
    objects: &mut [MapObject],
    door_id_clock: &mut u32,
) -> Result<(), ObjectError> {
    // A door woken up once keeps its id however many identities list it: a component belongs to
    // the identity on whose GameObject it sits (nested identities share their components with
    // the ones above them), or to its hierarchy path when no identity sits there.
    #[derive(Hash, PartialEq, Eq)]
    enum Owner {
        Identity(usize),
        Path(usize, String),
    }
    let mut identity_at: HashMap<(usize, &str), usize> = HashMap::new();
    for (i, o) in objects.iter().enumerate() {
        identity_at
            .entry((o.instance, o.path.as_str()))
            .or_insert(i);
    }
    let owners: Vec<Vec<Owner>> = objects
        .iter()
        .enumerate()
        .map(|(i, o)| {
            o.template
                .behaviours
                .iter()
                .map(|b| match b.path.split_once('/') {
                    None => Owner::Identity(i),
                    Some((_, below)) => {
                        let full = format!("{}/{below}", o.path);
                        match identity_at.get(&(o.instance, full.as_str())) {
                            Some(&j) => Owner::Identity(j),
                            None => Owner::Path(o.instance, full),
                        }
                    }
                })
                .collect()
        })
        .collect();
    let mut door_ids: HashMap<(Owner, String), u8> = HashMap::new();
    for (o, owners) in objects.iter_mut().zip(owners) {
        let template = &o.template;
        for ((index, behaviour), owner) in template.behaviours.iter().enumerate().zip(owners) {
            let script = behaviour.script.as_str();
            let state = o.object.components[index].state_mut();
            if schema
                .hierarchy(script)
                .iter()
                .any(|c| c.name == DOOR_VARIANT)
            {
                // DoorVariant.Awake: the next door id, wrapping 255 → 1.
                let key = (owner, script.to_owned());
                let door_id = *door_ids.entry(key).or_insert_with(|| {
                    *door_id_clock += 1;
                    if *door_id_clock > 255 {
                        *door_id_clock = 1;
                    }
                    *door_id_clock as u8
                });
                let id = behaviour
                    .sync_var_index("DoorId")
                    .expect("DoorVariant.DoorId");
                state.sync_vars.set(id, vec![door_id]);
                if script == "Interactables.Interobjects.Timed173PryableDoor" {
                    // Locked until the round starts.
                    let locks = behaviour
                        .sync_var_index("ActiveLocks")
                        .expect("DoorVariant.ActiveLocks");
                    let current =
                        u16::from_le_bytes(state.sync_vars.get(locks).try_into().unwrap());
                    state.sync_vars.set(
                        locks,
                        (current | SPECIAL_DOOR_FEATURE).to_le_bytes().to_vec(),
                    );
                }
            }
        }
        let starts = |script: &str| {
            template
                .behaviour_index(script)
                .is_some_and(|i| template.behaviours[i].enabled)
        };
        if starts("RoomLightController") {
            set_sync_var(
                schema,
                template,
                &mut o.object,
                "RoomLightController",
                "LightsEnabled",
                json!(true),
            )?;
        }
        if starts(STRUCTURE_POSITION_SYNC) {
            set_structure_pose(
                schema,
                template,
                &mut o.object,
                o.world_position,
                o.world_rotation,
            )?;
        }
    }
    Ok(())
}

const STRUCTURE_POSITION_SYNC: &str = "MapGeneration.Distributors.StructurePositionSync";

/// `StructurePositionSync.Start` on the server: the world pose, yaw in steps of 5.625°.
/// 15.0 removed `StructurePositionSync`; structures take their spawn transform
/// directly, so a missing behaviour is a no-op rather than an error.
pub fn set_structure_pose(
    schema: &Schema,
    template: &ObjectTemplate,
    object: &mut NetObject,
    position: [f32; 3],
    rotation: [f32; 4],
) -> Result<(), ObjectError> {
    if template.behaviour_index(STRUCTURE_POSITION_SYNC).is_none() {
        return Ok(());
    }
    let [x, y, z] = position;
    let yaw = (euler_y(rotation) / 5.625).round_ties_even() as i32 as i8;
    set_sync_var(
        schema,
        template,
        object,
        STRUCTURE_POSITION_SYNC,
        "_position",
        json!({ "x": x, "y": y, "z": z }),
    )?;
    set_sync_var(
        schema,
        template,
        object,
        STRUCTURE_POSITION_SYNC,
        "_rotationY",
        json!(yaw),
    )?;
    Ok(())
}
