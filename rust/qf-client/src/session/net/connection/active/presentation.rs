//! Snapshot reconciliation, presentation projection, and local shot previews.

use super::*;
pub(in crate::session::net::connection) fn append_presented_visibility(
    output: &mut Vec<(usize, bool)>,
    presented: &BTreeMap<u16, (bool, u32, bool)>,
) {
    output.extend(
        presented
            .iter()
            .map(|(index, (visible, _, _))| (usize::from(*index), *visible)),
    );
}

pub(in crate::session::net::connection) fn initial_presented_visibility(
    world: &AuthoritativeWorldState,
    candidate_lump_indices: &[usize],
) -> BTreeMap<u16, (bool, u32, bool)> {
    let mut presented: BTreeMap<_, _> = candidate_lump_indices
        .iter()
        .filter_map(|&index| u16::try_from(index).ok())
        .map(|index| (index, (false, world.server_tick, true)))
        .collect();
    for (&index, &visible) in &world.visibility {
        presented.insert(index, (visible, world.server_tick, true));
    }
    presented
}
pub(in crate::session::net::connection) fn reconcile_presented_visibility(
    output: &mut Vec<(usize, bool)>,
    presented: &mut BTreeMap<u16, (bool, u32, bool)>,
    authoritative: &BTreeMap<u16, bool>,
    server_tick: u32,
    emit_changes: bool,
) {
    for (&index, &visible) in authoritative {
        match presented.get(&index).copied() {
            Some((_, tick, _)) if qf_protocol::sequence_is_newer(tick, server_tick) => {}
            Some((previous, _, _)) => {
                if emit_changes && previous != visible {
                    output.push((usize::from(index), visible));
                }
                presented.insert(index, (visible, server_tick, true));
            }
            None => {
                if emit_changes && visible {
                    output.push((usize::from(index), true));
                }
                presented.insert(index, (visible, server_tick, true));
            }
        }
    }
}

