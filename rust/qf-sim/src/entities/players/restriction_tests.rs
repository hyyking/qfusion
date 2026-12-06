use bevy_ecs::change_detection::DetectChanges;

use super::super::components::Damageable;
use super::super::replication::{FiringLaser, TeleportSeq};
use super::{MovementRestriction, Noclip, Walker, roster_entity};
use crate::combat::Team;
use crate::movement::pmove::{PMFEAT_DASH, PMFEAT_JUMP, PMFEAT_WALLJUMP};
use crate::test_support::weapon_map::{map, walker};

#[test]
fn actor_restriction_assigns_speed_and_restores_live_reaction_timers() {
    let mut map = map();
    let mut player = walker(0.0);
    player.state.stats.max_speed = 60;
    player.state.stats.knockback = 60;
    player.state.stats.stun = 90;
    let original = player.state.stats;
    map.set_player(0, player);
    let entity = roster_entity(&map.world, 0).unwrap();
    let teleport = map.world.get::<TeleportSeq>(entity).unwrap().0;
    let original_hash = map.state_hash();
    let hundred = MovementRestriction::LEGACY;
    let eighty = MovementRestriction::new(80).unwrap();

    map.world.clear_trackers();
    map.set_player_movement_restriction(0, Some(hundred));
    let stats = map.player(0).unwrap().state.stats;
    assert_eq!(stats.max_speed, 100, "the selected speed is not a minimum");
    assert_eq!(stats.dash_speed, 0);
    assert_eq!(
        stats.features & (PMFEAT_JUMP | PMFEAT_DASH | PMFEAT_WALLJUMP),
        0
    );
    assert_eq!(
        map.iter_player_movement_backups().collect::<Vec<_>>(),
        [(0, original)]
    );
    assert_eq!(map.world.get::<TeleportSeq>(entity).unwrap().0, teleport);

    map.world.clear_trackers();
    map.set_player_movement_restriction(0, Some(hundred));
    assert!(
        !map.world
            .entity(entity)
            .get_ref::<Walker>()
            .unwrap()
            .is_changed()
    );
    map.set_player_movement_restriction(0, Some(eighty));
    assert_eq!(map.player(0).unwrap().state.stats.max_speed, 80);
    assert_eq!(
        map.iter_player_movement_backups().collect::<Vec<_>>(),
        [(0, original)]
    );
    {
        let mut walker = map.world.get_mut::<Walker>(entity).unwrap();
        walker.0.state.stats.knockback = 17;
        walker.0.state.stats.stun = 23;
    }
    map.set_player_movement_restriction(0, None);
    let mut restored = original;
    restored.knockback = 17;
    restored.stun = 23;
    assert_eq!(map.player(0).unwrap().state.stats, restored);
    assert_eq!(map.world.get::<TeleportSeq>(entity).unwrap().0, teleport);
    assert_eq!(map.iter_player_movement_backups().count(), 0);
    assert_ne!(map.state_hash(), original_hash);
}

#[test]
fn equal_stats_still_mark_walker_changed_on_restriction_transitions() {
    let mut map = map();
    let mut player = walker(0.0);
    player.state.stats.features &= !(PMFEAT_JUMP | PMFEAT_DASH | PMFEAT_WALLJUMP);
    player.state.stats.max_speed = 100;
    player.state.stats.dash_speed = 0;
    map.set_player(0, player);
    let entity = roster_entity(&map.world, 0).unwrap();

    map.world.clear_trackers();
    map.set_player_movement_restriction(0, Some(MovementRestriction::LEGACY));
    assert!(
        map.world
            .entity(entity)
            .get_ref::<Walker>()
            .unwrap()
            .is_changed()
    );
    map.world.clear_trackers();
    map.set_player_movement_restriction(0, Some(MovementRestriction::LEGACY));
    assert!(
        !map.world
            .entity(entity)
            .get_ref::<Walker>()
            .unwrap()
            .is_changed()
    );
    map.set_player_movement_restriction(0, None);
    assert!(
        map.world
            .entity(entity)
            .get_ref::<Walker>()
            .unwrap()
            .is_changed()
    );
}

