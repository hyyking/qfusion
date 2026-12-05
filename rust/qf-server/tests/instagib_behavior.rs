mod common;

use std::sync::Arc;

use common::{Harness, bomb_map, walk, world_models};
use qf_content::bsp::entities::Entity;
use qf_math::Vec3;
use qf_protocol::{NetGameEvent, ServerFlags};
use qf_server::gametype::{BOMB_SCRIPT, FREEPLAY_SCRIPT, RhaiGametypeHost};
use qf_server::{GameModels, GameWorld, ServerConfig, ServerMatch};
use qf_sim::combat::{PlayerInput, Team, WeaponId};

fn test_match(
    script: &str,
    entities: &[Entity],
    models: &[qf_content::bsp::Model],
    instagib: bool,
    seed: u64,
) -> ServerMatch {
    let game_type = RhaiGametypeHost::compile(script).expect("valid instagib gametype script");
    let world: Arc<dyn GameWorld> = Arc::new(common::SyntheticWorld::default());
    let brush_models: Arc<dyn GameModels> = Arc::new(common::SyntheticModels::from_models(models));
    ServerMatch::with_world(
        ServerConfig {
            seed,
            max_clients: 8,
            flags: ServerFlags {
                pure: false,
                cheats: false,
                instagib,
            },
        },
        world,
        brush_models,
        entities,
        models,
        Box::new(game_type),
    )
    .expect("instagib synthetic match")
}

fn bomb_with_high_health_target() -> String {
    BOMB_SCRIPT
        .replacen(
            "g.set_health(id, 100.0);",
            "g.set_health(id, if id == 1 { 500.0 } else { 100.0 });",
            1,
        )
        .replacen(
            "g.set_armor(id, 0.0);",
            "g.set_armor(id, if id == 1 { 100.0 } else { 0.0 });",
            1,
        )
}

#[test]
fn instagib_freeplay_loadout_repeated_fire_and_pickups() {
    let models = world_models(false);
    let mut map = common::simple_map();
    map.push(common::origin_entity(
        "weapon_rocketlauncher",
        Vec3::new(0.0, 0.0, 24.0),
    ));
    let mut h = Harness::new(test_match(FREEPLAY_SCRIPT, &map, &models, true, 0x1_75A));
    h.add_human(0, "shooter", Team::Alpha);
    h.add_human(1, "target", Team::Beta);
    h.tick();

    let shooter = h.local(0);
    assert_eq!(shooter.health, 100);
    assert_eq!(shooter.armor, 0);
    let inventory = shooter.inventory.expect("instagib freeplay inventory");
    assert!(inventory.infinite_ammo());
    assert_eq!(inventory.selected(), Some(WeaponId::Instagun));
    assert_eq!(inventory.ammo(WeaponId::Instagun), 1);
    assert!(inventory.owns(WeaponId::Instagun));
    for weapon in WeaponId::ALL {
        assert_eq!(
            inventory.owns(weapon),
            weapon == WeaponId::Instagun,
            "{} must not be acquired in instagib Freeplay",
            weapon.def().name
        );
    }

    h.ticks(60);
    let start = h.roster(0).pose.expect("shooter pose").origin;
    let target = h.roster(1).pose.expect("target pose").origin;
    let yaw = (target[1] - start[1])
        .atan2(target[0] - start[0])
        .to_degrees();

    h.tick_with(&[(
        0,
        walk(yaw, 0.0),
        PlayerInput {
            select: Some(WeaponId::Instagun),
            fire: true,
            ..PlayerInput::default()
        },
    )]);
    for _ in 0..180 {
        h.tick_with(&[(
            0,
            walk(yaw, 0.0),
            PlayerInput {
                fire: true,
                ..PlayerInput::default()
            },
        )]);
    }

    let kill_feeds = h
        .events
        .iter()
        .filter(|event| {
            matches!(
                event,
                NetGameEvent::KillFeed {
                    weapon: WeaponId::Instagun,
                    ..
                }
            )
        })
        .count();
    assert!(
        kill_feeds >= 2,
        "holding fire must continue to produce instagib kills: {kill_feeds}"
    );

    let respawned = h.local(1);
    assert!(respawned.alive);
    assert_eq!(respawned.health, 100);
    assert_eq!(respawned.armor, 0);
    let repeated = h.local(0).inventory.expect("repeated shot inventory");
    assert!(repeated.infinite_ammo());
    assert_eq!(repeated.ammo(WeaponId::Instagun), 1);
}

