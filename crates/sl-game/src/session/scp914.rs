//! Session integration for the SCP-914 control cycle and player/pickup processing.

use mirror_proto::{NetworkWriter, RemoteCall, function_hash};
use serde_json::json;
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, server::RELIABLE};
use sl_proto::ObjectTemplate;

use super::{Log, PickupSpawnState, Session};
use crate::doors::{Doors, MAX_DISTANCE};
use crate::firearms::AddReason;
use crate::geometry::{Vec3, add, rotate, sqr_distance};
use crate::objects::set_sync_var;
use crate::players::Players;
use crate::scp914::{ItemState, Processor, SpecialAction, item_type::NONE};
use sl_mapgen::pickups::{PickupSource, SpawnedPickup};

const SCRIPT: &str = "Scp914.Scp914Controller";
const RPC_PLAY_SOUND: &str = "System.Void Scp914.Scp914Controller::RpcPlaySound(System.Byte)";
const IDENTITY_ROTATION: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

impl Session {
    pub fn set_scp914_recipes(&mut self, recipes: crate::scp914::Recipes) {
        self.scp914_recipes = recipes;
    }

    pub fn add_scp914(
        &mut self,
        id: u32,
        template: &ObjectTemplate,
        root_position: [f32; 3],
        root_rotation: [f32; 4],
    ) -> Result<(), String> {
        let b = &template.behaviours[template
            .behaviour_index(SCRIPT)
            .ok_or("SCP-914 Controller component missing")?];
        let names = b
            .settings
            .get("Doors")
            .and_then(serde_json::Value::as_array)
            .ok_or("SCP-914 Doors missing; regenerate identities.json")?;
        let doors = names
            .iter()
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| "invalid SCP-914 door name".to_owned())
                    .and_then(|name| {
                        self.facility
                            .find_named_near(name, root_position)
                            .ok_or_else(|| format!("SCP-914 door {name} not found in facility"))
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let doors_open = true;
        self.scp914 = Some(crate::scp914::Instance::from_template(
            id,
            template,
            root_position,
            root_rotation,
            doors,
            doors_open,
        )?);
        Ok(())
    }

    pub fn scp914_handles(&self, id: u32) -> bool {
        self.scp914.as_ref().is_some_and(|s| s.net_id == id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn interact_scp914(
        &mut self,
        conn: ConnectionId,
        id: u32,
        collider: u8,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        if !self.can_interact(conn) || !self.scp914_handles(id) {
            return false;
        }
        let Some(state) = self.roles.get(&conn) else {
            return false;
        };
        let Some(station) = self.scp914.as_mut() else {
            return false;
        };
        let Some(target) = station.template.colliders.iter().find(|c| {
            c.collider_id == collider && c.target.as_ref().is_some_and(|t| t.script == SCRIPT)
        }) else {
            return false;
        };
        let point = add(
            self.facility
                .objects
                .get(&id)
                .map_or([0.0; 3], |o| o.position),
            rotate(
                self.facility
                    .objects
                    .get(&id)
                    .map_or([0.0, 0.0, 0.0, 1.0], |o| o.rotation),
                target.point,
            ),
        );
        if !state.position.iter().all(|v| v.is_finite())
            || sqr_distance(state.position, point) > MAX_DISTANCE.powi(2)
        {
            return false;
        }
        let event = station.controller.interact(collider, None);
        let Some(event) = event else { return true };
        match event {
            crate::scp914::Event::KnobChanged { current, .. } => {
                if let Some(object) = world.get_mut(id) {
                    let _ = set_sync_var(
                        &self.schema,
                        &station.template,
                        object,
                        SCRIPT,
                        "_knobSetting",
                        json!(current),
                    );
                }
                self.scp914_sound(0, world, server, now);
            }
            crate::scp914::Event::BeginCycle => self.scp914_sound(1, world, server, now),
            _ => {}
        }
        let _ = players;
        true
    }

    pub fn update_scp914(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        doors: &mut Doors,
        now: f64,
        dt: f64,
    ) -> Vec<Log> {
        let Some(station) = self.scp914.as_mut() else {
            return Vec::new();
        };
        let events = station.controller.update(dt);
        let snapshot = station.clone();
        let _ = station;
        let mut logs = Vec::new();
        for event in events {
            match event {
                crate::scp914::Event::CloseDoors => {
                    for id in &snapshot.doors {
                        doors.set_open(world, *id, false);
                    }
                    if let Some(s) = self.scp914.as_mut() {
                        s.controller.set_doors_open(false);
                    }
                }
                crate::scp914::Event::OpenDoors => {
                    for id in &snapshot.doors {
                        doors.set_open(world, *id, true);
                    }
                    if let Some(s) = self.scp914.as_mut() {
                        s.controller.set_doors_open(true);
                    }
                }
                crate::scp914::Event::UpgradeContents { setting, mode } => {
                    self.scp914_upgrade_players(
                        players, world, server, now, setting, mode, &snapshot,
                    );
                    logs.extend(
                        self.scp914_upgrade_items(world, server, now, setting, mode, &snapshot),
                    );
                }
                _ => {}
            }
        }
        logs
    }

    #[allow(clippy::too_many_arguments)]
    fn scp914_upgrade_players(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        setting: u8,
        mode: u8,
        station: &crate::scp914::Instance,
    ) {
        let inventory_mode =
            mode & crate::scp914::mode::INVENTORY == crate::scp914::mode::INVENTORY;
        let held_only =
            inventory_mode && mode & crate::scp914::mode::HELD == crate::scp914::mode::HELD;
        let mut moving = Vec::new();
        for &conn in &self.order {
            let Some(role) = self.roles.get(&conn) else {
                continue;
            };
            if !role.is_alive() || !station.contains(role.position) {
                continue;
            }
            if self.physics.as_ref().is_some_and(|p| {
                p.linecast(
                    role.position,
                    station.intake_position,
                    p.layers().mask(&["Default", "Door"]),
                )
            }) {
                continue;
            }
            moving.push(conn);
        }
        for conn in moving {
            let Some(position) = self.roles.get(&conn).map(|r| r.position) else {
                continue;
            };
            let output = station.move_to_output(position);
            self.teleport(conn, output, server, now);
            if inventory_mode {
                self.scp914_upgrade_inventory(
                    conn, players, world, server, now, setting, held_only,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn scp914_upgrade_inventory(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        setting: u8,
        held_only: bool,
    ) {
        self.scp914_upgrade_inventory_with_random(
            conn,
            players,
            world,
            server,
            now,
            setting,
            held_only,
            rand::random,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn scp914_upgrade_inventory_with_random(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        setting: u8,
        held_only: bool,
        mut random: impl FnMut() -> f32,
    ) {
        let Some(inventory) = self.inventories.as_ref() else {
            return;
        };
        let held = inventory.current(conn).map(|(serial, _)| serial);
        let items = inventory.items(conn);
        let Some(position) = self.roles.get(&conn).map(|role| role.position) else {
            return;
        };
        for (serial, item_type) in items {
            if held_only && Some(serial) != held {
                continue;
            }
            let state = ItemState {
                microhid_broken: self
                    .inventories
                    .as_ref()
                    .and_then(|inv| inv.microhids.get(serial))
                    .is_some_and(|microhid| microhid.broken),
                ..ItemState::default()
            };
            let Some(action) =
                self.scp914_recipes
                    .action_with_state(item_type, setting, random(), state)
            else {
                continue;
            };
            let outputs = match action {
                // SCP-2176 Very Fine can leave the temporary pickup intact but returns no
                // result from the processor. The unspawned pickup is not restored to inventory.
                SpecialAction::Preserve if item_type == crate::inventory::item::SCP2176 => {
                    Vec::new()
                }
                SpecialAction::Preserve => continue,
                SpecialAction::Items(outputs) => outputs,
                // The inventory path first drops an unspawned temporary jar. Rough destroys
                // its model and produces no pickup to return to the inventory.
                SpecialAction::SetScp244Destroyed => Vec::new(),
                SpecialAction::PreserveAndCharge => {
                    if let Some(inv) = self.inventories.as_mut() {
                        let effects = inv.firearms.on_scp914_recharge(serial);
                        inv.push_effects(conn, serial, item_type, effects);
                    }
                    continue;
                }
                SpecialAction::SetMicroHid { broken, energy } => {
                    if let Some(inv) = self.inventories.as_mut() {
                        let effects = inv.microhids.set_scp914_state(serial, broken, energy);
                        inv.push_effects(conn, serial, item_type, effects);
                    }
                    continue;
                }
                SpecialAction::SetJailbird { coarse } => {
                    if let Some(inv) = self.inventories.as_mut() {
                        let effects = inv.jailbirds.on_scp914_upgraded(serial, coarse);
                        inv.push_effects(conn, serial, item_type, effects);
                    }
                    continue;
                }
                SpecialAction::RechargeRadio => {
                    if let Some(inv) = self.inventories.as_mut() {
                        inv.on_scp914_upgraded_radio(serial);
                    }
                    continue;
                }
                SpecialAction::ShatterProjectile => {
                    // Scp914ItemProcessor.UpgradeInventoryItem drops a temporary pickup and
                    // Scp2176ItemProcessor immediately shatters it on Rough.
                    let Some(inv) = self.inventories.as_mut() else {
                        return;
                    };
                    if inv
                        .release_item(conn, serial, players, world, server, now)
                        .is_some()
                    {
                        inv.destroy_item_state(serial);
                        self.scp914_shatter_scp2176(position, world, server, now);
                    }
                    continue;
                }
                _ => continue,
            };
            if outputs.as_slice() == [item_type] {
                self.scp914_reroll_attachments(conn, serial, item_type);
                continue;
            }
            let outputs = self.scp914_outputs(item_type, serial, &outputs);
            // `UpgradeInventoryItem` removes the held item (`OnHolstered`); stop a transmitting
            // headset before its refresh, as on a drop.
            self.holster_scp1576(conn, serial, players, world, server, now);
            let Some(inv) = self.inventories.as_mut() else {
                return;
            };
            if inv
                .release_item(conn, serial, players, world, server, now)
                .is_none()
            {
                continue;
            }
            inv.destroy_item_state(serial);
            for (target, ammo) in outputs {
                self.scp914_deliver_result(
                    conn, target, ammo, position, players, world, server, now,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn scp914_deliver_result(
        &mut self,
        conn: ConnectionId,
        target: i32,
        mut ammo: Option<u16>,
        position: [f32; 3],
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(inv) = self.inventories.as_mut() else {
            return;
        };
        if inv.is_ammo(target) {
            let amount = ammo.unwrap_or_else(|| inv.ammo_drop_amount(target));
            let remaining =
                amount - inv.collect_ammo(conn, target, amount, players, world, server, now);
            if remaining == 0 {
                return;
            }
            ammo = Some(remaining);
        } else if inv.can_collect(conn, target) {
            let serial = inv.next_serial();
            inv.initialize_pickup(serial, target, AddReason::Scp914);
            if inv.collect_scp914_result(conn, serial, target, players, world, server, now) {
                return;
            }
            inv.destroy_item_state(serial);
        }
        if let Err(error) = self.scp914_spawn_result(
            target,
            ammo,
            position,
            IDENTITY_ROTATION,
            world,
            server,
            now,
        ) {
            eprintln!("Could not place SCP-914 inventory result {target}: {error}");
        }
    }

    fn scp914_upgrade_items(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        setting: u8,
        mode: u8,
        station: &crate::scp914::Instance,
    ) -> Vec<Log> {
        if mode & crate::scp914::mode::DROPPED != crate::scp914::mode::DROPPED {
            return Vec::new();
        }
        let dynamics = self
            .physics
            .as_mut()
            .and_then(sl_physics::PhysicsWorld::dynamics_mut);
        if let Some(dynamics) = dynamics {
            self.searches.sync_bodies(dynamics, world, &self.waypoints);
        }
        let dynamics = self
            .physics
            .as_ref()
            .and_then(sl_physics::PhysicsWorld::dynamics);
        let half_extents = station.intake_half_extents();
        let ids: Vec<u32> = self
            .searches
            .pickup_ids()
            .filter(|&id| {
                if self.searches.pickup_locked(id) {
                    return false;
                }
                let Some(object) = world.get(id) else {
                    return false;
                };
                dynamics
                    .and_then(|d| d.item_intersects_box(id, station.intake_position, half_extents))
                    .unwrap_or_else(|| station.contains(object.position))
            })
            .collect();
        for id in ids {
            self.scp914_process_pickup(world, server, now, id, setting, station);
        }
        Vec::new()
    }

    #[allow(clippy::too_many_arguments)]
    fn scp914_process_pickup(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        id: u32,
        setting: u8,
        station: &crate::scp914::Instance,
    ) {
        let Some(item_type) = self.searches.pickup_item(id) else {
            return;
        };
        let Some(serial) = self.searches.pickup_serial(id) else {
            return;
        };
        if self.searches.pickup_locked(id) {
            return;
        }
        let Some(object) = world.get(id) else {
            return;
        };
        let position = object.position;
        let rotation = object.rotation;
        if self.scp914_recipes.processor(item_type).is_none() {
            return;
        }
        let state = crate::scp914::ItemState {
            microhid_broken: self
                .inventories
                .as_ref()
                .and_then(|inv| inv.microhids.get(serial))
                .is_some_and(|inst| inst.broken),
            scp244_model_destroyed: self
                .searches
                .scp244_state(id)
                .is_some_and(crate::scp244::State::model_destroyed),
            scp244_active: self.searches.scp244_state(id) == Some(crate::scp244::State::Active),
        };
        let random = rand::random::<f32>();
        let action = self
            .scp914_recipes
            .action_with_state(item_type, setting, random, state);
        let output_pos = station.move_to_output(position);
        match action {
            Some(crate::scp914::SpecialAction::Preserve) => {}
            Some(crate::scp914::SpecialAction::PreserveAndCharge) => {
                if let Some(inv) = self.inventories.as_mut() {
                    let effects = inv.firearms.on_scp914_recharge(serial);
                    inv.push_effects(sl_net::world::HOST_CONNECTION, serial, item_type, effects);
                }
                self.scp914_move_pickup(id, output_pos, rotation, world);
            }
            Some(crate::scp914::SpecialAction::SetMicroHid { broken, energy }) => {
                if let Some(inv) = self.inventories.as_mut() {
                    let effects = inv.microhids.set_scp914_state(serial, broken, energy);
                    inv.push_effects(sl_net::world::HOST_CONNECTION, serial, item_type, effects);
                }
                self.scp914_move_pickup(id, output_pos, rotation, world);
            }
            Some(crate::scp914::SpecialAction::SetJailbird { coarse }) => {
                if let Some(inv) = self.inventories.as_mut() {
                    let effects = inv.jailbirds.on_scp914_upgraded(serial, coarse);
                    inv.push_effects(sl_net::world::HOST_CONNECTION, serial, item_type, effects);
                }
                // The pickup's Wear SyncVar follows the new usage.
                if let Some(inv) = self.inventories.as_ref()
                    && let Some(object) = world.get_mut(id)
                    && let Some(template) = self.searches.template(item_type).map(|e| e.0.clone())
                {
                    let _ = crate::objects::set_sync_var(
                        &self.schema,
                        &template,
                        object,
                        "InventorySystem.Items.Jailbird.JailbirdPickup",
                        "Wear",
                        serde_json::json!(inv.jailbirds.pickup_wear(serial)),
                    );
                }
                self.scp914_move_pickup(id, output_pos, rotation, world);
            }
            Some(crate::scp914::SpecialAction::RechargeRadio) => {
                if let Some(inv) = self.inventories.as_mut() {
                    inv.on_scp914_upgraded_radio(serial);
                }
                // `RadioPickup.ServerOnUpgraded` does not send a status message and does not
                // change the networked SavedEnabled/SavedRange; only the server-side battery is
                // refilled, then the same pickup is moved to the output.
                self.scp914_move_pickup(id, output_pos, rotation, world);
            }
            Some(crate::scp914::SpecialAction::ShatterProjectile) => {
                self.scp914_shatter_scp2176(position, world, server, now);
                self.scp914_destroy_pickup(id, serial, world, server, now);
            }
            Some(crate::scp914::SpecialAction::SetScp244Destroyed) => {
                if self.searches.scp244_state(id).is_some() {
                    self.searches
                        .hide_jar(id, crate::scp244::State::Destroyed, world);
                } else {
                    self.scp914_destroy_pickup(id, serial, world, server, now);
                }
            }
            Some(crate::scp914::SpecialAction::SetScp244PickedUp) => {
                let outputs = self
                    .scp914_recipes
                    .upgrade(item_type, setting, random)
                    .map(|r| r.item_types)
                    .unwrap_or_default();
                self.scp914_handle_item_outputs(
                    world, server, now, item_type, serial, id, rotation, output_pos, &outputs, true,
                );
            }
            Some(crate::scp914::SpecialAction::Items(outputs)) => {
                if matches!(
                    self.scp914_recipes.processor(item_type),
                    Some(Processor::Ammo { .. })
                ) {
                    if let [target] = outputs.as_slice() {
                        self.scp914_exchange_pickup(
                            world, server, now, item_type, *target, serial, id, rotation,
                            output_pos,
                        );
                    }
                } else {
                    self.scp914_handle_item_outputs(
                        world, server, now, item_type, serial, id, rotation, output_pos, &outputs,
                        false,
                    );
                }
            }
            Some(crate::scp914::SpecialAction::Unsupported(_)) => {}
            None => {}
        }
    }

    fn scp914_shatter_scp2176(
        &mut self,
        position: Vec3,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let cfg = crate::grenades::scp2176::Config {
            lockdown_duration: 13.0,
        };
        self.shatter_scp2176(&cfg, position, world, server, now);
    }

    fn scp914_reroll_attachments(
        &mut self,
        owner: ConnectionId,
        serial: u16,
        item_type: i32,
    ) -> Option<u32> {
        if !matches!(
            self.scp914_recipes.processor(item_type),
            Some(Processor::Firearm(_))
        ) {
            return None;
        }
        let inv = self.inventories.as_mut()?;
        let (code, effect) = inv.firearms.scp914_reroll(serial)?;
        inv.push_effects(owner, serial, item_type, vec![effect]);
        Some(code)
    }

    /// The native firearm processor converts stored rounds separately from its item outputs.
    fn scp914_outputs(
        &self,
        item_type: i32,
        serial: u16,
        outputs: &[i32],
    ) -> Vec<(i32, Option<u16>)> {
        let mut results = Vec::new();
        let firearm_ammo = self
            .inventories
            .as_ref()
            .filter(|_| {
                matches!(
                    self.scp914_recipes.processor(item_type),
                    Some(Processor::Firearm(_))
                )
            })
            .and_then(|inv| {
                let (ammo, count) = inv.firearms.scp914_ammo(serial)?;
                (count > 0 && inv.is_ammo(ammo)).then_some((inv, ammo, count))
            });
        for &target in outputs {
            if target == NONE || target == item_type {
                continue;
            }
            if let Some((inv, ammo, count)) = firearm_ammo {
                let target_ammo = inv
                    .firearms
                    .templates
                    .get(target)
                    .map(|template| template.ammo_type);
                let (exchanged, change) = target_ammo.filter(|&ammo| inv.is_ammo(ammo)).map_or(
                    (0, count),
                    |target_ammo| {
                        Self::exchange_ammo(
                            count,
                            inv.ammo_unit_price(ammo),
                            inv.ammo_unit_price(target_ammo),
                        )
                    },
                );
                if change > 0 {
                    results.push((ammo, Some(change)));
                }
                if let Some(target_ammo) = target_ammo.filter(|_| exchanged > 0) {
                    results.push((target_ammo, Some(exchanged)));
                }
            }
            results.push((target, None));
        }
        results
    }

    #[allow(clippy::too_many_arguments)]
    fn scp914_handle_item_outputs(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        item_type: i32,
        serial: u16,
        id: u32,
        rotation: [f32; 4],
        output_pos: [f32; 3],
        outputs: &[i32],
        hide_active_jar: bool,
    ) {
        let preserve_rotation = matches!(
            self.scp914_recipes.processor(item_type),
            Some(Processor::Firearm(_) | Processor::Scp1344(_) | Processor::Scp2176(_))
        );
        let mut spawned = Vec::new();
        for (target, ammo) in self.scp914_outputs(item_type, serial, outputs) {
            let result_rotation = if preserve_rotation && ammo.is_none() {
                rotation
            } else {
                IDENTITY_ROTATION
            };
            match self.scp914_spawn_result(
                target,
                ammo,
                output_pos,
                result_rotation,
                world,
                server,
                now,
            ) {
                Ok(new_id) => spawned.push(new_id),
                Err(error) => {
                    for new_id in spawned {
                        if let Some(new_serial) = self.searches.pickup_serial(new_id) {
                            self.scp914_destroy_pickup(new_id, new_serial, world, server, now);
                        }
                    }
                    eprintln!("Could not place SCP-914 pickup result {target}: {error}");
                    return;
                }
            }
        }
        if hide_active_jar {
            self.searches
                .hide_jar(id, crate::scp244::State::PickedUp, world);
            return;
        }
        if outputs.contains(&item_type) && !outputs.contains(&NONE) {
            self.scp914_move_pickup(id, output_pos, rotation, world);
            if let Some(code) =
                self.scp914_reroll_attachments(sl_net::world::HOST_CONNECTION, serial, item_type)
            {
                self.searches.update_attachment_body(
                    id,
                    code,
                    world,
                    self.physics
                        .as_mut()
                        .and_then(sl_physics::PhysicsWorld::dynamics_mut),
                );
            }
        } else {
            self.scp914_destroy_pickup(id, serial, world, server, now);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn scp914_spawn_result(
        &mut self,
        item_type: i32,
        ammo: Option<u16>,
        position: [f32; 3],
        rotation: [f32; 4],
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<u32, String> {
        self.place_pickup_with_state(
            &SpawnedPickup {
                item_type,
                position,
                rotation,
                weight: self.searches.template(item_type).and_then(|entry| entry.1),
                locked: false,
                source: PickupSource::Spawnpoint("914".into()),
                deferred: None,
            },
            PickupSpawnState::Scp914(ammo),
            world,
            server,
            now,
        )
    }

    fn scp914_move_pickup(
        &mut self,
        id: u32,
        position: [f32; 3],
        rotation: [f32; 4],
        world: &mut World,
    ) {
        if let Some(object) = world.get_mut(id) {
            object.position = position;
        }
        if let Some(dynamics) = self
            .physics
            .as_mut()
            .and_then(sl_physics::PhysicsWorld::dynamics_mut)
        {
            dynamics.teleport(id, position, rotation);
        }
    }

    fn scp914_destroy_pickup(
        &mut self,
        id: u32,
        serial: u16,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        self.searches.remove_tracked(id);
        if let Some(inv) = self.inventories.as_mut() {
            inv.destroy_item_state(serial);
        }
        world.destroy(server, id, now);
    }

    #[allow(clippy::too_many_arguments)]
    fn scp914_exchange_pickup(
        &mut self,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        item_type: i32,
        target: i32,
        serial: u16,
        id: u32,
        rotation: [f32; 4],
        output_pos: [f32; 3],
    ) {
        let Some(inv) = self.inventories.as_ref() else {
            return;
        };
        let Some(saved_ammo) = self.searches.saved_ammo(world, id) else {
            return;
        };
        let (exchanged, change) = if inv.is_ammo(target) {
            Self::exchange_ammo(
                saved_ammo,
                inv.ammo_unit_price(item_type),
                inv.ammo_unit_price(target),
            )
        } else {
            (0, saved_ammo)
        };
        if exchanged > 0
            && let Err(error) = self.scp914_spawn_result(
                target,
                Some(exchanged),
                output_pos,
                IDENTITY_ROTATION,
                world,
                server,
                now,
            )
        {
            eprintln!("Could not place SCP-914 ammo result {target}: {error}");
            return;
        }
        if change == 0 {
            self.scp914_destroy_pickup(id, serial, world, server, now);
        } else {
            self.searches.set_saved_ammo(world, id, change);
            self.scp914_move_pickup(id, output_pos, rotation, world);
        }
    }

    /// `AmmoItemProcessor.ExchangeAmmo` pays for whole rounds and leaves the rest of the source.
    fn exchange_ammo(amount: u16, src_price: i32, tgt_price: i32) -> (u16, u16) {
        if src_price <= 0 || tgt_price <= 0 {
            return (0, amount);
        }
        let mut change = 0u16;
        let mut value = 0i64;
        let mut exchanged = 0i64;
        for _ in 0..amount {
            value += i64::from(src_price);
            change += 1;
            if value % i64::from(tgt_price) == 0 {
                exchanged += value / i64::from(tgt_price);
                change = 0;
                value = 0;
            }
        }
        (exchanged as u16, change)
    }

    fn scp914_sound(&self, sound: u8, world: &mut World, server: &mut MirrorServer, now: f64) {
        let Some(station) = self.scp914.as_ref() else {
            return;
        };
        let mut writer = NetworkWriter::new();
        writer.write_u8(sound);
        world.send_rpc(
            server,
            RemoteCall {
                net_id: station.net_id,
                component_index: station.behaviour_index,
                function_hash: function_hash(RPC_PLAY_SOUND),
                payload: writer.into_bytes(),
            },
            true,
            RELIABLE,
            now,
        );
    }
}

#[cfg(test)]
#[path = "../../tests/scp914/session.rs"]
mod gameplay_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scp914_exchange_ammo_converts_nine_mm_to_five_fifty_six() {
        assert_eq!(Session::exchange_ammo(15, 2, 3), (10, 0));
    }
    #[test]
    fn scp914_exchange_ammo_keeps_remainder() {
        assert_eq!(Session::exchange_ammo(4, 2, 3), (2, 1));
    }
}
