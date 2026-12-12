//! Breakable facility windows (`BreakableWindow` / `BreakableWindowStatus` SyncVar + physics
//! collider group toggling).
//!
//! Wave 2 owner: Slice 8 (`author-destructibles`).

use std::collections::HashMap;

use sl_net::ConnectionId;
use sl_net::world::World;
use sl_physics::PhysicsWorld;
use sl_proto::{ObjectTemplate, Schema};

use crate::geometry::{Vec3, sqr_distance};

/// `BreakableWindow.Health`'s initializer when the prefab has no override.
const HEALTH: f32 = 30.0;

#[derive(Clone, Debug)]
pub struct WindowInstance {
    pub net_id: u32,
    pub component: usize,
    pub template: ObjectTemplate,
    pub position: Vec3,
    pub rotation: [f32; 4],
    pub max_health: f32,
    pub health: f32,
    pub broken: bool,
    /// `BreakableWindow._preventScpDamage`: SCP attackers cannot damage it.
    pub prevent_scps: bool,
    /// `BreakableWindow.LastAttacker`: the connection that last damaged the window (the
    /// recontainer credits it for the kill).
    pub last_attacker: Option<ConnectionId>,
}

#[derive(Clone, Debug, Default)]
pub struct BreakableWindows {
    pub windows: HashMap<u32, WindowInstance>,
}

impl BreakableWindows {
    pub fn add_from_template(
        &mut self,
        net_id: u32,
        template: &ObjectTemplate,
        position: Vec3,
        rotation: [f32; 4],
    ) -> bool {
        let Some(component) = template.behaviour_index("MapGeneration.Spawnables.BreakableGlass")
        else {
            return false;
        };
        let b = &template.behaviours[component];
        // `BreakableWindow.health` is a serialized prefab field: the values differ per window
        // (5, 10, 20, 45, 120 in 14.2.9) and only fall back to the `= 30f` initializer when the
        // prefab omits it.
        let health = b
            .settings
            .get("Health")
            .and_then(serde_json::Value::as_f64)
            .map(|h| h as f32)
            .filter(|h| h.is_finite() && *h > 0.0)
            .unwrap_or(HEALTH);
        let prevent_scps = b.settings.get("_preventScpDamage").is_some_and(|flag| {
            flag.as_bool()
                .unwrap_or_else(|| flag.as_i64().unwrap_or(0) != 0)
        });
        self.windows.insert(
            net_id,
            WindowInstance {
                net_id,
                component,
                template: template.clone(),
                position,
                rotation,
                max_health: health,
                health,
                broken: false,
                prevent_scps,
                last_attacker: None,
            },
        );
        true
    }

    pub fn handles(&self, net_id: u32) -> bool {
        self.windows.contains_key(&net_id)
    }

    pub fn is_broken(&self, net_id: u32) -> bool {
        self.windows.get(&net_id).is_some_and(|w| w.broken)
    }

    pub fn sync_physics(&self, physics: &mut PhysicsWorld) {
        for (&net_id, w) in &self.windows {
            physics.set_group_enabled(net_id, !w.broken);
        }
    }

    /// `BreakableWindow.Damage`: subtracts health and, at zero, sets the `IsBroken` SyncVar and
    /// disables the window's colliders (the client's `BreakWindow`). Returns `false` when
    /// `_preventScps` refuses an SCP attacker, like `CheckDamagePerms`.
    pub fn apply_damage(
        &mut self,
        net_id: u32,
        damage: f32,
        attacker_is_scp: bool,
        schema: &Schema,
        world: &mut World,
        physics: Option<&mut PhysicsWorld>,
    ) -> bool {
        self.apply_damage_by(
            net_id,
            damage,
            attacker_is_scp,
            None,
            schema,
            world,
            physics,
        )
    }

