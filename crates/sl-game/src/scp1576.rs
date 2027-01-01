//! `Scp1576Item`: the headset's four second use, the thirty second transmission that follows
//! it, the item cooldown and `Scp1576Item.ValidatedReceivers`.

use std::collections::{HashMap, HashSet};

use mirror_proto::{NetworkReader, NetworkWriter, ReadError, message_id, pack};
use sl_net::ConnectionId;

use crate::geometry::sqr_distance;
use crate::inventory::item;

pub const COOLDOWN: &str = "InventorySystem.Items.Usables.ItemCooldownMessage";

/// `Scp1576Item.TransmissionDuration`.
pub const TRANSMISSION_DURATION: f64 = 30.0;
/// `Scp1576Item.UseCooldown`.
pub const USE_COOLDOWN: f32 = 120.0;
/// `Scp1576Item.SqrAudibleRange`: the receiver check compares squared distances against it.
pub const SQR_AUDIBLE_RANGE: f32 = 110.0;
/// `Scp1576Item.ServerOnUsingCompleted`: `Effect.ServerSetState(1, 32f)`.
pub const EFFECT_DURATION: f32 = 32.0;
/// `Scp1576Item.EquipUpdate` ignores the first 1.1 s of a use (`HornReturnDelay`).
pub const WARNING_GATE: f64 = 1.1;
const HORN_RETURN_SPEED: f32 = 0.4;
pub(crate) const PICKUP: &str = "InventorySystem.Items.Usables.Scp1576.Scp1576Pickup";
pub(crate) const PICKUP_HORN: &str = "_syncHorn";

/// Server-owned horn position survives retirement of the current use.
#[derive(Clone, Copy, Default)]
pub(crate) struct Horn(f32);

impl Horn {
    pub(crate) fn from_pickup(value: u8) -> Self {
        Self(f32::from(value) / 255.0)
    }

    pub(crate) fn pickup_byte(self) -> u8 {
        (self.0 * 255.0).round_ties_even().clamp(0.0, 255.0) as u8
    }

    pub(crate) fn apply(&mut self, movement: HornMotion) {
        self.0 = match movement {
            HornMotion::Retract(dt) => (self.0 - dt * HORN_RETURN_SPEED).max(0.0),
            HornMotion::Position(pos) => pos.clamp(0.0, 1.0),
        };
    }
}

pub(crate) enum HornMotion {
    Retract(f32),
    Position(f32),
}
/// `Scp1576Item.WarningDuration`: the spectator warning starts this long before the use ends.
pub const WARNING_DURATION: f64 = 2.0;

/// `Scp1576SpectatorWarningHandler.SpectatorWarningMessage`.
pub const WARNING: &str =
    "InventorySystem.Items.Usables.Scp1576.Scp1576SpectatorWarningHandler+SpectatorWarningMessage";

/// `SpectatorWarningMessage`: a one-byte `IsStop` flag.
pub fn spectator_warning_message(is_stop: bool) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_bool(is_stop);
    pack(message_id(WARNING), w.as_bytes())
}

/// `ItemCooldownMessage`: how long the item stays on cooldown in the owner's drawer.
pub fn cooldown_message(serial: u16, remaining: f32) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u16(serial).write_f32(remaining);
    pack(message_id(COOLDOWN), w.as_bytes())
}

/// What the session does for the module between updates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// `ServerOnUsingCompleted`: the effect comes on for `EFFECT_DURATION`.
    Transmitting(ConnectionId),
    /// `ServerStopTransmitting`: disable the effect, broadcast the cancel and start the
    /// cooldown.
    Stop(ConnectionId, u16),
    /// `Scp1576SpectatorWarningHandler.TriggerStart` sent a start warning to spectators.
    WarningStart(u16),
    /// The scheduled `SpectatorWarningMessage` with `IsStop = true`.
    WarningStop,
}

/// What the sender has to do with a `StatusMessage` it sent for the headset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Request {
    /// `StatusMessage.StatusType.Start` accepted: broadcast it like any other use.
    Start(u16),
    /// `UsableItemsController.GetCooldown` is still positive: only the sender gets
    /// `ItemCooldownMessage`, and nothing starts.
    Cooldown(u16, f32),
}

#[derive(Clone, Copy)]
struct Use {
    serial: u16,
    start: f64,
    /// The use completed and the effect is on.
    transmitting: bool,
    /// A cancel request arrived after the use completed (`ServerValidateCancelRequest`).
    stopping: bool,
    /// `Scp1576Item._startWarningTriggered`.
    warning_triggered: bool,
}

