use super::{MapEntities, parse::atof, pickups, players};
use crate::movement::walk::WalkPlayer;
use crate::test_support::{boxes::Boxes, empty::EmptyWorld, entity::ent};
use qf_math::Vec3;

#[test]
fn standalone_and_ecs_pickups_match_transitions_with_distinct_ids() {
    use super::components::{Alive, Damageable, Health, PickupItem, Registry};
    use super::players::PlayerStats;
    use crate::combat::pickups::{PickupEvent, PickupState, Pickups};
    use crate::combat::player::{Player, Team};
    use crate::movement::player::NoclipPlayer;
    use bevy_ecs::change_detection::DetectChanges;
    use bevy_ecs::system::RunSystemOnce;

    let entities = [
        ent(&[("classname", "worldspawn")]),
        ent(&[("classname", "item_health_medium"), ("origin", "24 0 0")]),
        ent(&[("classname", "item_health_large"), ("origin", "0 0 0")]),
        ent(&[("classname", "item_health_small"), ("origin", "0 0 0")]),
    ];
    let boxes = Boxes(Vec::new());
    let (mut standalone, _) = Pickups::from_entities(&entities);
    let medium = standalone.get(0).unwrap().item;
    let large = standalone.get(1).unwrap().item;
    standalone.get_mut_for_test(2).unwrap().state = PickupState::Disabled;

    let mut low = Player::new(Team::Alpha);
    low.alive = true;
    low.health = 75.0;
    low.origin = Vec3::new(-24.0, 0.0, 24.0);
    low.stats.insert("score".into(), 17);
    let mut high = low.clone();
    high.health = 60.0;
    high.origin = Vec3::new(24.0, 0.0, 24.0);

    // The large pickup is contested; the medium pickup is reachable only by slot 7.
    let mut map = MapEntities::spawn(&entities, &boxes);
    for (slot, player) in [(7, &high), (2, &low)] {
        map.set_player(
            slot,
            WalkPlayer::from_noclip(&NoclipPlayer {
                position: player.origin,
                view_angles: qf_math::ViewAngles::ZERO,
            }),
        );
        map.with_player_mut(usize::from(slot), |actual| {
            actual.health = player.health;
            actual.stats = player.stats.clone();
        })
        .unwrap();
    }
    let disabled = map.world.resource::<Registry>().by_lump[3].unwrap();
    map.world.get_mut::<PickupItem>(disabled).unwrap().state = PickupState::Disabled;

    let picked = |pickup, item, player| PickupEvent::PickedUp {
        pickup,
        item,
        player,
    };
    let respawned = |pickup, item| PickupEvent::Respawned { pickup, item };
    let medium_origin = Vec3::new(24.0, 0.0, 0.0);

    let mut events = standalone.touch(1_000, 2, &mut low);
    events.extend(standalone.touch(1_000, 7, &mut high));
    map.tick_players(&EmptyWorld, &boxes, 1_000).unwrap();
    assert_eq!(events, vec![picked(1, large, 2), picked(0, medium, 7)]);
    assert_eq!(
        map.drain_pickup_events(),
        vec![
            (picked(2, large, 2), Vec3::ZERO),
            (picked(1, medium, 7), medium_origin),
        ]
    );
    assert_eq!((low.health, high.health), (100.0, 85.0));
    assert_eq!(map.player_health_armor(2), Some((100.0, 0.0)));
    assert_eq!(map.player_health_armor(7), Some((85.0, 0.0)));
    let visibility = map.entity_visibility();
    assert_eq!(visibility, vec![(1, false), (2, false), (3, true)]);

    assert!(standalone.update(15_999).is_empty());
    map.tick_players(&EmptyWorld, &boxes, 15_999).unwrap();
    assert!(map.drain_pickup_events().is_empty());

    let mut events = standalone.update(16_000);
    events.extend(standalone.touch(16_000, 2, &mut low));
    events.extend(standalone.touch(16_000, 7, &mut high));
    map.tick_players(&EmptyWorld, &boxes, 16_000).unwrap();
    assert_eq!(
        events,
        vec![
            respawned(0, medium),
            respawned(1, large),
            picked(0, medium, 7),
        ]
    );
    assert_eq!(
        map.drain_pickup_events(),
        vec![
            (respawned(1, medium), medium_origin),
            (respawned(2, large), Vec3::ZERO),
            (picked(1, medium, 7), medium_origin),
        ]
    );
    let medium_state = standalone.get(0).unwrap().state;
    assert_eq!(medium_state, PickupState::RespawnAt(31_000));
    assert_eq!(standalone.get(1).unwrap().state, PickupState::Available);
    assert_eq!(standalone.get(2).unwrap().state, PickupState::Disabled);
    let visibility = map.entity_visibility();
    assert_eq!(visibility, vec![(1, false), (2, true), (3, true)]);
    for pickup in standalone.all() {
        let entity = map.world.resource::<Registry>().by_lump[pickup.entity].unwrap();
        let state = map.world.get::<PickupItem>(entity).unwrap().state;
        assert_eq!(state, pickup.state);
    }
    for (slot, expected) in [(2, &low), (7, &high)] {
        let actual = map.get_player(slot).unwrap();
        assert_eq!(actual.health, expected.health);
        assert_eq!(actual.armor, expected.armor);
        assert_eq!(actual.inventory, expected.inventory);
        assert_eq!(actual.stats, expected.stats);
    }

    low.alive = false;
    low.health = 75.0;
    assert!(standalone.touch(16_000, 2, &mut low).is_empty());
    let low_entity = players::roster_entity(&map.world, 2).unwrap();
    map.world.get_mut::<Health>(low_entity).unwrap().0 = low.health;
    map.world
        .entity_mut(low_entity)
        .insert((Alive(true), Damageable(false)));
    map.world.run_system_once(pickups::touch_pickups).unwrap();
    assert!(map.drain_pickup_events().is_empty());
    map.world
        .entity_mut(low_entity)
        .insert((Alive(false), Damageable(true)))
        .remove::<PlayerStats>();
    map.world.run_system_once(pickups::touch_pickups).unwrap();
    assert!(map.drain_pickup_events().is_empty());
    assert_eq!(map.world.get::<Health>(low_entity).unwrap().0, 75.0);

    map.world
        .entity_mut(low_entity)
        .insert(PlayerStats(low.stats.clone()));
    map.world.clear_trackers();
    map.world.run_system_once(pickups::touch_pickups).unwrap();
    assert!(
        !map.world
            .entity(low_entity)
            .get_ref::<PlayerStats>()
            .unwrap()
            .is_changed()
    );
    assert_eq!(
        map.drain_pickup_events(),
        vec![(picked(2, large, 2), Vec3::ZERO)]
    );
    assert_eq!(map.world.get::<Health>(low_entity).unwrap().0, 100.0);
}

#[test]
fn atof_parses_prefixes() {
    assert_eq!(atof("0.2"), 0.2);
    assert_eq!(atof("-1"), -1.0);
    assert_eq!(atof("12abc"), 12.0);
    assert_eq!(atof("abc"), 0.0);
}
