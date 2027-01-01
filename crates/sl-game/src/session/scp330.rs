//! The SCP-330 bowl, timed eating, and the normal candy effects.

use std::collections::HashMap;

use mirror_proto::{RemoteCall, function_hash, message_id, pack};
use rand::Rng;
use sl_mapgen::data::{AnimationCurveData, KeyframeData};
use sl_mapgen::pickups::{PickupSource, SpawnedPickup};
use sl_net::{ConnectionId, MirrorServer, server::RELIABLE, world::HOST_CONNECTION, world::World};
use sl_proto::ObjectTemplate;

use super::{PickupSpawnState, Session, tantrum::SOURCE_OFFSET};
use crate::damage::{
    Ahp, DamageHandler, Health, Kind, Outcome, explosion_type, scp939_damage, translation,
};
use crate::effects::Effect;
use crate::geometry::{Vec3, add, euler, multiply, rotate, scale, sqr_distance};
use crate::inventory::item;
use crate::players::Players;
use crate::scp330::{self, Candy, Selection};

/// `Prismatic`: constant fields from the 14.2.9 component.
const DAMAGE_IMMUNITY_TIME: f64 = 0.25;
const TESLA_IMMUNITY_TIME: f64 = 2.0;
const BREAK_MESSAGE: &str = "CustomPlayerEffects.Prismatic+BreakMessage";

/// The outcome of `Prismatic.GetDamageModifier` for one damage handler.
pub(super) enum PrismaticModifier {
    Normal,
    Immune,
    Saved,
}

/// `Scp330Interobject.MaxAmountPerLife` and `TakeCooldown`.
const SAFE_TAKES: u8 = 2;
const TAKE_COOLDOWN: f64 = 0.1;
/// `StandardDistanceVerification.DefaultMaxDistance * InteractLagCompensation`.
const BOWL_REACH: f32 = 2.42 * 1.4;
const TAKE_SOUND: &str = "System.Void Interactables.Interobjects.Scp330Interobject::RpcMakeSound()";

struct Bowl {
    component: u8,
    colliders: Vec<(u8, Vec3)>,
    uses: HashMap<ConnectionId, (u8, f64)>,
}

#[derive(Clone, Copy)]
struct Eating {
    serial: u16,
    index: usize,
    candy: Candy,
    started: f64,
    use_time: f64,
}

#[derive(Default)]
pub(super) struct State {
    bowls: HashMap<u32, Bowl>,
    eating: HashMap<ConnectionId, Eating>,
    rainbow_owner: Option<ConnectionId>,
}

impl Session {
    /// The `PrismaticCloud` prefab used by `HauntedCandyRainbow`.
    pub fn set_prismatic_cloud_template(&mut self, template: ObjectTemplate) {
        self.prismatic_cloud_template = Some(template);
    }

    pub fn has_severed_hands(&self, conn: ConnectionId) -> bool {
        self.effects
            .active(conn, Effect::SeveredHands, self.simulation_now)
    }

    pub(super) fn register_candy_bowl(
        &mut self,
        net_id: u32,
        template: &ObjectTemplate,
        position: Vec3,
        rotation: [f32; 4],
    ) {
        let Some(component) = template.behaviour_index(scp330::BOWL) else {
            return;
        };
        let colliders = template
            .colliders
            .iter()
            .filter(|c| c.target.as_ref().is_some_and(|t| t.script == scp330::BOWL))
            .map(|c| (c.collider_id, add(position, rotate(rotation, c.point))))
            .collect();
        self.candy.bowls.insert(
            net_id,
            Bowl {
                component: component as u8,
                colliders,
                uses: HashMap::new(),
            },
        );
    }

    pub fn candy_bowl_handles(&self, net_id: u32) -> bool {
        self.candy.bowls.contains_key(&net_id)
    }

    /// `Scp330Interobject.ServerInteract` after standard distance verification.
    #[allow(clippy::too_many_arguments)]
    pub fn interact_candy_bowl(
        &mut self,
        conn: ConnectionId,
        net_id: u32,
        collider: u8,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(role) = self
            .roles
            .get(&conn)
            .filter(|r| crate::roles::is_human(r.role))
        else {
            return;
        };
        let Some(bowl) = self.candy.bowls.get(&net_id) else {
            return;
        };
        if !self.can_interact(conn)
            || !self.fpc.contains_key(&conn)
            || !bowl.colliders.iter().any(|&(id, point)| {
                id == collider && sqr_distance(point, role.position) <= BOWL_REACH * BOWL_REACH
            })
        {
            return;
        }
        self.effects
            .disable(conn, Effect::Invisible, players, world);
        let uses = bowl.uses.get(&conn).copied();
        if uses.is_some_and(|(_, time)| now < time + TAKE_COOLDOWN) {
            return;
        }
        let punish = uses.is_some_and(|(count, _)| count >= SAFE_TAKES)
            && !self.has_admin_flag(conn, super::admin::admin_flag::GOD_MODE);
        let Some(inventory) = self.inventories.as_mut() else {
            return;
        };
        if inventory
            .grant_candy(
                conn,
                Candy::random_for(
                    &mut rand::thread_rng(),
                    self.config.active_holiday == crate::seasonal::holiday::HALLOWEEN,
                ),
                players,
                world,
                server,
                now,
            )
            .is_none()
        {
            return;
        }
        let call = RemoteCall {
            net_id,
            component_index: bowl.component,
            function_hash: function_hash(TAKE_SOUND),
            payload: Vec::new(),
        };
        world.send_rpc(server, call, true, RELIABLE, now);
        if let Some(bowl) = self.candy.bowls.get_mut(&net_id) {
            if punish {
                bowl.uses.remove(&conn);
            } else {
                bowl.uses.insert(
                    conn,
                    (uses.map_or(1, |(count, _)| count.saturating_add(1)), now),
                );
            }
        }
        if punish {
            let interrupted = self.candy.eating.get(&conn).copied().filter(|eating| {
                self.plugin_player_incarnation(conn) != 0
                    && self.inventories.as_ref().and_then(|inv| inv.current(conn))
                        == Some((eating.serial, item::SCP330))
            });
            self.cancel_candy_use(conn);
            if let Some(eating) = interrupted {
                self.dispatch_item_use_cancelled(conn, eating.serial, item::SCP330);
            }
            self.effects.enable_until_disabled(
                conn,
                Effect::SeveredHands,
                self.simulation_now,
                players,
                world,
            );
        }
    }