/// One `ReferenceHub` as `Scp1576Item.RevalidateReceivers` sees it.
#[derive(Clone, Copy, Debug)]
pub struct Hub {
    pub conn: ConnectionId,
    /// `ReferenceHub.IsAlive`.
    pub alive: bool,
    /// `IFpcRole`: humans and the first person SCPs.
    pub fpc: bool,
    pub position: [f32; 3],
    /// `CustomPlayerEffects.Scp1576.IsEnabled`.
    pub transmitting: bool,
}

#[derive(Default)]
pub struct Scp1576 {
    /// `UseTime` from the item template.
    use_time: f64,
    uses: HashMap<ConnectionId, Use>,
    /// `UsableItemsController.GlobalItemCooldowns`, by item serial.
    cooldowns: HashMap<u16, f64>,
    /// `Scp1576Item.ValidatedReceivers`.
    receivers: HashSet<ConnectionId>,
    /// `Scp1576SpectatorWarningHandler.CurrentlyUsed`: one entry per warned serial.
    warning_serials: HashSet<u16>,
    /// `Scp1576SpectatorWarningHandler._stopSoundScheduled`.
    warning_stop_pending: bool,
}

impl Scp1576 {
    pub(crate) fn is_using_serial(&self, conn: ConnectionId, serial: u16) -> bool {
        self.uses.get(&conn).is_some_and(|usage| usage.serial == serial)
    }

    pub fn configure(&mut self, use_time: f64) {
        self.use_time = use_time;
    }

    pub fn use_time(&self) -> f64 {
        self.use_time
    }

    pub fn is_receiver(&self, conn: ConnectionId) -> bool {
        self.receivers.contains(&conn)
    }

    /// `UsableItemsController.GetCooldown` subtracts `Time.timeSinceLevelLoad`.
    pub fn cooldown(&self, serial: u16, level_now: f64) -> f64 {
        self.equip_cooldown(serial, level_now).max(0.0)
    }

    /// Stock OnEquipped sends the signed level-time difference, even after expiry.
    pub(crate) fn equip_cooldown(&self, serial: u16, level_now: f64) -> f64 {
        self.cooldowns.get(&serial).copied().unwrap_or_default() - level_now
    }

    /// `UsableItem.ServerSetGlobalItemCooldown` stores a deadline in level time.
    pub fn start_cooldown(&mut self, serial: u16, level_now: f64) {
        self.cooldowns
            .insert(serial, level_now + f64::from(USE_COOLDOWN));
    }

    /// `UsableItemsController.ServerReceivedStatus` for a held headset.
    pub fn request(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        held: Option<(u16, i32)>,
        now: f64,
    ) -> Result<Option<Request>, ReadError> {
        self.request_with_level_time(conn, payload, held, now, now)
    }

