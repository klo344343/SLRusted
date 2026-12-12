//! `NetworkBehaviour` state serialization: SyncVars, `SyncList`s, the per-component safety byte
//! and `NetworkIdentity`'s dirty masks.
//!
//! Values are kept pre-encoded (the bytes their Mirror writer produces); typing them is the job
//! of the game layer.

use crate::buffer::NetworkWriter;

/// `Mirror.SyncMode`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncMode {
    #[default]
    Observers,
    Owner,
}

/// `Mirror.SyncDirection`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncDirection {
    #[default]
    ServerToClient,
    ClientToServer,
}

/// SyncVars of one component. Dirty bits run through the class hierarchy (base class first);
/// each class that declares SyncVars writes its own copy of the 64-bit dirty mask in deltas.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncVars {
    /// Number of SyncVars each class level declares, base first.
    levels: Vec<usize>,
    values: Vec<Vec<u8>>,
    dirty: u64,
}

impl SyncVars {
    /// `values` holds every SyncVar's encoded value in dirty-bit order.
    pub fn new(levels: Vec<usize>, values: Vec<Vec<u8>>) -> Self {
        assert_eq!(levels.iter().sum::<usize>(), values.len(), "SyncVar count");
        assert!(values.len() <= 64, "at most 64 SyncVars");
        Self {
            levels,
            values,
            dirty: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn get(&self, index: usize) -> &[u8] {
        &self.values[index]
    }

    /// The generated setter: marks the SyncVar dirty only when the value changes.
    pub fn set(&mut self, index: usize, value: Vec<u8>) -> bool {
        if self.values[index] == value {
            return false;
        }
        self.values[index] = value;
        self.dirty |= 1 << index;
        true
    }

    pub fn dirty_bits(&self) -> u64 {
        self.dirty
    }

    /// `SetSyncVarDirtyBit`.
    pub fn set_dirty_bits(&mut self, bits: u64) {
        self.dirty |= bits;
    }

    /// `NetworkBehaviour.SetDirty`.
    pub fn set_all_dirty(&mut self) {
        self.dirty = u64::MAX;
    }

    pub fn clear_dirty(&mut self) {
        self.dirty = 0;
    }

    /// The Weaver-generated `SerializeSyncVars` chain.
    pub fn serialize(&self, w: &mut NetworkWriter, initial: bool) {
        let mut index = 0;
        for &count in &self.levels {
            if count == 0 {
                continue;
            }
            if !initial {
                w.write_u64(self.dirty);
            }
            for i in index..index + count {
                if initial || self.dirty & (1 << i) != 0 {
                    w.write_bytes(&self.values[i]);
                }
            }
            index += count;
        }
    }
}

/// `SyncList<T>.Operation`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListChange {
    Add(Vec<u8>),
    Clear,
    Insert(u32, Vec<u8>),
    RemoveAt(u32),
    Set(u32, Vec<u8>),
}

/// `Mirror.SyncList<T>` with encoded items.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncList {
    items: Vec<Vec<u8>>,
    changes: Vec<ListChange>,
}

impl SyncList {
    /// Temporarily replace the initial items while preserving pending deltas and their skip count.
    pub fn swap_initial_items(&mut self, items: &mut Vec<Vec<u8>>) {
        std::mem::swap(&mut self.items, items);
    }
    pub fn items(&self) -> &[Vec<u8>] {
        &self.items
    }

    /// Applies a change and records it for the next delta.
    pub fn apply(&mut self, change: ListChange) {
        match &change {
            ListChange::Add(item) => self.items.push(item.clone()),
            ListChange::Clear => self.items.clear(),
            ListChange::Insert(i, item) => self.items.insert(*i as usize, item.clone()),
            ListChange::RemoveAt(i) => {
                self.items.remove(*i as usize);
            }
            ListChange::Set(i, item) => self.items[*i as usize] = item.clone(),
        }
        self.changes.push(change);
    }

    /// Replaces the items without recording changes, like adding to a list nobody observes yet
    /// (`IsRecording` is false before the object is spawned).
    pub fn reset(&mut self, items: Vec<Vec<u8>>) {
        self.items = items;
        self.changes.clear();
    }

