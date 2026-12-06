use super::{PlayerReadError, components, players};
use crate::test_support::{
    floor::Floor,
    player_level::map,
    players::{Models, walker},
};

#[test]
fn sparse_slot_index_does_not_fill_or_leave_dangling_slots() {
    let mut map = map();
    map.set_player(63, walker());
    map.set_player(9, walker());
    map.set_player(2, walker());
    assert!(map.get_player(0).is_none());
    assert!(map.get_player(1).is_none());
    assert!(map.get_player(2).is_some());
    assert_eq!(map.iter_player_slots().collect::<Vec<_>>(), vec![2, 9, 63]);
    assert_eq!(map.player_slots(), vec![2, 9, 63]);
    assert_eq!(map.player_count(), 3);

    assert!(map.remove_player(2));
    assert!(!map.remove_player(2));
    assert_eq!(map.iter_player_slots().collect::<Vec<_>>(), vec![9, 63]);
    assert_eq!(map.player_count(), 2);
    assert!(map.get_player(2).is_none());

    let slot = map.add_roster_player(crate::combat::Team::Beta);
    assert_eq!(slot, 0);
    assert!(map.get_player(0).is_some());
    map.set_player(2, walker());
    assert_eq!(
        map.iter_player_slots().collect::<Vec<_>>(),
        vec![0, 2, 9, 63]
    );
    assert_eq!(map.player_count(), 4);

    map.world.remove_resource::<players::SlotIndex>();
    assert!(map.iter_player_slots().next().is_none());
    assert_eq!(map.player_count(), 0);
    map.init_roster();
    assert_eq!(map.player_slots(), vec![0, 2, 9, 63]);
    assert_eq!(map.player_count(), 4);
}

#[test]
fn checked_player_reads_report_broken_occupants_without_repairing_the_index() {
    let mut map = map();
    assert!(map.try_player_read(63).unwrap().is_none());
    assert_eq!(
        map.try_player_read(64).unwrap_err(),
        PlayerReadError::OutOfRange { slot: 64 }
    );
    map.set_player(3, walker());
    map.set_player(61, walker());
    let entity = players::roster_entity(&map.world, 3).unwrap();

    map.world.entity_mut(entity).remove::<players::Armor>();
    assert_eq!(map.player_slots(), vec![3, 61]);
    assert_eq!(
        map.try_player_read(3).unwrap_err(),
        PlayerReadError::MissingComponents { slot: 3 }
    );
    map.world.entity_mut(entity).insert(components::Slot(4));
    assert_eq!(map.player_slots(), vec![61]);
    assert_eq!(map.player_count(), 1);
    assert_eq!(
        map.try_player_read(3).unwrap_err(),
        PlayerReadError::StaleIndex { slot: 3 }
    );

    let replacement = map.world.despawn_no_free(entity).unwrap();
    map.world
        .spawn_at(replacement, components::Slot(3))
        .unwrap();
    assert_eq!(entity.index(), replacement.index());
    assert_ne!(entity, replacement);
    assert_eq!(map.player_slots(), vec![61]);
    assert_eq!(map.player_count(), 1);
    assert_eq!(
        map.try_player_read(3).unwrap_err(),
        PlayerReadError::StaleIndex { slot: 3 }
    );
    assert_eq!(
        map.world.resource::<players::SlotIndex>().0[3],
        Some(entity)
    );
    map.set_player(3, walker());
    assert_eq!(players::roster_entity(&map.world, 3), Some(replacement));
    assert!(map.try_player_read(3).unwrap().unwrap().alive);
    assert_eq!(map.player_slots(), vec![3, 61]);
    assert_eq!(map.player_count(), 2);
}

#[test]
fn reads_and_committed_replication_do_not_require_roster_stats() {
    let mut map = map();
    let slot = map.add_roster_player(crate::combat::Team::Beta) as u8;
    map.with_player_mut(usize::from(slot), |p| {
        p.health = 37.0;
        p.stats.insert("score".into(), 9);
    })
    .unwrap();
    assert_eq!(map.try_player_stat(slot, "score").unwrap(), Some(9));
    let entity = players::roster_entity(&map.world, usize::from(slot)).unwrap();
    map.world
        .entity_mut(entity)
        .remove::<players::PlayerStats>();
    let read = map.try_player_read(slot).unwrap().unwrap();
    assert_eq!(read.team, crate::combat::Team::Beta);
    assert_eq!(read.health, 37.0);
    assert!(std::ptr::eq(read.inventory, map.inventory(slot).unwrap()));
    assert!(map.get_player(usize::from(slot)).is_none());
    assert_eq!(
        map.try_roster_player_read(slot).unwrap_err(),
        PlayerReadError::MissingComponents { slot }
    );
    assert_eq!(
        map.try_player_stat(slot, "score").unwrap_err(),
        PlayerReadError::MissingComponents { slot }
    );

    map.think(8);
    assert_eq!(map.collect_replication_baseline().players[0].health, 37.0);
    assert!(map.remove_player(slot));
    assert!(map.try_player_read(slot).unwrap().is_none());
    map.set_player(slot, walker());
    assert_eq!(
        map.try_player_read(slot).unwrap().unwrap().team,
        crate::combat::Team::Alpha
    );
    assert_eq!(
        map.collect_replication_baseline().players[0].team,
        crate::combat::Team::Beta
    );
}

