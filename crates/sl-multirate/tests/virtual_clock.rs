//! Deterministic regression suite driven exclusively by virtual time.

use std::time::Duration;

use sl_multirate::{
    CatchUp, ClockDomain, Due, DueReason, Rate, Scale, Schedule, SystemId, Timeline, TimerId,
    Timestamp, VirtualTime,
};

fn ns(millis: u64) -> Timestamp {
    Timestamp::from_duration(Duration::from_millis(millis))
}

fn fixed(_id: u16, hz: u32, max_steps: u16, domain: ClockDomain) -> Schedule {
    Schedule::Fixed {
        domain,
        rate: Rate::new(hz).expect("valid rate"),
        catch_up: CatchUp::new(max_steps),
    }
}

fn ceil_div(numerator: u128, denominator: u128) -> u128 {
    numerator.div_ceil(denominator)
}

fn step_of(due: &Due) -> u64 {
    match due.reason {
        DueReason::FixedStep { step, .. } => step,
        _ => panic!("expected a fixed step"),
    }
}

fn deadline_of(due: &Due) -> Timestamp {
    match due.reason {
        DueReason::FixedStep { deadline, .. } => deadline,
        _ => panic!("expected a fixed step"),
    }
}

#[test]
fn gameplay_rates_do_not_change_network_or_physics_time() {
    for gameplay_rate in [60, 120, 255] {
        let mut timeline = Timeline::new(Timestamp::ZERO);
        let gameplay = SystemId::new(1);
        let network = SystemId::new(2);
        let physics = SystemId::new(3);
        timeline
            .register(
                gameplay,
                fixed(1, gameplay_rate, 512, ClockDomain::Simulation),
            )
            .unwrap();
        timeline
            .register(network, fixed(2, 30, 512, ClockDomain::Network))
            .unwrap();
        timeline
            .register(physics, fixed(3, 60, 512, ClockDomain::Simulation))
            .unwrap();
        let mut out = Vec::new();
        let one_second = Timestamp::from_duration(Duration::from_secs(1));
        timeline.advance_at(one_second, one_second, one_second, &mut out);
        for (id, expected) in [(gameplay, gameplay_rate), (network, 30), (physics, 60)] {
            let steps: Vec<_> = out.iter().filter(|due| due.system == id).collect();
            assert_eq!(steps.len(), expected as usize);
            assert_eq!(deadline_of(steps.last().unwrap()), one_second);
            assert!(
                steps
                    .windows(2)
                    .all(|pair| step_of(pair[1]) == step_of(pair[0]) + 1)
            );
            assert_eq!(timeline.metrics(id).unwrap().backlog, 0);
        }
    }
}

#[test]
fn one_hour_at_60_hz_has_exact_deadlines_and_no_drift() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    timeline
        .register(SystemId::new(1), fixed(1, 60, 128, ClockDomain::Wall))
        .unwrap();
    let mut out = Vec::new();
    for second in 1..=3_600 {
        timeline.advance(
            Timestamp::from_duration(Duration::from_secs(second)),
            &mut out,
        );
    }
    assert_eq!(out.len(), 216_000);
    assert_eq!(deadline_of(&out[0]), Timestamp::from_nanos(16_666_667));
    assert_eq!(
        deadline_of(out.last().unwrap()),
        Timestamp::from_duration(Duration::from_secs(3_600))
    );
    let mut previous = Timestamp::ZERO;
    for (index, due) in out.iter().enumerate() {
        assert_eq!(step_of(due), index as u64 + 1);
        assert!(deadline_of(due) > previous);
        previous = deadline_of(due);
    }
    let metrics = timeline.metrics(SystemId::new(1)).unwrap();
    assert_eq!(metrics.delivered_steps, 216_000);
    assert_eq!(metrics.backlog, 0);
    assert!((metrics.actual_hz - 60.0).abs() < 1e-6);
    assert_eq!(metrics.target_hz, 60.0);
}

