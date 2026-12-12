//! Server-side movement and emulated item input for `PlayerFollower` dummy components.

use std::collections::HashMap;
use std::hash::Hash;

use mirror_proto::NetworkWriter;
use sl_net::{ConnectionId, MirrorServer, world::World};

use super::Session;
use crate::dummy_keys::{Descriptor, Key, Trigger};
use crate::firearms::{ArchetypeState, write_autosync};
use crate::geometry::{add, length, scale, sub};
use crate::inventory::{Inventories, item};
use crate::players::Players;
use crate::roles::role;
use crate::subroutines::SubroutineMessage;

// `PlayerFollower.Init` defaults in the dedicated server.
const MAX_DISTANCE: f32 = 20.0;
const MIN_DISTANCE: f32 = 1.75;
const FOLLOW_SPEED: f32 = 30.0;
// `FpcMouseLook.GetSyncValues` maps vertical look to this range.
const MAX_LOOK_ANGLE: f32 = 88.0;

fn item_type_at(
    inventories: &Option<Inventories>,
    dummy: ConnectionId,
    serial: u16,
) -> Option<i32> {
    inventories.as_ref()?.item_by_serial(dummy, serial)
}

#[derive(Clone, Copy)]
enum DummyActionKind {
    /// A `DummyAction` with a `null` callback: a category header, not a callable action.
    Category,
    Horizontal(f32),
    Vertical(f32),
    Move([f32; 2], f32),
    Jump,
    Equip(u16),
    Holster,
    Drop(u16),
    Use(u16, bool),
    CandyEat(u16, usize),
    CandyDrop(u16, usize),
    /// `DummyKeyEmulator`'s Click / Hold / Release entries for one item serial.
    Key(u16, Key, KeyCommand),
    /// A `SubroutineBase` key of the dummy's current role, with its emulator command.
    RoleKey(RoleKeyAction, KeyCommand),
}

/// The bytes an emulated role key writes into `SubroutineMessage`. All indices come from the
/// `roles.json` subroutine lists, through the per-role params structs; no index is hardcoded.
#[derive(Clone, Copy)]
enum RolePayload {
    /// `ClientWriteCmd` writes nothing (call, charge, stalk, tantrum, breakneck, SCP-079).
    Empty,
    /// `Scp049SenseAbility` writes a zero recyclable player id when no target is found.
    ZeroPlayer,
    /// `KeySubroutine` abilities that toggle state with a bool (SCP-939 focus and cloud).
    Bool,
    /// SCP-1507's vocalize command is sent when the key goes up, not when it goes down.
    OnRelease,
    /// SCP-096's rage cycle needs the key held for `0.4f` seconds before it sends.
    Delayed(f64),
}

/// `SubroutineBase.PopulateDummyActions`: the category is the subroutine's C# type name and the
/// key name comes from `ActionName`. `GetActionDown` is advertised as Click, `GetAction` as Hold
/// plus Release while active, exactly like an item's `DummyKeyEmulator`.
#[derive(Clone, Copy)]
struct RoleKeyAction {
    category: &'static str,
    key: Key,
    trigger: Trigger,
    index: u8,
    payload: RolePayload,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum KeyCommand {
    Click,
    Hold,
    Release,
}

impl KeyCommand {
    fn name(self) -> &'static str {
        match self {
            Self::Click => "Click",
            Self::Hold => "Hold",
            Self::Release => "Release",
        }
    }
}

/// The state of one `DummyKeyEmulator` entry. A command is scheduled, promoted on the next
/// frame (`LateUpdate`), and a Click stays active for exactly one frame after that.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct DummyKeyState {
    active: bool,
    one_frame: bool,
    first_frame: bool,
    scheduled: Option<bool>,
    /// The frame the entry became active; used by the Jailbird's charge hold.
    started_at: Option<f64>,
    /// A Release was requested since the last key poll; the item sees it on the next frame.
    released: bool,
    /// A delayed role command has already been sent for this key press.
    fired: bool,
}

struct DummyAction {
    group: String,
    name: String,
    kind: DummyActionKind,
}

/// `DummyActionCollector.AddCategory`: the panel gets a real catalogue entry with a
/// `null` callback, and `ActionDummyCommand` treats it as the current module.
fn category(name: &str) -> DummyAction {
    DummyAction {
        group: name.to_owned(),
        name: name.to_owned(),
        kind: DummyActionKind::Category,
    }
}

/// The actions exposed by `FirstPersonMovementModule.PopulateDummyActions`.
fn movement_actions() -> Vec<DummyAction> {
    let mut actions = vec![category("MouseLook")];
    for angle in [1, 10, 45, 180] {
        for (axis, sign, delta) in [
            ("CurrentHorizontal", '-', -(angle as f32)),
            ("CurrentHorizontal", '+', angle as f32),
            ("CurrentVertical", '-', -(angle as f32)),
            ("CurrentVertical", '+', angle as f32),
        ] {
            actions.push(DummyAction {
                group: "MouseLook".to_owned(),
                name: format!("{axis}{sign}{angle}"),
                kind: if axis == "CurrentHorizontal" {
                    DummyActionKind::Horizontal(delta)
                } else {
                    DummyActionKind::Vertical(delta)
                },
            });
        }
    }
    actions.push(category("Motor"));
    for (distance, label) in [(0.05, "0.05"), (0.2, "0.2"), (0.5, "0.5"), (1.5, "1.5")] {
        for (direction, vector) in [
            ("left", [-1.0, 0.0]),
            ("right", [1.0, 0.0]),
            ("forward", [0.0, 1.0]),
            ("back", [0.0, -1.0]),
        ] {
            actions.push(DummyAction {
                group: "Motor".to_owned(),
                name: format!("Walk {direction} {label}m"),
                kind: DummyActionKind::Move(vector, distance),
            });
        }
    }
    actions.push(category("FpcJumpController"));
    actions.push(DummyAction {
        group: "FpcJumpController".to_owned(),
        name: "Jump".to_owned(),
        kind: DummyActionKind::Jump,
    });
    actions
}

