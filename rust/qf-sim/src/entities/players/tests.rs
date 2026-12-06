use bevy_ecs::change_detection::DetectChanges;
use bevy_ecs::prelude::World;
use bevy_ecs::system::RunSystemOnce;
use qf_math::Vec3;

use crate::combat::player::START_HEALTH;
use crate::combat::{Inventory, Team, WeaponId};
use crate::movement::player::{NOCLIP_SPEED, StepError, TICK_DURATION};
use crate::movement::pmove::{CONTENTS_BODY, PmTrace, PmoveWorld};
use crate::movement::walk::WalkCommand;

use super::super::components::{Alive, Damageable, Hitbox, Slot, WeaponReaction};
use super::super::replication::TeleportSeq;
use super::collision::{PLAYER_ENTITY_BASE, PlayerBody, PlayerWorld, trace_player_body};
use super::{
    Cmd, Fault, HasNoclipPlayers, Health, LastTick, MovementLock, Noclip, PlayerStats,
    SLOT_CAPACITY, SlotIndex, TeamC, Walker, add_roster_player, default_walker, entity_of,
    roster_entity, set_movement_lock, spawn, spawn_preserving_teleport, step_noclip_players,
};

struct EmptyWorld;

impl PmoveWorld for EmptyWorld {
    fn trace(&self, _start: Vec3, _mins: Vec3, _maxs: Vec3, end: Vec3, _mask: u32) -> PmTrace {
        PmTrace::miss(end)
    }

    fn point_contents(&self, _point: Vec3) -> u32 {
        0
    }
}

fn body() -> PlayerBody {
    PlayerBody {
        entity: PLAYER_ENTITY_BASE,
        origin: Vec3::ZERO,
        mins: Vec3::new(-16.0, -16.0, -24.0),
        maxs: Vec3::new(16.0, 16.0, 40.0),
    }
}

#[test]
fn player_body_uses_legacy_octagonal_hull() {
    let hit = trace_player_body(
        body(),
        Vec3::new(0.0, -50.0, 8.0),
        Vec3::ZERO,
        Vec3::ZERO,
        Vec3::new(0.0, 50.0, 8.0),
    );
    assert!(hit.fraction < 1.0);
    assert_eq!(hit.plane_normal, -Vec3::Y);

    let corner = trace_player_body(
        body(),
        Vec3::new(-50.0, -50.0, 8.0),
        Vec3::ZERO,
        Vec3::ZERO,
        Vec3::new(50.0, 50.0, 8.0),
    );
    assert!(corner.fraction < 1.0);
    assert!(
        corner.plane_normal.x.abs() > 0.7 && corner.plane_normal.y.abs() > 0.7,
        "{:?}",
        corner.plane_normal
    );
}

#[test]
fn player_world_blocks_other_bodies_only_for_body_masks() {
    let empty = EmptyWorld;
    let mut bodies = [None; SLOT_CAPACITY];
    bodies[0] = Some(body());
    let world = PlayerWorld {
        world: &empty,
        bodies: &bodies,
    };
    let start = Vec3::new(50.0, 0.0, 8.0);
    let end = Vec3::new(-50.0, 0.0, 8.0);
    let block = world.trace(start, Vec3::ZERO, Vec3::ZERO, end, CONTENTS_BODY);
    assert!(block.fraction < 1.0);
    assert_eq!(block.entity, PLAYER_ENTITY_BASE);
    assert!(world.is_player_entity(block.entity));

    assert_eq!(
        world
            .trace(start, Vec3::ZERO, Vec3::ZERO, end, CONTENTS_BODY >> 1)
            .fraction,
        1.0
    );
}

