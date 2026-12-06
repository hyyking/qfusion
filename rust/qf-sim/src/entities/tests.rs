use super::{MapEntities, parse::atof, pickups, players};
use crate::movement::walk::WalkPlayer;
use crate::test_support::{boxes::Boxes, empty::EmptyWorld, entity::ent};
use qf_math::Vec3;

#[test]
fn damage_requests_capture_first_matching_weapon_per_tick() {
    use super::components::Outbox;
    use crate::combat::{DamageCause, Team, WeaponEvent, WeaponId};
    use crate::movement::player::NoclipPlayer;
    use crate::sim::SimEvent;

    let mut map = MapEntities::spawn(&[], &EmptyWorld);
    for slot in [1, 2] {
        map.set_player(
            slot,
            WalkPlayer::from_noclip(&NoclipPlayer {
                position: Vec3::ZERO,
                view_angles: qf_math::ViewAngles::ZERO,
            }),
        );
        map.with_player_mut(usize::from(slot), |player| {
            player.team = Team::Alpha;
            player.alive = true;
            player.health = 100.0;
        })
        .unwrap();
    }

    let adjacent_amount = f32::from_bits(10.0_f32.to_bits() + 1);
    let hit = |victim, attacker, amount, weapon| WeaponEvent::Damage {
        victim,
        attacker,
        amount,
        weapon,
    };
    let hits = vec![
        hit(1, 0, 10.0, WeaponId::Electrobolt),
        hit(1, 0, 10.0, WeaponId::RocketLauncher),
        hit(1, 0, adjacent_amount, WeaponId::Lasergun),
        hit(1, 3, 10.0, WeaponId::Machinegun),
        hit(2, 0, 10.0, WeaponId::Riotgun),
        hit(63, 0, 10.0, WeaponId::Gunblade),
    ];
    map.world.resource_mut::<Outbox>().weapons = hits.clone();
    let mut events = Vec::new();
    map.drain_tick_events(&mut events);

    let weapons: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            SimEvent::Weapon(weapon) => Some(weapon.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(weapons, hits);
    let requests: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            SimEvent::Damage(request) => Some((
                request.victim,
                request.attacker,
                request.amount.to_bits(),
                request.weapon,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        requests,
        vec![
            (1, Some(0), 10.0_f32.to_bits(), Some(WeaponId::Electrobolt)),
            (1, Some(0), 10.0_f32.to_bits(), Some(WeaponId::Electrobolt)),
            (
                1,
                Some(0),
                adjacent_amount.to_bits(),
                Some(WeaponId::Lasergun)
            ),
            (1, Some(3), 10.0_f32.to_bits(), Some(WeaponId::Machinegun)),
            (2, Some(0), 10.0_f32.to_bits(), Some(WeaponId::Riotgun)),
        ]
    );
    assert_eq!(
        map.player_damage_request(1, None, 10.0, DamageCause::World)
            .unwrap()
            .weapon,
        None
    );

    map.world
        .resource_mut::<Outbox>()
        .weapons
        .push(hit(1, 0, 10.0, WeaponId::RocketLauncher));
    events.clear();
    map.drain_tick_events(&mut events);
    assert!(events.iter().any(|event| matches!(
        event,
        SimEvent::Damage(request) if request.weapon == Some(WeaponId::RocketLauncher)
    )));
}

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
fn pickup_candidates_preserve_membership_and_unrelated_change_ticks() {
    use super::components::{Damageable, EntityVisible, Health, Level, PickupItem, Registry, Slot};
    use super::players::{Armor, PlayerStats};
    use crate::combat::pickups::PickupState;
    use crate::movement::player::NoclipPlayer;
    use bevy_ecs::change_detection::DetectChanges;
    use bevy_ecs::system::RunSystemOnce;

    let entities = [
        ent(&[("classname", "worldspawn")]),
        ent(&[("classname", "item_health_large"), ("origin", "0 0 0")]),
        ent(&[("classname", "item_health_large"), ("origin", "1000 0 0")]),
        ent(&[("classname", "item_health_large"), ("origin", "1000 0 0")]),
        ent(&[("classname", "item_health_large"), ("origin", "1000 0 0")]),
        ent(&[("classname", "item_health_large"), ("origin", "0 0 0")]),
        ent(&[("classname", "item_health_large"), ("origin", "0 0 0")]),
        ent(&[("classname", "item_health_large"), ("origin", "0 0 0")]),
    ];
    let mut map = MapEntities::spawn(&entities, &Boxes(Vec::new()));
    map.set_player(
        3,
        WalkPlayer::from_noclip(&NoclipPlayer {
            position: Vec3::new(0.0, 0.0, 24.0),
            view_angles: qf_math::ViewAngles::ZERO,
        }),
    );
    map.with_player_mut(3, |player| player.health = 50.0)
        .unwrap();
    let player = players::roster_entity(&map.world, 3).unwrap();
    map.set_player(
        4,
        WalkPlayer::from_noclip(&NoclipPlayer {
            position: Vec3::new(50_000.0, 0.0, 24.0),
            view_angles: qf_math::ViewAngles::ZERO,
        }),
    );
    let distant_player = players::roster_entity(&map.world, 4).unwrap();
    let ids = (1..=7)
        .map(|lump| map.world.resource::<Registry>().by_lump[lump].unwrap())
        .collect::<Vec<_>>();
    for (index, state) in [
        (2, PickupState::RespawnAt(1_001)),
        (3, PickupState::RespawnAt(1_000)),
        (4, PickupState::Disabled),
        (6, PickupState::RespawnAt(1_000)),
    ] {
        map.world.get_mut::<PickupItem>(ids[index]).unwrap().state = state;
    }
    map.world.get_mut::<EntityVisible>(ids[3]).unwrap().0 = false;
    map.world.entity_mut(ids[5]).insert(Slot(90));
    map.world.entity_mut(ids[6]).insert(Slot(91));
    map.world.resource_mut::<Level>().time_ms = 1_000;

    map.world.clear_trackers();
    map.world.run_system_once(pickups::respawn_pickups).unwrap();
    assert_eq!(
        map.world.get::<PickupItem>(ids[3]).unwrap().state,
        PickupState::Available
    );
    assert!(map.world.get::<EntityVisible>(ids[3]).unwrap().0);
    for (index, entity) in ids.iter().copied().enumerate() {
        assert_eq!(
            map.world
                .entity(entity)
                .get_ref::<PickupItem>()
                .unwrap()
                .is_changed(),
            index < 4
        );
        assert_eq!(
            map.world
                .entity(entity)
                .get_ref::<EntityVisible>()
                .unwrap()
                .is_changed(),
            index == 3
        );
    }
    assert_eq!(
        map.world.get::<PickupItem>(ids[6]).unwrap().state,
        PickupState::RespawnAt(1_000)
    );
    map.drain_pickup_events();

    map.world.clear_trackers();
    map.world.run_system_once(pickups::touch_pickups).unwrap();
    assert_eq!(map.player_health_armor(3), Some((100.0, 0.0)));
    assert!(matches!(
        map.world.get::<PickupItem>(ids[0]).unwrap().state,
        PickupState::RespawnAt(_)
    ));
    for (index, entity) in ids.iter().copied().enumerate() {
        assert_eq!(
            map.world
                .entity(entity)
                .get_ref::<PickupItem>()
                .unwrap()
                .is_changed(),
            index < 4
        );
        assert_eq!(
            map.world
                .entity(entity)
                .get_ref::<EntityVisible>()
                .unwrap()
                .is_changed(),
            index == 0
        );
    }
    assert!(
        !map.world
            .entity(player)
            .get_ref::<PlayerStats>()
            .unwrap()
            .is_changed()
    );
    assert!(
        !map.world
            .entity(distant_player)
            .get_ref::<Health>()
            .unwrap()
            .is_changed()
    );
    assert!(
        !map.world
            .entity(distant_player)
            .get_ref::<Armor>()
            .unwrap()
            .is_changed()
    );
    assert!(
        !map.world
            .entity(distant_player)
            .get_ref::<crate::combat::Inventory>()
            .unwrap()
            .is_changed()
    );

    map.world.entity_mut(player).insert(Damageable(false));
    map.world
        .entity_mut(distant_player)
        .insert(Damageable(false));
    map.world.clear_trackers();
    map.world.run_system_once(pickups::touch_pickups).unwrap();
    for entity in ids {
        assert!(
            !map.world
                .entity(entity)
                .get_ref::<PickupItem>()
                .unwrap()
                .is_changed()
        );
    }
}

#[test]
fn target_names_are_live_canonical_and_cached_through_despawn_and_delay() {
    use super::TriggerEvent;
    use super::components::{LumpIndex, Registry, SpeakerComp, TargetName, Think, ThinkKind};

    let entities = [
        ent(&[("classname", "worldspawn")]),
        ent(&[("classname", "target_relay"), ("target", "aLpHa")]),
        ent(&[
            ("classname", "target_relay"),
            ("targetname", "Alpha"),
            ("message", "first"),
        ]),
        ent(&[
            ("classname", "target_relay"),
            ("targetname", "ALPHA"),
            ("message", "second"),
        ]),
        ent(&[
            ("classname", "target_speaker"),
            ("targetname", "alpha"),
            ("origin", "1 2 3"),
            ("noise", "world/test"),
        ]),
        ent(&[("classname", "info_null"), ("targetname", "alpha")]),
        ent(&[("classname", "target_speaker"), ("targetname", "alpha")]),
        ent(&[
            ("classname", "target_relay"),
            ("targetname", "DeLay"),
            ("target", "alpha"),
            ("delay", "0.1"),
        ]),
        ent(&[("classname", "target_relay"), ("killtarget", "ALPHA")]),
    ];
    let mut map = MapEntities::spawn(&entities, &Boxes(Vec::new()));
    let speaker = map.world.resource::<Registry>().by_lump[4].unwrap();
    assert_eq!(map.world.get::<TargetName>(speaker).unwrap().0, "alpha");
    assert!(
        map.world
            .get::<SpeakerComp>(speaker)
            .unwrap()
            .0
            .targetname
            .is_none()
    );
    let mut named = map
        .world
        .query::<(&LumpIndex, &TargetName)>()
        .iter(&map.world)
        .map(|(index, name)| (index.0, name.0.as_str()))
        .collect::<Vec<_>>();
    named.sort_unstable();
    assert_eq!(
        named,
        [(2, "Alpha"), (3, "ALPHA"), (4, "alpha"), (7, "DeLay")]
    );

    assert!(map.use_targets_of(1, 8));
    assert_eq!(
        map.drain_events(),
        [
            TriggerEvent::Used {
                source: 1,
                target: 2
            },
            TriggerEvent::Message {
                entity: 2,
                text: "first".into()
            },
            TriggerEvent::Used {
                source: 1,
                target: 3
            },
            TriggerEvent::Message {
                entity: 3,
                text: "second".into()
            },
            TriggerEvent::Used {
                source: 1,
                target: 4
            },
        ]
    );
    assert_eq!(map.drain_sound_events().len(), 1);
    assert!(map.use_targets_of(7, 16));
    let delayed = map
        .world
        .query::<(&Think, Option<&TargetName>)>()
        .iter(&map.world)
        .filter(|(think, _)| matches!(think.kind, ThinkKind::DelayedUse))
        .collect::<Vec<_>>();
    assert_eq!(delayed.len(), 1);
    assert!(delayed[0].1.is_none());
    map.think(115);
    assert!(map.drain_events().is_empty());
    map.think(116);
    assert_eq!(map.drain_events().len(), 5);
    assert_eq!(map.drain_sound_events().len(), 1);

    assert!(map.use_targets_of(8, 120));
    assert!(map.use_targets_of(1, 128));
    assert!(map.drain_events().is_empty());
    assert!(map.drain_sound_events().is_empty());
    assert!(map.world.get::<TargetName>(speaker).is_none());
}

#[test]
fn trigger_heavy_target_query_counts_live_rows() {
    use super::TriggerEvent;
    use super::components::{Links, LumpIndex, TargetName};

    let mut rows = vec![ent(&[("classname", "worldspawn")])];
    for index in 0..1_024 {
        let target = format!("Group{}", index % 64);
        rows.push(ent(&[("classname", "trigger_relay"), ("target", &target)]));
    }
    for index in 0..64 {
        let name = format!("Group{index}");
        rows.push(ent(&[("classname", "target_relay"), ("targetname", &name)]));
    }
    let mut map = MapEntities::spawn(&rows, &Boxes(Vec::new()));
    let total = map
        .world
        .query::<(&LumpIndex, &Links)>()
        .iter(&map.world)
        .count();
    let named = map
        .world
        .query::<(&LumpIndex, &TargetName)>()
        .iter(&map.world)
        .count();
    println!("TRIGGER_ROWS|total={total}|named={named}");
    assert_eq!((total, named), (1_089, 64));
    assert!(map.use_targets_of(1, 8));
    assert_eq!(
        map.drain_events(),
        [TriggerEvent::Used {
            source: 1,
            target: 1_025,
        }]
    );
}

#[test]
fn empty_authored_target_name_still_matches() {
    use super::TriggerEvent;

    let rows = [
        ent(&[("classname", "worldspawn")]),
        ent(&[("classname", "target_relay"), ("target", "")]),
        ent(&[
            ("classname", "target_relay"),
            ("targetname", ""),
            ("message", "empty"),
        ]),
        ent(&[("classname", "target_relay")]),
    ];
    let mut map = MapEntities::spawn(&rows, &Boxes(Vec::new()));
    assert!(map.use_targets_of(1, 8));
    assert_eq!(
        map.drain_events(),
        [
            TriggerEvent::Used {
                source: 1,
                target: 2,
            },
            TriggerEvent::Message {
                entity: 2,
                text: "empty".into(),
            },
        ]
    );
}

#[test]
fn target_name_hash_matches_baseline_through_delays_and_despawn() {
    use super::components::{Registry, TargetName};

    let rows = [
        ent(&[("classname", "worldspawn")]),
        ent(&[("classname", "target_relay"), ("target", "MIXed")]),
        ent(&[
            ("classname", "target_relay"),
            ("targetname", "mixed"),
            ("message", "first"),
        ]),
        ent(&[
            ("classname", "target_speaker"),
            ("targetname", "MiXeD"),
            ("origin", "1 2 3"),
            ("noise", "world/test"),
        ]),
        ent(&[
            ("classname", "target_relay"),
            ("targetname", "delay"),
            ("target", "MIXED"),
            ("delay", "0.1"),
        ]),
        ent(&[("classname", "target_relay"), ("killtarget", "Mixed")]),
        ent(&[("classname", "info_null"), ("targetname", "mixed")]),
    ];
    let mut map = MapEntities::spawn(&rows, &Boxes(Vec::new()));
    let initial = map.state_hash();
    let named = map.world.resource::<Registry>().by_lump[2].unwrap();
    map.world.get_mut::<TargetName>(named).unwrap().0 = "MIXED".into();
    assert_ne!(map.state_hash(), initial);
    map.world.get_mut::<TargetName>(named).unwrap().0 = "mixed".into();
    assert_eq!(map.state_hash(), initial);

    let mut hashes = vec![initial];
    assert!(map.use_targets_of(1, 8));
    hashes.push(map.state_hash());
    map.drain_events();
    map.drain_sound_events();
    hashes.push(map.state_hash());
    assert!(map.use_targets_of(4, 16));
    hashes.push(map.state_hash());
    map.think(116);
    hashes.push(map.state_hash());
    map.drain_events();
    map.drain_sound_events();
    assert!(map.use_targets_of(5, 120));
    hashes.push(map.state_hash());
    assert!(map.use_targets_of(1, 128));
    hashes.push(map.state_hash());
    assert_eq!(
        hashes,
        [
            0x5a87_db14_abf3_ee04,
            0xe5a4_8560_22a2_4fb0,
            0xd649_92fa_96c4_b1e5,
            0xc938_d32a_582f_fcb2,
            0xf963_ec3b_e87f_3419,
            0x920b_3db5_e458_a869,
            0x2016_041e_3a21_0e66,
        ]
    );
}

#[test]
fn target_teleporter_uses_first_live_case_insensitive_destination() {
    use super::components::{Player, PlayerPresence, Registry};
    use crate::movement::pmove::{PmoveState, TouchContext};

    let entities = [
        ent(&[("classname", "worldspawn")]),
        ent(&[("classname", "target_teleporter"), ("target", "DEST")]),
        ent(&[
            ("classname", "target_position"),
            ("targetname", "dest"),
            ("origin", "10 0 0"),
        ]),
        ent(&[
            ("classname", "target_position"),
            ("targetname", "DeSt"),
            ("origin", "20 0 0"),
        ]),
    ];
    let mut map = MapEntities::spawn(&entities, &Boxes(Vec::new()));
    let teleporter = map.world.resource::<Registry>().by_lump[1].unwrap();
    let first = map.world.resource::<Registry>().by_lump[2].unwrap();
    map.world.resource_mut::<Player>().0 = Some(PlayerPresence {
        state: PmoveState::new(Vec3::ZERO),
        context: TouchContext {
            previous_origin: Vec3::ZERO,
            previous_velocity: Vec3::ZERO,
            command_angles: [0; 3],
        },
        slot: None,
    });
    super::logic::use_entity(&mut map.world, teleporter);
    assert_eq!(
        map.world.resource::<Player>().0.unwrap().state.origin,
        Vec3::new(10.0, 0.0, 0.0)
    );
    map.world.despawn(first);
    super::logic::use_entity(&mut map.world, teleporter);
    assert_eq!(
        map.world.resource::<Player>().0.unwrap().state.origin,
        Vec3::new(20.0, 0.0, 0.0)
    );
}

#[test]
fn atof_parses_prefixes() {
    assert_eq!(atof("0.2"), 0.2);
    assert_eq!(atof("-1"), -1.0);
    assert_eq!(atof("12abc"), 12.0);
    assert_eq!(atof("abc"), 0.0);
}
