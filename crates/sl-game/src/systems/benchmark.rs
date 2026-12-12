//! Manual benchmark harness for the declarative registry and pure gameplay computations.
//!
//! Run with:
//!
//! ```sh
//! cargo test -p sl-game --lib systems::benchmark -- --ignored --nocapture
//! ```
//!
//! The harness is deliberately data-free and side-effect-free: it measures registry lookup,
//! expiry planning, stamina and cooldown computation, and an ordered application loop for 20,
//! 64 and 100 simulated players. It does not instantiate `Session`, `World`, physics or Mirror.
//! The printed numbers are medians of repeated in-process runs and are only comparable on the
//! same machine and build profile. They are not a full server tick budget.

use std::collections::HashMap;
use std::hint::black_box;
use std::time::{Duration, Instant};

use sl_mapgen::data::{AnimationCurveData, KeyframeData};
use sl_net::ConnectionId;

use super::cooldown::Cooldown;
use super::effect_plan::{ExpiryPlan, plan_into};
use super::stamina::{StaminaInput, advance};
use super::{LEGACY_ORDER, SYSTEMS, by_id};
use crate::effects::Effect;
use crate::motor::state;

const PLAYER_COUNTS: [usize; 3] = [20, 64, 100];
const SAMPLES: usize = 7;
const REPEATS: usize = 256;

fn curve() -> AnimationCurveData {
    let key = |time, value, slope| KeyframeData {
        time,
        value,
        in_slope: slope,
        out_slope: slope,
        weighted_mode: 0,
        in_weight: 0.0,
        out_weight: 0.0,
    };
    AnimationCurveData {
        keys: vec![
            key(0.0, 0.0, 0.0),
            key(1.0, 0.0, 0.0),
            key(4.11, 0.126, 0.00926),
        ],
        pre_infinity: 2,
        post_infinity: 2,
    }
}

fn expires(players: usize) -> HashMap<(ConnectionId, Effect), f64> {
    let mut expires = HashMap::with_capacity(players * 2);
    for conn in 0..players as ConnectionId {
        expires.insert((conn, Effect::Bleeding), 10.0 + (conn % 5) as f64);
        if conn % 3 == 0 {
            expires.insert((conn, Effect::WhiteCandy), 11.0 + (conn % 7) as f64);
        }
    }
    expires
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

fn timed<F: FnMut()>(mut work: F) -> Duration {
    let start = Instant::now();
    for _ in 0..REPEATS {
        work();
        black_box(());
    }
    start.elapsed()
}

#[test]
#[ignore = "manual benchmark; run with --ignored --nocapture"]
fn registry_and_pure_computation_cost() {
    let curve = curve();

    for &players in &PLAYER_COUNTS {
        let expires = expires(players);
        let mut plan = ExpiryPlan::default();
        let mut cooldowns: Vec<Cooldown> = (0..players).map(|_| Cooldown::new(0.4)).collect();

        let mut registry = Vec::with_capacity(SAMPLES);
        let mut planning = Vec::with_capacity(SAMPLES);
        let mut stamina = Vec::with_capacity(SAMPLES);
        let mut cooldown = Vec::with_capacity(SAMPLES);
        let mut commit = Vec::with_capacity(SAMPLES);

        for _ in 0..SAMPLES {
            registry.push(timed(|| {
                for index in 0..players {
                    black_box(by_id(LEGACY_ORDER[index % LEGACY_ORDER.len()]));
                }
                black_box(SYSTEMS.len());
            }));

            planning.push(timed(|| {
                plan_into(&expires, 12.0, &mut plan);
                black_box(plan.expired.len() + plan.white_candy.len());
            }));

            stamina.push(timed(|| {
                let mut total = 0.0f32;
                for conn in 0..players as ConnectionId {
                    let result = advance(StaminaInput {
                        value: (conn as f32 % 10.0) / 10.0,
                        curve: &curve,
                        state: state::WALKING,
                        dt: 1.0 / 60.0,
                        active_time: 100.0,
                        usage_multiplier: 1.3,
                        regen_multiplier: 1.0,
                        sprinting_disabled: false,
                        use_rate: 0.05,
                        spawn_immunity: 3.0,
                        regen_since: 90.0,
                        now: 100.0,
                    });
                    total += result.value;
                }
                black_box(total);
            }));

            cooldown.push(timed(|| {
                let mut ready = 0usize;
                for cooldown in &mut cooldowns {
                    if cooldown.is_ready(100.0) {
                        cooldown.trigger(100.0);
                        ready += 1;
                    }
                }
                black_box(ready);
            }));

            commit.push(timed(|| {
                plan_into(&expires, 12.0, &mut plan);
                let mut applied = 0usize;
                for expiry in &plan.expired {
                    black_box(expiry);
                    applied += 1;
                }
                black_box(applied);
            }));
        }

        println!(
            "players={players}: registry_lookup={:?} for {} lookups; expiry_plan={:?} for {} iterations; stamina={:?} for {} player-steps; cooldown={:?} for {} player-steps; commit={:?} for {} iterations",
            median(registry),
            players,
            median(planning),
            REPEATS,
            median(stamina),
            REPEATS * players,
            median(cooldown),
            REPEATS * players,
            median(commit),
            REPEATS,
        );
    }
}
