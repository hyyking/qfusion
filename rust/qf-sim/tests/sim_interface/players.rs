//! Scheduled players and the direct movement path driven by the same commands.

use qf_math::Vec3;
use qf_sim::entities::{MapEntities, MoverWorld, PushedPlayer};
use qf_sim::movement::player::StepError;
use qf_sim::movement::pmove::{PmTrace, PmoveWorld};
use qf_sim::movement::walk::WalkCommand;

use super::{Floor, command, ent};
use crate::support::{
    player_level::map,
    players::{Models, walker},
};

#[test]
fn ecs_movement_is_bit_identical_to_the_direct_path() {
    let (mut direct, mut direct_map) = (walker(), map());
    let mut ecs = map();
    ecs.set_movement_locked(false);
    ecs.set_player(0, walker());
    let mut touched_a_trigger = false;

    for tick in 0..600 {
        let time = (tick as i64 + 1) * 8;
        let command = command(tick);

        let poses = direct_map.mover_poses().to_vec();
        let solid = MoverWorld::new(&Floor, &Models, &poses);
        let mut touch = direct_map.player_touch(&Models, time);
        let outcome = direct
            .step_with_outcome(&solid, command, Some(&mut touch))
            .unwrap();
        direct_map.player_touched(&direct.touched, time);
        direct_map.step_movers(
            &Models,
            &Floor,
            time,
            Some(PushedPlayer {
                slot: None,
                state: &mut direct.state,
                ground_entity: direct.ground_entity,
            }),
        );
        let direct_events = direct_map.drain_events();

        ecs.push_input(0, command);
        ecs.tick_players(&Floor, &Models, time).unwrap();
        let moved = ecs.player(0).unwrap().clone();
        let ecs_events = ecs.drain_events();

        assert_eq!(moved.state, direct.state, "state at tick {tick}");
        assert_eq!(moved.events, direct.events, "events at tick {tick}");
        assert_eq!(moved.ground_entity, direct.ground_entity);
        assert_eq!(moved.touched, direct.touched);
        assert_eq!(moved.view_angles, direct.view_angles);
        assert_eq!(
            ecs.last_outcome(0),
            Some(&outcome),
            "outcome at tick {tick}"
        );
        assert_eq!(ecs_events, direct_events, "trigger events at tick {tick}");
        assert_eq!(ecs.mover_poses(), direct_map.mover_poses());
        touched_a_trigger |= !moved.events.is_empty();
    }
    assert!(touched_a_trigger, "the scene must exercise the jump pad");
    assert_eq!(ecs.tick(), 600);
}

#[test]
fn players_are_visited_in_slot_order_and_hash_ignores_insertion_order() {
    let mut a = map();
    let mut other = walker();
    other.state.origin[0] = 140.0;
    a.set_player(2, walker());
    a.set_player(0, other.clone());
    let mut b = map();
    b.set_player(0, other);
    b.set_player(2, walker());
    for tick in 0..50 {
        for map in [&mut a, &mut b] {
            map.push_input(0, command(tick));
            map.push_input(2, command(tick + 3));
            map.tick_players(&Floor, &Models, (tick as i64 + 1) * 8)
                .unwrap();
        }
    }
    assert_eq!(a.state_hash(), b.state_hash());
    let (first, second) = (a.player(0).unwrap().state, a.player(2).unwrap().state);
    assert_ne!(first, second);
    assert!(a.remove_player(2));
    assert!(a.player(2).is_none());
}

#[test]
fn slots_are_dense_and_stable() {
    let mut map = map();
    map.init_roster();
    assert_eq!(map.add_roster_player(qf_sim::combat::Team::Alpha), 0);
    assert_eq!(map.add_roster_player(qf_sim::combat::Team::Beta), 1);
    map.with_player_mut(0, |player| player.health = 42.0)
        .unwrap();
    assert_eq!(map.player_count(), 2);
    assert_eq!(map.get_player(0).unwrap().health, 42.0);
    assert_eq!(map.get_player(1).unwrap().team, qf_sim::combat::Team::Beta);
    assert!(map.get_player(2).is_none());
}