    /// `apply_damage` with the attacking connection recorded as `LastAttacker`.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_damage_by(
        &mut self,
        net_id: u32,
        damage: f32,
        attacker_is_scp: bool,
        attacker: Option<ConnectionId>,
        schema: &Schema,
        world: &mut World,
        physics: Option<&mut PhysicsWorld>,
    ) -> bool {
        let Some(window) = self.windows.get_mut(&net_id) else {
            return false;
        };
        if window.prevent_scps && attacker_is_scp {
            return false;
        }
        if !damage.is_finite() {
            return false;
        }
        if attacker.is_some() {
            window.last_attacker = attacker;
        }
        window.health -= damage;
        if window.health > 0.0 || window.broken {
            return true;
        }
        window.broken = true;
        if let Some(object) = world.get_mut(net_id) {
            let _ = crate::objects::set_sync_var(
                schema,
                &window.template,
                object,
                "MapGeneration.Spawnables.BreakableGlass",
                "_isBroken",
                serde_json::Value::Bool(true),
            );
        }
        if let Some(physics) = physics {
            physics.set_group_enabled(net_id, false);
        }
        true
    }

    /// Damage every unbroken window whose collider overlaps the sphere around `position`. Used
    /// by SCP-173's blink (`Scp173TeleportAbility.ServerProcessCmd`), which calls
    /// `BreakableWindow.Damage(component.health, ...)` for every `Physics.OverlapSphereNonAlloc`
    /// hit on the Glass layer. The collider's group is the window's net id (the collision world
    /// groups glass by owner), so a large pane whose pivot is outside the radius still breaks
    /// when its surface is touched. Without a collision world the window centre is the only
    /// available approximation.
    #[allow(clippy::too_many_arguments)]
    pub fn damage_near(
        &mut self,
        position: Vec3,
        radius: f32,
        attacker_is_scp: bool,
        attacker: Option<ConnectionId>,
        schema: &Schema,
        world: &mut World,
        mut physics: Option<&mut PhysicsWorld>,
    ) -> usize {
        if !radius.is_finite() || radius < 0.0 {
            return 0;
        }
        let near: Vec<(u32, f32)> = match physics.as_deref() {
            Some(physics) => {
                let Some(glass) = physics.layers().index("Glass") else {
                    return 0;
                };
                let mut hits: Vec<u32> = physics
                    .overlap_sphere(
                        position,
                        radius,
                        sl_physics::Filter {
                            layers: 1u32 << glass,
                            triggers: true,
                        },
                    )
                    .into_iter()
                    .map(|overlap| overlap.group)
                    .filter(|group| self.windows.get(group).is_some_and(|w| !w.broken))
                    .collect();
                hits.sort_unstable();
                hits.dedup();
                hits.into_iter()
                    .filter_map(|net_id| self.windows.get(&net_id).map(|w| (net_id, w.health)))
                    .collect()
            }
            None => {
                let radius_sqr = radius * radius;
                self.windows
                    .values()
                    .filter(|w| !w.broken && sqr_distance(w.position, position) <= radius_sqr)
                    .map(|w| (w.net_id, w.health))
                    .collect()
            }
        };
        let mut damaged = 0;
        for (net_id, health) in near {
            if self.apply_damage_by(
                net_id,
                health,
                attacker_is_scp,
                attacker,
                schema,
                world,
                physics.as_deref_mut(),
            ) {
                damaged += 1;
            }
        }
        damaged
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template() -> Option<(Schema, ObjectTemplate)> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        if !root.join("world/identities.json").exists() {
            eprintln!("skipped: extracted data missing");
            return None;
        }
        let schema = Schema::load(&root.join("schema/schema.json")).ok()?;
        let templates =
            sl_proto::Templates::load(&schema, &root.join("world/identities.json")).ok()?;
        let found = templates
            .nested
            .values()
            .find(|t| {
                t.behaviour_index("MapGeneration.Spawnables.BreakableGlass")
                    .is_some()
            })?
            .clone();
        Some((schema, found))
    }

    fn glass_world(group: u32) -> PhysicsWorld {
        let mut names = vec![String::new(); 32];
        names[0] = "Default".into();
        names[14] = "Glass".into();
        let layers = sl_physics::Layers {
            names,
            collision_matrix: vec![u32::MAX; 32],
        };
        let cube = sl_physics::math::Affine([
            [4.0, 0.0, 0.0, 0.0],
            [0.0, 6.0, 0.0, 0.0],
            [0.0, 0.0, 0.2, 3.0],
        ]);
        PhysicsWorld::new(
            layers,
            Vec::new(),
            vec![(sl_physics::Shape::Box, cube, 14, false, group, 0)],
        )
    }

    #[test]
    fn damage_sets_is_broken_and_disables_the_collider_group() {
        let Some((schema, template)) = template() else {
            return;
        };
        let mut server = sl_net::MirrorServer::new(sl_net::ServerConfig::default());
        let mut world = sl_net::world::World::new();
        let net_id = world.spawn(
            &mut server,
            crate::objects::instantiate(&template),
            None,
            0.0,
        );
        let mut windows = BreakableWindows::default();
        assert!(windows.add_from_template(
            net_id,
            &template,
            [0.0, 0.0, 3.0],
            [0.0, 0.0, 0.0, 1.0]
        ));
        let mut physics = glass_world(net_id);
        assert!(
            physics
                .raycast([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 10.0, 1 << 14)
                .is_some()
        );
        let max_health = windows.windows[&net_id].max_health;
        assert!(max_health > 0.0);
        assert!(!windows.is_broken(net_id));
        assert!(windows.apply_damage(
            net_id,
            max_health * 0.5,
            false,
            &schema,
            &mut world,
            Some(&mut physics)
        ));
        assert!(!windows.is_broken(net_id));
        assert!(windows.apply_damage(
            net_id,
            max_health * 0.5 + 0.01,
            false,
            &schema,
            &mut world,
            Some(&mut physics)
        ));
        assert!(windows.is_broken(net_id));
        let object = world.get_mut(net_id).unwrap();
        let component = template
            .behaviour_index("MapGeneration.Spawnables.BreakableGlass")
            .unwrap();
        let index = template.behaviours[component]
            .sync_var_index("_isBroken")
            .unwrap();
        assert_eq!(
            object.components[component].state().sync_vars.get(index),
            &[1]
        );
        // The broken window no longer stops a ray.
        assert!(
            physics
                .raycast([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 10.0, 1 << 14)
                .is_none()
        );
    }

    #[test]
    fn prevent_scps_refuses_scp_attackers() {
        let Some((schema, template)) = template() else {
            return;
        };
        let mut server = sl_net::MirrorServer::new(sl_net::ServerConfig::default());
        let mut world = sl_net::world::World::new();
        let net_id = world.spawn(
            &mut server,
            crate::objects::instantiate(&template),
            None,
            0.0,
        );
        let mut windows = BreakableWindows::default();
        assert!(windows.add_from_template(net_id, &template, [0.0; 3], [0.0, 0.0, 0.0, 1.0]));
        windows.windows.get_mut(&net_id).unwrap().prevent_scps = true;
        assert!(!windows.apply_damage(net_id, 30.0, true, &schema, &mut world, None));
        assert!(!windows.is_broken(net_id));
    }

    #[test]
    fn damage_near_uses_the_glass_collider_not_the_window_pivot() {
        let Some((schema, template)) = template() else {
            return;
        };
        let mut server = sl_net::MirrorServer::new(sl_net::ServerConfig::default());
        let mut world = sl_net::world::World::new();
        let near = world.spawn(
            &mut server,
            crate::objects::instantiate(&template),
            None,
            0.0,
        );
        let far = world.spawn(
            &mut server,
            crate::objects::instantiate(&template),
            None,
            0.0,
        );
        let mut windows = BreakableWindows::default();
        // The near pane's pivot is 2 m from the sphere, but its 4 m wide collider reaches it:
        // `OverlapSphereNonAlloc` hits the collider, not the transform.
        assert!(windows.add_from_template(near, &template, [-2.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]));
        assert!(windows.add_from_template(far, &template, [5.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]));
        let mut names = vec![String::new(); 32];
        names[0] = "Default".into();
        names[14] = "Glass".into();
        let layers = sl_physics::Layers {
            names,
            collision_matrix: vec![u32::MAX; 32],
        };
        let pane = |center: [f32; 3], half: [f32; 3]| {
            sl_physics::math::Affine([
                [half[0], 0.0, 0.0, center[0]],
                [0.0, half[1], 0.0, center[1]],
                [0.0, 0.0, half[2], center[2]],
            ])
        };
        let mut physics = PhysicsWorld::new(
            layers,
            Vec::new(),
            vec![
                (
                    sl_physics::Shape::Box,
                    pane([0.0, 0.0, 0.0], [2.0, 3.0, 0.1]),
                    14,
                    false,
                    near,
                    0,
                ),
                (
                    sl_physics::Shape::Box,
                    pane([5.0, 0.0, 0.0], [1.0, 3.0, 0.1]),
                    14,
                    false,
                    far,
                    0,
                ),
            ],
        );
        assert_eq!(
            windows.damage_near(
                [0.0, 0.0, 0.0],
                0.8,
                false,
                None,
                &schema,
                &mut world,
                Some(&mut physics)
            ),
            1
        );
        assert!(windows.is_broken(near), "SCP-173 lands on the glass edge");
        assert!(
            !windows.is_broken(far),
            "the window outside the radius survives"
        );
    }
}