#[test]
fn bounded_catch_up_defers_every_step_without_skipping() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    timeline
        .register(SystemId::new(1), fixed(1, 100, 2, ClockDomain::Wall))
        .unwrap();
    let mut out = Vec::new();
    timeline.advance(ns(1_000), &mut out);
    assert_eq!(out.len(), 2);
    assert_eq!(deadline_of(&out[0]), ns(10));
    assert_eq!(deadline_of(&out[1]), ns(20));
    assert_eq!(timeline.metrics(SystemId::new(1)).unwrap().backlog, 98);

    for _ in 0..49 {
        timeline.advance(ns(1_000), &mut out);
    }
    assert_eq!(out.len(), 100);
    assert_eq!(timeline.metrics(SystemId::new(1)).unwrap().backlog, 0);
    for (index, due) in out.iter().enumerate() {
        assert_eq!(step_of(due), index as u64 + 1);
        assert_eq!(deadline_of(due), ns(index as u64 * 10 + 10));
    }
}

#[test]
fn rate_changes_apply_at_boundaries_and_wait_out_backlog() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(1);
    timeline
        .register(id, fixed(1, 60, 16, ClockDomain::Wall))
        .unwrap();
    let mut out = Vec::new();

    timeline.advance(ns(95), &mut out);
    assert_eq!(out.len(), 5);
    out.clear();
    timeline.set_rate(id, Rate::new(128).unwrap()).unwrap();
    assert_eq!(timeline.clock(id).unwrap().pending_rate(), Rate::new(128));
    timeline.advance(ns(100), &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(timeline.clock(id).unwrap().pending_rate(), None);
    assert_eq!(timeline.metrics(id).unwrap().target_hz, 128.0);

    out.clear();
    timeline.advance(ns(110), &mut out);
    assert_eq!(out.len(), 1);
    let first_128 = ns(100) + Duration::from_nanos(ceil_div(1_000_000_000, 128) as u64);
    assert_eq!(deadline_of(&out[0]), first_128);

    timeline.set_rate(id, Rate::new(255).unwrap()).unwrap();
    // At 110 ms the 128 Hz grid has no backlog, so the new rate is installed immediately.
    for _ in 0..8 {
        out.clear();
        timeline.advance(ns(110), &mut out);
        if timeline.clock(id).unwrap().pending_rate().is_none() {
            break;
        }
    }
    assert_eq!(timeline.clock(id).unwrap().pending_rate(), None);
    // A new grid is anchored at the installation time, not at the previous deadline.
    let anchor_255 = timeline.clock(id).unwrap().last_deadline().unwrap();
    assert_eq!(anchor_255, ns(110));
    out.clear();
    timeline.advance(ns(114), &mut out);
    assert_eq!(out.len(), 1);
    let first_255 = anchor_255 + Duration::from_nanos(ceil_div(1_000_000_000, 255) as u64);
    assert_eq!(deadline_of(&out[0]), first_255);

    // A clock with pending catch-up must finish it before changing rate.
    let slow = SystemId::new(2);
    timeline
        .register(slow, fixed(2, 60, 1, ClockDomain::Wall))
        .unwrap();
    timeline.advance(ns(1_000), &mut out);
    timeline.set_rate(slow, Rate::new(128).unwrap()).unwrap();
    out.clear();
    timeline.advance(ns(1_000), &mut out);
    let slow_due: Vec<_> = out.iter().filter(|due| due.system == slow).collect();
    assert_eq!(slow_due.len(), 1);
    assert_eq!(
        deadline_of(slow_due[0]),
        ns(114).saturating_add(Timestamp::from_nanos(33_333_334))
    );
    assert_eq!(timeline.clock(slow).unwrap().pending_rate(), Rate::new(128));
    for _ in 0..100 {
        timeline.advance(ns(1_000), &mut out);
        if timeline.clock(slow).unwrap().pending_rate().is_none() {
            break;
        }
    }
    assert_eq!(timeline.clock(slow).unwrap().pending_rate(), None);
    assert_eq!(timeline.metrics(slow).unwrap().target_hz, 128.0);
}