    /// Replaces a `SyncList<byte>` snapshot, reusing the already encoded item buffers.
    pub fn reset_bytes(&mut self, bytes: &[u8]) {
        self.items.truncate(bytes.len());
        for (item, &byte) in self.items.iter_mut().zip(bytes) {
            item.resize(1, byte);
            item[0] = byte;
        }
        self.items
            .extend(bytes[self.items.len()..].iter().map(|&byte| vec![byte]));
        self.changes.clear();
    }

    pub fn has_changes(&self) -> bool {
        !self.changes.is_empty()
    }

    pub fn clear_changes(&mut self) {
        self.changes.clear();
    }

    /// `OnSerializeAll`: the items, then how many changes the receiver should skip.
    pub fn serialize_all(&self, w: &mut NetworkWriter) {
        w.write_u32(self.items.len() as u32);
        for item in &self.items {
            w.write_bytes(item);
        }
        w.write_u32(self.changes.len() as u32);
    }

    pub fn serialize_delta(&self, w: &mut NetworkWriter) {
        w.write_u32(self.changes.len() as u32);
        for change in &self.changes {
            match change {
                ListChange::Add(item) => {
                    w.write_u8(0).write_bytes(item);
                }
                ListChange::Clear => {
                    w.write_u8(1);
                }
                ListChange::Insert(i, item) => {
                    w.write_u8(2).write_u32(*i).write_bytes(item);
                }
                ListChange::RemoveAt(i) => {
                    w.write_u8(3).write_u32(*i);
                }
                ListChange::Set(i, item) => {
                    w.write_u8(4).write_u32(*i).write_bytes(item);
                }
            }
        }
    }
}

/// The replicated state of one `NetworkBehaviour`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComponentState {
    pub sync_mode: SyncMode,
    pub sync_direction: SyncDirection,
    /// `syncInterval`, seconds.
    pub sync_interval: f64,
    pub last_sync_time: f64,
    pub sync_vars: SyncVars,
    pub lists: Vec<SyncList>,
    /// Bytes a class's own `OnSerialize` appends after `base.OnSerialize` in the initial state
    /// only (e.g. `AdminToyBase`'s parent id, `WaypointToy`'s waypoint id).
    pub initial_tail: Vec<u8>,
}

impl ComponentState {
    pub fn new(sync_vars: SyncVars, lists: usize) -> Self {
        Self {
            sync_vars,
            lists: vec![SyncList::default(); lists],
            ..Default::default()
        }
    }

    pub fn list_dirty_bits(&self) -> u64 {
        self.lists
            .iter()
            .enumerate()
            .filter(|(_, l)| l.has_changes())
            .fold(0, |m, (i, _)| m | 1 << i)
    }

    /// `NetworkBehaviour.IsDirty`: something changed and the sync interval has passed.
    pub fn is_dirty(&self, now: f64) -> bool {
        (self.sync_vars.dirty_bits() | self.list_dirty_bits()) != 0
            && now - self.last_sync_time >= self.sync_interval
    }

    /// `ClearAllDirtyBits`.
    pub fn clear_dirty(&mut self, now: f64) {
        self.last_sync_time = now;
        self.sync_vars.clear_dirty();
        self.lists.iter_mut().for_each(SyncList::clear_changes);
    }

    /// The default `OnSerialize`: sync objects, then SyncVars.
    pub fn on_serialize(&self, w: &mut NetworkWriter, initial: bool) {
        if initial {
            self.lists.iter().for_each(|l| l.serialize_all(w));
        } else {
            let mask = self.list_dirty_bits();
            w.write_u64(mask);
            for (i, list) in self.lists.iter().enumerate() {
                if mask & (1 << i) != 0 {
                    list.serialize_delta(w);
                }
            }
        }
        self.sync_vars.serialize(w, initial);
        if initial {
            w.write_bytes(&self.initial_tail);
        }
    }
}

