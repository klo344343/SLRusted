//! Isolated proof that the resource contracts permit real parallel execution.
//!
//! This file deliberately does not instantiate `Session` or start a runtime.
//! It uses only the public resource primitives so that the same construction
//! can be used by the future worker pool, scheduler and replication layers.

use std::collections::HashMap;
use std::sync::Arc;

use sl_game::resources::{BoundedWorkQueue, WorkEpoch};

fn assert_send<T: Send>() {}

#[test]
fn immutable_input_is_shared_and_independent_outputs_are_mutated_in_parallel() {
    assert_send::<sl_game::resources::PreparedWork<Vec<i64>>>();

    let input = Arc::new((0..512_i64).collect::<Vec<_>>());
    let mut left = Vec::with_capacity(input.len());
    let mut right = HashMap::with_capacity(input.len());
    let left_output = &mut left;
    let right_output = &mut right;

    std::thread::scope(|scope| {
        let left_input = Arc::clone(&input);
        let right_input = Arc::clone(&input);
        let a = scope.spawn(move || {
            for &value in left_input.iter() {
                left_output.push(value * 2);
            }
        });
        let b = scope.spawn(move || {
            for (index, &value) in right_input.iter().enumerate() {
                right_output.insert(index, value + 1);
            }
        });
        a.join().unwrap();
        b.join().unwrap();
    });

    assert_eq!(left.len(), 512);
    assert_eq!(right.len(), 512);
    assert_eq!(left[7], 14);
    assert_eq!(right[&7], 8);
}

#[test]
fn prepared_work_is_computed_in_parallel_and_committed_deterministically() {
    let epoch = WorkEpoch {
        world_id: 42,
        generation: 3,
        plan_revision: 9,
        player_epoch: 5,
        object_epoch: 101,
        input_epoch: 7,
    };
    let mut queue = BoundedWorkQueue::with_limits(4, 64);
    assert_eq!(queue.push(epoch, 8, vec![4_i64, 5]), Ok(0));
    assert_eq!(queue.push(epoch, 8, vec![6_i64, 7]), Ok(1));

    // Owner-thread preparation: the epoch is captured before the work leaves
    // the simulation thread, not forged by the worker.
    let prepared: Vec<_> = queue.drain_in_order().collect();
    let computed: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = prepared
            .into_iter()
            .map(|work| {
                scope.spawn(move || {
                    let sum: i64 = work.payload().iter().sum();
                    (work, sum)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect()
    });

    // Deterministic commit: order comes from the owner-assigned sequence,
    // never from thread completion order.
    let mut ordered = computed;
    ordered.sort_by_key(|(work, _)| work.sequence());
    assert_eq!(
        ordered.iter().map(|(_, sum)| *sum).collect::<Vec<_>>(),
        vec![9, 13]
    );
    assert!(ordered.iter().all(|(work, _)| work.epoch().matches(epoch)));
}

#[test]
fn stale_results_are_rejected_before_commit() {
    let current = WorkEpoch {
        world_id: 42,
        generation: 3,
        plan_revision: 9,
        player_epoch: 5,
        object_epoch: 102, // the object was replaced after preparation
        input_epoch: 7,
    };
    let stale = WorkEpoch {
        object_epoch: 101,
        ..current
    };
    let mut queue = BoundedWorkQueue::with_capacity(2);
    queue.push(stale, 0, vec![1_u8]).unwrap();
    queue.push(current, 0, vec![2_u8]).unwrap();
    assert_eq!(queue.retain_valid(current), 1);
    let survivors: Vec<_> = queue.drain_in_order().collect();
    assert_eq!(survivors.len(), 1);
    assert_eq!(survivors[0].payload(), &vec![2_u8]);
}
