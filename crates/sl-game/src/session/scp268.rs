//! `Session` integration for `Scp268`: the usable request, the completed use that turns the
//! owner invisible, the fifteen second stopwatch, the personal cooldown and holstering.

use std::collections::HashMap;

use sl_net::{ConnectionId, MirrorServer, world::World};

use super::Session;
use crate::effects::Effect;
use crate::players::Players;

impl Session {
    /// `Scp268.ServerOnUsingCompleted`: `SetState(true)` enables `Invisible` and
    /// `ServerSetPersonalCooldown(120)`.
    fn on_scp268_worn(&mut self, conn: ConnectionId, players: &Players, world: &mut World) {
        self.effects.set_state(
            conn,
            Effect::Invisible,
            1,
            0.0,
            self.simulation_now,
            players,
            world,
        );
        self.scp268.start_cooldown(conn, self.simulation_now);
        // `Scp268.IsWorn = true` enables `WearableElements.Scp268Hat` on the server.
        if let Some(inv) = &mut self.inventories {
            inv.set_scp268_wearable(conn, true);
        }
    }

    /// `Scp268.SetState(false)`: the effect goes and a still held hat is holstered
    /// (`ServerSelectItem(0)`).
    pub(super) fn on_scp268_removed(
        &mut self,
        conn: ConnectionId,
        serial: u16,
        players: &Players,
        world: &mut World,
    ) {
        self.effects
            .disable(conn, Effect::Invisible, players, world);
        // `Scp268.SetState(false)` clears `IsWorn` and disables the hat wearable bit.
        if let Some(inv) = &mut self.inventories {
            inv.set_scp268_wearable(conn, false);
            if inv.current(conn).is_some_and(|(held, _)| held == serial) {
                inv.select_serial(conn, 0, players, world);
            }
        }
    }

    pub(super) fn unlock_scp268_use(&mut self, serial: u16) {
        if let Some(inv) = &mut self.inventories {
            inv.use_lock(serial, None);
        }
    }

    pub(super) fn cancel_scp268_use_for_drop(
        &mut self,
        conn: ConnectionId,
        server: &mut MirrorServer,
        now: f64,
    ) {
        if let Some(serial) = self.scp268.cancel_pre_worn_use(conn) {
            self.unlock_scp268_use(serial);
            self.dispatch_item_use_cancelled(conn, serial, crate::inventory::item::SCP268);
            self.broadcast_use(serial, false, server, now);
        }
    }

    /// `Scp268.EquipUpdate` and `OnHolstered` for every owner of the hat, every frame.
    pub(crate) fn update_scp268(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let held: HashMap<ConnectionId, (u16, i32)> = self
            .order
            .iter()
            .filter_map(|&c| Some((c, self.inventories.as_ref()?.current(c)?)))
            .collect();
        let invisible = self.effects.owners(Effect::Invisible, now);
        for event in
            self.scp268
                .advance_with_level_time(&held, &invisible, now, self.simulation_now)
        {
            match event {
                crate::scp268::Event::Worn(conn, serial) => {
                    self.unlock_scp268_use(serial);
                    self.on_scp268_worn(conn, players, world);
                    if let Some((serial, item_type)) =
                        self.inventories.as_ref().and_then(|inv| inv.current(conn))
                    {
                        if players.factory.effect_available(Effect::Invisible.script())
                            && self
                                .effects
                                .active(conn, Effect::Invisible, self.simulation_now)
                        {
                            self.dispatch_item_use_activated(conn, serial, item_type);
                        }
                        self.dispatch_item_use_completed(conn, serial, item_type);
                    }
                }
                crate::scp268::Event::Cancelled(conn, serial) => {
                    self.unlock_scp268_use(serial);
                    self.dispatch_item_use_cancelled(conn, serial, crate::inventory::item::SCP268);
                    self.broadcast_use(serial, false, server, now);
                }
                crate::scp268::Event::Removed(conn, serial) => {
                    self.on_scp268_removed(conn, serial, players, world);
                }
            }
        }
    }