#[test]
fn read_only_player_streams_preserve_component_membership() {
    let mut sim = crate::sim::Sim::new(map(), 0);
    sim.add_player(4, walker());
    let entity = players::roster_entity(&sim.map().world, 4).unwrap();
    sim.map_mut().world.entity_mut(entity).remove::<(
        players::Noclip,
        players::TeamC,
        crate::combat::Inventory,
    )>();

    let view = sim.view();
    assert_eq!(view.players.len(), 1);
    assert_eq!(view.players[0].slot, 4);
    assert!(!view.players[0].noclip);
    assert_eq!(view.players[0].weapon, None);
    let origin = walker().state.origin;
    assert_eq!(
        sim.map()
            .players_in_los_radius(&Floor, &Models, origin, 0.0, None),
        vec![4]
    );
    assert!(
        sim.map()
            .players_in_los_radius(
                &Floor,
                &Models,
                origin,
                0.0,
                Some(crate::combat::Team::Alpha)
            )
            .is_empty()
    );

    sim.map_mut().world.entity_mut(entity).insert((
        players::TeamC(crate::combat::Team::Alpha),
        crate::combat::Inventory::default(),
    ));
    assert_eq!(
        sim.radius_damage(&Floor, &Models, origin, 100.0, 50.0, false),
        vec![(4, 50.0)]
    );
    assert!(
        sim.map()
            .player_damage_request(4, None, 1.0, crate::combat::DamageCause::World)
            .is_some()
    );
    sim.map_mut()
        .world
        .entity_mut(entity)
        .remove::<players::PlayerStats>();
    assert!(
        sim.radius_damage(&Floor, &Models, origin, 100.0, 50.0, false)
            .is_empty()
    );
    assert!(
        sim.map()
            .player_damage_request(4, None, 1.0, crate::combat::DamageCause::World)
            .is_none()
    );
    assert_eq!(sim.view().players.len(), 1);
}

#[test]
fn hash_counts_structural_players_and_uses_the_first_row_for_each_u8_slot() {
    let mut map = map();
    let first = map
        .world
        .spawn((components::Slot(64), components::Health(7.0)))
        .id();
    let high = map
        .world
        .spawn((components::Slot(255), components::Health(8.0)))
        .id();
    {
        let mut index = map.world.resource_mut::<players::SlotIndex>();
        index.0.resize(256, None);
        index.0[64] = Some(first);
        index.0[255] = Some(high);
    }
    assert_eq!(map.player_count(), 0);
    assert!(map.iter_player_slots().next().is_none());
    let without_duplicate = map.state_hash();
    let duplicate = map
        .world
        .spawn((components::Slot(64), components::Health(9.0)))
        .id();
    let with_duplicate = map.state_hash();
    assert_ne!(without_duplicate, with_duplicate);

    let selected = {
        let mut query = map
            .world
            .query::<(bevy_ecs::entity::Entity, &components::Slot)>();
        query
            .iter(&map.world)
            .find_map(|(entity, slot)| (slot.0 == 64).then_some(entity))
            .unwrap()
    };
    let ignored = if selected == first { duplicate } else { first };
    map.world.get_mut::<components::Health>(ignored).unwrap().0 += 1.0;
    assert_eq!(map.state_hash(), with_duplicate);
    map.world.get_mut::<components::Health>(selected).unwrap().0 += 1.0;
    let changed_first = map.state_hash();
    assert_ne!(changed_first, with_duplicate);
    map.world.get_mut::<components::Health>(high).unwrap().0 += 1.0;
    assert_ne!(map.state_hash(), changed_first);
}

#[test]
fn surviving_projectiles_keep_their_ecs_entity_and_assets() {
    use qf_content::assets::paths::{models, sounds};

    use super::weapons::{Shot, ShotAssets};

    let mut map = map();
    map.set_player(0, walker());
    map.set_noclip(0, true);
    map.inventory_mut(0)
        .unwrap()
        .give_weapon(crate::combat::WeaponId::RocketLauncher, 3);
    for tick in 0..8 {
        map.tick_players(&Floor, &Models, (tick + 1) * 8).unwrap();
    }
    map.push_weapon_input(
        0,
        crate::combat::PlayerInput {
            fire: true,
            ..Default::default()
        },
    );
    map.tick_players(&Floor, &Models, 72).unwrap();

    let (entity, age, assets) = map
        .world
        .query::<(bevy_ecs::entity::Entity, &Shot, &ShotAssets)>()
        .iter(&map.world)
        .map(|(entity, shot, assets)| (entity, shot.0.age_ms, *assets))
        .next()
        .expect("rocket remains in flight");
    assert_eq!(assets.model, models::PROJECTILE_ROCKET);
    assert_eq!(assets.loop_sound, Some(sounds::ROCKET_FLY));
    assert!(!assets.optional_model);
    assert_eq!(age, 8);

    map.push_weapon_input(0, crate::combat::PlayerInput::default());
    map.tick_players(&Floor, &Models, 80).unwrap();

    let (survivor, age, survivor_assets) = map
        .world
        .query::<(bevy_ecs::entity::Entity, &Shot, &ShotAssets)>()
        .iter(&map.world)
        .map(|(entity, shot, assets)| (entity, shot.0.age_ms, *assets))
        .next()
        .expect("rocket survives the next tick");
    assert_eq!(survivor, entity);
    assert_eq!(age, 16);
    assert_eq!(survivor_assets, assets);
}