#[test]
fn spectator_team_updates_noclip_and_alive() {
    let mut map = map();
    map.init_roster();
    assert_eq!(map.add_roster_player(qf_sim::combat::Team::Spectator), 0);
    let spectator = map.get_player(0).unwrap();
    assert_eq!(spectator.team, qf_sim::combat::Team::Spectator);
    assert!(!spectator.alive);

    map.with_player_mut(0, |player| player.team = qf_sim::combat::Team::Alpha)
        .unwrap();
    assert_eq!(map.get_player(0).unwrap().team, qf_sim::combat::Team::Alpha);

    map.with_player_mut(0, |player| {
        player.team = qf_sim::combat::Team::Spectator;
        player.alive = true;
    })
    .unwrap();
    let spectator = map.get_player(0).unwrap();
    assert_eq!(spectator.team, qf_sim::combat::Team::Spectator);
    assert!(!spectator.alive);
}

#[test]
fn movement_starts_locked() {
    let mut map = map();
    map.init_roster();
    assert!(map.movement_locked());
    map.set_movement_locked(false);
    assert!(!map.movement_locked());
}

#[test]
fn next_player_uses_refreshed_pose_cache_after_mover_toggle() {
    let lump = [
        ent(&[("classname", "worldspawn"), ("gravity", "800")]),
        ent(&[
            ("classname", "trigger_once"),
            ("model", "*1"),
            ("origin", "-64 0 24"),
            ("target", "wall"),
        ]),
        ent(&[
            ("classname", "func_wall"),
            ("model", "*3"),
            ("origin", "0 0 24"),
            ("targetname", "wall"),
            ("spawnflags", "4"),
        ]),
    ];
    let mut map = MapEntities::spawn(&lump, &Models);
    let mut player0 = walker();
    player0.state.origin = Vec3::new(-120.0, -48.0, 24.0);
    player0.state.velocity = Vec3::new(320.0, 0.0, 0.0);
    let mut player1 = walker();
    player1.state.origin = Vec3::new(-120.0, 48.0, 24.0);
    player1.state.velocity = Vec3::new(320.0, 0.0, 0.0);
    map.set_player(0, player0);
    map.set_player(1, player1);
    let command = WalkCommand {
        forward: 1.0,
        ..WalkCommand::default()
    };

    for tick in 0..160 {
        map.push_input(0, command);
        map.push_input(1, command);
        map.tick_players(&Floor, &Models, (tick as i64 + 1) * 8)
            .unwrap();
    }

    assert!(
        map.mover_poses().is_empty(),
        "the func_wall should be inactive after Player 0 triggers it"
    );
    assert!(
        map.player(1).unwrap().state.origin[0] > 64.0,
        "Player 1 collided with stale func_wall poses: x={}",
        map.player(1).unwrap().state.origin[0]
    );
}

#[test]
fn walking_players_collide_with_octagonal_bodies() {
    let mut map = map();
    let mut moving = walker();
    moving.state.origin = Vec3::new(-34.0, 0.0, 24.0);
    moving.state.velocity = Vec3::new(320.0, 0.0, 0.0);
    let mut blocking = walker();
    blocking.state.origin = Vec3::new(0.0, 0.0, 24.0);
    map.set_player(0, moving);
    map.set_player(1, blocking);

    map.push_input(0, WalkCommand::default());
    map.tick_players(&Floor, &Models, 8).unwrap();

    let moved = map.player(0).unwrap();
    assert!(
        moved.state.origin[0] <= -32.0,
        "player passed through body at x={}",
        moved.state.origin[0]
    );
    let blocker = map.player(1).unwrap();
    assert_eq!(blocker.state.origin[0], 0.0);
    assert_eq!(blocker.state.origin[1], 0.0);
    assert!((blocker.state.origin[2] - 24.0).abs() < 0.01);
}

#[test]
fn non_finite_input_is_reported_without_moving() {
    let mut map = map();
    map.set_player(0, walker());
    let before = map.player(0).unwrap().state;
    map.push_input(
        0,
        WalkCommand {
            forward: f32::NAN,
            ..WalkCommand::default()
        },
    );
    assert_eq!(
        map.tick_players(&Floor, &Models, 8),
        Err(StepError::NonFiniteInput)
    );
    assert_eq!(map.player(0).unwrap().state, before);
}

