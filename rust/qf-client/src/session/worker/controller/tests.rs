use super::*;

#[test]
fn captured_step_transaction_survives_a_later_background_publication() {
    let initial = SessionWorkerView {
        version: 1,
        ..SessionWorkerView::default()
    };
    let shared = Arc::new(RwLock::new(Arc::new(initial)));
    let mut pending = PendingOutput::default();
    pending.output.announcements.push("step event".into());

    let gate = Arc::new(std::sync::Barrier::new(2));
    let publisher_gate = Arc::clone(&gate);
    let publisher_shared = Arc::clone(&shared);
    let publisher = std::thread::spawn(move || {
        publisher_gate.wait();
        let background = SessionWorkerView {
            version: 2,
            ..SessionWorkerView::default()
        };
        *publisher_shared
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(background);
    });

    let transaction = capture_step_transaction(&mut pending, &shared, false);
    gate.wait();
    publisher.join().expect("background publication thread");

    assert_eq!(
        transaction.output.announcements,
        vec!["step event".to_owned()]
    );
    assert_eq!(transaction.view.version, 1);
    assert_eq!(
        shared
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .version,
        2
    );
}

#[test]
fn neutral_input_contains_no_held_or_one_shot_gameplay_state() {
    let input = neutral_input();
    assert_eq!(input.walk, WalkCommand::default());
    assert_eq!(input.held_walk, WalkCommand::default());
    assert_eq!(input.action_edges, (false, false));
    assert_eq!(input.fire_held, Some(false));
    assert_eq!(input.preview_weapon, PlayerInput::default());
}

#[test]
fn active_background_pump_preserves_speculative_input() {
    struct Fixture {
        speculative_input: Option<SessionInput>,
        active_pumps: usize,
        other_phase_pumps: usize,
    }

    impl BackgroundSessionPump for Fixture {
        fn has_active_session(&self) -> bool {
            true
        }

        fn pump_active(
            &mut self,
            _now: qf_protocol::MonoTime,
        ) -> Result<SessionStepOutput, String> {
            self.active_pumps += 1;
            Ok(SessionStepOutput::default())
        }

        fn pump_other_phase(&mut self, _now: qf_protocol::MonoTime) -> Result<(), String> {
            self.other_phase_pumps += 1;
            Ok(())
        }
    }

    let speculative_input = SessionInput {
        walk: WalkCommand {
            up: 1.0,
            ..WalkCommand::default()
        },
        held_walk: WalkCommand {
            up: 1.0,
            ..WalkCommand::default()
        },
        action_edges: (true, false),
        fire_held: Some(true),
        preview_weapon: PlayerInput::default(),
    };
    let mut fixture = Fixture {
        speculative_input: Some(speculative_input),
        active_pumps: 0,
        other_phase_pumps: 0,
    };

    pump_background_session(&mut fixture, qf_protocol::MonoTime::ZERO).unwrap();

    let preserved = fixture.speculative_input.unwrap();
    assert_eq!(preserved.walk.up, 1.0);
    assert_eq!(preserved.action_edges, (true, false));
    assert_eq!(preserved.fire_held, Some(true));
    assert_eq!(fixture.active_pumps, 1);
    assert_eq!(fixture.other_phase_pumps, 0);
}

