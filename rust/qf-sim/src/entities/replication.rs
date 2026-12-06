use std::collections::{BTreeMap, VecDeque};

use bevy_ecs::prelude::*;

use super::components::{EntityAssets, EntitySkin, EntityVisible, Level, Placement, Registry};
use super::movers;
use super::player_read::{PlayerRead, PlayerRow};
use super::players::Noclip;
use super::weapons::{Shot, WeaponCmd};
use crate::combat::{Inventory, WeaponId};
use crate::entities::{DynamicModelView, MoverPose};
use crate::movement::pmove::PmoveState;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NetKey {
    Player(u8),
    Mover(u16),
    LumpVisible(u16),
    Projectile(u32),
    DynamicModel(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetScope {
    Global,
    OwnerOnly(u8),
    GlobalAndOwner,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NetPlayerRep {
    pub slot: u8,
    pub team: crate::combat::player::Team,
    pub alive: bool,
    pub noclip: bool,
    pub health: f32,
    pub armor: f32,
    pub pmove: PmoveState,
    pub view_angles: qf_math::ViewAngles,
    pub teleport_seq: u8,
    pub firing_laser: bool,
    pub last_fired_weapon: Option<WeaponId>,
    pub inventory: Inventory,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReplicationDelta {
    pub server_tick: u32,
    pub base_tick: Option<u32>,
    pub players: Vec<NetPlayerRep>,
    pub removed_players: Vec<u8>,
    pub movers: Vec<MoverPose>,
    pub projectiles: Vec<crate::combat::Projectile>,
    pub removed_projectiles: Vec<u32>,
    pub lump_visibility: Vec<(u16, bool)>,
    pub dynamic_models: Vec<DynamicModelView>,
    pub removed_dynamic_models: Vec<u32>,
}

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TeleportSeq(pub u8);

#[derive(Component, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct FiringLaser(pub bool);

#[derive(Component, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LastFiredWeapon(pub Option<WeaponId>);

/// Coherent immutable replication state at the latest published tick boundary.
#[derive(Resource, Clone, Debug, Default)]
pub(super) struct PublishedReplication {
    pub published_tick: u32,
    pub exhausted: bool,
    pub players: BTreeMap<u8, (NetPlayerRep, u32)>,
    pub movers: BTreeMap<u16, (MoverPose, u32)>,
    pub lump_visibility: BTreeMap<u16, (bool, u32)>,
    pub projectiles: BTreeMap<u32, (crate::combat::Projectile, u32)>,
    pub dynamic_models: BTreeMap<u32, (DynamicModelView, u32)>,
    pub tombstones: VecDeque<(u32, NetKey)>,
}

#[derive(Clone, Debug, Default)]
struct LiveReplication {
    players: BTreeMap<u8, NetPlayerRep>,
    movers: BTreeMap<u16, MoverPose>,
    lump_visibility: BTreeMap<u16, bool>,
    projectiles: BTreeMap<u32, crate::combat::Projectile>,
    dynamic_models: BTreeMap<u32, DynamicModelView>,
}

pub(super) fn latch_epoch(world: &mut World) {
    if world.resource::<Level>().tick <= u64::from(u32::MAX) {
        return;
    }
    let mut published = world.resource_mut::<PublishedReplication>();
    published.exhausted = true;
    published.tombstones.clear();
}

pub(super) fn initialize_player(world: &mut World, entity: Entity) {
    let mut entity = world.entity_mut(entity);
    if !entity.contains::<TeleportSeq>() {
        entity.insert(TeleportSeq(0));
    }
    if !entity.contains::<FiringLaser>() {
        entity.insert(FiringLaser::default());
    }
    if !entity.contains::<LastFiredWeapon>() {
        entity.insert(LastFiredWeapon::default());
    }
}

fn project_player(read: PlayerRead<'_>, entity: EntityRef<'_>) -> NetPlayerRep {
    let noclip = entity.get::<Noclip>().is_some_and(|value| value.0);
    NetPlayerRep {
        slot: read.slot,
        team: read.team,
        alive: read.alive,
        noclip,
        health: read.health,
        armor: read.armor,
        pmove: read.movement.state,
        view_angles: read.movement.view_angles,
        teleport_seq: entity.get::<TeleportSeq>().map_or(0, |seq| seq.0),
        firing_laser: entity.get::<FiringLaser>().is_some_and(|value| value.0)
            && read.alive
            && !noclip
            && entity.get::<WeaponCmd>().is_some_and(|cmd| cmd.0.fire)
            && laser_equipped(read.inventory),
        last_fired_weapon: entity.get::<LastFiredWeapon>().and_then(|value| value.0),
        inventory: read.inventory.clone(),
    }
}

pub(super) fn laser_equipped(inventory: &Inventory) -> bool {
    let laser = WeaponId::Lasergun;
    inventory.selected() == Some(laser)
        && inventory.pending().is_none()
        && matches!(
            inventory.state(),
            crate::combat::inventory::WeaponState::Ready
                | crate::combat::inventory::WeaponState::Firing
        )
        && inventory.has_ammo(laser)
}

fn dynamic_model(
    id: u32,
    placement: &Placement,
    assets: &EntityAssets,
    skin: Option<&EntitySkin>,
) -> DynamicModelView {
    DynamicModelView {
        id,
        origin: placement.origin,
        yaw_degrees: placement.angles[1],
        models: assets.models.clone(),
        skin: skin.and_then(|skin| skin.0.clone()),
    }
}

fn current_lump_visibility(world: &World, registry: &Registry, id: u16) -> bool {
    let Some(entity) = registry.by_lump.get(usize::from(id)).copied().flatten() else {
        return false;
    };
    let mover = world.get::<movers::Mover>(entity);
    (world.get::<EntityAssets>(entity).is_some() || mover.is_some())
        && world
            .get::<EntityVisible>(entity)
            .is_none_or(|visible| visible.0)
        && mover.is_none_or(|mover| mover.active)
}

fn live_replication(world: &World) -> LiveReplication {
    let mut live = LiveReplication::default();
    if let Some(mut query) = world.try_query::<(PlayerRow, EntityRef)>() {
        for (row, entity) in query.iter(world) {
            let player = project_player(row.into(), entity);
            live.players.insert(player.slot, player);
        }
    }
    for pose in &world.resource::<movers::MoverPoseCache>().poses {
        if let Ok(id) = u16::try_from(pose.entity) {
            live.movers.insert(id, *pose);
        }
    }
    if let Some(mut query) = world.try_query::<&Shot>() {
        for shot in query.iter(world) {
            live.projectiles.insert(shot.0.id, shot.0.clone());
        }
    }
    let registry = world.resource::<Registry>();
    for &id in &registry.visibility_keys {
        live.lump_visibility
            .insert(id, current_lump_visibility(world, registry, id));
    }
    if let Some(mut query) = world.try_query::<(
        &super::components::DynamicModelId,
        &Placement,
        &EntityAssets,
        &EntityVisible,
        Option<&EntitySkin>,
    )>() {
        for (id, placement, assets, visible, skin) in query.iter(world) {
            if visible.0 {
                live.dynamic_models
                    .insert(id.0, dynamic_model(id.0, placement, assets, skin));
            }
        }
    }
    live
}

fn reconcile<K, V>(
    published: &mut BTreeMap<K, (V, u32)>,
    live: BTreeMap<K, V>,
    tick: u32,
    to_key: impl Fn(K) -> NetKey,
    tombstones: &mut VecDeque<(u32, NetKey)>,
) where
    K: Copy + Ord,
    V: PartialEq,
{
    published.retain(|key, _| {
        if live.contains_key(key) {
            true
        } else {
            tombstones.push_back((tick, to_key(*key)));
            false
        }
    });
    for (key, value) in live {
        match published.get_mut(&key) {
            Some((old_value, changed_tick)) if *old_value != value => {
                *old_value = value;
                *changed_tick = tick;
            }
            Some(_) => {}
            None => {
                published.insert(key, (value, tick));
            }
        }
    }
}

fn prune_tombstones(published: &mut PublishedReplication) {
    published
        .tombstones
        .retain(|(tick, _)| published.published_tick.saturating_sub(*tick) <= 256);
}

pub(super) fn initialize_published_replication(world: &mut World) {
    let live = live_replication(world);
    let mut published = world.resource_mut::<PublishedReplication>();
    *published = PublishedReplication {
        published_tick: 0,
        players: live
            .players
            .into_iter()
            .map(|(key, value)| (key, (value, 0)))
            .collect(),
        movers: live
            .movers
            .into_iter()
            .map(|(key, value)| (key, (value, 0)))
            .collect(),
        lump_visibility: live
            .lump_visibility
            .into_iter()
            .map(|(key, value)| (key, (value, 0)))
            .collect(),
        projectiles: live
            .projectiles
            .into_iter()
            .map(|(key, value)| (key, (value, 0)))
            .collect(),
        dynamic_models: live
            .dynamic_models
            .into_iter()
            .map(|(key, value)| (key, (value, 0)))
            .collect(),
        ..Default::default()
    };
}

/// Atomically advances the published projection only at a real tick boundary.
pub(super) fn commit_published_replication(world: &mut World) {
    let level_tick = world.resource::<Level>().tick;
    if level_tick > u64::from(u32::MAX) {
        latch_epoch(world);
        return;
    }
    let tick = level_tick as u32;
    if tick <= world.resource::<PublishedReplication>().published_tick {
        return;
    }
    let live = live_replication(world);
    let mut published = world.resource_mut::<PublishedReplication>();
    let mut tombstones = std::mem::take(&mut published.tombstones);
    reconcile(
        &mut published.players,
        live.players,
        tick,
        NetKey::Player,
        &mut tombstones,
    );
    reconcile(
        &mut published.movers,
        live.movers,
        tick,
        NetKey::Mover,
        &mut tombstones,
    );
    reconcile(
        &mut published.lump_visibility,
        live.lump_visibility,
        tick,
        NetKey::LumpVisible,
        &mut tombstones,
    );
    reconcile(
        &mut published.projectiles,
        live.projectiles,
        tick,
        NetKey::Projectile,
        &mut tombstones,
    );
    reconcile(
        &mut published.dynamic_models,
        live.dynamic_models,
        tick,
        NetKey::DynamicModel,
        &mut tombstones,
    );
    published.tombstones = tombstones;
    published.published_tick = tick;
    prune_tombstones(&mut published);
}

fn live_fallback(world: &World) -> ReplicationDelta {
    let live = live_replication(world);
    ReplicationDelta {
        server_tick: world.resource::<Level>().tick as u32,
        players: live.players.into_values().collect(),
        movers: live.movers.into_values().collect(),
        projectiles: live.projectiles.into_values().collect(),
        lump_visibility: live.lump_visibility.into_iter().collect(),
        dynamic_models: live.dynamic_models.into_values().collect(),
        ..Default::default()
    }
}

pub(super) fn baseline(world: &World) -> ReplicationDelta {
    let published = world.resource::<PublishedReplication>();
    if published.exhausted {
        return live_fallback(world);
    }
    ReplicationDelta {
        server_tick: published.published_tick,
        players: published
            .players
            .values()
            .map(|(value, _)| value.clone())
            .collect(),
        movers: published.movers.values().map(|(value, _)| *value).collect(),
        projectiles: published
            .projectiles
            .values()
            .map(|(value, _)| value.clone())
            .collect(),
        lump_visibility: published
            .lump_visibility
            .iter()
            .map(|(&key, (value, _))| (key, *value))
            .collect(),
        dynamic_models: published
            .dynamic_models
            .values()
            .map(|(value, _)| value.clone())
            .collect(),
        ..Default::default()
    }
}

pub(super) fn delta(world: &World, ack_tick: u32) -> Option<ReplicationDelta> {
    let published = world.resource::<PublishedReplication>();
    if published.exhausted
        || ack_tick > published.published_tick
        || published.published_tick - ack_tick > 256
    {
        return None;
    }
    let mut result = ReplicationDelta {
        server_tick: published.published_tick,
        base_tick: Some(ack_tick),
        ..Default::default()
    };
    if ack_tick == published.published_tick {
        return Some(result);
    }
    result.players.extend(
        published
            .players
            .values()
            .filter(|(_, tick)| *tick > ack_tick)
            .map(|(value, _)| value.clone()),
    );
    result.movers.extend(
        published
            .movers
            .values()
            .filter(|(_, tick)| *tick > ack_tick)
            .map(|(value, _)| *value),
    );
    result.lump_visibility.extend(
        published
            .lump_visibility
            .iter()
            .filter(|(_, (_, tick))| *tick > ack_tick)
            .map(|(&key, (value, _))| (key, *value)),
    );
    result.projectiles.extend(
        published
            .projectiles
            .values()
            .filter(|(_, tick)| *tick > ack_tick)
            .map(|(value, _)| value.clone()),
    );
    result.dynamic_models.extend(
        published
            .dynamic_models
            .values()
            .filter(|(_, tick)| *tick > ack_tick)
            .map(|(value, _)| value.clone()),
    );
    for &(_tick, key) in published
        .tombstones
        .iter()
        .filter(|(tick, _)| *tick > ack_tick)
    {
        match key {
            NetKey::Player(slot) if !published.players.contains_key(&slot) => {
                result.removed_players.push(slot)
            }
            NetKey::Projectile(id) if !published.projectiles.contains_key(&id) => {
                result.removed_projectiles.push(id)
            }
            NetKey::DynamicModel(id) if !published.dynamic_models.contains_key(&id) => {
                result.removed_dynamic_models.push(id)
            }
            _ => {}
        }
    }
    result.players.sort_unstable_by_key(|value| value.slot);
    result.removed_players.sort_unstable();
    result.removed_players.dedup();
    result.movers.sort_unstable_by_key(|value| value.entity);
    result.projectiles.sort_unstable_by_key(|value| value.id);
    result.removed_projectiles.sort_unstable();
    result.removed_projectiles.dedup();
    result.lump_visibility.sort_unstable_by_key(|(id, _)| *id);
    result.dynamic_models.sort_unstable_by_key(|value| value.id);
    result.removed_dynamic_models.sort_unstable();
    result.removed_dynamic_models.dedup();
    Some(result)
}
