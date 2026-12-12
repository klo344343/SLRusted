//! Mirror's own network messages (field order from the Weaver-generated writers).

use crate::buffer::{NetworkReader, NetworkWriter, ReadResult};
use crate::hash::message_id;

/// `Mirror.SceneOperation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SceneOperation {
    Normal = 0,
    LoadAdditive = 1,
    UnloadAdditive = 2,
}

/// A spawned object as `SpawnMessage` describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Spawn {
    pub net_id: u32,
    pub is_local_player: bool,
    pub is_owner: bool,
    /// Scene objects are identified by `scene_id`, prefabs by `asset_id`.
    pub scene_id: u64,
    pub asset_id: u32,
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    /// Initial state of every component (`NetworkIdentity.SerializeServer`, initial); `None`
    /// (written as null) for objects without components.
    pub payload: Option<Vec<u8>>,
}

/// Borrowed view of [`Spawn`] for encoders that already hold the initial state bytes. It lets a
/// server reuse one serialized payload for every observer without cloning it into a `Spawn`.
#[derive(Clone, Copy, Debug)]
pub struct SpawnRef<'a> {
    pub net_id: u32,
    pub is_local_player: bool,
    pub is_owner: bool,
    pub scene_id: u64,
    pub asset_id: u32,
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub payload: Option<&'a [u8]>,
}

impl<'a> From<&'a Spawn> for SpawnRef<'a> {
    fn from(value: &'a Spawn) -> Self {
        Self {
            net_id: value.net_id,
            is_local_player: value.is_local_player,
            is_owner: value.is_owner,
            scene_id: value.scene_id,
            asset_id: value.asset_id,
            position: value.position,
            rotation: value.rotation,
            scale: value.scale,
            payload: value.payload.as_deref(),
        }
    }
}

/// A remote call (`CommandMessage` from clients, `RpcMessage` from the server).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteCall {
    pub net_id: u32,
    pub component_index: u8,
    pub function_hash: u16,
    pub payload: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Ready,
    NotReady,
    AddPlayer,
    Scene {
        scene_name: Option<String>,
        operation: SceneOperation,
        custom_handling: bool,
    },
    Command(RemoteCall),
    Rpc(RemoteCall),
    Spawn(Spawn),
    ChangeOwner {
        net_id: u32,
        is_owner: bool,
        is_local_player: bool,
    },
    ObjectSpawnStarted,
    ObjectSpawnFinished,
    ObjectDestroy {
        net_id: u32,
    },
    ObjectHide {
        net_id: u32,
    },
    EntityState {
        net_id: u32,
        payload: Vec<u8>,
    },
    Ping {
        local_time: f64,
    },
    Pong {
        local_time: f64,
    },
    TimeSnapshot,
}

/// Full type names, whose stable hashes are the message ids.
pub mod names {
    pub const READY: &str = "Mirror.ReadyMessage";
    pub const NOT_READY: &str = "Mirror.NotReadyMessage";
    pub const ADD_PLAYER: &str = "Mirror.AddPlayerMessage";
    pub const SCENE: &str = "Mirror.SceneMessage";
    pub const COMMAND: &str = "Mirror.CommandMessage";
    pub const RPC: &str = "Mirror.RpcMessage";
    pub const SPAWN: &str = "Mirror.SpawnMessage";
    pub const CHANGE_OWNER: &str = "Mirror.ChangeOwnerMessage";
    pub const OBJECT_SPAWN_STARTED: &str = "Mirror.ObjectSpawnStartedMessage";
    pub const OBJECT_SPAWN_FINISHED: &str = "Mirror.ObjectSpawnFinishedMessage";
    pub const OBJECT_DESTROY: &str = "Mirror.ObjectDestroyMessage";
    pub const OBJECT_HIDE: &str = "Mirror.ObjectHideMessage";
    pub const ENTITY_STATE: &str = "Mirror.EntityStateMessage";
    pub const PING: &str = "Mirror.NetworkPingMessage";
    pub const PONG: &str = "Mirror.NetworkPongMessage";
    pub const TIME_SNAPSHOT: &str = "Mirror.TimeSnapshotMessage";
}

/// Writes the `EntityStateMessage` body after the message id.
pub fn write_entity_state_body(w: &mut NetworkWriter, net_id: u32, payload: &[u8]) {
    w.write_u32(net_id).write_bytes_and_size(Some(payload));
}