#[test]
fn late_timers_fire_once_in_deadline_order_and_rescheduling_replaces_them() {
    let mut timeline = Timeline::with_limits(Timestamp::ZERO, 8, 4, 4);
    for (id, due) in [
        (TimerId::new(1), ns(50)),
        (TimerId::new(2), ns(50)),
        (TimerId::new(3), ns(100)),
        (TimerId::new(4), ns(200)),
    ] {
        timeline.schedule_timer(id, due, ClockDomain::Wall).unwrap();
    }
    assert!(timeline.cancel_timer(TimerId::new(4)));
    assert!(!timeline.cancel_timer(TimerId::new(4)));
    timeline
        .schedule_timer(TimerId::new(4), ns(200), ClockDomain::Wall)
        .unwrap();
    let mut out = Vec::new();
    timeline.advance(ns(300), &mut out);
    assert_eq!(out.len(), 4);
    let mut seen = Vec::new();
    for due in &out {
        let DueReason::Timer {
            timer,
            due,
            late_ns,
        } = due.reason
        else {
            panic!("expected a timer");
        };
        seen.push((timer.get(), due, late_ns));
    }
    assert_eq!(
        seen,
        vec![
            (1, ns(50), 250_000_000),
            (2, ns(50), 250_000_000),
            (3, ns(100), 200_000_000),
            (4, ns(200), 100_000_000),
        ]
    );
    assert_eq!(timeline.pending_timers(), 0);
    assert_eq!(timeline.late_timer_fires(), 4);
    out.clear();
    timeline.advance(ns(400), &mut out);
    assert!(out.is_empty());

    timeline
        .schedule_timer(TimerId::new(1), ns(500), ClockDomain::Wall)
        .unwrap();
    timeline
        .schedule_timer(TimerId::new(2), ns(450), ClockDomain::Wall)
        .unwrap();
    out.clear();
    timeline.advance(ns(600), &mut out);
    assert_eq!(out.len(), 2);
    let DueReason::Timer { timer, .. } = out[0].reason else {
        panic!("expected a timer");
    };
    assert_eq!(timer, TimerId::new(2));
    let DueReason::Timer { timer, .. } = out[1].reason else {
        panic!("expected a timer");
    };
    assert_eq!(timer, TimerId::new(1));

    for id in 5..=8 {
        timeline
            .schedule_timer(TimerId::new(id), ns(700), ClockDomain::Wall)
            .unwrap();
    }
    assert!(
        timeline
            .schedule_timer(TimerId::new(9), ns(700), ClockDomain::Wall)
            .is_err()
    );
    assert_eq!(timeline.pending_timers(), 4);
}

#[test]
fn event_driven_systems_run_only_on_pushed_events() {
    let mut timeline = Timeline::with_limits(Timestamp::ZERO, 3, 4, 1);
    let events = SystemId::new(1);
    timeline
        .register(
            events,
            Schedule::EventDriven {
                domain: ClockDomain::Wall,
            },
        )
        .unwrap();
    timeline
        .register(SystemId::new(2), fixed(2, 60, 1, ClockDomain::Wall))
        .unwrap();

    let mut out = Vec::new();
    for _ in 0..10 {
        assert_eq!(timeline.advance(Timestamp::ZERO, &mut out).delivered, 0);
    }
    for payload in [10, 20, 30] {
        timeline.push_event(events, payload).unwrap();
    }
    assert_eq!(timeline.pending_events(), 3);
    for payload in [10, 20, 30] {
        out.clear();
        assert_eq!(timeline.advance(Timestamp::ZERO, &mut out).delivered, 1);
        let DueReason::Event { payload: got, .. } = out[0].reason else {
            panic!("expected an event");
        };
        assert_eq!(got, payload);
    }
    assert_eq!(timeline.pending_events(), 0);
    for payload in 40..=43 {
        let result = timeline.push_event(events, payload);
        if payload == 43 {
            assert!(
                result.is_err(),
                "the fourth event must be rejected, not dropped"
            );
        } else {
            result.unwrap();
        }
    }
    assert!(timeline.push_event(SystemId::new(2), 99).is_err());
}

