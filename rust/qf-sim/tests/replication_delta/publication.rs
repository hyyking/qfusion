use qf_math::Vec3;
use qf_sim::entities::{MapEntities, MapSpawnFilter};

use super::ent as entity;
use crate::support::{
    empty::EmptyWorld as NoModels,
    players::{Models, walker},
};

#[test]
fn visibility_keeps_filtered_freed_and_despawned_asset_keys() {
    let lump = [
        entity(&[("classname", "worldspawn")]),
        entity(&[
            ("classname", "misc_model"),
            ("model", "models/filtered.md3"),
            ("notfree", "1"),
        ]),
        entity(&[("classname", "info_null"), ("model", "models/freed.md3")]),
        entity(&[
            ("classname", "target_relay"),
            ("model", "models/live.md3"),
            ("targetname", "victim"),
        ]),
        entity(&[("classname", "target_relay"), ("killtarget", "victim")]),
        entity(&[("classname", "trigger_push"), ("model2", "models/bad.md3")]),
    ];
    let mut map = MapEntities::spawn_with_filter(&lump, &NoModels, &MapSpawnFilter::free_for_all());
    let initial = vec![(1, false), (2, false), (3, true), (5, false)];
    assert_eq!(map.collect_replication_baseline().lump_visibility, initial);

    assert!(map.activate(4, 8));
    map.set_dynamic_model_with_skin(77, "models/reused.md3", None, Vec3::ZERO, 0.0);
    assert_eq!(map.collect_replication_baseline().lump_visibility, initial);
    map.think(8);
    assert_eq!(
        map.collect_replication_delta(0).unwrap().lump_visibility,
        vec![(3, false)]
    );
    assert_eq!(
        map.collect_replication_baseline().lump_visibility,
        vec![(1, false), (2, false), (3, false), (5, false)]
    );
    map.think(16);
    assert!(
        map.collect_replication_delta(1)
            .unwrap()
            .lump_visibility
            .is_empty()
    );
}

#[test]
fn replication_baseline_delta_tombstones_and_queries_are_stable() {
    let mut map = MapEntities::spawn(&[], &Models);
    map.set_movement_locked(false);
    map.set_player(2, walker());
    map.set_dynamic_model_with_skin(
        7,
        "models/test.md3",
        Some("skins/red.skin"),
        Vec3::ZERO,
        45.0,
    );
    map.think(8);
    let baseline = map.collect_replication_baseline();
    assert_eq!(baseline.base_tick, None);
    assert_eq!(
        baseline
            .players
            .iter()
            .map(|player| player.slot)
            .collect::<Vec<_>>(),
        vec![2]
    );
    assert_eq!(
        baseline.dynamic_models[0].skin.as_deref(),
        Some("skins/red.skin")
    );
    let hash = map.state_hash();
    assert_eq!(map.collect_replication_delta(1).unwrap().players.len(), 0);
    assert_eq!(map.state_hash(), hash);
    assert!(map.collect_replication_delta(2).is_none());

    map.set_dynamic_model_with_skin(
        7,
        "models/test.md3",
        Some("skins/red.skin"),
        Vec3::ZERO,
        45.0,
    );
    map.think(16);
    assert!(
        map.collect_replication_delta(1)
            .unwrap()
            .dynamic_models
            .is_empty()
    );
    map.set_dynamic_model_with_skin(
        7,
        "models/test.md3",
        Some("skins/blue.skin"),
        Vec3::ZERO,
        45.0,
    );
    map.set_player_motion(2, Vec3::new(10.0, 0.0, 24.0), Vec3::ZERO, 90.0, 0.0);
    map.think(24);
    let delta = map.collect_replication_delta(2).unwrap();
    assert_eq!(delta.players[0].teleport_seq, 1);
    assert_eq!(
        delta.dynamic_models[0].skin.as_deref(),
        Some("skins/blue.skin")
    );

    map.clear_dynamic_model(7);
    assert!(map.remove_player(2));
    map.think(32);
    let removed = map.collect_replication_delta(3).unwrap();
    assert_eq!(removed.removed_players, vec![2]);
    assert_eq!(removed.removed_dynamic_models, vec![7]);
    assert_eq!(map.state_hash(), map.state_hash());
}

#[test]
fn replication_acknowledgement_window_is_exactly_256_ticks() {
    let mut map = MapEntities::spawn(&[], &Models);
    map.think(8 * 256);
    assert!(map.collect_replication_delta(0).is_some());
    map.think(8 * 257);
    assert!(map.collect_replication_delta(0).is_none());
    assert!(map.collect_replication_delta(258).is_none());
    assert_eq!(
        map.collect_replication_delta(257).unwrap().base_tick,
        Some(257)
    );
}

#[test]
fn replication_defers_between_tick_despawns_until_next_publication() {
    let mut map = MapEntities::spawn(&[], &Models);
    map.set_movement_locked(false);
    map.set_player(4, walker());
    map.think(8);
    assert!(map.remove_player(4));
    assert!(
        map.collect_replication_delta(0)
            .unwrap()
            .removed_players
            .is_empty()
    );
    map.think(16);
    assert_eq!(
        map.collect_replication_delta(1).unwrap().removed_players,
        vec![4]
    );
}

#[test]
fn replication_tracks_player_facets_without_dirtying_noops() {
    let mut map = MapEntities::spawn(&[], &Models);
    map.set_movement_locked(false);
    map.set_player(0, walker());
    map.think(8);
    map.with_player_mut(0, |_| {});
    map.think(16);
    assert!(map.collect_replication_delta(1).unwrap().players.is_empty());

    map.with_player_mut(0, |player| {
        player.health = 73.0;
        player.armor = 12.0;
    });
    map.inventory_mut(0)
        .unwrap()
        .give_weapon(qf_sim::combat::WeaponId::Riotgun, 7);
    map.think(24);
    let changed = map.collect_replication_delta(2).unwrap();
    assert_eq!(changed.players.len(), 1);
    assert_eq!(changed.players[0].health, 73.0);
    assert_eq!(changed.players[0].armor, 12.0);
    assert_eq!(
        changed.players[0]
            .inventory
            .ammo(qf_sim::combat::WeaponId::Riotgun),
        7
    );
}

#[test]
fn replication_reconciles_reused_dynamic_model_keys() {
    let mut map = MapEntities::spawn(&[], &Models);
    map.set_dynamic_model_with_skin(9, "models/old.md3", None, Vec3::ZERO, 0.0);
    map.think(8);
    map.clear_dynamic_model(9);
    map.set_dynamic_model_with_skin(9, "models/new.md3", Some("skins/new.skin"), Vec3::X, 90.0);
    map.think(16);
    let delta = map.collect_replication_delta(1).unwrap();
    assert!(delta.removed_dynamic_models.is_empty());
    assert_eq!(delta.dynamic_models.len(), 1);
    assert_eq!(delta.dynamic_models[0].models[0].model, "models/new.md3");
    assert_eq!(
        delta.dynamic_models[0].skin.as_deref(),
        Some("skins/new.skin")
    );
}
