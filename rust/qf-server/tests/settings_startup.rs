mod common;

use std::sync::Arc;

use common::{
    Harness, SyntheticModels, SyntheticWorld, bomb_map, empty_match, entity, test_match,
    test_match_with_settings, walk, world_models,
};
use qf_content::bsp::entities::Entity;
use qf_math::Vec3;
use qf_protocol::{GametypeHudWire, ServerFlags};
use qf_server::{
    GameModels, GameWorld, ServerConfig, ServerMatch, ServerResult,
    gametype::{BOMB_SCRIPT, FREEPLAY_SCRIPT, RhaiGametypeHost},
    settings::{CvarKind, CvarValue, MatchSettings},
};
use qf_sim::combat::{PlayerInput, Team};

const LEGACY_SCRIPT: &str = r#"
    fn spawn_filter() {
        #{ mode_tag: "legacy", team_based: false, spawn_pickups: true, max_players_in_team: 0 }
    }
    fn init(g) {
        if g.cvar("g_bomb_roundtime") != "60" ||
           g.cvar("g_bomb_bombtimer") != "30" ||
           g.cvar("g_bomb_armtime") != "4" ||
           g.cvar("g_bomb_defusetime") != "7" ||
           g.cvar("g_allow_falldamage") != "1" ||
           g.cvar("g_instagib") != "0" ||
           g.cvar("g_knockback_scale") != "1.0" ||
           g.cvar("g_self_knockback") != "1.18" ||
           g.cvar("no_such_cvar") != "" { throw "legacy cvars changed"; }
    }
    fn tick(g) {}
"#;

#[test]
fn legacy_startup_hash_baseline() {
    let mut game = empty_match(LEGACY_SCRIPT, 123, 4);
    assert_eq!(game.state_hash(), 16086567708153595847);
    game.tick(&[]).unwrap();
    assert_eq!(game.state_hash(), 12008572019576937173);
}

#[test]
fn bomb_default_settings_replay_with_matching_startup_and_tick_hashes() {
    let entities = bomb_map(
        &[Vec3::new(0.0, 0.0, 24.0)],
        &[Vec3::new(800.0, 0.0, 24.0)],
        Vec3::new(400.0, 0.0, 24.0),
        false,
    );
    let make = || {
        test_match(
            BOMB_SCRIPT,
            &entities,
            &world_models(false),
            common::SyntheticWorld::default(),
            123,
        )
    };
    let mut first = make();
    let mut replay = make();
    assert_eq!(first.state_hash(), replay.state_hash());
    first.tick(&[]).unwrap();
    replay.tick(&[]).unwrap();
    assert_eq!(first.state_hash(), replay.state_hash());
}

fn settings(pairs: &[(&str, &str)]) -> MatchSettings {
    let mut result = MatchSettings::new();
    for (key, value) in pairs {
        result.set(*key, *value).unwrap();
    }
    result
}

fn try_game(
    script: &str,
    settings: MatchSettings,
    entities: &[Entity],
) -> ServerResult<ServerMatch> {
    let models = world_models(false);
    let world: Arc<dyn GameWorld> = Arc::new(SyntheticWorld::default());
    let brushes: Arc<dyn GameModels> = Arc::new(SyntheticModels::from_models(&models));
    ServerMatch::with_world_and_settings(
        ServerConfig {
            seed: 123,
            max_clients: 8,
            flags: ServerFlags {
                pure: false,
                cheats: false,
                instagib: false,
            },
        },
        world,
        brushes,
        entities,
        &models,
        Box::new(RhaiGametypeHost::compile(script)?),
        settings,
    )
}