pub(in crate::session::net::connection) fn project_loadout(
    schema: &[qf_protocol::GametypeOptionDef],
    values: &BTreeMap<String, String>,
) -> crate::session::Loadout {
    let mut loadout = crate::session::Loadout::default();
    for option in schema {
        let value = values
            .get(&option.id)
            .or_else(|| values.get(&option.command));
        let Some(value) = value else {
            continue;
        };
        match option.command.as_str() {
            "primary" => {
                let mut selected = value.split_ascii_whitespace();
                let (Some(first), Some(second), None) =
                    (selected.next(), selected.next(), selected.next())
                else {
                    continue;
                };
                if let Some(pair) = crate::session::Loadout::PRIMARY_PAIRS.iter().find(|pair| {
                    (pair[0] == first && pair[1] == second)
                        || (pair[0] == second && pair[1] == first)
                }) {
                    loadout.primary = if pair[0] == first {
                        *pair
                    } else {
                        [pair[1], pair[0]]
                    };
                }
            }
            "secondary" if crate::session::Loadout::is_valid_secondary(value) => {
                loadout.secondary = crate::session::Loadout::SECONDARIES
                    .iter()
                    .copied()
                    .find(|weapon| *weapon == value)
                    .unwrap_or(loadout.secondary);
            }
            "carrier" | "carrier_pref" => {
                if matches!(value.as_str(), "on" | "1" | "true" | "yes") {
                    loadout.carrier_pref = true;
                } else if matches!(value.as_str(), "off" | "0" | "false" | "no") {
                    loadout.carrier_pref = false;
                }
            }
            _ => {}
        }
    }
    loadout
}
pub(in crate::session::net::connection) fn process_active_snapshots(
    active: &mut Active,
    now: MonoTime,
) -> Result<bool, ConnectionError> {
    let mut discontinuity = false;
    while let Some(ReceivedSnapshot {
        packet,
        transfer_id,
    }) = active.core.snapshots.pop_front()
    {
        if packet.spawn_count != active.spec.spawn_count {
            return Err(ConnectionError::GenerationChanged {
                expected: active.spec.spawn_count,
                received: packet.spawn_count,
            });
        }
        match active.history.apply(&packet) {
            world::ApplySnapshot::Stale => {
                if transfer_id.is_some() {
                    active.core.full_snapshot_retry_pending = true;
                    retry_full_snapshot_request(&mut active.core)?;
                }
            }
            world::ApplySnapshot::NeedFullSnapshot => {
                if !active.core.full_snapshot_requested && !active.core.full_snapshot_retry_pending
                {
                    active.core.full_snapshot_retry_pending = true;
                    active.metrics.baseline_fallback_count =
                        active.metrics.baseline_fallback_count.saturating_add(1);
                }
                retry_full_snapshot_request(&mut active.core)?;
            }
            world::ApplySnapshot::Applied(world) => {
                if let Some(transfer_id) = transfer_id {
                    active.history.pin_applied(packet.server_tick);
                    active.core.acknowledge_transfer(transfer_id, &packet)?;
                }
                if world.local_player.team != Team::Spectator {
                    active.camera = SpectatorMode::FreeFly;
                }
                reconcile_presented_visibility(
                    &mut active.effects.events.visibility,
                    &mut active.presented_visibility,
                    &world.visibility,
                    world.server_tick,
                    !active.initial_visibility_pending,
                );
                active.core.tick = world.server_tick;
                active.core.full_snapshot_requested = false;
                active.core.full_snapshot_retry_pending = false;
                let mover_poses = visible_mover_poses(&world);
                let map = Arc::clone(&active.content.map);
                let bsp_world = BspWorld::new(&map.bsp);
                let collision = MoverWorld::new(&bsp_world, map.bsp.as_ref(), &mover_poses);
                let role = role_from_world(&world, active.camera);
                let role_changed = active.prediction.role() != role;
                let authoritative_discontinuity = world.local_player.teleport_seq
                    != active.world.local_player.teleport_seq
                    || world.local_player.alive != active.world.local_player.alive
                    || world.local_player.team != active.world.local_player.team;
                if world.local_player.alive != active.world.local_player.alive
                    || world.local_player.team != active.world.local_player.team
                {
                    active.input_reset_pending = true;
                }

                if role_changed {
                    active.shot_echo_credits.clear();
                }
                let previous_state = active.prediction.walk_state();
                let previous_teleport_seq = active.prediction.teleport_seq();
                let was_walking = active.prediction.is_walking();
                let reconcile = active.prediction.reconcile(
                    &collision,
                    &world.local_player,
                    world.acked_cmd_seq,
                    role,
                )?;
                invalidate_stale_shot_preview(active);
                if reconcile.error_dist > 0.001 {
                    active.metrics.correction_count =
                        active.metrics.correction_count.saturating_add(1);
                    active.metrics.max_error_dist =
                        active.metrics.max_error_dist.max(reconcile.error_dist);
                }
                active.effects.view_rewritten |= reconcile.view_rewritten;
                if reconcile.error_dist > 0.001
                    || reconcile.view_rewritten
                    || authoritative_discontinuity
                {
                    reset_local_presentation(active);
                }
                let current_state = active.prediction.walk_state();
                let current_teleport_seq = active.prediction.teleport_seq();
                let snapshot_discontinuity = reconcile_breaks_recording(
                    previous_state,
                    current_state,
                    previous_teleport_seq,
                    current_teleport_seq,
                    reconcile,
                    was_walking,
                    active.prediction.is_walking(),
                );
                discontinuity |= snapshot_discontinuity;
                active.recording_discontinuity_pending |= snapshot_discontinuity;
                active.interp.push(now, &world);
                append_snapshot_animation_events(
                    &mut active.effects,
                    &active.world,
                    &world,
                    usize::from(active.spec.local_slot.as_u8()),
                );
                active.world = world;
            }
        }
    }
    retry_full_snapshot_request(&mut active.core)?;
    active.presentation = active.interp.sample(now);
    Ok(discontinuity)
}

pub(in crate::session::net::connection) fn reconcile_breaks_recording(
    previous_state: Option<PmoveState>,
    current_state: Option<PmoveState>,
    previous_teleport_seq: u8,
    current_teleport_seq: u8,
    reconcile: crate::session::predict::ReconcileResult,
    was_walking: bool,
    is_walking: bool,
) -> bool {
    reconcile.error_dist > 0.0
        || reconcile.view_rewritten
        || previous_teleport_seq != current_teleport_seq
        || previous_state != current_state
        || (was_walking && !is_walking)
}

pub(in crate::session::net::connection) fn flush_generation_recording(
    recorder: &mut MovementRecorder,
    error: &ConnectionError,
) {
    if matches!(error, ConnectionError::GenerationChanged { .. }) && recorder.is_recording() {
        let event = recorder.stop_recording();
        tracing::info!(?event, "recording flushed after server generation changed");
    }
}
pub(in crate::session::net::connection) fn bounded_accumulator(
    accumulator: Duration,
    elapsed: Duration,
) -> Duration {
    let tick_nanos = FIXED_TICK.as_nanos();
    let remainder = Duration::from_nanos((accumulator.as_nanos() % tick_nanos) as u64);
    remainder.saturating_add(elapsed.min(MAX_CATCH_UP))
}

