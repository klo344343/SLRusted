//! `Scp1344Item` lifecycle and `Scp1344NetworkHandler` status replication.

use std::collections::HashMap;

use mirror_proto::{NetworkReader, NetworkWriter, message_id, pack};
use sl_net::{ConnectionId, MirrorServer, server::RELIABLE, world::World};

use super::Session;
use crate::damage::{DamageHandler, translation};
use crate::effects::Effect;
use crate::inventory::item;
use crate::players::Players;

pub const STATUS_MESSAGE: &str = "InventorySystem.Items.Usables.Scp1344.Scp1344StatusMessage";

/// `Scp1344Status` from the game schema.
mod status {
    pub const IDLE: u8 = 0;
    pub const EQUIPPING: u8 = 1;
    pub const ACTIVATING: u8 = 2;
    pub const STABBING: u8 = 3;
    pub const ACTIVE: u8 = 4;
    pub const DROPPING: u8 = 5;
    pub const DEACTIVATING: u8 = 6;
    pub const CANCELING: u8 = 7;
    pub const INSPECTING: u8 = 8;
}

/// Timings and blindness levels from `Scp1344Item`.
const EQUIP_TIME: f64 = 1.3;
const ACTIVATION_TIME: f64 = 5.0;
const STAB_TIME: f64 = 0.065;
const DEACTIVATION_TIME: f64 = 5.1;
const DEACTIVATION_TRANSITION: f64 = 0.5;
const DESELECT_TIME: f64 = 0.75;
const ACTIVATION_TRANSITION: f64 = 1.0;
const INSPECTION_COOLDOWN: f64 = 4.0;
const ACTIVATION_BLINDNESS: u8 = 100;
const LOCKED_BLINDNESS: u8 = 101;
const MIN_BLINDNESS: u8 = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Using,
    Equipping,
    Activating,
    Stabbing,
    Worn,
    Removing,
    Canceling,
}

impl Phase {
    fn status(self) -> u8 {
        match self {
            Self::Using => status::IDLE,
            Self::Equipping => status::EQUIPPING,
            Self::Activating => status::ACTIVATING,
            Self::Stabbing => status::STABBING,
            Self::Worn => status::ACTIVE,
            Self::Removing => status::DEACTIVATING,
            Self::Canceling => status::CANCELING,
        }
    }
}

#[derive(Clone, Copy)]
struct Visor {
    serial: u16,
    phase: Phase,
    since: f64,
    /// Active time saved while the removal animation plays.
    active_for: f64,
    saved_blindness: u8,
}

/// Per OrbInstance, not a target-global timestamp: different wearers can activate at
/// different times, and removing one visor does not reset another's tracking.
#[derive(Default)]
struct OrbMovement {
    last_position: [f32; 3],
    movement_until: f64,
    camp_after: f64,
    moving: bool,
}

impl OrbMovement {
    fn sample(&mut self, position: [f32; 3], now: f64) -> bool {
        // Vanilla calls UpdateTracking, then UpdateMovementStatus.
        let was_moving = self.moving;
        if crate::geometry::sqr_distance(position, self.last_position) > 1.0 {
            self.last_position = position;
            self.movement_until = now + 2.0;
            self.camp_after = now + 30.0;
            self.moving = true;
        }
        if now > self.camp_after {
            self.moving = true;
        } else if now > self.movement_until {
            self.moving = false;
        }
        was_moving
    }
}

#[derive(Default)]
pub(super) struct State {
    active: HashMap<ConnectionId, Visor>,
    inspections: HashMap<u16, f64>,
    movement: HashMap<(ConnectionId, ConnectionId), OrbMovement>,
}

fn packet(serial: u16, status: u8) -> Vec<u8> {
    let mut writer = NetworkWriter::new();
    writer.write_u16(serial).write_u8(status);
    pack(message_id(STATUS_MESSAGE), writer.as_bytes())
}