#[test]
fn noclip_stream_preserves_index_membership_and_change_detection() {
    let mut world = World::new();
    for slot in [11, 9, 7, 5, 4, 3, 1] {
        spawn(&mut world, slot, default_walker().0);
    }
    let unindexed = entity_of(&mut world, 11).unwrap();
    let mismatched = entity_of(&mut world, 9).unwrap();
    let walking = entity_of(&mut world, 7).unwrap();
    let idle = entity_of(&mut world, 5).unwrap();
    let invalid = entity_of(&mut world, 4).unwrap();
    let stale = entity_of(&mut world, 3).unwrap();
    let first = entity_of(&mut world, 1).unwrap();
    let replacement = world.despawn_no_free(stale).unwrap();
    world.spawn_at(replacement, Slot(3)).unwrap();
    spawn(&mut world, 3, default_walker().0);

    let command = Cmd(WalkCommand {
        forward: 1.0,
        ..Default::default()
    });
    for entity in [unindexed, mismatched, replacement, first] {
        world.entity_mut(entity).insert((command, Noclip(true)));
    }
    world.entity_mut(mismatched).insert(Slot(8));
    world.entity_mut(walking).insert(command);
    world.entity_mut(idle).insert(Noclip(true));
    world.entity_mut(invalid).insert((
        Noclip(true),
        Cmd(WalkCommand {
            forward: f32::NAN,
            ..Default::default()
        }),
    ));
    let outcome = default_walker()
        .0
        .step_with_outcome(&EmptyWorld, WalkCommand::default(), None)
        .unwrap();
    world.entity_mut(mismatched).insert(LastTick(Some(outcome)));
    {
        let mut index = world.resource_mut::<SlotIndex>();
        index.0[11] = None;
        index.0[3] = Some(stale);
        index.0[2] = Some(first);
    }
    world.insert_resource(Fault::default());
    world.clear_trackers();

    world.run_system_once(step_noclip_players).unwrap();

    let distance = NOCLIP_SPEED * TICK_DURATION.as_secs_f32();
    assert!((world.get::<Walker>(first).unwrap().0.state.origin.x - 2.0 * distance).abs() < 1e-4);
    assert!((world.get::<Walker>(mismatched).unwrap().0.state.origin.x - distance).abs() < 1e-4);
    for entity in [unindexed, replacement, walking, idle, invalid] {
        assert_eq!(
            world.get::<Walker>(entity).unwrap().0.state.origin,
            Vec3::ZERO
        );
        assert!(
            !world
                .entity(entity)
                .get_ref::<Walker>()
                .unwrap()
                .is_changed()
        );
    }
    assert!(
        world
            .entity(first)
            .get_ref::<Walker>()
            .unwrap()
            .is_changed()
    );
    assert!(
        world
            .entity(mismatched)
            .get_ref::<Walker>()
            .unwrap()
            .is_changed()
    );
    assert!(world.get::<LastTick>(mismatched).unwrap().0.is_none());
    assert!(
        world
            .entity(mismatched)
            .get_ref::<LastTick>()
            .unwrap()
            .is_changed()
    );
    assert_eq!(world.resource::<Fault>().0, Some(StepError::NonFiniteInput));

    world.resource_mut::<MovementLock>().0 = true;
    world.clear_trackers();
    world.run_system_once(step_noclip_players).unwrap();
    assert!((world.get::<Walker>(first).unwrap().0.state.origin.x - 2.0 * distance).abs() < 1e-4);
    assert!(
        !world
            .entity(first)
            .get_ref::<Walker>()
            .unwrap()
            .is_changed()
    );
}

