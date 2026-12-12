//! Byte-level parity with the pre-optimization mirror-proto code at `8543b9b`.
//!
//! The helpers below are faithful, local transcriptions of that revision's Rust writers: a fresh
//! `NetworkWriter` per component body, an owned `Spawn` message, and no reusable buffer. They are
//! compared against today's in-place serialization, `SerializationScratch`, `SpawnRef` and
//! `NetworkWriter::from_buffer` on identical inputs.

use mirror_proto::component::{
    Component, ComponentState, SerializationScratch, SyncMode, SyncVars, serialize_server_with,
};
use mirror_proto::messages::{Spawn, SpawnRef, write_entity_state, write_spawn};
use mirror_proto::{NetworkWriter, message_id, messages};

fn component_bit(i: usize) -> u64 {
    (1u32 << (i & 31)) as u64
}

fn legacy_serialize_component(c: &dyn Component, initial: bool) -> Vec<u8> {
    let mut body = NetworkWriter::new();
    c.on_serialize(&mut body, initial);
    let mut w = NetworkWriter::new();
    w.write_u8(body.len() as u8).write_bytes(body.as_bytes());
    w.into_bytes()
}

fn legacy_serialize_server(
    components: &mut [&mut dyn Component],
    initial: bool,
    now: f64,
) -> (Vec<u8>, Vec<u8>) {
    let (mut owner_mask, mut observers_mask) = (0u64, 0u64);
    for (i, c) in components.iter().enumerate() {
        let s = c.state();
        let dirty = s.is_dirty(now);
        if initial
            || (s.sync_direction == mirror_proto::component::SyncDirection::ServerToClient && dirty)
        {
            owner_mask |= component_bit(i);
        }
        if s.sync_mode == SyncMode::Observers && (initial || dirty) {
            observers_mask |= component_bit(i);
        }
    }
    let (mut owner, mut observers) = (NetworkWriter::new(), NetworkWriter::new());
    if owner_mask != 0 {
        owner.write_var_u64(owner_mask);
    }
    if observers_mask != 0 {
        observers.write_var_u64(observers_mask);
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
            let bytes = legacy_serialize_component(&**c, initial);
            if to_owner {
                owner.write_bytes(&bytes);
            }
            if to_observers {
                observers.write_bytes(&bytes);
            }
            if !initial {
                c.state_mut().clear_dirty(now);
            }
        }
    }
    (owner.into_bytes(), observers.into_bytes())
}

fn legacy_spawn(spawn: &Spawn) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u16(message_id(messages::names::SPAWN));
    w.write_u32(spawn.net_id)
        .write_bool(spawn.is_local_player)
        .write_bool(spawn.is_owner)
        .write_u64(spawn.scene_id)
        .write_u32(spawn.asset_id)
        .write_vector3(spawn.position)
        .write_quaternion(spawn.rotation)
        .write_vector3(spawn.scale)
        .write_bytes_and_size(spawn.payload.as_deref());
    w.into_bytes()
}

fn legacy_entity_state(net_id: u32, payload: &[u8]) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_u16(message_id(messages::names::ENTITY_STATE));
    w.write_u32(net_id).write_bytes_and_size(Some(payload));
    w.into_bytes()
}

fn sample_states(count: usize, len: usize) -> Vec<ComponentState> {
    (0..count)
        .map(|i| {
            let mut state =
                ComponentState::new(SyncVars::new(vec![1], vec![vec![i as u8; len]]), 0);
            if i % 3 == 1 {
                state.sync_mode = SyncMode::Owner;
            }
            state
        })
        .collect()
}

fn as_components(states: &mut [ComponentState]) -> Vec<&mut dyn Component> {
    states
        .iter_mut()
        .map(|state| state as &mut dyn Component)
        .collect()
}

#[test]
fn initial_and_delta_serialization_match_the_baseline_for_empty_and_large_payloads() {
    for &(count, len) in &[(0usize, 0usize), (1, 0), (8, 1), (40, 4), (3, 70_000)] {
        for initial in [true, false] {
            let mut legacy_states = sample_states(count, len);
            let mut current_states = sample_states(count, len);
            if !initial {
                for (i, state) in legacy_states.iter_mut().enumerate() {
                    state.sync_vars.set_dirty_bits(component_bit(i));
                    state.last_sync_time = 0.0;
                }
                for (i, state) in current_states.iter_mut().enumerate() {
                    state.sync_vars.set_dirty_bits(component_bit(i));
                    state.last_sync_time = 0.0;
                }
            }
            let expected =
                legacy_serialize_server(&mut as_components(&mut legacy_states), initial, 1.0);
            let mut scratch = SerializationScratch::new();
            let actual = serialize_server_with(
                &mut scratch,
                &mut as_components(&mut current_states),
                initial,
                1.0,
            );
            assert_eq!(
                actual, expected,
                "count={count} len={len} initial={initial}"
            );

            // Reusing the same scratch must not leak bytes from a larger previous object.
            let mut smaller_legacy = sample_states(2, 1);
            let mut smaller_current = sample_states(2, 1);
            let expected_small =
                legacy_serialize_server(&mut as_components(&mut smaller_legacy), true, 1.0);
            let actual_small = serialize_server_with(
                &mut scratch,
                &mut as_components(&mut smaller_current),
                true,
                1.0,
            );
            assert_eq!(
                actual_small, expected_small,
                "scratch reuse after count={count}"
            );
        }
    }
}

#[test]
fn borrowed_spawn_and_entity_state_match_the_owned_baseline() {
    for payload in [None, Some(Vec::new()), Some(vec![0x5A; 70_000])] {
        let owned = Spawn {
            net_id: 0xDEAD_BEEF,
            is_local_player: true,
            is_owner: false,
            scene_id: 0x0123_4567_89AB_CDEF,
            asset_id: 0xCAFE_BABE,
            position: [1.0, -2.5, 3.25],
            rotation: [0.0, 0.0, 0.382_683_4, 0.923_879_5],
            scale: [2.0, 3.0, 4.0],
            payload: payload.clone(),
        };
        let expected = legacy_spawn(&owned);
        let mut current = NetworkWriter::new();
        write_spawn(&mut current, SpawnRef::from(&owned));
        assert_eq!(
            current.as_bytes(),
            expected,
            "spawn payload {:?}",
            payload.as_ref().map(Vec::len)
        );

        let bytes = payload.unwrap_or_default();
        let expected_state = legacy_entity_state(owned.net_id, &bytes);
        let mut current_state = NetworkWriter::from_buffer(vec![0xFF; 1000]);
        write_entity_state(&mut current_state, owned.net_id, &bytes);
        assert_eq!(
            current_state.as_bytes(),
            expected_state,
            "reused buffer must not retain previous bytes"
        );
    }
}
