mod common;

use common::{Harness, empty_match, simple_map, test_match, world_models};
use qf_protocol::ServerFlags;
use qf_server::gametype::RhaiGametypeHost;
use qf_server::{MatchCommand, ServerConfig, ServerMatch};

fn rules() -> &'static str {
    r#"
        fn spawn_filter() { #{ mode_tag: "sandbox", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { }
        fn tick(g) { }
    "#
}

#[test]
fn gametype_requires_the_frozen_hook_arities() {
    let missing = r#"fn spawn_filter() { #{} } fn init() {} fn tick(g) {}"#;
    assert!(
        RhaiGametypeHost::compile(missing).is_err(),
        "init without its context parameter is not a valid gametype hook"
    );
    let valid = RhaiGametypeHost::compile(rules()).expect("fixed required hook ABI");
    assert_ne!(valid.script_hash().0, [0; 32]);
}

#[test]
fn eval_and_host_escape_capabilities_are_not_available_to_scripts() {
    let eval_script = r#"
        fn spawn_filter() { #{ mode_tag: "sandbox", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { eval("40 + 2"); }
        fn tick(g) { }
    "#;
    let eval_blocked = match RhaiGametypeHost::compile(eval_script) {
        Err(_) => true,
        Ok(host) => {
            let models = world_models(false);
            let map = simple_map();
            let config = ServerConfig {
                seed: 0,
                max_clients: 4,
                flags: ServerFlags {
                    pure: false,
                    cheats: false,
                    instagib: false,
                },
            };
            ServerMatch::with_world(
                config,
                std::sync::Arc::new(common::SyntheticWorld::default()),
                std::sync::Arc::new(common::SyntheticModels::from_models(&models)),
                &map,
                &models,
                Box::new(host),
            )
            .is_err()
        }
    };
    assert!(
        eval_blocked,
        "dynamic eval is blocked during compilation or initialization"
    );

    let no_sim_api = r#"
        fn spawn_filter() { #{ mode_tag: "sandbox", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { }
        fn tick(g) { g.sim_mut(); }
    "#;
    let models = world_models(false);
    let map = simple_map();
    let mut game = test_match(
        no_sim_api,
        &map,
        &models,
        common::SyntheticWorld::default(),
        0,
    );
    assert!(
        game.tick(&[])
            .unwrap_err()
            .to_string()
            .contains("unknown gametype API")
    );
    assert_eq!(
        game.published_tick(),
        0,
        "a host-capability fault does not publish a half-frame"
    );
}

#[test]
fn script_fault_rolls_back_gametype_state_and_does_not_commit_a_tick() {
    let script = r#"
        fn spawn_filter() { #{ mode_tag: "fault", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { this.count = 0; }
        fn tick(g) { this.count += 1; throw "intentional tick fault"; }
    "#;
    let models = world_models(false);
    let map = simple_map();
    let mut game = test_match(script, &map, &models, common::SyntheticWorld::default(), 11);
    let before = game.state_hash();
    let error = game.tick(&[]).unwrap_err().to_string();
    assert!(error.contains("intentional tick fault"), "{error}");
    assert_eq!(game.published_tick(), 0);
    assert_eq!(
        game.state_hash(),
        before,
        "failed hooks restore this-state and leave simulation time untouched"
    );
}

#[test]
fn read_only_publication_hooks_cannot_mutate_player_authority() {
    let script = r#"
        fn spawn_filter() { #{ mode_tag: "readonly", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { }
        fn tick(g) { }
        fn hud(g, id) { g.set_health(id, 1.0); #{} }
    "#;
    let models = world_models(false);
    let map = simple_map();
    let mut game = test_match(script, &map, &models, common::SyntheticWorld::default(), 6);
    game.add_human(
        common::slot_id(0),
        "readonly".to_owned(),
        qf_sim::combat::Team::Alpha,
    )
    .unwrap();
    let error = game.tick(&[]).unwrap_err().to_string();
    assert!(error.contains("read-only hook"), "{error}");
    assert_eq!(
        game.published_tick(),
        0,
        "the failed metadata query leaves the previous frame visible"
    );
}

#[test]
fn typed_action_hooks_are_strict_and_read_only() {
    let prefix = r#"
        fn spawn_filter() { #{ mode_tag: "action-test", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { }
        fn tick(g) { }
    "#;
    for (hook, expected) in [
        (
            r#"fn action_permissions(g, id) { #{ can_shoot: true, can_ready: "yes", ready: false } }"#,
            "expected boolean",
        ),
        (
            r#"fn action_permissions(g, id) { g.set_health(id, 1.0); #{ can_shoot: true, can_ready: true, ready: false } }"#,
            "read-only hook",
        ),
    ] {
        let script = format!("{prefix}\n{hook}");
        let mut game = test_match(
            &script,
            &simple_map(),
            &world_models(false),
            common::SyntheticWorld::default(),
            0xA117,
        );
        game.add_human(
            common::slot_id(0),
            "probe".into(),
            qf_sim::combat::Team::Alpha,
        )
        .unwrap();
        let error = game.tick(&[]).unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
        assert_eq!(game.published_tick(), 0);
    }
}

#[test]
fn standing_clearance_queries_are_available_in_read_only_rule_hooks() {
    let script = r#"
        fn spawn_filter() { #{ mode_tag: "standing-test", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { }
        fn tick(g) { }
        fn on_player_joined(g, id) { g.spawn_at(id, [0.0, 0.0, 24.0], 0.0); }
        fn action_permissions(g, id) {
            let hull = g.standing_bounds([0.0, 0.0, 24.0]);
            let sweep = g.trace_standing([0.0, 0.0, 24.0], [200.0, 0.0, 24.0]);
            #{ can_shoot: hull.mins[2] == 0.0 && !sweep.start_solid && sweep.fraction < 1.0,
               can_ready: false, ready: false }
        }
    "#;
    let world = common::SyntheticWorld::with_wall(
        qf_math::Vec3::new(80.0, -20.0, 0.0),
        qf_math::Vec3::new(100.0, 20.0, 100.0),
    );
    let mut game = test_match(script, &simple_map(), &world_models(false), world, 0xC1EA);
    game.add_human(
        common::slot_id(0),
        "probe".into(),
        qf_sim::combat::Team::Alpha,
    )
    .unwrap();
    game.tick(&[]).unwrap();
    assert!(game.frame(None).unwrap().locals[0].1.can_shoot);
}

#[test]
fn standing_clearance_includes_mover_geometry() {
    let script = r#"
        fn spawn_filter() { #{ mode_tag: "standing-mover", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { }
        fn tick(g) { }
        fn on_player_joined(g, id) { g.spawn_at(id, [0.0, 0.0, 24.0], 0.0); }
        fn action_permissions(g, id) {
            let sweep = g.trace_standing([0.0, 0.0, 24.0], [400.0, 0.0, 24.0]);
            #{ can_shoot: !sweep.start_solid && sweep.fraction < 1.0,
               can_ready: false, ready: false }
        }
    "#;
    let mut map = simple_map();
    map.push(common::entity(&[
        ("classname", "func_door"),
        ("model", "*1"),
        ("origin", "0 0 0"),
        ("angle", "90"),
    ]));
    let mut game = test_match(
        script,
        &map,
        &world_models(true),
        common::SyntheticWorld::default(),
        0xD007,
    );
    game.add_human(
        common::slot_id(0),
        "probe".into(),
        qf_sim::combat::Team::Alpha,
    )
    .unwrap();
    game.tick(&[]).unwrap();
    assert!(game.frame(None).unwrap().locals[0].1.can_shoot);
}

#[test]
fn team_admission_query_rejects_empty_slots() {
    let script = r#"
        fn spawn_filter() { #{ mode_tag: "admission-test", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { }
        fn tick(g) { }
        fn on_player_joined(g, id) { g.spawn_at(id, [0.0, 0.0, 24.0], 0.0); }
        fn action_permissions(g, id) {
            #{ can_shoot: g.can_join_team(id, 0) && !g.can_join_team(63, 2),
               can_ready: false, ready: false }
        }
    "#;
    let mut game = test_match(
        script,
        &simple_map(),
        &world_models(false),
        common::SyntheticWorld::default(),
        0xAD,
    );
    game.add_human(
        common::slot_id(0),
        "probe".into(),
        qf_sim::combat::Team::Alpha,
    )
    .unwrap();
    game.tick(&[]).unwrap();
    assert!(game.frame(None).unwrap().locals[0].1.can_shoot);
}

#[test]
fn automatic_team_hook_is_bounded_and_read_only() {
    let prefix = r#"
        fn spawn_filter() { #{ mode_tag: "selector-test", team_based: true, spawn_pickups: false, max_players_in_team: 1 } }
        fn init(g) { }
        fn tick(g) { }
    "#;
    for (hook, expected) in [
        ("fn select_team(g, id) { -2 }", "select_team must return"),
        (
            "fn select_team(g, id) { g.set_team(id, 0); 0 }",
            "read-only hook",
        ),
    ] {
        let script = format!("{prefix}\n{hook}");
        let mut game = test_match(
            &script,
            &simple_map(),
            &world_models(false),
            common::SyntheticWorld::default(),
            0x5E1,
        );
        game.add_human(
            common::slot_id(0),
            "probe".into(),
            qf_sim::combat::Team::Spectator,
        )
        .unwrap();
        game.tick(&[]).unwrap();
        game.command(MatchCommand {
            slot: common::slot_id(0),
            name: "join".into(),
            args: "any".into(),
        })
        .unwrap();
        let error = game.tick(&[]).unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn reset_epoch_must_be_nonnegative() {
    let script = r#"
        fn spawn_filter() { #{ mode_tag: "bad-epoch", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { }
        fn tick(g) { }
        fn round_reset_epoch(g) { -1 }
    "#;
    let models = world_models(false);
    let result = ServerMatch::with_world(
        ServerConfig {
            seed: 0,
            max_clients: 4,
            flags: ServerFlags {
                pure: false,
                cheats: false,
                instagib: false,
            },
        },
        std::sync::Arc::new(common::SyntheticWorld::default()),
        std::sync::Arc::new(common::SyntheticModels::from_models(&models)),
        &simple_map(),
        &models,
        Box::new(RhaiGametypeHost::compile(script).unwrap()),
    );
    let error = result.err().expect("negative reset epoch").to_string();
    assert!(error.contains("round_reset_epoch"), "{error}");
}

#[test]
fn only_the_public_with_world_boundary_is_needed_for_test_games() {
    let models = world_models(false);
    let map = simple_map();
    let config = ServerConfig {
        seed: 8,
        max_clients: 4,
        flags: ServerFlags {
            pure: false,
            cheats: false,
            instagib: false,
        },
    };
    let game_type = RhaiGametypeHost::compile(rules()).unwrap();
    let game = ServerMatch::with_world(
        config,
        std::sync::Arc::new(common::SyntheticWorld::default()),
        std::sync::Arc::new(common::SyntheticModels::from_models(&models)),
        &map,
        &models,
        Box::new(game_type),
    )
    .unwrap();
    let mut h = Harness::new(game);
    assert_eq!(h.game.published_tick(), 0);
    h.tick();
    assert_eq!(h.game.published_tick(), 1);
}

#[test]
fn draining_outgoing_events_does_not_change_state_hash() {
    let source = r#"
            fn spawn_filter() { #{mode_tag: "hash-test", team_based: false, spawn_pickups: false, max_players_in_team: 0} }
            fn init(g) { }
            fn tick(g) { g.emit("announcement", #{ text: "outbound" }); }
        "#;
    let mut game = empty_match(source, 1, 1);
    game.tick(&[]).unwrap();
    let before = game.state_hash();
    assert!(!game.drain_events().is_empty());
    assert_eq!(game.state_hash(), before);
}

#[test]
fn compile_requires_actual_required_hook_arities_and_hashes_source() {
    assert!(
        RhaiGametypeHost::compile("fn spawn_filter() { #{} } fn init() {} fn tick(g) {}").is_err()
    );
    let source = "fn spawn_filter() { #{mode_tag: \"x\", team_based: false, spawn_pickups: true, max_players_in_team: 0} } fn init(g) {} fn tick(g) {}";
    let host = RhaiGametypeHost::compile(source).unwrap();
    assert_eq!(
        host.script_hash().0,
        qf_content::sha256::sha256_bytes(source.as_bytes())
    );
}