#[test]
fn legacy_mode_matches_the_previous_sequential_gate() {
    struct ReferenceGate {
        next: Timestamp,
        interval: Duration,
        last_deadline: Option<Timestamp>,
    }
    impl ReferenceGate {
        fn due(&mut self, now: Timestamp) -> bool {
            if now < self.next {
                return false;
            }
            self.last_deadline = Some(self.next);
            self.next = now + self.interval;
            true
        }
    }

    let interval = Duration::from_secs_f64(1.0 / 60.0);
    let mut reference = ReferenceGate {
        next: Timestamp::ZERO,
        interval,
        last_deadline: None,
    };
    let id = SystemId::new(1);
    let mut timeline = Timeline::new(Timestamp::ZERO);
    timeline
        .register(
            id,
            Schedule::Legacy {
                domain: ClockDomain::Wall,
                rate: Rate::new(60).unwrap(),
            },
        )
        .unwrap();

    let mut seed = 0x9e37_79b9u64;
    let mut out = Vec::new();
    let mut now = Timestamp::ZERO;
    for _ in 0..5_000 {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        now = now + Duration::from_millis((seed >> 61) % 37);
        let expected = reference.due(now);
        out.clear();
        let advanced = timeline.advance(now, &mut out);
        assert_eq!(advanced.delivered, usize::from(expected));
        if expected {
            assert_eq!(deadline_of(&out[0]), reference.last_deadline.unwrap());
            assert_eq!(
                step_of(&out[0]),
                timeline.metrics(id).unwrap().delivered_steps
            );
        }
    }
}

#[test]
fn wall_and_simulation_deadlines_are_independent() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    timeline.set_scale(Scale::IDLE);
    let wall = SystemId::new(1);
    let sim = SystemId::new(2);
    timeline
        .register(wall, fixed(1, 50, 600, ClockDomain::Wall))
        .unwrap();
    timeline
        .register(sim, fixed(2, 10, 20, ClockDomain::Simulation))
        .unwrap();

    let mut out = Vec::new();
    timeline.advance(Timestamp::from_duration(Duration::from_secs(10)), &mut out);
    assert_eq!(out.len(), 501);
    assert_eq!(timeline.simulation_now(), ns(100));
    assert_eq!(timeline.metrics(sim).unwrap().delivered_steps, 1);
    assert_eq!(out.last().unwrap().domain, ClockDomain::Simulation);

    timeline.set_scale(Scale::ONE);
    out.clear();
    timeline.advance(Timestamp::from_duration(Duration::from_secs(11)), &mut out);
    assert_eq!(out.len(), 50 + 10);
    let sim_dues: Vec<_> = out
        .iter()
        .filter(|due| due.domain == ClockDomain::Simulation)
        .collect();
    assert_eq!(sim_dues.len(), 10);
    assert_eq!(deadline_of(sim_dues[0]), ns(200));
    assert_eq!(deadline_of(sim_dues[9]), ns(1_100));
    assert_eq!(sim_dues[0].sim_time, ns(1_100));
    assert_eq!(timeline.simulation_now(), ns(1_100));
}

#[test]
fn backward_virtual_time_and_stalled_frames_cannot_move_the_timeline_back() {
    let mut virtual_time = VirtualTime::new(ns(100));
    let mut timeline = Timeline::new(virtual_time.now());
    let id = SystemId::new(1);
    timeline
        .register(
            id,
            Schedule::Legacy {
                domain: ClockDomain::Wall,
                rate: Rate::new(60).unwrap(),
            },
        )
        .unwrap();

    assert!(virtual_time.set(ns(200)));
    let mut out = Vec::new();
    timeline.advance(virtual_time.now(), &mut out);
    let delivered = timeline.metrics(id).unwrap().delivered_steps;

    assert!(!virtual_time.set(ns(150)));
    timeline.advance(virtual_time.now(), &mut out);
    assert_eq!(timeline.wall_now(), ns(200));
    assert_eq!(timeline.metrics(id).unwrap().delivered_steps, delivered);
}

#[test]
fn missed_deadlines_are_counted_without_discarding_steps() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(1);
    timeline
        .register(id, fixed(1, 60, 1, ClockDomain::Wall))
        .unwrap();
    let mut out = Vec::new();
    timeline.advance(ns(1_000), &mut out);
    assert_eq!(out.len(), 1);
    let metrics = timeline.metrics(id).unwrap();
    assert_eq!(metrics.delivered_steps, 1);
    assert!(metrics.missed_deadlines >= 1);
    assert_eq!(metrics.late_deliveries, 1);
    assert_eq!(metrics.backlog, 59);

    for _ in 0..59 {
        timeline.advance(ns(1_000), &mut out);
    }
    assert_eq!(out.len(), 60);
    assert_eq!(timeline.metrics(id).unwrap().backlog, 0);
}

