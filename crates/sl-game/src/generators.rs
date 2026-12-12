//! `Scp079Generator`: server-side interaction state and activation timing.

use std::collections::HashMap;

use mirror_proto::{NetworkWriter, RemoteCall, function_hash};
use sl_net::server::RELIABLE;
use sl_net::{ConnectionId, MirrorServer, world::World};
use sl_proto::ObjectTemplate;
use sl_proto::templates::BehaviourTemplate;

use crate::objectives::HubFootprint;
use crate::{
    doors::{Interactor, PermissionFeedback},
    geometry,
};

const SCRIPT: &str = "MapGeneration.Distributors.Scp079Generator";
const FLAGS: &str = "_flags";
const SYNC_TIME: &str = "_syncTime";
const TOTAL_ACTIVATION: &str = "_totalActivationTime";
const TOTAL_DEACTIVATION: &str = "_totalDeactivationTime";

const UNLOCKED: u8 = 2;
const OPEN: u8 = 4;
const ACTIVATING: u8 = 8;
const ENGAGED: u8 = 16;
const RPC_DENIED: &str = "System.Void MapGeneration.Distributors.GeneratorBase::RpcDenied(Interactables.Interobjects.DoorUtils.DoorPermissionFlags)";

pub mod collider {
    pub const DOOR: u8 = 0;
    pub const SWITCH: u8 = 1;
    pub const CANCEL_BUTTON: u8 = 2;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interaction {
    Changed(u32),
    Denied(u32),
    Ignored,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activated {
    pub net_id: u32,
    pub actor: Option<(ConnectionId, HubFootprint)>,
}

#[derive(Clone)]
struct Collider {
    id: u8,
    point: [f32; 3],
}

struct Generator {
    component: usize,
    flags_index: usize,
    sync_time_index: usize,
    flags: u8,
    sync_time: i16,
    total_activation: f32,
    total_deactivation: f32,
    required_permission: u16,
    denied_cooldown: f32,
    door_cooldown: f32,
    unlock_cooldown: f32,
    lever_delay: f32,
    target_cooldown: f32,
    next_interaction: f64,
    next_denied: f64,
    colliders: Vec<Collider>,
    progress: f32,
    last_update: f64,
    activation_started: Option<f64>,
    activator: Option<(ConnectionId, HubFootprint)>,
}

#[derive(Default)]
pub struct Generators {
    entries: HashMap<u32, Generator>,
    /// Number of generators that ran the activation/retraction update. Diagnostic for the idle
    /// regression test; advancing `last_update` on early-out is not counted as work.
    update_steps: u64,
}

fn setting_f32(b: &BehaviourTemplate, key: &str) -> Option<f32> {
    let v = b.settings.get(key)?.as_f64()? as f32;
    (v.is_finite() && v >= 0.0).then_some(v)
}

fn setting_u16(b: &BehaviourTemplate, key: &str) -> Option<u16> {
    u16::try_from(b.settings.get(key)?.as_u64()?).ok()
}

fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    geometry::rotate(q, v)
}

impl Generators {
    pub fn handles(&self, net_id: u32) -> bool {
        self.entries.contains_key(&net_id)
    }

