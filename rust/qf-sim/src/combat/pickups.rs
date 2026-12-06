//! Item pickups placed in the world: touch, apply to the player, respawn.
//!
//! Pure state advanced by the caller with a level time in milliseconds, so it
//! stays deterministic at the fixed tick and can be turned into ECS components
//! (`Pickup`, `PickupState`) without changing the rules, which live in
//! [`apply_item`].
//!
//! Known differences from the legacy game: items are not dropped to the floor,
//! mega health respawns on a fixed timer instead of waiting for the owner's health
//! to decay, and dropped items, ammo packs and `_weak` ammo are not supported.

use std::collections::BTreeMap;

use qf_math::{Bounds, Vec3};

use qf_content::bsp::entities::Entity;

use super::inventory::Inventory;
use super::items::{ARMOR_GA_MAX, ARMOR_YA_MAX, ItemDef, ItemId, ItemKind, item_by_classname};
use super::player::{Player, START_HEALTH};

/// World-space item touch bounds minimum relative to the item's origin.
pub const ITEM_MINS: Vec3 = Vec3::new(-15.0, -15.0, -15.0);
/// World-space item touch bounds maximum relative to the item's origin.
pub const ITEM_MAXS: Vec3 = Vec3::new(15.0, 15.0, 31.0);
const PLAYER_MINS: Vec3 = Vec3::new(-16.0, -16.0, -24.0);
const PLAYER_MAXS: Vec3 = Vec3::new(16.0, 16.0, 40.0);
const MAX_HEALTH_IGNORING_LIMIT: f32 = 200.0;

/// Builds an item touch box at `origin` using [`ITEM_MINS`] and [`ITEM_MAXS`].
pub fn item_bounds(origin: Vec3) -> Bounds {
    Bounds::at(origin, ITEM_MINS, ITEM_MAXS)
}

/// Builds the player touch box used by [`Pickups::touch`] at `origin`.
pub fn player_touch_bounds(origin: Vec3) -> Bounds {
    Bounds::at(origin, PLAYER_MINS, PLAYER_MAXS)
}

/// Runtime availability state for a world item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickupState {
    /// The item is available for a live player to collect.
    Available,
    /// The item is waiting until the absolute millisecond timestamp it stores.
    RespawnAt(
        /// Absolute simulation time in milliseconds at which it becomes available.
        u64,
    ),
    /// The item is marked disabled and is left unchanged by standalone update/touch methods.
    Disabled,
}

/// A world item and its identity, origin, source entity, and runtime state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pickup {
    /// Item definition and quantity category.
    pub item: ItemId,
    /// World-space item origin in game units.
    pub origin: Vec3,
    /// Position of the entity in the source map entity lump.
    pub entity: usize,
    /// Current availability or respawn state.
    pub state: PickupState,
}

/// State change emitted after a successful pickup or respawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickupEvent {
    /// A live player successfully gained an item.
    PickedUp {
        /// Standalone [`Pickups`] uses a slice index; ECS callers use a map lump index.
        pickup: usize,
        /// Item that was collected.
        item: ItemId,
        /// Entity-slot index of the player who collected it.
        player: usize,
    },
    /// A pickup timer reached or passed its respawn timestamp.
    Respawned {
        /// Standalone [`Pickups`] uses a slice index; ECS callers use a map lump index.
        pickup: usize,
        /// Item that became available again.
        item: ItemId,
    },
}

pub(crate) struct ItemReceiverMut<'a> {
    health: &'a mut f32,
    armor: &'a mut f32,
    inventory: &'a mut Inventory,
}

impl<'a> ItemReceiverMut<'a> {
    pub(crate) fn new(
        health: &'a mut f32,
        armor: &'a mut f32,
        inventory: &'a mut Inventory,
    ) -> Self {
        Self {
            health,
            armor,
            inventory,
        }
    }
}

pub(crate) struct AvailablePickup<'a> {
    item: ItemId,
    state: &'a mut PickupState,
}

