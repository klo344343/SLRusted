//! Server-timed consumables and the game's curve-driven regeneration process.
use mirror_proto::{NetworkReader, NetworkWriter, message_id, pack};
use sl_mapgen::data::AnimationCurveData;
use sl_net::ConnectionId;
use std::collections::HashMap;

pub const STATUS: &str = "InventorySystem.Items.Usables.StatusMessage";

#[derive(Clone, Debug)]
pub struct Config {
    pub use_time: f64,
    pub activation: f64,
    pub cancel_time: f64,
    /// `ServerHeal` on activation.
    pub instant_heal: f32,
    /// `AhpStat.ServerAddProcess` on activation.
    pub ahp: f32,
    /// `ServerAddRegeneration`: the curve, its duration and the health it restores.
    pub curve: Option<AnimationCurveData>,
    pub regen_duration: f64,
    pub regen_health: f32,
}

#[derive(Clone, Copy, Debug)]
struct Use {
    serial: u16,
    item: i32,
    activation_deadline: f64,
    use_started: f64,
    speed_multiplier: f64,
    activated: bool,
}

#[derive(Clone, Debug)]
struct Regen {
    conn: ConnectionId,
    curve: AnimationCurveData,
    started: f64,
    last: f64,
    carry: f32,
    duration: f64,
    health: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Activated(ConnectionId, u16, i32),
    Consume(ConnectionId, u16),
    Cancel(ConnectionId, u16),
    Heal(ConnectionId, f32),
}

#[derive(Default)]
pub struct Medicines {
    pub configs: HashMap<i32, Config>,
    active: HashMap<ConnectionId, Use>,
    regens: Vec<Regen>,
}

pub fn status_message(serial: u16, start: bool) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u8(if start { 0 } else { 1 }).write_u16(serial);
    pack(message_id(STATUS), w.as_bytes())
}

impl Medicines {
    pub(crate) fn is_using_serial(&self, conn: ConnectionId, serial: u16) -> bool {
        self.active.get(&conn).is_some_and(|usage| usage.serial == serial)
    }

    pub fn add_regeneration(
        &mut self,
        conn: ConnectionId,
        curve: AnimationCurveData,
        duration: f64,
        health: f32,
        now: f64,
    ) {
        self.regens.push(Regen {
            conn,
            curve,
            started: now,
            last: now,
            carry: 0.0,
            duration,
            health,
        });
    }
    /// Returns the accepted transition, never trusting the client to finish a use.
    pub fn request(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        held: Option<(u16, i32)>,
        now: f64,
    ) -> Result<Option<(u16, bool)>, mirror_proto::ReadError> {
        self.request_with_speed(conn, payload, held, 1.0, now)
    }

    /// `UsableItem` request with `IUsableItemModifierEffect` speed multiplier (`Scp1853`).
    pub fn request_with_speed(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        held: Option<(u16, i32)>,
        speed_multiplier: f32,
        now: f64,
    ) -> Result<Option<(u16, bool)>, mirror_proto::ReadError> {
        self.request_with_clocks(conn, payload, held, speed_multiplier, now, now)
    }

    /// `Consumable` captures its activation stopwatch speed on start. The general usable-item
    /// handler measures cancellation and completion in level time at the current usage speed.
    pub(crate) fn request_with_clocks(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        held: Option<(u16, i32)>,
        speed_multiplier: f32,
        now: f64,
        simulation_now: f64,
    ) -> Result<Option<(u16, bool)>, mirror_proto::ReadError> {
        self.request_with_stock_medkit_admission(
            conn,
            payload,
            held,
            speed_multiplier,
            (now, simulation_now),
            |_| false,
        )
    }

    /// The optional check sees only an otherwise valid Medkit start. It can
    /// refuse it, but cannot create or change a use.
    pub(crate) fn request_with_stock_medkit_admission(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        held: Option<(u16, i32)>,
        speed_multiplier: f32,
        clocks: (f64, f64),
        deny_medkit_start: impl FnOnce(u16) -> bool,
    ) -> Result<Option<(u16, bool)>, mirror_proto::ReadError> {
        let (now, simulation_now) = clocks;
        let mut r = NetworkReader::new(payload);
        let status = r.read_u8()?;
        let serial = r.read_u16()?;
        if r.remaining() != 0 || status > 1 {
            return Ok(None);
        }
        let Some((s, item)) = held.filter(|(s, _)| *s == serial) else {
            return Ok(None);
        };
        let Some(config) = self.configs.get(&item) else {
            return Ok(Some((s, false)));
        };
        let speed = f64::from(speed_multiplier.max(1e-4));
        match status {
            0 if !self.active.contains_key(&conn) => {
                if item == crate::inventory::item::MEDKIT && deny_medkit_start(s) {
                    return Ok(None);
                }
                self.active.insert(
                    conn,
                    Use {
                        serial,
                        item,
                        activation_deadline: now + config.activation / speed,
                        use_started: simulation_now,
                        speed_multiplier: speed,
                        activated: false,
                    },
                );
                Ok(Some((s, true)))
            }
            1 if self.active.get(&conn).is_some_and(|u| {
                u.serial == s
                    && !u.activated
                    && simulation_now < u.use_started + config.cancel_time / speed
            }) =>
            {
                self.active.remove(&conn);
                Ok(Some((s, false)))
            }
            _ => Ok(None),
        }
    }
    /// `Consumable.OnRemoved` clears the current use without cancelling regeneration
    /// already contributed by the item. The matching activated serial cannot become
    /// a transferable pickup.
    pub(crate) fn remove_activated_for_drop(&mut self, conn: ConnectionId, serial: u16) -> bool {
        if self.active.get(&conn).is_some_and(|u| u.serial == serial && u.activated
            && !crate::scp244::is_jar(u.item))
        {
            self.active.remove(&conn);
            true
        } else {
            false
        }
    }