    /// `Scp330NetworkHandler.ServerSelectMessageReceived`.
    pub fn on_candy_selection(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        // PB2 reads a ushort and a signed byte. A complete frame can refer
        // to no candy (zero) or a stale slot. Reject the action without
        // treating an out-of-range slot as a transport decode failure.
        if payload.len() != 3 {
            return false;
        }
        let Some(message) = Selection::read(payload) else {
            return true;
        };
        let Some(role) = self
            .roles
            .get(&conn)
            .copied()
            .filter(|r| crate::roles::is_human(r.role))
        else {
            return true;
        };
        // `Scp330NetworkHandler.ServerSelectCandy` has no eating-in-progress guard: a
        // repeated selection replaces `CurrentUsable`, restarting the use timer with the
        // new candy (the previous candy stays in the bag). The `Eating` insert below
        // overwrites the pending entry; completion revalidates kind/index, so a candy
        // dropped mid-eat is never applied.
        if self.is_disarmed(conn) || self.has_severed_hands(conn) {
            return true;
        }
        let Some(inv) = self.inventories.as_ref() else {
            return true;
        };
        if inv.current(conn) != Some((message.serial, item::SCP330)) {
            return true;
        }
        let Some(&candy) = inv
            .candies(conn, message.serial)
            .and_then(|list| list.get(message.index))
        else {
            return true;
        };
        if message.drop {
            let Some((template, weight)) = self.searches.template(item::SCP330) else {
                return true;
            };
            let camera = self.camera(conn, &role);
            let pickup = SpawnedPickup {
                item_type: item::SCP330,
                position: role.position,
                rotation: multiply(
                    euler(-camera.pitch, camera.yaw, 0.0),
                    template.local_rotation,
                ),
                weight: *weight,
                locked: false,
                source: PickupSource::Spawnpoint("dropped candy".to_owned()),
                deferred: None,
            };
            if self
                .place_pickup_with_state(
                    &pickup,
                    PickupSpawnState::Candy(candy),
                    world,
                    server,
                    now,
                )
                .is_ok()
                && let Some(inv) = self.inventories.as_mut()
            {
                inv.remove_candy(
                    conn,
                    message.serial,
                    message.index,
                    players,
                    world,
                    server,
                    now,
                );
            }
        } else if let Some(use_time) = inv.scp330_use_time().filter(|t| t.is_finite() && *t > 0.0) {
            if let Some(inv) = self.inventories.as_mut() {
                inv.use_lock(message.serial, Some(false));
            }
            self.candy.eating.insert(
                conn,
                Eating {
                    serial: message.serial,
                    index: message.index,
                    candy,
                    started: now,
                    use_time,
                },
            );
            self.dispatch_item_use_started(conn, message.serial, item::SCP330);
            self.send_to_authenticated(server, &scp330::selected(message.serial, candy), now);
        }
        true
    }

    pub(super) fn reset_candy(&mut self, conn: ConnectionId) {
        for bowl in self.candy.bowls.values_mut() {
            bowl.uses.remove(&conn);
        }
        self.cancel_candy_use(conn);
        if self.candy.rainbow_owner == Some(conn) {
            self.candy.rainbow_owner = None;
        }
    }

    pub(super) fn cancel_candy_use(&mut self, conn: ConnectionId) {
        if let Some(eating) = self.candy.eating.remove(&conn)
            && let Some(inv) = self.inventories.as_mut()
        {
            inv.use_lock(eating.serial, None);
        }
    }

    pub(super) fn severed_hands_tick(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if let Some((serial, _)) = self.inventories.as_ref().and_then(|inv| inv.current(conn)) {
            let payload = [serial.to_le_bytes()[0], serial.to_le_bytes()[1], 0];
            self.on_drop(conn, &payload, players, world, server, now);
        }
        if let Some(damage) = players.factory.tick_damage(Effect::SeveredHands.script()) {
            self.deal_damage(
                conn,
                DamageHandler::universal(damage, translation::SEVERED_HANDS),
                None,
                players,
                world,
                server,
                now,
            );
        }
    }

    pub(super) fn update_candy(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        doors: Option<&crate::doors::Doors>,
    ) {
        let mut completed = Vec::new();
        let effects = &self.effects;
        self.candy.eating.retain(|&conn, eating| {
            let still_held = self.inventories.as_ref().and_then(|inv| inv.current(conn))
                == Some((eating.serial, item::SCP330));
            // Vanilla evaluates the current modifiers each update, against the original start.
            let mut speed = crate::scp1853::usable_speed_multiplier(
                effects.intensity(conn, Effect::Scp1853),
                item::SCP330,
            );
            if effects.intensity(conn, Effect::SlowMetabolism) > 0 {
                speed *= 3.0;
            }
            if effects.intensity(conn, Effect::AntiScp207) > 0 {
                speed *= 0.75;
            }
            if !still_held || now >= eating.started + eating.use_time / f64::from(speed) {
                completed.push((conn, *eating, still_held));
                false
            } else {
                true
            }
        });
        for (conn, eating, finished) in completed {
            let Some(inv) = self.inventories.as_mut() else {
                continue;
            };
            inv.use_lock(eating.serial, None);
            if !finished
                || inv
                    .candies(conn, eating.serial)
                    .and_then(|list| list.get(eating.index))
                    != Some(&eating.candy)
            {
                continue;
            }
            self.dispatch_item_use_completed(conn, eating.serial, item::SCP330);
            self.apply_candy(
                conn,
                eating.serial,
                eating.candy,
                players,
                world,
                server,
                now,
                doors,
            );
            if let Some(inv) = self.inventories.as_mut() {
                inv.select_serial(conn, 0, players, world);
                inv.remove_candy(
                    conn,
                    eating.serial,
                    eating.index,
                    players,
                    world,
                    server,
                    now,
                );
            }
        }
    }

