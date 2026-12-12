//! Virtual-clock verification of the third (network) clock domain.

use std::time::Duration;

use sl_multirate::{
    CatchUp, ClockDomain, Due, Rate, Schedule, SystemId, Timeline, TimerId, Timestamp,
};

fn ns(nanos: u128) -> Timestamp {
    Timestamp::from_nanos(nanos)
}

fn phase_locked(domain: ClockDomain, hz: u32) -> Schedule {
    Schedule::PhaseLocked {
        domain,
        rate: Rate::new(hz).expect("test rate is in range"),
    }
}

#[test]
fn phase_locked_network_clock_hits_every_target_rate() {
    // 30/60/100/128/200/255 Hz are the cadences requested for the multi-rate experiment. Polling
    // on the rate's own integer grid removes polling jitter from the assertion: every step must be
    // issued exactly once, in order, on the network scale.
    for hz in [30_u32, 60, 100, 128, 200, 255] {
        let mut timeline = Timeline::new(Timestamp::ZERO);
        let id = SystemId::new(1);
        timeline
            .register(id, phase_locked(ClockDomain::Network, hz))
            .unwrap();
        let mut out = Vec::new();
        let mut steps = Vec::new();
        for step in 0..hz {
            let start = out.len();
            let deadline = ns((u128::from(step) * 1_000_000_000).div_ceil(u128::from(hz)));
            let advanced = timeline.advance_with(ns(0), deadline, &mut out);
            assert_eq!(advanced.delivered, 1, "hz {hz}, step {step}");
            assert_eq!(out[start].domain, ClockDomain::Network);
            assert_eq!(out[start].order_time, deadline);
            assert!(matches!(
                out[start].reason,
                sl_multirate::DueReason::FixedStep { step: number, .. } if number == u64::from(step) + 1
            ));
            steps.push(out[start].order_time);
            out.clear();
        }
        assert_eq!(steps.len() as u32, hz);
        assert!(steps.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(
            timeline
                .clock(id)
                .unwrap()
                .metrics(ns(1_000_000_000))
                .delivered_steps,
            u64::from(hz)
        );
    }
}

#[test]
fn network_events_and_timers_are_not_gated_by_wall_time() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let event_id = SystemId::new(2);
    let timer = TimerId::new(3);
    timeline
        .register(
            event_id,
            Schedule::EventDriven {
                domain: ClockDomain::Network,
            },
        )
        .unwrap();
    timeline
        .schedule_timer(timer, ns(5_000_000), ClockDomain::Network)
        .unwrap();
    timeline
        .schedule_timer(TimerId::new(4), ns(5_000_000), ClockDomain::Wall)
        .unwrap();
    timeline.push_event_at(event_id, 42, ns(4_000_000)).unwrap();

    let mut out: Vec<Due> = Vec::new();
    timeline.advance_with(ns(0), ns(5_000_000), &mut out);
    assert_eq!(out.len(), 2);
    assert!(out.iter().all(|due| due.domain == ClockDomain::Network));
    assert!(out.iter().any(|due| matches!(
        due.reason,
        sl_multirate::DueReason::Event { payload: 42, .. }
    )));
    assert!(out.iter().any(|due| matches!(
        due.reason,
        sl_multirate::DueReason::Timer { timer: id, .. } if id == timer
    )));
    assert_eq!(timeline.pending_timers(), 1);
}

#[test]
fn a_network_timer_does_not_block_a_due_wall_timer() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    timeline
        .schedule_timer(TimerId::new(1), ns(10), ClockDomain::Wall)
        .unwrap();
    timeline
        .schedule_timer(TimerId::new(2), ns(u128::MAX), ClockDomain::Network)
        .unwrap();
    let mut out = Vec::new();
    timeline.advance_with(ns(10), ns(1), &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].domain, ClockDomain::Wall);
    assert_eq!(timeline.pending_timers(), 1);
}

#[test]
fn compatibility_poll_does_not_rewind_an_explicit_network_clock() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    timeline.advance_with(ns(10), ns(20), &mut Vec::new());
    assert_eq!(timeline.advance(ns(15), &mut Vec::new()).network, ns(20));
}

#[test]
fn mandatory_fixed_steps_survive_a_stall_and_a_deferred_rate_change() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(5);
    timeline
        .register(
            id,
            Schedule::Fixed {
                domain: ClockDomain::Wall,
                rate: Rate::new(50).unwrap(),
                catch_up: CatchUp::new(1),
            },
        )
        .unwrap();

    let mut out = Vec::new();
    timeline.advance(ns(1_000_000_000), &mut out);
    assert_eq!(out.len(), 1);
    timeline.set_rate(id, Rate::new(100).unwrap()).unwrap();
    for _ in 0..49 {
        timeline.advance(ns(1_000_000_000), &mut out);
        out.clear();
    }
    let metrics = timeline.metrics(id).unwrap();
    assert_eq!(metrics.delivered_steps, 50);
    assert_eq!(metrics.backlog, 0);
    assert_eq!(metrics.dropped_steps, 0);
    assert_eq!(metrics.frequency_changes, 1);
    assert_eq!(metrics.target_hz, 100.0);

    out.clear();
    timeline.advance(ns(1_500_000_000), &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(
        out[0].reason,
        sl_multirate::DueReason::FixedStep {
            deadline: ns(1_010_000_000),
            step: 51,
        }
    );
}

#[test]
fn simulation_scale_does_not_move_the_network_clock() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    timeline.set_scale(sl_multirate::Scale::IDLE);
    timeline.advance_with(
        Timestamp::from_duration(Duration::from_secs(100)),
        Timestamp::from_duration(Duration::from_secs(1)),
        &mut Vec::new(),
    );
    assert_eq!(
        timeline.simulation_now(),
        Timestamp::from_duration(Duration::from_secs(1))
    );
    assert_eq!(
        timeline.network_now(),
        Timestamp::from_duration(Duration::from_secs(1))
    );
    assert_eq!(
        timeline.wall_now(),
        Timestamp::from_duration(Duration::from_secs(100))
    );
}