#[test]
fn roster_mutations_and_physics_share_one_player_state() {
    let mut map = map();
    map.init_roster();
    let slot = map.add_roster_player(qf_sim::combat::Team::Beta);
    assert!(map.get_player(slot).unwrap().health == 0.0);
    map.with_player_mut(slot, |player| {
        player.alive = true;
        player.health = 75.0;
        player.origin = Vec3::new(12.0, 34.0, 56.0);
        player.yaw = 90.0;
        player
            .inventory
            .give_weapon(qf_sim::combat::WeaponId::RocketLauncher, 7);
        player.stats.insert("rounds".to_owned(), 3);
    })
    .unwrap();
    map.set_noclip(0, true);
    map.push_input(
        0,
        WalkCommand {
            forward: 1.0,
            ..WalkCommand::default()
        },
    );

    map.tick_players(&Floor, &Models, 8).unwrap();

    let snapshot = map.get_player(slot).unwrap();
    let physics = map.player(0).unwrap();
    assert_eq!(snapshot.origin, physics.state.origin);
    assert_eq!(snapshot.velocity, physics.state.velocity);
    assert_eq!(snapshot.yaw, physics.view_angles.yaw);
    assert_eq!(snapshot.pitch, physics.view_angles.pitch);
    assert_eq!(snapshot.health, 75.0);
    assert_eq!(snapshot.stats.get("rounds"), Some(&3));
    assert_eq!(
        snapshot
            .inventory
            .ammo(qf_sim::combat::WeaponId::RocketLauncher),
        map.inventory(0)
            .unwrap()
            .ammo(qf_sim::combat::WeaponId::RocketLauncher)
    );
}

#[test]
fn generic_los_filters_and_sorts_players_in_three_dimensions() {
    struct Clear;
    impl PmoveWorld for Clear {
        fn trace(&self, _: Vec3, _: Vec3, _: Vec3, end: Vec3, _: u32) -> PmTrace {
            PmTrace::miss(end)
        }
        fn point_contents(&self, _: Vec3) -> u32 {
            0
        }
    }

    let mut map = MapEntities::spawn(&[], &Models);
    map.set_movement_locked(false);
    for slot in [5, 1, 3] {
        map.set_player(slot, walker());
    }
    map.set_player_motion(5, Vec3::new(6.0, 8.0, 0.0), Vec3::ZERO, 0.0, 0.0);
    map.set_player_motion(1, Vec3::ZERO, Vec3::ZERO, 0.0, 0.0);
    map.set_player_motion(3, Vec3::new(0.0, 0.0, 10.1), Vec3::ZERO, 0.0, 0.0);
    map.with_player_mut(usize::from(5_u8), |player| {
        player.team = qf_sim::combat::player::Team::Beta
    });
    map.with_player_mut(usize::from(1_u8), |player| {
        player.team = qf_sim::combat::player::Team::Alpha
    });
    map.set_alive(1, false);
    map.set_noclip(3, true);

    let clear = Clear;
    let all = map.players_in_los_radius(&clear, &Models, Vec3::ZERO, 10.0, None);
    assert_eq!(all, vec![5]);
    let beta = map.players_in_los_radius(
        &clear,
        &Models,
        Vec3::ZERO,
        10.0,
        Some(qf_sim::combat::player::Team::Beta),
    );
    assert_eq!(beta, vec![5]);
    assert!(
        map.players_in_los_radius(&clear, &Models, Vec3::ZERO, -1.0, None)
            .is_empty()
    );
    assert!(
        map.players_in_los_radius(&clear, &Models, Vec3::ZERO, f32::NAN, None)
            .is_empty()
    );
}

#[test]
fn movement_lock_restores_each_player_stats_and_handles_new_players() {
    let mut map = map();
    map.set_movement_locked(false);
    let mut first = walker();
    first.state.stats.max_speed = 411;
    first.state.stats.jump_speed = 301;
    first.state.stats.features = 0x1234;
    let first_stats = first.state.stats;
    map.set_player(0, first);

    map.set_movement_locked(true);
    let locked = map.player(0).unwrap().state.stats;
    assert_eq!(locked.features, 0);
    assert_eq!(locked.no_user_control, 1);
    assert_eq!(locked.max_speed, 0);
    map.set_movement_locked(true);
    assert_eq!(map.player(0).unwrap().state.stats, locked);

    let mut second = walker();
    second.state.stats.max_speed = 275;
    second.state.stats.features = 0x4321;
    let second_stats = second.state.stats;
    map.set_player(1, second);
    assert_eq!(map.player(1).unwrap().state.stats.features, 0);

    map.set_movement_locked(false);
    assert_eq!(map.player(0).unwrap().state.stats, first_stats);
    assert_eq!(map.player(1).unwrap().state.stats, second_stats);
}