    pub fn reset(&mut self, conn: ConnectionId) -> Option<u16> {
        self.regens.retain(|r| r.conn != conn);
        self.active.remove(&conn).map(|u| u.serial)
    }
    pub fn advance(&mut self, held: &HashMap<ConnectionId, (u16, i32)>, now: f64) -> Vec<Event> {
        self.advance_with_simulation(held, now, now)
    }

    pub fn advance_with_simulation(
        &mut self,
        held: &HashMap<ConnectionId, (u16, i32)>,
        now: f64,
        simulation_now: f64,
    ) -> Vec<Event> {
        self.advance_with_speeds(held, now, simulation_now, |_, _| None)
    }

    pub(crate) fn advance_with_speeds(
        &mut self,
        held: &HashMap<ConnectionId, (u16, i32)>,
        now: f64,
        simulation_now: f64,
        mut current_speed: impl FnMut(ConnectionId, i32) -> Option<f64>,
    ) -> Vec<Event> {
        let mut out = Vec::new();
        for (&conn, u) in &mut self.active {
            if held.get(&conn) != Some(&(u.serial, u.item)) {
                out.push(if u.activated {
                    Event::Consume(conn, u.serial)
                } else {
                    Event::Cancel(conn, u.serial)
                });
                continue;
            }
            let config = &self.configs[&u.item];
            let speed = current_speed(conn, u.item).unwrap_or(u.speed_multiplier);
            let completed = simulation_now >= u.use_started + config.use_time / speed;
            // SCP-244 is a `UsableItem` without a separate `Consumable` activation stopwatch.
            let activation_ready = !crate::scp244::is_jar(u.item) && now >= u.activation_deadline;
            if !u.activated && (activation_ready || completed) {
                u.activated = true;
                out.push(Event::Activated(conn, u.serial, u.item));
                if let Some(curve) = &config.curve {
                    self.regens.push(Regen {
                        conn,
                        curve: curve.clone(),
                        // `RegenerationProcess` starts with `_elapsed = 0` when created.
                        started: simulation_now,
                        last: simulation_now,
                        carry: 0.0,
                        duration: config.regen_duration,
                        health: config.regen_health,
                    });
                }
            }
            if completed {
                out.push(Event::Consume(conn, u.serial));
            }
        }
        for e in &out {
            if let Event::Consume(c, _) | Event::Cancel(c, _) = *e {
                self.active.remove(&c);
            }
        }
        self.regens.retain_mut(|regen| {
            let Ok(curve) = sl_mapgen::curve::AnimationCurve::new(&regen.curve) else {
                return false;
            };
            let duration = regen.curve.keys.last().map_or(0.0, |k| k.time) as f64;
            let end = simulation_now.min(regen.started + duration * regen.duration);
            // Small integration steps bound the effect of a delayed server frame.
            while regen.last < end {
                let dt = (end - regen.last).min(0.02);
                regen.last += dt;
                regen.carry += curve
                    .evaluate(((regen.last - regen.started) / regen.duration) as f32)
                    * (dt as f32)
                    * (regen.health / regen.duration as f32);
            }
            let heal = regen.carry as i32;
            regen.carry -= heal as f32;
            if heal > 0 {
                out.push(Event::Heal(regen.conn, heal as f32));
            }
            simulation_now < regen.started + duration * regen.duration
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::item;

    #[test]
    fn activation_uses_wall_time_and_completion_uses_live_speed_in_level_time() {
        let player = 1;
        let serial = 12;
        let held = (serial, item::MEDKIT);
        let mut medicines = Medicines::default();
        medicines.configs.insert(
            item::MEDKIT,
            Config {
                use_time: 4.0,
                activation: 3.0,
                cancel_time: 2.0,
                instant_heal: 65.0,
                ahp: 0.0,
                curve: None,
                regen_duration: 0.0,
                regen_health: 0.0,
            },
        );
        let status = status_message(serial, true);
        let (_, payload) = mirror_proto::unpack(&status).unwrap();
        assert_eq!(
            medicines.request_with_clocks(player, payload, Some(held), 1.0, 10.0, 2.0),
            Ok(Some((serial, true)))
        );
        let held = HashMap::from([(player, held)]);
        assert_eq!(
            medicines.advance_with_speeds(&held, 13.0, 2.2, |_, _| Some(1.0)),
            [Event::Activated(player, serial, item::MEDKIT)]
        );
        assert_eq!(
            medicines.advance_with_speeds(&held, 13.2, 4.2, |_, _| Some(2.0)),
            [Event::Consume(player, serial)]
        );
    }
}
