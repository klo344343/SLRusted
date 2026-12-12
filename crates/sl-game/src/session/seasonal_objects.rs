//! `Session` integration for the holiday NetworkBehaviours: the `HolidaySpawner` roll at round
//! setup spawns the SCP-956 pinata and the SCP-559 cake; every frame the pinata's AI and the
//! cake's appear/hide cycle run, and a cake interaction takes a slice.
//!
//! None of this exists in a stock 14.2.9 round (`ActiveHoliday = None`); the server owner opts
//! in with `gameplay.active_holiday`.

use std::collections::HashMap;

use rand::Rng;
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, server::RELIABLE};
use sl_proto::{ObjectTemplate, Templates};

use super::{Log, Session};
use crate::damage::Outcome;
use crate::effects::Effect as Status;
use crate::geometry::{Vec3, add, length, multiply, normalized, rotate, scale, sqr_distance, sub};
use crate::inventory::item;
use crate::players::Players;
use crate::roles::{is_human, role};
use crate::scp559::{self, Cake, CakeParams, CakeSpot};
use crate::scp956::{self, Pinata, PinataParams, TargetView};
use crate::scp2536;
use crate::seasonal::{self, SeasonalData};

/// A `Scp559Spawnpoint` placed in the generated map.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PlacedCakeSpot {
    pub room: usize,
    pub spot: CakeSpot,
}

/// The seasonal objects' runtime state.
#[derive(Default)]
pub(crate) struct SeasonalObjects {
    pub pinata: Option<Pinata>,
    pub cake: Option<Cake>,
    /// The SCP-2536 tree and its gift state.
    pub tree: Option<crate::scp2536::Tree>,
    pub gifts: crate::scp2536::Gifts,
    /// Every placed `Scp2536Spawnpoint`.
    pub tree_spots: Vec<crate::scp2536::TreeSpot>,
    /// Every placed `Scp559Spawnpoint` with the room it belongs to.
    pub cake_spots: Vec<PlacedCakeSpot>,
    pub params: Option<PinataParams>,
    pub cake_params: Option<CakeParams>,
    /// `Scp2536Controller._minDistanceSqr` / `_maxDistanceSqr`.
    pub tree_min_distance_sqr: f32,
    pub tree_max_distance_sqr: f32,
    /// The spawnable chances persist across rounds (`HolidaySpawnable.CurrentSpawnChance`).
    pub chances: HashMap<String, f32>,
}

/// A breakable door of the map, as `Scp956Pinata.TryGetSpawnPos` walks them: the
/// `DoorVariant` pose (position, forward, right) and its zone.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PinataDoor {
    pub position: Vec3,
    pub forward: Vec3,
    pub right: Vec3,
    pub zone: i32,
}

impl Session {
    /// The extracted `data/world/seasonal.json` (spawnables and room spawnpoints).
    pub fn set_seasonal_data(&mut self, data: SeasonalData) {
        self.seasonal = data;
    }

    pub fn seasonal(&self) -> &SeasonalData {
        &self.seasonal
    }