/// Writes a complete `EntityStateMessage` without taking ownership of the payload. Lets a
/// replication cache encode one payload and reuse the bytes for every observer.
pub fn write_entity_state(w: &mut NetworkWriter, net_id: u32, payload: &[u8]) {
    w.write_u16(message_id(names::ENTITY_STATE));
    write_entity_state_body(w, net_id, payload);
}

/// Writes the `SpawnMessage` body from borrowed fields, in the Weaver-generated order.
pub fn write_spawn_body(w: &mut NetworkWriter, spawn: SpawnRef<'_>) {
    w.write_u32(spawn.net_id)
        .write_bool(spawn.is_local_player)
        .write_bool(spawn.is_owner)
        .write_u64(spawn.scene_id)
        .write_u32(spawn.asset_id)
        .write_vector3(spawn.position)
        .write_quaternion(spawn.rotation)
        .write_vector3(spawn.scale)
        .write_bytes_and_size(spawn.payload);
}

/// Writes a complete `SpawnMessage` without cloning its initial payload.
pub fn write_spawn(w: &mut NetworkWriter, spawn: SpawnRef<'_>) {
    #[cfg(feature = "profiling")]
    let _span = sl_profiling::begin(sl_profiling::scopes::SERIALIZATION);
    w.write_u16(message_id(names::SPAWN));
    write_spawn_body(w, spawn);
}

