//! Active-session state transitions, events, and public session operations.

mod presentation;
pub(super) use presentation::*;

use super::*;
pub(super) fn advance_active(
    mut conn: ClientConn<Active>,
    now: MonoTime,
) -> Result<ClientPhase, ConnectionError> {
    if now.0 < conn.state.core.last_now.0 {
        return Err(ConnectionError::ClockRegression);
    }
    conn.state.core.last_now = now;
    if let Some(message) = conn.state.core.disconnected.clone() {
        return Err(ConnectionError::Disconnected(message));
    }
    if conn.state.core.timed_out
        || now.saturating_sub(conn.state.core.last_receive) >= Duration::from_secs(10)
    {
        return Err(ConnectionError::Timeout);
    }
    process_active_reliable(&mut conn.state, now)?;
    let _ = process_active_snapshots(&mut conn.state, now)?;
    conn.state.presentation = conn.state.interp.sample(now);
    Ok(ClientPhase::Active(conn))
}
pub(super) fn catchup_weapon(
    first: &PlayerInput,
    tick_index: usize,
    fire_held: bool,
) -> PlayerInput {
    if tick_index == 0 {
        *first
    } else {
        PlayerInput {
            fire: fire_held,
            select: None,
            cycle: 0,
        }
    }
}

pub(super) fn process_active_reliable(
    active: &mut Active,
    now: MonoTime,
) -> Result<(), ConnectionError> {
    while let Some(message) = active.core.reliable.pop_front() {
        match message {
            S2CReliable::ServerData { spawn_count, .. } => {
                if spawn_count != active.spec.spawn_count {
                    return Err(ConnectionError::GenerationChanged {
                        expected: active.spec.spawn_count,
                        received: spawn_count,
                    });
                }
            }
            S2CReliable::ServerInfoUpdate { changed } => {
                for (key, value) in changed {
                    if value.is_empty() {
                        active.server_info.remove(&key);
                    } else {
                        active.server_info.insert(key, value);
                    }
                }
            }
            S2CReliable::OptionsStatus { values } => {
                active.options_values = values.into_iter().collect();
            }
            S2CReliable::ServerPrint { kind, text } => {
                if active.prints.len() == MAX_PRINTS {
                    active.prints.pop_front();
                }
                active.prints.push_back((kind, text));
            }
            S2CReliable::Events {
                server_tick,
                events,
            } => {
                for event in events {
                    apply_net_event_with_echo(
                        &mut active.effects,
                        event,
                        NetEventContext {
                            local_slot: usize::from(active.spec.local_slot.as_u8()),
                            server_tick,
                            now,
                            shot_echo_credits: &mut active.shot_echo_credits,
                            presented_visibility: &mut active.presented_visibility,
                            emit_visibility_changes: !active.initial_visibility_pending,
                        },
                    );
                }
            }
            S2CReliable::SnapshotPart(_) => {
                return Err(ConnectionError::InvalidServerData(
                    "unassembled snapshot part reached the application queue".into(),
                ));
            }
        }
    }
    Ok(())
}
#[cfg(test)]
pub(super) fn apply_net_event(
    output: &mut SessionStepOutput,
    event: NetGameEvent,
    local_slot: usize,
    server_tick: u32,
    presented_visibility: &mut BTreeMap<u16, (bool, u32, bool)>,
    emit_visibility_changes: bool,
) {
    let mut shot_echo_credits = VecDeque::new();
    apply_net_event_with_echo(
        output,
        event,
        NetEventContext {
            local_slot,
            server_tick,
            now: MonoTime::ZERO,
            shot_echo_credits: &mut shot_echo_credits,
            presented_visibility,
            emit_visibility_changes,
        },
    );
}

pub(super) struct NetEventContext<'a> {
    pub(super) local_slot: usize,
    pub(super) server_tick: u32,
    pub(super) now: MonoTime,
    pub(super) shot_echo_credits: &'a mut VecDeque<ShotEchoCredit>,
    pub(super) presented_visibility: &'a mut BTreeMap<u16, (bool, u32, bool)>,
    pub(super) emit_visibility_changes: bool,
}