    /// Keep the item's stopwatch separate from the global cooldown's level clock.
    pub(crate) fn request_with_level_time(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        held: Option<(u16, i32)>,
        now: f64,
        level_now: f64,
    ) -> Result<Option<Request>, ReadError> {
        let mut r = NetworkReader::new(payload);
        let status = r.read_u8()?;
        let serial = r.read_u16()?;
        if r.remaining() != 0 || status > 1 {
            return Ok(None);
        }
        let Some((serial, _)) = held.filter(|(s, t)| *s == serial && *t == item::SCP1576) else {
            return Ok(None);
        };
        match status {
            // ServerValidateStartRequest: one use at a time, then the global cooldown.
            0 => {
                if self.uses.contains_key(&conn) {
                    return Ok(None);
                }
                let remaining = self.cooldown(serial, level_now);
                if remaining > 0.0 {
                    return Ok(Some(Request::Cooldown(serial, remaining as f32)));
                }
                self.uses.insert(
                    conn,
                    Use {
                        serial,
                        start: now,
                        transmitting: false,
                        stopping: false,
                        warning_triggered: false,
                    },
                );
                Ok(Some(Request::Start(serial)))
            }
            // MaxCancellableTime is 0: the use cannot be cancelled. A cancel after it
            // completed stops the transmission (ServerValidateCancelRequest).
            1 => {
                if let Some(use_) = self.uses.get_mut(&conn)
                    && use_.serial == serial
                    && use_.transmitting
                {
                    use_.stopping = true;
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    /// `Scp1576SpectatorWarningHandler.TriggerStart`: the warning sound starts only when the
    /// first serial enters the window; overlapping uses are still tracked for the stop.
    fn trigger_start(
        warning_serials: &mut HashSet<u16>,
        stop_pending: &mut bool,
        serial: u16,
    ) -> Option<Event> {
        *stop_pending = false;
        let first = warning_serials.is_empty();
        warning_serials.insert(serial);
        first.then_some(Event::WarningStart(serial))
    }

    /// `Scp1576SpectatorWarningHandler.TriggerStop`: schedule the stop sound once the last
    /// serial leaves the set. The sound itself is sent from the next update.
    fn trigger_stop(warning_serials: &mut HashSet<u16>, stop_pending: &mut bool, serial: u16) {
        if warning_serials.remove(&serial) {
            *stop_pending = warning_serials.is_empty();
        }
    }

    /// `Scp1576Item.EquipUpdate` / `OnHolstered`: the use completes into the effect, and the
    /// transmission ends after `TransmissionDuration` or when the item leaves the hands.
    pub fn advance(&mut self, held: &HashMap<ConnectionId, (u16, i32)>, now: f64) -> Vec<Event> {
        self.advance_with_horn(held, now, 0.0, |_, _| {})
    }

    pub(crate) fn advance_with_horn(
        &mut self,
        held: &HashMap<ConnectionId, (u16, i32)>,
        now: f64,
        delta_time: f32,
        mut update_horn: impl FnMut(u16, HornMotion),
    ) -> Vec<Event> {
        let mut out = Vec::new();
        // StaticUnityMethods.OnUpdate sends a scheduled stop on the following frame.
        if std::mem::take(&mut self.warning_stop_pending) {
            out.push(Event::WarningStop);
        }
        for (&conn, u) in &mut self.uses {
            let elapsed = now - u.start;
            let equipped = held.get(&conn) == Some(&(u.serial, item::SCP1576));
            let complete_at = self.use_time + TRANSMISSION_DURATION;
            // EquipUpdate changes the held horn only. Manual cancellation and holstering
            // keep its last position; natural expiry puts it at 1 before stopping.
            if !u.stopping && equipped && elapsed >= f64::from(WARNING_GATE as f32) {
                let movement = if elapsed >= complete_at {
                    HornMotion::Position(1.0)
                } else if elapsed >= self.use_time {
                    HornMotion::Position((elapsed - self.use_time) as f32 / complete_at as f32)
                } else {
                    HornMotion::Retract(delta_time)
                };
                update_horn(u.serial, movement);
            }
            let stop = u.stopping || !equipped || (u.transmitting && now >= u.start + complete_at);
            if stop {
                Self::trigger_stop(
                    &mut self.warning_serials,
                    &mut self.warning_stop_pending,
                    u.serial,
                );
                out.push(Event::Stop(conn, u.serial));
                continue;
            }
            if !u.warning_triggered
                && elapsed >= WARNING_GATE
                && elapsed < self.use_time
                && self.use_time - elapsed < WARNING_DURATION
            {
                u.warning_triggered = true;
                if let Some(event) = Self::trigger_start(
                    &mut self.warning_serials,
                    &mut self.warning_stop_pending,
                    u.serial,
                ) {
                    out.push(event);
                }
            }
            if !u.transmitting && elapsed >= self.use_time {
                u.transmitting = true;
                out.push(Event::Transmitting(conn));
            }
        }
        for event in &out {
            if let Event::Stop(conn, _) = *event {
                self.uses.remove(&conn);
            }
        }
        out
    }

    /// `OnHolstered` on a role change or a disconnect: the running stopwatch stops the
    /// transmission, so the use comes back as a `Stop` for the caller to apply.
    pub fn reset(&mut self, conn: ConnectionId) -> Option<Event> {
        self.uses.remove(&conn).map(|use_| {
            Self::trigger_stop(
                &mut self.warning_serials,
                &mut self.warning_stop_pending,
                use_.serial,
            );
            Event::Stop(conn, use_.serial)
        })
    }

    /// Drop the cached receiver membership when a connection leaves.
    pub(crate) fn forget_receiver(&mut self, conn: ConnectionId) {
        self.receivers.remove(&conn);
    }

    /// `Scp1576Item.RevalidateReceivers`, run every frame by `StaticUnityMethods.OnUpdate`.
    pub fn revalidate(&mut self, hubs: &[Hub]) {
        self.receivers.clear();
        let active: Vec<[f32; 3]> = hubs
            .iter()
            .filter(|h| h.fpc && h.transmitting)
            .map(|h| h.position)
            .collect();
        if active.is_empty() {
            return;
        }
        for hub in hubs {
            if !hub.fpc {
                // A living non-FPC hub (SCP-079) always hears a transmission.
                if hub.alive {
                    self.receivers.insert(hub.conn);
                }
                continue;
            }
            if active
                .iter()
                .any(|position| sqr_distance(hub.position, *position) <= SQR_AUDIBLE_RANGE)
            {
                self.receivers.insert(hub.conn);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_horn_moves_only_in_its_authored_use_phases() {
        let mut module = Scp1576::default();
        module.configure(4.0);
        let held = HashMap::from([(1, (9, item::SCP1576))]);
        let mut horn = Horn::from_pickup(204);
        let advance = |module: &mut Scp1576, horn: &mut Horn, now, dt| {
            module.advance_with_horn(&held, now, dt, |serial, movement| {
                assert_eq!(serial, 9);
                horn.apply(movement);
            })
        };
        let request = |status| [status, 9, 0];
        module
            .request(1, &request(0), held.get(&1).copied(), 0.0)
            .unwrap();
        advance(&mut module, &mut horn, 1.09, 0.1);
        assert_eq!(horn.pickup_byte(), 204);
        advance(&mut module, &mut horn, 1.2, 0.5);
        assert_eq!(horn.pickup_byte(), 153);
        advance(&mut module, &mut horn, 4.0, 0.01);
        assert_eq!(horn.pickup_byte(), 0);
        advance(&mut module, &mut horn, 21.0, 0.01);
        assert_eq!(horn.pickup_byte(), 128); // RoundToInt ties to even.
        module
            .request(1, &request(1), held.get(&1).copied(), 21.1)
            .unwrap();
        advance(&mut module, &mut horn, 21.1, 0.1);
        assert_eq!(horn.pickup_byte(), 128);
        module
            .request(1, &request(0), held.get(&1).copied(), 30.0)
            .unwrap();
        advance(&mut module, &mut horn, 34.0, 0.01);
        advance(&mut module, &mut horn, 64.0, 0.01);
        assert_eq!(horn.pickup_byte(), 255);
    }

    fn hubs() -> Vec<Hub> {
        vec![
            Hub {
                conn: 1,
                alive: true,
                fpc: true,
                position: [0.0; 3],
                transmitting: true,
            },
            Hub {
                conn: 2,
                alive: true,
                fpc: true,
                position: [10.0, 0.0, 0.0],
                transmitting: false,
            },
            Hub {
                conn: 3,
                alive: true,
                fpc: true,
                position: [20.0, 0.0, 0.0],
                transmitting: false,
            },
            Hub {
                conn: 4,
                alive: true,
                fpc: false,
                position: [500.0, 0.0, 0.0],
                transmitting: false,
            },
        ]
    }

    fn request(serial: u16, start: bool) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        w.write_u8(if start { 0 } else { 1 }).write_u16(serial);
        w.into_bytes()
    }

    #[test]
    fn receivers_need_an_active_headset_and_its_range() {
        let mut module = Scp1576::default();
        module.revalidate(&hubs());
        assert!(module.is_receiver(1));
        // SQR_AUDIBLE_RANGE is 110 square units, so 10 metres in, 20 metres out.
        assert!(module.is_receiver(2));
        assert!(!module.is_receiver(3));
        // SCP-079 has no first person body and is always a receiver while alive.
        assert!(module.is_receiver(4));
        // Without a transmitting hub the set is empty, non-FPC hubs included.
        let mut idle = hubs();
        idle[0].transmitting = false;
        module.revalidate(&idle);
        assert!(!module.is_receiver(4));
        assert!(!module.is_receiver(1));
    }

    #[test]
    fn use_completion_transmission_and_cooldown_follow_the_item() {
        let mut module = Scp1576::default();
        module.configure(4.0);
        let held = HashMap::from([(1, (7, item::SCP1576))]);
        assert_eq!(
            module.request(1, &request(7, true), held.get(&1).copied(), 0.0),
            Ok(Some(Request::Start(7)))
        );
        // One use at a time, and an unknown status byte is ignored.
        assert_eq!(
            module.request(1, &request(7, true), held.get(&1).copied(), 1.0),
            Ok(None)
        );
        assert_eq!(
            module.request(1, &[2, 7, 0], held.get(&1).copied(), 1.0),
            Ok(None)
        );
        // The 0 second MaxCancellableTime rejects the cancel during the use.
        assert_eq!(
            module.request(1, &request(7, false), held.get(&1).copied(), 2.0),
            Ok(None)
        );
        assert_eq!(module.advance(&held, 2.0), vec![]);
        assert_eq!(
            module.advance(&held, 4.1),
            vec![Event::Transmitting(1)],
            "the use completes at UseTime"
        );
        // The transmission lasts TransmissionDuration from the use start.
        assert_eq!(module.advance(&held, 33.9), vec![]);
        assert_eq!(module.advance(&held, 34.0), vec![Event::Stop(1, 7)]);
        assert_eq!(module.advance(&held, 40.0), vec![]);
        assert_eq!(module.cooldown(7, 40.0), 0.0);
        // The session applies the cooldown when it handles the stop.
        module.start_cooldown(7, 34.0);
        assert_eq!(module.cooldown(7, 34.0), 120.0);
        assert_eq!(module.cooldown(7, 154.0), 0.0);
        // The sender is told how long the cooldown still runs.
        assert_eq!(
            module.request(1, &request(7, true), held.get(&1).copied(), 41.0),
            Ok(Some(Request::Cooldown(7, 113.0)))
        );
        assert_eq!(
            module.request(1, &request(7, true), held.get(&1).copied(), 160.0),
            Ok(Some(Request::Start(7)))
        );
    }

    #[test]
    fn a_cancel_after_the_use_stops_the_transmission_and_holstering_stops_it_too() {
        let mut module = Scp1576::default();
        module.configure(4.0);
        let held = HashMap::from([(1, (9, item::SCP1576))]);
        module
            .request(1, &request(9, true), held.get(&1).copied(), 0.0)
            .unwrap();
        module.advance(&held, 4.1);
        // A cancel once the use completed stops the transmission.
        assert_eq!(
            module.request(1, &request(9, false), held.get(&1).copied(), 5.0),
            Ok(None)
        );
        assert_eq!(module.advance(&held, 5.0), vec![Event::Stop(1, 9)]);
        // Holstering during the use stops it as well (OnHolstered checks the stopwatch).
        module
            .request(1, &request(9, true), held.get(&1).copied(), 200.0)
            .unwrap();
        assert_eq!(
            module.advance(&HashMap::new(), 201.0),
            vec![Event::Stop(1, 9)]
        );
    }

    #[test]
    fn spectator_warning_opens_before_the_use_ends_and_stops_on_the_next_update() {
        let mut module = Scp1576::default();
        module.configure(4.0);
        let held = HashMap::from([(1, (7, item::SCP1576))]);
        module
            .request(1, &request(7, true), held.get(&1).copied(), 0.0)
            .unwrap();
        // Before the 1.1 s gate and before UseTime - WarningDuration nothing is sent.
        assert_eq!(module.advance(&held, 1.0), vec![]);
        assert_eq!(module.advance(&held, 2.0), vec![]);
        assert_eq!(module.advance(&held, 2.1), vec![Event::WarningStart(7)]);
        assert_eq!(module.advance(&held, 3.0), vec![]);
        assert_eq!(module.advance(&held, 4.1), vec![Event::Transmitting(1)]);
        assert_eq!(module.advance(&held, 34.0), vec![Event::Stop(1, 7)]);
        assert_eq!(module.advance(&held, 34.1), vec![Event::WarningStop]);
    }

    #[test]
    fn overlapping_headsets_start_once_and_stop_with_the_last_serial() {
        let mut module = Scp1576::default();
        module.configure(4.0);
        let held = HashMap::from([(1, (7, item::SCP1576)), (2, (8, item::SCP1576))]);
        for conn in [1, 2] {
            module
                .request(
                    conn,
                    &request(held.get(&conn).unwrap().0, true),
                    held.get(&conn).copied(),
                    0.0,
                )
                .unwrap();
        }
        // TriggerStart only broadcasts when the set was empty; both serials are tracked.
        let events = module.advance(&held, 2.1);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, Event::WarningStart(_)))
                .count(),
            1
        );
        let one = HashMap::from([(2, (8, item::SCP1576))]);
        let events = module.advance(&one, 34.0);
        assert!(events.contains(&Event::Stop(1, 7)));
        assert!(!events.contains(&Event::WarningStop));
        let events = module.advance(&HashMap::new(), 34.1);
        assert!(events.contains(&Event::Stop(2, 8)));
        assert!(!events.contains(&Event::WarningStop));
        assert_eq!(
            module.advance(&HashMap::new(), 34.2),
            vec![Event::WarningStop]
        );
    }
}
