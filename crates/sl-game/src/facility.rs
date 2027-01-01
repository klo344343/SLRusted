//! Room lights, coffee, and audio-log interactions (`RoomLightController`, `Coffee`).

mod explosion_alarm;

use std::collections::{BTreeMap, HashMap, HashSet};

use mirror_proto::{RemoteCall, function_hash};
use serde_json::json;
use sl_mapgen::data::AnimationCurveData;
use sl_net::{ConnectionId, MirrorServer, server::RELIABLE, world::World};
use sl_proto::{ObjectTemplate, Schema};

use crate::zones::Rooms;

use crate::{
    geometry::{Vec3, add, rotate, sqr_distance},
    objects::set_sync_var,
};

pub(crate) const AUDIO_LOG: &str = "MapGeneration.Spawnables.AudioLog";
const PLAY_AUDIO_LOG: &str =
    "System.Void MapGeneration.Spawnables.AudioLog::RpcPlayLog(System.Single)";
const AUDIO_LOG_COOLDOWN: f64 = 3.0;

struct AudioLog {
    component: u8,
    skip: f32,
    duration: f32,
    ends_at: f64,
    colliders: Vec<(u8, Vec3)>,
}

impl AudioLog {
    fn new(
        template: &ObjectTemplate,
        component: usize,
        position: Vec3,
        rotation: [f32; 4],
    ) -> Option<Self> {
        let behaviour = template.behaviours.get(component)?;
        let skip = behaviour.settings.get("_clipSkipSeconds")?.as_f64()? as f32;
        // The serialized duration is a Double, but ClipDuration is a Single.
        let duration = behaviour.settings.get("_audioDuration")?.as_f64()? as f32 - skip;
        if !skip.is_finite() || skip < 0.0 || !duration.is_finite() || duration <= 0.0 {
            return None;
        }
        let colliders: Vec<_> = template
            .colliders
            .iter()
            .filter(|c| {
                c.target
                    .as_ref()
                    .is_some_and(|t| t.script == AUDIO_LOG && t.object == template.object)
            })
            .map(|c| (c.collider_id, add(position, rotate(rotation, c.point))))
            .collect();
        if colliders.is_empty()
            || !colliders
                .iter()
                .flat_map(|(_, point)| point)
                .all(|x| x.is_finite())
        {
            return None;
        }
        Some(Self {
            component: component.try_into().ok()?,
            skip,
            duration,
            ends_at: 0.0,
            colliders,
        })
    }

    fn send(&self, id: u32, at: f32, world: &World, server: &mut MirrorServer, now: f64) {
        world.send_rpc(
            server,
            RemoteCall {
                net_id: id,
                component_index: self.component,
                function_hash: function_hash(PLAY_AUDIO_LOG),
                payload: at.to_le_bytes().to_vec(),
            },
            true,
            RELIABLE,
            now,
        );
    }
}

pub struct Object {
    pub template: ObjectTemplate,
    pub position: Vec3,
    pub rotation: [f32; 4],
    pub room: Option<usize>,
}

fn gameplay_light_index(object: &Object) -> Option<usize> {
    let index = object.template.behaviour_index("RoomLightController")?;
    object.template.behaviours[index]
        .settings
        .get("<PreventBlackouts>k__BackingField")
        .is_none_or(|value| value.as_bool() == Some(false))
        .then_some(index)
}

const ESCAPE_BARRIER: &str = "EscapeBarrier";

#[derive(serde::Deserialize)]
struct EscapeBarrierSettings {
    center: Vec3,
    extents: Vec3,
    chaos_frames: Vec<[i32; 2]>,
}

struct EscapeBarrier {
    center: Vec3,
    extents: Vec3,
    chaos_frames: Vec<[i32; 2]>,
}