fn startup_error(script: &str, settings: MatchSettings) -> String {
    match try_game(script, settings, &[]) {
        Ok(_) => panic!("expected startup failure"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn two_simultaneous_unmodified_bomb_matches_use_distinct_round_times() {
    let site = Vec3::new(1500.0, 0.0, 24.0);
    let entities = bomb_map(
        &[Vec3::new(0.0, 0.0, 24.0)],
        &[Vec3::new(800.0, 0.0, 24.0)],
        site,
        false,
    );
    let models = world_models(false);
    let make = |overrides| {
        test_match_with_settings(
            BOMB_SCRIPT,
            &entities,
            &models,
            SyntheticWorld::default(),
            123,
            overrides,
        )
    };
    let mut default = Harness::new(make(settings(&[("g_countdown_time", "0")])));
    let mut short = Harness::new(make(settings(&[
        ("g_countdown_time", "0"),
        ("g_bomb_roundtime", "45"),
    ])));
    assert_eq!(
        default.game.settings().get("g_bomb_roundtime"),
        Some(CvarValue::Float(60.0))
    );
    assert_eq!(
        short.game.settings().get("g_bomb_roundtime"),
        Some(CvarValue::Float(45.0))
    );
    let declaration = default
        .game
        .settings()
        .declaration("g_bomb_roundtime")
        .unwrap();
    assert_eq!(declaration.unit, "seconds");
    assert!(matches!(
        declaration.kind,
        CvarKind::Float { default: 60.0, .. }
    ));

    for game in [&mut default, &mut short] {
        game.add_human(0, "alpha", Team::Alpha);
        game.add_human(1, "beta", Team::Beta);
        game.tick();
        game.start_match();
    }
    for _ in 0..800 {
        default.tick();
        short.tick();
        if default.bomb_hud(0).round_state == "round" && short.bomb_hud(0).round_state == "round" {
            break;
        }
    }
    let long_clock = default.bomb_hud(0).clock_ms;
    let short_clock = short.bomb_hud(0).clock_ms;
    assert!((59984..=60000).contains(&long_clock), "{long_clock}");
    assert!((44984..=45000).contains(&short_clock), "{short_clock}");
    assert_eq!(long_clock - short_clock, 15000);
    for game in [&default, &short] {
        assert!(game.local(0).can_shoot);
        assert!(game.bomb_hud(0).can_shoot);
    }

    for _ in 0..5700 {
        if short.bomb_hud(0).round_state == "finished"
            || default.bomb_hud(0).round_state == "finished"
        {
            break;
        }
        default.tick();
        short.tick();
    }
    assert_eq!(short.bomb_hud(0).round_state, "finished");
    assert_eq!(
        default.bomb_hud(0).round_state,
        "round",
        "default={:?}; short={:?}; last default events={:?}",
        default.bomb_hud(0),
        short.bomb_hud(0),
        &default.events[default.events.len().saturating_sub(8)..]
    );
    assert!((14984..=15000).contains(&default.bomb_hud(0).clock_ms));
    assert!(default.local(0).can_shoot);
    assert!(default.bomb_hud(0).can_shoot);
    assert!(!short.local(0).can_shoot);
    assert!(!short.bomb_hud(0).can_shoot);
}

#[test]
fn effective_settings_are_canonical_sorted_and_hashed_by_type() {
    let entities = bomb_map(
        &[Vec3::new(0.0, 0.0, 24.0)],
        &[Vec3::new(800.0, 0.0, 24.0)],
        Vec3::new(400.0, 0.0, 24.0),
        false,
    );
    let a = try_game(
        BOMB_SCRIPT,
        settings(&[("g_bomb_roundtime", "45"), ("g_countdown_time", "1")]),
        &entities,
    )
    .unwrap();
    let b = try_game(
        BOMB_SCRIPT,
        settings(&[("g_countdown_time", "1.0"), ("g_bomb_roundtime", "45.000")]),
        &entities,
    )
    .unwrap();
    let c = try_game(
        BOMB_SCRIPT,
        settings(&[("g_bomb_roundtime", "46"), ("g_countdown_time", "1")]),
        &entities,
    )
    .unwrap();
    assert_eq!(a.state_hash(), b.state_hash());
    assert_ne!(a.state_hash(), c.state_hash());
    let keys: Vec<_> = a.settings().iter().map(|(key, _)| key).collect();
    assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));

    let script = |decl| {
        format!(
            r#"fn cvar_schema() {{ [{decl}] }}
               fn spawn_filter() {{ #{{ mode_tag: "type", team_based: false, spawn_pickups: false, max_players_in_team: 0 }} }}
               fn init(g) {{}}
               fn tick(g) {{}}"#
        )
    };
    let boolean = script(r##"#{key:"mode_value",type:"bool",unit:"flag","default":true}"##);
    let integer =
        script(r##"#{key:"mode_value",type:"int",unit:"count","default":1,min:0,max:2}"##);
    let a = try_game(&boolean, MatchSettings::new(), &[]).unwrap();
    let b = try_game(&integer, MatchSettings::new(), &[]).unwrap();
    assert_ne!(a.state_hash(), b.state_hash());
}

#[test]
fn typed_and_legacy_reads_agree_for_declared_mode_values() {
    let script = r#"
        fn cvar_schema() {
            [
                #{key:"mode_time",type:"float",unit:"seconds","default":2.5,min:0.1,max:10.0},
                #{key:"mode_count",type:"int",unit:"players","default":2,min:1,max:5},
                #{key:"mode_flag",type:"bool",unit:"flag","default":false}
            ]
        }
        fn spawn_filter(s) {
            if s.mode_time != 4.5 || s.mode_count != 3 || !s.mode_flag {
                throw "typed values unavailable before spawn";
            }
            #{mode_tag:"typed",team_based:false,spawn_pickups:false,max_players_in_team:0}
        }
        fn init(g) {
            if g.setting("mode_time") != 4.5 || g.cvar("mode_time") != "4.5" ||
               g.setting("mode_count") != 3 || g.cvar("mode_count") != "3" ||
               !g.setting("mode_flag") || g.cvar("mode_flag") != "1" {
                throw "typed and legacy values disagree";
            }
        }
        fn tick(g) {}
    "#;
    let game = try_game(
        script,
        settings(&[
            ("mode_time", "4.500"),
            ("mode_count", "3"),
            ("mode_flag", "on"),
        ]),
        &[],
    )
    .unwrap();
    assert_eq!(
        game.settings().get("mode_flag"),
        Some(CvarValue::Bool(true))
    );
}

#[test]
fn typed_settings_compose_with_admission_and_explicit_action_permissions() {
    let script = r#"
        fn cvar_schema() {
            [
                #{key:"mode_fire",type:"bool",unit:"flag","default":false},
                #{key:"mode_cap",type:"int",unit:"players","default":1,min:1,max:2},
                #{key:"mode_ceiling",type:"int",unit:"players","default":2,min:1,max:2}
            ]
        }
        fn spawn_filter(s) {
            #{mode_tag:"settings-rules",team_based:true,spawn_pickups:false,
              max_players_in_team:s.mode_ceiling}
        }
        fn init(g) { g.set_team_limit(g.setting("mode_cap")); }
        fn tick(g) {}
        fn on_player_joined(g, id) {
            if !g.is_spectator(id) {
                g.spawn_at(id, [id * 128.0, 0.0, 24.0], 0.0);
                g.give_weapon(id, "mg", 100);
                g.select_weapon(id, "mg");
            }
        }
        fn action_permissions(g, id) {
            let fire = g.setting("mode_fire");
            if (g.cvar("mode_fire") == "1") != fire {
                throw "typed and legacy rule reads disagree";
            }
            #{can_shoot:fire,can_ready:g.can_join_team(id,0),ready:false}
        }
        fn round_reset_epoch(g) { g.setting("mode_cap") }
        fn hud(g, id) { #{gametype:"freeplay",can_shoot:!g.setting("mode_fire")} }
    "#;
    for (fire, cap, allowed, second_team) in [
        ("false", "1", false, Team::Spectator),
        ("true", "2", true, Team::Alpha),
    ] {
        let game = try_game(
            script,
            settings(&[("mode_fire", fire), ("mode_cap", cap)]),
            &[],
        )
        .unwrap();
        let mut h = Harness::new(game);
        h.add_human(0, "first", Team::Alpha);
        h.add_human(1, "second", Team::Alpha);
        h.tick();
        assert_eq!(h.roster(0).team, Team::Alpha);
        assert_eq!(h.roster(1).team, second_team);
        assert!(h.local(0).can_ready);
        assert_eq!(h.local(0).can_shoot, allowed);
        assert_eq!(h.hud(0), GametypeHudWire::Freeplay { can_shoot: allowed });

        for _ in 0..100 {
            h.tick_with(&[(
                0,
                walk(0.0, 0.0),
                PlayerInput {
                    select: Some(qf_sim::combat::WeaponId::Machinegun),
                    fire: true,
                    ..PlayerInput::default()
                },
            )]);
        }
        let fired = h.events.iter().any(|event| {
            matches!(
                event,
                qf_protocol::NetGameEvent::Weapon(qf_sim::combat::WeaponEvent::Fired {
                    player: 0,
                    ..
                })
            )
        });
        assert_eq!(fired, allowed);
    }
}

#[test]
fn legacy_hook_overloads_still_select_the_original_zero_argument_hook() {
    let script = r#"
        fn cvar_schema(unused) { throw "not a declaration"; }
        fn spawn_filter() {
            #{mode_tag:"legacy",team_based:false,spawn_pickups:false,max_players_in_team:0}
        }
        fn spawn_filter(unused) { throw "not the legacy hook"; }
        fn init(g) {
            if g.cvar("g_bomb_roundtime") != "60" { throw "legacy defaults changed"; }
        }
        fn tick(g) {}
    "#;
    try_game(script, MatchSettings::new(), &[]).unwrap();
}

#[test]
fn nonlegacy_map_policy_is_hashed_even_without_filtered_entities() {
    let script = r#"
        fn spawn_filter() {
            #{mode_tag:"policy-hash",team_based:true,spawn_pickups:false,
              max_players_in_team:2 POLICY}
        }
        fn init(g) {}
        fn tick(g) {}
    "#;
    let legacy = script.replace(" POLICY", "");
    let explicit_team = script.replace(" POLICY", ",map_category:\"team\"");
    let explicit_duel = script.replace(" POLICY", ",map_category:\"duel\"");
    let legacy = try_game(&legacy, MatchSettings::new(), &[]).unwrap();
    let same = try_game(&explicit_team, MatchSettings::new(), &[]).unwrap();
    let duel = try_game(&explicit_duel, MatchSettings::new(), &[]).unwrap();
    assert_eq!(legacy.state_hash(), same.state_hash());
    assert_ne!(legacy.state_hash(), duel.state_hash());
}

#[test]
fn invalid_overrides_and_declarations_fail_before_spawn_policy() {
    let schema = |entries: &str| {
        r#"
            fn cvar_schema() { [DECLARATIONS] }
            fn spawn_filter(s) { throw "spawn policy ran"; }
            fn init(g) {}
            fn tick(g) {}
        "#
        .replace("DECLARATIONS", entries)
    };
    let int = r##"#{key:"mode_count",type:"int",unit:"players","default":2,min:1,max:4}"##;
    let float = r##"#{key:"mode_time",type:"float",unit:"seconds","default":2.0,min:0.1,max:4.0}"##;
    let boolean = r##"#{key:"mode_toggle",type:"bool",unit:"flag","default":true}"##;
    let script = schema(&format!("{int},{float},{boolean}"));
    for (key, value) in [
        ("unknown", "1"),
        ("g_allow_falldamage", "0"),
        ("mode_count", "1.5"),
        ("mode_count", "5"),
        ("mode_time", "NaN"),
        ("mode_time", "inf"),
        ("mode_time", "0.01"),
        ("mode_toggle", "sometimes"),
    ] {
        let error = startup_error(&script, settings(&[(key, value)]));
        assert!(error.contains(key), "{error}");
        assert!(!error.contains("spawn policy ran"), "{error}");
    }
    assert!(startup_error(&script, MatchSettings::new()).contains("spawn policy ran"));
    let mut duplicate = MatchSettings::new();
    duplicate.set("mode_count", "2").unwrap();
    assert!(
        duplicate
            .set("mode_count", "3")
            .unwrap_err()
            .to_string()
            .contains("duplicate")
    );

    for (entries, expected) in [
        (format!("{int},{int}"), "duplicate"),
        (
            r##"#{key:"g_instagib",type:"bool",unit:"flag","default":true}"##.into(),
            "duplicate",
        ),
        (
            r##"#{key:"g_allow_falldamage",type:"bool",unit:"flag","default":true}"##.into(),
            "read-only",
        ),
        (
            r##"#{key:"mode_bad",type:"int",unit:"players","default":7,min:1,max:4}"##.into(),
            "range",
        ),
        (
            r##"#{key:"mode_bad",type:"bool",unit:"flag","default":1}"##.into(),
            "boolean",
        ),
        (
            r##"#{key:"mode_bad",type:"float",unit:"s","default":1.0,min:0.0,max:2.0,maximum:3}"##
                .into(),
            "unknown",
        ),
    ] {
        let error = startup_error(&schema(&entries), MatchSettings::new());
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("spawn policy ran"), "{error}");
    }
    assert!(
        startup_error(FREEPLAY_SCRIPT, settings(&[("g_bomb_roundtime", "45")])).contains("unknown")
    );
}

#[test]
fn cli_rejects_malformed_and_duplicate_overrides() {
    let exe = env!("CARGO_BIN_EXE_qf-server");
    for (args, expected) in [
        (vec!["--cvar", "broken"], "KEY=VALUE"),
        (
            vec!["--cvar", "g_instagib=1", "--cvar", "g_instagib=0"],
            "duplicate",
        ),
        (
            vec![
                "--g-knockback-scale",
                "0.5",
                "--cvar",
                "g_knockback_scale=1",
            ],
            "duplicate",
        ),
    ] {
        let output = std::process::Command::new(exe)
            .arg("missing.bsp")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn engine_overrides_are_typed_visible_before_spawn_and_apply_to_the_match() {
    let script = r#"
        fn spawn_filter(s) {
            if !s.g_instagib || s.g_knockback_scale != 0.5 || s.g_self_knockback != -1.0 {
                throw "engine values missing before spawn";
            }
            #{mode_tag:"engine",team_based:false,spawn_pickups:true,max_players_in_team:0}
        }
        fn init(g) {
            if !g.setting("g_instagib") ||
               g.cvar("g_instagib") != "1" ||
               g.cvar("g_knockback_scale") != "0.5" ||
               g.cvar("g_self_knockback") != "-1.0" { throw "engine adapter mismatch"; }
        }
        fn tick(g) {}
    "#;
    let entities = [
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "item_health_small"), ("origin", "0 0 0")]),
    ];
    let game = try_game(
        script,
        settings(&[
            ("g_instagib", "yes"),
            ("g_knockback_scale", "0.5"),
            ("g_self_knockback", "-1"),
        ]),
        &entities,
    )
    .unwrap();
    assert!(game.flags().instagib);
    assert_eq!(
        game.frame(None).unwrap().replication.lump_visibility,
        vec![(1, false)],
        "instagib remains an operator mandate even when the script requests pickups"
    );
}

#[test]
fn operator_can_disable_a_seeded_instagib_flag_before_map_spawn() {
    let models = world_models(false);
    let entities = [
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "item_health_small"), ("origin", "0 0 0")]),
    ];
    let game = ServerMatch::with_world_and_settings(
        ServerConfig {
            seed: 123,
            max_clients: 8,
            flags: ServerFlags {
                pure: false,
                cheats: false,
                instagib: true,
            },
        },
        Arc::new(SyntheticWorld::default()),
        Arc::new(SyntheticModels::from_models(&models)),
        &entities,
        &models,
        Box::new(RhaiGametypeHost::compile(FREEPLAY_SCRIPT).unwrap()),
        settings(&[("g_instagib", "false")]),
    )
    .unwrap();
    assert!(!game.flags().instagib);
    assert_eq!(
        game.frame(None).unwrap().replication.lump_visibility,
        vec![(1, true)]
    );
}

