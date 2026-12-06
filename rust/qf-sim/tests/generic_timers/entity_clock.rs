//! Clock, timer order and per-purpose random streams in a live map.

use qf_math::Vec3;
use qf_sim::entities::{FiredSimTimer, MapEntities, SimTimerSpec, TimerId};
use qf_sim::movement::walk::WalkPlayer;

use crate::support::{
    determinism::{Models, lump, run},
    empty::EmptyWorld as Void,
};

#[test]
fn identical_runs_have_identical_hashes_and_state_changes_it() {
    let lump = lump();
    let mut a = MapEntities::spawn(&lump, &Models);
    let mut b = MapEntities::spawn(&lump, &Models);
    assert_eq!(a.state_hash(), b.state_hash());
    let initial = a.state_hash();
    run(&mut a, 50);
    run(&mut b, 50);
    assert_ne!(a.state_hash(), initial);
    assert_eq!(a.state_hash(), b.state_hash());
    run(&mut b, 80);
    assert_ne!(a.state_hash(), b.state_hash());
}

#[test]
fn every_clock_write_keeps_tick_in_step_with_level_time() {
    let mut map = MapEntities::spawn(&lump(), &Models);
    assert_eq!(map.tick(), 0);
    map.think(80);
    assert_eq!(map.tick(), 10);
    map.step_movers(&Models, &Void, 800, None);
    assert_eq!(map.tick(), 100);
    map.activate(1, 808);
    assert_eq!(map.tick(), 101);
}

#[test]
fn rng_streams_are_seeded_per_tick_and_purpose() {
    let mut map = MapEntities::spawn(&lump(), &Models);
    map.set_seed(7);
    map.think(8);
    let first = map.rng_stream(1).next_u64();
    assert_eq!(
        first,
        map.rng_stream(1).next_u64(),
        "pure function of state"
    );
    assert_ne!(
        first,
        map.rng_stream(2).next_u64(),
        "purposes are independent"
    );
    map.think(16);
    assert_ne!(first, map.rng_stream(1).next_u64(), "ticks are independent");
    map.set_seed(8);
    map.think(8);
    assert_ne!(first, map.rng_stream(1).next_u64(), "seeds are independent");
    map.set_seed(7);
    assert_eq!(first, map.rng_stream(1).next_u64());
}

#[test]
fn generic_sim_timers_order_repeats_and_drain_once() {
    let mut map = MapEntities::spawn(&[], &Models);
    let repeating = map.schedule_sim_timer(SimTimerSpec {
        delay_ms: -5,
        repeat_ms: Some(8),
        tag: "repeat".into(),
        payload: 11,
    });
    let single = map.schedule_sim_timer(SimTimerSpec {
        delay_ms: 16,
        repeat_ms: None,
        tag: "single".into(),
        payload: 22,
    });
    assert_eq!(repeating, TimerId(0));
    assert_eq!(single, TimerId(1));

    map.think(0);
    assert!(map.drain_due_timers().is_empty());
    map.think(16);
    assert_eq!(
        map.drain_due_timers(),
        vec![
            FiredSimTimer {
                id: repeating,
                tag: "repeat".into(),
                payload: 11,
                due_ms: 0
            },
            FiredSimTimer {
                id: repeating,
                tag: "repeat".into(),
                payload: 11,
                due_ms: 8
            },
            FiredSimTimer {
                id: repeating,
                tag: "repeat".into(),
                payload: 11,
                due_ms: 16
            },
            FiredSimTimer {
                id: single,
                tag: "single".into(),
                payload: 22,
                due_ms: 16
            },
        ]
    );
    assert!(map.drain_due_timers().is_empty());
    map.think(16);
    assert!(map.drain_due_timers().is_empty());
    map.think(24);
    assert_eq!(map.drain_due_timers()[0].due_ms, 24);
}

#[test]
fn generic_sim_timer_clear_cancels_pending_without_reusing_ids_and_hashes_queue() {
    let mut map = MapEntities::spawn(&[], &Models);
    let first = map.schedule_sim_timer(SimTimerSpec {
        delay_ms: 100,
        repeat_ms: None,
        tag: "first".into(),
        payload: 1,
    });
    let before_cancel = map.state_hash();
    assert!(map.cancel_sim_timer(first));
    assert!(!map.cancel_sim_timer(first));
    let second = map.schedule_sim_timer(SimTimerSpec {
        delay_ms: 0,
        repeat_ms: None,
        tag: "second".into(),
        payload: 2,
    });
    assert_eq!(second, TimerId(1));
    assert_ne!(before_cancel, map.state_hash());
    map.clear_sim_timers();
    assert_eq!(
        map.schedule_sim_timer(SimTimerSpec {
            delay_ms: 1,
            repeat_ms: None,
            tag: "third".into(),
            payload: 3
        }),
        TimerId(2)
    );
    map.think(8);
    let due_hash = map.state_hash();
    assert_eq!(map.drain_due_timers()[0].id, TimerId(2));
    assert_ne!(due_hash, map.state_hash());
}

#[test]
#[should_panic(expected = "repeating timer interval must be positive")]
fn generic_timer_rejects_nonpositive_repeat_intervals() {
    let mut map = MapEntities::spawn(&[], &Models);
    map.schedule_sim_timer(SimTimerSpec {
        delay_ms: 0,
        repeat_ms: Some(0),
        tag: "invalid".into(),
        payload: 0,
    });
}

#[test]
fn generic_timer_bounds_large_repeat_catchup() {
    let mut map = MapEntities::spawn(&[], &Models);
    let id = map.schedule_sim_timer(SimTimerSpec {
        delay_ms: 0,
        repeat_ms: Some(1),
        tag: "bounded".into(),
        payload: 0,
    });
    assert_eq!(id, TimerId(0));

    map.think(65_537);
    let fired = map.drain_due_timers();
    assert_eq!(fired.len(), 65_538);
    for (deadline, timer) in fired.iter().enumerate() {
        assert_eq!(
            timer,
            &FiredSimTimer {
                id,
                tag: "bounded".into(),
                payload: 0,
                due_ms: deadline as i64,
            }
        );
    }

    map.think(65_538);
    assert_eq!(
        map.drain_due_timers(),
        vec![FiredSimTimer {
            id,
            tag: "bounded".into(),
            payload: 0,
            due_ms: 65_538,
        }]
    );
}

#[test]
fn generic_sim_timers_run_on_full_player_ticks() {
    let mut map = MapEntities::spawn(&[], &Models);
    map.set_player(
        0,
        WalkPlayer::from_noclip(&qf_sim::movement::player::NoclipPlayer {
            position: Vec3::new(0.0, 0.0, 24.0),
            view_angles: qf_math::ViewAngles::ZERO,
        }),
    );
    let id = map.schedule_sim_timer(SimTimerSpec {
        delay_ms: 8,
        repeat_ms: None,
        tag: "tick".into(),
        payload: 4,
    });
    map.tick_players(&Void, &Models, 8).unwrap();
    assert_eq!(
        map.drain_due_timers(),
        vec![FiredSimTimer {
            id,
            tag: "tick".into(),
            payload: 4,
            due_ms: 8
        }]
    );
}
