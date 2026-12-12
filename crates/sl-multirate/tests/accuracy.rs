//! Independent-reference checks for exact deadlines, rounding and long virtual jumps.

use std::time::Duration;

use sl_multirate::{
    CatchUp, ClockDomain, DueReason, Rate, Schedule, SystemId, Timeline, Timestamp,
};

const NANOS_PER_SECOND: u128 = 1_000_000_000;
const TEST_RATES: [u32; 11] = [10, 20, 30, 60, 64, 100, 128, 144, 160, 200, 255];

fn ns(nanos: u128) -> Timestamp {
    Timestamp::from_nanos(nanos)
}

/// Independent integer reference: ceil(step * 1e9 / hz). Deliberately does not reuse the
/// production `deadline` helper, so a shared arithmetic mistake cannot hide in the test.
fn reference_deadline_ns(step: u64, hz: u32) -> u128 {
    let numerator = u128::from(step) * NANOS_PER_SECOND;
    let divisor = u128::from(hz);
    numerator / divisor + u128::from(!numerator.is_multiple_of(divisor))
}

fn register_fixed(timeline: &mut Timeline, id: SystemId, hz: u32, max_steps: u16) {
    timeline
        .register(
            id,
            Schedule::Fixed {
                domain: ClockDomain::Wall,
                rate: Rate::new(hz).expect("test rate is valid"),
                catch_up: CatchUp::new(max_steps),
            },
        )
        .expect("unique system id");
}

fn fixed_steps(due: &[sl_multirate::Due]) -> Vec<(u64, u128)> {
    due.iter()
        .filter_map(|entry| match entry.reason {
            DueReason::FixedStep { deadline, step } => Some((step, deadline.as_nanos())),
            _ => None,
        })
        .collect()
}

#[test]
fn one_hour_matches_an_independent_deadline_reference_at_every_rate() {
    for hz in TEST_RATES {
        let mut timeline = Timeline::new(Timestamp::ZERO);
        let id = SystemId::new(1);
        register_fixed(&mut timeline, id, hz, u16::MAX);
        let mut out = Vec::with_capacity(8_192);

        let mut issued = 0_u64;
        for second in 1..=3_600_u128 {
            let now = second * NANOS_PER_SECOND;
            timeline.advance(ns(now), &mut out);
            for (step, deadline) in fixed_steps(&out) {
                assert_eq!(
                    deadline,
                    reference_deadline_ns(step, hz),
                    "deadline mismatch at {hz} Hz, step {step}"
                );
                issued += 1;
            }
            out.clear();
        }

        let expected = u128::from(3_600_u64) * u128::from(hz);
        assert_eq!(u128::from(issued), expected, "step count at {hz} Hz");
        assert_eq!(timeline.metrics(id).expect("clock").backlog, 0);
    }
}

#[test]
fn day_and_week_jumps_keep_the_exact_grid_and_full_backlog() {
    const HOUR: u128 = 3_600 * NANOS_PER_SECOND;

    for hours in [24_u128, 168] {
        for hz in TEST_RATES {
            let mut timeline = Timeline::new(Timestamp::ZERO);
            let id = SystemId::new(1);
            register_fixed(&mut timeline, id, hz, 1);
            let mut out = Vec::with_capacity(4);

            timeline.advance(ns(hours * HOUR), &mut out);
            assert_eq!(out.len(), 1, "one step per poll with catch_up=1");
            let (step, deadline) = fixed_steps(&out).pop().expect("one fixed step");
            assert_eq!(step, 1);
            assert_eq!(deadline, reference_deadline_ns(1, hz));

            let total = hours * HOUR * u128::from(hz) / NANOS_PER_SECOND;
            let metrics = timeline.metrics(id).expect("clock");
            assert_eq!(
                u128::from(metrics.delivered_steps) + u128::from(metrics.backlog),
                total
            );
            assert_eq!(u128::from(metrics.deferred_steps), total - 1);
            assert_eq!(metrics.dropped_steps, 0);
        }
    }
}

#[test]
fn fractional_intervals_are_ceiled_not_accumulated() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(1);
    register_fixed(&mut timeline, id, 144, u16::MAX);
    let mut out = Vec::with_capacity(512);

    // 144 Hz has a non-integer period (6_944_444.444 ns). Advancing by an exact millisecond
    // must not accumulate the 0.444 ns tail into the reported deadlines.
    let mut step = 0_u64;
    for millisecond in 1..=1_000_u128 {
        timeline.advance(ns(millisecond * 1_000_000), &mut out);
        for (issued_step, deadline) in fixed_steps(&out) {
            step += 1;
            assert_eq!(issued_step, step);
            assert_eq!(deadline, reference_deadline_ns(step, 144));
        }
        out.clear();
    }
    assert_eq!(step, 144);
}

#[test]
fn large_jump_never_drops_a_deadline_or_grows_the_output_buffer() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(1);
    register_fixed(&mut timeline, id, 255, 1);
    let mut out = Vec::with_capacity(8);
    let jumped = ns(600 * NANOS_PER_SECOND);
    timeline.advance(jumped, &mut out);
    let capacity = out.capacity();

    let mut expected_step = 2_u64;
    for _ in 0..1_000 {
        out.clear();
        timeline.advance(jumped, &mut out);
        for (step, deadline) in fixed_steps(&out) {
            assert_eq!(step, expected_step);
            assert_eq!(deadline, reference_deadline_ns(step, 255));
            expected_step += 1;
        }
        assert_eq!(out.capacity(), capacity);
    }

    let metrics = timeline.metrics(id).expect("clock");
    assert_eq!(metrics.delivered_steps, 1_001);
    assert!(metrics.backlog >= 151_000);
}

#[test]
fn equal_timestamps_and_zero_deltas_never_duplicate_work() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(1);
    register_fixed(&mut timeline, id, 60, 4);
    let mut out = Vec::new();

    for _ in 0..16 {
        timeline.advance(Timestamp::ZERO, &mut out);
    }
    assert!(out.is_empty());

    timeline.advance(ns(16_666_667), &mut out);
    assert_eq!(out.len(), 1);
    for _ in 0..16 {
        timeline.advance(ns(16_666_667), &mut out);
    }
    assert_eq!(out.len(), 1);
    assert_eq!(timeline.metrics(id).expect("clock").delivered_steps, 1);
}

#[test]
fn absurd_timestamps_saturate_without_panicking() {
    let huge = Timestamp::from_nanos(u128::MAX);
    assert_eq!(huge + Duration::from_secs(1), huge);
    assert_eq!(
        huge.saturating_sub(ns(1)),
        Timestamp::from_nanos(u128::MAX - 1)
    );
    assert!(Rate::new(Rate::MAX_HZ + 1).is_none());

    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(1);
    register_fixed(&mut timeline, id, 255, 1);
    let mut out = Vec::new();
    timeline.advance(huge, &mut out);
    assert_eq!(out.len(), 1);
    let (step, deadline) = fixed_steps(&out).pop().expect("one fixed step");
    assert_eq!(step, 1);
    assert_eq!(deadline, reference_deadline_ns(1, 255));
}
