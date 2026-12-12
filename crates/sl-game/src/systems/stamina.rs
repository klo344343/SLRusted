//! Pure stamina step extracted from `FpcStateProcessor.UpdateMovementState`.
//!
//! The old method mixed state mutation with curve evaluation. The calculation now has explicit
//! inputs and outputs, so it can run on a worker while the owner continues to own the player's
//! `StaminaStat`. `Stamina::update_with_regen` applies the result in the original owner order.

use sl_mapgen::curve::AnimationCurve;
use sl_mapgen::data::AnimationCurveData;

use crate::motor::state;

/// Everything the stamina calculation reads. No references to sessions, players or the world.
#[derive(Clone, Copy, Debug)]
pub struct StaminaInput<'a> {
    pub value: f32,
    pub curve: &'a AnimationCurveData,
    pub state: u8,
    pub dt: f32,
    /// `role_started_at` age; the spawn immunity compares against this.
    pub active_time: f64,
    pub usage_multiplier: f32,
    pub regen_multiplier: f32,
    pub sprinting_disabled: bool,
    /// Zero for non-human roles, as `StaminaStat.ClassChanged` sets it.
    pub use_rate: f32,
    pub spawn_immunity: f64,
    /// Simulation time when the regeneration stopwatch was last restarted.
    pub regen_since: f64,
    pub now: f64,
}

/// The new stat value and movement state. The caller decides what to sync.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StaminaOutput {
    pub value: f32,
    pub state: u8,
}