    /// Registers generator state from the extracted prefab and world pose.
    pub fn add(
        &mut self,
        net_id: u32,
        template: &ObjectTemplate,
        position: [f32; 3],
        rotation: [f32; 4],
        now: f64,
    ) -> bool {
        let Some((component, behavior)) = template
            .behaviours
            .iter()
            .enumerate()
            .find(|(_, b)| b.script == SCRIPT)
        else {
            return false;
        };
        let (
            Some(flags_index),
            Some(sync_time_index),
            Some(_activation_index),
            Some(_deactivation_index),
        ) = (
            behavior.sync_var_index(FLAGS),
            behavior.sync_var_index(SYNC_TIME),
            behavior.sync_var_index(TOTAL_ACTIVATION),
            behavior.sync_var_index(TOTAL_DEACTIVATION),
        )
        else {
            return false;
        };
        let (
            Some(required_permission),
            Some(denied_cooldown),
            Some(door_cooldown),
            Some(unlock_cooldown),
            Some(lever_delay),
        ) = (
            setting_u16(behavior, "_requiredPermission"),
            setting_f32(behavior, "_deniedCooldownTime"),
            setting_f32(behavior, "_doorToggleCooldownTime"),
            setting_f32(behavior, "_unlockCooldownTime"),
            setting_f32(behavior, "_leverDelay"),
        )
        else {
            return false;
        };
        let read_u8 = |name: &str| {
            mirror_proto::NetworkReader::new(
                behavior.state.sync_vars.get(behavior.sync_var_index(name)?),
            )
            .read_u8()
            .ok()
        };
        let read_i16 = |name: &str| {
            mirror_proto::NetworkReader::new(
                behavior.state.sync_vars.get(behavior.sync_var_index(name)?),
            )
            .read_i16()
            .ok()
        };
        let read_f32 = |name: &str| {
            mirror_proto::NetworkReader::new(
                behavior.state.sync_vars.get(behavior.sync_var_index(name)?),
            )
            .read_f32()
            .ok()
        };
        let (Some(flags), Some(sync_time), Some(total_activation), Some(total_deactivation)) = (
            read_u8(FLAGS),
            read_i16(SYNC_TIME),
            read_f32(TOTAL_ACTIVATION),
            read_f32(TOTAL_DEACTIVATION),
        ) else {
            return false;
        };
        if !total_activation.is_finite()
            || total_activation <= 0.0
            || !total_deactivation.is_finite()
            || total_deactivation <= 0.0
            || !position.iter().all(|v| v.is_finite())
        {
            return false;
        }
        let colliders = template
            .colliders
            .iter()
            .filter(|c| {
                c.target
                    .as_ref()
                    .is_some_and(|target| target.script == SCRIPT)
            })
            .map(|c| Collider {
                id: c.collider_id,
                point: geometry::add(position, rotate(rotation, c.point)),
            })
            .collect();
        self.entries.insert(
            net_id,
            Generator {
                component,
                flags_index,
                sync_time_index,
                flags,
                sync_time,
                total_activation,
                total_deactivation,
                required_permission,
                denied_cooldown,
                door_cooldown,
                unlock_cooldown,
                lever_delay,
                target_cooldown: 0.0,
                next_interaction: now,
                next_denied: now,
                colliders,
                progress: if flags & ACTIVATING != 0 {
                    (total_activation - sync_time as f32).max(0.0)
                } else {
                    0.0
                },
                last_update: now,
                activation_started: (flags & ACTIVATING != 0).then_some(now),
                activator: None,
            },
        );
        true
    }

    /// `Scp079Generator.ServerInteract` collider ids.
    #[allow(clippy::too_many_arguments)]
    pub fn interact_with_feedback(
        &mut self,
        net_id: u32,
        collider_id: u8,
        player: Interactor,
        role_is_scp: bool,
        conn: ConnectionId,
        actor: HubFootprint,
        now: f64,
        world: &mut World,
        server: &mut MirrorServer,
    ) -> (Interaction, Option<PermissionFeedback>) {
        let required = self.entries.get(&net_id).and_then(|generator| {
            (collider_id == collider::DOOR
                && generator.flags & UNLOCKED == 0
                && !player.bypass
                && generator.required_permission != 0)
                .then_some(generator.required_permission)
        });
        let result = self.interact(
            net_id,
            collider_id,
            player,
            role_is_scp,
            conn,
            actor,
            now,
            world,
            server,
        );
        let feedback = required.and_then(|required| {
            let success = match result {
                Interaction::Changed(_) => true,
                Interaction::Denied(_) => false,
                Interaction::Ignored => return None,
            };
            Some(PermissionFeedback {
                required,
                success,
                requester: None,
            })
        });
        (result, feedback)
    }