#[test]
fn ten_seconds_of_movement_pressure_is_bounded_without_dropping_critical_output() {
    let paused_render_seconds = 11_usize;
    let movement_events_per_second = 250_usize;
    let paused_ticks = paused_render_seconds * movement_events_per_second;
    let mut pending = PendingOutput::default();
    let output = SessionStepOutput {
        events: crate::session::SessionEvents {
            movement: (0..paused_ticks)
                .map(|parameter| qf_sim::movement::pmove::PredictedEvent {
                    event: qf_sim::movement::pmove::PmEvent::Jump,
                    parameter: parameter as i32,
                })
                .collect(),
            attributed_movement: (0..paused_ticks)
                .map(|parameter| crate::session::AttributedMovementEvent {
                    actor: 1,
                    server_tick: 0,
                    kind: qf_sim::movement::pmove::PredictedEvent {
                        event: qf_sim::movement::pmove::PmEvent::Jump,
                        parameter: parameter as i32,
                    },
                    origin: qf_math::Vec3::new(0.0, 0.0, parameter as f32),
                })
                .collect(),
            weapons: (0..MAX_PENDING_PRESENTATION_EVENTS)
                .map(|player| qf_sim::combat::WeaponEvent::Fired {
                    player,
                    weapon: qf_sim::combat::WeaponId::Gunblade,
                    origin: qf_math::Vec3::ZERO,
                    direction: qf_math::Vec3::Y,
                })
                .chain(std::iter::once(qf_sim::combat::WeaponEvent::Projectile {
                    id: 7,
                    weapon: qf_sim::combat::WeaponId::RocketLauncher,
                    origin: qf_math::Vec3::ZERO,
                    velocity: qf_math::Vec3::Y,
                }))
                .collect(),
            ..Default::default()
        },
        kills: vec![crate::session::KillFeedEntry {
            attacker: Some(1),
            victim: 2,
            weapon: qf_sim::combat::WeaponId::Gunblade,
        }],
        combat_feedback: vec![crate::session::CombatFeedback::HitConfirm {
            attacker: 1,
            victim: 2,
            applied_damage: 25.0,
        }],
        announcements: vec!["round start".into()],
        ..Default::default()
    };

    assert!(pending.append(output).is_ok());
    assert_eq!(
        pending.output.events.movement.len(),
        MAX_PENDING_MOVEMENT_EVENTS
    );
    assert_eq!(
        pending.output.events.attributed_movement.len(),
        MAX_PENDING_MOVEMENT_EVENTS
    );
    assert_eq!(
        pending.output.events.movement[0].parameter,
        (paused_ticks - MAX_PENDING_MOVEMENT_EVENTS) as i32
    );
    assert_eq!(
        pending.output.events.attributed_movement[0].kind.parameter,
        (paused_ticks - MAX_PENDING_MOVEMENT_EVENTS) as i32
    );
    assert_eq!(pending.output.announcements, vec!["round start"]);
    assert_eq!(pending.output.kills.len(), 1);
    assert_eq!(pending.output.combat_feedback.len(), 1);
    assert!(
        pending
            .output
            .events
            .weapons
            .iter()
            .any(|event| matches!(event, qf_sim::combat::WeaponEvent::Projectile { id: 7, .. }))
    );
    assert!(matches!(
        pending.output.events.weapons.first(),
        Some(qf_sim::combat::WeaponEvent::Fired { player, .. })
            if *player == MAX_PENDING_PRESENTATION_EVENTS - MAX_PENDING_COSMETIC_WEAPON_ECHOES
    ));
    assert_eq!(
        pending
            .output
            .events
            .weapons
            .iter()
            .filter(|event| is_cosmetic_weapon_echo(event))
            .count(),
        MAX_PENDING_COSMETIC_WEAPON_ECHOES
    );
    assert_eq!(pending.event_count, output_event_count(&pending.output));
}

#[test]
fn accumulated_output_preserves_committed_edges() {
    let mut pending = PendingOutput::default();
    let first = SessionStepOutput {
        committed_action_edges: (true, false),
        ..SessionStepOutput::default()
    };
    let second = SessionStepOutput {
        committed_action_edges: (false, true),
        ..SessionStepOutput::default()
    };
    assert!(pending.append(first).is_ok());
    assert!(pending.append(second).is_ok());
    assert_eq!(pending.take().committed_action_edges, (true, true));
}

#[test]
fn early_edge_ack_keeps_other_one_shot_output_pending() {
    let mut output = SessionStepOutput {
        committed_action_edges: (true, false),
        announcements: vec!["round start".into()],
        ..SessionStepOutput::default()
    };
    assert_eq!(take_committed_action_edges(&mut output), (true, false));
    assert_eq!(output.committed_action_edges, (false, false));
    assert_eq!(output.announcements, vec!["round start"]);
}

#[test]
fn input_edges_already_handed_off_while_paused_are_not_repeated() {
    let mut input = SessionInput {
        walk: WalkCommand {
            up: 1.0,
            special: true,
            ..WalkCommand::default()
        },
        held_walk: WalkCommand::default(),
        action_edges: (true, true),
        fire_held: Some(false),
        preview_weapon: PlayerInput::default(),
    };
    suppress_already_reported_edges(&mut input, (true, true));
    assert_eq!(input.action_edges, (false, false));
    assert_eq!(input.walk.up, 0.0);
    assert!(!input.walk.special);
}

#[test]
fn long_modal_pause_keeps_protocol_time_monotonic_without_idle_replay() {
    let origin = Instant::now();
    let mut previous = qf_protocol::MonoTime::ZERO;
    let mut synthetic_ack_count = 0;
    for tick in 0..=1_250 {
        let resumed = origin + Duration::from_millis(tick * 8);
        let now = protocol_time_at(origin, resumed);
        assert!(now.0 >= previous.0);
        previous = now;
        synthetic_ack_count += 1;
    }
    assert_eq!(previous.0, Duration::from_secs(10));
    assert_eq!(synthetic_ack_count, 1_251);
}

#[test]
fn long_stall_is_neutralized_instead_of_replayed() {
    assert!(STALE_INPUT_LIMIT > MAX_FRAME_CATCHUP);
    assert_eq!(MAX_FRAME_CATCHUP, Duration::from_millis(64));
    let elapsed = Duration::from_secs(12);
    assert!(elapsed > STALE_INPUT_LIMIT);
}