#[test]
fn explicit_resync_clears_backlog_only_at_a_safe_boundary() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(1);
    timeline
        .register(id, fixed(1, 60, 1, ClockDomain::Wall))
        .unwrap();
    let mut out = Vec::new();
    timeline.advance(ns(1_000), &mut out);
    assert_eq!(timeline.metrics(id).unwrap().backlog, 59);

    assert!(timeline.resync(id).is_some());
    let metrics = timeline.metrics(id).unwrap();
    assert_eq!(metrics.backlog, 0);
    assert_eq!(metrics.delivered_steps, 1);
    assert_eq!(metrics.resyncs, 1);

    out.clear();
    timeline.advance(ns(1_017), &mut out);
    assert_eq!(out.len(), 1);
    // `step` is monotonic for the lifetime of the clock, including across a resync.
    assert_eq!(step_of(&out[0]), 2);
    assert_eq!(
        deadline_of(&out[0]),
        ns(1_000).saturating_add(Timestamp::from_nanos(16_666_667))
    );
}

#[test]
fn equal_deadlines_are_applied_in_registration_order() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    timeline
        .register(SystemId::new(1), fixed(1, 100, 10, ClockDomain::Wall))
        .unwrap();
    timeline
        .register(SystemId::new(2), fixed(2, 100, 10, ClockDomain::Wall))
        .unwrap();
    let mut out = Vec::new();
    timeline.advance(ns(50), &mut out);
    assert_eq!(out.len(), 10);
    let systems: Vec<_> = out.iter().map(|due| due.system.get()).collect();
    assert_eq!(systems, vec![1, 2, 1, 2, 1, 2, 1, 2, 1, 2]);
}

#[test]
fn simulation_clocks_are_anchored_on_simulation_time() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    timeline.set_scale(Scale::IDLE);
    timeline.advance(ns(1_000), &mut Vec::new());
    assert_eq!(timeline.simulation_now(), Timestamp::from_nanos(10_000_000));

    let id = SystemId::new(1);
    timeline
        .register(id, fixed(1, 100, 4, ClockDomain::Simulation))
        .unwrap();
    let mut out = Vec::new();
    timeline.advance(ns(2_000), &mut out);

    assert_eq!(out.len(), 1);
    assert_eq!(
        deadline_of(&out[0]),
        Timestamp::from_nanos(20_000_000),
        "the simulation grid must not be anchored at wall time"
    );
}

#[test]
fn next_deadline_never_reports_a_stale_pending_grid() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(1);
    timeline
        .register(id, fixed(1, 60, 4, ClockDomain::Wall))
        .unwrap();
    let mut out = Vec::new();

    timeline.advance(ns(95), &mut out);
    assert_eq!(timeline.metrics(id).unwrap().backlog, 1);
    timeline.set_rate(id, Rate::new(128).unwrap()).unwrap();
    assert_eq!(
        timeline.clock(id).unwrap().next_deadline(),
        Some(Timestamp::from_nanos(83_333_334))
    );

    out.clear();
    timeline.advance(ns(95), &mut out);
    assert_eq!(timeline.metrics(id).unwrap().backlog, 0);
    assert_eq!(
        timeline.clock(id).unwrap().next_deadline(),
        Some(Timestamp::from_nanos(102_812_500))
    );
}

#[test]
fn rate_changes_keep_step_numbers_monotonic() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(1);
    timeline
        .register(id, fixed(1, 60, 4, ClockDomain::Wall))
        .unwrap();
    let mut out = Vec::new();

    timeline.advance(ns(100), &mut out);
    assert_eq!(out.len(), 4);
    assert_eq!(step_of(&out[3]), 4);
    timeline.set_rate(id, Rate::new(128).unwrap()).unwrap();

    // The rate cannot be installed while old-rate steps are still deferred. Drain them first.
    let mut next_steps = Vec::new();
    for _ in 0..16 {
        out.clear();
        timeline.advance(ns(100), &mut out);
        next_steps.extend(out.iter().map(step_of));
        if timeline.clock(id).unwrap().pending_rate().is_none() {
            break;
        }
    }
    assert_eq!(next_steps, vec![5, 6]);
    assert_eq!(timeline.metrics(id).unwrap().frequency_changes, 1);

    out.clear();
    timeline.advance(ns(200), &mut out);
    let steps: Vec<_> = out.iter().map(step_of).collect();
    assert_eq!(steps, vec![7, 8, 9, 10]);
}