    /// The interaction without the optional permission-provider feedback.
    #[allow(clippy::too_many_arguments)]
    pub fn interact(
        &mut self,
        net_id: u32,
        collider_id: u8,
        player: Interactor,
        role_is_scp: bool,
        conn: ConnectionId,
        actor: HubFootprint,
        now: f64,
        world: &mut World,
        server: &mut MirrorServer,
    ) -> Interaction {
        let Some(g) = self.entries.get_mut(&net_id) else {
            return Interaction::Ignored;
        };
        let Some(collider) = g.colliders.iter().find(|c| c.id == collider_id) else {
            return Interaction::Ignored;
        };
        if !player.alive
            || !player.position.iter().all(|v| v.is_finite())
            || geometry::sqr_distance(player.position, collider.point)
                > crate::doors::MAX_DISTANCE * crate::doors::MAX_DISTANCE
            || now < g.next_interaction
            || (collider_id != collider::DOOR && g.flags & OPEN == 0)
        {
            return Interaction::Ignored;
        }
        match collider_id {
            collider::DOOR if g.flags & UNLOCKED != 0 => {
                g.flags ^= OPEN;
                g.target_cooldown = g.door_cooldown;
                g.next_interaction = now + g.target_cooldown as f64;
            }
            collider::DOOR
                if !player.bypass
                    && !crate::doors::check_permissions(
                        g.required_permission,
                        false,
                        player.permissions,
                    ) =>
            {
                if now < g.next_denied {
                    return Interaction::Ignored;
                }
                g.next_denied = now + g.denied_cooldown as f64;
                let mut writer = NetworkWriter::new();
                writer.write_u16(player.permissions);
                world.send_rpc(
                    server,
                    RemoteCall {
                        net_id,
                        component_index: g.component as u8,
                        function_hash: function_hash(RPC_DENIED),
                        payload: writer.into_bytes(),
                    },
                    true,
                    RELIABLE,
                    now,
                );
                return Interaction::Denied(net_id);
            }
            collider::DOOR => {
                g.flags |= UNLOCKED;
                g.target_cooldown = g.unlock_cooldown;
                g.next_interaction = now + g.target_cooldown as f64;
            }
            collider::SWITCH
                if (role_is_scp && g.flags & ACTIVATING == 0) || g.flags & ENGAGED != 0 =>
            {
                return Interaction::Ignored;
            }
            collider::SWITCH => {
                if g.flags & ACTIVATING == 0 {
                    g.flags |= ACTIVATING;
                    g.activation_started = Some(now + g.lever_delay as f64);
                    g.activator = Some((conn, actor));
                } else {
                    g.flags &= !ACTIVATING;
                    g.activation_started = None;
                    g.activator = None;
                }
                g.target_cooldown = g.door_cooldown;
                g.next_interaction = now + g.target_cooldown as f64;
            }
            collider::CANCEL_BUTTON if g.flags & ACTIVATING != 0 && g.flags & ENGAGED == 0 => {
                g.flags &= !ACTIVATING;
                g.activation_started = None;
                g.activator = None;
                g.target_cooldown = g.unlock_cooldown;
                g.next_interaction = now + g.target_cooldown as f64;
            }
            collider::CANCEL_BUTTON => return Interaction::Ignored,
            _ => return Interaction::Ignored,
        }
        Self::sync(g, world, net_id);
        Interaction::Changed(net_id)
    }

    /// Advance the native activation/deactivation timer and return newly engaged generators.
    pub fn update(&mut self, world: &mut World, now: f64) -> Vec<Activated> {
        self.update_inner(world, now, None)
    }

    /// Native lever delay is wall-clock; activation progress follows Unity `Time.deltaTime`.
    pub fn update_with_simulation(
        &mut self,
        world: &mut World,
        now: f64,
        simulation_dt: f32,
    ) -> Vec<Activated> {
        self.update_inner(world, now, Some(simulation_dt.max(0.0)))
    }