impl Session {
    /// `ReferenceHub.OnPlayerRemoved` and role changes destroy the emulated input listeners.
    pub(super) fn forget_dummy_keys(&mut self, dummy: ConnectionId) {
        self.dummy_keys.retain(|&(owner, _, _), _| owner != dummy);
        self.dummy_key_registrations
            .retain(|&(owner, _, _)| owner != dummy);
        self.dummy_role_keys
            .retain(|&(owner, _, _), _| owner != dummy);
        self.dummy_role_key_registrations
            .retain(|&(owner, _, _)| owner != dummy);
    }

    fn dummy_key_state(&self, dummy: ConnectionId, serial: u16, key: Key) -> DummyKeyState {
        self.dummy_keys
            .get(&(dummy, serial, key))
            .copied()
            .unwrap_or_default()
    }

    /// Whether another emulated key is held: the Micro-HID packs both into one flags byte.
    fn dummy_key_held(&self, dummy: ConnectionId, serial: u16, key: Key) -> bool {
        self.dummy_keys
            .get(&(dummy, serial, key))
            .is_some_and(|state| state.active)
    }

    fn dummy_input_flags(&self, dummy: ConnectionId, serial: u16) -> u8 {
        let mut flags = 0;
        if self.dummy_key_held(dummy, serial, Key::Shoot) {
            flags |= crate::microhid::input::PRIMARY;
        }
        if self.dummy_key_held(dummy, serial, Key::Zoom) {
            flags |= crate::microhid::input::SECONDARY;
        }
        flags
    }

    /// `DummyKeyEmulator.AddEntry`/`RemoveEntry`. A scheduled entry becomes active on the next
    /// frame (`LateUpdate`), exactly as in the original state machine.
    fn set_key_state<K: Eq + Hash>(
        states: &mut HashMap<K, DummyKeyState>,
        id: K,
        command: KeyCommand,
    ) {
        let state = states.entry(id).or_default();
        match command {
            KeyCommand::Click => {
                state.scheduled = Some(true);
                state.released = false;
                state.fired = false;
            }
            KeyCommand::Hold => {
                state.scheduled = Some(false);
                state.released = false;
                state.fired = false;
            }
            KeyCommand::Release => {
                let was_active = state.active || state.scheduled.is_some();
                state.active = false;
                state.one_frame = false;
                state.scheduled = None;
                state.first_frame = false;
                state.released = was_active;
            }
        }
    }

    fn dummy_key_command(
        &mut self,
        dummy: ConnectionId,
        serial: u16,
        key: Key,
        command: KeyCommand,
    ) {
        Self::set_key_state(&mut self.dummy_keys, (dummy, serial, key), command);
    }

    /// `DummyKeyEmulator.LateUpdate`: promote a scheduled entry, retire a finished click and
    /// report whether a release was requested. The caller decides which key reads fire.
    fn advance_key_state(state: &mut DummyKeyState, now: f64) -> (bool, bool) {
        state.first_frame = false;
        if state.active && state.one_frame {
            state.active = false;
            state.one_frame = false;
        }
        if let Some(one_frame) = state.scheduled.take() {
            state.active = true;
            state.one_frame = one_frame;
            state.first_frame = true;
            state.started_at = Some(now);
            state.fired = false;
        }
        let released = state.released;
        state.released = false;
        (state.active, released)
    }

