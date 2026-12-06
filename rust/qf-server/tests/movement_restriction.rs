mod common;

use common::{Harness, bomb_map, empty_match, simple_map, test_match, walk, world_models};
use qf_math::Vec3;
use qf_server::gametype::BOMB_SCRIPT;
use qf_sim::combat::{PlayerInput, Team};
use qf_sim::movement::pmove::{PMFEAT_DASH, PMFEAT_JUMP, PMFEAT_WALLJUMP};

const RULES: &str = r#"
fn spawn_filter() { #{ mode_tag: "restriction", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
fn init(g) { g.set_movement_locked(false); }
fn tick(g) { }
fn on_player_joined(g, id) {
    if !g.is_spectator(id) { g.spawn_at(id, [id * 128.0, 0.0, 24.0], 0.0); }
}
fn on_command(g, id, name, args) {
    if name == "80" {
        g.set_movement_restriction(#{ max_speed: 80, dash_speed: 0, jump: false, dash: false, walljump: false });
    } else if name == "100" {
        g.set_movement_restriction(#{ max_speed: 100, dash_speed: 0, jump: false, dash: false, walljump: false });
    } else if name == "unlock" {
        g.set_movement_locked(false);
    } else if name == "ghost" {
        g.ghost(id);
    } else if name == "spawn" {
        g.spawn_at(id, [id * 128.0, 0.0, 24.0], 0.0);
    } else if name == "spectate" {
        g.set_team(id, 2);
    } else if name == "join" {
        g.set_team(id, 0);
        g.spawn_at(id, [id * 128.0, 0.0, 24.0], 0.0);
    } else { return false; }
    true
}
fn hud(g, id) { #{ gametype: "freeplay", can_shoot: false } }
"#;

fn restricted(local: &qf_protocol::LocalPlayerSnap, speed: i32) {
    assert!(local.movement_locked);
    assert_eq!(local.pmove.stats.max_speed, speed);
    assert_eq!(local.pmove.stats.dash_speed, 0);
    assert_eq!(
        local.pmove.stats.features & (PMFEAT_JUMP | PMFEAT_DASH | PMFEAT_WALLJUMP),
        0
    );
}

#[test]
fn selected_restriction_tracks_lifecycle_and_restores_the_original_actor() {
    let models = world_models(false);
    let mut h = Harness::new(test_match(
        RULES,
        &simple_map(),
        &models,
        common::SyntheticWorld::default(),
        77,
    ));
    h.add_human(0, "first", Team::Alpha);
    h.tick();
    let initial = h.local(0);
    assert!(h.command(0, "80", ""));
    h.tick();
    restricted(&h.local(0), 80);
    assert_eq!(h.local(0).teleport_seq, initial.teleport_seq);

    h.add_human(1, "spectator", Team::Spectator);
    h.add_human(2, "late", Team::Beta);
    h.tick();
    restricted(&h.local(2), 80);
    assert!(!h.local(1).movement_locked);
    assert!(h.local(1).noclip);

    assert!(h.command(0, "100", ""));
    h.tick();
    restricted(&h.local(0), 100);
    assert!(h.command(0, "unlock", ""));
    h.tick();
    assert_eq!(h.local(0).pmove.stats, initial.pmove.stats);
    assert_eq!(h.local(0).teleport_seq, initial.teleport_seq);

    assert!(h.command(0, "ghost", ""));
    h.tick();
    assert!(!h.local(0).alive);
    restricted(&h.local(0), 100);
    assert!(h.command(0, "spawn", ""));
    h.tick();
    assert!(!h.local(0).movement_locked);
    assert_eq!(
        h.local(0).pmove.stats.max_speed,
        initial.pmove.stats.max_speed
    );

    assert!(h.command(0, "80", ""));
    h.tick();
    assert!(h.command(0, "spectate", ""));
    h.tick();
    assert!(!h.local(0).movement_locked);
    assert!(h.local(0).noclip);
    assert_eq!(
        h.local(0).pmove.stats.max_speed,
        initial.pmove.stats.max_speed
    );
    assert!(h.command(0, "join", ""));
    h.tick();
    restricted(&h.local(0), 80);

    h.game.remove(common::slot_id(0)).unwrap();
    h.tick();
    h.add_human(0, "replacement", Team::Alpha);
    h.tick();
    restricted(&h.local(0), 80);
    assert!(h.command(0, "unlock", ""));
    h.tick();
    assert_eq!(
        h.local(0).pmove.stats.max_speed,
        initial.pmove.stats.max_speed
    );
}

#[test]
fn unsupported_or_unbounded_script_restrictions_fail_before_application() {
    for profile in [
        "#{ max_speed: -1, dash_speed: 0, jump: false, dash: false, walljump: false }",
        "#{ max_speed: 2001, dash_speed: 0, jump: false, dash: false, walljump: false }",
        "#{ max_speed: 80.0, dash_speed: 0, jump: false, dash: false, walljump: false }",
        "#{ max_speed: 80, dash_speed: 1, jump: false, dash: false, walljump: false }",
        "#{ max_speed: 80, dash_speed: 0, jump: true, dash: false, walljump: false }",
        "#{ max_speed: 80, dash_speed: 0, jump: false, dash: true, walljump: false }",
        "#{ max_speed: 80, dash_speed: 0, jump: false, dash: false, walljump: true }",
        "#{ max_speed: 80, dash_speed: 0, jump: false, dash: false }",
        "#{ max_speed: 80, dash_speed: 0, jump: false, dash: false, walljump: false, typo: false }",
    ] {
        let script = format!(
            r#"fn spawn_filter() {{ #{{ mode_tag: "invalid", team_based: false, spawn_pickups: false, max_players_in_team: 0 }} }}
               fn init(g) {{ }}
               fn tick(g) {{ g.set_movement_restriction({profile}); }}"#
        );
        let mut game = empty_match(&script, 9, 4);
        let error = game.tick(&[]).expect_err(profile).to_string();
        assert!(error.contains("movement restriction"), "{profile}: {error}");
        assert_eq!(game.published_tick(), 0);
    }
}

#[test]
fn valid_speed_bounds_are_applied() {
    for speed in [0, 2000] {
        let script = format!(
            r#"fn spawn_filter() {{ #{{ mode_tag: "bounds", team_based: false, spawn_pickups: false, max_players_in_team: 0 }} }}
               fn init(g) {{ }}
               fn tick(g) {{ g.set_movement_restriction(#{{ max_speed: {speed}, dash_speed: 0, jump: false, dash: false, walljump: false }}); }}"#
        );
        let mut game = empty_match(&script, 9, 4);
        game.add_human(common::slot_id(0), "bounded".into(), Team::Alpha)
            .unwrap();
        game.tick(&[]).unwrap();
        let local = game.frame(None).unwrap().locals.remove(0).1;
        restricted(&local, speed);
    }
}

#[test]
fn read_only_hooks_cannot_change_a_movement_restriction() {
    let script = r#"
fn spawn_filter() { #{ mode_tag: "readonly", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
fn init(g) { }
fn tick(g) { }
fn hud(g, id) {
    g.set_movement_restriction(#{ max_speed: 80, dash_speed: 0, jump: false, dash: false, walljump: false });
    #{}
}
"#;
    let mut game = empty_match(script, 9, 4);
    game.add_human(common::slot_id(0), "readonly".into(), Team::Alpha)
        .unwrap();
    let error = game.tick(&[]).unwrap_err().to_string();
    assert!(error.contains("read-only hook"), "{error}");
    assert_eq!(game.published_tick(), 0);
}

#[test]
fn a_rule_change_is_hashed_even_without_actors() {
    let template = r#"
fn spawn_filter() { #{ mode_tag: "hash", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
fn init(g) { }
fn tick(g) { g.set_movement_restriction(#{ max_speed: SPEED, dash_speed: 0, jump: false, dash: false, walljump: false }); }
"#;
    let mut eighty = empty_match(&template.replace("SPEED", "80"), 3, 4);
    let mut hundred = empty_match(&template.replace("SPEED", "100"), 3, 4);
    assert_eq!(eighty.state_hash(), hundred.state_hash());
    eighty.tick(&[]).unwrap();
    hundred.tick(&[]).unwrap();
    assert_ne!(eighty.state_hash(), hundred.state_hash());
}

#[test]
fn bomb_rule_alone_selects_the_authoritative_speed() {
    let original = "max_speed: 100, dash_speed: 0";
    assert_eq!(BOMB_SCRIPT.matches(original).count(), 1);
    let script = BOMB_SCRIPT.replace(original, "max_speed: 80, dash_speed: 0");
    let map = bomb_map(
        &[Vec3::new(0.0, 0.0, 24.0)],
        &[Vec3::new(900.0, 0.0, 24.0)],
        Vec3::new(0.0, 0.0, 24.0),
        false,
    );
    let models = world_models(false);
    let mut h = Harness::new(test_match(
        &script,
        &map,
        &models,
        common::SyntheticWorld::default(),
        0x80,
    ));
    h.add_human(0, "alpha", Team::Alpha);
    h.add_human(1, "beta", Team::Beta);
    h.tick();
    h.start_match();
    h.tick();
    restricted(&h.local(0), 80);
    for _ in 0..50 {
        h.tick_with(&[(0, walk(0.0, 1.0), PlayerInput::default())]);
    }
    let local = h.local(0);
    restricted(&local, 80);
    let horizontal = Vec3::new(local.pmove.velocity.x, local.pmove.velocity.y, 0.0).length();
    assert!(horizontal <= 80.01, "horizontal speed was {horizontal}");
}