impl Session {
    pub fn on_scp1344_status(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        players: &Players,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let mut reader = NetworkReader::new(payload);
        let (Ok(serial), Ok(status)) = (reader.read_u16(), reader.read_u8()) else {
            return false;
        };
        if reader.remaining() != 0 || status > status::INSPECTING {
            return false;
        }
        let Some(handle) = players.get(conn) else {
            return true;
        };
        if status == status::IDLE && serial == 0 && self.scp1344_synced.insert(handle.net_id) {
            for (&owner, visor) in &self.scp1344.active {
                let can_replay = match visor.phase {
                    Phase::Using => false,
                    // A worn visor deselects itself but remains in the owner's inventory.
                    Phase::Worn => self.visor_owned(owner, visor.serial),
                    _ => self.visor_held(owner, visor.serial),
                };
                if can_replay {
                    server.send_packed(
                        conn,
                        &packet(visor.serial, visor.phase.status()),
                        RELIABLE,
                        now,
                    );
                }
            }
        } else if status == status::INSPECTING
            && let Some((held, item::SCP1344)) =
                self.inventories.as_ref().and_then(|inv| inv.current(conn))
            && (serial == held || serial == 0)
            && !self.scp1344.active.contains_key(&conn)
            && self
                .scp1344
                .inspections
                .get(&held)
                .is_none_or(|&until| now > until)
        {
            self.scp1344
                .inspections
                .insert(held, now + INSPECTION_COOLDOWN);
            self.send_to_authenticated(server, &packet(held, status::INSPECTING), now);
        }
        true
    }

    pub(super) fn visor_is_using(&self, conn: ConnectionId, serial: u16) -> bool {
        self.scp1344.active.get(&conn).is_some_and(|visor| {
            visor.serial == serial && visor.phase == Phase::Using
        })
    }

    pub(super) fn on_visor_use(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let mut reader = NetworkReader::new(payload);
        let (Ok(action), Ok(serial)) = (reader.read_u8(), reader.read_u16()) else {
            return false;
        };
        if reader.remaining() != 0 || action > 1 {
            return false;
        }
        if action != 0 || self.is_disarmed(conn) || !self.visor_held(conn, serial) {
            return true;
        }
        let blindness = self.effects.intensity(conn, Effect::Blindness);
        if let Some(visor) = self.scp1344.active.get_mut(&conn) {
            if visor.serial == serial && visor.phase == Phase::Removing {
                visor.phase = Phase::Canceling;
                visor.since = now;
                visor.saved_blindness = blindness;
                self.send_to_authenticated(server, &packet(serial, status::CANCELING), now);
            }
        } else if blindness <= ACTIVATION_BLINDNESS
            && self.effects.intensity(conn, Effect::Scp1344) == 0
            && self
                .inventories
                .as_ref()
                .and_then(|inv| inv.scp1344_use_time())
                .is_some_and(|t| t.is_finite() && t >= 0.0)
        {
            self.scp1344.active.insert(
                conn,
                Visor {
                    serial,
                    phase: Phase::Using,
                    since: now,
                    active_for: 0.0,
                    saved_blindness: 0,
                },
            );
            if let Some(inv) = self.inventories.as_mut() {
                inv.use_lock(serial, Some(false));
            }
            self.dispatch_item_use_started(conn, serial, item::SCP1344);
            self.broadcast_use(serial, true, server, now);
        }
        true
    }

