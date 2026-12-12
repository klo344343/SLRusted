use std::collections::HashMap;
use std::sync::Arc;

use sl_net::{
    MirrorServer,
    world::{NetObject, World},
};
use sl_proto::ObjectTemplate;

use super::Searches;
use crate::doors::Doors;
use crate::geometry::{Vec3, rotate, sqr_distance};
use crate::grenades::He;
use crate::scp244::transfer::Layout;
use crate::scp244::{Fog, PICKUP, Settings, State};

/// `Scp244Utils.CheckVisibility`: inside this squared distance fog never hides anything (8.6 m).
const SIGHT_IGNORE_DISTANCE_SQ: f32 = 73.96;
use crate::zones::Rooms;

pub(super) struct Jar {
    fog: Fog,
    component: usize,
    size: usize,
    state: usize,
}

impl Jar {
    fn sync(&self, object: &mut NetObject) {
        let vars = &mut object.components[self.component].state_mut().sync_vars;
        vars.set(self.state, vec![self.fog.state as u8]);
        vars.set(self.size, vec![self.fog.size_byte()]);
    }
}

impl Searches {
    pub(crate) fn set_jar_settings(&mut self, settings: HashMap<i32, Arc<Settings>>) {
        self.jar_settings = settings;
    }

    pub(super) fn register_jar(
        &mut self,
        net_id: u32,
        item_type: i32,
        template: &ObjectTemplate,
        object: &NetObject,
    ) {
        let Some(settings) = self.jar_settings.get(&item_type) else {
            return;
        };
        let Some(component) = template.behaviour_index(PICKUP) else {
            return;
        };
        let behaviour = &template.behaviours[component];
        let Some((state, size)) = behaviour
            .sync_var_index("_syncState")
            .zip(behaviour.sync_var_index("_syncSizePercent"))
        else {
            return;
        };
        let state_byte = object.components[component]
            .state()
            .sync_vars
            .get(state)
            .first()
            .copied();
        let initial = if state_byte == Some(State::Active as u8) {
            State::Active
        } else {
            State::Idle
        };
        self.jars.insert(
            net_id,
            Jar {
                fog: Fog::new(settings.clone(), initial),
                component,
                size,
                state,
            },
        );
    }

    pub(crate) fn scp244_state(&self, net_id: u32) -> Option<crate::scp244::State> {
        self.jars.get(&net_id).map(|jar| jar.fog.state)
    }

    pub(super) fn jar_search_time(&self, net_id: u32) -> f32 {
        self.jars
            .get(&net_id)
            .filter(|jar| jar.fog.state == State::Active)
            .map_or(0.0, |jar| jar.fog.settings.search_seconds)
    }

    /// The networked jar stays for the disappearing fog after its model is gone.
    pub(crate) fn hide_jar(&mut self, net_id: u32, state: State, world: &mut World) -> bool {
        let Some(jar) = self.jars.get_mut(&net_id) else {
            return false;
        };
        jar.fog.hide_model(state);
        if let Some(object) = world.get_mut(net_id) {
            jar.sync(object);
        }
        self.untrack_pickup(net_id);
        true
    }

    pub(crate) fn resample_jar_rooms(&mut self) {
        for jar in self.jars.values_mut() {
            jar.fog.resample_bounds();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_jars(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        facility: Option<(&Layout, &Doors)>,
        rooms: &Rooms,
        physics: Option<&sl_physics::PhysicsWorld>,
        now: f64,
        simulation_now: f64,
        dt: f32,
    ) {
        self.jars.retain(|&id, jar| {
            let Some(object) = world.get(id) else {
                return false;
            };
            let up_dot = rotate(object.rotation, [0.0, 1.0, 0.0])[1];
            if let Some((layout, doors)) = facility {
                jar.fog.advance_bounds(
                    object.position,
                    layout,
                    rooms,
                    physics,
                    |door| doors.fog_portal_open(world, door),
                    simulation_now,
                    dt,
                );
            }
            if !jar.fog.step(dt, up_dot) {
                world.destroy(server, id, now);
                return false;
            }
            if let Some(object) = world.get_mut(id) {
                jar.sync(object);
            }
            true
        });
    }

    pub(crate) fn jar_exposure(
        &self,
        camera: Vec3,
        world: &World,
        rooms: &Rooms,
        physics: Option<&sl_physics::PhysicsWorld>,
    ) -> f32 {
        self.jars
            .iter()
            .filter_map(|(&id, jar)| {
                let position = world.get(id)?.position;
                let exposure = jar.fog.exposure(position, camera);
                if exposure > 0.0
                    && !jar.fog.has_bounds()
                    && rooms.room_at(position, physics) != rooms.room_at(camera, physics)
                    && physics.is_some_and(|physics| {
                        physics.linecast(position, camera, physics.layers().mask(&["Door"]))
                    })
                {
                    return None;
                }
                Some(exposure)
            })
            .sum()
    }

    /// `Scp244Utils.CheckVisibility`: whether any deployed cloud swallows the segment from
    /// `observer` to `target`. Beyond 8.6 m (`73.96` squared) a cloud in the way hides the target
    /// from `VisionInformation`, which feeds the SCP-1853 dangers and other view checks.
    pub(crate) fn fog_blocks_sight(&self, observer: Vec3, target: Vec3, world: &World) -> bool {
        if sqr_distance(observer, target) <= SIGHT_IGNORE_DISTANCE_SQ {
            return false;
        }
        self.jars.iter().any(|(&id, jar)| {
            world
                .get(id)
                .is_some_and(|object| jar.fog.blocks_sight(object.position, observer, target))
        })
    }

    /// `Scp244DeployablePickup.Damage`: only explosions damage it, and the fog outlives its model.
    pub(crate) fn explode_jars(
        &mut self,
        blast: &He,
        center: Vec3,
        world: &mut World,
        server: &mut MirrorServer,
        physics: Option<&sl_physics::PhysicsWorld>,
        now: f64,
    ) {
        let mut destroyed = Vec::new();
        for (&id, jar) in &mut self.jars {
            let Some(object) = world.get(id) else {
                continue;
            };
            if jar.fog.state.model_destroyed() {
                continue;
            }
            let squared = sqr_distance(object.position, center);
            if squared > blast.radius * blast.radius
                || physics.is_some_and(|physics| {
                    physics.linecast(
                        object.position,
                        center,
                        physics.layers().mask(&["Default", "Glass", "CCTV", "Door"]),
                    )
                })
            {
                continue;
            }
            jar.fog.health -= blast.damage_at(squared.sqrt()).max(0.0);
            if jar.fog.health <= 0.0 {
                destroyed.push(id);
            }
        }
        for id in destroyed {
            let searchers: Vec<_> = self
                .active
                .iter()
                .filter_map(|(&conn, search)| (search.target == id).then_some(conn))
                .collect();
            for conn in searchers {
                self.cancel(conn, world, server, now);
            }
            self.hide_jar(id, State::Destroyed, world);
        }
    }
}