pub(super) fn apply_net_event_with_echo(
    output: &mut SessionStepOutput,
    event: NetGameEvent,
    context: NetEventContext<'_>,
) {
    match event {
        NetGameEvent::Weapon(event) => {
            if !consume_local_shot_echo(
                context.shot_echo_credits,
                &event,
                context.local_slot,
                context.server_tick,
                context.now,
            ) {
                if let WeaponEvent::Fired { player, weapon, .. } = &event {
                    let actor = *player;
                    if actor != context.local_slot {
                        output.events.animation_events.push(
                            crate::player_animation_inputs::TimedAnimationEvent {
                                actor,
                                server_tick: context.server_tick,
                                kind: crate::player_animation_inputs::PlayerAnimationEventKind::WeaponFired(
                                    *weapon,
                                ),
                            },
                        );
                    }
                }
                output.events.weapons.push(event);
            }
        }
        NetGameEvent::Trigger(event) => {
            output.events.triggers.push(event);
        }
        NetGameEvent::Pmove {
            actor,
            kind,
            origin,
        } => {
            output
                .events
                .attributed_movement
                .push(AttributedMovementEvent {
                    actor: usize::from(actor.as_u8()),
                    server_tick: context.server_tick,
                    kind,
                    origin,
                });
            let actor = usize::from(actor.as_u8());
            if actor != context.local_slot {
                output.events.animation_events.push(
                    crate::player_animation_inputs::TimedAnimationEvent {
                        actor,
                        server_tick: context.server_tick,
                        kind: crate::player_animation_inputs::PlayerAnimationEventKind::Pmove(kind),
                    },
                );
            }
        }
        NetGameEvent::Pain { actor, origin: _ } => {
            let actor = usize::from(actor.as_u8());
            if actor != context.local_slot {
                output.events.animation_events.push(
                    crate::player_animation_inputs::TimedAnimationEvent {
                        actor,
                        server_tick: context.server_tick,
                        kind: crate::player_animation_inputs::PlayerAnimationEventKind::Pain,
                    },
                );
            }
        }
        NetGameEvent::VictimDamage {
            victim,
            applied_damage,
        } => {
            output.combat_feedback.push(CombatFeedback::VictimDamage {
                victim: usize::from(victim.as_u8()),
                applied_damage,
            });
            output.events.animation_events.push(
                crate::player_animation_inputs::TimedAnimationEvent {
                    actor: usize::from(victim.as_u8()),
                    server_tick: context.server_tick,
                    kind: crate::player_animation_inputs::PlayerAnimationEventKind::Pain,
                },
            );
        }
        NetGameEvent::HitConfirm {
            attacker,
            victim,
            applied_damage,
        } => {
            output.combat_feedback.push(CombatFeedback::HitConfirm {
                attacker: usize::from(attacker.as_u8()),
                victim: usize::from(victim.as_u8()),
                applied_damage,
            });
        }
        NetGameEvent::Pickup { event, origin } => {
            let (pickup, visible) = match &event {
                qf_sim::combat::pickups::PickupEvent::PickedUp { pickup, .. } => (*pickup, false),
                qf_sim::combat::pickups::PickupEvent::Respawned { pickup, .. } => (*pickup, true),
            };
            if let Ok(index) = u16::try_from(pickup) {
                let previous = context.presented_visibility.get(&index).copied();
                let applies = match previous {
                    None => true,
                    Some((_, tick, from_snapshot)) => {
                        qf_protocol::sequence_is_newer(context.server_tick, tick)
                            || (context.server_tick == tick && !from_snapshot)
                    }
                };
                if applies {
                    if context.emit_visibility_changes
                        && (previous
                            .is_some_and(|(previous_visible, _, _)| previous_visible != visible)
                            || previous.is_none() && visible)
                    {
                        output.events.visibility.push((usize::from(index), visible));
                    }
                    context
                        .presented_visibility
                        .insert(index, (visible, context.server_tick, false));
                }
            }
            output.events.pickup_events.push(event);
            output
                .events
                .pickup_sounds
                .push(qf_sim::sound::sound_for_pickup_event(
                    &event,
                    origin,
                    context.local_slot,
                ));
        }
        NetGameEvent::Sound(event) => output.events.sounds.push(event),
        NetGameEvent::Explosion { origin } => output.explosions.push(origin),
        NetGameEvent::KillFeed {
            attacker,
            victim,
            weapon,
        } => output.kills.push(crate::session::types::KillFeedEntry {
            attacker: attacker.map(|slot| usize::from(slot.as_u8())),
            victim: usize::from(victim.as_u8()),
            weapon,
        }),
        NetGameEvent::Award {
            player,
            classification,
        } => {
            if usize::from(player.as_u8()) == context.local_slot {
                output
                    .announcements
                    .push(classification.message().to_owned());
            }
        }
        NetGameEvent::Announcement { text } => output.announcements.push(text),
    }
}

