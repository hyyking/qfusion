mod common;

use common::{Harness, bomb_map, test_match, world_models};
use qf_math::Vec3;
use qf_server::gametype::BOMB_SCRIPT;
use qf_sim::combat::Team;

fn bomb_harness(attack_spawns: &[Vec3], defend_spawns: &[Vec3]) -> Harness {
    let entities = bomb_map(
        attack_spawns,
        defend_spawns,
        Vec3::new(0.0, 0.0, 24.0),
        false,
    );
    Harness::new(test_match(
        BOMB_SCRIPT,
        &entities,
        &world_models(false),
        common::SyntheticWorld::default(),
        0xB0FB,
    ))
}

fn start_warmup_match(h: &mut Harness) {
    h.command(0, "ready", "");
    h.tick();
    h.command(1, "ready", "");
    h.tick();
}

fn reach_pre_round(h: &mut Harness) {
    h.run_until(10_000, |h| {
        let hud = h.bomb_hud(0);
        hud.match_state == "playing" && hud.round_state == "pre"
    });
}

fn boxes_overlap(left: Vec3, right: Vec3) -> bool {
    let left_mins = left + Vec3::new(-16.0, -16.0, -24.0);
    let left_maxs = left + Vec3::new(16.0, 16.0, 40.0);
    let right_mins = right + Vec3::new(-16.0, -16.0, -24.0);
    let right_maxs = right + Vec3::new(16.0, 16.0, 40.0);
    (0..3).all(|axis| left_mins[axis] <= right_maxs[axis] && left_maxs[axis] >= right_mins[axis])
}

#[test]
fn spectator_and_initial_team_join_during_pre_round_spawn_for_the_round() {
    let mut h = bomb_harness(&[Vec3::new(900.0, 0.0, 24.0)], &[Vec3::new(0.0, 0.0, 24.0)]);
    h.add_human(0, "alpha", Team::Alpha);
    h.add_human(1, "beta", Team::Beta);
    h.tick();
    start_warmup_match(&mut h);
    reach_pre_round(&mut h);

    h.add_human(2, "spectator", Team::Spectator);
    h.tick();
    h.command(2, "join", "alpha");
    h.tick();

    let spectator_join = h.roster(2);
    assert_eq!(spectator_join.team, Team::Alpha);
    assert!(spectator_join.alive);
    assert!(spectator_join.pose.is_some());

    h.command(2, "spec", "");
    h.tick();
    assert_eq!(h.roster(2).team, Team::Spectator);

    h.command(2, "join", "beta");
    h.tick();
    let beta_join = h.roster(2);
    assert_eq!(beta_join.team, Team::Beta);
    assert!(beta_join.alive);

    h.add_human(3, "initial-alpha", Team::Alpha);
    h.tick();
    let initial_join = h.roster(3);
    assert_eq!(initial_join.team, Team::Alpha);
    assert!(initial_join.alive);
    assert!(initial_join.pose.is_some());

    h.run_until(10_000, |h| h.bomb_hud(0).round_state == "round");
    assert!(
        h.roster(2).alive,
        "connected spectator joiner is alive when pre-round ends"
    );
    assert!(
        h.roster(3).alive,
        "initial-team joiner is alive when pre-round ends"
    );
}

