use bevy_ecs::change_detection::DetectChanges;
use bevy_ecs::prelude::Query;
use bevy_ecs::system::SystemState;

use crate::combat::firing::CombatTarget;
use crate::combat::{Inventory, PlayerInput, Team, WeaponEvent, WeaponId};
use crate::entities::components::{Alive, Damageable, Health, Knockback, Slot};
use crate::entities::players::{LastTick, SlotIndex, TeamC};
use crate::test_support::{
    empty::EmptyWorld as Models,
    floor::Floor,
    weapon_map::{armed, fire, map, walker},
};

use super::fire::{collect_target_order, fill_target_bounds};
use super::{TargetQuery, WeaponCmd};

#[test]
fn indexed_shooters_preserve_event_order_and_change_ticks() {
    let mut map = map();
    for slot in [11, 9, 6, 4, 1] {
        let mut player = walker(0.0);
        player.state.origin.y = f32::from(slot) * 100.0;
        map.set_player(slot, player);
    }
    let idle = super::super::players::entity_of(&mut map.world, 11).unwrap();
    let mismatched = super::super::players::entity_of(&mut map.world, 9).unwrap();
    let dead = super::super::players::entity_of(&mut map.world, 6).unwrap();
    let stale = super::super::players::entity_of(&mut map.world, 4).unwrap();
    let first = super::super::players::entity_of(&mut map.world, 1).unwrap();
    let replacement = map.world.despawn_no_free(stale).unwrap();
    map.world.spawn_at(replacement, Slot(4)).unwrap();
    let mut player = walker(0.0);
    player.state.origin.y = 400.0;
    map.set_player(4, player);

    for slot in [9, 6, 4, 1] {
        let inventory = map.inventory_mut(slot).unwrap();
        inventory.give_weapon(WeaponId::RocketLauncher, 2);
        inventory.tick(WeaponId::RocketLauncher.def().switch_up_ms);
        map.push_weapon_input(
            slot,
            PlayerInput {
                fire: true,
                select: Some(WeaponId::RocketLauncher),
                cycle: 1,
            },
        );
    }
    map.set_alive(6, false);
    map.set_noclip(9, true);
    map.world.entity_mut(mismatched).insert(Slot(10));
    map.world.resource_mut::<SlotIndex>().0[4] = Some(stale);
    map.world.clear_trackers();

    map.tick_players(&Floor, &Models, 8).unwrap();

    let events = map.take_weapon_events();
    let order: Vec<_> = events
        .iter()
        .map(|event| match event {
            WeaponEvent::Fired { player, .. } => ("fire", *player as u32),
            WeaponEvent::Projectile { id, .. } => ("projectile", *id),
            _ => panic!("unexpected weapon event: {event:?}"),
        })
        .collect();
    assert_eq!(
        order,
        [
            ("fire", 1),
            ("projectile", 0),
            ("fire", 9),
            ("projectile", 1)
        ]
    );
    for entity in [first, mismatched] {
        assert_eq!(
            map.world
                .get::<Inventory>(entity)
                .unwrap()
                .ammo(WeaponId::RocketLauncher),
            1
        );
        assert!(
            map.world
                .entity(entity)
                .get_ref::<Inventory>()
                .unwrap()
                .is_changed()
        );
        let command = map.world.get::<WeaponCmd>(entity).unwrap().0;
        assert!(command.fire);
        assert_eq!((command.select, command.cycle), (None, 0));
    }
    for entity in [dead, replacement] {
        assert_eq!(
            map.world
                .get::<Inventory>(entity)
                .unwrap()
                .ammo(WeaponId::RocketLauncher),
            2
        );
        assert!(
            !map.world
                .entity(entity)
                .get_ref::<Inventory>()
                .unwrap()
                .is_changed()
        );
    }
    let dead_command = map.world.get::<WeaponCmd>(dead).unwrap().0;
    assert!(dead_command.fire);
    assert_eq!((dead_command.select, dead_command.cycle), (None, 0));
    assert_eq!(
        map.world.get::<Inventory>(idle).unwrap(),
        &Inventory::default()
    );
    assert!(
        map.world
            .entity(idle)
            .get_ref::<Inventory>()
            .unwrap()
            .is_changed()
    );
}

