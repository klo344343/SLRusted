//! `Scp268`: the wearable hat whose completed use turns its owner invisible for fifteen
//! seconds, then deselects the hat and puts it on a two minute personal cooldown.
//!
//! `Scp268` derives from `UsableItem` (not `Consumable`), so the use does not remove the item;
//! the session applies the events to the effects controller and the inventory.

use std::collections::HashMap;

use mirror_proto::{NetworkReader, NetworkWriter, ReadError, message_id, pack};
use sl_net::ConnectionId;

use crate::inventory::item;

/// `ItemCooldownMessage`.
pub const COOLDOWN: &str = "InventorySystem.Items.Usables.ItemCooldownMessage";

/// `Scp268.InvisibilityTime`.
pub const INVISIBILITY_TIME: f64 = 15.0;
/// `Scp268.CooldownTime`.
pub const COOLDOWN_TIME: f32 = 120.0;

/// `ItemCooldownMessage`: the remaining personal cooldown of a serial.
pub fn cooldown_message(serial: u16, remaining: f32) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u16(serial).write_f32(remaining);
    pack(message_id(COOLDOWN), w.as_bytes())
}

/// What the sender has to do with a `StatusMessage` it sent for the hat.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Request {
    /// `StatusMessage.StatusType.Start` accepted: broadcast it like any other use.
    Start(u16),
    /// `StatusMessage.StatusType.Cancel` accepted: the use stops.
    Cancel(u16),
    /// `UsableItemsController.GetCooldown` is still positive: only the sender gets
    /// `ItemCooldownMessage`, and nothing starts.
    Cooldown(u16, f32),
}

/// What the session does for the module between updates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// `ServerOnUsingCompleted`: `SetState(true)` starts the invisibility and the cooldown.
    Worn(ConnectionId, u16),
    /// `OnUsingCancelled`: the use stopped before it completed.
    Cancelled(ConnectionId, u16),
    /// `SetState(false)`: the effect goes and a held hat is holstered.
    Removed(ConnectionId, u16),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Use {
    serial: u16,
    started_at_level_time: f64,
}

/// The `IsWorn` flag together with the `_stopwatch` of the invisibility.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Worn {
    pub serial: u16,
    pub started: f64,
}

#[derive(Default)]
pub struct Scp268 {
    /// `UsableItem.UseTime` from the item template.
    use_time: f64,
    /// `UsableItem.MaxCancellableTime` from the item template.
    cancel_time: f64,
    /// `PlayerHandler.CurrentUsable`: the use in progress (`IsUsing`).
    uses: HashMap<ConnectionId, Use>,
    /// `_isWorn` and the elapsed invisibility.
    worn: HashMap<ConnectionId, Worn>,
    /// `PlayerHandler.PersonalCooldowns` for the hat.
    cooldowns: HashMap<ConnectionId, f64>,
}

impl Scp268 {
    pub(crate) fn is_using_serial(&self, conn: ConnectionId, serial: u16) -> bool {
        self.uses.get(&conn).is_some_and(|usage| usage.serial == serial)
    }

    pub fn configure(&mut self, use_time: f64, cancel_time: f64) {
        self.use_time = use_time;
        self.cancel_time = cancel_time;
    }

    pub fn is_worn(&self, conn: ConnectionId) -> bool {
        self.worn.contains_key(&conn)
    }

    /// A forced inventory drop bypasses ordinary AllowDropping, but resets the active use.
    pub(crate) fn cancel_pre_worn_use(&mut self, conn: ConnectionId) -> Option<u16> {
        self.uses.remove(&conn).map(|using| using.serial)
    }

    /// Retire only the holstered hat; the owner's personal cooldown is independent.
    pub(crate) fn remove_worn_on_holster(&mut self, conn: ConnectionId, serial: u16) -> bool {
        if self
            .worn
            .get(&conn)
            .is_some_and(|worn| worn.serial == serial)
        {
            self.worn.remove(&conn);
            return true;
        }
        false
    }

    /// `UsableItemsController.GetCooldown`: the remaining personal cooldown, in seconds.
    pub fn cooldown(&self, conn: ConnectionId, level_now: f64) -> f64 {
        self.equip_cooldown(conn, level_now).max(0.0)
    }

