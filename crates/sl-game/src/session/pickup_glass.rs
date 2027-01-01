//! CollisionDetectionPickup.ProcessCollision (stock 15.0 Dedicated): a normal
//! pickup's Info.WeightKg and the collision's relative linear speed determine
//! whether the exact BreakableGlass component it struck is damaged.

use sl_net::world::World;
use sl_physics::dynamics::MapContact;

use super::Session;
use crate::geometry::dot;
use crate::inventory::item;
use crate::roles::{role, role_name, team, team_of};

/// SCP-2176 calls the base collision handler only above its own activation
/// threshold. Other ordinary CollisionDetectionPickup subclasses use the base
/// gate; activated special projectiles have their separate simulation.
fn impact_damage(item_type: i32, weight_kg: f32, speed_squared: f32) -> Option<f32> {
    if !weight_kg.is_finite()
        || weight_kg <= 0.0
        || !speed_squared.is_finite()
        || speed_squared < 0.0
        || (item_type == item::SCP2176 && speed_squared < 42.25)
    {
        return None;
    }
    let energy = weight_kg * speed_squared / 2.0;
    (energy.is_finite() && energy > 15.0).then_some(energy * 0.4)
}

/// The collision-world mapping groups Glass-layer window colliders by their
/// exact network object id. The placement owner instead identifies a room.
/// Never damage a neighbour via a guessed ray, point or radius around the contact.
fn contacted_window(contact: MapContact, glass_layer: u8) -> Option<u32> {
    (contact.layer == glass_layer && contact.group != 0).then_some(contact.group)
}

/// The exported component path is relative to its prefab identity; the
/// collision path includes the room. Unity's TryGetComponent is on the SAME
/// GameObject, not a component on a parent or sibling of that collider.
pub(super) fn same_component_object(collider_path: &str, component_path: &str) -> bool {
    !component_path.is_empty()
        && (collider_path == component_path
            || collider_path
                .strip_suffix(component_path)
                .is_some_and(|prefix| prefix.ends_with('/')))
}

/// PreviousOwner.Role is a captured Footprint, not the current role. Protected
/// windows refuse SCP-team roles or roles without an existing template; an
/// unowned pickup has no valid previous human owner.
fn protected_window_refuses(previous_role: Option<i8>) -> bool {
    previous_role.is_none_or(|role_id| {
        role_id == role::NONE || role_name(role_id) == "?" || team_of(role_id) == team::SCPS
    })
}