pub(in crate::session::net::connection) fn visible_mover_poses(
    world: &AuthoritativeWorldState,
) -> Vec<MoverPose> {
    world
        .movers
        .iter()
        .filter(|(entity, _)| {
            world.movers.contains_key(*entity)
                && world
                    .visibility
                    .get(&u16::try_from(**entity).unwrap_or(u16::MAX))
                    != Some(&false)
        })
        .map(|(_, mover)| *mover)
        .collect()
}

pub(in crate::session::net::connection) fn apply_local_player_prediction(
    player: &mut SessionPlayer,
    prediction: &ClientPrediction,
    predicted_angles: [f32; 3],
) {
    player.origin = prediction.origin();
    player.yaw = predicted_angles[1];
    player.pitch = predicted_angles[0];
}

pub(in crate::session::net::connection) fn append_snapshot_animation_events(
    output: &mut SessionStepOutput,
    previous: &AuthoritativeWorldState,
    current: &AuthoritativeWorldState,
    local_slot: usize,
) {
    for (&slot, new_entry) in &current.players {
        let actor = usize::from(slot);
        if actor == local_slot {
            continue;
        }
        let Some(new_pose) = new_entry.pose.as_ref() else {
            continue;
        };
        let Some(old_entry) = previous.players.get(&slot) else {
            continue;
        };
        if old_entry.teleport_seq != new_entry.teleport_seq {
            output.events.animation_events.push(
                crate::player_animation_inputs::TimedAnimationEvent {
                    actor,
                    server_tick: current.server_tick,
                    kind: crate::player_animation_inputs::PlayerAnimationEventKind::Teleport {
                        sequence: new_entry.teleport_seq,
                    },
                },
            );
            continue;
        }
        let Some(old_pose) = old_entry.pose.as_ref() else {
            continue;
        };
        let entering_switch_down = matches!(
            new_pose.weapon_phase,
            Some(qf_sim::combat::WeaponState::SwitchingDown)
        ) && !matches!(
            old_pose.weapon_phase,
            Some(qf_sim::combat::WeaponState::SwitchingDown)
        );
        let entering_switch_up = matches!(
            new_pose.weapon_phase,
            Some(qf_sim::combat::WeaponState::SwitchingUp)
        ) && !matches!(
            old_pose.weapon_phase,
            Some(qf_sim::combat::WeaponState::SwitchingUp)
        );
        if old_pose.held_weapon != new_pose.held_weapon
            || entering_switch_down
            || entering_switch_up
        {
            output.events.animation_events.push(
                crate::player_animation_inputs::TimedAnimationEvent {
                    actor,
                    server_tick: current.server_tick,
                    kind: crate::player_animation_inputs::PlayerAnimationEventKind::WeaponSwitch {
                        previous: old_pose.held_weapon,
                        held: new_pose.held_weapon,
                        phase: new_pose.weapon_phase,
                    },
                },
            );
        }
    }
}

pub(in crate::session::net::connection) fn update_camera_role(active: &mut Active) {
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
}

pub(in crate::session::net::connection) fn project_roster(
    active: &Active,
) -> Vec<SessionRosterEntry> {
    let mut roster: Vec<_> = active
        .world
        .players
        .values()
        .map(|player| {
            let slot = usize::from(player.slot.as_u8());
            SessionRosterEntry {
                slot,
                name: player
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("PLAYER {slot}")),
                team: player.team,
                alive: player.alive,
                ready: player.ready,
                is_bot: player.is_bot,
                is_carrier: player.is_carrier,
                is_local: slot == usize::from(active.spec.local_slot.as_u8()),
            }
        })
        .collect();
    let local = &active.world.local_player;
    let local_slot = usize::from(active.spec.local_slot.as_u8());
    if !roster.iter().any(|entry| entry.is_local) {
        roster.push(SessionRosterEntry {
            slot: local_slot,
            name: active.core.config.name.clone(),
            team: local.team,
            alive: local.alive,
            ready: local.is_ready,
            is_bot: false,
            is_carrier: false,
            is_local: true,
        });
    }
    roster.sort_by_key(|entry| entry.slot);
    roster
}

pub(in crate::session::net::connection) fn presentation_pose(
    prediction: &ClientPrediction,
) -> PresentationPose {
    let (eye, angles) = prediction.view();
    PresentationPose { eye, angles }
}