impl Message {
    pub fn type_name(&self) -> &'static str {
        use names::*;
        match self {
            Message::Ready => READY,
            Message::NotReady => NOT_READY,
            Message::AddPlayer => ADD_PLAYER,
            Message::Scene { .. } => SCENE,
            Message::Command(_) => COMMAND,
            Message::Rpc(_) => RPC,
            Message::Spawn(_) => SPAWN,
            Message::ChangeOwner { .. } => CHANGE_OWNER,
            Message::ObjectSpawnStarted => OBJECT_SPAWN_STARTED,
            Message::ObjectSpawnFinished => OBJECT_SPAWN_FINISHED,
            Message::ObjectDestroy { .. } => OBJECT_DESTROY,
            Message::ObjectHide { .. } => OBJECT_HIDE,
            Message::EntityState { .. } => ENTITY_STATE,
            Message::Ping { .. } => PING,
            Message::Pong { .. } => PONG,
            Message::TimeSnapshot => TIME_SNAPSHOT,
        }
    }

    pub fn id(&self) -> u16 {
        message_id(self.type_name())
    }

    /// The packed message: id, then payload.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        self.encode_into(&mut w);
        w.into_bytes()
    }

    /// [`Self::encode`] into an existing writer so a caller sending the same message to many
    /// recipients (or once per tick) does not allocate a buffer per recipient. The writer is
    /// *appended to*, not cleared; callers that reuse a scratch writer clear it first.
    pub fn encode_into(&self, w: &mut NetworkWriter) {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::SERIALIZATION);
        w.write_u16(self.id());
        match self {
            Message::Ready
            | Message::NotReady
            | Message::AddPlayer
            | Message::ObjectSpawnStarted
            | Message::ObjectSpawnFinished
            | Message::TimeSnapshot => {}
            Message::Scene {
                scene_name,
                operation,
                custom_handling,
            } => {
                w.write_string(scene_name.as_deref())
                    .write_u8(*operation as u8)
                    .write_bool(*custom_handling);
            }
            Message::Command(c) | Message::Rpc(c) => {
                w.write_u32(c.net_id)
                    .write_u8(c.component_index)
                    .write_u16(c.function_hash)
                    .write_bytes_and_size(Some(&c.payload));
            }
            Message::Spawn(s) => write_spawn_body(w, SpawnRef::from(s)),
            Message::ChangeOwner {
                net_id,
                is_owner,
                is_local_player,
            } => {
                w.write_u32(*net_id)
                    .write_bool(*is_owner)
                    .write_bool(*is_local_player);
            }
            Message::ObjectDestroy { net_id } | Message::ObjectHide { net_id } => {
                w.write_u32(*net_id);
            }
            Message::EntityState { net_id, payload } => {
                write_entity_state_body(w, *net_id, payload);
            }
            Message::Ping { local_time } | Message::Pong { local_time } => {
                w.write_f64(*local_time);
            }
        }
    }

    /// Decodes a packed Mirror message; `Ok(None)` when the id is not one of Mirror's own.
    pub fn decode(packed: &[u8]) -> ReadResult<Option<Message>> {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::PACKET_PARSE);
        use names::*;
        let mut r = NetworkReader::new(packed);
        let id = r.read_u16()?;
        let is = |name: &str| message_id(name) == id;
        let call = |r: &mut NetworkReader| -> ReadResult<RemoteCall> {
            Ok(RemoteCall {
                net_id: r.read_u32()?,
                component_index: r.read_u8()?,
                function_hash: r.read_u16()?,
                payload: r.read_bytes_and_size()?.unwrap_or_default().to_vec(),
            })
        };
        let m = if is(READY) {
            Message::Ready
        } else if is(NOT_READY) {
            Message::NotReady
        } else if is(ADD_PLAYER) {
            Message::AddPlayer
        } else if is(OBJECT_SPAWN_STARTED) {
            Message::ObjectSpawnStarted
        } else if is(OBJECT_SPAWN_FINISHED) {
            Message::ObjectSpawnFinished
        } else if is(TIME_SNAPSHOT) {
            Message::TimeSnapshot
        } else if is(SCENE) {
            let scene_name = r.read_string()?;
            let operation = match r.read_u8()? {
                1 => SceneOperation::LoadAdditive,
                2 => SceneOperation::UnloadAdditive,
                _ => SceneOperation::Normal,
            };
            Message::Scene {
                scene_name,
                operation,
                custom_handling: r.read_bool()?,
            }
        } else if is(COMMAND) {
            Message::Command(call(&mut r)?)
        } else if is(RPC) {
            Message::Rpc(call(&mut r)?)
        } else if is(SPAWN) {
            Message::Spawn(Spawn {
                net_id: r.read_u32()?,
                is_local_player: r.read_bool()?,
                is_owner: r.read_bool()?,
                scene_id: r.read_u64()?,
                asset_id: r.read_u32()?,
                position: r.read_vector3()?,
                rotation: r.read_quaternion()?,
                scale: r.read_vector3()?,
                payload: r.read_bytes_and_size()?.map(<[u8]>::to_vec),
            })
        } else if is(CHANGE_OWNER) {
            Message::ChangeOwner {
                net_id: r.read_u32()?,
                is_owner: r.read_bool()?,
                is_local_player: r.read_bool()?,
            }
        } else if is(OBJECT_DESTROY) {
            Message::ObjectDestroy {
                net_id: r.read_u32()?,
            }
        } else if is(OBJECT_HIDE) {
            Message::ObjectHide {
                net_id: r.read_u32()?,
            }
        } else if is(ENTITY_STATE) {
            Message::EntityState {
                net_id: r.read_u32()?,
                payload: r.read_bytes_and_size()?.unwrap_or_default().to_vec(),
            }
        } else if is(PING) {
            Message::Ping {
                local_time: r.read_f64()?,
            }
        } else if is(PONG) {
            Message::Pong {
                local_time: r.read_f64()?,
            }
        } else {
            return Ok(None);
        };
        Ok(Some(m))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let all = vec![
            Message::Ready,
            Message::AddPlayer,
            Message::Scene {
                scene_name: Some("Assets/_Scenes/Facility.unity".into()),
                operation: SceneOperation::Normal,
                custom_handling: false,
            },
            Message::Command(RemoteCall {
                net_id: 5,
                component_index: 2,
                function_hash: 0xBEEF,
                payload: vec![1, 2],
            }),
            Message::Spawn(Spawn {
                net_id: 9,
                is_local_player: true,
                is_owner: true,
                scene_id: 0x32BF_B268_C7CB_8813,
                asset_id: 0,
                position: [1.0, 2.0, 3.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0; 3],
                payload: Some(vec![7; 20]),
            }),
            Message::EntityState {
                net_id: 3,
                payload: vec![],
            },
            Message::Pong { local_time: 12.5 },
        ];
        for m in all {
            assert_eq!(
                Message::decode(&m.encode()).unwrap(),
                Some(m.clone()),
                "{}",
                m.type_name()
            );
        }
        assert_eq!(Message::decode(&[1, 2]).unwrap(), None);
    }

    #[test]
    fn borrowed_spawn_encoding_matches_owned_message() {
        let spawn = Spawn {
            net_id: 42,
            is_local_player: false,
            is_owner: true,
            scene_id: 7,
            asset_id: 99,
            position: [1.5, -2.0, 3.25],
            rotation: [0.1, 0.2, 0.3, 0.9],
            scale: [2.0; 3],
            payload: Some(vec![0xA5; 37]),
        };
        let mut writer = NetworkWriter::new();
        write_spawn(&mut writer, SpawnRef::from(&spawn));
        assert_eq!(writer.as_bytes(), Message::Spawn(spawn).encode().as_slice());
    }
}