#[test]
fn instagib_freeplay_trigger_damage_remains_normal() {
    let mut models = world_models(false);
    models.push(common::model(
        Vec3::new(-64.0, -64.0, -8.0),
        Vec3::new(64.0, 64.0, 64.0),
    ));
    let mut map = common::simple_map();
    map.push(common::entity(&[
        ("classname", "trigger_hurt"),
        ("model", "*1"),
        ("origin", "0 0 24"),
        ("dmg", "10"),
        ("wait", "1"),
    ]));

    let mut h = Harness::new(test_match(FREEPLAY_SCRIPT, &map, &models, true, 0x1_5D));
    h.add_human(0, "trigger-target", Team::Alpha);
    h.tick();
    h.run_until(10, |h| h.local(0).health < 100);

    assert_eq!(h.local(0).health, 90);
    assert_eq!(h.local(0).armor, 0);
    assert!(h.local(0).alive);
}

#[test]
fn instagib_bomb_loadout_options_and_one_shot_kills_high_health_armored_target() {
    let models = world_models(false);
    let entities = bomb_map(
        &[Vec3::new(0.0, 0.0, 24.0)],
        &[Vec3::new(900.0, 0.0, 24.0)],
        Vec3::new(450.0, 0.0, 24.0),
        false,
    );
    let script = bomb_with_high_health_target();
    let mut h = Harness::new(test_match(&script, &entities, &models, true, 0xB0_4D));
    h.add_human(0, "defender", Team::Alpha);
    h.add_human(1, "attacker", Team::Beta);
    h.tick();

    let inventory = h.local(0).inventory.expect("instagib bomb inventory");
    assert!(inventory.infinite_ammo());
    assert_eq!(inventory.selected(), Some(WeaponId::Instagun));
    assert_eq!(inventory.ammo(WeaponId::Instagun), 1);
    assert!(inventory.owns(WeaponId::Instagun));
    for weapon in WeaponId::ALL {
        assert_eq!(
            inventory.owns(weapon),
            weapon == WeaponId::Instagun,
            "{} must not be present in instagib Bomb",
            weapon.def().name
        );
    }
    assert_eq!(h.local(0).health, 100);
    assert_eq!(h.local(0).armor, 0);
    assert_eq!(h.local(1).health, 500);
    assert_eq!(h.local(1).armor, 100);

    let schema = h.game.options_schema().expect("instagib Bomb options");
    assert_eq!(schema.len(), 1);
    assert_eq!(schema[0].id, "carrier");
    let values = h
        .game
        .option_values(common::slot_id(0))
        .expect("instagib Bomb option values");
    assert_eq!(values.len(), 1);
    assert_eq!(values[0].0, "carrier");
    assert!(h.command(0, "primary", "lg eb"));
    assert!(h.command(0, "secondary", "rg"));
    h.tick();
    let values = h
        .game
        .option_values(common::slot_id(0))
        .expect("rejected Bomb option commands leave carrier-only values");
    assert_eq!(
        values,
        vec![("carrier".to_owned(), "on".to_owned())],
        "instagib Bomb must not expose or accept weapon loadout options"
    );
    assert_eq!(
        h.local(0)
            .inventory
            .expect("instagib inventory after rejected loadout commands")
            .selected(),
        Some(WeaponId::Instagun)
    );

    h.start_match();
    h.run_until(1_400, |h| h.bomb_hud(0).round_state == "round");
    h.ticks(60);
    let start = h.roster(0).pose.expect("Bomb shooter pose").origin;
    let target = h.roster(1).pose.expect("Bomb target pose").origin;
    let yaw = (target[1] - start[1])
        .atan2(target[0] - start[0])
        .to_degrees();
    h.tick_with(&[(
        0,
        walk(yaw, 0.0),
        PlayerInput {
            select: Some(WeaponId::Instagun),
            fire: true,
            ..PlayerInput::default()
        },
    )]);
    h.ticks(20);

    let target = h.local(1);
    assert!(!target.alive);
    assert_eq!(target.health, 0);
    assert_eq!(target.armor, 0);
    assert!(h.events.iter().any(|event| matches!(
        event,
        NetGameEvent::KillFeed {
            weapon: WeaponId::Instagun,
            ..
        }
    )));
    let repeated = h.local(0).inventory.expect("Bomb repeated shot inventory");
    assert!(repeated.infinite_ammo());
    assert_eq!(repeated.ammo(WeaponId::Instagun), 1);
}