    /// `Scp330Candies.CandiesById` with `Halloween` active. IDs 1..7 keep their ordinary
    /// numbers but resolve to the `HauntedCandy*` classes. Pink and Black keep the ordinary
    /// implementation; the holiday-only kinds are handled by `apply_candy` below.
    #[allow(clippy::too_many_arguments)]
    fn apply_halloween_candy(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        candy: Candy,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        doors: Option<&crate::doors::Doors>,
    ) -> bool {
        let simulation_now = self.simulation_now;
        match candy {
            // `HauntedCandyGreen` resets the 20 s duration. Only `SugarHigh.Enabled`,
            // the 0 -> 1 transition, raises the health cap and heals immediately.
            Candy::Green => {
                let enabling = self.effects.intensity(conn, Effect::SugarHigh) == 0;
                self.effects.set_state(
                    conn,
                    Effect::SugarHigh,
                    1,
                    20.0,
                    simulation_now,
                    players,
                    world,
                );
                if enabling
                    && self.effects.intensity(conn, Effect::SugarHigh) > 0
                    && self
                        .roles
                        .get(&conn)
                        .is_some_and(|r| crate::roles::is_human(r.role))
                    && let Some(health) = self.health.get_mut(&conn)
                {
                    self.sugar_high.insert(conn, health.max_health);
                    let before = health.health;
                    health.max_health += 200.0;
                    health.health = (health.health + 200.0).min(health.max_health);
                    let after = health.health;
                    self.send_health(conn, players, server, now);
                    self.send_max_stat(conn, players, server, now);
                    self.dispatch_player_healed(conn, before, after, players, server);
                }
            }
            // `HauntedCandyPurple`: `SlowMetabolism` for 40 s and a 330/330/8.25 process.
            Candy::Purple => {
                self.effects.set_state(
                    conn,
                    Effect::SlowMetabolism,
                    1,
                    40.0,
                    simulation_now,
                    players,
                    world,
                );
                if let Some(health) = self.health.get_mut(&conn) {
                    health.ahp.add_process(330.0, 330.0, 8.25, 1.0, 0.0, false);
                    self.send_health(conn, players, server, now);
                }
            }
            // `HauntedCandyRainbow`: a ground ray and a `PrismaticCloud` at hit + 1.25 up.
            Candy::Rainbow => {
                self.spawn_prismatic_cloud(conn, world, server, now);
                self.effects.set_state(
                    conn,
                    Effect::Prismatic,
                    1,
                    3.0,
                    simulation_now,
                    players,
                    world,
                );
            }
            // `HauntedCandyRed`: `Spicy` for 10 s.
            Candy::Red => {
                self.effects.set_state(
                    conn,
                    Effect::Spicy,
                    1,
                    10.0,
                    simulation_now,
                    players,
                    world,
                );
            }
            // `HauntedCandyYellow`: `SugarRush` for 15 s and 100 instant stamina.
            Candy::Yellow => {
                self.effects.set_state(
                    conn,
                    Effect::SugarRush,
                    1,
                    15.0,
                    simulation_now,
                    players,
                    world,
                );
                if let Some(motor) = self.motors.get_mut(&conn) {
                    motor.add_stamina(100.0);
                }
            }
            // `HauntedCandyBlue`: clear everything but the whitelist, then set
            // `MarshmallowEffect` and `SugarCrave` to state 1 indefinitely.
            Candy::Blue => {
                const KEEP: &[Effect] = &[
                    Effect::BodyshotReduction,
                    Effect::Invigorated,
                    Effect::MovementBoost,
                    Effect::RainbowTaste,
                    Effect::Vitality,
                    Effect::Blurred,
                    Effect::Burned,
                    Effect::Concussed,
                    Effect::Deafened,
                    Effect::CardiacArrest,
                    Effect::Scp207,
                    Effect::AntiScp207,
                    Effect::Metal,
                    Effect::OrangeCandy,
                    Effect::WhiteCandy,
                ];
                for effect in crate::effects::ALL {
                    if !KEEP.contains(&effect) {
                        self.effects.disable(conn, effect, players, world);
                    }
                }
                self.effects.set_state(
                    conn,
                    Effect::MarshmallowEffect,
                    1,
                    0.0,
                    simulation_now,
                    players,
                    world,
                );
                self.enable_sugar_crave(conn, players, world, server, now);
            }
            // `HauntedCandyOrange`: 20 s of `OrangeCandy`, additive duration.
            Candy::Orange => self.effects.extend_state(
                conn,
                Effect::OrangeCandy,
                1,
                20.0,
                simulation_now,
                players,
                world,
            ),
            // `HauntedCandyWhite`: 25 s of `WhiteCandy`, additive duration.
            Candy::White => self.set_stock_effect_with_room_visuals(
                conn,
                Effect::WhiteCandy,
                1,
                25.0,
                true,
                simulation_now,
                players,
                world,
            ),
            // `HauntedCandyGray`: 30 s of `Metal`, additive duration.
            Candy::Gray => self.effects.extend_state(
                conn,
                Effect::Metal,
                1,
                30.0,
                simulation_now,
                players,
                world,
            ),
            Candy::Brown => self.spawn_brown_candy_tantrum(conn, world, server, now),
            Candy::Black => {
                self.apply_black_candy(conn, serial, players, world, server, now, doors);
            }
            // `HauntedCandyEvil` is the same state change as `Scp021J.OnEffectsActivated`.
            Candy::Evil => self.on_scp021_j(conn, players, world, server, now),
            Candy::Pink => return false,
        }
        true
    }

    /// `SugarCrave.Enabled`: a non-persistent 450/450/0/1 AHP process and full stamina. The
    /// disable path (`SugarCrave.Disabled`) is handled by `Session::update_sugar_crave`.
    #[allow(clippy::too_many_arguments)]
    fn enable_sugar_crave(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        self.effects.set_state(
            conn,
            Effect::SugarCrave,
            1,
            0.0,
            self.simulation_now,
            players,
            world,
        );
        if let Some(health) = self.health.get_mut(&conn) {
            health.ahp.kill_all_processes();
            health.ahp.add_process(450.0, 450.0, 0.0, 1.0, 0.0, false);
            self.send_health(conn, players, server, now);
        }
        if let Some(motor) = self.motors.get_mut(&conn) {
            motor.set_stamina(1.0);
        }
    }