pub(crate) fn available(item: ItemId, state: &mut PickupState) -> Option<AvailablePickup<'_>> {
    if *state != PickupState::Available {
        return None;
    }
    Some(AvailablePickup { item, state })
}

impl AvailablePickup<'_> {
    pub(crate) fn try_collect(
        self,
        into: &mut ItemReceiverMut<'_>,
        now_ms: u64,
        pickup_key: usize,
        player_slot: usize,
    ) -> Option<PickupEvent> {
        let def = self.item.def();
        if !into.apply(def) {
            return None;
        }
        *self.state = PickupState::RespawnAt(now_ms + u64::from(def.respawn_ms));
        Some(PickupEvent::PickedUp {
            pickup: pickup_key,
            item: self.item,
            player: player_slot,
        })
    }
}

/// Standalone collection of map pickups and their runtime respawn state.
///
/// It can be constructed from a map entity lump and advanced with explicit
/// millisecond timestamps.  The object does not use real-world time or audio
/// devices, and it emits events for an ECS or client adapter to consume.
#[derive(Clone, Debug, Default)]
pub struct Pickups {
    items: Vec<Pickup>,
}

impl Pickups {
    /// Instantiates supported item entities from a map entity lump.
    ///
    /// Missing origins become [`qf_math::Vec3::ZERO`].  The returned map counts
    /// unsupported classnames beginning with `weapon_`, `ammo_`, or `item_`,
    /// while unrelated entity classnames are ignored.
    pub fn from_entities(lump: &[Entity]) -> (Self, BTreeMap<String, usize>) {
        let mut items = Vec::new();
        let mut unsupported = BTreeMap::new();
        for (entity, ent) in lump.iter().enumerate() {
            let Some(classname) = ent.get("classname") else {
                continue;
            };
            let lower = classname.to_ascii_lowercase();
            match item_by_classname(&lower) {
                Some(item) => items.push(Pickup {
                    item,
                    origin: ent
                        .get("origin")
                        .and_then(Vec3::parse)
                        .unwrap_or(Vec3::ZERO),
                    entity,
                    state: PickupState::Available,
                }),
                None if is_item_classname(&lower) => *unsupported.entry(lower).or_default() += 1,
                None => {}
            }
        }
        (Self { items }, unsupported)
    }

    /// Returns every supported pickup in map entity traversal order.
    pub fn all(&self) -> &[Pickup] {
        &self.items
    }

    /// Returns the pickup at a standalone slice index, or `None` if absent.
    pub fn get(&self, index: usize) -> Option<&Pickup> {
        self.items.get(index)
    }

    /// Makes due pickups available and returns one `Respawned` event per change.
    ///
    /// `now_ms` is an absolute caller-supplied simulation timestamp in
    /// milliseconds; it is compared directly with each `RespawnAt` timestamp.
    pub fn update(&mut self, now_ms: u64) -> Vec<PickupEvent> {
        self.items
            .iter_mut()
            .enumerate()
            .filter_map(|(index, pickup)| {
                respawn_if_due(&mut pickup.state, index, pickup.item, now_ms)
            })
            .collect()
    }
    /// Runs one touch pass for one live player.
    ///
    /// Every available item whose bounds overlap the player's touch box is
    /// considered in map/slice order.  An item only changes to
    /// `RespawnAt(now_ms + def.respawn_ms)` when [`apply_item`] reports that
    /// the player gained it.  Dead players collect nothing.
    pub fn touch(
        &mut self,
        now_ms: u64,
        player_id: usize,
        player: &mut Player,
    ) -> Vec<PickupEvent> {
        let mut events = Vec::new();
        if !player.alive {
            return events;
        }
        let player_bounds = player_touch_bounds(player.origin);
        let mut receiver =
            ItemReceiverMut::new(&mut player.health, &mut player.armor, &mut player.inventory);
        for (index, pickup) in self.items.iter_mut().enumerate() {
            let Some(available) = available(pickup.item, &mut pickup.state) else {
                continue;
            };
            let item_bounds = item_bounds(pickup.origin);
            if !player_bounds.intersects(&item_bounds) {
                continue;
            }
            if let Some(event) = available.try_collect(&mut receiver, now_ms, index, player_id) {
                events.push(event);
            }
        }
        events
    }
}

