use qf_content::bsp::entities::Entity;
use qf_math::{Vec3, ViewAngles};
use qf_sim::entities::{
    MapEntities, MapSpawnFilter, SUPPORTED_ACTIONS, SUPPORTED_MOVERS, SUPPORTED_TARGETS,
    SUPPORTED_TRIGGERS, TriggerEvent,
};
use qf_sim::movement::player::{NoclipPlayer, SpawnError};

use super::{Boxes, ent, room};

#[test]
fn registers_static_and_entity_assets_without_exposing_ecs_ids() {
    use qf_content::assets::AssetKind;
    use qf_content::assets::AssetManager;
    use std::sync::Arc;

    let entities = vec![
        ent(&[("classname", "weapon_rocketlauncher"), ("origin", "1 2 3")]),
        ent(&[
            ("classname", "item_health"),
            ("origin", "4 5 6"),
            ("spawnflags", "2"),
        ]),
        ent(&[
            ("classname", "misc_model"),
            ("model", "models/unplaced.md3"),
        ]),
        ent(&[("classname", "info_null"), ("model", "models/ignored.md3")]),
    ];
    let mut map = MapEntities::spawn(&entities, &Boxes(Vec::new()));
    let hash_before_assets = map.state_hash();
    map.set_asset_manager(Arc::new(AssetManager::new()));
    assert_eq!(map.state_hash(), hash_before_assets);

    let requirements = map.entity_asset_requirements();
    assert_eq!(requirements.len(), 3);
    assert_eq!(requirements[0].lump_index, 0);
    assert_eq!(
        requirements[0].models[0].model,
        "models/weapons/rlauncher/rlauncher.md3"
    );
    assert_eq!(requirements[1].lump_index, 1);
    assert_eq!(
        requirements[1].models[0].model,
        "models/items/health/mega/mega_health.md3"
    );
    assert_eq!(requirements[2].lump_index, 2);
    assert_eq!(requirements[2].origin, None);
    let static_refs = map.static_asset_references().unwrap();
    assert!(
        static_refs
            .iter()
            .any(|reference| reference.kind == AssetKind::Model
                && reference.path == "models/objects/projectile/rlauncher/rocket_strong.md3")
    );
}

#[test]
fn unsupported_classnames_are_counted() {
    let boxes = Boxes(vec![(Vec3::ZERO, Vec3::ZERO)]);
    let entities = [
        ent(&[("classname", "worldspawn")]),
        ent(&[("classname", "item_health_small")]),
        ent(&[("classname", "ITEM_BOGUS")]),
        ent(&[("classname", "target_position")]),
    ];
    let map = MapEntities::spawn(&entities, &boxes);
    assert_eq!(map.unsupported_classnames().get("item_bogus"), Some(&1));
    assert!(
        !map.unsupported_classnames()
            .contains_key("item_health_small")
    );
    assert!(map.entity_visibility().contains(&(1, true)));
    assert_eq!(map.unsupported_classnames().len(), 1);
}

#[test]
fn generic_filters_preserve_mode_team_capacity_and_free_for_all_semantics() {
    let boxes = room();
    let entities = [
        ent(&[("classname", "worldspawn"), ("notteam", "1")]),
        ent(&[("classname", "target_relay"), ("notteam", "1")]),
        ent(&[("classname", "target_relay"), ("notfree", "1")]),
        ent(&[("classname", "target_relay"), ("gametype", "arena, ctf")]),
        ent(&[("classname", "target_relay"), ("not_gametype", "ARENA")]),
        ent(&[("classname", "target_print"), ("message", "hello")]),
    ];
    let spawned_relays = |filter: &MapSpawnFilter| {
        MapEntities::spawn_with_filter(&entities, &boxes, filter).triggers_of("target_relay")
    };
    let team_mode = MapSpawnFilter {
        mode_tag: "arena".into(),
        team_based: true,
        max_players_in_team: 5,
        spawn_pickups: false,
        map_category: None,
        teammate_stun: None,
    };
    let free_for_all = MapSpawnFilter::free_for_all();
    let other_team = MapSpawnFilter {
        mode_tag: "custom".into(),
        team_based: true,
        max_players_in_team: 0,
        spawn_pickups: true,
        map_category: None,
        teammate_stun: None,
    };
    let duel = MapSpawnFilter {
        max_players_in_team: 1,
        ..team_mode.clone()
    };
    assert_eq!(spawned_relays(&team_mode), vec![2, 3]);
    assert_eq!(spawned_relays(&free_for_all), vec![1, 4]);
    assert_eq!(spawned_relays(&other_team), vec![2, 4]);
    assert_eq!(spawned_relays(&duel), vec![1, 3]);

    let mut map = MapEntities::spawn(&entities, &boxes);
    assert!(map.activate(5, 0));
    assert_eq!(
        map.drain_events(),
        vec![TriggerEvent::Message {
            entity: 5,
            text: "hello".into()
        }]
    );
}