#[test]
fn finite_extreme_legacy_knockback_scales_remain_valid() {
    let script = r#"
        fn spawn_filter(s) {
            if s.g_knockback_scale < 1000000000.0 || s.g_self_knockback > -1000000000.0 {
                throw "extreme scales missing from startup";
            }
            #{mode_tag:"scale",team_based:false,spawn_pickups:false,max_players_in_team:0}
        }
        fn init(g) {
            if g.setting("g_knockback_scale") < 1000000000.0 ||
               g.setting("g_self_knockback") > -1000000000.0 {
                throw "extreme scales missing from init";
            }
        }
        fn tick(g) {}
    "#;
    let mut input = MatchSettings::new();
    input
        .set("g_knockback_scale", format!("{:?}", f32::MAX))
        .unwrap();
    input
        .set("g_self_knockback", format!("{:?}", f32::MIN))
        .unwrap();
    let game = try_game(script, input, &[]).unwrap();
    assert_eq!(
        game.settings().get("g_knockback_scale"),
        Some(CvarValue::Float(f64::from(f32::MAX)))
    );
    assert_eq!(
        game.settings().get("g_self_knockback"),
        Some(CvarValue::Float(f64::from(f32::MIN)))
    );
}

const POLICY_SCRIPT: &str = r#"
    fn cvar_schema() {
        [
            #{key:"mode_cap",type:"int",unit:"players","default":2,min:1,max:5},
            #{key:"mode_duel",type:"bool",unit:"flag","default":false},
            #{key:"mode_stun",type:"bool",unit:"flag","default":false}
        ]
    }
    fn spawn_filter(s) {
        #{mode_tag:"policy",team_based:true,spawn_pickups:true,
          max_players_in_team:s.mode_cap,
          map_category:if s.mode_duel { "duel" } else { "team" },
          teammate_stun:s.mode_stun}
    }
    fn init(g) { this.hits = 0; }
    fn tick(g) {}
    fn on_player_joined(g, id) {
        if !g.is_spectator(id) {
            g.spawn_at(id, [id * 128.0, 0.0, 24.0], 0.0);
            g.set_health(id, 500.0);
            g.set_armor(id, 0.0);
            g.give_weapon(id, "eb", 10);
            g.select_weapon(id, "eb");
        }
    }
    fn on_damage(g, victim, attacker, amount, cause) { this.hits += 1; }
    fn hud(g, id) { #{gametype:"freeplay",can_shoot:this.hits == 0} }
"#;

#[test]
fn script_declares_map_category_and_team_cap_independently() {
    let entities = [
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "item_health_small"), ("notteam", "1")]),
        entity(&[("classname", "item_health_small"), ("notduel", "1")]),
    ];
    for (duel, cap, expected_visibility, second_team) in [
        ("false", "1", vec![(1, false), (2, true)], Team::Spectator),
        ("true", "2", vec![(1, true), (2, false)], Team::Alpha),
    ] {
        let game = try_game(
            POLICY_SCRIPT,
            settings(&[("mode_duel", duel), ("mode_cap", cap)]),
            &entities,
        )
        .unwrap();
        assert_eq!(
            game.frame(None).unwrap().replication.lump_visibility,
            expected_visibility
        );
        let mut h = Harness::new(game);
        h.add_human(0, "first", Team::Alpha);
        h.add_human(1, "second", Team::Alpha);
        h.tick();
        assert_eq!(h.roster(0).team, Team::Alpha);
        assert_eq!(h.roster(1).team, second_team);
    }
}

#[test]
fn teammate_stun_is_native_and_independent_of_delayed_health_policy() {
    for enabled in [false, true] {
        let game = try_game(
            POLICY_SCRIPT,
            settings(&[("mode_stun", if enabled { "true" } else { "false" })]),
            &[],
        )
        .unwrap();
        let mut h = Harness::new(game);
        h.add_human(0, "shooter", Team::Alpha);
        h.add_human(1, "target", Team::Alpha);
        h.tick();
        h.ticks(20);
        h.tick_with(&[(
            0,
            walk(0.0, 0.0),
            PlayerInput {
                fire: true,
                ..PlayerInput::default()
            },
        )]);
        assert_eq!(h.local(1).pmove.stats.stun, if enabled { 1000 } else { 0 });
        assert!(h.local(1).pmove.stats.knockback > 0);
        assert_eq!(h.local(1).health, 500);
        assert_eq!(h.hud(0), GametypeHudWire::Freeplay { can_shoot: true });
        h.tick();
        assert_eq!(h.local(1).health, 500);
        assert_eq!(h.hud(0), GametypeHudWire::Freeplay { can_shoot: false });
    }
}