/// `FpcStateProcessor.UpdateMovementState`: sprint drains, exhaustion forces a walk, then the
/// regeneration curve applies. The order of float operations matches the original implementation.
pub fn advance(input: StaminaInput<'_>) -> StaminaOutput {
    if input.use_rate == 0.0 {
        return StaminaOutput {
            value: input.value,
            state: input.state,
        };
    }

    let mut output = StaminaOutput {
        value: input.value,
        state: input.state,
    };
    if output.state == state::SPRINTING {
        if output.value > 0.0 && !input.sprinting_disabled {
            let rate = if input.active_time <= input.spawn_immunity {
                0.0
            } else {
                input.use_rate * input.usage_multiplier
            };
            output.value = (output.value - input.dt * rate).clamp(0.0, 1.0);
            return output;
        }
        output.state = state::WALKING;
    }

    if output.value < 1.0 {
        // The sequential code passed a NaN elapsed time straight into the curve, where the
        // interpolation search panicked. A pure helper must stay total for malformed inputs;
        // finite and infinite clocks keep byte-for-byte the same evaluation and operations.
        let elapsed = input.now - input.regen_since;
        let regen = if elapsed.is_nan() {
            0.0
        } else {
            AnimationCurve::new(input.curve).map_or(0.0, |curve| curve.evaluate(elapsed as f32))
        } * input.regen_multiplier;
        output.value = (output.value + regen * input.dt).clamp(0.0, 1.0);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use sl_mapgen::data::KeyframeData;

    fn curve(regen_cooldown: f32, regen_speed: f32) -> AnimationCurveData {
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
                key(regen_cooldown, 0.0, 0.0),
                key(3.11 + regen_cooldown, 0.126 * regen_speed, 0.00926),
            ],
            pre_infinity: 2,
            post_infinity: 2,
        }
    }

    /// The pre-extraction implementation, retained as a differential reference.
    fn legacy(mut input: StaminaInput<'_>) -> StaminaOutput {
        let mut s = input.state;
        if input.use_rate == 0.0 {
            return StaminaOutput {
                value: input.value,
                state: s,
            };
        }
        if s == state::SPRINTING {
            if input.value > 0.0 && !input.sprinting_disabled {
                let rate = if input.active_time <= input.spawn_immunity {
                    0.0
                } else {
                    input.use_rate * input.usage_multiplier
                };
                input.value = (input.value - input.dt * rate).clamp(0.0, 1.0);
                return StaminaOutput {
                    value: input.value,
                    state: s,
                };
            }
            s = state::WALKING;
        }
        if input.value < 1.0 {
            let regen = AnimationCurve::new(input.curve)
                .map_or(0.0, |c| c.evaluate((input.now - input.regen_since) as f32))
                * input.regen_multiplier;
            input.value = (input.value + regen * input.dt).clamp(0.0, 1.0);
        }
        StaminaOutput {
            value: input.value,
            state: s,
        }
    }

    #[test]
    fn matches_the_sequential_implementation_across_states_and_timesteps() {
        let curve = curve(1.0, 1.0);
        for value in [0.0, 0.25, 0.5, 1.0] {
            for state in [state::CROUCHING, state::WALKING, state::SPRINTING] {
                for dt in [0.0, 0.016, 0.5] {
                    for (active_time, disabled, regen_multiplier) in [
                        (1.0, false, 1.0),
                        (10.0, false, 1.0),
                        (10.0, true, 0.5),
                        (10.0, false, 0.0),
                    ] {
                        for since in [0.0, 1.0, 5.0] {
                            let input = StaminaInput {
                                value,
                                curve: &curve,
                                state,
                                dt,
                                active_time,
                                usage_multiplier: 1.3,
                                regen_multiplier,
                                sprinting_disabled: disabled,
                                use_rate: 0.05,
                                spawn_immunity: 3.0,
                                regen_since: 10.0 - since,
                                now: 10.0,
                            };
                            assert_eq!(advance(input), legacy(input));
                        }
                    }
                }
            }
        }
    }

    fn next(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *state >> 33
    }

    #[test]
    fn generated_steps_match_the_sequential_formula() {
        let curve = curve(1.0, 1.3);
        let mut state = 0x51f0_9d2b_aaaa_5555u64;
        let values = [0.0, 0.05, 0.25, 0.9, 1.0];
        let states = [
            state::CROUCHING,
            state::SNEAKING,
            state::WALKING,
            state::SPRINTING,
        ];
        let dts = [0.0, 1e-6, 1.0 / 60.0, 0.5, 1.0];

        for _ in 0..512 {
            let value = values[(next(&mut state) as usize) % values.len()];
            let movement = states[(next(&mut state) as usize) % states.len()];
            let dt = dts[(next(&mut state) as usize) % dts.len()];
            let use_rate = if next(&mut state).is_multiple_of(7) {
                0.0
            } else {
                0.05
            };
            let input = StaminaInput {
                value,
                curve: &curve,
                state: movement,
                dt,
                active_time: if next(&mut state).is_multiple_of(2) {
                    1.0
                } else {
                    100.0
                },
                usage_multiplier: 1.3,
                regen_multiplier: (next(&mut state) % 5) as f32 / 4.0,
                sprinting_disabled: next(&mut state).is_multiple_of(3),
                use_rate,
                spawn_immunity: 3.0,
                regen_since: 100.0 - (next(&mut state) % 5) as f64,
                now: 100.0,
            };
            assert_eq!(advance(input), legacy(input), "input={input:?}");
        }
    }

    #[test]
    fn non_finite_elapsed_time_does_not_panic_and_keeps_infinite_clocks() {
        let curve = curve(1.0, 1.0);
        let base = StaminaInput {
            value: 0.5,
            curve: &curve,
            state: state::WALKING,
            dt: 1.0 / 60.0,
            active_time: 100.0,
            usage_multiplier: 1.3,
            regen_multiplier: 1.0,
            sprinting_disabled: false,
            use_rate: 0.05,
            spawn_immunity: 3.0,
            regen_since: 0.0,
            now: f64::NAN,
        };
        assert_eq!(
            advance(base),
            StaminaOutput {
                value: 0.5,
                state: state::WALKING
            }
        );

        for now in [f64::INFINITY, f64::NEG_INFINITY, 1e300] {
            let input = StaminaInput { now, ..base };
            // The base curve clamps infinite elapsed time to its last key, so this comparison is
            // still a differential check; only NaN needed a total result.
            assert_eq!(advance(input), legacy(input), "now={now}");
        }
    }

    #[test]
    fn non_human_roles_never_drain_or_regenerate() {
        let curve = curve(1.0, 1.0);
        let input = StaminaInput {
            value: 0.5,
            curve: &curve,
            state: state::SPRINTING,
            dt: 1.0,
            active_time: 100.0,
            usage_multiplier: 2.0,
            regen_multiplier: 2.0,
            sprinting_disabled: false,
            use_rate: 0.0,
            spawn_immunity: 3.0,
            regen_since: 0.0,
            now: 10.0,
        };
        assert_eq!(
            advance(input),
            StaminaOutput {
                value: 0.5,
                state: state::SPRINTING,
            }
        );
    }
}