#[test]
fn explicit_resync_accounts_for_discarded_steps() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(1);
    timeline
        .register(id, fixed(1, 60, 1, ClockDomain::Wall))
        .unwrap();
    let mut out = Vec::new();
    timeline.advance(ns(1_000), &mut out);

    assert!(timeline.resync(id).is_some());
    let metrics = timeline.metrics(id).unwrap();
    assert_eq!(metrics.dropped_steps, 59);
    assert_eq!(metrics.missed_deadlines, 59);
}

#[test]
fn legacy_rate_change_rearms_the_gate_at_the_call_time() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(1);
    timeline
        .register(
            id,
            Schedule::Legacy {
                domain: ClockDomain::Wall,
                rate: Rate::new(60).unwrap(),
            },
        )
        .unwrap();
    let mut out = Vec::new();

    timeline.advance(ns(16), &mut out);
    assert_eq!(out.len(), 1);
    out.clear();

    timeline
        .set_rate_at(id, Rate::new(1).unwrap(), ns(20))
        .unwrap();
    timeline.advance(ns(20), &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(deadline_of(&out[0]), ns(20));
}

#[test]
fn always_schedule_reproduces_a_tickrate_minus_one_gate() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(1);
    timeline
        .register(
            id,
            Schedule::Always {
                domain: ClockDomain::Wall,
            },
        )
        .unwrap();
    assert_eq!(
        timeline.set_rate(id, Rate::new(60).unwrap()),
        Err(sl_multirate::TimelineError::Clock(
            sl_multirate::ClockError::AlwaysHasNoRate
        ))
    );
    let mut out = Vec::new();
    timeline.advance(ns(1), &mut out);
    timeline.advance(ns(2), &mut out);
    assert_eq!(out.len(), 2);
    assert_eq!(step_of(&out[1]), 2);
}

#[test]
fn round_reset_clears_events_and_timers_from_the_previous_round() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let event_system = SystemId::new(1);
    timeline
        .register(
            event_system,
            Schedule::EventDriven {
                domain: ClockDomain::Wall,
            },
        )
        .unwrap();
    timeline.push_event(event_system, 7).unwrap();
    timeline
        .schedule_timer(TimerId::new(9), ns(100), ClockDomain::Wall)
        .unwrap();
    assert_eq!(timeline.pending_events(), 1);
    assert_eq!(timeline.pending_timers(), 1);

    timeline.reset_round();
    assert_eq!(timeline.pending_events(), 0);
    assert_eq!(timeline.pending_timers(), 0);

    let mut out = Vec::new();
    timeline.advance(ns(200), &mut out);
    assert!(out.is_empty());
}

#[test]
fn explicit_event_arrival_is_not_back_dated() {
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(1);
    timeline
        .register(
            id,
            Schedule::EventDriven {
                domain: ClockDomain::Wall,
            },
        )
        .unwrap();
    timeline.push_event_at(id, 1, ns(50)).unwrap();
    let mut out = Vec::new();
    timeline.advance(ns(10), &mut out);
    assert!(out.is_empty());
    timeline.advance(ns(50), &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].order_time, ns(50));
}

#[test]
fn mandatory_event_is_not_lost_when_the_ordinary_queue_is_full() {
    let mut timeline = Timeline::with_limits(Timestamp::ZERO, 1, 4, 1);
    let id = SystemId::new(1);
    timeline
        .register(
            id,
            Schedule::EventDriven {
                domain: ClockDomain::Wall,
            },
        )
        .unwrap();
    timeline.push_event(id, 1).unwrap();
    timeline
        .push_mandatory_event(id, 2, Timestamp::ZERO)
        .unwrap();
    // A rejected event stays with the producer; it is never silently dropped.
    assert!(
        timeline
            .push_mandatory_event(id, 3, Timestamp::ZERO)
            .is_err()
    );
    assert_eq!(timeline.rejected_mandatory_events(), 1);

    let mut out = Vec::new();
    timeline.advance(Timestamp::ZERO, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(
        out[0].reason,
        DueReason::Event {
            event_seq: 1,
            payload: 2
        }
    );
    assert_eq!(timeline.pending_events(), 1);
    timeline.advance(Timestamp::ZERO, &mut out);
    assert_eq!(out.len(), 2);
    assert_eq!(
        out[1].reason,
        DueReason::Event {
            event_seq: 0,
            payload: 1
        }
    );
}