    /// `DummyKeyEmulator.LateUpdate` followed by the item's `EquipUpdate`: promote scheduled
    /// entries, drop one-frame entries after their frame and feed the item listeners.
    pub fn update_dummy_keys(&mut self, players: &Players, now: f64) {
        // `AutosyncItem.GetAction`/`GetActionDown` register a listener lazily on its first
        // poll. `Inventory.UpdateObserverItems` polls only equipped items, so a dummy's
        // holstered weapon must not advertise Shoot/Inspect yet. Register exactly the
        // descriptors of the item currently in the dummy's hand on this frame.
        if let Some(inventory) = &self.inventories {
            for &dummy in players.dummies() {
                let Some((serial, item_type)) = inventory.current(dummy) else {
                    continue;
                };
                for descriptor in inventory.dummy_key_actions(item_type) {
                    if Self::dummy_key_advertised(inventory, item_type, serial, descriptor) {
                        self.dummy_key_registrations
                            .insert((dummy, serial, descriptor.key));
                    }
                }
            }
        }
        let keys: Vec<_> = self.dummy_keys.keys().copied().collect();
        for (dummy, serial, key) in keys {
            let Some(mut state) = self.dummy_keys.get(&(dummy, serial, key)).copied() else {
                continue;
            };
            let (active, released) = Self::advance_key_state(&mut state, now);
            let trigger = self
                .inventories
                .as_ref()
                .and_then(|inv| {
                    let item_type = inv.item_by_serial(dummy, serial)?;
                    inv.dummy_key_actions(item_type)
                        .iter()
                        .find(|descriptor| descriptor.key == key)
                        .map(|descriptor| descriptor.trigger)
                })
                .unwrap_or(Trigger::Down);
            let emit = active && (trigger == Trigger::Hold || state.first_frame);
            self.dummy_keys.insert((dummy, serial, key), state);
            if released {
                self.dummy_key_release(dummy, serial, key, now);
            }
            if emit {
                self.dummy_key_effect(dummy, serial, key, state, now);
            }
        }
        let inventory = self.inventories.as_ref();
        // A holster or a direct selection removes the emulated listeners along with the item
        // that owned them; a stale serial must not be advertised or drive the old item again.
        self.dummy_keys.retain(|&(dummy, serial, _), _| {
            players.is_dummy(dummy)
                && inventory
                    .and_then(|inv| inv.current(dummy))
                    .is_some_and(|(current, _)| current == serial)
        });
        self.dummy_key_registrations
            .retain(|&(dummy, serial, key)| {
                if !players.is_dummy(dummy) {
                    return false;
                }
                let Some(inv) = inventory else {
                    return false;
                };
                let Some(item_type) = inv.item_by_serial(dummy, serial) else {
                    return false;
                };
                if inv.current(dummy) != Some((serial, item_type)) {
                    return false;
                }
                inv.dummy_key_actions(item_type)
                    .iter()
                    .find(|descriptor| descriptor.key == key)
                    .is_some_and(|descriptor| {
                        Self::dummy_key_advertised(inv, item_type, serial, descriptor)
                    })
            });
    }

    /// `Scp096RageCycleAbility`: the command is sent only after holding the key for `0.4f`.
    const RAGE_CYCLE_HOLD: f64 = 0.4;

    /// The `PlayerRoleManager` subroutines with an emulated key and a real server handler.
    /// Indices are read from the extracted `roles.json` params, never hardcoded. Abilities that
    /// need a camera, a target or a ragdoll id (attack, teleport, lunge, resurrection, disguise,
    /// reveal, Hunters Atlas, camera switch) are deliberately absent: a bare button would not
    /// produce a valid command.
    fn role_key_actions(&self, dummy: ConnectionId) -> Vec<RoleKeyAction> {
        let Some(r) = self.roles.get(&dummy).map(|state| state.role) else {
            return Vec::new();
        };
        let mut actions = Vec::new();
        match r {
            role::SCP_049 => {
                if let (Some(p), true) = (&self.scp049_params, self.scp049.contains_key(&dummy)) {
                    actions.push(RoleKeyAction {
                        category: "Scp049CallAbility",
                        key: Key::Reload,
                        trigger: Trigger::Down,
                        index: p.call,
                        payload: RolePayload::Empty,
                    });
                    actions.push(RoleKeyAction {
                        category: "Scp049SenseAbility",
                        key: Key::ToggleFlashlight,
                        trigger: Trigger::Down,
                        index: p.sense,
                        payload: RolePayload::ZeroPlayer,
                    });
                }
            }
            role::SCP_096 => {
                if let (Some(p), true) = (&self.scp096_params, self.scp096.contains_key(&dummy)) {
                    actions.push(RoleKeyAction {
                        category: "Scp096ChargeAbility",
                        key: Key::Zoom,
                        trigger: Trigger::Down,
                        index: p.charge,
                        payload: RolePayload::Empty,
                    });
                    actions.push(RoleKeyAction {
                        category: "Scp096RageCycleAbility",
                        key: Key::Reload,
                        trigger: Trigger::Hold,
                        index: p.rage_cycle,
                        payload: RolePayload::Delayed(Self::RAGE_CYCLE_HOLD),
                    });
                }
            }
            role::SCP_106 => {
                if let (Some(p), true) = (&self.scp106_params, self.scp106.contains_key(&dummy)) {
                    actions.push(RoleKeyAction {
                        category: "Scp106StalkAbility",
                        key: Key::Run,
                        trigger: Trigger::Down,
                        index: p.stalk,
                        payload: RolePayload::Empty,
                    });
                }
            }
            role::SCP_173 => {
                if let (Some(p), true) = (&self.scp173_params, self.scp173.contains_key(&dummy)) {
                    actions.push(RoleKeyAction {
                        category: "Scp173TantrumAbility",
                        key: Key::ToggleFlashlight,
                        trigger: Trigger::Down,
                        index: p.tantrum,
                        payload: RolePayload::Empty,
                    });
                    actions.push(RoleKeyAction {
                        category: "Scp173BreakneckSpeedsAbility",
                        key: Key::Run,
                        trigger: Trigger::Down,
                        index: p.breakneck,
                        payload: RolePayload::Empty,
                    });
                }
            }
            role::SCP_939 => {
                if let (Some(p), true) = (&self.scp939_params, self.scp939.contains_key(&dummy)) {
                    actions.push(RoleKeyAction {
                        category: "Scp939FocusKeySync",
                        key: Key::Sneak,
                        trigger: Trigger::Hold,
                        index: p.focus_key,
                        payload: RolePayload::Bool,
                    });
                    actions.push(RoleKeyAction {
                        category: "Scp939AmnesticCloudAbility",
                        key: Key::ToggleFlashlight,
                        trigger: Trigger::Hold,
                        index: p.cloud,
                        payload: RolePayload::Bool,
                    });
                }
            }
            role::FLAMINGO => {
                if let (Some(p), true) = (&self.scp1507_params, self.scp1507.contains_key(&dummy)) {
                    actions.push(RoleKeyAction {
                        category: "Scp1507VocalizeAbility",
                        key: Key::ToggleFlashlight,
                        trigger: Trigger::Hold,
                        index: p.vocalize,
                        payload: RolePayload::OnRelease,
                    });
                }
            }
            role::SCP_079 => {
                if let (Some(p), true) = (&self.scp079_params, self.scp079.contains_key(&dummy)) {
                    actions.push(RoleKeyAction {
                        category: "Scp079BlackoutRoomAbility",
                        key: Key::Scp079Blackout,
                        trigger: Trigger::Down,
                        index: p.blackout_room,
                        payload: RolePayload::Empty,
                    });
                    actions.push(RoleKeyAction {
                        category: "Scp079LockdownRoomAbility",
                        key: Key::Scp079Lockdown,
                        trigger: Trigger::Down,
                        index: p.lockdown,
                        payload: RolePayload::Empty,
                    });
                    actions.push(RoleKeyAction {
                        category: "Scp079TeslaAbility",
                        key: Key::Shoot,
                        trigger: Trigger::Down,
                        index: p.tesla,
                        payload: RolePayload::Empty,
                    });
                }
            }
            _ => {}
        }
        actions
    }