pub(in crate::session::net::connection) fn reset_local_presentation(active: &mut Active) {
    let pose = presentation_pose(&active.prediction);
    active.local_presentation_from = Some(pose);
    active.local_presentation_to = Some(pose);
}

pub(in crate::session::net::connection) fn interpolated_local_presentation(
    active: &Active,
) -> PresentationPose {
    let from = active
        .local_presentation_from
        .unwrap_or_else(|| presentation_pose(&active.prediction));
    let to = active.local_presentation_to.unwrap_or(from);
    let alpha = (active.accumulator.as_nanos() as f64 / FIXED_TICK.as_nanos() as f64)
        .clamp(0.0, 1.0) as f32;
    let from_eye = Vec3::from_array(from.eye);
    let to_eye = Vec3::from_array(to.eye);
    let angles = std::array::from_fn(|index| {
        interpolate_client_angle(from.angles[index], to.angles[index], alpha)
    });
    PresentationPose {
        eye: (from_eye + (to_eye - from_eye) * alpha).to_array(),
        angles,
    }
}

pub(in crate::session::net::connection) fn interpolate_client_angle(
    from: f32,
    to: f32,
    alpha: f32,
) -> f32 {
    let delta = (to - from + 180.0).rem_euclid(360.0) - 180.0;
    from + delta * alpha
}

pub(in crate::session::net::connection) fn cancel_pending_shot_preview(active: &mut Active) {
    if active.pending_shot_preview.take().is_some() {
        active
            .shot_echo_credits
            .retain(|credit| !credit.speculative);
    }
}

pub(in crate::session::net::connection) fn pending_shot_preview_is_valid(active: &Active) -> bool {
    let Some(preview) = active.pending_shot_preview else {
        return true;
    };
    if active.input_reset_pending
        || preview.command_seq != active.next_cmd_seq
        || preview.teleport_seq != active.prediction.teleport_seq()
        || !matches!(
            active.prediction.role(),
            RoleState::Playing {
                alive: true,
                can_shoot: true
            }
        )
    {
        return false;
    }
    let Some(mut inventory) = active.prediction.inventory().cloned() else {
        return false;
    };
    let mut input = preview.input;
    advance_shooter_weapon(&mut inventory, &mut input, FIXED_TICK.as_millis() as u32)
        == Some(preview.weapon)
}

pub(in crate::session::net::connection) fn invalidate_stale_shot_preview(active: &mut Active) {
    if active.pending_shot_preview.is_some() && !pending_shot_preview_is_valid(active) {
        cancel_pending_shot_preview(active);
    }
}

pub(in crate::session::net::connection) fn add_shot_echo_credit(
    active: &mut Active,
    weapon: WeaponId,
    kind: ShotEchoKind,
    origin: Vec3,
    now: MonoTime,
    speculative: bool,
) {
    if active.shot_echo_credits.len() == MAX_SHOT_ECHO_CREDITS {
        active.shot_echo_credits.pop_front();
    }
    active.shot_echo_credits.push_back(ShotEchoCredit {
        weapon,
        kind,
        origin,
        server_tick: active.world.server_tick,
        emitted_at: now,
        speculative,
    });
}

pub(in crate::session::net::connection) fn append_local_shot_events(
    active: &mut Active,
    weapon: WeaponId,
    now: MonoTime,
    speculative: bool,
    angles: [f32; 3],
    output: &mut Vec<WeaponEvent>,
) {
    let view_height = active
        .prediction
        .pmove_state()
        .map_or(30.0, |state| state.view_height);
    let origin = qf_sim::combat::firing::muzzle(active.prediction.origin(), view_height);
    let direction = ViewAngles::from_array(angles).forward();
    let player = usize::from(active.spec.local_slot.as_u8());
    output.push(WeaponEvent::Fired {
        player,
        weapon,
        origin,
        direction,
    });
    add_shot_echo_credit(
        active,
        weapon,
        ShotEchoKind::Fired,
        origin,
        now,
        speculative,
    );

    if matches!(
        weapon,
        WeaponId::Electrobolt | WeaponId::Instagun | WeaponId::Machinegun
    ) {
        // Machinegun spread and player impacts remain server-only; this is a visual world trace.
        let end = origin + direction * weapon.def().ray_range;
        let movers = visible_mover_poses(&active.world);
        let map = Arc::clone(&active.content.map);
        let bsp = BspWorld::new(&map.bsp);
        let trace = MoverWorld::new(&bsp, map.bsp.as_ref(), &movers).trace(
            origin,
            Vec3::ZERO,
            Vec3::ZERO,
            end,
            qf_sim::movement::pmove::CONTENTS_SOLID,
        );
        output.push(WeaponEvent::Tracer {
            player,
            weapon,
            from: origin,
            to: trace.end_position,
        });
        add_shot_echo_credit(
            active,
            weapon,
            ShotEchoKind::Tracer,
            origin,
            now,
            speculative,
        );
    }
}