pub(super) fn retry_full_snapshot_request(
    core: &mut EstablishedCore,
) -> Result<(), ConnectionError> {
    if !core.full_snapshot_retry_pending || core.full_snapshot_requested {
        return Ok(());
    }
    match core
        .endpoint
        .queue_reliable(&C2SReliable::RequestFullSnapshot)
    {
        Ok(()) => {
            core.full_snapshot_retry_pending = false;
            core.full_snapshot_requested = true;
        }
        Err(qf_protocol::ProtocolError::BufferFull) => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub(super) fn merge_step_output(output: &mut SessionStepOutput, mut additional: SessionStepOutput) {
    output.events.ticks = output.events.ticks.saturating_add(additional.events.ticks);
    output
        .events
        .triggers
        .append(&mut additional.events.triggers);
    output.events.weapons.append(&mut additional.events.weapons);
    output
        .events
        .movement
        .append(&mut additional.events.movement);
    output
        .events
        .attributed_movement
        .append(&mut additional.events.attributed_movement);
    output
        .events
        .animation_events
        .append(&mut additional.events.animation_events);
    output
        .events
        .visibility
        .append(&mut additional.events.visibility);
    output
        .events
        .pickup_events
        .append(&mut additional.events.pickup_events);
    output
        .events
        .pickup_sounds
        .append(&mut additional.events.pickup_sounds);
    output.events.sounds.append(&mut additional.events.sounds);
    output.recorder_event = additional.recorder_event.or(output.recorder_event.take());
    output.view_rewritten |= additional.view_rewritten;
    output.explosions.append(&mut additional.explosions);
    output.kills.append(&mut additional.kills);
    output
        .combat_feedback
        .append(&mut additional.combat_feedback);
    output.roster = additional.roster;
    output.committed_action_edges.0 |= additional.committed_action_edges.0;
    output.committed_action_edges.1 |= additional.committed_action_edges.1;
    output.input_reset |= additional.input_reset;
    output.announcements.append(&mut additional.announcements);
}

pub(super) fn drain_active_effects(active: &mut Active) -> SessionStepOutput {
    let mut output = std::mem::take(&mut active.effects);
    output.roster = project_roster(active);
    if active.initial_visibility_pending {
        output.events.visibility.extend(
            active
                .content
                .candidate_lump_indices
                .iter()
                .map(|&index| (index, false)),
        );
        append_presented_visibility(&mut output.events.visibility, &active.presented_visibility);
        active.initial_visibility_pending = false;
    }
    output
}

impl ClientConn<Active> {
    /// Returns the complete predicted local pmove state while in walking mode.
    pub fn local_walk_pmove_state(&self) -> Option<PmoveState> {
        self.state.prediction.walk_state()
    }

    /// Clears an already processed snapshot discontinuity when starting a new segment.
    pub fn clear_pending_recording_discontinuity(&mut self) {
        self.state.recording_discontinuity_pending = false;
    }

    /// Advances fixed-tick prediction, queues commands, and drains effects once.
    pub fn step(
        &mut self,
        now: MonoTime,
        elapsed: Duration,
        walk: WalkCommand,
        take_weapon_input: &mut dyn FnMut() -> PlayerInput,
        recorder: &mut MovementRecorder,
    ) -> Result<StepOutput, ConnectionError> {
        self.step_with_input(
            now,
            elapsed,
            SessionInput::from_walk(walk),
            take_weapon_input,
            recorder,
        )
    }

    /// Advances with explicit tap, held-state, and zero-tick preview input from the frame owner.
    pub fn step_with_input(
        &mut self,
        now: MonoTime,
        elapsed: Duration,
        input: SessionInput,
        take_weapon_input: &mut dyn FnMut() -> PlayerInput,
        recorder: &mut MovementRecorder,
    ) -> Result<StepOutput, ConnectionError> {
        let active = &mut self.state;
        if now.0 < active.core.last_now.0 {
            return Err(ConnectionError::ClockRegression);
        }
        active.core.last_now = now;
        if let Err(error) = process_active_reliable(active, now) {
            flush_generation_recording(recorder, &error);
            return Err(error);
        }
        if let Err(error) = process_active_snapshots(active, now) {
            flush_generation_recording(recorder, &error);
            return Err(error);
        }
        let discontinuity_pending = std::mem::take(&mut active.recording_discontinuity_pending);
        let generation_changed = recorder
            .spawn_count()
            .is_some_and(|recording_spawn| recording_spawn != active.spec.spawn_count);
        let mut recorder_event = if recorder.is_recording()
            && (discontinuity_pending || generation_changed || !active.prediction.is_walking())
        {
            Some(recorder.stop_recording())
        } else {
            None
        };
        let input_reset = std::mem::take(&mut active.input_reset_pending);
        let input = if input_reset {
            cancel_pending_shot_preview(active);
            active.action_edge_intents.clear();
            SessionInput::from_walk(WalkCommand::default())
        } else {
            input
        };
        let role = role_from_world(&active.world, active.camera);
        let role_changed = active.prediction.role() != role;
        if role_changed {
            cancel_pending_shot_preview(active);
            active.shot_echo_credits.clear();
            active.action_edge_intents.clear();
        }
        active.effects.view_rewritten |= active.prediction.set_role_and_report_view_rewrite(role);
        if role_changed {
            reset_local_presentation(active);
        }
        let committed_action_edges = action_edge_handoff_complete(active);
        if recorder.is_recording() && !active.prediction.is_walking() {
            recorder_event = Some(recorder.stop_recording());
        }
        active.accumulator = bounded_accumulator(active.accumulator, elapsed);
        let due = usize::try_from(active.accumulator.as_nanos() / FIXED_TICK.as_nanos())
            .unwrap_or(usize::MAX);
        let ticks = due.min(MAX_CATCH_UP_TICKS);
        let first_weapon = if ticks > 0 {
            Some(if input_reset {
                PlayerInput::default()
            } else {
                take_weapon_input()
            })
        } else {
            None
        };
        let fire_held = input
            .fire_held
            .unwrap_or_else(|| first_weapon.as_ref().is_some_and(|weapon| weapon.fire));
        let movers = visible_mover_poses(&active.world);
        let map = Arc::clone(&active.content.map);
        let bsp_world = BspWorld::new(&map.bsp);
        let collision = MoverWorld::new(&bsp_world, map.bsp.as_ref(), &movers);
        let mut fresh_events = Vec::new();
        let mut fresh_weapons = Vec::new();
        let mut completed_ticks = 0_usize;
        let already_pending_jump = active.action_edge_intents.iter().any(|intent| intent.jump);
        let already_pending_special = active
            .action_edge_intents
            .iter()
            .any(|intent| intent.special);
        let new_action_edges = (
            input.action_edges.0 && !already_pending_jump && !committed_action_edges.0,
            input.action_edges.1 && !already_pending_special && !committed_action_edges.1,
        );
        let mut first_walk = input.walk;
        let mut held_walk = input.held_walk;
        if input.action_edges.0 && !new_action_edges.0 {
            first_walk.up = held_walk.up;
        }
        if input.action_edges.1 && !new_action_edges.1 {
            first_walk.special = held_walk.special;
        }
        if active.world.local_player.team == Team::Spectator
            && matches!(active.camera, SpectatorMode::Chase { .. })
        {
            first_walk = WalkCommand::default();
            held_walk = WalkCommand::default();
        }
        for index in 0..ticks {
            let weapon = first_weapon
                .as_ref()
                .map_or_else(PlayerInput::default, |first| {
                    catchup_weapon(first, index, fire_held)
                });
            let command = qf_protocol::UserCmd {
                cmd_seq: active.next_cmd_seq,
                client_tick: active.local_tick,
                walk: if index == 0 { first_walk } else { held_walk },
                weapon,
            };
            let pre_pose = presentation_pose(&active.prediction);
            let pre_step_pmove_state = recorder
                .is_recording()
                .then(|| active.prediction.walk_state())
                .flatten();
            let tick = match active.prediction.predict(&collision, command) {
                Ok(tick) => tick,
                Err(error) => {
                    if let Some(gap) = active
                        .core
                        .enqueue_prediction_commands(&active.prediction)?
                    {
                        active.prediction.mark_replay_gap(gap);
                    }
                    active.core.tick = active.local_tick;
                    active.effects.events.ticks =
                        active.effects.events.ticks.saturating_add(completed_ticks);
                    active.effects.events.movement.append(&mut fresh_events);
                    active.presentation = active.interp.sample(now);
                    return Err(error.into());
                }
            };
            let post_pose = presentation_pose(&active.prediction);
            active.local_presentation_from = Some(pre_pose);
            active.local_presentation_to = Some(post_pose);
            fresh_events.extend(tick.movement);
            if let Some(fired_weapon) = tick.fired_weapon {
                let preview_matches = index == 0
                    && active.pending_shot_preview.is_some_and(|preview| {
                        preview.weapon == fired_weapon
                            && preview.command_seq == active.next_cmd_seq
                            && first_weapon.is_some_and(|first| preview.input == first)
                    });
                if preview_matches {
                    active.pending_shot_preview = None;
                    for credit in &mut active.shot_echo_credits {
                        if credit.speculative {
                            credit.speculative = false;
                        }
                    }
                } else {
                    cancel_pending_shot_preview(active);
                    let firing_angles = active.prediction.view().1;
                    append_local_shot_events(
                        active,
                        fired_weapon,
                        now,
                        false,
                        firing_angles,
                        &mut fresh_weapons,
                    );
                }
            } else if index == 0 {
                cancel_pending_shot_preview(active);
            }
            if index == 0 && (new_action_edges.0 || new_action_edges.1) {
                let sequence = active.next_cmd_seq;
                retain_action_edge_intent(
                    active,
                    ActionEdgeIntent {
                        sequence,
                        jump: new_action_edges.0,
                        special: new_action_edges.1,
                    },
                );
            }
            if let Some(record) = tick.record
                && let Some(mut shadow) = pre_step_pmove_state
            {
                let shadow_outcome = pmove(
                    &bsp_world,
                    &PmoveRules::default(),
                    &mut shadow,
                    &record.outcome.command,
                );
                let expected = TickResult::from_state(
                    &record.state,
                    &record.outcome.result,
                    record.trigger_events > 0,
                );
                let replayed =
                    TickResult::from_state(&shadow, &shadow_outcome, record.trigger_events > 0);
                if expected != replayed || shadow != record.state {
                    recorder_event = Some(recorder.stop_recording());
                } else {
                    recorder.push_tick(&record);
                }
            }
            active.next_cmd_seq = active.next_cmd_seq.wrapping_add(1);
            active.local_tick = active.local_tick.wrapping_add(1);
            active.accumulator = active.accumulator.saturating_sub(FIXED_TICK);
            completed_ticks = completed_ticks.saturating_add(1);
        }
        if ticks == 0 && !input_reset {
            preview_local_shot(
                active,
                input.preview_weapon,
                input.walk.view_angles,
                now,
                &mut fresh_weapons,
            );
        }
        if let Some(gap) = active
            .core
            .enqueue_prediction_commands(&active.prediction)?
        {
            active.prediction.mark_replay_gap(gap);
        }
        active.core.tick = active.local_tick;
        let mut output = drain_active_effects(active);
        output.recorder_event = recorder_event;
        output.events.ticks = output.events.ticks.saturating_add(ticks);
        output.events.movement.extend(fresh_events);
        output.events.weapons.extend(fresh_weapons);
        output.committed_action_edges = committed_action_edges;
        output.input_reset = input_reset;
        active.presentation = active.interp.sample(now);
        Ok(output)
    }

    /// Returns the active point-in-time presentation snapshot.
    pub fn snapshot(&self) -> SessionSnapshot {
        let active = &self.state;
        let local = &active.world.local_player;
        let interpolated = active.presentation.as_ref();
        let players_wire: Vec<_> = interpolated
            .map(|p| p.players.clone())
            .unwrap_or_else(|| active.world.players.values().cloned().collect());
        let mut players: Vec<SessionPlayer> = players_wire
            .iter()
            .filter_map(|player| {
                let pose = player.pose.as_ref()?;
                Some(SessionPlayer {
                    slot: usize::from(player.slot.as_u8()),
                    name: player
                        .name
                        .clone()
                        .unwrap_or_else(|| format!("PLAYER {}", player.slot.as_u8())),
                    team: player.team,
                    origin: pose.origin,
                    velocity: pose.velocity,
                    held_weapon: pose.held_weapon,
                    weapon_phase: pose.weapon_phase,
                    crouch: pose.crouch,
                    teleport_seq: player.teleport_seq,
                    yaw: pose.yaw,
                    pitch: pose.pitch,
                    alive: player.alive,
                    is_local: player.slot.as_u8() == active.spec.local_slot.as_u8(),
                })
            })
            .collect();
        if !players.iter().any(|player| player.is_local) {
            players.push(SessionPlayer {
                slot: usize::from(active.spec.local_slot.as_u8()),
                name: active.core.config.name.clone(),
                team: local.team,
                origin: local.pmove.origin,
                velocity: active.prediction.velocity(),
                held_weapon: local
                    .inventory
                    .as_ref()
                    .and_then(|inventory| inventory.selected()),
                weapon_phase: local.inventory.as_ref().map(|inventory| inventory.state()),
                crouch: local.pmove.maxs == qf_sim::movement::pmove::PLAYER_CROUCH_MAXS,
                teleport_seq: local.teleport_seq,
                yaw: local.pmove.view_angles[1],
                pitch: local.pmove.view_angles[0],
                alive: local.alive,
                is_local: true,
            });
            players.sort_by_key(|player| player.slot);
        }
        let local_slot = usize::from(active.spec.local_slot.as_u8());
        let mut counts = (0_usize, 0_usize);
        let mut alive_counts = (0_i32, 0_i32);
        let mut has_local = false;
        for player in active.world.players.values() {
            has_local |= player.slot == active.spec.local_slot;
            match player.team {
                Team::Alpha => {
                    counts.0 += 1;
                    if player.alive {
                        alive_counts.0 += 1;
                    }
                }
                Team::Beta => {
                    counts.1 += 1;
                    if player.alive {
                        alive_counts.1 += 1;
                    }
                }
                Team::Spectator => {}
            }
        }
        if !has_local {
            match local.team {
                Team::Alpha => {
                    counts.0 += 1;
                    alive_counts.0 += i32::from(local.alive);
                }
                Team::Beta => {
                    counts.1 += 1;
                    alive_counts.1 += i32::from(local.alive);
                }
                Team::Spectator => {}
            }
        }
        let chase = match active.camera {
            SpectatorMode::Chase { target } => active
                .world
                .players
                .get(&(target as u8))
                .filter(|player| player.alive && player.pose.is_some())
                .and_then(|_| {
                    players_wire.iter().find(|player| {
                        usize::from(player.slot.as_u8()) == target
                            && player.alive
                            && player.pose.is_some()
                    })
                }),
            SpectatorMode::FreeFly => None,
        };
        let (_, predicted_angles) = active.prediction.view();
        let usercmd_view_angles = active.prediction.usercmd_view().to_array();
        let view_delta_active = active.prediction.view_delta_active();
        let local_presentation = interpolated_local_presentation(active);
        let (eye, view_angles, velocity, health, armor, alive, inventory) = if let Some(target) =
            chase
        {
            let pose = target.pose.as_ref().expect("chase target has a pose");
            let eye = pose.origin + Vec3::new(0.0, 0.0, 30.0);
            (
                eye.to_array(),
                [pose.pitch, pose.yaw, 0.0],
                pose.velocity,
                i32::from(pose.health),
                i32::from(pose.armor),
                target.alive,
                pose.inventory.as_ref().cloned(),
            )
        } else if local.team == Team::Spectator && matches!(active.camera, SpectatorMode::FreeFly) {
            (
                local_presentation.eye,
                predicted_angles,
                Vec3::ZERO,
                0,
                0,
                false,
                None,
            )
        } else {
            (
                local_presentation.eye,
                local_presentation.angles,
                active.prediction.velocity(),
                i32::from(local.health),
                i32::from(local.armor),
                local.alive,
                active.prediction.inventory().cloned(),
            )
        };
        if let Some(local_player) = players.iter_mut().find(|player| player.is_local) {
            apply_local_player_prediction(local_player, &active.prediction, predicted_angles);
        }
        let chase_target = chase.map(|_| match active.camera {
            SpectatorMode::Chase { target } => target,
            SpectatorMode::FreeFly => 0,
        });
        let chase_target_name = chase_target.map(|slot| {
            players
                .iter()
                .find(|p| p.slot == slot)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| format!("PLAYER {slot}"))
        });
        let chase_team = chase.map(|target| target.team);
        let projectiles = interpolated
            .map(|p| p.projectiles.clone())
            .unwrap_or_else(|| active.world.projectiles.values().cloned().collect());
        let movers = match interpolated {
            Some(p) => p
                .movers
                .iter()
                .copied()
                .filter(|mover| {
                    active.world.movers.contains_key(&mover.entity)
                        && active
                            .world
                            .visibility
                            .get(&u16::try_from(mover.entity).unwrap_or(u16::MAX))
                            != Some(&false)
                })
                .collect(),
            None => visible_mover_poses(&active.world),
        };
        let dynamic_models = active
            .world
            .dynamic_models
            .values()
            .map(|model| DynamicModelView {
                id: model.id,
                origin: model.origin,
                yaw_degrees: model.yaw_degrees,
                models: vec![EntityModelReference {
                    model: model.model_path.clone(),
                    attach_to_tag: None,
                    animated: false,
                }],
                skin: model.skin.clone(),
            })
            .collect();
        let is_spectating = local.team == Team::Spectator;
        let spectator_mode = is_spectating.then_some(active.camera);
        let team_choice = match local.team {
            Team::Alpha => crate::command::TeamChoice::Alpha,
            Team::Beta => crate::command::TeamChoice::Beta,
            Team::Spectator => crate::command::TeamChoice::Spectator,
        };
        let bomb_hud = match (&active.content.gametype, active.world.gametype_hud.as_ref()) {
            (GametypeKind::Bomb, Some(qf_protocol::GametypeHudWire::Bomb(wire))) => Some(BombHud {
                match_state: wire.match_state.clone(),
                round_state: wire.round_state.clone(),
                round: i64::from(wire.round),
                clock_ms: i64::from(wire.clock_ms),
                score: [i64::from(wire.score[0]), i64::from(wire.score[1])],
                team: match local.team {
                    Team::Alpha => 1,
                    Team::Beta => 2,
                    Team::Spectator => 0,
                },
                attacker: wire.attacker,
                alive: local.alive,
                health: i64::from(local.health),
                armor: i64::from(local.armor),
                carrying: wire.carrying,
                bomb: wire.bomb.clone(),
                bomb_origin: wire.bomb_origin,
                site: wire.site.clone(),
                plant_site: wire.plant_site.clone(),
                progress: wire.progress,
                winner: i64::from(wire.winner),
                can_shoot: local.can_shoot,
                ready: local.is_ready,
                carrier_pref: wire.carrier_pref,
                spectating: is_spectating || wire.spectating,
            }),
            _ => None,
        };
        SessionSnapshot {
            gametype: active.content.gametype.clone(),
            match_state: match &active.content.gametype {
                GametypeKind::Bomb => bomb_hud
                    .as_ref()
                    .map(|hud| hud.match_state.clone())
                    .unwrap_or_else(|| "warmup".into()),
                GametypeKind::Freeplay | GametypeKind::Custom(_) => "playing".into(),
            },
            is_ready: local.is_ready,
            can_ready: local.can_ready,
            spectator_mode,
            chase_target,
            chase_target_name,
            chase_team,
            team_counts: counts,
            local_slot,
            local_team: local.team,
            eye,
            sim_view_angles: view_angles,
            usercmd_view_angles,
            view_delta_active,
            velocity,
            presentation_time: interpolated.map(|p| p.presentation_time),
            zoom_time: active.prediction.zoom_time(),
            health,
            armor,
            alive,
            is_walking: active.prediction.is_walking(),
            is_spectating,
            can_shoot: local.can_shoot,
            inventory,
            projectiles,
            movers,
            dynamic_models,
            entity_assets: active.content.entity_assets.clone(),
            players,
            team_alive_counts: alive_counts,
            team_choice,
            bomb_hud,
            loadout: (active.content.gametype == GametypeKind::Bomb)
                .then(|| project_loadout(&active.spec.options_schema, &active.options_values)),
        }
    }

    /// Server spawn generation that owns this active session.
    pub fn spawn_count(&self) -> SpawnCount {
        self.state.spec.spawn_count
    }

    /// Audio and content setup captured after final mount/pure configuration.
    pub fn audio_init_data(&self) -> &AudioInitData {
        &self.state.content.audio
    }
    /// Server-declared generic gametype option schema.
    pub fn options_schema(&self) -> &[qf_protocol::GametypeOptionDef] {
        &self.state.spec.options_schema
    }
    /// Latest server-authoritative generic option values.
    pub fn options_values(&self) -> &BTreeMap<String, String> {
        &self.state.options_values
    }
    /// Latest server information values.
    pub fn server_info(&self) -> &BTreeMap<String, String> {
        &self.state.server_info
    }
    /// Drains the bounded server print queue in arrival order.
    pub fn drain_server_prints(&mut self) -> Vec<(qf_protocol::PrintKind, String)> {
        self.state.prints.drain(..).collect()
    }
    /// Returns protocol transport statistics separately from prediction metrics.
    pub fn net_stats(&self) -> NetStats {
        self.state.core.endpoint.stats()
    }
    /// Returns client correction and baseline-fallback counters.
    pub fn metrics(&self) -> ClientNetMetrics {
        self.state.metrics
    }
    /// Returns the stable slot-sorted network player extensions.
    pub fn network_players(&self) -> Vec<NetPlayerView> {
        let players = self
            .state
            .presentation
            .as_ref()
            .map(|presentation| presentation.players.clone())
            .unwrap_or_else(|| self.state.world.players.values().cloned().collect());
        players
            .iter()
            .filter_map(|p| {
                let pose = p.pose.as_ref()?;
                Some(NetPlayerView {
                    slot: p.slot.as_u8(),
                    is_bot: p.is_bot,
                    is_carrier: p.is_carrier,
                    firing_laser: pose.firing_laser,
                    teleport_seq: p.teleport_seq,
                    held_weapon: pose.held_weapon,
                    weapon_phase: pose.weapon_phase,
                    crouch: pose.crouch,
                    velocity: pose.velocity,
                    health: pose.health,
                    armor: pose.armor,
                    inventory: pose.inventory.as_ref().cloned(),
                })
            })
            .collect()
    }
    /// Returns complete current entity visibility, not only the latest delta.
    pub fn visibility(&self) -> Vec<(usize, bool)> {
        let mut visibility: BTreeMap<usize, bool> = self
            .state
            .content
            .candidate_lump_indices
            .iter()
            .map(|&index| (index, false))
            .collect();
        for (&index, (visible, _, _)) in &self.state.presented_visibility {
            visibility.insert(usize::from(index), *visible);
        }
        visibility.into_iter().collect()
    }
    /// Loaded, server-verified map.
    pub fn loaded_map(&self) -> &LoadedMap {
        self.state.content.map.as_ref()
    }
    /// Shared loaded, server-verified map for renderer-safe session snapshots.
    pub fn loaded_map_arc(&self) -> Arc<LoadedMap> {
        Arc::clone(&self.state.content.map)
    }
    /// Frozen asset manager after final pure filtering and shader loading.
    pub fn assets(&self) -> &Arc<AssetManager> {
        &self.state.content.assets
    }
    /// Traces static BSP and current server-authoritative movers.
    pub fn trace_solid(
        &self,
        start: Vec3,
        mins: Vec3,
        maxs: Vec3,
        end: Vec3,
    ) -> qf_sim::movement::pmove::PmTrace {
        let movers = visible_mover_poses(&self.state.world);
        let bsp_world = BspWorld::new(&self.state.content.map.bsp);
        MoverWorld::new(&bsp_world, self.state.content.map.bsp.as_ref(), &movers).trace(
            start,
            mins,
            maxs,
            end,
            qf_sim::movement::pmove::CONTENTS_SOLID,
        )
    }
    /// Requests a team change from the authoritative server.
    pub fn join_team(&mut self, team: qf_protocol::TeamChoiceWire) -> Result<(), ConnectionError> {
        self.state
            .core
            .endpoint
            .queue_reliable(&C2SReliable::JoinTeam(team))?;
        Ok(())
    }
    /// Toggles replicated server-side ready state.
    pub fn toggle_ready(&mut self) -> Result<(), ConnectionError> {
        self.state
            .core
            .endpoint
            .queue_reliable(&C2SReliable::ToggleReady)?;
        Ok(())
    }
    /// Sets a schema-validated generic gametype option request.
    pub fn set_option(&mut self, command: String, args: String) -> Result<(), ConnectionError> {
        if !self
            .state
            .spec
            .options_schema
            .iter()
            .any(|option| option.command == command)
        {
            return Err(ConnectionError::InvalidServerData(format!(
                "unknown option command {command}"
            )));
        }
        self.state
            .core
            .endpoint
            .queue_reliable(&C2SReliable::SetOption { command, args })?;
        Ok(())
    }
    /// Sends a server game command.
    pub fn send_game_command(&mut self, name: String, args: String) -> Result<(), ConnectionError> {
        self.state
            .core
            .endpoint
            .queue_reliable(&C2SReliable::GameCommand { name, args })?;
        Ok(())
    }
    /// Updates changed client user-info values.
    pub fn update_user_info(
        &mut self,
        changed: Vec<(String, String)>,
    ) -> Result<(), ConnectionError> {
        self.state
            .core
            .endpoint
            .queue_reliable(&C2SReliable::UpdateUserInfo { changed })?;
        Ok(())
    }
    /// Cycles to the next living remote roster entry without sending a wire command.
    pub fn cycle_spectate_target(&mut self) {
        let local = self.state.spec.local_slot.as_u8();
        let eligible: Vec<u8> = self
            .state
            .world
            .players
            .iter()
            .filter_map(|(slot, player)| (*slot != local && player.alive).then_some(*slot))
            .collect();
        if eligible.is_empty() {
            self.state.camera = SpectatorMode::FreeFly;
        } else {
            let current = match self.state.camera {
                SpectatorMode::Chase { target } => Some(target as u8),
                _ => None,
            };
            let next = current
                .and_then(|slot| {
                    eligible
                        .iter()
                        .position(|candidate| *candidate == slot)
                        .map(|index| eligible[(index + 1) % eligible.len()])
                })
                .unwrap_or(eligible[0]);
            self.state.camera = SpectatorMode::Chase {
                target: usize::from(next),
            };
        }
        update_camera_role(&mut self.state);
    }
    /// Toggles between local free-fly and chase presentation without a wire command.
    pub fn toggle_spectate_mode(&mut self) {
        self.state.camera = match self.state.camera {
            SpectatorMode::FreeFly => {
                let target = self
                    .state
                    .world
                    .players
                    .iter()
                    .find(|(slot, player)| {
                        **slot != self.state.spec.local_slot.as_u8() && player.alive
                    })
                    .map(|(slot, _)| usize::from(*slot));
                target.map_or(SpectatorMode::FreeFly, |target| SpectatorMode::Chase {
                    target,
                })
            }
            SpectatorMode::Chase { .. } => SpectatorMode::FreeFly,
        };
        self.state.effects.view_rewritten |= self
            .state
            .prediction
            .set_role_and_report_view_rewrite(role_from_world(
                &self.state.world,
                self.state.camera,
            ));
    }
}