    /// `Metal.OnServerProcessFall`: the faller sends a pulse, and every other first-person
    /// player within 2 m (4 m squared) takes `80 + damage * 0.4` from `GrayCandyDamageHandler`
    /// and gets a `Metal` pulse when the damage lands.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn metal_fall_area(
        &mut self,
        faller: ConnectionId,
        damage: f32,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        const AREA_SQR_DISTANCE: f32 = 4.0;
        const BASE_DAMAGE: f32 = 80.0;
        const DAMAGE_MULTIPLIER: f32 = 0.4;
        let attacker = self.attacker(faller, players);
        let origin = self.position_of(faller);
        let targets: Vec<ConnectionId> = self
            .order
            .iter()
            .copied()
            .filter(|conn| {
                *conn != faller
                    && *conn != sl_net::world::HOST_CONNECTION
                    && self
                        .roles
                        .get(conn)
                        .is_some_and(|state| state.is_alive() && self.fpc.contains_key(conn))
                    && sqr_distance(self.position_of(*conn), origin) <= AREA_SQR_DISTANCE
            })
            .collect();
        for target in targets {
            let handler = DamageHandler {
                attacker: attacker.clone(),
                damage: BASE_DAMAGE + damage * DAMAGE_MULTIPLIER,
                kind: Kind::GrayCandy,
            };
            let (outcome, _) =
                self.deal_damage(target, handler, Some(faller), players, world, server, now);
            if outcome != Outcome::Nothing {
                self.send_effect_pulse(target, Effect::Metal, players, world, server, now);
            }
        }
        self.send_effect_pulse(faller, Effect::Metal, players, world, server, now);
    }

    /// `HauntedCandyRainbow.ServerApplyEffects` and `PrismaticCloud`: the cloud lasts 30 s,
    /// has the prefab's `SourceOffset`, and grants `Prismatic` for 3 s to non-SCPs inside it.
    #[allow(clippy::too_many_arguments)]
    fn spawn_prismatic_cloud(
        &mut self,
        conn: ConnectionId,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        const RAY_DISTANCE: f32 = 100.0;
        const CLOUD_HEIGHT: f32 = 1.25;
        let Some(template) = self.prismatic_cloud_template.clone() else {
            return;
        };
        let Some(physics) = self.physics.as_ref() else {
            return;
        };
        let mask = physics.layers().mask(&["Default"]);
        let Some(hit) =
            physics.raycast(self.position_of(conn), [0.0, -1.0, 0.0], RAY_DISTANCE, mask)
        else {
            return;
        };
        let position = add(hit.point, [0.0, CLOUD_HEIGHT, 0.0]);
        let mut object = crate::objects::instantiate(&template);
        object.position = position;
        let net_id = world.spawn(server, object, None, now);
        self.prismatic_clouds
            .push(crate::session::PrismaticCloudState {
                net_id,
                expires: self.simulation_now + 30.0,
            });
        // The hazard's `MaxDistance`, `MaxHeightDistance` and `SourceOffset` are not extracted
        // yet, so the on-enter/on-stay effect is applied to the eater by `apply_halloween_candy`.
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_candy(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        candy: Candy,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        doors: Option<&crate::doors::Doors>,
    ) {
        let simulation_now = self.simulation_now;
        let halloween = self.config.active_holiday == crate::seasonal::holiday::HALLOWEEN;
        if halloween
            && self.apply_halloween_candy(conn, serial, candy, players, world, server, now, doors)
        {
            return;
        }
        // `Scp330Candies.CandiesById` only contains the holiday-only kinds when that holiday
        // is active, so an admin-granted Orange/White/Gray/Brown/Evil candy has no effect under
        // `HolidayType.None` even though the command accepts its ID.
        if !halloween
            && matches!(
                candy,
                Candy::Orange | Candy::White | Candy::Gray | Candy::Brown | Candy::Evil
            )
        {
            return;
        }
        match candy {
            Candy::Blue => {
                // CandyBlue: AhpInstant=30 and AhpDecay=0.
                if let Some(health) = self.health.get_mut(&conn) {
                    health
                        .ahp
                        .add_process(30.0, Ahp::DEFAULT_MAX, 0.0, 0.7, 0.0, false);
                    self.send_health(conn, players, server, now);
                }
            }
            Candy::Green => {
                self.candy_regen(conn, 1.5, 80.0);
                // `CandyGreen`: Vitality uses addDuration: true.
                self.effects.extend_state(
                    conn,
                    Effect::Vitality,
                    1,
                    30.0,
                    simulation_now,
                    players,
                    world,
                );
            }
            Candy::Purple => {
                self.candy_regen(conn, 1.5, 10.0);
                let intensity = self
                    .effects
                    .intensity(conn, Effect::DamageReduction)
                    .max(40);
                self.effects.extend_state(
                    conn,
                    Effect::DamageReduction,
                    intensity,
                    15.0,
                    simulation_now,
                    players,
                    world,
                );
            }
            Candy::Red => self.candy_regen(conn, 9.0, 5.0),
            Candy::Yellow => {
                if let Some(motor) = self.motors.get_mut(&conn) {
                    motor.add_stamina(0.25);
                }
                // `CandyYellow`: Invigorated uses addDuration: true.
                self.effects.extend_state(
                    conn,
                    Effect::Invigorated,
                    1,
                    8.0,
                    simulation_now,
                    players,
                    world,
                );
                let intensity = self
                    .effects
                    .intensity(conn, Effect::MovementBoost)
                    .saturating_add(10);
                self.effects.extend_state(
                    conn,
                    Effect::MovementBoost,
                    intensity,
                    8.0,
                    simulation_now,
                    players,
                    world,
                );
            }
            Candy::Rainbow => {
                // CandyRainbow's previous AHP process belongs to the shared candy instance.
                let previous = self.candy.rainbow_owner.replace(conn);
                let carry = previous
                    .and_then(|old| Some(self.health.get_mut(&old)?.ahp.take_rainbow()))
                    .unwrap_or_default();
                if let Some(old) = previous.filter(|&old| old != conn) {
                    self.send_health(old, players, server, now);
                }
                let rainbow_gain = self.health.get_mut(&conn).map(|health| {
                    let before = health.health;
                    health.health = (health.health + 15.0).min(health.max_health);
                    health.ahp.add_rainbow(carry + 20.0);
                    (before, health.health)
                });
                if let Some((before, after)) = rainbow_gain {
                    self.send_health(conn, players, server, now);
                    self.dispatch_player_healed(conn, before, after, players, server);
                }
                // `CandyRainbow`: Invigorated uses addDuration: true.
                self.effects.extend_state(
                    conn,
                    Effect::Invigorated,
                    1,
                    5.0,
                    simulation_now,
                    players,
                    world,
                );
                self.effects.set_state(
                    conn,
                    Effect::RainbowTaste,
                    1,
                    10.0,
                    simulation_now,
                    players,
                    world,
                );
                let intensity = self
                    .effects
                    .intensity(conn, Effect::BodyshotReduction)
                    .saturating_add(1);
                self.effects.set_state(
                    conn,
                    Effect::BodyshotReduction,
                    intensity,
                    0.0,
                    simulation_now,
                    players,
                    world,
                );
            }
            Candy::Pink => {
                if let Some(attacker) = self.attacker(conn, players) {
                    self.explode_consumable(
                        self.position_of(conn),
                        explosion_type::PINK_CANDY,
                        conn,
                        &attacker,
                        players,
                        world,
                        server,
                        now,
                    );
                }
            }
            Candy::Black => {
                self.apply_black_candy(conn, serial, players, world, server, now, doors)
            }
            // Handled by `apply_halloween_candy`, or rejected by the holiday gate above.
            Candy::Orange | Candy::White | Candy::Gray | Candy::Brown | Candy::Evil => {}
        }
    }

    /// `HauntedCandyBrown.ServerApplyEffects`: a ground ray under a human, then a tantrum at
    /// the hit point + 1.25 up and 0.5 behind, rotated to face backwards. `SourceOffset` is
    /// shifted 1.5 backwards as well, and teslas that can see the owner queue its destruction.
    fn spawn_brown_candy_tantrum(
        &mut self,
        conn: ConnectionId,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        const RAY_DISTANCE: f32 = 3.0;
        const HEIGHT: f32 = 1.25;
        const BEHIND: f32 = 0.5;
        const SOURCE_SHIFT: f32 = 1.5;
        let Some(role) = self
            .roles
            .get(&conn)
            .copied()
            .filter(|r| crate::roles::is_human(r.role))
        else {
            return;
        };
        let Some(physics) = self.physics.as_ref() else {
            return;
        };
        let mask = physics.layers().mask(&["Default"]);
        let Some(hit) = physics.raycast(role.position, [0.0, -1.0, 0.0], RAY_DISTANCE, mask) else {
            return;
        };
        let camera = self.camera(conn, &role);
        // `Quaternion.LookRotation(-transform.forward)`. The FPC's camera rotation is
        // `Euler(-pitch, yaw, 0)`, so the backwards rotation flips both angles.
        let rotation = euler(camera.pitch, camera.yaw + 180.0, 0.0);
        let behind = rotate(rotation, [0.0, 0.0, 1.0]);
        let position = add(add(hit.point, [0.0, HEIGHT, 0.0]), scale(behind, BEHIND));
        let source_offset = add(SOURCE_OFFSET, scale(behind, SOURCE_SHIFT));
        // Tesla gates already collect every tantrum within their idle radius on a burst.
        self.spawn_tantrum(position, Some(rotation), source_offset, world, server, now);
    }

    /// `Prismatic.GetDamageModifier`: the rainbow candy's death save, damage immunity and tesla
    /// immunity windows. The break sound goes to every ready client, not only the victim.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prismatic_modifier(
        &mut self,
        conn: ConnectionId,
        handler: &DamageHandler,
        stats: &mut Health,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> PrismaticModifier {
        if handler.damage <= 0.0 || handler.damage == crate::damage::KILL {
            return PrismaticModifier::Normal;
        }
        if let Some(saved) = self.effects.prismatic_save(conn) {
            if self.simulation_now <= saved + DAMAGE_IMMUNITY_TIME {
                return PrismaticModifier::Immune;
            }
            if self.simulation_now <= saved + TESLA_IMMUNITY_TIME
                && matches!(
                    handler.kind,
                    Kind::Universal {
                        translation: translation::TESLA,
                        ..
                    }
                )
            {
                return PrismaticModifier::Immune;
            }
        }
        if !self
            .effects
            .active(conn, Effect::Prismatic, self.simulation_now)
        {
            return PrismaticModifier::Normal;
        }
        let exempt = match &handler.kind {
            Kind::Universal { translation, .. } => {
                matches!(
                    *translation,
                    translation::SCP207 | translation::POCKET_DECAY
                )
            }
            Kind::Scp939 { damage_type, .. } => *damage_type == scp939_damage::LUNGE_TARGET,
            _ => false,
        };
        if exempt {
            return PrismaticModifier::Normal;
        }
        let total = stats.health + stats.ahp.value();
        if stats.health > handler.damage || total > handler.damage {
            return PrismaticModifier::Normal;
        }
        stats.health = 1.0;
        stats.hume_shield = 0.0;
        stats.ahp.kill_all_processes();
        self.effects
            .disable(conn, Effect::Prismatic, players, world);
        self.effects.save_prismatic(conn, self.simulation_now);
        self.send_prismatic_break(conn, players, server, now);
        PrismaticModifier::Saved
    }

    /// `Prismatic+BreakMessage`: the effect's break sound to every ready client.
    fn send_prismatic_break(
        &self,
        conn: ConnectionId,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(role) = self.roles.get(&conn) else {
            return;
        };
        if players.get(conn).is_none() {
            return;
        }
        let mut writer = mirror_proto::NetworkWriter::new();
        writer.write_vector3(role.position);
        let packet = pack(message_id(BREAK_MESSAGE), writer.as_bytes());
        for &receiver in &self.order {
            if receiver != HOST_CONNECTION && server.is_ready(receiver) {
                server.send_packed(receiver, &packet, RELIABLE, now);
            }
        }
    }

    /// Server-side `OnTick`/`OnEffectUpdate` work of the Halloween candy effects.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn update_holiday_effects(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        dt: f64,
    ) {
        self.update_sugar_high(players, server, now, dt);
        self.update_prismatic_clouds(world, server, now);
        self.update_sugar_crave(players, world, server, now, dt);
        self.update_orange_candies(players, world, dt);
    }

    /// `OrangeCandy.UpdateBlindingEffect`: every enemy that sees the eater gets a slice of
    /// `OrangeWitness` (1.15x the frame time), plus `Flashed` (1.0333x) within 4.4 m. `Flashed`
    /// intensity changes reset `TimeLeft`, so the remaining time is always extended additively.
    #[allow(clippy::too_many_arguments)]
    fn update_orange_candies(&mut self, players: &Players, world: &mut World, dt: f64) {
        let simulation_now = self.simulation_now;
        let owners: Vec<ConnectionId> = self
            .order
            .iter()
            .copied()
            .filter(|conn| {
                *conn != sl_net::world::HOST_CONNECTION
                    && self
                        .effects
                        .active(*conn, Effect::OrangeCandy, simulation_now)
            })
            .collect();
        if owners.is_empty() {
            return;
        }
        let mut hits: Vec<(ConnectionId, bool)> = Vec::new();
        let vision = self.physics.as_ref().map(crate::vision::Vision::new);
        for owner in owners {
            let Some(state) = self.roles.get(&owner).copied() else {
                continue;
            };
            if !state.is_alive() || !self.fpc.contains_key(&owner) {
                continue;
            }
            let team = self.team_of(owner);
            for viewer in &self.order {
                if *viewer == owner || *viewer == sl_net::world::HOST_CONNECTION {
                    continue;
                }
                let Some(viewer_state) = self.roles.get(viewer).copied() else {
                    continue;
                };
                if !viewer_state.is_alive()
                    || !self.fpc.contains_key(viewer)
                    || !crate::roles::is_enemy(team, self.team_of(*viewer))
                {
                    continue;
                }
                let camera = self.camera(*viewer, &viewer_state);
                let x_edge = self
                    .x_screen_edges
                    .get(viewer)
                    .copied()
                    .unwrap_or(crate::scp173::DEFAULT_X_SCREEN_EDGE);
                let close = sqr_distance(viewer_state.position, state.position) <= 4.4 * 4.4;
                if crate::vision::is_looking(
                    &camera,
                    viewer_state.position,
                    x_edge,
                    state.position,
                    0.3,
                    60.0,
                    true,
                    vision,
                ) {
                    hits.push((*viewer, close));
                }
            }
        }
        for (viewer, close) in hits {
            self.effects.extend_state(
                viewer,
                Effect::OrangeWitness,
                1,
                dt as f32 * 1.15,
                simulation_now,
                players,
                world,
            );
            if close {
                self.effects.extend_state(
                    viewer,
                    Effect::Flashed,
                    1,
                    dt as f32 * 1.0333333,
                    simulation_now,
                    players,
                    world,
                );
            }
        }
    }

    /// `SugarHigh.OnTick` heals 6 while at or above 100 health; after expiry its 200 point
    /// max-health bonus decays by 20 per second for up to 10 s (`SugarHigh.LateUpdate`).
    #[allow(clippy::too_many_arguments)]
    fn update_sugar_high(
        &mut self,
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
        dt: f64,
    ) {
        let conns: Vec<ConnectionId> = self.sugar_high.keys().copied().collect();
        for conn in conns {
            if self
                .effects
                .active(conn, Effect::SugarHigh, self.simulation_now)
            {
                let healed = self
                    .health
                    .get(&conn)
                    .is_some_and(|h| h.health >= 100.0 && h.max_health > h.health);
                if healed {
                    self.add_health(conn, 6.0, 1.0, players, server, now);
                }
                continue;
            }
            let Some(&cached) = self.sugar_high.get(&conn) else {
                continue;
            };
            let current = self.health.get(&conn).map_or(cached, |h| h.max_health);
            let next = (current - 20.0 * dt as f32).max(cached);
            self.set_max_health(conn, next, players, server, now);
            if next <= cached {
                self.sugar_high.remove(&conn);
            }
        }
    }

    /// `Hazards.PrismaticCloud.HazardDuration = 30f`: the networked hazard is destroyed when
    /// its elapsed time passes the prefab duration.
    fn update_prismatic_clouds(&mut self, world: &mut World, server: &mut MirrorServer, now: f64) {
        let expired: Vec<u32> = self
            .prismatic_clouds
            .iter()
            .filter(|cloud| self.simulation_now >= cloud.expires)
            .map(|cloud| cloud.net_id)
            .collect();
        for net_id in expired {
            self.prismatic_clouds.retain(|cloud| cloud.net_id != net_id);
            world.destroy(server, net_id, now);
        }
    }

    /// `SugarCrave.OnEffectUpdate` drains one fifteenth of a stamina point per second and
    /// disables the effect when the stat would go below zero. `SugarCrave.Disabled` kills the
    /// AHP process and starts the marshmallow's 1.1 s turn-back.
    #[allow(clippy::too_many_arguments)]
    fn update_sugar_crave(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        dt: f64,
    ) {
        const DRAIN_PER_SECOND: f32 = 1.0 / 15.0;
        let conns = self.effects.owners(Effect::SugarCrave, self.simulation_now);
        for conn in conns {
            let remaining = self
                .motors
                .get(&conn)
                .map_or(0.0, |motor| motor.stamina() - DRAIN_PER_SECOND * dt as f32);
            if remaining < 0.0 {
                self.effects
                    .disable(conn, Effect::SugarCrave, players, world);
                if let Some(health) = self.health.get_mut(&conn) {
                    health.ahp.kill_all_processes();
                    self.send_health(conn, players, server, now);
                }
                if self.effects.intensity(conn, Effect::MarshmallowEffect) != 0 {
                    self.effects.set_state(
                        conn,
                        Effect::MarshmallowEffect,
                        u8::MAX,
                        1.1,
                        self.simulation_now,
                        players,
                        world,
                    );
                }
            } else if let Some(motor) = self.motors.get_mut(&conn) {
                motor.set_stamina(remaining);
            }
        }
    }

    /// `SugarCrave.OnKill`: the kill adds a fraction of a stamina point to the same stat.
    pub(super) fn on_sugar_crave_kill(&mut self, conn: ConnectionId) {
        const KILL_ADDITION: f32 = 0.4666667;
        if !self
            .effects
            .active(conn, Effect::SugarCrave, self.simulation_now)
        {
            return;
        }
        if let Some(motor) = self.motors.get_mut(&conn) {
            let stamina = (motor.stamina() + KILL_ADDITION).min(1.0);
            motor.set_stamina(stamina);
        }
    }

    /// `Spicy.OnTick`: every 15 damage in a 5 m cone applies 60 s of Burned. The Hume modifier
    /// and the `AttackMask` ray follow the C# method; each target is hit once per tick.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spicy_tick(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        const OMNIDIRECTIONAL_RANGE: f32 = 0.7;
        const FORWARD_RANGE: f32 = 5.0;
        const DOT_THRESHOLD: f32 = 0.75;
        const TICK_DAMAGE: f32 = 15.0;
        let (Some(owner), Some(role)) =
            (self.attacker(conn, players), self.roles.get(&conn).copied())
        else {
            return;
        };
        let camera = self.camera(conn, &role);
        let forward = rotate(euler(-camera.pitch, camera.yaw, 0.0), [0.0, 0.0, 1.0]);
        let origin = self.position_of(conn);
        let Some(physics) = self.physics.as_ref() else {
            return;
        };
        let mask = physics.layers().mask(&["Default", "Glass", "CCTV", "Door"]);
        let targets: Vec<ConnectionId> = self.order.clone();
        let mut hits = Vec::new();
        for target in targets {
            if target == conn
                || target == sl_net::world::HOST_CONNECTION
                || !self
                    .roles
                    .get(&target)
                    .is_some_and(|r| r.is_alive() && self.fpc.contains_key(&target))
            {
                continue;
            }
            let position = self.position_of(target);
            let delta = crate::geometry::sub(position, origin);
            let distance = crate::geometry::length(delta);
            if distance > FORWARD_RANGE {
                continue;
            }
            let direction = crate::geometry::normalized(delta);
            if distance >= OMNIDIRECTIONAL_RANGE
                && crate::geometry::dot(direction, forward) < DOT_THRESHOLD
            {
                continue;
            }
            if physics
                .raycast(origin, direction, distance, mask)
                .is_some_and(|hit| {
                    crate::geometry::sqr_distance(hit.point, origin) < distance * distance - 0.01
                })
            {
                continue;
            }
            let shield = self
                .health
                .get(&target)
                .map_or(0.0, |h| h.hume_shield.max(0.0));
            let damage = if TICK_DAMAGE * 3.0 < shield {
                TICK_DAMAGE * 3.0
            } else {
                TICK_DAMAGE + shield / 3.0
            };
            hits.push((target, damage));
        }
        for (target, damage) in hits {
            let handler = DamageHandler {
                attacker: Some(owner.clone()),
                damage,
                kind: crate::damage::Kind::Explosion {
                    force: [0.0; 3],
                    explosion_type: explosion_type::CUSTOM,
                },
            };
            let (outcome, _) =
                self.deal_damage(target, handler, Some(conn), players, world, server, now);
            if outcome != crate::damage::Outcome::Nothing {
                self.effects.extend_state(
                    target,
                    Effect::Burned,
                    1,
                    60.0,
                    self.simulation_now,
                    players,
                    world,
                );
            }
        }
    }

    /// `Scp330Bag.AddSimpleRegeneration`: a constant health-per-second curve.
    fn candy_regen(&mut self, conn: ConnectionId, rate: f32, duration: f32) {
        let key = |time| KeyframeData {
            time,
            value: 1.0,
            in_slope: 0.0,
            out_slope: 0.0,
            weighted_mode: 0,
            in_weight: 0.0,
            out_weight: 0.0,
        };
        let curve = AnimationCurveData {
            keys: vec![key(0.0), key(1.0)],
            pre_infinity: 2,
            post_infinity: 2,
        };
        self.medicines.add_regeneration(
            conn,
            curve,
            f64::from(duration),
            rate * duration,
            self.simulation_now,
        );
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    fn apply_black_candy(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
        doors: Option<&crate::doors::Doors>,
    ) {
        let rng = &mut rand::thread_rng();
        let outcomes = if self.config.active_holiday == crate::seasonal::holiday::HALLOWEEN {
            // `CandyBlack.Outcomes` filtered by `IsAvailable`: `RandomHauntedEffectsOutcome`
            // joins the six normal outcomes on Halloween.
            7
        } else {
            6
        };
        match rng.gen_range(0..outcomes) {
            0 => {
                if let Some(inv) = self.inventories.as_mut() {
                    inv.duplicate_black_candy(conn, serial);
                }
            }
            1 => self.apply_candy(
                conn,
                serial,
                Candy::Pink,
                players,
                world,
                server,
                now,
                doors,
            ),
            2 => {
                for _ in 0..rng.gen_range(2..=4) {
                    if !self.roles.get(&conn).is_some_and(|r| r.is_alive()) {
                        break;
                    }
                    self.apply_candy(
                        conn,
                        serial,
                        Candy::random_for(
                            rng,
                            self.config.active_holiday == crate::seasonal::holiday::HALLOWEEN,
                        ),
                        players,
                        world,
                        server,
                        now,
                        doors,
                    );
                }
            }
            3 => self.black_candy_statuses(conn, players, world, rng),
            4 => {
                self.black_candy_teleport(conn, doors, server, now);
            }
            5 => self.vanish_from_candy(conn, players, world, server, now),
            // `RandomHauntedEffectsOutcome.Effects`: one candy from the haunted table, once.
            _ => {
                let candy = Candy::random_for(rng, true);
                self.apply_halloween_candy(conn, serial, candy, players, world, server, now, doors);
            }
        }
    }

    /// `TeleportOutcome.ServerGrant`: move to `Scp106PocketExitFinder`'s best exit position of
    /// a random containment zone, unless the warhead detonated or is detonating. With no poses
    /// (or no physics) the candy leaves the player where they are, as the original does when
    /// `GetPosesForZone` comes back empty.
    fn black_candy_teleport(
        &mut self,
        conn: ConnectionId,
        doors: Option<&crate::doors::Doors>,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        if self
            .warhead
            .as_ref()
            .is_some_and(|warhead| warhead.detonated() || warhead.in_progress())
        {
            return false;
        }
        let Some(state) = self.roles.get(&conn).filter(|role| role.is_alive()) else {
            return false;
        };
        // `target.roleManager.CurrentRole is IFpcRole`.
        if !crate::roles::is_fpc(state.role) {
            return false;
        }
        let mut rng = rand::thread_rng();
        let zone = crate::pocket_exit::POSSIBLE_ZONES
            [rng.gen_range(0..crate::pocket_exit::POSSIBLE_ZONES.len())];
        let poses = self.pocket_exit_poses(doors, zone);
        if poses.is_empty() {
            return false;
        }
        let Some(pose) = self.pocket_exit_pose(&poses, &mut rng) else {
            return false;
        };
        let position = match self.physics.as_ref() {
            Some(physics) => {
                let (radius, height) = self.character_size(conn);
                crate::pocket_exit::safe_position_for_pose(
                    &pose,
                    crate::pocket_exit::raycast_range(zone),
                    radius,
                    height,
                    physics,
                    &mut rng,
                )
            }
            None => pose.position,
        };
        self.teleport(conn, position, server, now)
    }

    fn black_candy_statuses(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        rng: &mut impl Rng,
    ) {
        // `RandomStatusEffectsOutcome.PossibleEffects`.
        const POOL: [(Effect, f32, u8, u8); 10] = [
            (Effect::Scp207, 60.0, 1, 4),
            (Effect::AntiScp207, 60.0, 1, 4),
            (Effect::Bleeding, 20.0, 1, u8::MAX),
            (Effect::Concussed, 10.0, 1, u8::MAX),
            (Effect::Invigorated, 15.0, 1, u8::MAX),
            (Effect::Slowness, 10.0, 25, u8::MAX),
            (Effect::Flashed, 5.0, 1, u8::MAX),
            (Effect::Poisoned, 20.0, 1, u8::MAX),
            (Effect::MovementBoost, 10.0, 25, u8::MAX),
            (Effect::Lightweight, 20.0, 60, u8::MAX),
        ];
        let mut picked = [false; POOL.len()];
        for _ in 0..rng.gen_range(1..=3) {
            picked[rng.gen_range(0..POOL.len())] = true;
        }
        for ((effect, duration, minimum, maximum), picked) in POOL.into_iter().zip(picked) {
            if picked {
                let intensity = self.effects.intensity(conn, effect).clamp(minimum, maximum);
                let duration = if self.effects.is_indefinite(conn, effect) {
                    0.0
                } else {
                    duration
                };
                self.effects.set_state(
                    conn,
                    effect,
                    intensity,
                    duration,
                    self.simulation_now,
                    players,
                    world,
                );
            }
        }
    }

    fn vanish_from_candy(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if !self.has_admin_flag(conn, super::admin::admin_flag::GOD_MODE) {
            self.kill_with_drops(
                conn,
                &DamageHandler::universal(crate::damage::KILL, translation::UNKNOWN),
                players,
                world,
                server,
                now,
                false,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::damage::Health;
    use crate::inventory::{Inventories, ItemData};
    use crate::roles::role;
    use std::sync::{Arc, Mutex};

    #[test]
    fn candy_use_completes_once_at_consumption_not_internal_grant() {
        let mut session = super::super::view_yaw_tests::test_session();
        let players = Players::test_roster(&[(1, 10)]);
        let mut world = World::new();
        let mut server = MirrorServer::new(sl_net::ServerConfig::default());
        session.on_player_added(1);
        session.roles.get_mut(&1).unwrap().role = role::CLASS_D;
        let incarnation = session.plugin_player_incarnation(1);
        assert_ne!(incarnation, 0);
        session.health.insert(
            1,
            Health {
                health: 100.0,
                max_health: 100.0,
                ..Health::default()
            },
        );
        // Controller-only synthetic duration; no prefab, scene or PB2 fixture claim.
        let mut data = ItemData::default();
        data.categories.insert(item::SCP330, 6);
        data.categories.insert(item::MEDKIT, 6);
        data.scp330_use_time = Some(4.0);
        session.set_inventories(Inventories::new(data));
        // Create the owner inventory without the RNG used by give(SCP330).
        session
            .inventories_mut()
            .unwrap()
            .give(1, item::MEDKIT, 1, &players, &mut world, &mut server, 0.0)
            .unwrap();
        let serial = session
            .inventories_mut()
            .unwrap()
            .grant_candy(1, Candy::Blue, &players, &world, &mut server, 0.0)
            .unwrap();
        assert_ne!(serial, 0);
        assert_eq!(
            session.on_select_item(
                1,
                &serial.to_le_bytes(),
                &players,
                &mut world,
                &mut server,
                0.0
            ),
            Some((serial, item::SCP330))
        );
        let facts = Arc::new(Mutex::new(Vec::new()));
        macro_rules! watch {
            ($event:ident, $phase:literal) => {{
                let facts = facts.clone();
                server
                    .plugin_events()
                    .subscribe::<sl_plugin_api::$event>(move |row| {
                        assert_eq!(
                            (
                                row.connection_id,
                                row.net_id,
                                row.player_id,
                                row.player_incarnation,
                                row.serial,
                                row.item_type
                            ),
                            (1, 10, 1, incarnation, u32::from(serial), item::SCP330)
                        );
                        facts.lock().unwrap().push($phase);
                    })
                    .unwrap()
            }};
        }
        let _subscriptions = [watch!(ItemUseStarted, 17), watch!(ItemUseCompleted, 19)];
        let expect =
            |phases: &[u8]| assert_eq!(std::mem::take(&mut *facts.lock().unwrap()), phases);

        // The real helper used recursively by Black Candy's random grant branch.
        // Exercise one eligible ordinary effect without replacing or forcing RNG.
        // This is an effect grant, not selection, consumption or a use completion.
        session.apply_candy(
            1,
            serial,
            Candy::Blue,
            &players,
            &mut world,
            &mut server,
            0.0,
            None,
        );
        assert_eq!(session.health.get(&1).unwrap().ahp.value(), 30.0);
        assert_eq!(
            session.inventories().unwrap().candies(1, serial),
            Some(&[Candy::Blue][..])
        );
        session.drain_item_events(&mut server, &players);
        expect(&[]);

        let [lo, hi] = serial.to_le_bytes();
        assert!(session.on_candy_selection(
            1,
            &[lo, hi, 1],
            &players,
            &mut world,
            &mut server,
            1.0
        ));
        session.drain_item_events(&mut server, &players);
        expect(&[17]);
        session.simulation_now = 4.0;
        session.update_candy(&players, &mut world, &mut server, 4.0, None);
        session.drain_item_events(&mut server, &players);
        expect(&[]);
        assert_eq!(session.health.get(&1).unwrap().ahp.value(), 30.0);
        session.simulation_now = 5.0;
        session.update_candy(&players, &mut world, &mut server, 5.0, None);
        assert_eq!(session.health.get(&1).unwrap().ahp.value(), 60.0);
        assert_eq!(session.inventories().unwrap().candies(1, serial), None);
        session.drain_item_events(&mut server, &players);
        expect(&[19]);
        session.update_candy(&players, &mut world, &mut server, 6.0, None);
        session.drain_item_events(&mut server, &players);
        expect(&[]);
    }

    #[test]
    fn candy_bowl_uses_reset_across_role_lives_on_same_connection() {
        let mut session = super::super::view_yaw_tests::test_session();
        let players = Players::test_roster(&[(1, 10)]);
        let mut world = World::new();
        let mut server = MirrorServer::new(sl_net::ServerConfig::default());
        session.on_player_added(1);
        let mut rng = rand::thread_rng();
        let mut data = ItemData::default();
        data.categories
            .insert(item::SCP330, crate::inventory::category::SCP_ITEM);
        session.set_inventories(Inventories::new(data));
        let bowl_id = 321;
        session.candy.bowls.insert(
            bowl_id,
            Bowl {
                component: 0,
                colliders: vec![(1, [0.0; 3])],
                uses: HashMap::new(),
            },
        );

        assert!(session.set_role_with_flags(
            1,
            role::CLASS_D,
            crate::roles::spawn_flags::ASSIGN_INVENTORY,
            &players,
            &mut world,
            &mut server,
            0.0,
            &mut rng,
        ));
        // A stock role spawn assigns its loadout and establishes the inventory owner.
        // Otherwise this synthetic session has no inventory and cannot take candy.
        assert!(session.inventories().unwrap().candy_room(1) > 0);
        for now in [0.2, 0.4] {
            session.interact_candy_bowl(1, bowl_id, 1, &players, &mut world, &mut server, now);
        }
        assert_eq!(session.candy.bowls[&bowl_id].uses[&1].0, SAFE_TAKES);

        assert!(session.set_role_with_flags(
            1,
            role::SPECTATOR,
            crate::roles::spawn_flags::ASSIGN_INVENTORY,
            &players,
            &mut world,
            &mut server,
            1.0,
            &mut rng,
        ));
        assert!(!session.candy.bowls[&bowl_id].uses.contains_key(&1));
        assert!(session.set_role_with_flags(
            1,
            role::CLASS_D,
            crate::roles::spawn_flags::ASSIGN_INVENTORY,
            &players,
            &mut world,
            &mut server,
            2.0,
            &mut rng,
        ));
        session.interact_candy_bowl(1, bowl_id, 1, &players, &mut world, &mut server, 2.2);
        assert_eq!(session.candy.bowls[&bowl_id].uses[&1].0, 1);
        assert!(!session.has_severed_hands(1));
    }

    #[test]
    fn candy_bowl_punishment_interrupts_active_use_once() {
        let mut session = super::super::view_yaw_tests::test_session();
        let players = Players::test_roster(&[(1, 10)]);
        let mut world = World::new();
        let mut server = MirrorServer::new(sl_net::ServerConfig::default());
        session.on_player_added(1);
        session.roles.get_mut(&1).unwrap().role = role::CLASS_D;
        session.roles.get_mut(&1).unwrap().position = [0.0; 3];
        session.fpc.insert(1, Default::default());
        let incarnation = session.plugin_player_incarnation(1);
        assert_ne!(incarnation, 0);
        session.health.insert(
            1,
            Health {
                health: 100.0,
                max_health: 100.0,
                ..Health::default()
            },
        );
        // Controller-only synthetic duration, not a PB2 timing or fixture claim.
        let mut data = ItemData::default();
        data.categories
            .insert(item::SCP330, crate::inventory::category::SCP_ITEM);
        data.categories
            .insert(item::MEDKIT, crate::inventory::category::MEDICAL);
        data.scp330_use_time = Some(4.0);
        session.set_inventories(Inventories::new(data));
        let medkit = session
            .inventories_mut()
            .unwrap()
            .give(1, item::MEDKIT, 1, &players, &mut world, &mut server, 0.0)
            .unwrap();
        let serial = session
            .inventories_mut()
            .unwrap()
            .grant_candy(1, Candy::Blue, &players, &world, &mut server, 0.0)
            .unwrap();
        assert_eq!(
            session.inventories_mut().unwrap().grant_candy(
                1,
                Candy::Blue,
                &players,
                &world,
                &mut server,
                0.0
            ),
            Some(serial)
        );
        assert_ne!(serial, 0);
        assert_ne!(serial, medkit);
        assert_eq!(
            session.on_select_item(
                1,
                &serial.to_le_bytes(),
                &players,
                &mut world,
                &mut server,
                0.0
            ),
            Some((serial, item::SCP330))
        );
        let facts = Arc::new(Mutex::new(Vec::new()));
        macro_rules! watch {
            ($event:ident, $phase:literal) => {{
                let facts = facts.clone();
                server
                    .plugin_events()
                    .subscribe::<sl_plugin_api::$event>(move |row| {
                        assert_eq!(
                            (
                                row.connection_id,
                                row.net_id,
                                row.player_id,
                                row.player_incarnation,
                                row.serial,
                                row.item_type
                            ),
                            (1, 10, 1, incarnation, u32::from(serial), item::SCP330)
                        );
                        facts.lock().unwrap().push($phase);
                    })
                    .unwrap()
            }};
        }
        let _subscriptions = [
            watch!(ItemUseStarted, 17),
            watch!(ItemUseCompleted, 19),
            watch!(ItemUseCancelled, 20),
        ];
        let expect =
            |phases: &[u8]| assert_eq!(std::mem::take(&mut *facts.lock().unwrap()), phases);
        let [lo, hi] = serial.to_le_bytes();
        // Negative control first: real ordinary use finishes, not cancelled.
        assert!(session.on_candy_selection(
            1,
            &[lo, hi, 1],
            &players,
            &mut world,
            &mut server,
            0.0
        ));
        session.drain_item_events(&mut server, &players);
        expect(&[17]);
        session.simulation_now = 4.0;
        session.update_candy(&players, &mut world, &mut server, 4.0, None);
        assert_eq!(session.health.get(&1).unwrap().ahp.value(), 30.0);
        assert_eq!(
            session.inventories().unwrap().candies(1, serial),
            Some(&[Candy::Blue][..])
        );
        session.drain_item_events(&mut server, &players);
        expect(&[19]);
        assert!(!session.candy.eating.contains_key(&1));

        // Synthetic local bowl/collider geometry; no original prefab, scene or
        // wire identity claim. Real ordinary handler performs each take, using
        // its natural RNG without forcing an outcome. Only the original Blue
        // candy and the bag size/order are significant to this regression.
        let bowl_id = 321;
        session.candy.bowls.insert(
            bowl_id,
            Bowl {
                component: 0,
                colliders: vec![(1, [0.0; 3])],
                uses: HashMap::new(),
            },
        );
        for now in [4.2, 4.4] {
            session.simulation_now = now;
            session.interact_candy_bowl(1, bowl_id, 1, &players, &mut world, &mut server, now);
        }
        assert_eq!(session.candy.bowls[&bowl_id].uses[&1].0, SAFE_TAKES);
        let before = session
            .inventories()
            .unwrap()
            .candies(1, serial)
            .unwrap()
            .to_vec();
        assert_eq!(before.len(), 3);
        assert_eq!(before[0], Candy::Blue);
        session.drain_item_events(&mut server, &players);
        expect(&[]);

        session.simulation_now = 4.5;
        assert_eq!(
            session.on_select_item(
                1,
                &serial.to_le_bytes(),
                &players,
                &mut world,
                &mut server,
                4.5
            ),
            Some((serial, item::SCP330))
        );
        assert!(session.on_candy_selection(
            1,
            &[lo, hi, 1],
            &players,
            &mut world,
            &mut server,
            4.5
        ));
        session.drain_item_events(&mut server, &players);
        expect(&[17]);
        assert!(session.candy.eating.contains_key(&1));
        // Ordinary manual holster remains blocked during eating.
        assert_eq!(
            session.on_select_item(
                1,
                &medkit.to_le_bytes(),
                &players,
                &mut world,
                &mut server,
                4.6
            ),
            None
        );
        assert_eq!(
            session.inventories().unwrap().current(1),
            Some((serial, item::SCP330))
        );
        session.drain_item_events(&mut server, &players);
        expect(&[]);

        // Third permitted take actually enters the stock punishment branch.
        // This fixture has no SeveredHands effect registration, so the test
        // credits the existing cancellation/lock transition only, not visuals.
        session.simulation_now = 4.7;
        session.interact_candy_bowl(1, bowl_id, 1, &players, &mut world, &mut server, 4.7);
        assert!(!session.candy.bowls[&bowl_id].uses.contains_key(&1));
        assert!(!session.candy.eating.contains_key(&1));
        assert_eq!(session.health.get(&1).unwrap().ahp.value(), 30.0);
        let after = session.inventories().unwrap().candies(1, serial).unwrap();
        assert_eq!(after.len(), before.len() + 1);
        assert_eq!(&after[..before.len()], before.as_slice());
        assert!(session.inventories().unwrap().allow_holster(serial));
        session.drain_item_events(&mut server, &players);
        expect(&[20]);
        session.update_candy(&players, &mut world, &mut server, 5.0, None);
        session.drain_item_events(&mut server, &players);
        expect(&[]);
    }
}