    /// The role subroutines poll their keys every frame, registering a lazy `DummyKeyEmulator`
    /// listener the first time. Then the same Click/Hold/Release state machine as an item's key
    /// drives real `SubroutineMessage` commands through `Session::on_subroutine`.
    #[allow(clippy::too_many_arguments)]
    pub fn update_dummy_role_keys(
        &mut self,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        for &dummy in players.dummies() {
            for action in self.role_key_actions(dummy) {
                self.dummy_role_key_registrations
                    .insert((dummy, action.category, action.key));
            }
        }
        let ids: Vec<_> = self.dummy_role_keys.keys().copied().collect();
        for id in ids {
            let (dummy, category, key) = id;
            let Some(action) = self
                .role_key_actions(dummy)
                .into_iter()
                .find(|a| a.category == category && a.key == key)
            else {
                continue;
            };
            let Some(mut state) = self.dummy_role_keys.get(&id).copied() else {
                continue;
            };
            let (active, released) = Self::advance_key_state(&mut state, now);
            let emit = active && (action.trigger == Trigger::Hold || state.first_frame);
            let press = Self::role_key_press_payload(&action, &mut state, emit, now);
            let release = released
                .then(|| Self::role_key_release_payload(&action))
                .flatten();
            self.dummy_role_keys.insert(id, state);
            if let Some(payload) = release {
                self.dummy_role_key_send(&action, dummy, payload, players, world, server, now);
            }
            if let Some(payload) = press {
                self.dummy_role_key_send(&action, dummy, payload, players, world, server, now);
            }
        }
        self.dummy_role_keys
            .retain(|&(dummy, _, _), _| players.is_dummy(dummy));
    }

    fn role_key_press_payload(
        action: &RoleKeyAction,
        state: &mut DummyKeyState,
        emit: bool,
        now: f64,
    ) -> Option<Vec<u8>> {
        match action.payload {
            RolePayload::Empty => emit.then(Vec::new),
            RolePayload::ZeroPlayer => emit.then(|| vec![0]),
            RolePayload::Bool => (emit && state.first_frame).then(|| vec![1]),
            RolePayload::OnRelease => None,
            RolePayload::Delayed(hold) => {
                let ready = state.started_at.is_some_and(|start| now - start >= hold);
                if emit && !state.fired && ready {
                    state.fired = true;
                    Some(Vec::new())
                } else {
                    None
                }
            }
        }
    }

    fn role_key_release_payload(action: &RoleKeyAction) -> Option<Vec<u8>> {
        match action.payload {
            RolePayload::Bool => Some(vec![0]),
            RolePayload::OnRelease => Some(Vec::new()),
            _ => None,
        }
    }

    /// Synthesize the same message a client sends from `SubroutineBase.ClientSendCmd`, and apply
    /// it through the normal server handler: cooldowns, state changes and RPCs are not faked.
    #[allow(clippy::too_many_arguments)]
    fn dummy_role_key_send(
        &mut self,
        action: &RoleKeyAction,
        dummy: ConnectionId,
        payload: Vec<u8>,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let (Some(handle), Some(state)) = (players.get(dummy), self.roles.get(&dummy)) else {
            return;
        };
        let msg = SubroutineMessage {
            index: action.index,
            target: handle.player_id,
            role: state.role,
            payload,
        };
        let mut w = NetworkWriter::new();
        msg.write(&mut w);
        let _ = self.on_subroutine(dummy, w.as_bytes(), players, world, server, now);
    }