#[test]
fn normal_freeplay_and_bomb_loadouts_are_preserved() {
    let models = world_models(false);
    let mut freeplay = Harness::new(test_match(
        FREEPLAY_SCRIPT,
        &common::simple_map(),
        &models,
        false,
        0xFEE0,
    ));
    freeplay.add_human(0, "normal-freeplay", Team::Alpha);
    freeplay.tick();
    freeplay.ticks(20);
    let inventory = freeplay
        .local(0)
        .inventory
        .expect("normal Freeplay inventory");
    assert!(inventory.infinite_ammo());
    assert_eq!(inventory.selected(), Some(WeaponId::RocketLauncher));
    assert!(inventory.owns(WeaponId::RocketLauncher));
    assert!(inventory.owns(WeaponId::Lasergun));
    assert!(!inventory.owns(WeaponId::Instagun));

    let entities = bomb_map(
        &[Vec3::new(0.0, 0.0, 24.0)],
        &[Vec3::new(900.0, 0.0, 24.0)],
        Vec3::new(450.0, 0.0, 24.0),
        false,
    );
    let mut bomb = Harness::new(test_match(BOMB_SCRIPT, &entities, &models, false, 0xB0_0B));
    bomb.add_human(0, "normal-bomb", Team::Alpha);
    bomb.tick();
    let inventory = bomb.local(0).inventory.expect("normal Bomb inventory");
    assert!(!inventory.infinite_ammo());
    assert!(inventory.owns(WeaponId::RocketLauncher));
    assert!(inventory.owns(WeaponId::Electrobolt));
    assert!(inventory.owns(WeaponId::Plasmagun));
    assert!(!inventory.owns(WeaponId::Instagun));
    assert_eq!(bomb.local(0).health, 100);
    assert_eq!(bomb.local(0).armor, 100);
    let schema = bomb.game.options_schema().expect("normal Bomb options");
    assert_eq!(schema.len(), 3);
    assert!(schema.iter().any(|option| option.id == "primary"));
    assert!(schema.iter().any(|option| option.id == "secondary"));
    assert!(schema.iter().any(|option| option.id == "carrier"));
}

#[test]
fn instagib_spawn_protection_punishes_with_lethal_weapon_damage() {
    let models = world_models(false);
    let entities = bomb_map(
        &[Vec3::new(0.0, 0.0, 24.0), Vec3::new(150.0, 0.0, 24.0)],
        &[Vec3::new(1000.0, 0.0, 24.0)],
        Vec3::new(-1000.0, 0.0, 24.0),
        false,
    );
    let script = bomb_with_high_health_target();
    let mut h = Harness::new(test_match(&script, &entities, &models, true, 0x1_76B));
    h.add_human(0, "teammate", Team::Alpha);
    h.add_human(1, "shooter", Team::Alpha);
    h.add_human(2, "defender", Team::Beta);
    h.tick();
    h.start_match();
    h.run_until(1_400, |h| h.bomb_hud(0).round_state == "round");
    assert_eq!(h.local(1).health, 500);

    let start = h.roster(1).pose.unwrap().origin;
    let target = h.roster(0).pose.unwrap().origin;
    let yaw = (target[1] - start[1])
        .atan2(target[0] - start[0])
        .to_degrees();
    for _ in 0..50 {
        h.tick_with(&[(
            1,
            walk(yaw, 0.0),
            PlayerInput {
                fire: true,
                ..PlayerInput::default()
            },
        )]);
        if !h.local(1).alive {
            break;
        }
    }
    assert!(!h.local(1).alive);
}