impl EscapeBarrier {
    fn new(
        template: &ObjectTemplate,
        position: Vec3,
        rotation: [f32; 4],
        scale: Vec3,
    ) -> Option<Self> {
        let behaviour = &template.behaviours[template.behaviour_index(ESCAPE_BARRIER)?];
        if !behaviour.enabled || behaviour.sync_var_index("_barrierOpenBitmask").is_none() {
            return None;
        }
        let settings: EscapeBarrierSettings =
            serde_json::from_value(behaviour.settings.get("escape_barrier")?.clone()).ok()?;
        if settings.chaos_frames.is_empty()
            || settings.chaos_frames.len() > u8::BITS as usize
            || settings
                .chaos_frames
                .iter()
                .any(|[first, last]| *first < 0 || first > last)
            || !settings
                .center
                .iter()
                .chain(settings.extents.iter())
                .all(|v| v.is_finite())
            || settings.extents.iter().any(|v| *v <= 0.0)
        {
            return None;
        }
        // CullingMath.TransformBounds transforms the center including object scale,
        // but rotates the serialized bounds size and takes its absolute value.
        let center = add(
            position,
            rotate(
                rotation,
                std::array::from_fn(|i| settings.center[i] * scale[i]),
            ),
        );
        let extents = rotate(rotation, settings.extents).map(f32::abs);
        Some(Self {
            center,
            extents,
            chaos_frames: settings.chaos_frames,
        })
    }

    fn mask(&self, roles: &HashMap<ConnectionId, crate::roles::PlayerRole>, car_frame: i32) -> u8 {
        let civilian_near = roles.values().any(|player| {
            matches!(
                player.role,
                crate::roles::role::CLASS_D | crate::roles::role::SCIENTIST
            ) && (0..3).all(|i| (player.position[i] - self.center[i]).abs() <= self.extents[i])
        });
        self.chaos_frames
            .iter()
            .enumerate()
            .fold(0, |mask, (i, [first, last])| {
                if civilian_near || (*first..=*last).contains(&car_frame) {
                    mask | (1 << i)
                } else {
                    mask
                }
            })
    }
}

#[derive(Default)]
pub struct FacilityObjects {
    pub objects: HashMap<u32, Object>,
    blacklisted_coffee: HashSet<ConnectionId>,
    flicker: HashMap<u32, f32>,
    // Registration in map spawn order mirrors the native OnPlayerAdded subscriptions.
    audio_logs: BTreeMap<u32, AudioLog>,
    explosion_alarms: explosion_alarm::ExplosionAlarms,
    escape_barriers: BTreeMap<u32, EscapeBarrier>,
}

impl FacilityObjects {
    #[allow(clippy::too_many_arguments)]
    pub fn add(
        &mut self,
        id: u32,
        template: &ObjectTemplate,
        position: Vec3,
        rotation: [f32; 4],
        room: Option<usize>,
        schema: &Schema,
        world: &mut World,
    ) {
        if template.behaviour_index("RoomLightController").is_some()
            && let Some(object) = world.get_mut(id)
        {
            let _ = set_sync_var(
                schema,
                template,
                object,
                "RoomLightController",
                "LightsEnabled",
                json!(true),
            );
        }
        self.audio_logs.remove(&id);
        if !template.server_only
            && let Some(component) = template
                .behaviours
                .iter()
                .position(|b| b.script == AUDIO_LOG && b.enabled && b.path == template.object)
        {
            if let Some(log) = AudioLog::new(template, component, position, rotation) {
                self.audio_logs.insert(id, log);
            } else {
                eprintln!(
                    "AudioLog {id} disabled: missing or invalid clip timing/collider; regenerate PB1 identities.json"
                );
            }
        }
        self.explosion_alarms
            .register(id, template, position, room, world);
        self.escape_barriers.remove(&id);
        if template.behaviour_index(ESCAPE_BARRIER).is_some() && !template.server_only {
            let scale = world.get(id).map_or(template.local_scale, |o| o.scale);
            if let Some(barrier) = EscapeBarrier::new(template, position, rotation, scale) {
                self.escape_barriers.insert(id, barrier);
            } else {
                eprintln!(
                    "EscapeBarrier {id}: regenerate identities.json with escape barrier settings"
                );
            }
        }
        self.objects.insert(
            id,
            Object {
                template: template.clone(),
                position,
                rotation,
                room,
            },
        );
    }