    /// Send a synthesized `AutosyncMessage` through the normal handler, so a dummy's key uses
    /// exactly the same validation, state changes and effects as a client's packet.
    fn dummy_key_send(
        &mut self,
        dummy: ConnectionId,
        serial: u16,
        item_type: i32,
        data: &[u8],
        now: f64,
    ) {
        let ctx = self.firearm_owner_context(dummy, now);
        let Some(inv) = &mut self.inventories else {
            return;
        };
        let mut payload = NetworkWriter::new();
        write_autosync(&mut payload, serial, item_type, data);
        let _ = inv.on_autosync_with_context(dummy, payload.as_bytes(), &ctx, now);
    }

    /// The command a listener sends on the frame the emulated key is read.
    fn dummy_key_effect(
        &mut self,
        dummy: ConnectionId,
        serial: u16,
        key: Key,
        state: DummyKeyState,
        now: f64,
    ) {
        let Some(item_type) = item_type_at(&self.inventories, dummy, serial) else {
            return;
        };
        let hid_flags = if item_type == item::MICRO_HID {
            self.dummy_input_flags(dummy, serial)
        } else {
            0
        };
        let Some(data) = self.dummy_key_payload(dummy, serial, key, state, hid_flags, now) else {
            return;
        };
        self.dummy_key_send(dummy, serial, item_type, &data, now);
    }