/// Returns whether `classname` uses an item-like prefix.
///
/// This only identifies the implementation's item namespace; it does not mean
/// the classname exists in [`crate::combat::items::ITEM_DEFS`].
pub fn is_item_classname(classname: &str) -> bool {
    ["weapon_", "ammo_", "item_"]
        .iter()
        .any(|prefix| classname.starts_with(prefix))
}

/// Armor tier ceiling for the current armor (`GS_Armor_TagForCount`).
fn armor_tier_max(armor: f32) -> f32 {
    let count = armor.floor();
    if count > ARMOR_YA_MAX as f32 {
        150.0
    } else if count > ARMOR_GA_MAX as f32 {
        ARMOR_YA_MAX as f32
    } else if count > 0.0 {
        ARMOR_GA_MAX as f32
    } else {
        0.0
    }
}

/// Advances one pickup state and reports a respawn when its timer has elapsed.
///
/// The event's `pickup` field is a caller-defined entity index: standalone
/// [`Pickups`] uses its pickup slice index, while ECS callers use the map entity
/// lump index.
pub fn respawn_if_due(
    state: &mut PickupState,
    entity: usize,
    item: ItemId,
    now_ms: u64,
) -> Option<PickupEvent> {
    let PickupState::RespawnAt(at) = *state else {
        return None;
    };
    if now_ms < at {
        return None;
    }
    *state = PickupState::Available;
    Some(PickupEvent::Respawned {
        pickup: entity,
        item,
    })
}

/// Applies an item to individual player components; returns false when the
/// player gains nothing, in which case the item stays in the world.
///
/// Weapon items call [`crate::combat::inventory::Inventory::pickup_weapon`],
/// ammo items add the weapon's normal pickup amount, armor respects its tier
/// ceilings, normal health items stop at 100, ignore-max health items can reach
/// 200, and powerups gain the table's quantity plus one second.  The `stats`
/// parameter is retained for compatibility and is not changed here.
pub fn apply_item_parts(
    health: &mut f32,
    armor: &mut f32,
    inventory: &mut Inventory,
    stats: &mut BTreeMap<String, i64>,
    def: &ItemDef,
) -> bool {
    let _ = stats;
    ItemReceiverMut::new(health, armor, inventory).apply(def)
}

impl ItemReceiverMut<'_> {
    fn apply(&mut self, def: &ItemDef) -> bool {
        match def.kind {
            ItemKind::Weapon(weapon) => self.inventory.pickup_weapon(weapon),
            ItemKind::Ammo(weapon) => self.inventory.add_ammo(weapon, weapon.def().ammo_pickup),
            ItemKind::Armor => {
                let pickup_max = def.max as f32;
                if *self.armor >= pickup_max {
                    return false;
                }
                let tier_max = armor_tier_max(*self.armor);
                let ceiling = if tier_max == 0.0 {
                    pickup_max
                } else {
                    tier_max.max(pickup_max)
                };
                let new = (*self.armor + def.quantity as f32).min(ceiling);
                if new <= *self.armor {
                    return false;
                }
                *self.armor = new;
                true
            }
            ItemKind::Health { ignore_max } => {
                if !ignore_max && *self.health >= START_HEALTH {
                    return false;
                }
                let limit = if ignore_max {
                    MAX_HEALTH_IGNORING_LIMIT
                } else {
                    START_HEALTH
                };
                *self.health = (*self.health + def.quantity as f32).min(limit);
                true
            }
            ItemKind::Powerup(powerup) => {
                self.inventory.add_powerup(powerup, def.quantity + 1);
                true
            }
        }
    }
}

/// Applies an item to the player; returns false when the player gains nothing,
/// in which case the item stays in the world (`G_PickupItem`).
pub fn apply_item(player: &mut Player, def: &ItemDef) -> bool {
    ItemReceiverMut::new(&mut player.health, &mut player.armor, &mut player.inventory).apply(def)
}
#[cfg(test)]
mod tests;