    /// `Scp268.OnHolstered` on a role change or a disconnect.
    pub(crate) fn reset_scp268(
        &mut self,
        conn: ConnectionId,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        for event in self.scp268.reset(conn) {
            match event {
                crate::scp268::Event::Cancelled(_, serial) => {
                    self.unlock_scp268_use(serial);
                    self.broadcast_use(serial, false, server, now);
                }
                crate::scp268::Event::Removed(conn, serial) => {
                    self.on_scp268_removed(conn, serial, players, world);
                }
                crate::scp268::Event::Worn(..) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::{Inventories, ItemData, item};
    use crate::roles::role;
    use std::sync::{Arc, Mutex};

    fn tick(
        session: &mut Session,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        session.simulation_now = now;
        // The real owner substep and FIFO drain, without a network or scene.
        session.update_scp268(players, world, server, now);
        session.drain_item_events(server, players);
    }

    fn use_hat(
        session: &mut Session,
        server: &mut MirrorServer,
        serial: u16,
        start: bool,
        now: f64,
    ) {
        let [lo, hi] = serial.to_le_bytes();
        assert!(session.on_usable(1, &[u8::from(!start), lo, hi], server, now));
    }

    #[test]
    fn hat_use_emits_activation_only_after_effect_commit() {
        for with_effect in [true, false] {
            let mut session = super::super::view_yaw_tests::test_session();
            let mut players = Players::test_roster(&[(1, 10)]);
            if with_effect {
                players.factory = crate::player::PlayerFactory::test_stub_with_invisible_effect();
            }
            let mut world = World::new();
            let mut server = MirrorServer::new(sl_net::ServerConfig::default());
            session.on_player_added(1);
            session.roles.get_mut(&1).unwrap().role = role::CLASS_D;
            let incarnation = session.plugin_player_incarnation(1);
            assert_ne!(incarnation, 0);
            // Minimal local test shape; exact PB2 item_type 32 f32 timing bits only.
            // No room, network identity, or PB2 data-root admission is inferred.
            let items = serde_json::json!({"items": [{
                "item_type": item::SCP268, "script": "InventorySystem.Items.Usables.Scp268",
                "category": 6, "tier_flags": 290, "fields": {"Rarity": 2,
                    "UseTime": f32::from_bits(0x3FA66666) as f64,
                    "MaxCancellableTime": f32::from_bits(0x3F4CCCCD) as f64}
            }]});
            session.set_inventories(Inventories::new(
                ItemData::parse(&items.to_string()).unwrap(),
            ));
            let serial = session
                .inventories_mut()
                .unwrap()
                .give(1, item::SCP268, 1, &players, &mut world, &mut server, 0.0)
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
                Some((serial, item::SCP268))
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
                                (1, 10, 1, incarnation, u32::from(serial), item::SCP268)
                            );
                            facts.lock().unwrap().push($phase);
                        })
                        .unwrap()
                }};
            }
            let _subscriptions = [
                watch!(ItemUseStarted, 17),
                watch!(ItemUseActivated, 18),
                watch!(ItemUseCompleted, 19),
                watch!(ItemUseCancelled, 20),
            ];
            let expect =
                |phases: &[u8]| assert_eq!(std::mem::take(&mut *facts.lock().unwrap()), phases);
            use_hat(&mut session, &mut server, serial, true, 0.0);
            tick(&mut session, &players, &mut world, &mut server, 0.0);
            expect(&[17]);
            use_hat(&mut session, &mut server, serial, false, 0.3);
            tick(&mut session, &players, &mut world, &mut server, 0.3);
            expect(&[20]);
            assert_eq!(session.effects.intensity(1, Effect::Invisible), 0);
            tick(&mut session, &players, &mut world, &mut server, 1.4);
            expect(&[]);
            use_hat(&mut session, &mut server, serial, true, 2.0);
            tick(&mut session, &players, &mut world, &mut server, 2.0);
            expect(&[17]);
            assert_eq!(
                session.on_select_item(1, &[0, 0], &players, &mut world, &mut server, 2.3),
                None
            );
            assert_eq!(
                session.inventories().unwrap().current(1),
                Some((serial, item::SCP268))
            );
            assert!(!session.inventories().unwrap().allow_dropping(serial));
            tick(&mut session, &players, &mut world, &mut server, 2.3);
            expect(&[]);
            use_hat(&mut session, &mut server, serial, false, 2.3);
            tick(&mut session, &players, &mut world, &mut server, 2.3);
            expect(&[20]);
            assert_eq!(session.effects.intensity(1, Effect::Invisible), 0);
            // After a successful cancellation, stock AllowHolster permits the
            // previously rejected deselection. This also makes the next selection real.
            assert_eq!(
                session.on_select_item(1, &[0, 0], &players, &mut world, &mut server, 2.4),
                Some((0, -1))
            );
            assert_eq!(
                session.on_select_item(
                    1,
                    &serial.to_le_bytes(),
                    &players,
                    &mut world,
                    &mut server,
                    3.0
                ),
                Some((serial, item::SCP268))
            );
            use_hat(&mut session, &mut server, serial, true, 3.0);
            tick(&mut session, &players, &mut world, &mut server, 3.0);
            expect(&[17]);
            use_hat(&mut session, &mut server, serial, true, 3.2);
            tick(&mut session, &players, &mut world, &mut server, 4.2);
            expect(&[]);
            assert_eq!(session.effects.intensity(1, Effect::Invisible), 0);
            tick(&mut session, &players, &mut world, &mut server, 4.4);
            assert_eq!(
                session.effects.intensity(1, Effect::Invisible),
                u8::from(with_effect)
            );
            assert_eq!(
                session.inventories().unwrap().current(1),
                Some((serial, item::SCP268))
            );
            assert!(session.scp268.is_worn(1));
            assert!(session.inventories().unwrap().allow_holster(serial));
            assert!((session.scp268.cooldown(1, 4.4) - 120.0).abs() < 1e-10);
            // RED: with available Invisible, baseline emits [19] instead of [18,19].
            // Missing effect must never create a phantom activation; completion stays unchanged.
            expect(if with_effect { &[18, 19] } else { &[19] });
            tick(&mut session, &players, &mut world, &mut server, 4.4);
            expect(&[]);
            tick(&mut session, &players, &mut world, &mut server, 20.0);
            expect(&[]);
            assert_eq!(session.effects.intensity(1, Effect::Invisible), 0);
            assert!(!session.scp268.is_worn(1));
            assert!(session.inventory_items(1).contains(&(serial, item::SCP268)));

            if with_effect {
                // The exact cleanup function called by Session's role-change path.
                assert_eq!(
                    session.on_select_item(
                        1,
                        &serial.to_le_bytes(),
                        &players,
                        &mut world,
                        &mut server,
                        130.0
                    ),
                    Some((serial, item::SCP268))
                );
                use_hat(&mut session, &mut server, serial, true, 130.0);
                tick(&mut session, &players, &mut world, &mut server, 130.0);
                expect(&[17]);
                session.reset_scp268(1, &players, &mut world, &mut server, 130.2);
                tick(&mut session, &players, &mut world, &mut server, 132.0);
                expect(&[]);
                assert!(!session.scp268.is_worn(1));
                assert_eq!(session.effects.intensity(1, Effect::Invisible), 0);

                // Worn commits in the normal module, but delivery waits in the FIFO.
                // Disconnect and replace the actual Session incarnation before draining.
                use_hat(&mut session, &mut server, serial, true, 133.0);
                tick(&mut session, &players, &mut world, &mut server, 133.0);
                expect(&[17]);
                session.simulation_now = 134.4;
                session.update_scp268(&players, &mut world, &mut server, 134.4);
                assert!(session.scp268.is_worn(1));
                assert_eq!(session.effects.intensity(1, Effect::Invisible), 1);
                expect(&[]);
                session.on_disconnected(1, Some(10));
                session.on_player_added(1);
                assert_ne!(session.plugin_player_incarnation(1), incarnation);
                let replacement = Players::test_roster(&[(1, 99)]);
                session.drain_item_events(&mut server, &replacement);
                expect(&[]);
            }
        }
    }
}