    fn dummy_key_payload(
        &self,
        dummy: ConnectionId,
        serial: u16,
        key: Key,
        state: DummyKeyState,
        hid_flags: u8,
        now: f64,
    ) -> Option<Vec<u8>> {
        let inv = self.inventories.as_ref()?;
        let item_type = inv.item_by_serial(dummy, serial)?;
        if inv.current(dummy) != Some((serial, item_type)) {
            return None;
        }
        if inv.firearms.is_firearm(item_type) {
            let tmpl = inv.firearms.templates.get(item_type)?;
            return match key {
                Key::Shoot => Some(tmpl.trigger_command()),
                Key::Zoom => tmpl.ads_sync_id().map(|id| vec![id, 1]),
                Key::Reload => Some(vec![tmpl.reloader_sync_id(), 0]),
                Key::InspectItem => tmpl.inspector_sync_id().map(|id| vec![id]),
                Key::ToggleFlashlight => tmpl.flashlight_sync_id().map(|id| vec![id]),
                Key::WeaponAlt => {
                    let single = inv
                        .firearms
                        .get(serial)
                        .and_then(|firearm| match &firearm.state {
                            ArchetypeState::Disruptor(state) => Some(state.single_selected()),
                            _ => None,
                        })
                        .unwrap_or(true);
                    tmpl.alt_command(single)
                }
                _ => None,
            };
        }
        match item_type {
            item::MICRO_HID => {
                let tmpl = inv.microhids.template.as_ref()?;
                match key {
                    Key::Shoot | Key::Zoom => Some(vec![tmpl.input_sync, hid_flags]),
                    Key::InspectItem => Some(vec![tmpl.draw_sync]),
                    _ => None,
                }
            }
            item::JAILBIRD => {
                let tmpl = inv.jailbirds.template.as_ref()?;
                match key {
                    Key::Shoot if state.first_frame => {
                        Some(vec![crate::jailbird::msg::ATTACK_TRIGGERED])
                    }
                    Key::Zoom if state.first_frame => {
                        Some(vec![crate::jailbird::msg::CHARGE_LOAD_TRIGGERED])
                    }
                    Key::Zoom
                        if state.started_at.is_some_and(|start| {
                            now - start >= f64::from(tmpl.charge_ready_time)
                        }) =>
                    {
                        Some(vec![crate::jailbird::msg::CHARGE_STARTED])
                    }
                    Key::InspectItem if state.first_frame => {
                        Some(vec![crate::jailbird::msg::INSPECT])
                    }
                    _ => None,
                }
            }
            item::SCP1509 => match key {
                Key::Shoot if state.first_frame => {
                    Some(vec![crate::scp1509::msg::ATTACK_TRIGGERED])
                }
                Key::InspectItem if state.first_frame => Some(vec![crate::scp1509::msg::INSPECT]),
                _ => None,
            },
            item::COIN => Some(Vec::new()),
            item::SCP1507_TAPE if key == Key::Shoot && state.first_frame => Some(Vec::new()),
            _ if crate::inventory::is_keycard(item_type) => match key {
                Key::InspectItem if state.first_frame => {
                    Some(vec![crate::keycards::autosync::INSPECT, 1])
                }
                Key::Shoot | Key::Zoom if state.first_frame => {
                    Some(vec![crate::keycards::autosync::INSPECT, 0])
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// What a held item sees on release: ADS returns, the Micro-HID flags change and an
    /// unfinished Jailbird charge fails.
    fn dummy_key_release(&mut self, dummy: ConnectionId, serial: u16, key: Key, now: f64) {
        let Some(item_type) = item_type_at(&self.inventories, dummy, serial) else {
            return;
        };
        let hid_flags = self.dummy_input_flags(dummy, serial);
        let release_state = self.dummy_keys.get(&(dummy, serial, key)).copied();
        let data = {
            let Some(inv) = self.inventories.as_ref() else {
                return;
            };
            if inv.current(dummy) != Some((serial, item_type)) {
                return;
            }
            if inv.firearms.is_firearm(item_type) {
                if key != Key::Zoom {
                    return;
                }
                let Some(tmpl) = inv.firearms.templates.get(item_type) else {
                    return;
                };
                tmpl.ads_sync_id().map(|id| vec![id, 0])
            } else {
                match item_type {
                    item::MICRO_HID if matches!(key, Key::Shoot | Key::Zoom) => inv
                        .microhids
                        .template
                        .as_ref()
                        .map(|tmpl| vec![tmpl.input_sync, hid_flags]),
                    item::JAILBIRD if key == Key::Zoom => {
                        let Some(tmpl) = inv.jailbirds.template.as_ref() else {
                            return;
                        };
                        let held = release_state
                            .and_then(|state| state.started_at)
                            .map_or(0.0, |start| now - start);
                        Some(vec![if held >= f64::from(tmpl.charge_duration) {
                            crate::jailbird::msg::CHARGE_STARTED
                        } else {
                            crate::jailbird::msg::CHARGE_FAILED
                        }])
                    }
                    _ => None,
                }
            }
        };
        if let Some(data) = data {
            self.dummy_key_send(dummy, serial, item_type, &data, now);
        }
    }

    /// `KeycardItem.EquipUpdate` only listens for the cancel keys while inspecting.
    fn dummy_key_advertised(
        inventory: &Inventories,
        item_type: i32,
        serial: u16,
        descriptor: &Descriptor,
    ) -> bool {
        if crate::inventory::is_keycard(item_type)
            && descriptor.key != Key::InspectItem
            && !inventory.keycard_inspecting(serial)
        {
            return false;
        }
        // `FlashlightAttachment.EquipUpdate` polls the key only while the attachment is mounted.
        // An unmounted flashlight has no live listener, so the emulator never advertises the key.
        if descriptor.key == Key::ToggleFlashlight {
            let Some(template) = inventory.firearms.templates.get(item_type) else {
                return false;
            };
            let Some(sync_id) = template.attachment_table.flashlight_sync_id else {
                return false;
            };
            let mounted = inventory
                .firearms
                .get(serial)
                .is_some_and(|firearm| template.attachment_table.is_enabled(firearm.code, sync_id));
            if !mounted {
                return false;
            }
        }
        true
    }

    /// The implemented entries of `DummyActionCollector.ServerGetActions` for this dummy.
    /// The root providers are attached in the prefab's order: `Inventory` first, then
    /// `PlayerRoleManager`.
    fn collect_dummy_actions(&self, dummy: ConnectionId) -> Vec<DummyAction> {
        let mut actions = Vec::new();
        if let Some(inventory) = &self.inventories {
            let current = self.inventory_current(dummy);
            let human = self
                .roles
                .get(&dummy)
                .is_some_and(|r| crate::roles::is_human(r.role));
            // `Inventory.PopulateDummyActions` calls the same provider twice per item:
            // once under the serial category and once under the `(ANY)` category.
            let add_item_actions =
                |group: &str, serial: u16, item_type: i32, actions: &mut Vec<DummyAction>| {
                    let equipped = current == serial;
                    if !equipped && inventory.dummy_can_equip(serial, item_type) {
                        actions.push(DummyAction {
                            group: group.to_owned(),
                            name: "Equip".to_owned(),
                            kind: DummyActionKind::Equip(serial),
                        });
                    }
                    if equipped && inventory.allow_holster(serial) {
                        actions.push(DummyAction {
                            group: group.to_owned(),
                            name: "Holster".to_owned(),
                            kind: DummyActionKind::Holster,
                        });
                    }
                    if human
                        && inventory.dummy_can_drop(serial, item_type)
                        && self.searches.has_drop_template(item_type)
                    {
                        actions.push(DummyAction {
                            group: group.to_owned(),
                            name: "Drop".to_owned(),
                            kind: DummyActionKind::Drop(serial),
                        });
                    }
                    if human && equipped && inventory.is_usable(item_type) {
                        for (name, start) in
                            [("UsableItem->Start", true), ("UsableItem->Cancel", false)]
                        {
                            actions.push(DummyAction {
                                group: group.to_owned(),
                                name: name.to_owned(),
                                kind: DummyActionKind::Use(serial, start),
                            });
                        }
                    }
                    // `Scp330Bag.PopulateDummyActions`: one eat and one drop action per candy,
                    // listed eat-first when the bag is equipped.
                    if human && equipped && item_type == crate::inventory::item::SCP330 {
                        let candies = inventory.candies(dummy, serial).unwrap_or_default();
                        for (index, candy) in candies.iter().enumerate() {
                            actions.push(DummyAction {
                                group: group.to_owned(),
                                name: format!("Scp330Bag->Eat_{index}_{candy:?}"),
                                kind: DummyActionKind::CandyEat(serial, index),
                            });
                        }
                        for (index, candy) in candies.iter().enumerate() {
                            actions.push(DummyAction {
                                group: group.to_owned(),
                                name: format!("Scp330Bag->Drop_{index}_{candy:?}"),
                                kind: DummyActionKind::CandyDrop(serial, index),
                            });
                        }
                    }
                    // `DummyKeyEmulator.PopulateDummyActions`: each registered key gets Click
                    // and either Hold (not active yet) or Release (already held). The original
                    // registers a key only when a live module polls it; a holstered item has
                    // never done so, and showing its keys makes an unarmed dummy look armed.
                    if current != serial {
                        return;
                    }
                    for descriptor in inventory.dummy_key_actions(item_type) {
                        if !Self::dummy_key_advertised(inventory, item_type, serial, descriptor)
                            || !self.dummy_key_registrations.contains(&(
                                dummy,
                                serial,
                                descriptor.key,
                            ))
                        {
                            continue;
                        }
                        let state = self.dummy_key_state(dummy, serial, descriptor.key);
                        let commands = [
                            KeyCommand::Click,
                            if state.active {
                                KeyCommand::Release
                            } else {
                                KeyCommand::Hold
                            },
                        ];
                        for command in commands {
                            actions.push(DummyAction {
                                group: group.to_owned(),
                                name: format!("{}->{}", descriptor.key.name(), command.name()),
                                kind: DummyActionKind::Key(serial, descriptor.key, command),
                            });
                        }
                    }
                };
            for (serial, item_type) in inventory.items(dummy) {
                let Some(name) = self.schema.enum_name("ItemType", i64::from(item_type)) else {
                    continue;
                };
                let serial_group = format!("{name} (#{serial})");
                actions.push(category(&serial_group));
                add_item_actions(&serial_group, serial, item_type, &mut actions);
                let any_group = format!("{name} (ANY)");
                actions.push(category(&any_group));
                add_item_actions(&any_group, serial, item_type, &mut actions);
            }
        }
        if self.fpc.contains_key(&dummy) && self.motors.contains_key(&dummy) {
            actions.extend(movement_actions());
        }
        // `PlayerRoleManager.PopulateDummyActions`: a subroutine category appears only once its
        // ability has polled (registered) a key, and its key list follows the emulator state.
        for action in self.role_key_actions(dummy) {
            if !self
                .dummy_role_key_registrations
                .contains(&(dummy, action.category, action.key))
            {
                continue;
            }
            actions.push(category(action.category));
            let state = self
                .dummy_role_keys
                .get(&(dummy, action.category, action.key))
                .copied()
                .unwrap_or_default();
            let commands = [
                KeyCommand::Click,
                if state.active {
                    KeyCommand::Release
                } else {
                    KeyCommand::Hold
                },
            ];
            for command in commands {
                actions.push(DummyAction {
                    group: action.category.to_owned(),
                    name: format!("{}->{}", action.key.name(), command.name()),
                    kind: DummyActionKind::RoleKey(action, command),
                });
            }
        }
        actions
    }

    pub fn dummy_actions(&self, dummy: ConnectionId) -> Vec<(String, String, bool)> {
        self.collect_dummy_actions(dummy)
            .into_iter()
            .map(|action| {
                let category = matches!(action.kind, DummyActionKind::Category);
                (action.group, action.name, category)
            })
            .collect()
    }

    /// `ActionDummyCommand`: a category header selects the following actions, and only
    /// entries under that header with the requested name are invoked. Repeated `(ANY)`
    /// categories are therefore executed once per item, not as one merged action.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_dummy_action(
        &mut self,
        dummy: ConnectionId,
        group: &str,
        name: &str,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) -> usize {
        let module = group.replace(' ', "_");
        let wanted = name.replace(' ', "_");
        let mut selected = false;
        let mut count = 0;
        for action in self.collect_dummy_actions(dummy) {
            let action_name = action.name.replace(' ', "_");
            if matches!(action.kind, DummyActionKind::Category) {
                selected = action_name == module;
                continue;
            }
            if !selected || action_name != wanted {
                continue;
            }
            count += 1;
            match action.kind {
                DummyActionKind::Equip(serial) => {
                    self.select_inventory_item(dummy, serial, players, world, server, now);
                    continue;
                }
                DummyActionKind::Holster => {
                    self.select_inventory_item(dummy, 0, players, world, server, now);
                    continue;
                }
                DummyActionKind::Drop(serial) => {
                    let mut payload = NetworkWriter::new();
                    payload.write_u16(serial).write_bool(false);
                    self.on_drop(dummy, payload.as_bytes(), players, world, server, now);
                    continue;
                }
                DummyActionKind::Use(serial, start) => {
                    let mut payload = NetworkWriter::new();
                    payload.write_u8(u8::from(!start)).write_u16(serial);
                    self.on_usable_with_simulation(
                        dummy,
                        payload.as_bytes(),
                        server,
                        now,
                        self.simulation_now,
                    );
                    continue;
                }
                DummyActionKind::CandyEat(serial, index) => {
                    self.dummy_candy(dummy, serial, index, false, players, world, server, now);
                    continue;
                }
                DummyActionKind::CandyDrop(serial, index) => {
                    self.dummy_candy(dummy, serial, index, true, players, world, server, now);
                    continue;
                }
                DummyActionKind::Key(serial, key, command) => {
                    self.dummy_key_command(dummy, serial, key, command);
                    continue;
                }
                DummyActionKind::RoleKey(action, command) => {
                    Self::set_key_state(
                        &mut self.dummy_role_keys,
                        (dummy, action.category, action.key),
                        command,
                    );
                    continue;
                }
                DummyActionKind::Category => continue,
                _ => {}
            }
            let Some(role) = self.roles.get(&dummy).copied() else {
                continue;
            };
            let Some(state) = self.fpc.get(&dummy).copied() else {
                continue;
            };
            let pitch = -MAX_LOOK_ANGLE
                + (2.0 * MAX_LOOK_ANGLE) * f32::from(state.rot_v) / f32::from(u16::MAX);
            match action.kind {
                DummyActionKind::Horizontal(delta) => {
                    self.dummy_look(dummy, role.yaw + delta, pitch)
                }
                DummyActionKind::Vertical(delta) => self.dummy_look(dummy, role.yaw, pitch + delta),
                DummyActionKind::Move(local, distance) => {
                    let yaw = role.yaw.to_radians();
                    let right = [yaw.cos(), 0.0, -yaw.sin()];
                    let forward = [yaw.sin(), 0.0, yaw.cos()];
                    let direction = add(scale(right, local[0]), scale(forward, local[1]));
                    let position = self
                        .waypoints
                        .relative(add(role.position, scale(direction, distance)));
                    if let Some(motor) = self.motors.get_mut(&dummy) {
                        motor.set_dummy_received(position);
                    }
                }
                DummyActionKind::Jump => {
                    let Some(stats) = self.spawnpoints.stats(role.role as i32) else {
                        continue;
                    };
                    let multiplier = self.effects.jump_multiplier(dummy, self.simulation_now);
                    if multiplier > 0.0 {
                        if let Some(motor) = self.motors.get_mut(&dummy) {
                            motor.force_dummy_jump(stats.speeds.jump * multiplier);
                        }
                        if let Some(state) = self.fpc.get_mut(&dummy) {
                            state.grounded = false;
                        }
                    }
                }
                DummyActionKind::Category
                | DummyActionKind::Equip(_)
                | DummyActionKind::Holster
                | DummyActionKind::Drop(_)
                | DummyActionKind::Use(_, _)
                | DummyActionKind::CandyEat(_, _)
                | DummyActionKind::CandyDrop(_, _)
                | DummyActionKind::Key(_, _, _)
                | DummyActionKind::RoleKey(_, _) => {}
            }
        }
        count
    }

    fn dummy_look(&mut self, dummy: ConnectionId, yaw: f32, pitch: f32) {
        if let Some(role) = self.roles.get_mut(&dummy) {
            role.yaw = yaw.rem_euclid(360.0);
        }
        if let Some(state) = self.fpc.get_mut(&dummy) {
            state.rot_h = crate::roles::sync_horizontal(
                self.waypoints.relative_yaw(state.position.waypoint, yaw),
            );
            state.rot_v = (((pitch.clamp(-MAX_LOOK_ANGLE, MAX_LOOK_ANGLE) + MAX_LOOK_ANGLE)
                / (2.0 * MAX_LOOK_ANGLE))
                * f32::from(u16::MAX))
            .round_ties_even() as u16;
        }
    }

    /// `Scp330NetworkHandler.ServerSelectCandy` / `ServerDropCandy` on a dummy's bag.
    #[allow(clippy::too_many_arguments)]
    fn dummy_candy(
        &mut self,
        dummy: ConnectionId,
        serial: u16,
        index: usize,
        drop: bool,
        players: &Players,
        world: &mut World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let Some(value) = i8::try_from(index + 1).ok() else {
            return;
        };
        let mut payload = NetworkWriter::new();
        payload
            .write_u16(serial)
            .write_i8(if drop { -value } else { value });
        self.on_candy_selection(dummy, payload.as_bytes(), players, world, server, now);
    }

    /// Add or remove the follower, as `FollowDummyCommand` does.
    pub fn toggle_dummy_follow(&mut self, dummy: ConnectionId, target: ConnectionId) {
        if self.dummy_followers.remove(&dummy).is_none() {
            self.dummy_followers.insert(dummy, target);
        }
    }

    pub fn dummy_follow_target(&self, dummy: ConnectionId) -> Option<ConnectionId> {
        self.dummy_followers.get(&dummy).copied()
    }

    pub(super) fn update_dummy_followers(&mut self, server: &mut MirrorServer, dt: f32, now: f64) {
        let followers: Vec<_> = self.dummy_followers.iter().map(|(&d, &t)| (d, t)).collect();
        for (dummy, target) in followers {
            let positions = self.roles.get(&dummy).zip(self.roles.get(&target));
            let Some((from, to)) = positions.map(|(a, b)| (a.position, b.position)) else {
                self.dummy_followers.remove(&dummy);
                continue;
            };
            if !self.fpc.contains_key(&dummy) || !self.fpc.contains_key(&target) {
                self.dummy_followers.remove(&dummy);
                continue;
            }
            let direction = sub(to, from);
            let distance = length(direction);
            if !distance.is_finite() {
                self.dummy_followers.remove(&dummy);
            } else if distance > MAX_DISTANCE {
                self.teleport(dummy, to, server, now);
            } else if distance >= MIN_DISTANCE {
                let destination = add(from, scale(direction, dt * FOLLOW_SPEED / distance));
                let relative = self.waypoints.relative(destination);
                if let Some(motor) = self.motors.get_mut(&dummy) {
                    motor.set_dummy_received(relative);
                }
                let yaw = direction[0].atan2(direction[2]).to_degrees();
                let horizontal = (direction[0].powi(2) + direction[2].powi(2)).sqrt();
                let pitch = direction[1].atan2(horizontal).to_degrees();
                self.dummy_look(dummy, yaw, pitch);
            }
        }
    }
}