#[test]
fn every_supported_classname_is_instantiated() {
    let boxes = room();
    for &classname in SUPPORTED_TRIGGERS
        .iter()
        .chain(SUPPORTED_ACTIONS)
        .chain(SUPPORTED_TARGETS)
        .chain(SUPPORTED_MOVERS)
    {
        // Volumes need a model, teleporters and pads need a target.
        let entities = [
            ent(&[
                ("classname", classname),
                ("model", "*1"),
                ("target", "t"),
                ("message", "m"),
            ]),
            ent(&[
                ("classname", "target_position"),
                ("targetname", "t"),
                ("origin", "0 0 500"),
            ]),
        ];
        let map = MapEntities::spawn(&entities, &boxes);
        assert!(
            map.warnings().is_empty(),
            "{classname}: {:?}",
            map.warnings()
        );
        assert!(
            !map.unsupported_classnames().contains_key(classname),
            "{classname}"
        );
        assert!(map.triggers_of(classname).contains(&0), "{classname}");
    }
}

#[test]
fn generic_spawn_filter_handles_worldspawn_mode_lists_and_pickup_switch() {
    let entities = [
        ent(&[("classname", "worldspawn"), ("notteam", "1")]),
        ent(&[("classname", "target_relay"), ("notteam", "1")]),
        ent(&[("classname", "target_relay"), ("notfree", "1")]),
        ent(&[("classname", "target_relay"), ("gametype", "ARENA, ctf")]),
        ent(&[("classname", "target_relay"), ("not_gametype", "arena")]),
        ent(&[("classname", "item_health_small"), ("origin", "0 0 0")]),
    ];
    let boxes = room();
    let mut filter = MapSpawnFilter::new("aReNa", true, false);
    filter.max_players_in_team = 5;
    let map = MapEntities::spawn_with_filter(&entities, &boxes, &filter);
    assert!(map.triggers_of("worldspawn").contains(&0));
    assert_eq!(map.triggers_of("target_relay"), vec![2, 3]);
    assert_eq!(map.entity_visibility(), vec![(5, false)]);
    assert_eq!(
        map.collect_replication_baseline().lump_visibility,
        vec![(5, false)]
    );
}

fn entity(classname: &str, origin: &str, angles: Option<(&str, &str)>) -> Entity {
    let mut properties = vec![
        ("classname".into(), classname.into()),
        ("origin".into(), origin.into()),
    ];
    if let Some((key, value)) = angles {
        properties.push((key.into(), value.into()));
    }
    Entity { properties }
}

#[test]
fn selects_deathmatch_spawn_before_start_and_reads_angles() {
    let entities = [
        entity("info_player_start", "1 2 3", Some(("angle", "90"))),
        entity(
            "info_player_deathmatch",
            "10 20 30",
            Some(("angles", "15 450 20")),
        ),
    ];
    let player = NoclipPlayer::spawn(&entities).unwrap();
    assert_eq!(player.position, Vec3::new(10.0, 20.0, 30.0));
    assert_eq!(player.view_angles, ViewAngles::new(15.0, 90.0, 0.0));
}

#[test]
fn falls_back_to_start_and_single_angle_is_yaw() {
    let entities = [entity(
        "info_player_start",
        "-5 4 9",
        Some(("angle", "-90")),
    )];
    let player = NoclipPlayer::spawn(&entities).unwrap();
    assert_eq!(player.position, Vec3::new(-5.0, 4.0, 9.0));
    assert_eq!(player.view_angles, ViewAngles::new(0.0, 270.0, 0.0));
}

#[test]
fn falls_back_to_team_spawns_for_bomb_only_maps() {
    let entities = [entity(
        "team_CTF_alphaspawn",
        "12 34 56",
        Some(("angle", "180")),
    )];
    let player = NoclipPlayer::spawn(&entities).unwrap();
    assert_eq!(player.position, Vec3::new(12.0, 34.0, 56.0));
    assert_eq!(player.view_angles, ViewAngles::new(0.0, 180.0, 0.0));
}

#[test]
fn ignores_invalid_spawn_entities_and_reports_missing_spawn() {
    let entities = [
        entity("worldspawn", "0 0 0", None),
        entity("info_player_deathmatch", "bad origin", None),
    ];
    assert_eq!(
        NoclipPlayer::spawn(&entities),
        Err(SpawnError::NoSpawnPoint)
    );
}