    /// EscapeBarrier.ServerUpdateState: retain the client-authored arm motor and send its mask.
    pub(crate) fn update_escape_barriers(
        &self,
        schema: &Schema,
        world: &mut World,
        roles: &HashMap<ConnectionId, crate::roles::PlayerRole>,
        car_frame: i32,
    ) {
        for (&id, barrier) in &self.escape_barriers {
            if let (Some(o), Some(object)) = (self.objects.get(&id), world.get_mut(id)) {
                let _ = set_sync_var(
                    schema,
                    &o.template,
                    object,
                    ESCAPE_BARRIER,
                    "_barrierOpenBitmask",
                    json!(barrier.mask(roles, car_frame)),
                );
            }
        }
    }

    pub fn find_named_near(&self, name: &str, position: Vec3) -> Option<u32> {
        self.objects
            .iter()
            .filter(|(_, o)| o.template.object == name)
            .min_by(|a, b| {
                sqr_distance(a.1.position, position)
                    .total_cmp(&sqr_distance(b.1.position, position))
            })
            .map(|(id, _)| *id)
    }

    /// `RoomIdentifier.GetClosestLightController`: whether the room has a light controller.
    pub fn has_light(&self, room: usize) -> bool {
        self.objects.values().any(|o| {
            o.room == Some(room) && o.template.behaviour_index("RoomLightController").is_some()
        })
    }

    /// PB2 selects the first unprotected light within 50 m in Y, even if it is off.
    /// Stock facility registration follows ascending spawn net ids.
    pub fn room_light_controller(&self, room: usize, camera_y: f32) -> Option<u32> {
        self.objects
            .iter()
            .filter(|(_, o)| {
                o.room == Some(room)
                    && gameplay_light_index(o).is_some()
                    && (o.position[1] - camera_y).abs() <= 50.0
            })
            .map(|(&id, _)| id)
            .min()
    }

    pub(crate) fn audio_log_handles(&self, id: u32) -> bool {
        self.audio_logs.contains_key(&id)
    }

    pub(crate) fn audio_log_in_reach(&self, id: u32, collider: u8, position: Vec3) -> bool {
        position.iter().all(|coordinate| coordinate.is_finite())
            && self.audio_logs.get(&id).is_some_and(|log| {
                log.colliders.iter().any(|&(index, point)| {
                    index == collider
                        && sqr_distance(point, position) <= crate::doors::MAX_DISTANCE.powi(2)
                })
            })
    }

    pub(crate) fn play_audio_log(
        &mut self,
        id: u32,
        now: f64,
        world: &World,
        server: &mut MirrorServer,
    ) -> bool {
        let Some(log) = self.audio_logs.get_mut(&id) else {
            return false;
        };
        // Dedicated IsPlaying uses NetworkTime, including its initial 3 s cooldown.
        if !now.is_finite() || now < log.ends_at + AUDIO_LOG_COOLDOWN || world.get(id).is_none() {
            return false;
        }
        log.send(id, log.skip, world, server, now);
        log.ends_at = now + f64::from(log.duration);
        true
    }

    pub(crate) fn sync_playing_audio_logs(
        &self,
        now: f64,
        world: &World,
        server: &mut MirrorServer,
    ) {
        for (&id, log) in &self.audio_logs {
            // AudioLog.ServerSyncClip sends elapsed play time, not the initial clip skip.
            // It is the same observer-scoped ClientRpc as first playback, not a TargetRpc.
            let elapsed = (now - (log.ends_at - f64::from(log.duration))) as f32;
            if elapsed >= 0.0 && elapsed < log.duration {
                log.send(id, elapsed, world, server, now);
            }
        }
    }