    /// `HolidaySpawner.Start`: rolls the spawnables for the active holiday and spawns their
    /// objects. Returns the objects spawned, for the startup log.
    pub fn spawn_holiday_objects(
        &mut self,
        seed: i32,
        templates: &Templates,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<String> {
        let active = self.config.active_holiday;
        if active == seasonal::holiday::NONE {
            return Vec::new();
        }
        let decisions = seasonal::roll_spawnables(
            &self.seasonal,
            active,
            seed,
            &mut self.seasonal_objects.chances,
        );
        let mut spawned = Vec::new();
        for decision in decisions {
            for object in decision.objects {
                let Some(template) = seasonal_template(&object, templates) else {
                    continue;
                };
                let result = if template.behaviour_index(scp956::SCRIPT).is_some() {
                    self.spawn_pinata(&template, world, server, now)
                } else if template.behaviour_index(scp559::SCRIPT).is_some() {
                    self.spawn_cake(&template, world, server, now)
                } else if template.behaviour_index(scp2536::CONTROLLER).is_some() {
                    self.spawn_tree(&template, world, server, now)
                } else {
                    Err("no seasonal behaviour".to_owned())
                };
                match result {
                    Ok(()) => spawned.push(object),
                    Err(error) => eprintln!("holiday object {object}: {error}"),
                }
            }
        }
        spawned
    }

    fn spawn_pinata(
        &mut self,
        template: &ObjectTemplate,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<(), String> {
        let params = PinataParams::from_template(template)
            .ok_or("Scp956Pinata settings missing; regenerate identities.json")?;
        let pinata = Pinata::spawn(template, world, server, now).ok_or("pinata spawn failed")?;
        self.seasonal_objects.params = Some(params);
        self.seasonal_objects.pinata = Some(pinata);
        Ok(())
    }

    fn spawn_cake(
        &mut self,
        template: &ObjectTemplate,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<(), String> {
        let params = CakeParams::from_template(template)
            .ok_or("Scp559Cake settings missing; regenerate identities.json")?;
        let cake = Cake::spawn(template, world, server, now).ok_or("cake spawn failed")?;
        self.seasonal_objects.cake_params = Some(params);
        self.seasonal_objects.cake = Some(cake);
        Ok(())
    }

    fn spawn_tree(
        &mut self,
        template: &ObjectTemplate,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Result<(), String> {
        let tree = crate::scp2536::Tree::spawn(template, world, server, now)
            .ok_or("Scp2536Controller components missing; regenerate identities.json")?;
        let settings = |key: &str, default: f32| {
            template
                .behaviours
                .iter()
                .find(|b| b.script == crate::scp2536::CONTROLLER)
                .and_then(|b| b.settings.get(key))
                .and_then(|v| v.as_f64())
                .map_or(default, |v| v as f32)
        };
        self.seasonal_objects.tree_min_distance_sqr = settings("_minDistanceSqr", 2.0);
        self.seasonal_objects.tree_max_distance_sqr = settings("_maxDistanceSqr", 300.0);
        self.seasonal_objects.gifts = crate::scp2536::Gifts {
            tape_chances: 30.0,
            ..crate::scp2536::Gifts::default()
        };
        self.seasonal_objects.tree = Some(tree);
        Ok(())
    }

    /// Places the `Scp559Spawnpoint`s of the holiday room variants once the map exists.
    pub fn place_cake_spawnpoints(&mut self) {
        if self.config.active_holiday == seasonal::holiday::NONE {
            return;
        }
        let rooms: Vec<(usize, Vec3, [f32; 4], String)> = self
            .rooms
            .all_positions()
            .filter_map(|(room, position)| {
                let rotation = self.rooms.room_rotation(room)?;
                let prefab = self.rooms.room_prefab(room)?.to_owned();
                Some((room, position, rotation, prefab))
            })
            .collect();
        let mut spots = Vec::new();
        for (room, position, rotation, prefab) in rooms {
            let Some(list) = self.seasonal.spawnpoints.get(&prefab) else {
                continue;
            };
            for point in list.iter().filter(|p| p.kind == "scp559") {
                spots.push(PlacedCakeSpot {
                    room,
                    spot: CakeSpot {
                        position: add(position, rotate(rotation, point.local_position)),
                        hide_pedestal: point.hide_pedestal,
                    },
                });
            }
        }
        self.seasonal_objects.cake_spots = spots;

        // The SCP-2536 spawnpoints of the Christmas room variants.
        let rooms: Vec<(usize, Vec3, [f32; 4], String)> = self
            .rooms
            .all_positions()
            .filter_map(|(room, position)| {
                let rotation = self.rooms.room_rotation(room)?;
                let prefab = self.rooms.room_prefab(room)?.to_owned();
                Some((room, position, rotation, prefab))
            })
            .collect();
        let mut tree_spots = Vec::new();
        for (room, position, rotation, prefab) in rooms {
            let Some(list) = self.seasonal.spawnpoints.get(&prefab) else {
                continue;
            };
            for point in list.iter().filter(|p| p.kind == "scp2536") {
                tree_spots.push(crate::scp2536::TreeSpot {
                    position: add(position, rotate(rotation, point.local_position)),
                    rotation: multiply(rotation, point.local_rotation),
                    room,
                });
            }
        }
        self.seasonal_objects.tree_spots = tree_spots;
    }

    pub fn pinata_net_id(&self) -> Option<u32> {
        self.seasonal_objects.pinata.as_ref().map(|p| p.net_id)
    }

    pub fn cake_net_id(&self) -> Option<u32> {
        self.seasonal_objects.cake.as_ref().map(|c| c.net_id)
    }

    /// Whether a `CmdServerInteract` targets the SCP-559 cake.
    pub fn cake_handles(&self, net_id: u32) -> bool {
        self.seasonal_objects.cake.as_ref().map(|c| c.net_id) == Some(net_id)
    }

    /// Whether a `CmdServerInteract` targets the SCP-2536 tree's gift boxes.
    pub fn tree_handles(&self, net_id: u32) -> bool {
        self.seasonal_objects.tree.as_ref().map(|t| t.net_id) == Some(net_id)
    }

    pub fn tree_net_id(&self) -> Option<u32> {
        self.seasonal_objects.tree.as_ref().map(|t| t.net_id)
    }

    /// `Scp2536GiftController.ServerInteract` and `ServerGrantRandomGift`.
    #[allow(clippy::too_many_arguments)]
    pub fn interact_tree(
        &mut self,
        conn: ConnectionId,
        collider: u8,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Option<Log> {
        let role = self.roles.get(&conn)?.role;
        let net_id = players.get(conn)?.net_id;
        let items = self
            .inventories
            .as_ref()
            .map_or(0, |inv| inv.items(conn).len());
        let served = self
            .seasonal_objects
            .gifts
            .anomalous_served
            .contains(&net_id);
        let mut tree = self.seasonal_objects.tree.take()?;
        let index = tree.interact(
            conn,
            collider,
            role,
            items,
            served,
            now,
            &mut self.seasonal_objects.gifts.cooldowns,
        );
        self.seasonal_objects.tree = Some(tree);
        let index = index?;
        let tree = self.seasonal_objects.tree.as_ref()?;
        let call = crate::scp2536::gift_state_call(tree, index, false);
        world.send_rpc(server, call, true, sl_net::server::RELIABLE, now);
        let gift = self.grant_random_gift(conn, role, players, world, server, now)?;
        Some(format!("connection {conn} opened a SCP-2536 gift: {gift}"))
    }

    /// `Scp2536GiftController.ServerGrantRandomGift`: pick and grant one gift, returning its
    /// name for the log.
    fn grant_random_gift(
        &mut self,
        conn: ConnectionId,
        role_id: i8,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Option<&'static str> {
        use crate::scp2536::GiftKind;
        let gifts = crate::scp2536::gift_table();
        let scp = crate::roles::is_scp(role_id);
        let round_length = self
            .started_at
            .map_or(0.0, |started| (now - started).max(0.0));
        let net_id = players.get(conn)?.net_id;
        // The per-gift `CanBeGranted` gates that the session can answer.
        let gate_ctx = GiftGateContext {
            role: role_id,
            gifts: &self.seasonal_objects.gifts,
            health: self.health.get(&conn).cloned(),
            items: self
                .inventories
                .as_ref()
                .map_or(Vec::new(), |i| i.items(conn)),
            scp_targets: self.scp_1853_targets(conn),
            vigor_normalized: self.scp106.get(&conn).map(|s| s.vigor),
            resettable_cooldown_active: if role_id == role::SCP_173 {
                self.scp173
                    .get(&conn)
                    .is_some_and(|s| s.breakneck_or_tantrum_on_cooldown(now))
            } else if role_id == role::SCP_049 {
                self.scp049
                    .get(&conn)
                    .is_some_and(|s| s.sense_or_call_on_cooldown(now))
            } else if role_id == role::SCP_096 {
                self.scp096
                    .get(&conn)
                    .is_some_and(|s| s.charge_on_cooldown(now))
            } else {
                false
            },
        };
        let mut rng = rand::thread_rng();
        let index = crate::scp2536::choose_gift_with_override(
            &gifts,
            scp,
            round_length,
            |g| gift_allowed(g, &gate_ctx),
            &mut rng,
        );
        drop(gate_ctx);
        let gift = gifts.get(index)?;
        let name = gift_name(gift);
        match &gift.kind {
            GiftKind::Item { rewards, ammo } => {
                let item_type = crate::scp2536::roll_reward(rewards, &mut rng);
                self.give_gift_item(conn, item_type, *ammo, players, world, server, now)?;
            }
            GiftKind::AllItems => {
                // Emergency: every reward (SCP-500 then SCP-207), dropping when full.
                for &(item_type, _) in crate::scp2536::EMERGENCY_REWARDS {
                    self.give_gift_item(conn, item_type, true, players, world, server, now);
                }
            }
            GiftKind::NonStandard => {
                let item_type =
                    crate::scp2536::roll_reward(crate::scp2536::NON_STANDARD_REWARDS, &mut rng);
                self.give_gift_item(conn, item_type, true, players, world, server, now);
            }
            GiftKind::Special(special) => {
                self.grant_special_gift(conn, *special, players, world, server, now, &mut rng)?;
            }
        }
        if gift.anomalous {
            self.seasonal_objects.gifts.anomalous_served.insert(net_id);
        }
        Some(name)
    }

    #[allow(clippy::too_many_arguments)]
    fn give_gift_item(
        &mut self,
        conn: ConnectionId,
        item_type: i32,
        _ammo: bool,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Option<()> {
        // `Scp2536ItemGift.GrantAllRewards` drops the last item when the inventory is full.
        let full = self
            .inventories
            .as_ref()
            .is_some_and(|inv| inv.items(conn).len() >= crate::scp2536::MAX_ITEMS);
        let last = self
            .inventories
            .as_ref()
            .and_then(|inv| inv.items(conn).last().copied());
        if full && let Some((serial, _)) = last {
            let position = self.position_of(conn);
            if let Some(inv) = &mut self.inventories {
                self.searches.drop_item(
                    conn,
                    serial,
                    position,
                    inv,
                    players,
                    world,
                    server,
                    now,
                    &self.waypoints,
                );
            }
        }
        self.inventories
            .as_mut()?
            .add_gift_item(conn, item_type, players, world, server, now)?;
        Some(())
    }

    #[allow(clippy::too_many_arguments)]
    fn grant_special_gift(
        &mut self,
        conn: ConnectionId,
        gift: crate::scp2536::SpecialGift,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        rng: &mut impl Rng,
    ) -> Option<()> {
        use crate::effects::Effect as Status;
        use crate::scp2536::SpecialGift::*;
        match gift {
            HealthBoost => {
                let health = self.health.get_mut(&conn)?;
                health.health = (health.health + health.max_health * 0.15).min(health.max_health);
                self.send_health(conn, players, server, now);
            }
            HumeShieldRefresh => {
                self.effects.enable(
                    conn,
                    Status::AnomalousRegeneration,
                    20.0,
                    self.simulation_now,
                    players,
                    world,
                );
                // `AnomalousRegeneration.Enabled`: the shield fills up immediately.
                let max = self
                    .health
                    .get(&conn)
                    .and_then(|h| self.scp_shield_max(self.roles.get(&conn)?.role, h));
                if let (Some(max), Some(health)) = (max, self.health.get_mut(&conn)) {
                    health.hume_shield = max;
                    self.send_health(conn, players, server, now);
                }
            }
            SpeedBoost => {
                self.effects.change_state(
                    conn,
                    Status::MovementBoost,
                    30,
                    self.simulation_now,
                    players,
                    world,
                );
                self.effects.set_state(
                    conn,
                    Status::MovementBoost,
                    30,
                    25.0,
                    self.simulation_now,
                    players,
                    world,
                );
            }
            TemporaryFocus => {
                self.effects.enable(
                    conn,
                    Status::FocusedVision,
                    40.0,
                    self.simulation_now,
                    players,
                    world,
                );
            }
            NoPresent => {
                // `Scp096RageCycleAbility.ServerTryEnableInput(15)`.
                if self.roles.get(&conn)?.role == role::SCP_096 {
                    self.scp096_try_enable_input(conn, 15.0, players, world, server, now);
                }
            }
            VigorBoost => {
                // `VigorStat.CurValue = MaxValue`.
                if self.roles.get(&conn)?.role == role::SCP_106 {
                    self.scp106_boost_vigor(conn, players, world, server, now);
                }
            }
            AbilityCooldownReset => {
                let current_role = self.roles.get(&conn)?.role;
                if current_role == role::SCP_173 {
                    if let Some(p) = self.scp173_params.clone()
                        && let Some(mut state) = self.scp173.remove(&conn)
                    {
                        let actions = state.cooldown_reset_actions(&p, now);
                        self.scp173.insert(conn, state);
                        for a in actions {
                            self.run_action(conn, a, players, world, server, now);
                        }
                    }
                } else if current_role == role::SCP_049 {
                    self.scp049_cooldown_reset_confirmations(conn, players, world, server, now);
                } else if current_role == role::SCP_096 {
                    self.scp096_charge_cooldown_reset(conn, players, world, server, now);
                }
            }
            ZombieInABox => {
                let target = self.available_spectator(conn, players)?;
                self.set_role_with_flags_and_context(
                    target,
                    role::SCP_049_2,
                    crate::roles::spawn_flags::ALL & !crate::roles::spawn_flags::USE_SPAWNPOINT,
                    players,
                    world,
                    server,
                    now,
                    rng,
                    "seasonal_object",
                    "zombie_in_a_box",
                );
            }
            BuddyInABox => {
                let team = self.team_of(conn);
                let new_role = match team {
                    t if t == crate::roles::team::CLASS_D as i32
                        || t == crate::roles::team::CHAOS_INSURGENCY as i32 =>
                    {
                        role::CHAOS_FLAMINGO
                    }
                    _ => role::NTF_FLAMINGO,
                };
                for _ in 0..2 {
                    let Some(target) = self.available_spectator(conn, players) else {
                        break;
                    };
                    self.set_role_with_flags_and_context(
                        target,
                        new_role,
                        crate::roles::spawn_flags::ALL & !crate::roles::spawn_flags::USE_SPAWNPOINT,
                        players,
                        world,
                        server,
                        now,
                        rng,
                        "seasonal_object",
                        "buddy_in_a_box",
                    );
                }
            }
            FlyingCorpse => {
                self.spawn_flying_corpse(conn, players, world, server, now, rng);
            }
            TargetFinder => {
                let targets = self.target_count();
                if targets == 0 || targets > 5 {
                    return None;
                }
                for &other in &self.order {
                    let Some(role) = self.roles.get(&other) else {
                        continue;
                    };
                    let team = self.team_of(other);
                    if team != crate::roles::team::SCPS as i32
                        && team != crate::roles::team::DEAD as i32
                        && role.is_alive()
                    {
                        self.effects.enable(
                            other,
                            Status::AnomalousTarget,
                            15.0,
                            self.simulation_now,
                            players,
                            world,
                        );
                    }
                }
            }
            KeycardUpgrade => {
                let keycard = self.inventories.as_ref().and_then(|inv| {
                    inv.items(conn)
                        .into_iter()
                        .find(|(_, t)| crate::inventory::is_keycard(*t))
                })?;
                let upgraded = crate::scp2536::upgrade_keycard(keycard.1, rng);
                if let Some(inv) = &mut self.inventories {
                    inv.remove_item(conn, keycard.1, players, world);
                }
                self.give_gift_item(conn, upgraded, true, players, world, server, now)?;
            }
            StarterCard => {
                // `Scp2536Reward(KeycardJanitor, 50)` and `(KeycardScientist, 50)`.
                let card = if rng.r#gen::<f32>() < 0.5 {
                    item::KEYCARD_JANITOR
                } else {
                    item::KEYCARD_SCIENTIST
                };
                self.give_gift_item(conn, card, false, players, world, server, now)?;
            }
            LastStand => {
                self.seasonal_objects.gifts.last_stand_granted = true;
                let reward = crate::scp2536::roll_reward(crate::scp2536::LAST_STAND_REWARDS, rng);
                self.give_gift_item(conn, reward, true, players, world, server, now)?;
                if rng.gen_range(1..=100) > 40 {
                    self.give_gift_item(conn, item::SCP021J, false, players, world, server, now)?;
                }
            }
            CandyBag => {
                for candy in crate::scp330::bag_gift_roll(rng) {
                    self.inventories
                        .as_mut()?
                        .grant_candy(conn, candy, players, world, server, now);
                }
            }
            Scp1576 => {
                if self.seasonal_objects.gifts.scp1576_granted {
                    return None;
                }
                self.seasonal_objects.gifts.scp1576_granted = true;
                self.give_gift_item(conn, item::SCP1576, false, players, world, server, now)?;
            }
            Tape => {
                self.seasonal_objects.gifts.last_tape = Some(now);
                self.seasonal_objects.gifts.tape_chances = 30.0;
                self.give_gift_item(conn, item::SCP1507_TAPE, false, players, world, server, now)?;
            }
            Naughty => {
                let reward = crate::scp2536::roll_reward(crate::scp2536::NAUGHTY_REWARDS, rng);
                match reward {
                    item::NONE => {
                        // The pinata appears behind the player.
                        self.pinata_behind_target(conn, players, world, server, now, rng);
                    }
                    item::GRENADE_HE | item::GRENADE_FLASH => {
                        self.give_gift_item(conn, reward, false, players, world, server, now)?;
                    }
                    _ => {
                        self.give_gift_item(conn, reward, false, players, world, server, now)?;
                    }
                }
            }
        }
        Some(())
    }

    fn target_count(&self) -> i32 {
        let mut targets = 0;
        for &conn in &self.order {
            let Some(role) = self.roles.get(&conn) else {
                continue;
            };
            let team = self.team_of(conn);
            if role.is_alive()
                && team != crate::roles::team::SCPS as i32
                && team != crate::roles::team::DEAD as i32
            {
                targets += 1;
            }
        }
        targets
    }

    fn scp_1853_targets(&self, _conn: ConnectionId) -> i32 {
        0
    }

    /// `WaveSpawner.GetAvailablePlayers(team)` for a gift: one ready spectator of the team.
    fn available_spectator(
        &self,
        claimant: ConnectionId,
        players: &Players,
    ) -> Option<ConnectionId> {
        let team = self.team_of(claimant);
        self.order.iter().copied().find(|&c| {
            c != claimant
                && self.team_of(c) == team
                && self
                    .roles
                    .get(&c)
                    .is_some_and(|r| r.role == role::SPECTATOR)
                && players.get(c).is_some()
        })
    }

    /// `FlyingCorpse.ServerGrant`: a scaled ragdoll 6.05 m ahead, thrown away.
    fn spawn_flying_corpse(
        &mut self,
        conn: ConnectionId,
        _players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        rng: &mut impl Rng,
    ) {
        const CORPSE_ROLES: [i8; 8] = [
            role::NTF_PRIVATE,
            role::NTF_SERGEANT,
            role::NTF_CAPTAIN,
            role::NTF_SPECIALIST,
            role::CHAOS_MARAUDER,
            role::CHAOS_REPRESSOR,
            role::CHAOS_RIFLEMAN,
            role::CHAOS_CONSCRIPT,
        ];
        let Some(state) = self.roles.get(&conn).copied() else {
            return;
        };
        let camera = self.camera(conn, &state);
        let Some(physics) = self.physics.as_ref() else {
            return;
        };
        let mask = physics.layers().mask(&["Default", "Door"]);
        let Some(hit) = physics.raycast(camera.position, camera.forward(), 6.05, mask) else {
            return;
        };
        let position = add(hit.point, [0.0, 0.5, 0.0]);
        let role = CORPSE_ROLES[rng.gen_range(0..CORPSE_ROLES.len())];
        let nickname = format!("SCP-2536-{}", rng.gen_range(6..self.order.len().max(7)));
        let handler =
            crate::damage::DamageHandler::universal(0.0, crate::damage::translation::ASPHYXIATED);
        let rotation = crate::geometry::euler(camera.pitch, camera.yaw, 0.0);
        self.ragdolls.spawn_at(
            world,
            server,
            &self.waypoints,
            crate::damage::SpawnRagdoll {
                role,
                nickname: &nickname,
                handler: &handler,
                velocity: [0.0; 3],
                position,
                rotation,
                scale: [0.75; 3],
                disguise_role: None,
                owner_player_id: 0,
                unit_name_id: 0,
            },
            now,
        );
    }

    /// `Scp956Pinata.SpawnBehindTarget` (the Naughty gift's `ItemType.None`).
    fn pinata_behind_target(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        rng: &mut impl Rng,
    ) {
        let (Some(mut pinata), Some(params), Some(state)) = (
            self.seasonal_objects.pinata.take(),
            self.seasonal_objects.params,
            self.roles.get(&conn).copied(),
        ) else {
            return;
        };
        let camera = self.camera(conn, &state);
        let actions =
            pinata.spawn_behind_target(&params, conn, state.position, camera.forward(), rng);
        for action in actions {
            if let scp956::Action::SyncVar(name, value) = action {
                pinata.apply_sync(&self.schema, world, name, value);
            }
        }
        let _ = (players, server, now);
        self.seasonal_objects.pinata = Some(pinata);
    }

    /// The appeared cake's world position (`Scp559Cake.position`), for the reach check.
    pub fn cake_position(&self) -> Option<Vec3> {
        self.seasonal_objects
            .cake
            .as_ref()
            .filter(|c| c.is_spawned)
            .map(|c| c.position)
    }

    /// A placed `Scp559Spawnpoint` (tests place players where the cake can appear).
    pub fn first_cake_spot(&self) -> Option<Vec3> {
        self.seasonal_objects
            .cake_spots
            .first()
            .map(|s| s.spot.position)
    }

    /// How many slices the current cake has (`Scp559Cake._remainingSlices`), for tests.
    pub fn cake_slices(&self) -> Option<u8> {
        self.seasonal_objects
            .cake
            .as_ref()
            .filter(|c| c.is_spawned)
            .map(|c| c.remaining_slices)
    }

    /// Whether a player carries an item of `item_type` (tests and the pinata's candy check).
    pub fn has_item(&self, conn: ConnectionId, item_type: i32) -> bool {
        self.inventories
            .as_ref()
            .is_some_and(|inv| inv.has_item(conn, item_type))
    }

    /// `Scp559Cake.ServerInteract`: a human within reach takes a slice and gains
    /// `Scp559Effect`.
    pub fn interact_cake(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
    ) -> bool {
        let Some(role) = self.roles.get(&conn).copied() else {
            return true;
        };
        if !is_human(role.role) || !self.can_interact(conn) {
            return true;
        }
        let affected = self
            .effects
            .active(conn, Status::Scp559Effect, self.simulation_now);
        let Some(mut cake) = self.seasonal_objects.cake.take() else {
            return true;
        };
        let in_reach =
            scp559::within_reach(&cake, role.position, crate::doors::MAX_DISTANCE.powi(2));
        let action = if in_reach {
            cake.interact(role.role, affected)
        } else {
            None
        };
        if let Some(action) = action {
            apply_cake_action(&mut cake, &self.schema, world, action);
            self.effects.enable_until_disabled(
                conn,
                Status::Scp559Effect,
                self.simulation_now,
                players,
                world,
            );
        }
        self.seasonal_objects.cake = Some(cake);
        true
    }

    /// The frame update of the pinata AI and the cake cycle.
    pub(super) fn update_seasonal_objects(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        dt: f32,
    ) -> Vec<Log> {
        if self.config.active_holiday == seasonal::holiday::NONE {
            return Vec::new();
        }
        let mut logs = self.update_pinata(players, world, server, now, dt);
        self.update_cake(players, world, now, dt);
        logs.extend(self.update_tree(players, world, server, now));
        logs.shrink_to_fit();
        logs
    }

    /// `Scp2536Controller.TeleportingLogicCoroutine` for this frame.
    fn update_tree(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        let Some(mut tree) = self.seasonal_objects.tree.take() else {
            return Vec::new();
        };
        let candidates: Vec<crate::scp2536::Candidate> = self
            .order
            .iter()
            .filter_map(|&conn| {
                let role = self.roles.get(&conn)?;
                let handle = players.get(conn)?;
                Some(crate::scp2536::Candidate {
                    conn,
                    net_id: handle.net_id,
                    team: self.team_of(conn),
                    fpc: self.fpc.contains_key(&conn),
                    role: role.role,
                    position: role.position,
                })
            })
            .collect();
        let spots = self.seasonal_objects.tree_spots.clone();
        let min = self.seasonal_objects.tree_min_distance_sqr;
        let max = self.seasonal_objects.tree_max_distance_sqr;
        let round_started = self.round_started();
        // `Scp2536Controller.CanFindPosition`'s clutter check: the tree's own bounds against
        // the room connectors are not extracted, so only the room is tracked.
        let mut rng = rand::thread_rng();
        let actions = tree.update(
            round_started,
            &candidates,
            &spots,
            min,
            max,
            |_| false,
            now,
            &mut rng,
        );
        let mut logs = Vec::new();
        for action in actions {
            crate::scp2536::apply_tree_pose_for(&action, world, tree.net_id);
            match &action {
                crate::scp2536::Action::PlayTeamSpawn { team, position } => {
                    let call = crate::scp2536::controller_call(
                        &tree,
                        crate::scp2536::RPC_PLAY_TEAM_SPAWN,
                        crate::scp2536::play_team_spawn_payload(*team, *position),
                    );
                    world.send_rpc(server, call, true, sl_net::server::RELIABLE, now);
                }
                crate::scp2536::Action::MoveTree {
                    position,
                    rotation,
                    seed,
                } => {
                    let call = crate::scp2536::controller_call(
                        &tree,
                        crate::scp2536::RPC_MOVE_TREE,
                        crate::scp2536::move_tree_payload(*position, *rotation, *seed),
                    );
                    world.send_rpc(server, call, true, sl_net::server::RELIABLE, now);
                }
                crate::scp2536::Action::PlayDisappear => {
                    let call = crate::scp2536::controller_call(
                        &tree,
                        crate::scp2536::RPC_PLAY_DISAPPEAR,
                        Vec::new(),
                    );
                    world.send_rpc(server, call, true, sl_net::server::RELIABLE, now);
                }
                crate::scp2536::Action::HideTree => {
                    let call = crate::scp2536::controller_call(
                        &tree,
                        crate::scp2536::RPC_HIDE_TREE,
                        Vec::new(),
                    );
                    world.send_rpc(server, call, true, sl_net::server::RELIABLE, now);
                }
                crate::scp2536::Action::PrepareGifts | crate::scp2536::Action::GiftState { .. } => {
                    for index in 0..tree.box_states().len() {
                        let call = crate::scp2536::gift_state_call(&tree, index, true);
                        world.send_rpc(server, call, true, sl_net::server::RELIABLE, now);
                    }
                    logs.push("SCP-2536 gifts prepared".to_owned());
                }
            }
        }
        self.seasonal_objects.tree = Some(tree);
        logs
    }

    /// `Scp559Cake.UpdateServer` for this frame.
    fn update_cake(&mut self, players: &Players, world: &mut World, now: f64, dt: f32) {
        let (Some(params), Some(mut cake)) = (
            self.seasonal_objects.cake_params,
            self.seasonal_objects.cake.take(),
        ) else {
            return;
        };
        let humans: Vec<(usize, bool)> = self
            .order
            .iter()
            .filter_map(|&conn| {
                let role = self.roles.get(&conn)?;
                if !is_human(role.role) || !role.is_alive() {
                    return None;
                }
                let room = self.rooms.room_at(role.position, self.physics.as_ref())?;
                let affected = self
                    .effects
                    .active(conn, Status::Scp559Effect, self.simulation_now);
                Some((room, affected))
            })
            .collect();
        let spots: Vec<(usize, CakeSpot)> = self
            .seasonal_objects
            .cake_spots
            .iter()
            .map(|s| (s.room, s.spot))
            .collect();
        let checker_mask = self.physics.as_ref().and_then(|p| {
            let layers = &p.layers();
            let pickup = layers.index("Pickup")?;
            let mut mask = layers.colliding_with(pickup);
            if let Some(hitbox) = layers.index("Hitbox") {
                mask |= layers.colliding_with(hitbox);
            }
            Some(mask)
        });
        let free = |position: Vec3, radius: f32| {
            self.physics.as_ref().is_none_or(|physics| {
                checker_mask
                    .is_none_or(|mask| physics.overlap_sphere(position, radius, mask).is_empty())
            })
        };
        let round_length = self
            .started_at
            .map_or(0.0, |started| (now - started).max(0.0));
        let round_started = self.round_started();
        let mut rng = rand::thread_rng();
        let actions = cake.update(&params, dt, round_started, round_length, || {
            scp559::pick_spawnpoint(&humans, &spots, params.cake_radius, free, &mut rng)
        });
        for action in actions {
            apply_cake_action(&mut cake, &self.schema, world, action);
        }
        self.seasonal_objects.cake = Some(cake);
        let _ = players;
    }

    /// `Scp956Pinata.UpdateAi` for this frame.
    fn update_pinata(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        dt: f32,
    ) -> Vec<Log> {
        let (Some(params), Some(mut pinata)) = (
            self.seasonal_objects.params,
            self.seasonal_objects.pinata.take(),
        ) else {
            return Vec::new();
        };
        let mut targets = Vec::new();
        let mut target_rooms: Vec<(usize, i32, bool)> = Vec::new();
        for &conn in &self.order {
            let Some(role) = self.roles.get(&conn).copied() else {
                continue;
            };
            if !is_human(role.role) || !role.is_alive() {
                continue;
            }
            let child = self
                .effects
                .active(conn, Status::Scp559Effect, self.simulation_now);
            let candy = self
                .inventories
                .as_ref()
                .is_some_and(|inv| inv.has_item(conn, item::SCP330));
            let reason = if child {
                scp956::effect_reason::CHILD
            } else if candy {
                scp956::effect_reason::HAS_CANDY
            } else {
                scp956::effect_reason::NONE
            };
            let eligible = if reason == scp956::effect_reason::NONE {
                false
            } else {
                sqr_distance(role.position, pinata.sync_pos)
                    <= params.targetting_range * params.targetting_range
                    && !self.waypoints.inside_elevator(role.position)
                    && self.capsule_clear(
                        pinata.sync_pos,
                        role.position,
                        params.targetting_thickness,
                    )
            };
            if let Some(room) = self.rooms.room_at(role.position, self.physics.as_ref()) {
                target_rooms.push((room, self.rooms.room_zone(room), eligible));
            }
            targets.push(TargetView {
                conn,
                position: role.position,
                reason,
                eligible,
            });
        }
        // TryDespawn's visibility check against every living first person player.
        let pinata_pos = pinata.sync_pos;
        let others: Vec<Vec3> = self
            .order
            .iter()
            .filter_map(|&conn| {
                let role = self.roles.get(&conn)?;
                role.is_alive().then_some(role.position)
            })
            .collect();
        let seen_from = |session: &Session, position: Vec3, thickness: f32| {
            others
                .iter()
                .any(|&p| session.capsule_clear(position, p, thickness))
        };
        let doors = self.pinata_doors.clone();
        let mut rng = rand::thread_rng();
        let zone = target_rooms
            .iter()
            .filter(|(_, zone, eligible)| *eligible && params.spawnable_zones.contains(zone))
            .fold(HashMap::<i32, i32>::new(), |mut counts, (_, zone, _)| {
                *counts.entry(*zone).or_insert(0) += 1;
                counts
            })
            .into_iter()
            .max_by_key(|(zone, count)| (*count, *zone))
            .map(|(zone, _)| zone);
        let mut logs = Vec::new();
        {
            let visibility =
                |position: Vec3| seen_from(self, position, params.targetting_thickness);
            let physics = self.physics.as_ref();
            let mut spawn_rng = rand::thread_rng();
            let spawn_position = || -> Option<Vec3> {
                let zone = zone?;
                pinata_spawn_position(physics, &doors, zone, &params, &visibility, &mut spawn_rng)
            };
            let actions =
                pinata.update(&params, &targets, dt, visibility, spawn_position, &mut rng);
            for action in actions {
                logs.extend(self.run_pinata_action(&pinata, action, players, world, server, now));
            }
        }
        let _ = pinata_pos;
        self.seasonal_objects.pinata = Some(pinata);
        logs
    }

    #[allow(clippy::too_many_arguments)]
    fn run_pinata_action(
        &mut self,
        pinata: &Pinata,
        action: scp956::Action,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> Vec<Log> {
        match action {
            scp956::Action::SyncVar(name, value) => {
                pinata.apply_sync(&self.schema, world, name, value);
                Vec::new()
            }
            scp956::Action::Target { conn, intensity } => {
                if intensity == 0 {
                    self.effects
                        .disable(conn, Status::Scp956Target, players, world);
                } else {
                    self.effects.set_state(
                        conn,
                        Status::Scp956Target,
                        intensity,
                        0.0,
                        self.simulation_now,
                        players,
                        world,
                    );
                }
                Vec::new()
            }
            scp956::Action::AttackRpc => {
                world.send_rpc(server, pinata.attack_rpc(), true, RELIABLE, now);
                Vec::new()
            }
            scp956::Action::Kill { victim, direction } => {
                let handler = Pinata::kill_handler(direction);
                let (outcome, _) =
                    self.deal_damage(victim, handler, None, players, world, server, now);
                if outcome == Outcome::Death {
                    self.scatter_pinata_candies(victim, direction, world, server, now);
                    vec![format!("connection {victim} was killed by SCP-956")]
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// `Scp956DamageHandler.ApplyDamage`: 20 candy pickups thrown out from the corpse.
    fn scatter_pinata_candies(
        &mut self,
        victim: ConnectionId,
        direction: Vec3,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(position) = self.roles.get(&victim).map(|r| r.position) else {
            return;
        };
        let mut rng = rand::thread_rng();
        let (candies, velocity) = scp956::scatter_candies(direction, &mut rng);
        for candy in candies {
            let pickup = sl_mapgen::pickups::SpawnedPickup {
                item_type: item::SCP330,
                position,
                rotation: [0.0, 0.0, 0.0, 1.0],
                weight: None,
                locked: false,
                source: sl_mapgen::pickups::PickupSource::Spawnpoint("scp956".to_owned()),
                deferred: None,
            };
            let Ok(net_id) = self.place_pickup_with_state(
                &pickup,
                super::PickupSpawnState::Candy(candy),
                world,
                server,
                now,
            ) else {
                continue;
            };
            self.searches.set_initial_motion(
                net_id,
                sl_physics::dynamics::Motion {
                    position,
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    velocity,
                    angular_velocity: [0.0; 3],
                    sleeping: false,
                },
            );
        }
    }

    /// `Physics.CheckCapsule(from, to, radius, PlayerMask)`: whether nothing blocks the line.
    fn capsule_clear(&self, from: Vec3, to: Vec3, radius: f32) -> bool {
        let Some(physics) = self.physics.as_ref() else {
            return true;
        };
        let Some(player) = physics.layers().index("Player") else {
            return true;
        };
        let mask = physics.layers().colliding_with(player);
        let delta = sub(to, from);
        let distance = length(delta);
        let dir = normalized(delta);
        let steps = ((distance / radius.max(0.05)).ceil() as usize).clamp(1, 32);
        for step in 0..=steps {
            let point = add(from, scale(dir, distance * step as f32 / steps as f32));
            if !physics.overlap_sphere(point, radius, mask).is_empty() {
                return false;
            }
        }
        true
    }

    /// Rebuilds the pinata's breakable-door list (with the door's zone), once per round.
    pub fn build_pinata_doors(&mut self, doors: &crate::doors::Doors, world: &World) {
        let rooms = &self.rooms;
        self.pinata_doors = doors
            .breakables(world)
            .into_iter()
            .filter_map(|door| {
                Some(PinataDoor {
                    position: door.position,
                    forward: door.forward,
                    right: door.right,
                    zone: rooms.room_zone(door.room?),
                })
            })
            .collect();
    }
}

/// The player state a gift's `CanBeGranted` reads.
struct GiftGateContext<'a> {
    role: i8,
    gifts: &'a crate::scp2536::Gifts,
    health: Option<crate::damage::Health>,
    items: Vec<(u16, i32)>,
    scp_targets: i32,
    /// SCP-106's normalized vigor (`VigorStat.NormalizedValue`), when SCP-106.
    vigor_normalized: Option<f32>,
    /// `AbilityCooldownReset.CanBeGranted`: a resettable ability cooldown is running.
    resettable_cooldown_active: bool,
}

/// The per-gift `CanBeGranted` checks the server can answer (the others fall back to "yes"
/// where the underlying system is not ported; the gift then does nothing).
fn gift_allowed(gift: &crate::scp2536::GiftDef, ctx: &GiftGateContext<'_>) -> bool {
    use crate::scp2536::{GiftKind, SpecialGift};
    let normalized_health = ctx.health.as_ref().map(|h| {
        if h.max_health <= 0.0 {
            0.0
        } else {
            h.health / h.max_health
        }
    });
    match &gift.kind {
        GiftKind::Item { rewards, .. } => {
            let category = rewards.first().map(|(i, _)| *i).unwrap_or(item::NONE);
            match category {
                // MedicalItems: hurt enough to need it.
                item::MEDKIT | item::PAINKILLERS | item::ANTI_SCP207 => {
                    normalized_health.is_some_and(|v| v <= 0.5)
                }
                // Throwables: no throwable yet.
                item::GRENADE_HE | item::GRENADE_FLASH | item::SCP018 | item::SCP2176 => {
                    !ctx.items.iter().any(|(_, t)| {
                        matches!(
                            *t,
                            item::GRENADE_HE | item::GRENADE_FLASH | item::SCP018 | item::SCP2176
                        )
                    })
                }
                // Emergency: SCP-500 is for a bad state; keep it open (its gates are
                // CardiacArrest/Corroding/warhead, none of which are answerable here).
                item::SCP500 => true,
                _ => true,
            }
        }
        GiftKind::AllItems => true,
        GiftKind::NonStandard => true,
        GiftKind::Special(special) => match special {
            SpecialGift::KeycardUpgrade => ctx.items.iter().any(|(_, t)| {
                crate::inventory::is_keycard(*t)
                    && !matches!(
                        *t,
                        item::KEYCARD_MTF_CAPTAIN
                            | item::KEYCARD_FACILITY_MANAGER
                            | item::KEYCARD_O5
                            | item::KEYCARD_CHAOS_INSURGENCY
                    )
            }),
            SpecialGift::StarterCard => !ctx
                .items
                .iter()
                .any(|(_, t)| crate::inventory::is_keycard(*t)),
            SpecialGift::LastStand => {
                !ctx.gifts.last_stand_granted && ctx.role != role::SCP_049_2 && ctx.scp_targets <= 3
            }
            SpecialGift::Tape => {
                ctx.gifts.tape_can_spawn && ctx.gifts.last_tape.is_none_or(|t| t > 0.0)
            }
            SpecialGift::CandyBag => !ctx.items.iter().any(|(_, t)| *t == item::SCP330),
            SpecialGift::HealthBoost => normalized_health.is_some_and(|v| v <= 0.4),
            SpecialGift::SpeedBoost => true,
            SpecialGift::HumeShieldRefresh => false,
            SpecialGift::NoPresent => ctx.role == role::SCP_096,
            SpecialGift::TemporaryFocus => ctx.role == role::SCP_939,
            SpecialGift::VigorBoost => {
                ctx.role == role::SCP_106 && ctx.vigor_normalized.is_some_and(|v| v <= 0.4)
            }
            SpecialGift::ZombieInABox => ctx.role == role::SCP_049,
            SpecialGift::BuddyInABox => false,
            SpecialGift::FlyingCorpse => ctx.role == role::SCP_3114,
            SpecialGift::TargetFinder => ctx.scp_targets > 0 && ctx.scp_targets <= 5,
            SpecialGift::AbilityCooldownReset => ctx.resettable_cooldown_active,
            SpecialGift::Scp1576 => !ctx.gifts.scp1576_granted,
            SpecialGift::Naughty => false,
        },
    }
}

/// The gift's name for the log.
fn gift_name(gift: &crate::scp2536::GiftDef) -> &'static str {
    use crate::scp2536::{GiftKind, SpecialGift};
    match &gift.kind {
        GiftKind::Item { .. } => "item gift",
        GiftKind::AllItems => "Emergency",
        GiftKind::NonStandard => "NonStandardWeapons",
        GiftKind::Special(special) => match special {
            SpecialGift::Naughty => "Naughty",
            SpecialGift::KeycardUpgrade => "KeycardUpgrade",
            SpecialGift::LastStand => "LastStand",
            SpecialGift::StarterCard => "StarterCard",
            SpecialGift::Tape => "TapeGift",
            SpecialGift::CandyBag => "CandyBagGift",
            SpecialGift::BuddyInABox => "BuddyInABox",
            SpecialGift::FlyingCorpse => "FlyingCorpse",
            SpecialGift::HealthBoost => "HealthBoost",
            SpecialGift::HumeShieldRefresh => "HumeShieldRefresh",
            SpecialGift::NoPresent => "NoPresent",
            SpecialGift::SpeedBoost => "SpeedBoost",
            SpecialGift::TemporaryFocus => "TemporaryFocus",
            SpecialGift::VigorBoost => "VigorBoost",
            SpecialGift::ZombieInABox => "ZombieInABox",
            SpecialGift::TargetFinder => "TargetFinder",
            SpecialGift::AbilityCooldownReset => "AbilityCooldownReset",
            SpecialGift::Scp1576 => "Scp1576",
        },
    }
}

/// The prefab of a holiday spawnable by its GameObject name.
fn seasonal_template(object: &str, templates: &Templates) -> Option<ObjectTemplate> {
    templates
        .prefabs
        .values()
        .find(|t| t.object == object)
        .cloned()
}

/// `Scp956Pinata.TryGetSpawnPos`: a random breakable door of `zone`, a sphere cast through it
/// to a wall, out of every player's sight.
fn pinata_spawn_position(
    physics: Option<&sl_physics::PhysicsWorld>,
    doors: &[PinataDoor],
    zone: i32,
    params: &PinataParams,
    visible: &impl Fn(Vec3) -> bool,
    rng: &mut impl Rng,
) -> Option<Vec3> {
    let physics = physics?;
    let mask = physics.layers().mask(&["Default"]);
    let mut candidates: Vec<&PinataDoor> = doors.iter().filter(|d| d.zone == zone).collect();
    while !candidates.is_empty() {
        let index = rng.gen_range(0..candidates.len());
        let door = candidates.swap_remove(index);
        let sign = if rng.r#gen::<f32>() > 0.5 { 1.0 } else { -1.0 };
        let origin = add(
            add(
                door.position,
                scale(door.forward, params.door_offset * sign),
            ),
            [0.0, params.raycast_height, 0.0],
        );
        let Some(hit) = physics.sphere_cast(
            origin,
            params.pinata_radius,
            scale(door.right, sign),
            params.raycast_range,
            mask,
        ) else {
            continue;
        };
        if hit.distance < params.min_distance {
            continue;
        }
        let wall = add(hit.point, scale(hit.normal, params.pinata_radius));
        let position = [wall[0], door.position[1] + params.floor_height, wall[2]];
        if !visible(position) {
            return Some(position);
        }
    }
    None
}

fn apply_cake_action(
    cake: &mut Cake,
    schema: &sl_proto::Schema,
    world: &mut World,
    action: scp559::Action,
) {
    let scp559::Action::SyncVar(name, value) = action;
    cake.apply_sync(schema, world, name, value);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles::role;
    use crate::scp2536::{GiftDef, GiftKind, Gifts, SpecialGift};

    fn gift(special: SpecialGift) -> GiftDef {
        GiftDef {
            urgency: 0,
            ignored_by_randomness: false,
            anomalous: true,
            time_limited: None,
            kind: GiftKind::Special(special),
        }
    }

    fn allowed(special: SpecialGift, role_id: i8, vigor: Option<f32>, resettable: bool) -> bool {
        let gifts = Gifts::default();
        let ctx = GiftGateContext {
            role: role_id,
            gifts: &gifts,
            health: None,
            items: Vec::new(),
            scp_targets: 0,
            vigor_normalized: vigor,
            resettable_cooldown_active: resettable,
        };
        gift_allowed(&gift(special), &ctx)
    }

    #[test]
    fn vigor_boost_gate_uses_normalized_vigor() {
        assert!(allowed(
            SpecialGift::VigorBoost,
            role::SCP_106,
            Some(0.4),
            false
        ));
        assert!(!allowed(
            SpecialGift::VigorBoost,
            role::SCP_106,
            Some(0.41),
            false
        ));
        assert!(!allowed(
            SpecialGift::VigorBoost,
            role::SCP_173,
            Some(0.1),
            false
        ));
        assert!(!allowed(
            SpecialGift::VigorBoost,
            role::SCP_106,
            None,
            false
        ));
    }

    #[test]
    fn cooldown_reset_gate_requires_a_running_cooldown() {
        assert!(allowed(
            SpecialGift::AbilityCooldownReset,
            role::SCP_173,
            None,
            true
        ));
        assert!(!allowed(
            SpecialGift::AbilityCooldownReset,
            role::SCP_173,
            None,
            false
        ));
        assert!(allowed(
            SpecialGift::AbilityCooldownReset,
            role::SCP_049,
            None,
            true
        ));
        assert!(allowed(
            SpecialGift::AbilityCooldownReset,
            role::SCP_096,
            None,
            true
        ));
    }

    #[test]
    fn no_present_gate_is_scp096_only() {
        assert!(allowed(SpecialGift::NoPresent, role::SCP_096, None, false));
        assert!(!allowed(SpecialGift::NoPresent, role::SCP_049, None, false));
    }
}