#[test]
fn uncapped_custom_gametype_receives_initial_team_in_on_player_joined_without_join_command() {
    let script = r#"
        fn spawn_filter() {
            #{ mode_tag: "initial-team-custom", team_based: true, spawn_pickups: false, max_players_in_team: 0 }
        }
        fn init(g) {}
        fn tick(g) {}
        fn on_player_joined(g, id) {
            g.spawn_at(id, [123.0, 0.0, 24.0], 0.0);
            g.emit("announcement", #{ text: "initial-team-aware" });
        }
        fn on_command(g, id, name, args) {
            g.emit("announcement", #{ text: "join-command" });
            false
        }
    "#;
    let entities = common::simple_map();
    let mut h = Harness::new(test_match(
        script,
        &entities,
        &world_models(false),
        common::SyntheticWorld::default(),
        0xCA57,
    ));

    h.add_human(0, "initial-alpha", Team::Alpha);
    h.tick();

    let joined = h.roster(0);
    assert_eq!(joined.team, Team::Alpha);
    assert!(joined.alive);
    let pose = joined.pose.expect("custom on_player_joined should spawn");
    assert_eq!(pose.origin, Vec3::new(123.0, 0.0, 24.0));
    let announcements = h
        .events
        .iter()
        .filter_map(common::announcement_text)
        .collect::<Vec<_>>();
    assert!(announcements.contains(&"initial-team-aware"));
    assert!(
        !announcements.contains(&"join-command"),
        "uncapped/custom initial-team joins must not be forced through a join command"
    );
}

#[test]
fn occupied_and_near_spawn_points_use_non_overlapping_player_aabbs() {
    let mut h = bomb_harness(
        &[Vec3::new(0.0, 0.0, 24.0), Vec3::new(20.0, 0.0, 24.0)],
        &[Vec3::new(900.0, 0.0, 24.0)],
    );
    h.add_human(0, "one", Team::Alpha);
    h.tick();
    h.add_human(1, "two", Team::Alpha);
    h.tick();

    let one = h.roster(0).pose.expect("first spawn pose").origin;
    let two = h.roster(1).pose.expect("second spawn pose").origin;
    assert!(
        !boxes_overlap(one, two),
        "live players must not overlap at {one:?} and {two:?}"
    );
}

#[test]
fn blocked_spawn_has_no_unsafe_fallback() {
    let entities = bomb_map(
        &[Vec3::new(0.0, 0.0, 24.0)],
        &[Vec3::new(900.0, 0.0, 24.0)],
        Vec3::new(900.0, 0.0, 24.0),
        false,
    );
    let blocked_world = common::SyntheticWorld::with_wall(
        Vec3::new(-100.0, -100.0, -100.0),
        Vec3::new(100.0, 100.0, 100.0),
    );
    let mut h = Harness::new(test_match(
        BOMB_SCRIPT,
        &entities,
        &world_models(false),
        blocked_world,
        0xB10C,
    ));

    h.add_human(0, "blocked", Team::Alpha);
    h.tick();

    assert!(
        !h.roster(0).alive,
        "a blocked spawn must not silently telefrag or overlap a solid location"
    );
    assert!(
        h.events
            .iter()
            .filter_map(common::announcement_text)
            .any(|text| text == "spawn_failed"),
        "a blocked spawn emits an explicit spawn-failure notification"
    );
}

#[test]
fn respawn_prefers_another_clear_unmodified_spawn() {
    let mut h = bomb_harness(
        &[Vec3::new(0.0, 0.0, 24.0), Vec3::new(200.0, 0.0, 24.0)],
        &[Vec3::new(900.0, 0.0, 24.0)],
    );
    h.add_human(0, "one", Team::Alpha);
    h.tick();
    h.add_human(1, "two", Team::Alpha);
    h.tick();

    let first = h.roster(0).pose.expect("first player spawn").origin;
    let second = h.roster(1).pose.expect("second player spawn").origin;
    assert_ne!(first, second);
    assert!(
        [Vec3::new(0.0, 0.0, 24.0), Vec3::new(200.0, 0.0, 24.0)].contains(&second),
        "the clear unmodified spawn is preferred over a nearby offset"
    );

    h.command(1, "suicide", "");
    h.tick();
    assert!(h.roster(1).alive);
    assert_eq!(
        h.roster(1).pose.expect("respawn pose").origin,
        second,
        "respawn excludes self and returns to the otherwise clear exact spawn"
    );
}

#[test]
fn floating_original_spawn_does_not_require_ground_support() {
    let mut entities = bomb_map(
        &[Vec3::new(0.0, 0.0, 200.0)],
        &[Vec3::new(900.0, 0.0, 24.0)],
        Vec3::new(0.0, 0.0, 24.0),
        false,
    );
    for spawn in &mut entities {
        if spawn.get("classname") == Some("team_ctf_betaspawn") {
            spawn
                .properties
                .push(("spawnflags".to_owned(), "1".to_owned()));
        }
    }

    let mut h = Harness::new(test_match(
        BOMB_SCRIPT,
        &entities,
        &world_models(false),
        common::SyntheticWorld::default(),
        0xF10A,
    ));
    h.add_human(0, "floating-alpha", Team::Alpha);
    h.tick();

    let joined = h.roster(0);
    assert_eq!(joined.team, Team::Alpha);
    assert!(joined.alive);
    let origin = joined.pose.expect("floating spawn pose").origin;
    assert_eq!((origin[0], origin[1]), (0.0, 0.0));
    assert!(origin[2] > 199.0 && origin[2] <= 200.0);
}

#[test]
fn occupied_raised_spawn_finds_a_supported_offset() {
    let mut h = bomb_harness(
        &[Vec3::new(0.0, 0.0, 200.0)],
        &[Vec3::new(900.0, 0.0, 24.0)],
    );
    h.add_human(0, "first", Team::Alpha);
    h.tick();
    h.add_human(1, "second", Team::Alpha);
    h.tick();

    let first = h.roster(0).pose.expect("first spawn").origin;
    let second = h.roster(1).pose.expect("second spawn").origin;
    assert!(h.roster(1).alive);
    assert!(!boxes_overlap(first, second));
    assert!(second[0].abs() >= 34.0 || second[1].abs() >= 34.0);
    assert!(second[2] < 30.0);
}

#[test]
fn offset_hull_sweep_does_not_accept_candidates_across_a_wall() {
    let entities = bomb_map(
        &[Vec3::new(0.0, 0.0, 24.0)],
        &[Vec3::new(900.0, 0.0, 24.0)],
        Vec3::new(0.0, 0.0, 24.0),
        false,
    );
    let walls = vec![
        common::Box3 {
            mins: Vec3::new(-200.0, -200.0, 0.0),
            maxs: Vec3::new(-17.0, 200.0, 100.0),
        },
        common::Box3 {
            mins: Vec3::new(17.0, -200.0, 0.0),
            maxs: Vec3::new(19.0, 200.0, 100.0),
        },
        common::Box3 {
            mins: Vec3::new(-200.0, 17.0, 0.0),
            maxs: Vec3::new(200.0, 19.0, 100.0),
        },
        common::Box3 {
            mins: Vec3::new(-200.0, -19.0, 0.0),
            maxs: Vec3::new(200.0, -17.0, 100.0),
        },
    ];
    let mut h = Harness::new(test_match(
        BOMB_SCRIPT,
        &entities,
        &world_models(false),
        common::SyntheticWorld { walls },
        0xA11C,
    ));
    h.add_human(0, "occupier", Team::Alpha);
    h.tick();
    assert!(h.roster(0).alive);
    h.add_human(1, "blocked-offset", Team::Alpha);
    h.tick();

    assert!(
        !h.roster(1).alive,
        "an offset behind an intervening wall must not be accepted"
    );
    assert!(
        h.events
            .iter()
            .filter_map(common::announcement_text)
            .any(|text| text == "spawn_failed"),
        "the wall-blocked offset case reports spawn failure"
    );
}

#[test]
fn full_explicit_initial_and_simultaneous_team_requests_leave_requesters_out_of_full_teams() {
    let mut h = bomb_harness(&[Vec3::new(900.0, 0.0, 24.0)], &[Vec3::new(0.0, 0.0, 24.0)]);
    for slot in 0..5 {
        h.add_human(slot, &format!("alpha-{slot}"), Team::Alpha);
        h.tick();
    }
    h.add_human(5, "spectator", Team::Spectator);
    h.tick();

    h.command(5, "join", "alpha");
    h.tick();
    assert_eq!(h.roster(5).team, Team::Spectator);

    h.command(5, "joinalpha", "");
    h.tick();
    assert_eq!(h.roster(5).team, Team::Spectator);

    h.command(0, "joinalpha", "");
    h.tick();
    assert_eq!(h.roster(0).team, Team::Alpha);

    h.command(0, "spec", "");
    h.tick();
    assert_eq!(h.roster(0).team, Team::Spectator);
    h.command(0, "join", "alpha");
    h.tick();
    assert_eq!(h.roster(0).team, Team::Alpha);

    h.add_human(6, "initial-alpha-full", Team::Alpha);
    h.add_human(7, "second-simultaneous-alpha", Team::Alpha);
    h.tick();
    assert_eq!(h.roster(6).team, Team::Spectator);
    assert!(
        h.events
            .iter()
            .filter_map(common::announcement_text)
            .any(|text| text == "Team Alpha is FULL"),
        "initial full-team rejection has explicit feedback"
    );
    assert_eq!(h.roster(7).team, Team::Spectator);
}

#[test]
fn full_beta_and_same_team_requests_are_handled_without_reassignment() {
    let mut h = bomb_harness(&[Vec3::new(900.0, 0.0, 24.0)], &[Vec3::new(0.0, 0.0, 24.0)]);
    for slot in 0..5 {
        h.add_human(slot, &format!("beta-{slot}"), Team::Beta);
        h.tick();
    }
    h.add_human(5, "spectator", Team::Spectator);
    h.tick();

    h.command(5, "join", "beta");
    h.tick();
    assert_eq!(h.roster(5).team, Team::Spectator);

    h.command(0, "joinbeta", "");
    h.tick();
    assert_eq!(h.roster(0).team, Team::Beta);

    h.command(0, "spec", "");
    h.tick();
    assert_eq!(h.roster(0).team, Team::Spectator);
    h.command(0, "spectate", "");
    h.tick();
    assert_eq!(h.roster(0).team, Team::Spectator);
}