    pub fn coffee_handles(&self, id: u32) -> bool {
        self.objects
            .get(&id)
            .is_some_and(|o| o.template.behaviour_index("Coffee").is_some())
    }

    /// `Coffee.ServerInteract`: once per player lifetime, across all cups.
    #[allow(clippy::too_many_arguments)]
    pub fn drink(
        &mut self,
        schema: &Schema,
        world: &mut World,
        conn: ConnectionId,
        id: u32,
        collider: u8,
        position: Vec3,
    ) -> Option<AnimationCurveData> {
        let object = self.objects.get(&id)?;
        let b = &object.template.behaviours[object.template.behaviour_index("Coffee")?];
        let collider = object.template.colliders.iter().find(|c| {
            c.collider_id == collider && c.target.as_ref().is_some_and(|t| t.script == "Coffee")
        })?;
        let point = add(object.position, rotate(object.rotation, collider.point));
        if !position.iter().all(|v| v.is_finite())
            || sqr_distance(point, position) > crate::doors::MAX_DISTANCE.powi(2)
            || self.blacklisted_coffee.contains(&conn)
        {
            return None;
        }
        let curve = serde_json::from_value(b.settings.get("heal_curve")?.clone()).ok()?;
        let network_object = world.get_mut(id)?;
        {
            set_sync_var(
                schema,
                &object.template,
                network_object,
                "Coffee",
                "IsConsumed",
                json!(true),
            )
            .ok()?;
        }
        self.blacklisted_coffee.insert(conn);
        Some(curve)
    }

    pub fn forget(&mut self, conn: ConnectionId) {
        self.blacklisted_coffee.remove(&conn);
    }

    /// `RoomLightController.ServerFlickerLights`; non-positive duration restores lights.
    pub fn blackout(
        &mut self,
        schema: &Schema,
        world: &mut World,
        room: Option<usize>,
        seconds: f32,
    ) -> usize {
        if !seconds.is_finite() {
            return 0;
        }
        let ids: Vec<u32> = self
            .objects
            .iter()
            .filter(|(_, o)| room.is_none_or(|r| o.room == Some(r)))
            .map(|(&id, _)| id)
            .collect();
        self.flicker_lights(schema, world, &ids, seconds)
    }

    /// PB2 gameplay flicker skips protected controllers. A missing disabled duration leaves
    /// existing dark controllers untouched; direct room lighting operations are separate.
    pub fn flicker_room_lights(
        &mut self,
        schema: &Schema,
        world: &mut World,
        room: usize,
        enabled_seconds: f32,
        disabled_seconds: Option<f32>,
    ) -> usize {
        if !enabled_seconds.is_finite() || disabled_seconds.is_some_and(|s| !s.is_finite()) {
            return 0;
        }
        let ids: Vec<u32> = self
            .objects
            .iter()
            .filter(|(_, o)| o.room == Some(room) && gameplay_light_index(o).is_some())
            .map(|(&id, _)| id)
            .collect();
        let mut count = 0;
        for id in ids {
            let seconds = if self.lights_enabled(world, id) {
                Some(enabled_seconds)
            } else {
                disabled_seconds
            };
            if let Some(seconds) = seconds {
                count += self.flicker_lights(schema, world, &[id], seconds);
            }
        }
        count
    }

    /// Unlike the general light-state query, SCP-079 cannot activate an absent controller.
    pub(crate) fn scp079_light_state(&self, world: &World, id: u32) -> Option<bool> {
        let object = self.objects.get(&id)?;
        let index = gameplay_light_index(object)?;
        let var = object.template.behaviours[index].sync_var_index("LightsEnabled")?;
        let sync = &world.get(id)?.components.get(index)?.state().sync_vars;
        if var >= sync.len() {
            return None;
        }
        match sync.get(var) {
            [0] => Some(false),
            [1] => Some(true),
            _ => None,
        }
    }