#[test]
fn hard_lock_and_restriction_are_independent_in_both_orders() {
    for hard_first in [false, true] {
        let mut map = map();
        let mut player = walker(0.0);
        player.state.stats.max_speed = 60;
        let original = player.state.stats;
        map.set_player(0, player);
        let restriction = Some(MovementRestriction::new(80).unwrap());
        if hard_first {
            map.set_movement_locked(true);
            map.set_player_movement_restriction(0, restriction);
        } else {
            map.set_player_movement_restriction(0, restriction);
            map.set_movement_locked(true);
        }
        let hard = map.player(0).unwrap().state.stats;
        assert_eq!((hard.max_speed, hard.features, hard.dash_speed), (0, 0, 0));
        assert!(hard.no_user_control > 0);
        map.set_movement_locked(false);
        assert_eq!(map.player(0).unwrap().state.stats.max_speed, 80);
        map.set_player_movement_restriction(0, None);
        assert_eq!(map.player(0).unwrap().state.stats, original);

        map.set_player_movement_restriction(0, restriction);
        map.set_movement_locked(true);
        map.set_player_movement_restriction(0, None);
        assert_eq!(map.player(0).unwrap().state.stats.max_speed, 0);
        map.set_movement_locked(false);
        assert_eq!(map.player(0).unwrap().state.stats, original);
    }
}

#[test]
fn removed_actor_cannot_leave_a_backup_for_a_reused_slot() {
    let mut map = map();
    let mut first = walker(0.0);
    first.state.stats.max_speed = 60;
    map.set_player(3, first);
    map.set_player_movement_restriction(3, Some(MovementRestriction::LEGACY));
    assert!(map.remove_player(3));
    let mut replacement = walker(64.0);
    replacement.state.stats.max_speed = 47;
    map.set_player(3, replacement);
    assert_eq!(map.iter_player_movement_backups().count(), 0);
    map.set_player_movement_restriction(3, Some(MovementRestriction::new(80).unwrap()));
    assert_eq!(map.player(3).unwrap().state.stats.max_speed, 80);
    map.set_player_movement_restriction(3, None);
    assert_eq!(map.player(3).unwrap().state.stats.max_speed, 47);
}

#[test]
fn replacement_reapplies_the_restriction_without_replacing_its_backup() {
    for hard_locked in [false, true] {
        let mut map = map();
        let mut first = walker(0.0);
        first.state.stats.max_speed = 60;
        map.set_player(3, first);
        map.set_player_movement_restriction(3, Some(MovementRestriction::new(80).unwrap()));
        if hard_locked {
            map.set_movement_locked(true);
        }
        let mut replacement = walker(64.0);
        replacement.state.stats.max_speed = 47;
        map.set_player(3, replacement);
        if hard_locked {
            assert_eq!(map.player(3).unwrap().state.stats.max_speed, 0);
            map.set_movement_locked(false);
        }
        assert_eq!(map.player(3).unwrap().state.stats.max_speed, 80);
        map.set_player_movement_restriction(3, None);
        assert_eq!(map.player(3).unwrap().state.stats.max_speed, 60);
    }
}

#[test]
fn sim_hash_distinguishes_saved_stats_hidden_by_the_same_restriction() {
    let mut first = map();
    let mut second = map();
    for (map, speed) in [(&mut first, 40), (&mut second, 60)] {
        let mut player = walker(0.0);
        player.state.stats.max_speed = speed;
        map.set_player(0, player);
        map.set_player_movement_restriction(0, Some(MovementRestriction::new(80).unwrap()));
    }
    assert_eq!(
        first.player(0).unwrap().state.stats,
        second.player(0).unwrap().state.stats
    );
    assert_eq!(
        first.state_hash_without_movement_backups(),
        second.state_hash_without_movement_backups()
    );
    assert_ne!(first.state_hash(), second.state_hash());
}

#[test]
fn noclip_presence_preserves_spectator_damageability_and_laser_clearing() {
    let mut map = map();
    map.set_player(0, walker(0.0));
    let entity = roster_entity(&map.world, 0).unwrap();
    map.world.entity_mut(entity).insert(FiringLaser(true));
    map.set_noclip(0, true);
    assert!(map.noclip(0));
    assert_eq!(
        map.world.get::<Damageable>(entity),
        Some(&Damageable(false))
    );
    assert_eq!(
        map.world.get::<FiringLaser>(entity),
        Some(&FiringLaser(false))
    );

    map.world.clear_trackers();
    map.set_noclip(0, true);
    assert!(
        !map.world
            .entity(entity)
            .get_ref::<Noclip>()
            .unwrap()
            .is_changed()
    );
    assert!(
        !map.world
            .entity(entity)
            .get_ref::<Damageable>()
            .unwrap()
            .is_changed()
    );
    assert!(
        !map.world
            .entity(entity)
            .get_ref::<Walker>()
            .unwrap()
            .is_changed()
    );
    map.with_player_mut(0, |player| player.team = Team::Spectator)
        .unwrap();
    assert!(map.noclip(0));
    map.with_player_mut(0, |player| player.team = Team::Beta)
        .unwrap();
    assert!(!map.noclip(0));
    assert_eq!(
        map.world.get::<Damageable>(entity),
        Some(&Damageable(false))
    );
    map.set_alive(0, true);
    assert_eq!(map.world.get::<Damageable>(entity), Some(&Damageable(true)));
}