    /// Stock OnEquipped sends the signed level-time difference, even after expiry.
    pub(crate) fn equip_cooldown(&self, conn: ConnectionId, level_now: f64) -> f64 {
        self.cooldowns.get(&conn).copied().unwrap_or_default() - level_now
    }

    /// `ServerSetPersonalCooldown` adds the duration to `Time.timeSinceLevelLoad`.
    pub fn start_cooldown(&mut self, conn: ConnectionId, level_now: f64) {
        self.cooldowns
            .insert(conn, level_now + f64::from(COOLDOWN_TIME));
    }

    /// `UsableItemsController.ServerReceivedStatus` for a held hat.
    pub fn request(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        held: Option<(u16, i32)>,
        level_now: f64,
    ) -> Result<Option<Request>, ReadError> {
        let mut r = NetworkReader::new(payload);
        let status = r.read_u8()?;
        let serial = r.read_u16()?;
        if r.remaining() != 0 || status > 1 {
            return Ok(None);
        }
        let Some((serial, _)) = held.filter(|(s, t)| *s == serial && *t == item::SCP268) else {
            return Ok(None);
        };
        match status {
            // `ServerValidateStartRequest`: one use at a time, then the personal cooldown.
            0 => {
                if self.uses.contains_key(&conn) {
                    return Ok(None);
                }
                let remaining = self.cooldown(conn, level_now);
                if remaining > 0.0 {
                    return Ok(Some(Request::Cooldown(serial, remaining as f32)));
                }
                self.uses.insert(
                    conn,
                    Use {
                        serial,
                        started_at_level_time: level_now,
                    },
                );
                Ok(Some(Request::Start(serial)))
            }
            // `MaxCancellableTime` bounds the cancel window.
            1 => match self.uses.get(&conn) {
                Some(use_)
                    if use_.serial == serial
                        && level_now < use_.started_at_level_time + self.cancel_time =>
                {
                    self.uses.remove(&conn);
                    Ok(Some(Request::Cancel(serial)))
                }
                _ => Ok(None),
            },
            _ => Ok(None),
        }
    }

    /// Advance with one shared clock, when simulation time and wall time coincide.
    pub fn advance(
        &mut self,
        held: &HashMap<ConnectionId, (u16, i32)>,
        invisible: &[ConnectionId],
        now: f64,
    ) -> Vec<Event> {
        self.advance_with_level_time(held, invisible, now, now)
    }

    /// The usable controller completes the use in level time. Only the worn
    /// item's own stopwatch (`Scp268.EquipUpdate`) measures wall time.
    pub(crate) fn advance_with_level_time(
        &mut self,
        held: &HashMap<ConnectionId, (u16, i32)>,
        invisible: &[ConnectionId],
        now: f64,
        level_now: f64,
    ) -> Vec<Event> {
        let mut out = Vec::new();
        for (&conn, worn) in &self.worn {
            let expired = now >= worn.started + INVISIBILITY_TIME;
            let holstered = held.get(&conn) != Some(&(worn.serial, item::SCP268));
            if expired || holstered || !invisible.contains(&conn) {
                out.push(Event::Removed(conn, worn.serial));
            }
        }
        for event in &out {
            if let Event::Removed(conn, _) = *event {
                self.worn.remove(&conn);
            }
        }
        for (&conn, use_) in &self.uses {
            if held.get(&conn) != Some(&(use_.serial, item::SCP268)) {
                out.push(Event::Cancelled(conn, use_.serial));
                continue;
            }
            if level_now >= use_.started_at_level_time + self.use_time {
                self.worn.insert(
                    conn,
                    Worn {
                        serial: use_.serial,
                        started: now,
                    },
                );
                out.push(Event::Worn(conn, use_.serial));
            }
        }
        for event in &out {
            if let Event::Cancelled(conn, _) | Event::Worn(conn, _) = *event {
                self.uses.remove(&conn);
            }
        }
        out
    }