    pub(crate) fn flicker_scp079_light(
        &mut self,
        schema: &Schema,
        world: &mut World,
        id: u32,
        seconds: f32,
    ) -> bool {
        seconds.is_finite()
            && self.scp079_light_state(world, id) == Some(true)
            && self.flicker_lights(schema, world, &[id], seconds) == 1
    }

    /// `RoomLightController.IsInDarkenedRoom`: any light controller of the room
    /// within 50 m in Y is disabled.
    pub fn room_darkened(&self, world: &World, room: usize, y: f32) -> bool {
        self.objects.iter().any(|(&id, o)| {
            o.room == Some(room)
                && o.template.behaviour_index("RoomLightController").is_some()
                && (o.position[1] - y).abs() <= 50.0
                && !self.lights_enabled(world, id)
        })
    }

    /// `RoomLightController.LightsEnabled` of the controller `id` (treated as on when unknown).
    pub fn lights_enabled(&self, world: &World, id: u32) -> bool {
        let Some(o) = self.objects.get(&id) else {
            return true;
        };
        let Some(behaviour) = o.template.behaviour_index("RoomLightController") else {
            return true;
        };
        let Some(var) = o.template.behaviours[behaviour].sync_var_index("LightsEnabled") else {
            return true;
        };
        world.get(id).is_none_or(|object| {
            object.components[behaviour]
                .state()
                .sync_vars
                .get(var)
                .first()
                .is_none_or(|enabled| *enabled != 0)
        })
    }

    /// `OverchargeCommand.Overcharge`: every `RoomLightController` in `zone`, or in every room
    /// when it is `None`.
    pub fn blackout_zone(
        &mut self,
        schema: &Schema,
        world: &mut World,
        rooms: &Rooms,
        zone: Option<i32>,
        seconds: f32,
    ) -> usize {
        if !seconds.is_finite() {
            return 0;
        }
        let ids: Vec<u32> = self
            .objects
            .iter()
            .filter(|(_, o)| zone.is_none_or(|z| o.room.is_some_and(|r| rooms.room_zone(r) == z)))
            .map(|(&id, _)| id)
            .collect();
        self.flicker_lights(schema, world, &ids, seconds)
    }

    fn flicker_lights(
        &mut self,
        schema: &Schema,
        world: &mut World,
        ids: &[u32],
        seconds: f32,
    ) -> usize {
        let mut count = 0;
        for &id in ids {
            let Some(o) = self.objects.get(&id) else {
                continue;
            };
            if o.template.behaviour_index("RoomLightController").is_none() {
                continue;
            }
            if let Some(object) = world.get_mut(id) {
                if seconds > 0.0 {
                    self.flicker.insert(id, seconds);
                } else {
                    self.flicker.remove(&id);
                }
                let _ = set_sync_var(
                    schema,
                    &o.template,
                    object,
                    "RoomLightController",
                    "LightsEnabled",
                    json!(seconds <= 0.0),
                );
                count += 1;
            }
        }
        count
    }

    pub(crate) fn on_explosion_grenade(
        &mut self,
        position: Vec3,
        rooms: &Rooms,
        physics: Option<&sl_physics::PhysicsWorld>,
    ) {
        self.explosion_alarms.on_exploded(position, rooms, physics);
    }

    pub(crate) fn on_alarm_death(
        &mut self,
        victim_role: i8,
        position: Vec3,
        kill: &crate::damage::DamageHandler,
        attacker_role: Option<i8>,
        rooms: &Rooms,
        physics: Option<&sl_physics::PhysicsWorld>,
    ) {
        use crate::roles::{is_fpc, team, team_of};
        if !is_fpc(victim_role)
            || matches!(
                kill.kind,
                crate::damage::Kind::Universal { .. }
                    | crate::damage::Kind::Warhead
                    | crate::damage::Kind::Scp956 { .. }
            )
            || kill.attacker.is_none()
            || attacker_role.is_none_or(|role| {
                matches!(team_of(role), team::FOUNDATION_FORCES | team::SCIENTISTS)
            })
        {
            return;
        }
        self.explosion_alarms.on_death(position, rooms, physics);
    }