pub(in crate::session::net::connection) fn preview_local_shot(
    active: &mut Active,
    input: PlayerInput,
    view_angles: ViewAngles,
    now: MonoTime,
    output: &mut Vec<WeaponEvent>,
) {
    if let Some(pending) = active.pending_shot_preview
        && pending.input == input
        && pending_shot_preview_is_valid(active)
    {
        return;
    }
    if active.pending_shot_preview.is_some() {
        cancel_pending_shot_preview(active);
    }
    if !matches!(
        active.prediction.role(),
        RoleState::Playing {
            alive: true,
            can_shoot: true
        }
    ) {
        cancel_pending_shot_preview(active);
        return;
    }
    let Some(mut inventory) = active.prediction.inventory().cloned() else {
        cancel_pending_shot_preview(active);
        return;
    };
    let mut preview_input = input;
    if let Some(weapon) = advance_shooter_weapon(
        &mut inventory,
        &mut preview_input,
        FIXED_TICK.as_millis() as u32,
    ) {
        active.pending_shot_preview = Some(PendingShotPreview {
            weapon,
            input,
            command_seq: active.next_cmd_seq,
            teleport_seq: active.prediction.teleport_seq(),
        });
        append_local_shot_events(active, weapon, now, true, view_angles.to_array(), output);
    }
}

pub(in crate::session::net::connection) fn retain_action_edge_intent(
    active: &mut Active,
    intent: ActionEdgeIntent,
) {
    if active.action_edge_intents.len() == MAX_ACTION_EDGE_INTENTS {
        if let Some(last) = active.action_edge_intents.back_mut() {
            last.sequence = intent.sequence;
            last.jump |= intent.jump;
            last.special |= intent.special;
            return;
        }
        active.action_edge_intents.pop_front();
    }
    active.action_edge_intents.push_back(intent);
}

pub(in crate::session::net::connection) fn action_edge_handoff_complete(
    active: &mut Active,
) -> (bool, bool) {
    let Some(handed_off) = active.core.last_handed_off_cmd_seq else {
        return (false, false);
    };
    let mut accepted = (false, false);
    while active.action_edge_intents.front().is_some_and(|intent| {
        intent.sequence == handed_off || sequence_is_newer(handed_off, intent.sequence)
    }) {
        if let Some(intent) = active.action_edge_intents.pop_front() {
            accepted.0 |= intent.jump;
            accepted.1 |= intent.special;
        }
    }
    accepted
}

pub(in crate::session::net::connection) fn echo_tick_matches(
    credit_tick: u32,
    event_tick: u32,
) -> bool {
    let delta = event_tick.wrapping_sub(credit_tick);
    let distance = if delta < 0x8000_0000 {
        delta
    } else {
        0_u32.wrapping_sub(delta)
    };
    distance <= SHOT_ECHO_TICK_WINDOW
}

pub(in crate::session::net::connection) fn consume_local_shot_echo(
    credits: &mut VecDeque<ShotEchoCredit>,
    event: &WeaponEvent,
    local_slot: usize,
    server_tick: u32,
    now: MonoTime,
) -> bool {
    credits.retain(|credit| now.saturating_sub(credit.emitted_at) <= SHOT_ECHO_LIFETIME);
    let (player, weapon, kind, origin) = match event {
        WeaponEvent::Fired {
            player,
            weapon,
            origin,
            ..
        } => (*player, *weapon, ShotEchoKind::Fired, *origin),
        WeaponEvent::Tracer {
            player,
            weapon,
            from,
            ..
        } => (*player, *weapon, ShotEchoKind::Tracer, *from),
        _ => return false,
    };
    if player != local_slot {
        return false;
    }
    let matches_shot = |credit: &ShotEchoCredit| {
        credit.weapon == weapon
            && credit.kind == kind
            && echo_tick_matches(credit.server_tick, server_tick)
    };
    if let Some(index) = credits.iter().position(|credit| {
        matches_shot(credit) && credit.origin.distance(origin) <= SHOT_ECHO_ORIGIN_TOLERANCE
    }) {
        credits.remove(index);
        return true;
    }
    let Some(index) = credits.iter().position(matches_shot) else {
        return false;
    };
    credits.remove(index);
    false
}