    /// `Scp1344Item.ServerDropItem`: a worn item must pass through the removal animation.
    pub(super) fn start_visor_drop(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> bool {
        let Some(mut visor) = self
            .scp1344
            .active
            .get(&conn)
            .copied()
            .filter(|v| v.serial == serial)
        else {
            return false;
        };
        match visor.phase {
            Phase::Removing | Phase::Canceling => return true,
            Phase::Worn => {}
            _ => return false,
        }
        let Some(inv) = self.inventories.as_mut() else {
            return true;
        };
        inv.block_equip(serial, false);
        if inv.current(conn) != Some((serial, item::SCP1344))
            && inv.select_serial(conn, serial, players, world).is_none()
        {
            inv.block_equip(serial, true);
            return true;
        }
        inv.use_lock(serial, Some(false));
        visor.active_for += now - visor.since;
        visor.phase = Phase::Removing;
        visor.since = now;
        visor.saved_blindness = self.effects.intensity(conn, Effect::Blindness);
        self.scp1344.active.insert(conn, visor);
        self.send_to_authenticated(server, &packet(serial, status::DROPPING), now);
        self.send_to_authenticated(server, &packet(serial, status::DEACTIVATING), now);
        self.visor_blindness(conn, LOCKED_BLINDNESS, players, world);
        true
    }

    fn visor_held(&self, conn: ConnectionId, serial: u16) -> bool {
        self.inventories.as_ref().and_then(|inv| inv.current(conn)) == Some((serial, item::SCP1344))
    }

    fn visor_owned(&self, conn: ConnectionId, serial: u16) -> bool {
        self.inventories
            .as_ref()
            .and_then(|inv| inv.item_by_serial(conn, serial))
            == Some(item::SCP1344)
    }

    fn visor_blindness(
        &mut self,
        conn: ConnectionId,
        intensity: u8,
        players: &Players,
        world: &mut World,
    ) {
        if self.effects.intensity(conn, Effect::Blindness) != intensity {
            self.effects.set_state(
                conn,
                Effect::Blindness,
                intensity,
                0.0,
                self.simulation_now,
                players,
                world,
            );
        }
    }

    pub(super) fn forget_visor(&mut self, conn: ConnectionId) -> Option<u16> {
        if let Some(inv) = self.inventories.as_mut() {
            inv.set_scp1344_wearable(conn, false);
        }
        self.scp1344.movement.retain(|&(owner, _), _| owner != conn);
        let visor = self.scp1344.active.remove(&conn)?;
        if let Some(inv) = self.inventories.as_mut() {
            inv.block_equip(visor.serial, false);
            inv.use_lock(visor.serial, None);
        }
        Some(visor.serial)
    }

    pub(super) fn forget_visor_target(&mut self, conn: ConnectionId) {
        self.scp1344
            .movement
            .retain(|&(_, target), _| target != conn);
    }

    pub(super) fn reset_visor(&mut self, conn: ConnectionId, server: &mut MirrorServer, now: f64) {
        if let Some(serial) = self.forget_visor(conn) {
            self.send_to_authenticated(server, &packet(serial, status::IDLE), now);
        }
    }

    pub(super) fn update_visor(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        self.scp1344.inspections.retain(|_, until| *until >= now);
        let active: Vec<_> = self
            .scp1344
            .active
            .iter()
            .map(|(&conn, &visor)| (conn, visor))
            .collect();
        for (conn, mut visor) in active {
            let held = self.visor_held(conn, visor.serial);
            let owned = self.visor_owned(conn, visor.serial);
            if !owned
                || (!held
                    && matches!(
                        visor.phase,
                        Phase::Using | Phase::Equipping | Phase::Activating | Phase::Removing
                    ))
            {
                self.reset_visor(conn, server, now);
                if !owned
                    && matches!(
                        visor.phase,
                        Phase::Worn | Phase::Removing | Phase::Canceling
                    )
                {
                    self.finish_visor_removal(conn, players, world);
                }
                continue;
            }
            let elapsed = now - visor.since;
            let next = match visor.phase {
                Phase::Using => {
                    if let Some(inv) = self.inventories.as_mut() {
                        if elapsed < inv.scp1344_use_time().unwrap_or_default() {
                            continue;
                        }
                        inv.use_lock(visor.serial, None);
                    }
                    Phase::Equipping
                }
                Phase::Equipping if elapsed >= EQUIP_TIME => {
                    if let Some(inv) = self.inventories.as_mut() {
                        inv.set_scp1344_wearable(conn, true);
                    }
                    Phase::Activating
                }
                Phase::Activating if elapsed >= ACTIVATION_TIME => Phase::Stabbing,
                Phase::Stabbing if elapsed >= STAB_TIME => {
                    visor.saved_blindness = ACTIVATION_BLINDNESS;
                    self.activate_visor(conn, visor, players, world);
                    if players.factory.effect_available(Effect::Scp1344.script())
                        && self.effects.active(conn, Effect::Scp1344, self.simulation_now)
                    {
                        self.dispatch_item_use_activated(conn, visor.serial, item::SCP1344);
                    }
                    Phase::Worn
                }
                Phase::Worn => {
                    let active_time = visor.active_for + elapsed;
                    if active_time >= DESELECT_TIME
                        && held
                        && let Some(inv) = self.inventories.as_mut()
                    {
                        inv.select_serial(conn, 0, players, world);
                    }
                    if active_time >= ACTIVATION_TRANSITION
                        && self.effects.intensity(conn, Effect::Blindness) > MIN_BLINDNESS
                    {
                        let intensity = (100.0 - 20.0 * active_time.powf(0.385))
                            .clamp(f64::from(MIN_BLINDNESS), 100.0)
                            as u8;
                        self.visor_blindness(conn, intensity, players, world);
                    }
                    continue;
                }
                Phase::Removing if elapsed >= DEACTIVATION_TIME => {
                    self.reset_visor(conn, server, now);
                    self.finish_visor_removal(conn, players, world);
                    let [lo, hi] = visor.serial.to_le_bytes();
                    self.on_drop(conn, &[lo, hi, 0], players, world, server, now);
                    continue;
                }
                Phase::Removing if elapsed >= DEACTIVATION_TRANSITION => {
                    self.visor_blindness(conn, visor.saved_blindness, players, world);
                    continue;
                }
                Phase::Canceling if elapsed >= DEACTIVATION_TRANSITION => {
                    if let Some(inv) = self.inventories.as_mut() {
                        inv.use_lock(visor.serial, None);
                        if held {
                            inv.select_serial(conn, 0, players, world);
                        }
                    }
                    self.activate_visor(conn, visor, players, world);
                    Phase::Worn
                }
                Phase::Canceling => {
                    self.visor_blindness(conn, ACTIVATION_BLINDNESS, players, world);
                    continue;
                }
                _ => continue,
            };
            visor.phase = next;
            visor.since = now;
            self.scp1344.active.insert(conn, visor);
            self.send_to_authenticated(server, &packet(visor.serial, next.status()), now);
        }
        self.update_visor_detection(players, world, now);
    }

    /// OrbInstance.TryUpdate checks range and movement. IsInVision's IsLooking/LOS result
    /// only affects the client's orb alpha; it does not gate the server detection effect.
    fn update_visor_detection(&mut self, players: &Players, world: &mut World, network_now: f64) {
        let now = self.simulation_now;
        let owners = self.effects.owners(Effect::Scp1344, now);
        let observers: Vec<_> = owners
            .iter()
            .filter_map(|&owner| {
                let state = self.roles.get(&owner)?;
                Some((
                    owner,
                    self.team_of(owner),
                    self.camera(owner, state).position,
                ))
            })
            .collect();
        self.scp1344.movement.retain(|&(owner, target), _| {
            owners.contains(&owner) && self.roles.contains_key(&target)
        });
        for &target in &self.order {
            let Some(role) = self.roles.get(&target) else {
                continue;
            };
            let target_team = self.team_of(target);
            let valid_target = crate::roles::is_fpc(role.role)
                && !self.scp106.get(&target).is_some_and(|scp| scp.stalk_active);
            let range = if self.rooms.last_known_zone(target) == crate::zones::zone::SURFACE {
                48.0
            } else {
                26.0
            };
            let mut detected = false;
            for &(owner, owner_team, position) in &observers {
                if owner == target {
                    continue;
                }
                let moving = self
                    .scp1344
                    .movement
                    .entry((owner, target))
                    .or_default()
                    .sample(role.position, network_now);
                detected |= moving
                    && valid_target
                    && crate::roles::is_enemy(owner_team, target_team)
                    && crate::geometry::sqr_distance(position, role.position) < range * range;
            }
            let active = self.effects.active(target, Effect::Scp1344Detected, now);
            if detected && !active {
                self.effects.enable_until_disabled(
                    target,
                    Effect::Scp1344Detected,
                    now,
                    players,
                    world,
                );
            } else if !detected && active {
                self.effects
                    .disable(target, Effect::Scp1344Detected, players, world);
            }
        }
    }

    fn activate_visor(
        &mut self,
        conn: ConnectionId,
        visor: Visor,
        players: &Players,
        world: &mut World,
    ) {
        self.effects.enable_until_disabled(
            conn,
            Effect::Scp1344,
            self.simulation_now,
            players,
            world,
        );
        self.visor_blindness(conn, visor.saved_blindness, players, world);
        if let Some(inv) = self.inventories.as_mut() {
            inv.block_equip(visor.serial, true);
        }
    }

    fn finish_visor_removal(&mut self, conn: ConnectionId, players: &Players, world: &mut World) {
        self.visor_blindness(conn, LOCKED_BLINDNESS, players, world);
        self.effects.disable(conn, Effect::Scp1344, players, world);
        self.effects.enable_until_disabled(
            conn,
            Effect::SeveredEyes,
            self.simulation_now,
            players,
            world,
        );
    }

    pub(super) fn severed_eyes_tick(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if let Some(damage) = players.factory.tick_damage(Effect::SeveredEyes.script()) {
            self.deal_damage(
                conn,
                DamageHandler::universal(damage, translation::SCP1344),
                None,
                players,
                world,
                server,
                now,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::{Inventories, ItemData, category};
    use crate::roles::role;
    use std::sync::{Arc, Mutex};

    #[test]
    fn visor_detection_tracks_movement_then_camping_per_observer() {
        let mut session = super::super::view_yaw_tests::test_session();
        let roles: Vec<crate::spawnpoints::HumanRoleData> =
            serde_json::from_value(serde_json::json!([
                {"role": role::CLASS_D, "team": crate::roles::team::CLASS_D, "object": "ClassD", "active": true},
                {"role": role::SCIENTIST, "team": crate::roles::team::SCIENTISTS, "object": "Scientist", "active": true}
            ])).unwrap();
        session.spawnpoints = crate::spawnpoints::RoleSpawnpoints::new(
            &roles,
            &Default::default(),
            &mut rand::thread_rng(),
        );
        let mut players = Players::test_roster(&[(1, 10), (2, 20), (3, 30)]);
        players.factory = crate::player::PlayerFactory::test_stub_with_scp1344_effect();
        let mut world = World::new();
        for (conn, role, position) in [
            (1, role::CLASS_D, [0.0, 0.0, 0.0]),
            (2, role::SCIENTIST, [5.0, 0.0, 0.0]),
            (3, role::CLASS_D, [4.0, 0.0, 0.0]),
        ] {
            session.on_player_added(conn);
            let state = session.roles.get_mut(&conn).unwrap();
            state.role = role;
            state.position = position;
        }
        session
            .effects
            .enable_until_disabled(1, Effect::Scp1344, 0.0, &players, &mut world);
        let tick = |session: &mut Session, world: &mut World, now, expected| {
            session.simulation_now = now;
            session.update_visor_detection(&players, world, now);
            assert_eq!(
                session.effects.active(2, Effect::Scp1344Detected, now),
                expected
            );
            assert!(!session.effects.active(1, Effect::Scp1344Detected, now));
            assert!(!session.effects.active(3, Effect::Scp1344Detected, now));
        };
        tick(&mut session, &mut world, 0.0, false);
        tick(&mut session, &mut world, 0.1, true);
        tick(&mut session, &mut world, 2.01, true);
        tick(&mut session, &mut world, 2.02, false);
        session.roles.get_mut(&2).unwrap().position[0] += 1.0;
        tick(&mut session, &mut world, 10.0, false);
        tick(&mut session, &mut world, 30.01, false);
        tick(&mut session, &mut world, 30.02, true);

        // A newly enabled provider starts with its own empty orb history.
        session
            .effects
            .disable(1, Effect::Scp1344, &players, &mut world);
        session
            .effects
            .enable_until_disabled(3, Effect::Scp1344, 31.0, &players, &mut world);
        tick(&mut session, &mut world, 31.0, false);
        assert!(
            session
                .scp1344
                .movement
                .keys()
                .all(|&(owner, _)| owner == 3)
        );
        tick(&mut session, &mut world, 31.01, true);
        session.roles.get_mut(&2).unwrap().position[0] = 100.0;
        tick(&mut session, &mut world, 31.02, false);
        session
            .effects
            .disable(3, Effect::Scp1344, &players, &mut world);
        tick(&mut session, &mut world, 31.03, false);
        assert!(session.scp1344.movement.is_empty());
    }

    #[test]
    fn visor_use_started_matches_first_accepted_use() {
        for use_time in [None, Some(4.0)] {
            let mut session = super::super::view_yaw_tests::test_session();
            let players = Players::test_roster(&[(1, 10)]);
            let mut world = World::new();
            let mut server = MirrorServer::new(sl_net::ServerConfig::default());
            session.on_player_added(1);
            session.roles.get_mut(&1).unwrap().role = role::CLASS_D;
            let incarnation = session.plugin_player_incarnation(1);
            assert_ne!(incarnation, 0);
            // Controller-only timing; no stock prefab, identity or PB2 data claim.
            let mut data = ItemData::default();
            data.categories.insert(item::SCP1344, category::SCP_ITEM);
            data.scp1344_use_time = use_time;
            session.set_inventories(Inventories::new(data));
            let serial = session
                .inventories_mut()
                .unwrap()
                .give(1, item::SCP1344, 1, &players, &mut world, &mut server, 0.0)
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
                Some((serial, item::SCP1344))
            );
            let facts = Arc::new(Mutex::new(Vec::new()));
            let observed = facts.clone();
            let _subscription = server
                .plugin_events()
                .subscribe::<sl_plugin_api::ItemUseStarted>(move |row| {
                    assert_eq!(
                        (
                            row.connection_id,
                            row.net_id,
                            row.player_id,
                            row.player_incarnation,
                            row.serial,
                            row.item_type
                        ),
                        (1, 10, 1, incarnation, u32::from(serial), item::SCP1344)
                    );
                    observed.lock().unwrap().push(17u8);
                })
                .unwrap();
            let expect =
                |phases: &[u8]| assert_eq!(std::mem::take(&mut *facts.lock().unwrap()), phases);
            let [lo, hi] = serial.to_le_bytes();
            assert!(!session.on_usable(1, &[2, lo, hi], &mut server, 1.0));
            assert!(!session.on_usable(1, &[0, lo], &mut server, 1.0));
            assert!(session.on_usable(1, &[0, 0, 0], &mut server, 1.0));
            assert!(session.on_usable(1, &[1, lo, hi], &mut server, 1.0));
            assert!(!session.scp1344.active.contains_key(&1));
            assert!(session.inventories().unwrap().allow_holster(serial));
            session.drain_item_events(&mut server, &players);
            expect(&[]);

            assert!(session.on_usable(1, &[0, lo, hi], &mut server, 2.0));
            if use_time.is_none() {
                // No usable timing means the real owner rejects the action.
                assert!(!session.scp1344.active.contains_key(&1));
                assert!(session.inventories().unwrap().allow_holster(serial));
                session.drain_item_events(&mut server, &players);
                expect(&[]);
                continue;
            }
            let active = session.scp1344.active.get(&1).unwrap();
            assert_eq!(
                (active.serial, active.phase, active.since),
                (serial, Phase::Using, 2.0)
            );
            assert!(!session.inventories().unwrap().allow_holster(serial));
            session.drain_item_events(&mut server, &players);
            expect(&[17]);

            // Duplicate start, ignored cancel and a wrong serial cannot restart
            // the committed use (including its original start time).
            assert!(session.on_usable(1, &[0, lo, hi], &mut server, 3.0));
            assert!(session.on_usable(1, &[1, lo, hi], &mut server, 3.0));
            assert!(session.on_usable(1, &[0, 0, 0], &mut server, 3.0));
            let active = session.scp1344.active.get(&1).unwrap();
            assert_eq!(
                (active.serial, active.phase, active.since),
                (serial, Phase::Using, 2.0)
            );
            assert!(!session.inventories().unwrap().allow_holster(serial));
            session.drain_item_events(&mut server, &players);
            expect(&[]);
        }
    }

    #[test]
    fn visor_activation_emits_once_after_effect_commit() {
        for with_effect in [true, false] {
            let mut session = super::super::view_yaw_tests::test_session();
            let mut players = Players::test_roster(&[(1, 10)]);
            if with_effect {
                players.factory = crate::player::PlayerFactory::test_stub_with_scp1344_effect();
            }
            let mut world = World::new();
            let mut server = MirrorServer::new(sl_net::ServerConfig::default());
            session.on_player_added(1);
            session.roles.get_mut(&1).unwrap().role = role::CLASS_D;
            let incarnation = session.plugin_player_incarnation(1);
            assert_ne!(incarnation, 0);
            // Controller-only timing; no stock prefab, identity or PB2 data claim.
            let mut data = ItemData::default();
            data.categories.insert(item::SCP1344, category::SCP_ITEM);
            data.scp1344_use_time = Some(4.0);
            session.set_inventories(Inventories::new(data));
            let serial = session
                .inventories_mut()
                .unwrap()
                .give(1, item::SCP1344, 1, &players, &mut world, &mut server, 0.0)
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
                Some((serial, item::SCP1344))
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
                                (1, 10, 1, incarnation, u32::from(serial), item::SCP1344)
                            );
                            facts.lock().unwrap().push($phase);
                        })
                        .unwrap()
                }};
            }
            let _subscriptions = [
                watch!(ItemUseStarted, 17),
                watch!(ItemUseActivated, 18),
            ];
            let expect =
                |phases: &[u8]| assert_eq!(std::mem::take(&mut *facts.lock().unwrap()), phases);
            let [lo, hi] = serial.to_le_bytes();
            assert!(session.on_usable(1, &[0, lo, hi], &mut server, 2.0));
            session.drain_item_events(&mut server, &players);
            expect(&[17]);
            macro_rules! tick {
                ($now:expr, $phase:expr) => {{
                    session.simulation_now = $now;
                    session.update_visor(&players, &mut world, &mut server, $now);
                    assert_eq!(session.scp1344.active[&1].phase, $phase);
                    session.drain_item_events(&mut server, &players);
                }};
            }
            for (now, phase) in [
                (2.1, Phase::Using),
                (6.1, Phase::Equipping),
                (7.5, Phase::Activating),
                (12.6, Phase::Stabbing),
            ] {
                tick!(now, phase);
                assert_eq!(session.effects.intensity(1, Effect::Scp1344), 0);
                expect(&[]);
            }
            // First actual activation: the effect must be active before #18.
            tick!(12.7, Phase::Worn);
            assert_eq!(
                session.effects.intensity(1, Effect::Scp1344),
                u8::from(with_effect)
            );
            assert_eq!(
                session.effects.active(1, Effect::Scp1344, session.simulation_now),
                with_effect
            );
            // RED: with available effect, baseline emits [] instead of [18].
            expect(if with_effect { &[18] } else { &[] });
            tick!(12.8, Phase::Worn);
            expect(&[]);
            tick!(13.6, Phase::Worn);
            expect(&[]);
            assert_eq!(session.inventories().unwrap().current(1), None);

            if with_effect {
                // A genuine removal request and cancellation targets the same
                // worn visor. Returning to Worn is not a second use activation.
                assert!(session.start_visor_drop(
                    1, serial, &players, &mut world, &mut server, 14.0
                ));
                assert_eq!(session.scp1344.active[&1].phase, Phase::Removing);
                assert_eq!(
                    session.inventories().unwrap().current(1),
                    Some((serial, item::SCP1344))
                );
                session.drain_item_events(&mut server, &players);
                expect(&[]);
                assert!(session.on_usable(1, &[0, lo, hi], &mut server, 14.1));
                assert_eq!(session.scp1344.active[&1].phase, Phase::Canceling);
                session.drain_item_events(&mut server, &players);
                expect(&[]);
                tick!(14.7, Phase::Worn);
                assert!(session.effects.active(1, Effect::Scp1344, 14.7));
                assert_eq!(session.inventories().unwrap().current(1), None);
                expect(&[]);
                tick!(14.8, Phase::Worn);
                expect(&[]);
            }
        }
    }
}