/// A component as `NetworkIdentity` sees it. Components with a custom `OnSerialize` override
/// `on_serialize`.
pub trait Component {
    fn state(&self) -> &ComponentState;
    fn state_mut(&mut self) -> &mut ComponentState;

    fn on_serialize(&self, w: &mut NetworkWriter, initial: bool) {
        self.state().on_serialize(w, initial);
    }
}

impl Component for ComponentState {
    fn state(&self) -> &ComponentState {
        self
    }

    fn state_mut(&mut self) -> &mut ComponentState {
        self
    }
}

/// `NetworkBehaviour.Serialize`: a placeholder byte, the body, then the byte becomes the body
/// length's low 8 bits (the receiver's safety check). The body is written straight into `w`, so
/// neither the body nor its writer has to be allocated for every component. If `on_serialize`
/// panics, the writer is rolled back to `start` and the panic is resumed: no partial component may
/// be emitted as if it were complete.
pub fn serialize_component(c: &dyn Component, w: &mut NetworkWriter, initial: bool) {
    let start = w.len();
    w.write_u8(0);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        c.on_serialize(w, initial);
    }));
    if let Err(payload) = result {
        w.truncate(start);
        std::panic::resume_unwind(payload);
    }
    let body_len = w.len() - start - 1;
    w.patch_u8(start, body_len as u8);
}

/// `(uint)(1 << i)` as C# computes it (the shift count is masked to 5 bits).
fn component_bit(i: usize) -> u64 {
    (1u32 << (i & 31)) as u64
}

/// Reusable writers for [`serialize_server_with`]. A replication loop keeps one of these instead
/// of allocating three `NetworkWriter`s per object (and one per component before the in-place
/// form of [`serialize_component`]).
#[derive(Default)]
pub struct SerializationScratch {
    owner: NetworkWriter,
    observers: NetworkWriter,
    component: NetworkWriter,
}

impl SerializationScratch {
    pub fn new() -> Self {
        Self::default()
    }
}

/// `NetworkIdentity.SerializeServer` with caller-owned scratch buffers. Writer capacities survive
/// between calls; only the returned payloads are owned, once per object instead of once per
/// component or observer.
pub fn serialize_server_with(
    scratch: &mut SerializationScratch,
    components: &mut [&mut dyn Component],
    initial: bool,
    now: f64,
) -> (Vec<u8>, Vec<u8>) {
    serialize_server_writers(scratch, components, initial, now, false);
    (
        scratch.owner.as_bytes().to_vec(),
        scratch.observers.as_bytes().to_vec(),
    )
}

/// Serialize directly into the tick plan's retained payload buffers.
pub fn serialize_server_into(
    scratch: &mut SerializationScratch,
    components: &mut [&mut dyn Component],
    now: f64,
    owner: &mut Vec<u8>,
    observers: &mut Vec<u8>,
) {
    scratch.owner = NetworkWriter::from_buffer(std::mem::take(owner));
    scratch.observers = NetworkWriter::from_buffer(std::mem::take(observers));
    serialize_server_writers(scratch, components, false, now, false);
    *owner = std::mem::take(&mut scratch.owner).into_bytes();
    *observers = std::mem::take(&mut scratch.observers).into_bytes();
}

/// [`serialize_server_into`], but reuses one serialization when both recipient variants select
/// exactly the same components. Returns `true` when the owner and observer payloads are
/// byte-identical: only `owner` is then filled and the caller must treat the empty `observers`
/// buffer as equal to it. Mirror's own `SerializeServer` writes the same bodies twice; identical
/// bytes for an identical dirty mask let one write serve both recipients.
///
/// When the selections differ the result is byte-for-byte the same as
/// [`serialize_server_into`] and the function returns `false`.
pub fn serialize_server_into_shared(
    scratch: &mut SerializationScratch,
    components: &mut [&mut dyn Component],
    now: f64,
    owner: &mut Vec<u8>,
    observers: &mut Vec<u8>,
) -> bool {
    scratch.owner = NetworkWriter::from_buffer(std::mem::take(owner));
    scratch.observers = NetworkWriter::from_buffer(std::mem::take(observers));
    let shared = serialize_server_writers(scratch, components, false, now, true);
    *owner = std::mem::take(&mut scratch.owner).into_bytes();
    *observers = std::mem::take(&mut scratch.observers).into_bytes();
    shared
}

