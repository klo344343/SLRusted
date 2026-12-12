//! SCP-106's Pocket Dimension state (`PocketDimensionGenerator` and `PocketDimensionTeleport`).

use std::collections::{HashMap, HashSet};

use rand::{Rng, seq::SliceRandom};
use sl_net::ConnectionId;

use crate::geometry::Vec3;

pub const EXIT_DISABLED_DURATION: f64 = 10.0;
pub const DEFAULT_EXIT_COUNT: usize = 2;
pub const POCKET_DECAY_TRANSLATION: u8 = 7;
pub const POCKET_DAMAGE_START: f32 = 1.0;
pub const POCKET_DAMAGE_PER_TICK: f32 = 0.15;
pub const POCKET_TICK_SECONDS: f64 = 1.0;
pub const ITEM_WARNING_SECONDS: f64 = 3.0;
pub const ITEM_TIMER_MIN: f64 = 90.0;
pub const ITEM_TIMER_MAX: f64 = 240.0;
pub const RECYCLE_CHANCES: [f32; 3] = [0.5, 0.7, 1.0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TeleportType {
    Killer,
    Exit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultKind {
    Captured,
    Escaped,
    Decayed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Teleport {
    pub position: Vec3,
    pub radius: f32,
    pub kind: TeleportType,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Captive {
    pub capture_position: Vec3,
    pub next_damage: f64,
    pub damage: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PocketItem {
    remove: bool,
    trigger_time: f64,
    return_position: Vec3,
    warning_sent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ItemAction {
    Warn { net_id: u32, position: Vec3 },
    Destroy { net_id: u32 },
    Return { net_id: u32, position: Vec3 },
}

#[derive(Default)]
pub struct PocketDimension {
    teleports: HashMap<u32, Teleport>,
    captives: HashMap<ConnectionId, Captive>,
    results: Vec<(ConnectionId, ResultKind)>,
    items: HashMap<u32, PocketItem>,
    inside: HashSet<(ConnectionId, u32)>,
    exit_count: usize,
    /// `PocketDimensionTeleport.DebugBool`: every teleport lets the captive out.
    debug: bool,
    /// `PocketDimensionTeleport.RefreshExit` (`setconfig PD_REFRESH_EXIT`): written, but
    /// never read in 14.2.9 - the exits are not re-rolled.
    pub refresh_exit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerAction {
    Kill,
    Exit,
}

impl PocketDimension {
    pub fn new(exit_count: usize) -> Self {
        Self {
            exit_count,
            ..Self::default()
        }
    }

    /// Register a scene `PocketDimensionTeleport` and re-randomize the configured exit count.
    pub fn add_teleport(&mut self, net_id: u32, position: Vec3, radius: f32) {
        if !radius.is_finite() || radius <= 0.0 || position.iter().any(|v| !v.is_finite()) {
            return;
        }
        self.teleports.insert(
            net_id,
            Teleport {
                position,
                radius,
                kind: TeleportType::Killer,
            },
        );
        self.randomize_exits();
    }

    pub fn remove_teleport(&mut self, net_id: u32) {
        self.teleports.remove(&net_id);
        self.randomize_exits();
    }

    /// `PocketDimensionTeleport.DebugBool`.
    pub fn debug(&self) -> bool {
        self.debug
    }

    pub fn set_debug(&mut self, debug: bool) {
        self.debug = debug;
    }

    /// `DebugBool = !DebugBool`, returning the new value.
    pub fn toggle_debug(&mut self) -> bool {
        self.debug = !self.debug;
        self.debug
    }

    fn randomize_exits(&mut self) {
        for teleport in self.teleports.values_mut() {
            teleport.kind = TeleportType::Killer;
        }
        let mut ids: Vec<u32> = self.teleports.keys().copied().collect();
        ids.shuffle(&mut rand::thread_rng());
        for id in ids
            .into_iter()
            .take(self.exit_count.max(1).min(self.teleports.len()))
        {
            if let Some(teleport) = self.teleports.get_mut(&id) {
                teleport.kind = TeleportType::Exit;
            }
        }
    }

    /// `PocketDimensionTeleport.OnTriggerEnter`; caller validates active time and role.
    pub fn trigger(
        &self,
        net_id: u32,
        warhead_detonated: bool,
        debug: bool,
    ) -> Option<TriggerAction> {
        let teleport = self.teleports.get(&net_id)?;
        if debug || teleport.kind == TeleportType::Exit && !warhead_detonated {
            Some(TriggerAction::Exit)
        } else {
            Some(TriggerAction::Kill)
        }
    }

    pub fn capture(&mut self, conn: ConnectionId, capture_position: Vec3, now: f64) {
        self.captives.insert(
            conn,
            Captive {
                capture_position,
                next_damage: now + POCKET_TICK_SECONDS,
                damage: POCKET_DAMAGE_START,
            },
        );
        self.results.push((conn, ResultKind::Captured));
    }

    /// Clear the old role/connection without claiming that the player died.
    pub(crate) fn forget(&mut self, conn: ConnectionId) {
        self.captives.remove(&conn);
        self.inside.retain(|(player, _)| *player != conn);
    }

    pub fn captive(&self, conn: ConnectionId) -> Option<Captive> {
        self.captives.get(&conn).copied()
    }

    /// Due `PocketCorroding.OnTick` damage amounts, with vanilla 1 second cadence and ramp.
    pub fn take_damage_ticks(&mut self, now: f64) -> Vec<(ConnectionId, f32)> {
        let mut due = Vec::new();
        for (&conn, captive) in &mut self.captives {
            if captive.next_damage <= now {
                due.push((conn, captive.damage));
                captive.damage += POCKET_DAMAGE_PER_TICK;
                captive.next_damage += POCKET_TICK_SECONDS;
            }
        }
        due.sort_by_key(|(conn, _)| *conn);
        due
    }

    pub fn escaped(&mut self, conn: ConnectionId) -> Option<Vec3> {
        let captive = self.captives.remove(&conn)?;
        self.results.push((conn, ResultKind::Escaped));
        self.randomize_exits();
        Some(captive.capture_position)
    }

    pub fn decayed(&mut self, conn: ConnectionId) -> bool {
        if self.captives.remove(&conn).is_none() {
            return false;
        }
        self.results.push((conn, ResultKind::Decayed));
        true
    }

    pub fn is_captive(&self, conn: ConnectionId) -> bool {
        self.captives.contains_key(&conn)
    }

    pub fn trigger_entries(
        &mut self,
        positions: &HashMap<ConnectionId, Vec3>,
    ) -> Vec<(ConnectionId, u32)> {
        let mut current = HashSet::new();
        for (&conn, &position) in positions {
            for (&id, teleport) in &self.teleports {
                let delta = [
                    position[0] - teleport.position[0],
                    position[1] - teleport.position[1],
                    position[2] - teleport.position[2],
                ];
                let distance_squared = delta.iter().map(|v| v * v).sum::<f32>();
                if distance_squared <= teleport.radius * teleport.radius {
                    current.insert((conn, id));
                }
            }
        }
        let mut entered: Vec<_> = current.difference(&self.inside).copied().collect();
        entered.sort_unstable();
        self.inside = current;
        entered
    }

    pub fn take_results(&mut self) -> Vec<(ConnectionId, ResultKind)> {
        std::mem::take(&mut self.results)
    }

    /// `Scp106PocketItemManager.AddItem`, with asset-derived rarity in 0..=2 and a valid
    /// heavy/entrance return position supplied by the caller.
    pub fn add_item(&mut self, net_id: u32, rarity: usize, return_position: Vec3, now: f64) {
        let chance = RECYCLE_CHANCES[rarity.min(RECYCLE_CHANCES.len() - 1)];
        let mut rng = rand::thread_rng();
        self.items.insert(
            net_id,
            PocketItem {
                remove: rng.r#gen::<f32>() > chance,
                trigger_time: now + rng.gen_range(ITEM_TIMER_MIN..=ITEM_TIMER_MAX),
                return_position,
                warning_sent: false,
            },
        );
    }

    pub fn remove_item(&mut self, net_id: u32) {
        self.items.remove(&net_id);
    }

    /// Whether a pickup is already tracked by the Pocket item manager.
    pub fn tracks(&self, net_id: u32) -> bool {
        self.items.contains_key(&net_id)
    }

    /// `Scp106PocketItemManager.Update` drops tracks that have left Pocket or been destroyed.
    pub(crate) fn retain_items(&mut self, mut keep: impl FnMut(u32) -> bool) {
        self.items.retain(|&id, _| keep(id));
    }

    /// Emits a one-time warning three seconds before each recycle/return and the due action.
    pub fn take_item_actions(&mut self, now: f64) -> Vec<ItemAction> {
        let mut actions = Vec::new();
        for (&net_id, item) in &mut self.items {
            let remaining = item.trigger_time - now;
            if remaining <= ITEM_WARNING_SECONDS && !item.remove && !item.warning_sent {
                item.warning_sent = true;
                actions.push(ItemAction::Warn {
                    net_id,
                    position: item.return_position,
                });
            }
            if remaining > 0.0 {
                continue;
            }
            actions.push(if item.remove {
                ItemAction::Destroy { net_id }
            } else {
                ItemAction::Return {
                    net_id,
                    position: item.return_position,
                }
            });
            item.trigger_time = now + rand::thread_rng().gen_range(ITEM_TIMER_MIN..=ITEM_TIMER_MAX);
            item.warning_sent = false;
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_mode_turns_every_teleport_into_an_exit() {
        let mut pd = PocketDimension::new(1);
        pd.add_teleport(1, [0.0; 3], 1.0);
        pd.add_teleport(2, [5.0, 0.0, 0.0], 1.0);
        let killer_id = [1, 2]
            .into_iter()
            .find(|id| pd.teleports[id].kind == TeleportType::Killer)
            .unwrap();
        assert!(!pd.debug());
        assert_eq!(
            pd.trigger(killer_id, false, pd.debug()),
            Some(TriggerAction::Kill)
        );
        assert!(pd.toggle_debug());
        assert_eq!(
            pd.trigger(killer_id, false, pd.debug()),
            Some(TriggerAction::Exit)
        );
        pd.set_debug(false);
        assert_eq!(
            pd.trigger(killer_id, false, pd.debug()),
            Some(TriggerAction::Kill)
        );
    }

    #[test]
    fn exits_are_selected_and_killers_switch_when_warhead_detonates() {
        let mut pd = PocketDimension::new(1);
        pd.add_teleport(1, [0.0; 3], 1.0);
        pd.add_teleport(2, [5.0, 0.0, 0.0], 1.0);
        let exits = [1, 2]
            .into_iter()
            .filter(|id| pd.teleports[id].kind == TeleportType::Exit)
            .count();
        assert_eq!(exits, 1);
        let exit_id = [1, 2]
            .into_iter()
            .find(|id| pd.teleports[id].kind == TeleportType::Exit)
            .unwrap();
        let killer_id = [1, 2].into_iter().find(|id| id != &exit_id).unwrap();
        assert_eq!(pd.trigger(exit_id, false, false), Some(TriggerAction::Exit));
        assert_eq!(
            pd.trigger(killer_id, false, false),
            Some(TriggerAction::Kill)
        );
        assert_eq!(pd.trigger(exit_id, true, false), Some(TriggerAction::Kill));
    }

    #[test]
    fn captive_damage_ramps_and_escape_returns_capture_position() {
        let mut pd = PocketDimension::default();
        pd.capture(4, [1.0, 2.0, 3.0], 10.0);
        assert_eq!(pd.take_damage_ticks(11.0), vec![(4, 1.0)]);
        assert_eq!(pd.take_damage_ticks(12.0), vec![(4, 1.15)]);
        assert_eq!(pd.escaped(4), Some([1.0, 2.0, 3.0]));
        assert!(!pd.is_captive(4));
        assert_eq!(
            pd.take_results(),
            vec![(4, ResultKind::Captured), (4, ResultKind::Escaped)]
        );
    }

    #[test]
    fn delayed_tick_does_not_burst_and_old_roles_are_forgotten() {
        let mut pd = PocketDimension::default();
        pd.capture(4, [0.0; 3], 10.0);
        assert_eq!(pd.take_damage_ticks(30.0), vec![(4, 1.0)]);
        assert_eq!(pd.take_damage_ticks(30.1), vec![(4, 1.15)]);
        pd.forget(4);
        assert!(pd.take_damage_ticks(31.0).is_empty());
        assert!(!pd.is_captive(4));
    }

    #[test]
    fn extra_rare_items_are_returned_after_the_vanilla_timer_window() {
        let mut pd = PocketDimension::default();
        pd.add_item(77, 2, [20.0, 1.0, 30.0], 0.0);
        let mut actions = pd.take_item_actions(240.0);
        if actions.is_empty() {
            actions = pd.take_item_actions(241.0);
        }
        assert!(actions.iter().any(|a| matches!(
            a,
            ItemAction::Return {
                net_id: 77,
                position: [20.0, 1.0, 30.0]
            }
        )));
        assert!(matches!(
            actions.first(),
            Some(ItemAction::Warn { net_id: 77, .. })
        ));
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a, ItemAction::Destroy { net_id: 77 }))
        );
    }
}
