use bevy_ecs::prelude::*;

use crate::movement::pmove::{PMFEAT_DASH, PMFEAT_JUMP, PMFEAT_WALLJUMP, PmoveStats};

use super::{MovementLock, UnlockedStats, Walker, roster_entity};

/// A reversible walking restriction compatible with the current input-lock wire bit.
///
/// Jump, dash and wall-jump are disabled together; positive up and special input
/// must also be masked by the caller. The speed is assigned, not clamped against
/// the player's previous speed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MovementRestriction {
    max_speed: i32,
}

impl MovementRestriction {
    /// The restriction used by the legacy boolean match API and for dead players.
    pub const LEGACY: Self = Self { max_speed: 100 };
    /// Largest accepted speed, in world units per second.
    pub const MAX_SPEED: i32 = 2000;

    /// Creates a restriction with a speed in `0..=2000`.
    pub fn new(max_speed: i32) -> Option<Self> {
        (0..=Self::MAX_SPEED)
            .contains(&max_speed)
            .then_some(Self { max_speed })
    }

    /// Returns the selected maximum walking speed.
    pub fn max_speed(self) -> i32 {
        self.max_speed
    }
}

#[derive(Component, Clone, Copy, Debug)]
#[component(storage = "SparseSet")]
pub(in crate::entities) struct RestrictedMovement {
    pub(in crate::entities) saved: PmoveStats,
    pub(in crate::entities) restriction: MovementRestriction,
}

fn restrict(stats: &mut PmoveStats, restriction: MovementRestriction) {
    stats.features &= !(PMFEAT_JUMP | PMFEAT_DASH | PMFEAT_WALLJUMP);
    stats.max_speed = restriction.max_speed;
    stats.dash_speed = 0;
}

pub(super) fn reapply_after_spawn(world: &mut World, entity: Entity) {
    let Some(restriction) = world.get::<RestrictedMovement>(entity).copied() else {
        return;
    };
    let hard_locked = world
        .get_resource::<MovementLock>()
        .is_some_and(|lock| lock.0);
    if hard_locked {
        if let Some(mut stats) = world.get_mut::<UnlockedStats>(entity)
            && let Some(mut effective) = stats.0
        {
            restrict(&mut effective, restriction.restriction);
            if stats.0 != Some(effective) {
                stats.0 = Some(effective);
            }
        }
    } else if let Some(mut walker) = world.get_mut::<Walker>(entity) {
        let mut effective = walker.0.state.stats;
        restrict(&mut effective, restriction.restriction);
        if walker.0.state.stats != effective {
            walker.0.state.stats = effective;
        }
    }
}

/// Applies the match restriction below the separate simulation hard lock.
pub(in crate::entities) fn set_restriction(
    world: &mut World,
    slot: u8,
    restriction: Option<MovementRestriction>,
) {
    let Some(entity) = roster_entity(world, usize::from(slot)) else {
        return;
    };
    let Some(walker) = world.get::<Walker>(entity) else {
        return;
    };
    let live_stats = walker.0.state.stats;
    let hard_locked = world
        .get_resource::<MovementLock>()
        .is_some_and(|lock| lock.0);
    let effective_stats = if hard_locked {
        world
            .get::<UnlockedStats>(entity)
            .and_then(|stats| stats.0)
            .unwrap_or(live_stats)
    } else {
        live_stats
    };
    let previous = world.get::<RestrictedMovement>(entity).copied();
    let next = match (previous, restriction) {
        (None, None) => return,
        (Some(previous), Some(restriction)) if previous.restriction == restriction => return,
        (previous, Some(restriction)) => {
            let mut stats = effective_stats;
            restrict(&mut stats, restriction);
            world.entity_mut(entity).insert(RestrictedMovement {
                saved: previous.map_or(effective_stats, |previous| previous.saved),
                restriction,
            });
            stats
        }
        (Some(previous), None) => {
            let mut stats = previous.saved;
            stats.knockback = live_stats.knockback;
            stats.stun = live_stats.stun;
            world.entity_mut(entity).remove::<RestrictedMovement>();
            stats
        }
    };
    if hard_locked {
        if world.get::<UnlockedStats>(entity).and_then(|stats| stats.0) != Some(next) {
            world.entity_mut(entity).insert(UnlockedStats(Some(next)));
        }
    } else if let Some(mut walker) = world.get_mut::<Walker>(entity) {
        walker.0.state.stats = next;
    }
}
