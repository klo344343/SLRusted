//! Deterministic generative checks. No external PRNG dependency: Xorshift64 gives reproducible
//! scripts on every platform, which is what a regression suite needs.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use sl_multirate::{
    CatchUp, ClockDomain, Due, DueReason, Rate, Scale, Schedule, SystemId, Timeline, TimerId,
    Timestamp,
};

const RATES: [u32; 11] = [10, 20, 30, 60, 64, 100, 128, 144, 160, 200, 255];

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }

    fn rate(&mut self) -> Rate {
        let index = self.below(RATES.len() as u64) as usize;
        Rate::new(RATES[index]).expect("table contains valid rates")
    }
}

fn ns(nanos: u128) -> Timestamp {
    Timestamp::from_nanos(nanos)
}

fn fixed(hz: u32, max_steps: u16, domain: ClockDomain) -> Schedule {
    Schedule::Fixed {
        domain,
        rate: Rate::new(hz).expect("valid rate"),
        catch_up: CatchUp::new(max_steps),
    }
}

fn fixed_steps(due: &Due) -> Option<(u64, u128)> {
    match due.reason {
        DueReason::FixedStep { deadline, step } => Some((step, deadline.as_nanos())),
        _ => None,
    }
}

#[test]
fn random_deltas_and_rate_changes_keep_steps_strictly_monotonic() {
    let mut rng = Rng::new(0x51ED);
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let systems: Vec<SystemId> = (0..8).map(SystemId::new).collect();
    for (index, id) in systems.iter().enumerate() {
        timeline
            .register(
                *id,
                fixed(RATES[index], 1 + (index as u16 % 4), ClockDomain::Wall),
            )
            .expect("unique ids");
    }

    let mut last_step: HashMap<SystemId, u64> = HashMap::new();
    let mut last_deadline: HashMap<SystemId, u128> = HashMap::new();
    let mut out = Vec::with_capacity(256);
    let mut wall = 0_u128;

    for frame in 0..2_000 {
        wall += u128::from(rng.below(20_000_000));
        timeline.advance(ns(wall), &mut out);
        assert_eq!(timeline.wall_now(), ns(wall));

        for due in out.drain(..) {
            let Some((step, deadline)) = fixed_steps(&due) else {
                continue;
            };
            let expected = last_step.get(&due.system).copied().unwrap_or(0) + 1;
            assert_eq!(step, expected, "duplicate or skipped step at frame {frame}");
            last_step.insert(due.system, step);

            let previous = last_deadline.get(&due.system).copied().unwrap_or(0);
            assert!(
                deadline >= previous,
                "deadline moved backwards at frame {frame}: {previous} -> {deadline}"
            );
            last_deadline.insert(due.system, deadline);
        }

        if frame % 97 == 0 {
            let id = systems[rng.below(systems.len() as u64) as usize];
            timeline.set_rate(id, rng.rate()).expect("registered clock");
        }
    }

    assert_eq!(last_step.len(), systems.len());
}

#[test]
fn execution_rate_changes_do_not_change_simulation_time() {
    let mut rng = Rng::new(0xA11CE);
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(1);
    timeline
        .register(id, fixed(60, 2, ClockDomain::Simulation))
        .unwrap();
    let mut wall = 0_u128;

    for _ in 0..1_000 {
        wall += u128::from(rng.below(5_000_000));
        timeline.advance(ns(wall), &mut Vec::new());
        assert_eq!(
            timeline.simulation_now(),
            ns(wall),
            "changing tick rate must not change wall-to-simulation mapping"
        );
        timeline.set_rate(id, rng.rate()).unwrap();
    }
}

