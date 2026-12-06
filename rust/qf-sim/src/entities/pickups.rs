use bevy_ecs::prelude::*;

use crate::combat::Inventory;
use crate::combat::pickups::{
    ItemReceiverMut, PickupState, available, item_bounds, player_touch_bounds, respawn_if_due,
};

use super::components::{
    Damageable, EntityVisible, Health, Hitbox, Level, LumpIndex, Outbox, PickupItem, Placement,
    Slot,
};
use super::players::{Armor, PlayerStats};

#[derive(Resource, Default)]
pub(super) struct HasActivePickups(pub bool);

type PickupData = (
    Entity,
    &'static LumpIndex,
    &'static Placement,
    &'static mut PickupItem,
    &'static mut EntityVisible,
);
type PickupQuery<'w, 's> = Query<'w, 's, PickupData, Without<Slot>>;

pub(super) fn respawn_pickups(
    level: Res<Level>,
    mut outbox: ResMut<Outbox>,
    mut scratch: Local<Vec<(usize, Entity)>>,
    mut pickups: PickupQuery,
) {
    if pickups.is_empty() {
        return;
    }
    profiling::scope!("qf-sim::schedule::pickups_respawn");
    let now_ms = u64::try_from(level.time_ms.max(0)).unwrap_or(0);
    scratch.clear();
    for (entity, lump, _, mut pickup, _) in &mut pickups {
        // The previous pass borrowed every non-disabled state mutably, even when
        // it was not due. Preserve those Bevy change ticks without changing data.
        if pickup.state != PickupState::Disabled {
            pickup.set_changed();
        }
        if matches!(pickup.state, PickupState::RespawnAt(at) if at <= now_ms) {
            scratch.push((lump.0, entity));
        }
    }
    scratch.sort_unstable_by_key(|&(lump, entity)| (lump, entity));

    for &(lump, entity) in scratch.iter() {
        let Ok((_, _, placement, mut pickup, mut visible)) = pickups.get_mut(entity) else {
            continue;
        };
        let item = pickup.item;
        if let Some(event) = respawn_if_due(&mut pickup.state, lump, item, now_ms) {
            visible.0 = true;
            outbox.pickups.push((event, placement.origin));
        }
    }
}

#[allow(clippy::type_complexity)]
pub(super) fn touch_pickups(
    level: Res<Level>,
    mut outbox: ResMut<Outbox>,
    mut player_scratch: Local<Vec<(u8, Entity)>>,
    mut pickup_scratch: Local<Vec<(usize, Entity)>>,
    mut players: Query<
        (
            Entity,
            &Slot,
            &Damageable,
            &Hitbox,
            &mut Health,
            &mut Armor,
            &mut Inventory,
        ),
        With<PlayerStats>,
    >,
    mut pickups: PickupQuery,
) {
    if players.is_empty() || pickups.is_empty() {
        return;
    }
    profiling::scope!("qf-sim::schedule::pickups_touch");
    let now_ms = u64::try_from(level.time_ms.max(0)).unwrap_or(0);
    player_scratch.clear();
    for (entity, slot, damageable, _, _, _, _) in &players {
        if damageable.0 {
            player_scratch.push((slot.0, entity));
        }
    }
    player_scratch.sort_unstable_by_key(|&(slot, entity)| (slot, entity));

    pickup_scratch.clear();
    for (entity, lump, _, mut pickup, _) in &mut pickups {
        // Match the former per-player mutable borrow's change tick, while
        // delaying all item-state mutation until after the bounds check.
        if !player_scratch.is_empty() && pickup.state != PickupState::Disabled {
            pickup.set_changed();
        }
        if pickup.state == PickupState::Available {
            pickup_scratch.push((lump.0, entity));
        }
    }
    pickup_scratch.sort_unstable_by_key(|&(lump, entity)| (lump, entity));

    for &(slot, player_entity) in player_scratch.iter() {
        let Ok((_, _, _, hitbox, mut health, mut armor, mut inventory)) =
            players.get_mut(player_entity)
        else {
            continue;
        };
        let player_bounds = player_touch_bounds(hitbox.origin);

        for &(lump, pickup_entity) in pickup_scratch.iter() {
            let Ok((_, _, placement, pickup, _)) = pickups.get(pickup_entity) else {
                continue;
            };
            if pickup.state != PickupState::Available
                || !player_bounds.intersects(&item_bounds(placement.origin))
            {
                continue;
            }
            let Ok((_, _, placement, mut pickup, mut visible)) = pickups.get_mut(pickup_entity)
            else {
                continue;
            };
            let item = pickup.item;
            let Some(available) = available(item, &mut pickup.state) else {
                continue;
            };

            let mut receiver = ItemReceiverMut::new(&mut health.0, &mut armor.0, &mut inventory);
            if let Some(event) =
                available.try_collect(&mut receiver, now_ms, lump, usize::from(slot))
            {
                visible.0 = false;
                outbox.pickups.push((event, placement.origin));
            }
        }
    }
}