impl Session {
    pub(super) fn publish_pickup_glass_damage(&mut self, world: &mut World) {
        let Some(glass_layer) = self
            .physics
            .as_ref()
            .and_then(|physics| physics.layers().index("Glass"))
        else {
            return;
        };
        for index in 0..self.runtime.physics_events.pickup_contacts.len() {
            let event = self.runtime.physics_events.pickup_contacts[index];
            let contact = event.contact;
            let Some(net_id) = contact
                .other_map
                .and_then(|map| contacted_window(map, glass_layer))
            else {
                continue;
            };
            let Some(window) = self.windows.windows.get(&net_id) else {
                continue;
            };
            if window.broken {
                continue;
            }
            let Some(component) = window.template.behaviours.get(window.component) else {
                continue;
            };
            let Some(map_contact) = contact.other_map else {
                continue;
            };
            let Some(collider_path) = self
                .physics
                .as_ref()
                .and_then(|physics| physics.map_contact_path(&map_contact))
            else {
                continue;
            };
            if !same_component_object(collider_path, &component.path) {
                continue;
            }
            // The extractor's collision_sounds presence (even for an empty list)
            // identifies the CollisionDetectionPickup base class. Armor/ammo
            // pickup classes do not execute this handler.
            let speed_squared = dot(
                contact.linear_relative_velocity,
                contact.linear_relative_velocity,
            );
            if self
                .inventories
                .as_ref()
                .and_then(|inventory| inventory.pickup_sound_range(event.item_type, speed_squared))
                .is_none()
            {
                continue;
            }
            let Some(weight) = self.searches.tracked_pickup_weight(contact.net_id) else {
                continue;
            };
            let Some(amount) = impact_damage(event.item_type, weight, speed_squared) else {
                continue;
            };
            let previous_role = self
                .searches
                .previous_owner(contact.net_id)
                .map(|(_, owner)| owner.role);
            if window.prevent_scps && protected_window_refuses(previous_role) {
                continue;
            }
            // Vanilla passes a null damage handler: no attacker credit, no
            // replacement of LastAttacker and no attacker damage hooks.
            self.windows.apply_damage(
                net_id,
                amount,
                false,
                &self.schema,
                world,
                self.physics.as_mut(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_pickup_energy_damage_boundary_and_override() {
        // Game fixture values, not a physical approximation of the item solver mass.
        assert_eq!(impact_damage(item::MEDKIT, 2.0, 15.0), None);
        assert_eq!(impact_damage(item::MEDKIT, 2.0, 20.0), Some(8.0));
        assert_eq!(impact_damage(item::MEDKIT, 1.0, 20.0), None);
        assert_eq!(impact_damage(item::GUN_COM15, 2.0, 20.0), Some(8.0));
        assert_eq!(impact_damage(item::SCP2176, 2.0, 20.0), None);
        assert_eq!(impact_damage(item::SCP2176, 2.0, 50.0), Some(20.0));
        assert_eq!(impact_damage(item::MEDKIT, f32::NAN, 50.0), None);
    }

    #[test]
    fn exact_window_group_and_previous_role_gate() {
        let identity = MapContact {
            group: 17,
            owner: 17,
            layer: 14,
            body: None,
            instance: 1,
            keycard_reader: None,
        };
        assert_eq!(contacted_window(identity, 14), Some(17));
        // A room collider has owner=room ordinal but group=window net id.
        assert_eq!(
            contacted_window(
                MapContact {
                    owner: 18,
                    ..identity
                },
                14
            ),
            Some(17)
        );
        assert_eq!(
            contacted_window(
                MapContact {
                    layer: 2,
                    ..identity
                },
                14
            ),
            None
        );
        assert_eq!(
            contacted_window(
                MapContact {
                    group: 0,
                    owner: 0,
                    ..identity
                },
                14
            ),
            None
        );
        assert!(same_component_object("Room/Glass", "Glass"));
        assert!(same_component_object(
            "Room/All/Props/Glass",
            "All/Props/Glass"
        ));
        assert!(!same_component_object("Room/Glass/Child", "Glass"));
        assert!(!same_component_object("Room/ArmoredGlass", "Glass"));
        assert!(protected_window_refuses(None));
        assert!(protected_window_refuses(Some(role::SCP_079)));
        assert!(protected_window_refuses(Some(role::ZOMBIE_FLAMINGO)));
        assert!(protected_window_refuses(Some(role::NONE)));
        assert!(!protected_window_refuses(Some(role::SCIENTIST)));
    }
    #[test]
    #[ignore = "requires exact PB2 schema, identity, item and collider data via SLRUSTED_TEST_DATA"]
    fn pb2_medkit_contact_uses_window_group_not_room_owner_and_rejects_child_path() {
        use std::{path::PathBuf, sync::Arc};

        use rand::rngs::mock::StepRng;
        use sl_mapgen::pickups::{PickupSource, SpawnedPickup};
        use sl_net::MirrorServer;
        use sl_physics::{
            data::{ColliderFile, ShapeData, WorldBuilder},
            dynamics::Motion,
        };
        use sl_proto::{Schema, Templates};

        use crate::{
            inventory::{Inventories, ItemData},
            objects::instantiate,
            session::SessionConfig,
            spawnpoints::RoleSpawnpoints,
            waypoints::Waypoints,
        };

        let root =
            PathBuf::from(std::env::var_os("SLRUSTED_TEST_DATA").expect("exact PB2 data required"));
        let schema = Arc::new(Schema::load(&root.join("schema/schema.json")).unwrap());
        let templates = Templates::load(&schema, &root.join("world/identities.json")).unwrap();
        let data = ColliderFile::load(&root.join("world/colliders.json")).unwrap();
        let items = std::fs::read_to_string(root.join("world/items.json")).unwrap();
        let glass_layer = data.layers.iter().position(|name| name == "Glass").unwrap() as u8;
        let medkit_template = templates.prefabs.get(&2808038258).unwrap();
        let position = [0.0, 1.5, 0.0];
        let rotation = [0.0, 0.0, 0.0, 1.0];
        const ROOM_OWNER: u32 = 77;
        const FIXTURE_KEY: &str = "reference:exact-glass-binding";

        // Exact PB2 identities from the two reported locations, GR18/LCZ_372
        // and Surface. Their authored health differs.
        for (room_key, source_key, expected_health) in [
            (
                "room:sharedassets2.assets:398275",
                "sharedassets2.assets:400827",
                10.0,
            ),
            (
                "room:sharedassets2.assets:391249",
                "sharedassets2.assets:411269",
                20.0,
            ),
        ] {
            let window_template = templates.nested_by_source.get(source_key).unwrap();
            let component = window_template
                .behaviour_index("MapGeneration.Spawnables.BreakableGlass")
                .unwrap();
            let component_path = &window_template.behaviours[component].path;
            let broken_index = window_template.behaviours[component]
                .sync_var_index("_isBroken")
                .unwrap();
            let mut authored_glass = data.prefabs[room_key]
                .iter()
                .find(|c| {
                    c.identity_source.as_deref() == Some(source_key) && c.layer == glass_layer
                })
                .expect("exact PB2 pane collider identity")
                .clone();
            assert!(same_component_object(&authored_glass.path, component_path));
            // Retain exact source identity, path, layer and material. Place this
            // pane in an isolated standard box fixture, not a live facility room.
            authored_glass.matrix = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
            authored_glass.shape = ShapeData::Box {
                center: [0.0; 3],
                size: [4.0, 4.0, 0.2],
            };
            for matching_path in [true, false] {
                let mut session = Session::new(
                    SessionConfig::default(),
                    schema.clone(),
                    RoleSpawnpoints::new(&[], &Default::default(), &mut StepRng::new(0, 0)),
                    Waypoints::from_net_ids(vec![(1, [0.0; 3])]),
                    None,
                    20,
                );
                session.set_inventories(Inventories::new(ItemData::parse(&items).unwrap()));
                session.add_pickup_template(item::MEDKIT, medkit_template.clone(), Some(0.7));
                let mut world = World::new();
                let mut server = MirrorServer::new(sl_net::ServerConfig::default());
                let mut object = instantiate(window_template);
                object.position = position;
                object.rotation = rotation;
                let window = world.spawn(&mut server, object, None, 0.0);
                assert_ne!(window, ROOM_OWNER);
                assert!(session.windows.add_from_template(
                    window,
                    window_template,
                    position,
                    rotation
                ));
                let max_health = session.windows.windows[&window].health;
                assert_eq!(max_health, expected_health);

                let mut fixture_data = data.clone();
                let mut glass = authored_glass.clone();
                if !matching_path {
                    glass.path.push_str("/NonWindowChild");
                }
                fixture_data.prefabs.insert(FIXTURE_KEY.into(), vec![glass]);
                let mut builder = WorldBuilder::new(&fixture_data);
                assert!(
                    builder
                        .add_prefab(FIXTURE_KEY, position, rotation, ROOM_OWNER, |_| window)
                        .unwrap()
                );
                let physics = builder.build_with_dynamics().unwrap();
                session.set_physics(physics, &world);
                let mut now = 0.0;

                for _ in 0..if matching_path { 4 } else { 1 } {
                    let before = session.windows.windows[&window].health;
                    let start = [0.0, 1.5, -0.8];
                    let pickup = session
                        .place_pickup(
                            &SpawnedPickup {
                                item_type: item::MEDKIT,
                                position: start,
                                rotation,
                                weight: Some(0.7),
                                locked: false,
                                source: PickupSource::Spawnpoint("medkit fixture".into()),
                                deferred: None,
                            },
                            &mut world,
                            &mut server,
                            now,
                        )
                        .unwrap();
                    let mut motion = Motion::at(start, rotation);
                    // Ordinary resting-player medkit throw, with authored zero torque.
                    motion.velocity = [0.0, 0.0, 7.25];
                    session.searches.set_initial_motion(pickup, motion);
                    let mut saw_contact = false;
                    for _ in 1..=30 {
                        now += 0.02;
                        session.runtime.physics_events.clear();
                        session.update_pickup_dynamics(&mut world, &mut server, now, 0.02);
                        if let Some(event) = session
                            .runtime
                            .physics_events
                            .pickup_contacts
                            .iter()
                            .find(|e| {
                                e.contact.net_id == pickup
                                    && e.contact.other_map.is_some_and(|c| c.group == window)
                            })
                        {
                            let contact = event.contact.other_map.unwrap();
                            assert_eq!(contact.owner, ROOM_OWNER);
                            assert_eq!(contact.layer, glass_layer);
                            let speed_squared = dot(
                                event.contact.linear_relative_velocity,
                                event.contact.linear_relative_velocity,
                            );
                            assert!(impact_damage(item::MEDKIT, 0.7, speed_squared).is_some());
                            saw_contact = true;
                            break;
                        }
                    }
                    assert!(
                        saw_contact,
                        "{source_key}: medkit must produce an actual window collision event"
                    );
                    let health = session.windows.windows[&window].health;
                    if matching_path {
                        assert!(
                            health < before,
                            "{source_key}: exact pane must receive pickup damage"
                        );
                    } else {
                        assert_eq!(
                            health, max_health,
                            "{source_key}: child collider must not damage parent window"
                        );
                    }
                    // Ordinary owner-side cleanup between independent fixture throws:
                    // a previously thrown item must not intercept the next one.
                    assert!(session.plugin_destroy_pickup(pickup, &mut world, &mut server, now));
                    if session.windows.is_broken(window) {
                        break;
                    }
                }
                assert_eq!(session.windows.is_broken(window), matching_path);
                let object = world.get(window).unwrap();
                assert_eq!(
                    object.components[component]
                        .state()
                        .sync_vars
                        .get(broken_index),
                    &[u8::from(matching_path)]
                );
                assert_eq!(
                    session
                        .physics()
                        .unwrap()
                        .raycast([0.0, 1.5, -1.0], [0.0, 0.0, 1.0], 2.0, 1 << glass_layer)
                        .is_none(),
                    matching_path,
                    "{source_key}: the same pane group must be disabled only when broken"
                );
            }
        }
    }
}
