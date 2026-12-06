use std::fmt;

use bevy_ecs::{prelude::*, query::QueryData};

use super::components::{Alive, Health, Slot};
use super::players::{Armor, SLOT_CAPACITY, SlotIndex, TeamC, Walker};
use crate::combat::{Inventory, Team};
use crate::movement::walk::WalkPlayer;

/// Current simulation state borrowed from one player, not a network or history record.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct PlayerRead<'w> {
    pub slot: u8,
    pub team: Team,
    pub alive: bool,
    pub health: f32,
    pub armor: f32,
    pub movement: &'w WalkPlayer,
    pub inventory: &'w Inventory,
}

/// Failure to resolve an occupied player or to satisfy the requested component contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerReadError {
    OutOfRange { slot: u8 },
    StaleIndex { slot: u8 },
    MissingComponents { slot: u8 },
}

impl fmt::Display for PlayerReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfRange { slot } => {
                write!(f, "player slot {slot} is outside 0..{SLOT_CAPACITY}")
            }
            Self::StaleIndex { slot } => write!(
                f,
                "player index for slot {slot} no longer identifies its occupant"
            ),
            Self::MissingComponents { slot } => {
                write!(f, "player at slot {slot} is missing required components")
            }
        }
    }
}

impl std::error::Error for PlayerReadError {}

#[derive(QueryData)]
pub(super) struct PlayerRow {
    slot: &'static Slot,
    walker: &'static Walker,
    team: &'static TeamC,
    alive: &'static Alive,
    health: &'static Health,
    armor: &'static Armor,
    inventory: &'static Inventory,
}

impl<'w> From<PlayerRowItem<'w, '_>> for PlayerRead<'w> {
    fn from(row: PlayerRowItem<'w, '_>) -> Self {
        Self {
            slot: row.slot.0,
            movement: &row.walker.0,
            team: row.team.0,
            alive: row.alive.0,
            health: row.health.0,
            armor: row.armor.0,
            inventory: row.inventory,
        }
    }
}

pub(super) fn indexed_player(
    world: &World,
    slot: u8,
) -> Result<Option<EntityRef<'_>>, PlayerReadError> {
    if usize::from(slot) >= SLOT_CAPACITY {
        return Err(PlayerReadError::OutOfRange { slot });
    }
    let Some(id) = world
        .get_resource::<SlotIndex>()
        .and_then(|index| index.0.get(usize::from(slot)))
        .copied()
        .flatten()
    else {
        return Ok(None);
    };
    let entity = world
        .get_entity(id)
        .map_err(|_| PlayerReadError::StaleIndex { slot })?;
    match entity.get::<Slot>() {
        Some(actual) if actual.0 == slot => Ok(Some(entity)),
        Some(_) => Err(PlayerReadError::StaleIndex { slot }),
        None => Err(PlayerReadError::MissingComponents { slot }),
    }
}