#[test]
fn target_query_checks_eligibility_and_optional_data() {
    let mut map = armed(WeaponId::Electrobolt);
    for slot in 1..=3 {
        map.set_player(slot, walker(f32::from(slot) * 100.0));
    }

    let [owner, without_optional, with_optional, valid] =
        [0, 1, 2, 3].map(|slot| super::super::players::entity_of(&mut map.world, slot).unwrap());
    map.world.entity_mut(without_optional).remove::<Knockback>();
    map.world.entity_mut(without_optional).remove::<LastTick>();

    let mut state =
        SystemState::<(TargetQuery, Query<(&Health, &Alive, &Damageable)>)>::new(&mut map.world);
    let mut order = Vec::new();
    {
        let (targets, shared_reads) = state.get_mut(&mut map.world).unwrap();
        assert!(shared_reads.get(without_optional).is_ok());
        let row = targets.get(without_optional).unwrap();
        assert!(row.hittable().is_some());
        assert!(row.knockback.is_none());
        assert!(row.last_tick.is_none());
        let row = targets.get(with_optional).unwrap();
        assert!(row.hittable().is_some());
        assert!(row.knockback.is_some());
        assert!(row.last_tick.is_some());
        collect_target_order(&mut order, &targets);
        assert_eq!(
            order,
            [
                (0, owner),
                (1, without_optional),
                (2, with_optional),
                (3, valid)
            ]
        );
    }

    // Hitbox synchronization derives damageability from team each tick.
    map.world
        .entity_mut(owner)
        .insert((TeamC(Team::Spectator), Damageable(false)));
    map.world
        .entity_mut(without_optional)
        .insert((TeamC(Team::Spectator), Damageable(false)));
    map.world.entity_mut(with_optional).insert(Health(0.0));
    {
        let (mut targets, _) = state.get_mut(&mut map.world).unwrap();
        for entity in [without_optional, with_optional] {
            assert!(targets.get(entity).unwrap().hittable().is_none());
            assert!(targets.get_mut(entity).unwrap().hittable().is_none());
        }
        let mut bounds = Vec::new();
        fill_target_bounds(&mut bounds, &order, &targets);
        assert_eq!(bounds.len(), 1);
        assert_eq!(bounds[0].target, CombatTarget::Player(3));
    }

    let events = fire(&mut map, WeaponId::Electrobolt);
    assert_eq!(map.world.get::<Damageable>(owner), Some(&Damageable(false)));
    let victims: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            WeaponEvent::Damage { victim, .. } => Some(*victim),
            _ => None,
        })
        .collect();
    assert_eq!(victims, [3]);
}

#[test]
fn projectile_data_is_live_sorted_and_requires_presentation_assets() {
    use super::{Shot, ShotAssets};
    use crate::combat::firing::Projectile;
    use qf_math::Vec3;

    let mut map = map();
    assert!(map.projectiles().is_empty());
    let projectile = |id, weapon| Projectile {
        id,
        owner: 3,
        weapon,
        origin: Vec3::new(id as f32, 0.0, 0.0),
        velocity: Vec3::X,
        age_ms: 8,
    };
    let rocket_assets = ShotAssets::for_weapon(WeaponId::RocketLauncher).unwrap();
    let plasma_assets = ShotAssets::for_weapon(WeaponId::Plasmagun).unwrap();
    let last = map
        .world
        .spawn((Shot(projectile(9, WeaponId::RocketLauncher)), rocket_assets))
        .id();
    let first = map
        .world
        .spawn((
            Shot(projectile(2, WeaponId::Plasmagun)),
            plasma_assets,
            Slot(99),
        ))
        .id();
    map.world
        .spawn(Shot(projectile(1, WeaponId::RocketLauncher)));
    map.world.spawn(rocket_assets);

    let shots = map.projectiles();
    let views = map.projectile_views();
    assert_eq!(shots.iter().map(|shot| shot.id).collect::<Vec<_>>(), [2, 9]);
    assert_eq!(
        shots,
        views
            .iter()
            .map(|view| view.projectile.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(views[0].model, plasma_assets.model);
    assert_eq!(views[1].loop_sound, rocket_assets.loop_sound);

    map.world.get_mut::<Shot>(first).unwrap().0.age_ms = 24;
    map.world.despawn(last);
    assert_eq!(
        map.projectiles(),
        [projectile(2, WeaponId::Plasmagun)].map(|mut p| {
            p.age_ms = 24;
            p
        })
    );
    map.world.entity_mut(first).remove::<ShotAssets>();
    assert!(map.projectiles().is_empty());
    assert!(map.projectile_views().is_empty());
}