/// The owner and observer dirty masks of one object, in component index order.
fn component_masks(components: &mut [&mut dyn Component], initial: bool, now: f64) -> (u64, u64) {
    let (mut owner_mask, mut observers_mask) = (0u64, 0u64);
    for (i, c) in components.iter().enumerate() {
        let s = c.state();
        let dirty = s.is_dirty(now);
        if initial || (s.sync_direction == SyncDirection::ServerToClient && dirty) {
            owner_mask |= component_bit(i);
        }
        if s.sync_mode == SyncMode::Observers && (initial || dirty) {
            observers_mask |= component_bit(i);
        }
    }
    (owner_mask, observers_mask)
}

/// Writes both payloads. `share_equal_masks` selects the single-payload form: when both masks are
/// equal the bodies are written once into `owner` and `observers` is left empty. Returns whether
/// that happened.
fn serialize_server_writers(
    scratch: &mut SerializationScratch,
    components: &mut [&mut dyn Component],
    initial: bool,
    now: f64,
    share_equal_masks: bool,
) -> bool {
    let (owner_mask, observers_mask) = component_masks(components, initial, now);
    scratch.owner.clear();
    scratch.observers.clear();
    scratch.component.clear();
    if share_equal_masks && owner_mask == observers_mask {
        if owner_mask != 0 {
            scratch.owner.write_var_u64(owner_mask);
            for (i, c) in components.iter_mut().enumerate() {
                if owner_mask & component_bit(i) == 0 {
                    continue;
                }
                serialize_component(&**c, &mut scratch.owner, initial);
                if !initial {
                    c.state_mut().clear_dirty(now);
                }
            }
        }
        return true;
    }
    if owner_mask != 0 {
        scratch.owner.write_var_u64(owner_mask);
    }
    if observers_mask != 0 {
        scratch.observers.write_var_u64(observers_mask);
    }
    if owner_mask | observers_mask != 0 {
        for (i, c) in components.iter_mut().enumerate() {
            let (to_owner, to_observers) = (
                owner_mask & component_bit(i) != 0,
                observers_mask & component_bit(i) != 0,
            );
            if !to_owner && !to_observers {
                continue;
            }
            scratch.component.clear();
            serialize_component(&**c, &mut scratch.component, initial);
            if to_owner {
                scratch.owner.write_bytes(scratch.component.as_bytes());
            }
            if to_observers {
                scratch.observers.write_bytes(scratch.component.as_bytes());
            }
            if !initial {
                c.state_mut().clear_dirty(now);
            }
        }
    }
    false
}