    fn update_inner(
        &mut self,
        world: &mut World,
        now: f64,
        simulation_dt: Option<f32>,
    ) -> Vec<Activated> {
        #[cfg(feature = "profiling")]
        let _span = sl_profiling::begin(sl_profiling::scopes::GENERATORS);
        let mut events = Vec::new();
        for (&net_id, g) in &mut self.entries {
            // Any external write to `_flags`/`_syncTime` (generated setter, generic
            // `set_sync_var`, or a direct `sync_vars` replacement) must invalidate the idle
            // early-out. Adopt the published values, then run the full update below, which writes
            // the locally reconciled values back.
            let published = Self::published_state(g, world, net_id);
            let external_change = published
                .is_some_and(|(flags, sync_time)| flags != g.flags || sync_time != g.sync_time);
            if let Some((flags, sync_time)) = published
                && external_change
            {
                g.flags = flags;
                g.sync_time = sync_time;
            }
            if !external_change
                && g.flags & ACTIVATING == 0
                && g.activation_started.is_none()
                && g.progress <= 0.0
                && g.sync_time == g.total_activation as i16
            {
                g.last_update = now;
                continue;
            }
            self.update_steps += 1;
            let previous_update = g.last_update;
            let dt = simulation_dt.unwrap_or((now - previous_update).max(0.0) as f32);
            g.last_update = now;
            let previous_flags = g.flags;
            let previous_sync_time = g.sync_time;
            let was_full = g.progress >= g.total_activation;
            if !was_full {
                // ServerUpdate publishes SyncTime from the pre-frame progress.
                g.sync_time = (g.total_activation - g.progress).floor() as i16;
            }
            let activation_ready = g.flags & ACTIVATING != 0
                && g.activation_started
                    .is_some_and(|start| now - start > g.lever_delay as f64);
            if activation_ready {
                if was_full && g.flags & ENGAGED == 0 {
                    g.flags = (g.flags | ENGAGED) & !ACTIVATING;
                    let actor = g.activator.take();
                    g.activation_started = None;
                    events.push(Activated { net_id, actor });
                } else if !was_full {
                    let active_dt = if let Some(scaled_dt) = simulation_dt {
                        let wall_dt = (now - previous_update).max(0.0);
                        if wall_dt == 0.0 {
                            0.0
                        } else {
                            let active_wall_dt = (now
                                - previous_update.max(g.activation_started.unwrap_or(now)))
                            .clamp(0.0, wall_dt);
                            scaled_dt * (active_wall_dt / wall_dt) as f32
                        }
                    } else {
                        g.activation_started.map_or(dt, |start| {
                            (now - previous_update.max(start)).max(0.0) as f32
                        })
                    };
                    g.progress = (g.progress + active_dt).min(g.total_activation);
                }
            } else if !was_full && g.progress > 0.0 {
                g.progress = (g.progress - g.total_activation / g.total_deactivation * dt).max(0.0);
            }
            if g.flags != previous_flags || g.sync_time != previous_sync_time {
                Self::sync(g, world, net_id);
            }
        }
        events
    }

    /// Diagnostic counter: how many generators ran the full update. The idle early-out still
    /// advances `last_update`, but is not counted as work.
    pub fn update_steps(&self) -> u64 {
        self.update_steps
    }

    /// `Scp079Generator.Engaged` of every generator, and the total count
    /// (`Scp079Recontainer.AllGenerators`).
    pub fn engaged_count(&self) -> (usize, usize) {
        let engaged = self
            .entries
            .values()
            .filter(|g| g.flags & ENGAGED != 0)
            .count();
        (engaged, self.entries.len())
    }

    /// `Scp079Recontainer.OnServerRoleChanged`: force every generator's `Engaged` flag.
    pub fn engage_all(&mut self, world: &mut World) {
        let ids: Vec<u32> = self.entries.keys().copied().collect();
        for id in ids {
            if let Some(g) = self.entries.get_mut(&id) {
                g.flags |= ENGAGED;
                g.flags &= !ACTIVATING;
                g.activation_started = None;
                g.activator = None;
                Self::sync(g, world, id);
            }
        }
    }

    fn sync(g: &Generator, world: &mut World, net_id: u32) {
        if let Some(object) = world.get_mut(net_id) {
            let vars = &mut object.components[g.component].state_mut().sync_vars;
            vars.set(g.flags_index, vec![g.flags]);
            vars.set(g.sync_time_index, g.sync_time.to_le_bytes().to_vec());
        }
    }

    /// Decode the two SyncVars the idle cache watches. A missing object means there is no
    /// observable SyncVar to invalidate from, so the local values stand.
    fn published_state(g: &Generator, world: &World, net_id: u32) -> Option<(u8, i16)> {
        let object = world.get(net_id)?;
        let vars = &object.components.get(g.component)?.state().sync_vars;
        if g.flags_index >= vars.len() || g.sync_time_index >= vars.len() {
            return None;
        }
        let flags = *vars.get(g.flags_index).first()?;
        let bytes = vars.get(g.sync_time_index);
        let sync_time = i16::from_le_bytes([*bytes.first()?, *bytes.get(1)?]);
        Some((flags, sync_time))
    }
}

#[cfg(test)]
mod tests {
    use mirror_proto::component::{ComponentState, SyncVars};
    use sl_net::{MirrorServer, ServerConfig, world::NetObject};

    use super::*;