#[test]
fn mixed_wall_simulation_events_and_timers_are_replayable() {
    fn run() -> Vec<Due> {
        let mut rng = Rng::new(0xC0FFEE);
        let mut timeline = Timeline::new(Timestamp::ZERO);
        timeline.set_scale(Scale::IDLE);
        let wall_clock = SystemId::new(1);
        let sim_clock = SystemId::new(2);
        let wall_event = SystemId::new(3);
        let sim_event = SystemId::new(4);
        timeline
            .register(wall_clock, fixed(60, 2, ClockDomain::Wall))
            .unwrap();
        timeline
            .register(sim_clock, fixed(30, 2, ClockDomain::Simulation))
            .unwrap();
        timeline
            .register(
                wall_event,
                Schedule::EventDriven {
                    domain: ClockDomain::Wall,
                },
            )
            .unwrap();
        timeline
            .register(
                sim_event,
                Schedule::EventDriven {
                    domain: ClockDomain::Simulation,
                },
            )
            .unwrap();

        let mut all = Vec::new();
        let mut wall = 0_u128;
        for frame in 0..500_u64 {
            wall += u128::from(rng.below(1_000_000));
            let change_at = ns(wall - u128::from(rng.below(500_000)));
            if frame % 61 == 0 {
                timeline.set_scale_at(Scale::ONE, change_at);
            } else if frame % 61 == 1 {
                timeline.set_scale_at(Scale::IDLE, change_at);
            }
            if frame % 23 == 0 {
                timeline
                    .push_event_at(wall_event, frame, ns(wall))
                    .expect("event capacity");
            }
            if frame % 29 == 0 {
                timeline
                    .push_mandatory_event(sim_event, frame, timeline.simulation_now())
                    .expect("mandatory capacity");
            }
            if frame % 31 == 0 {
                timeline
                    .schedule_timer(
                        TimerId::new(frame),
                        ns(wall + u128::from(rng.below(2_000_000))),
                        ClockDomain::Wall,
                    )
                    .expect("timer capacity");
            }
            timeline.advance(ns(wall), &mut all);
        }
        all
    }

    let first = run();
    let second = run();
    assert_eq!(first.len(), second.len());
    assert_eq!(
        first, second,
        "identical scripts must produce identical work"
    );
    assert!(first.iter().any(|due| due.domain == ClockDomain::Wall));
    assert!(
        first
            .iter()
            .any(|due| due.domain == ClockDomain::Simulation)
    );
}

#[test]
fn long_overload_never_discards_deferred_steps() {
    let mut rng = Rng::new(0xBADBAD);
    let mut timeline = Timeline::new(Timestamp::ZERO);
    let id = SystemId::new(1);
    timeline
        .register(id, fixed(255, 2, ClockDomain::Wall))
        .unwrap();
    let mut out = Vec::with_capacity(16);
    let mut wall = 0_u128;
    let mut delivered = 0_u64;

    for _ in 0..600 {
        wall += u128::from(rng.below(1_000_000_000));
        timeline.advance(ns(wall), &mut out);
        delivered += out.len() as u64;
        assert!(out.len() <= 2, "catch-up budget must be respected");
        out.clear();
    }

    let metrics = timeline.metrics(id).unwrap();
    let expected_total =
        (wall / 1_000_000_000) * 255 + ((wall % 1_000_000_000) * 255) / 1_000_000_000;
    // Every ideal deadline is either delivered or still deferred; nothing is discarded.
    assert_eq!(
        u128::from(delivered) + u128::from(metrics.backlog),
        expected_total
    );
    // `deferred_steps` counts backlog increments. Catch-up may deliver steps deferred in an
    // earlier poll, which lowers the backlog without lowering the cumulative counter.
    assert!(u128::from(metrics.deferred_steps) >= u128::from(metrics.backlog));
    assert!(
        u128::from(metrics.deferred_steps) <= u128::from(metrics.backlog) + u128::from(delivered)
    );
    assert_eq!(metrics.dropped_steps, 0);
    assert_eq!(metrics.execution_time_ns, 0);
    assert!(timeline.record_execution(id, Duration::from_micros(25)));
    assert_eq!(timeline.metrics(id).unwrap().execution_time_ns, 25_000);
}

#[test]
fn thousand_event_systems_keep_unique_sequences_and_single_timer_fires() {
    let mut rng = Rng::new(0x1000);
    let mut timeline = Timeline::new(Timestamp::ZERO);
    for id in 0..1_000_u16 {
        timeline
            .register(
                SystemId::new(id),
                Schedule::EventDriven {
                    domain: ClockDomain::Wall,
                },
            )
            .expect("unique ids");
    }
    let mut out = Vec::with_capacity(2_048);
    let mut wall = 0_u128;
    let mut seen_events = HashSet::new();

    for frame in 0..100_u64 {
        wall += 1_000_000;
        for _ in 0..100 {
            let id = SystemId::new(rng.below(1_000) as u16);
            timeline.push_event(id, frame).expect("event capacity");
            timeline
                .schedule_timer(
                    TimerId::new(rng.below(10_000)),
                    ns(wall + 10_000_000),
                    ClockDomain::Wall,
                )
                .ok();
        }
        timeline.advance(ns(wall), &mut out);
        for due in out.drain(..) {
            if let DueReason::Event { event_seq, .. } = due.reason {
                assert!(seen_events.insert(event_seq), "event sequence reused");
            }
        }
    }

    timeline.advance(ns(wall + 20_000_000), &mut out);
    let timers: Vec<_> = out
        .iter()
        .filter_map(|due| match due.reason {
            DueReason::Timer { timer, .. } => Some(timer),
            _ => None,
        })
        .collect();
    let unique: HashSet<_> = timers.iter().collect();
    assert_eq!(timers.len(), unique.len(), "a timer fired twice");
    assert!(!timers.is_empty());
}