#[test]
fn repairing_a_missing_command_preserves_live_player_components() {
    let mut world = World::new();
    spawn(&mut world, 7, default_walker().0);
    let entity = entity_of(&mut world, 7).unwrap();
    assert_eq!(world.get::<TeamC>(entity), Some(&TeamC(Team::Alpha)));
    assert_eq!(world.get::<Health>(entity), Some(&Health(START_HEALTH)));
    assert_eq!(world.get::<Alive>(entity), Some(&Alive(true)));
    assert_eq!(world.get::<Damageable>(entity), Some(&Damageable(true)));

    let mut inventory = Inventory::default();
    inventory.give_weapon(WeaponId::RocketLauncher, 17);
    let stats = PlayerStats(std::collections::BTreeMap::from([("score".to_owned(), 8)]));
    let reaction = WeaponReaction {
        knockback_timer: Some(125),
        ..Default::default()
    };
    world.entity_mut(entity).insert((
        TeamC(Team::Beta),
        Health(27.5),
        inventory.clone(),
        stats.clone(),
        reaction.clone(),
    ));
    world.entity_mut(entity).remove::<Cmd>();

    let mut replacement = default_walker().0;
    replacement.state.origin = Vec3::new(90.0, -20.0, 35.0);
    replacement.state.mins = Vec3::new(-12.0, -13.0, -14.0);
    replacement.state.maxs = Vec3::new(12.0, 13.0, 25.0);
    let state = replacement.state;
    spawn(&mut world, 7, replacement);

    assert_eq!(entity_of(&mut world, 7), Some(entity));
    assert_eq!(world.get::<Cmd>(entity), Some(&Cmd::default()));
    assert_eq!(world.get::<TeamC>(entity), Some(&TeamC(Team::Beta)));
    assert_eq!(world.get::<Health>(entity), Some(&Health(27.5)));
    assert_eq!(world.get::<Inventory>(entity), Some(&inventory));
    assert_eq!(world.get::<PlayerStats>(entity), Some(&stats));
    assert_eq!(world.get::<WeaponReaction>(entity), Some(&reaction));
    assert_eq!(world.get::<Walker>(entity).unwrap().0.state, state);
    assert_eq!(
        world.get::<Hitbox>(entity),
        Some(&Hitbox {
            origin: state.origin,
            mins: state.mins,
            maxs: state.maxs,
        })
    );
}

#[test]
fn replacement_teleport_policy_and_locked_stats_are_preserved() {
    let mut world = World::new();
    spawn(&mut world, 5, default_walker().0);
    let entity = entity_of(&mut world, 5).unwrap();
    world.entity_mut(entity).insert(TeleportSeq(u8::MAX));
    set_movement_lock(&mut world, true);

    let mut player = default_walker().0;
    player.state.stats.features = 0x1234;
    player.state.stats.max_speed = 311;
    spawn_preserving_teleport(&mut world, 5, player.clone());

    assert_eq!(world.get::<TeleportSeq>(entity).unwrap().0, u8::MAX);
    let locked = world.get::<Walker>(entity).unwrap().0.state.stats;
    assert_eq!(locked.features, 0);
    assert_eq!(locked.no_user_control, 1);
    assert_eq!(locked.max_speed, 0);
    set_movement_lock(&mut world, false);
    assert_eq!(
        world.get::<Walker>(entity).unwrap().0.state.stats,
        player.state.stats
    );

    set_movement_lock(&mut world, true);
    player.state.stats.max_speed = 330;
    let normal_stats = player.state.stats;
    spawn(&mut world, 5, player);

    assert_eq!(world.get::<TeleportSeq>(entity), Some(&TeleportSeq(0)));
    let locked = world.get::<Walker>(entity).unwrap().0.state.stats;
    assert_eq!(locked.max_speed, 0);
    set_movement_lock(&mut world, false);
    assert_eq!(
        world.get::<Walker>(entity).unwrap().0.state.stats,
        normal_stats
    );
}

#[test]
fn roster_overrides_survive_walk_state_replacement() {
    let mut world = World::new();
    let slot = add_roster_player(&mut world, Team::Spectator);
    let entity = roster_entity(&world, slot).unwrap();
    spawn_preserving_teleport(&mut world, slot as u8, default_walker().0);

    assert_eq!(roster_entity(&world, slot), Some(entity));
    assert_eq!(world.get::<TeamC>(entity), Some(&TeamC(Team::Spectator)));
    assert_eq!(world.get::<Alive>(entity), Some(&Alive(false)));
    assert_eq!(world.get::<Damageable>(entity), Some(&Damageable(false)));
    assert_eq!(world.get::<Health>(entity), Some(&Health(0.0)));
    assert_eq!(world.get::<Noclip>(entity), Some(&Noclip(true)));
    assert!(world.resource::<HasNoclipPlayers>().0);
}
