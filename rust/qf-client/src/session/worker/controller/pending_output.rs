//! Bounded coalescing of presentation output while the window thread is paused.

use super::*;
#[derive(Default)]
pub(super) struct PendingOutput {
    pub(super) output: SessionStepOutput,
    pub(super) event_count: usize,
}

impl PendingOutput {
    pub(super) fn append(&mut self, mut next: SessionStepOutput) -> Result<(), ()> {
        let critical_count = non_coalescible_event_count(&self.output)
            .saturating_add(non_coalescible_event_count(&next));
        if critical_count > MAX_PENDING_PRESENTATION_EVENTS {
            return Err(());
        }
        self.output.events.ticks = self.output.events.ticks.saturating_add(next.events.ticks);
        self.output
            .events
            .triggers
            .append(&mut next.events.triggers);
        self.output.events.weapons.append(&mut next.events.weapons);
        self.output
            .events
            .movement
            .append(&mut next.events.movement);
        self.output
            .events
            .attributed_movement
            .append(&mut next.events.attributed_movement);
        self.output
            .events
            .animation_events
            .append(&mut next.events.animation_events);
        self.output
            .events
            .visibility
            .append(&mut next.events.visibility);
        self.output
            .events
            .pickup_events
            .append(&mut next.events.pickup_events);
        self.output
            .events
            .pickup_sounds
            .append(&mut next.events.pickup_sounds);
        self.output.events.sounds.append(&mut next.events.sounds);
        self.output.recorder_event = next.recorder_event.or(self.output.recorder_event.take());
        self.output.view_rewritten |= next.view_rewritten;
        self.output.explosions.append(&mut next.explosions);
        self.output.kills.append(&mut next.kills);
        self.output
            .combat_feedback
            .append(&mut next.combat_feedback);
        self.output.roster = next.roster;
        self.output.committed_action_edges.0 |= next.committed_action_edges.0;
        self.output.committed_action_edges.1 |= next.committed_action_edges.1;
        self.output.input_reset |= next.input_reset;
        self.output.announcements.append(&mut next.announcements);
        trim_pending_output(&mut self.output);
        self.event_count = output_event_count(&self.output);
        Ok(())
    }

    pub(super) fn take(&mut self) -> SessionStepOutput {
        self.event_count = 0;
        std::mem::take(&mut self.output)
    }
}

pub(super) fn take_committed_action_edges(output: &mut SessionStepOutput) -> (bool, bool) {
    std::mem::take(&mut output.committed_action_edges)
}
pub(super) fn output_event_count(output: &SessionStepOutput) -> usize {
    output.events.triggers.len()
        + output.events.weapons.len()
        + output.events.movement.len()
        + output.events.attributed_movement.len()
        + output.events.animation_events.len()
        + output.events.visibility.len()
        + output.events.pickup_events.len()
        + output.events.pickup_sounds.len()
        + output.events.sounds.len()
        + output.explosions.len()
        + output.kills.len()
        + output.combat_feedback.len()
        + output.announcements.len()
}

pub(super) fn is_cosmetic_weapon_echo(event: &qf_sim::combat::WeaponEvent) -> bool {
    matches!(
        event,
        qf_sim::combat::WeaponEvent::Fired { .. } | qf_sim::combat::WeaponEvent::Tracer { .. }
    )
}

pub(super) fn non_coalescible_event_count(output: &SessionStepOutput) -> usize {
    output_event_count(output)
        .saturating_sub(output.events.movement.len())
        .saturating_sub(output.events.attributed_movement.len())
        .saturating_sub(output.events.animation_events.len())
        .saturating_sub(
            output
                .events
                .weapons
                .iter()
                .filter(|event| is_cosmetic_weapon_echo(event))
                .count(),
        )
}

fn trim_oldest<T>(events: &mut Vec<T>, maximum: usize) {
    if events.len() > maximum {
        events.drain(..events.len() - maximum);
    }
}

pub(super) fn trim_oldest_weapon_echoes(output: &mut SessionStepOutput, maximum: usize) {
    let mut echoes_to_drop = output
        .events
        .weapons
        .iter()
        .filter(|event| is_cosmetic_weapon_echo(event))
        .count()
        .saturating_sub(maximum);
    if echoes_to_drop > 0 {
        output.events.weapons.retain(|event| {
            if echoes_to_drop > 0 && is_cosmetic_weapon_echo(event) {
                echoes_to_drop -= 1;
                false
            } else {
                true
            }
        });
    }
}

pub(super) fn trim_pending_output(output: &mut SessionStepOutput) {
    trim_oldest(&mut output.events.movement, MAX_PENDING_MOVEMENT_EVENTS);
    trim_oldest(
        &mut output.events.attributed_movement,
        MAX_PENDING_MOVEMENT_EVENTS,
    );
    trim_oldest(
        &mut output.events.animation_events,
        MAX_PENDING_MOVEMENT_EVENTS,
    );
    trim_oldest_weapon_echoes(output, MAX_PENDING_COSMETIC_WEAPON_ECHOES);

    let excess = output_event_count(output).saturating_sub(MAX_PENDING_PRESENTATION_EVENTS);
    if excess > 0 {
        let echo_count = output
            .events
            .weapons
            .iter()
            .filter(|event| is_cosmetic_weapon_echo(event))
            .count();
        trim_oldest_weapon_echoes(output, echo_count.saturating_sub(excess));
    }

    let excess = output_event_count(output).saturating_sub(MAX_PENDING_PRESENTATION_EVENTS);
    if excess > 0 {
        let drop_movement = excess.min(output.events.movement.len());
        let keep_movement = output.events.movement.len() - drop_movement;
        trim_oldest(&mut output.events.movement, keep_movement);

        let remaining = excess - drop_movement;
        if remaining > 0 {
            let drop_attributed = remaining.min(output.events.attributed_movement.len());
            let keep_attributed = output.events.attributed_movement.len() - drop_attributed;
            trim_oldest(&mut output.events.attributed_movement, keep_attributed);
            let remaining = remaining - drop_attributed;
            if remaining > 0 {
                let drop_animation = remaining.min(output.events.animation_events.len());
                let keep_animation = output.events.animation_events.len() - drop_animation;
                trim_oldest(&mut output.events.animation_events, keep_animation);
            }
        }
    }
}