    /// `OnHolstered` on a role change or a disconnect, which also clears `PersonalCooldowns`
    /// (`PlayerHandler.ResetAll`).
    pub fn reset(&mut self, conn: ConnectionId) -> Vec<Event> {
        self.cooldowns.remove(&conn);
        let mut out = Vec::new();
        if let Some(worn) = self.worn.remove(&conn) {
            out.push(Event::Removed(conn, worn.serial));
        }
        if let Some(use_) = self.uses.remove(&conn) {
            out.push(Event::Cancelled(conn, use_.serial));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(serial: u16, start: bool) -> Vec<u8> {
        let mut w = NetworkWriter::new();
        w.write_u8(if start { 0 } else { 1 }).write_u16(serial);
        w.into_bytes()
    }

    #[test]
    fn the_use_wears_the_hat_and_the_hat_is_on_cooldown() {
        let mut module = Scp268::default();
        module.configure(1.3, 0.8);
        let held = HashMap::from([(1, (4, item::SCP268))]);
        assert_eq!(
            module.request(1, &request(4, true), held.get(&1).copied(), 0.0),
            Ok(Some(Request::Start(4)))
        );
        // One use at a time.
        assert_eq!(
            module.request(1, &request(4, true), held.get(&1).copied(), 0.1),
            Ok(None)
        );
        assert_eq!(module.advance(&held, &[1], 1.2), vec![]);
        assert_eq!(
            module.advance(&held, &[1], 1.3),
            vec![Event::Worn(1, 4)],
            "the use completes at UseTime"
        );
        assert!(module.is_worn(1));
        module.start_cooldown(1, 1.3);
        assert_eq!(module.cooldown(1, 1.3), 120.0);
        assert_eq!(module.cooldown(1, 121.3), 0.0);
        // Still on cooldown: the sender only gets the remaining time.
        assert_eq!(
            module.request(1, &request(4, true), held.get(&1).copied(), 2.0),
            Ok(Some(Request::Cooldown(4, 119.3)))
        );
        // The invisibility lasts fifteen seconds from the completed use.
        assert_eq!(module.advance(&held, &[1], 16.2), vec![]);
        // Starting again needs the cooldown to run out.
        assert_eq!(
            module.request(1, &request(4, true), held.get(&1).copied(), 121.4),
            Ok(Some(Request::Start(4)))
        );
    }

    #[test]
    fn the_invisibility_ends_when_the_hat_is_holstered_or_the_effect_drops() {
        let mut module = Scp268::default();
        module.configure(1.3, 0.8);
        let held = HashMap::from([(1, (4, item::SCP268))]);
        module
            .request(1, &request(4, true), held.get(&1).copied(), 0.0)
            .unwrap();
        assert_eq!(module.advance(&held, &[1], 1.3), vec![Event::Worn(1, 4)]);
        // The stopwatch runs out fifteen seconds in.
        assert!(module.is_worn(1));
        assert_eq!(
            module.advance(&held, &[1], 16.3),
            vec![Event::Removed(1, 4)]
        );
        // A hat that leaves the hands stops the invisibility right away.
        module
            .request(1, &request(4, true), held.get(&1).copied(), 200.0)
            .unwrap();
        module.advance(&held, &[1], 201.3);
        assert_eq!(
            module.advance(&HashMap::new(), &[1], 202.0),
            vec![Event::Removed(1, 4)]
        );
        // An effect disabled by something else stops it too.
        module
            .request(1, &request(4, true), held.get(&1).copied(), 400.0)
            .unwrap();
        module.advance(&held, &[1], 401.3);
        assert_eq!(
            module.advance(&held, &[], 402.0),
            vec![Event::Removed(1, 4)]
        );
        // A role change cancels the use and clears the cooldown.
        module
            .request(1, &request(4, true), held.get(&1).copied(), 600.0)
            .unwrap();
        assert_eq!(module.reset(1), vec![Event::Cancelled(1, 4)]);
        assert_eq!(module.cooldown(1, 600.0), 0.0);
        assert!(module.reset(1).is_empty());
    }

    #[test]
    fn a_cancel_is_only_allowed_inside_max_cancellable_time() {
        let mut module = Scp268::default();
        module.configure(1.3, 0.8);
        let held = HashMap::from([(1, (7, item::SCP268))]);
        module
            .request(1, &request(7, true), held.get(&1).copied(), 0.0)
            .unwrap();
        assert_eq!(
            module.request(1, &request(7, false), held.get(&1).copied(), 0.9),
            Ok(None)
        );
        assert_eq!(
            module.request(1, &request(7, false), held.get(&1).copied(), 0.5),
            Ok(Some(Request::Cancel(7)))
        );
        // A malformed request is not decoded.
        assert_eq!(
            module.request(1, &[2, 7, 0], held.get(&1).copied(), 1.0),
            Ok(None)
        );
    }
}