    fn generator(flags: u8, progress: f32) -> Generator {
        Generator {
            component: 0,
            flags_index: 0,
            sync_time_index: 1,
            flags,
            sync_time: 100,
            total_activation: 100.0,
            total_deactivation: 100.0,
            required_permission: 0,
            denied_cooldown: 0.0,
            door_cooldown: 0.0,
            unlock_cooldown: 0.0,
            lever_delay: 0.0,
            target_cooldown: 0.0,
            next_interaction: 0.0,
            next_denied: 0.0,
            colliders: Vec::new(),
            progress,
            last_update: 0.0,
            activation_started: (flags & ACTIVATING != 0).then_some(0.0),
            activator: None,
        }
    }

    fn world_generator(flags: u8, sync_time: i16) -> (World, u32) {
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut world = World::new();
        let state = ComponentState::new(
            SyncVars::new(
                vec![3],
                vec![vec![flags], sync_time.to_le_bytes().to_vec(), vec![0]],
            ),
            0,
        );
        let id = world.spawn(
            &mut server,
            NetObject::new(0, 0, vec![Box::new(state)]),
            None,
            0.0,
        );
        (world, id)
    }

    #[test]
    fn generator_progress_and_retraction_follow_scaled_delta() {
        let mut generators = Generators::default();
        let mut activating = generator(ACTIVATING, 0.0);
        activating.activation_started = Some(0.5);
        generators.entries.insert(7, activating);
        let mut world = World::default();
        generators.update_with_simulation(&mut world, 1.0, 0.01);
        assert!((generators.entries[&7].progress - 0.005).abs() < f32::EPSILON);

        generators.entries.insert(7, generator(0, 50.0));
        generators.update_with_simulation(&mut world, 2.0, 0.01);
        assert!((generators.entries[&7].progress - 49.99).abs() < 1e-4);
    }

    /// An idle generator may skip the activation/retraction math, but it must still advance its
    /// wall-clock timestamp: the next activation scales `simulation_dt` by that interval.
    #[test]
    fn idle_generator_keeps_its_timestamp_before_reactivation() {
        let (mut world, id) = world_generator(0, 100);
        let mut generators = Generators::default();
        let mut idle = generator(0, 0.0);
        idle.last_update = 1.0;
        generators.entries.insert(id, idle);

        generators.update_with_simulation(&mut world, 100.0, 0.25);
        let after_register = generators.update_steps();
        for tick in 1..=600 {
            generators.update_with_simulation(&mut world, 100.0 + tick as f64 / 60.0, 0.25);
        }
        assert_eq!(
            generators.update_steps(),
            after_register,
            "an idle generator must not be stepped on later ticks"
        );
        assert_eq!(generators.entries[&id].last_update, 110.0);
        assert_eq!(generators.entries[&id].progress, 0.0);

        {
            let g = generators.entries.get_mut(&id).unwrap();
            g.flags |= ACTIVATING;
            g.activation_started = Some(110.0);
            Generators::sync(g, &mut world, id);
        }
        generators.update_with_simulation(&mut world, 111.0, 0.25);
        assert!(
            (generators.entries[&id].progress - 0.25).abs() < 1e-6,
            "the skipped idle interval must not stretch the next activation"
        );
    }

    /// An external `SyncVars` replacement must defeat the idle early-out. Without the byte check
    /// the generator would stay parked and never publish the locally reconciled state again.
    #[test]
    fn external_generator_syncvar_change_forces_an_update_and_is_reconciled() {
        let (mut world, id) = world_generator(0, 100);
        let mut generators = Generators::default();
        generators.entries.insert(id, generator(0, 0.0));
        generators.update_with_simulation(&mut world, 1.0, 0.25);
        let after_idle = generators.update_steps();

        let replacement = ComponentState::new(
            SyncVars::new(
                vec![3],
                vec![vec![ACTIVATING], 50i16.to_le_bytes().to_vec(), vec![0]],
            ),
            0,
        );
        world.get_mut(id).unwrap().components[0] = Box::new(replacement);

        generators.update_with_simulation(&mut world, 2.0, 0.25);
        assert!(
            generators.update_steps() > after_idle,
            "an external SyncVar write must wake the generator"
        );
        let g = &generators.entries[&id];
        assert_eq!(g.flags, ACTIVATING);
        assert_eq!(g.sync_time, 100);
        let vars = &world.get(id).unwrap().components[0].state().sync_vars;
        assert_eq!(vars.get(0), &[ACTIVATING]);
        assert_eq!(vars.get(1), &100i16.to_le_bytes());
    }
}