    pub fn update(&mut self, schema: &Schema, world: &mut World, dt: f32) {
        if !dt.is_finite() || dt < 0.0 {
            return;
        }
        self.explosion_alarms
            .update(schema, world, &self.objects, dt);
        self.flicker.retain(|id, remaining| {
            *remaining -= dt;
            if *remaining > 0.0 {
                return true;
            }
            if let (Some(o), Some(object)) = (self.objects.get(id), world.get_mut(*id)) {
                let _ = set_sync_var(
                    schema,
                    &o.template,
                    object,
                    "RoomLightController",
                    "LightsEnabled",
                    json!(true),
                );
            }
            false
        });
    }

    pub fn set_color(
        &self,
        schema: &Schema,
        world: &mut World,
        room: Option<usize>,
        color: [f32; 4],
    ) {
        if !color.iter().all(|v| v.is_finite()) {
            return;
        }
        for (&id, o) in &self.objects {
            if room.is_some() && o.room != room
                || o.template.behaviour_index("RoomLightController").is_none()
            {
                continue;
            }
            if let Some(object) = world.get_mut(id) {
                let _ = set_sync_var(
                    schema,
                    &o.template,
                    object,
                    "RoomLightController",
                    "OverrideColor",
                    json!({"r":color[0],"g":color[1],"b":color[2],"a":color[3]}),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirror_proto::component::{ComponentState, SyncVars};
    use sl_proto::templates::BehaviourTemplate;

    fn light(protected: bool) -> ObjectTemplate {
        ObjectTemplate {
            scene_id: 0,
            asset_id: 1,
            server_only: false,
            object: "RoomLights".into(),
            local_scale: [1.0; 3],
            local_position: [0.0; 3],
            local_rotation: [0.0, 0.0, 0.0, 1.0],
            net_id_waypoint: false,
            colliders: Vec::new(),
            behaviours: vec![BehaviourTemplate {
                script: "RoomLightController".into(),
                path: "RoomLights".into(),
                enabled: true,
                state: ComponentState::new(SyncVars::new(vec![1], vec![vec![1]]), 0),
                custom_serialize: None,
                unset: Vec::new(),
                sync_vars: vec![("LightsEnabled".into(), "System.Boolean".into())],
                effects: Vec::new(),
                settings: [("<PreventBlackouts>k__BackingField".into(), json!(protected))].into(),
                door: None,
                blast: None,
                elevator: None,
                airlock: None,
                decontamination: Vec::new(),
            }],
        }
    }

    #[test]
    fn escape_barrier_replicates_civilian_presence_and_each_arrival_arm_window() {
        use crate::roles::{PlayerRole, role};
        let schema = serde_json::from_value::<Schema>(json!({
            "messages": [], "behaviours": [], "generated_writers": {},
            "writers": {"System.Byte": "Mirror.NetworkWriterExtensions::WriteByte"}
        }))
        .unwrap();
        let mut template = light(false);
        template.object = "Exit".into();
        let b = &mut template.behaviours[0];
        b.script = ESCAPE_BARRIER.into();
        b.path = template.object.clone();
        b.state = ComponentState::new(SyncVars::new(vec![1], vec![vec![0]]), 0);
        b.sync_vars = vec![("_barrierOpenBitmask".into(), "System.Byte".into())];
        b.settings = [(
            "escape_barrier".into(),
            json!({
                "center": [15.0, -35.0, 0.0], "extents": [7.5, 10.0, 5.0],
                "chaos_frames": [[180, 350], [550, 670]]
            }),
        )]
        .into();
        let mut world = World::new();
        let mut server = MirrorServer::new(Default::default());
        let id = world.spawn(
            &mut server,
            crate::objects::instantiate(&template),
            None,
            0.0,
        );
        let mut facility = FacilityObjects::default();
        facility.add(
            id,
            &template,
            [10.0, 35.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            None,
            &schema,
            &mut world,
        );
        let mut roles = HashMap::new();
        let at = |r| PlayerRole {
            role: r,
            position: [25.0, 0.0, 5.0],
            ..Default::default()
        };
        let check = |world: &mut World, roles: &HashMap<_, _>, frame, mask| {
            facility.update_escape_barriers(&schema, world, roles, frame);
            assert_eq!(
                world.get(id).unwrap().components[0]
                    .state()
                    .sync_vars
                    .get(0),
                [mask]
            );
        };
        check(&mut world, &roles, 0, 0);
        roles.insert(1, at(role::FACILITY_GUARD));
        check(&mut world, &roles, 0, 0);
        roles.insert(1, at(role::CLASS_D));
        check(&mut world, &roles, 0, 3);
        roles.insert(1, at(role::SCIENTIST));
        check(&mut world, &roles, 179, 3);
        roles.get_mut(&1).unwrap().position[2] = 5.01;
        check(&mut world, &roles, 179, 0);
        check(&mut world, &roles, 180, 1);
        check(&mut world, &roles, 350, 1);
        check(&mut world, &roles, 351, 0);
        check(&mut world, &roles, 550, 2);
        check(&mut world, &roles, 670, 2);
        check(&mut world, &roles, 671, 0);
    }

    #[test]
    fn pb2_scp079_uses_first_eligible_light_not_nearest_or_next_enabled() {
        let schema = serde_json::from_value::<Schema>(json!({
            "messages": [], "behaviours": [], "generated_writers": {},
            "writers": {"System.Boolean": "Mirror.NetworkWriterExtensions::WriteBool"}
        }))
        .unwrap();
        let mut world = World::new();
        let mut server = MirrorServer::new(Default::default());
        let mut objects = FacilityObjects::default();
        let protected = light(true);
        let normal = light(false);
        let mut missing_var = normal.clone();
        missing_var.behaviours[0].sync_vars.clear();
        let mut ids = Vec::new();
        for (room, y, template) in [
            (0, 0.0, &protected),
            (0, 50.0, &normal),
            (0, 0.0, &normal),
            (1, 51.0, &normal),
            (2, 0.0, &missing_var),
        ] {
            let id = world.spawn(
                &mut server,
                crate::objects::instantiate(template),
                None,
                0.0,
            );
            objects.add(
                id,
                template,
                [0.0, y, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                Some(room),
                &schema,
                &mut world,
            );
            ids.push(id);
        }
        let [protected, first, near, outside, missing] = ids[..] else {
            panic!("expected five lights");
        };
        assert_eq!(objects.room_light_controller(0, 0.0), Some(first));
        assert_eq!(objects.room_light_controller(1, 0.0), None);
        assert_eq!(objects.room_light_controller(1, 1.0), Some(outside));
        assert_eq!(objects.scp079_light_state(&world, protected), None);
        assert_eq!(objects.scp079_light_state(&world, missing), None);
        assert!(!objects.flicker_scp079_light(&schema, &mut world, protected, 1.0));
        assert!(!objects.flicker_scp079_light(&schema, &mut world, missing, 1.0));
        assert!(objects.flicker_scp079_light(&schema, &mut world, first, 1.0));
        assert_eq!(objects.room_light_controller(0, 0.0), Some(first));
        assert_eq!(objects.scp079_light_state(&world, first), Some(false));
        assert!(!objects.flicker_scp079_light(&schema, &mut world, first, 1.0));
        assert!(objects.lights_enabled(&world, near));
        assert!(objects.lights_enabled(&world, protected));
        objects.update(&schema, &mut world, 1.0);
        assert_eq!(objects.scp079_light_state(&world, first), Some(true));
        world.destroy(&mut server, first, 1.0);
        assert_eq!(objects.scp079_light_state(&world, first), None);
        assert!(!objects.flicker_scp079_light(&schema, &mut world, first, 1.0));
    }
}