/// `NetworkIdentity.SerializeServer`: the payloads for the owner and for other observers.
/// Either is empty when nothing is dirty for it.
pub fn serialize_server(
    components: &mut [&mut dyn Component],
    initial: bool,
    now: f64,
) -> (Vec<u8>, Vec<u8>) {
    let mut scratch = SerializationScratch::new();
    serialize_server_with(&mut scratch, components, initial, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toy() -> ComponentState {
        // AdminToyBase (5 SyncVars) <- PrimitiveObjectToy (3 SyncVars).
        ComponentState::new(
            SyncVars::new(vec![5, 3], (0..8u8).map(|i| vec![i]).collect()),
            0,
        )
    }

    #[test]
    fn delta_serialization_keeps_caller_buffers_and_wire_bytes() {
        let mut expected = toy();
        let mut actual = toy();
        expected.sync_vars.set(1, vec![11]);
        actual.sync_vars.set(1, vec![11]);
        let bytes = serialize_server(&mut [&mut expected], false, 1.0);
        let mut owner = Vec::with_capacity(128);
        let mut observers = Vec::with_capacity(128);
        let owner_ptr = owner.as_ptr();
        let observers_ptr = observers.as_ptr();
        serialize_server_into(
            &mut SerializationScratch::new(),
            &mut [&mut actual],
            1.0,
            &mut owner,
            &mut observers,
        );
        assert_eq!(
            (owner.as_ptr(), observers.as_ptr()),
            (owner_ptr, observers_ptr)
        );
        assert_eq!((owner, observers), bytes);
    }

    #[test]
    fn deltas_repeat_the_mask_per_level() {
        let mut c = toy();
        c.sync_vars.set(1, vec![0xA1]);
        c.sync_vars.set(6, vec![0xA6]);
        let mut w = NetworkWriter::new();
        c.on_serialize(&mut w, false);
        let mut expected = vec![0u8; 8];
        expected.extend([
            0x42, 0, 0, 0, 0, 0, 0, 0, 0xA1, 0x42, 0, 0, 0, 0, 0, 0, 0, 0xA6,
        ]);
        assert_eq!(w.as_bytes(), &expected[..]);
    }

    #[test]
    fn identity_masks_and_safety_bytes() {
        let mut a = toy();
        let mut b = toy();
        b.sync_mode = SyncMode::Owner;
        let (owner, observers) = serialize_server(&mut [&mut a, &mut b], true, 0.0);
        assert_eq!(owner[0], 0b11);
        assert_eq!(observers[0], 0b01);
        assert_eq!(owner[1], 8);
        assert_eq!(owner.len(), 1 + 2 * 9);

        let (owner, observers) = serialize_server(&mut [&mut a, &mut b], false, 1.0);
        assert!(owner.is_empty() && observers.is_empty());
        b.sync_vars.set(0, vec![9]);
        let (owner, observers) = serialize_server(&mut [&mut a, &mut b], false, 1.0);
        assert_eq!(owner[0], 0b10);
        assert!(observers.is_empty());
        assert!(!b.is_dirty(1.0));
    }

    #[test]
    fn in_place_component_serialization_preserves_the_prefix() {
        let c = toy();
        let mut prefixed = NetworkWriter::new();
        prefixed.write_u8(0xAA);
        serialize_component(&c, &mut prefixed, true);
        let mut plain = NetworkWriter::new();
        serialize_component(&c, &mut plain, true);
        assert_eq!(prefixed.as_bytes()[0], 0xAA);
        assert_eq!(&prefixed.as_bytes()[1..], plain.as_bytes());
    }

    #[test]
    fn safety_byte_keeps_the_legacy_low_byte_semantics_for_long_bodies() {
        let c = ComponentState::new(SyncVars::new(vec![1], vec![vec![0x5A; 300]]), 0);
        let mut w = NetworkWriter::new();
        serialize_component(&c, &mut w, true);
        assert_eq!(w.as_bytes()[0], (300 & 0xFF) as u8);
        assert_eq!(w.len(), 301);
    }

    #[test]
    fn panicking_serialization_leaves_no_partial_component() {
        struct PanickingComponent {
            state: ComponentState,
            fail: bool,
        }

        impl Component for PanickingComponent {
            fn state(&self) -> &ComponentState {
                &self.state
            }

            fn state_mut(&mut self) -> &mut ComponentState {
                &mut self.state
            }

            fn on_serialize(&self, w: &mut NetworkWriter, initial: bool) {
                w.write_u8(0x11);
                if self.fail {
                    panic!("serialization failed");
                }
                self.state.on_serialize(w, initial);
            }
        }

        let mut w = NetworkWriter::new();
        w.write_u8(0xAA);
        let failing = PanickingComponent {
            state: toy(),
            fail: true,
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            serialize_component(&failing, &mut w, true);
        }));
        assert!(result.is_err());
        assert_eq!(w.as_bytes(), &[0xAA], "partial bytes must be rolled back");

        let working = PanickingComponent {
            state: toy(),
            fail: false,
        };
        serialize_component(&working, &mut w, true);
        let mut expected = NetworkWriter::new();
        serialize_component(&working, &mut expected, true);
        assert_eq!(&w.as_bytes()[1..], expected.as_bytes());
    }

    #[test]
    fn scratch_serialization_is_byte_identical_and_reusable() {
        fn dirty_components() -> (ComponentState, ComponentState) {
            let mut a = toy();
            let mut b = toy();
            b.sync_mode = SyncMode::Owner;
            a.sync_vars.set(0, vec![0xA1]);
            b.sync_vars.set(0, vec![0xB1]);
            (a, b)
        }

        let (mut a, mut b) = dirty_components();
        let expected = serialize_server(&mut [&mut a, &mut b], false, 1.0);
        let mut scratch = SerializationScratch::new();
        for now in [1.0, 2.0, 3.0] {
            let (mut a, mut b) = dirty_components();
            let actual = serialize_server_with(&mut scratch, &mut [&mut a, &mut b], false, now);
            assert_eq!(
                actual, expected,
                "reused writers must not leak earlier state"
            );
        }
        assert!(!scratch.owner.is_empty() || !scratch.observers.is_empty());
    }

    #[test]
    fn shared_serialization_matches_the_two_writer_form() {
        fn check(build: impl Fn() -> Vec<Box<dyn Component>>) {
            let mut expected_owner = Vec::new();
            let mut expected_observers = Vec::new();
            {
                let mut components = build();
                let mut refs: Vec<&mut dyn Component> = components
                    .iter_mut()
                    .map(|c| &mut **c as &mut dyn Component)
                    .collect();
                serialize_server_into(
                    &mut SerializationScratch::new(),
                    &mut refs,
                    1.0,
                    &mut expected_owner,
                    &mut expected_observers,
                );
            }
            let mut owner = Vec::with_capacity(64);
            let mut observers = Vec::with_capacity(64);
            let shared = {
                let mut components = build();
                let mut refs: Vec<&mut dyn Component> = components
                    .iter_mut()
                    .map(|c| &mut **c as &mut dyn Component)
                    .collect();
                serialize_server_into_shared(
                    &mut SerializationScratch::new(),
                    &mut refs,
                    1.0,
                    &mut owner,
                    &mut observers,
                )
            };
            assert_eq!(
                shared,
                expected_owner == expected_observers,
                "sharing is only valid for byte-identical payloads"
            );
            assert_eq!(owner, expected_owner);
            if shared {
                assert!(observers.is_empty(), "the shared half stays empty");
                assert_eq!(owner, expected_observers);
            } else {
                assert_eq!(observers, expected_observers);
            }
        }

        // A default component selects the same mask for owner and observers.
        check(|| {
            let mut c = toy();
            c.sync_vars.set(1, vec![11]);
            vec![Box::new(c)]
        });
        // Owner-only: the observer payload is empty, so the two selections differ.
        check(|| {
            let mut c = toy();
            c.sync_mode = SyncMode::Owner;
            c.sync_vars.set(1, vec![11]);
            vec![Box::new(c)]
        });
        // One owner-only and one observer component: both payloads are non-empty and differ.
        check(|| {
            let mut owned = toy();
            owned.sync_mode = SyncMode::Owner;
            owned.sync_vars.set(0, vec![0xB1]);
            let mut shared = toy();
            shared.sync_vars.set(3, vec![0xC3]);
            vec![Box::new(owned), Box::new(shared)]
        });
        // Nothing dirty: both payloads are empty, which is trivially shared.
        check(|| vec![Box::new(toy())]);
    }

    #[test]
    fn shared_serialization_clears_dirty_bits_unconditionally() {
        let mut plain = toy();
        let mut shared = toy();
        plain.sync_vars.set(0, vec![1]);
        shared.sync_vars.set(0, vec![1]);
        let mut owner = Vec::new();
        let mut observers = Vec::new();
        assert!(serialize_server_into_shared(
            &mut SerializationScratch::new(),
            &mut [&mut shared],
            1.0,
            &mut owner,
            &mut observers,
        ));
        assert!(!shared.is_dirty(1.0));
        let mut reference_owner = Vec::new();
        let mut reference_observers = Vec::new();
        serialize_server_into(
            &mut SerializationScratch::new(),
            &mut [&mut plain],
            1.0,
            &mut reference_owner,
            &mut reference_observers,
        );
        assert!(!plain.is_dirty(1.0));
        assert_eq!(owner, reference_owner);
        assert!(observers.is_empty());
    }
}
