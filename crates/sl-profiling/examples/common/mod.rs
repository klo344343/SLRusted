//! Shared fixed workload for overhead comparisons.
//!
//! Every variant (feature off, feature on, collection on, counting allocator)
//! runs exactly the same code. The spans are the only difference between builds.

use sl_profiling::{begin, scopes};

pub fn run(iterations: usize) {
    let mut accumulator = 0_u64;
    for index in 0..iterations as u64 {
        let _tick = begin(scopes::GAME_TICK);
        {
            let _movement = begin(scopes::MOVEMENT);
            accumulator = accumulator.wrapping_add(index.rotate_left(7));
        }
        {
            let _inventory = begin(scopes::INVENTORY);
            let mut slots = [0_u64; 16];
            for (slot, value) in slots.iter_mut().enumerate() {
                *value = accumulator.wrapping_mul(slot as u64 + 1);
            }
            accumulator ^= slots[(index % slots.len() as u64) as usize];
        }
        {
            let _replication = begin(scopes::REPLICATION);
            // One small heap allocation per iteration makes the counting
            // allocator comparison meaningful without changing the span count.
            let mut payload = Vec::with_capacity(4);
            payload.push(accumulator);
            accumulator = accumulator
                .wrapping_add(payload[0])
                .wrapping_add(std::hint::black_box(index));
        }
    }
    std::hint::black_box(accumulator);
}
