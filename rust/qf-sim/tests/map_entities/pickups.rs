use qf_content::bsp::entities::Entity;
use qf_math::Vec3;
use qf_sim::combat::pickups::{PickupEvent, PickupState, Pickups};
use qf_sim::combat::{Player, Team, WeaponId};
use qf_sim::entities::{MapEntities, MapSpawnFilter};
use qf_sim::movement::walk::WalkPlayer;

use super::{Boxes, EmptyWorld, ent};

fn player_at(origin: Vec3) -> Player {
    let mut player = Player::new(Team::Alpha);
    player.alive = true;
    player.health = 100.0;
    player.origin = origin;
    player
}

fn lump() -> Vec<Entity> {
    vec![
        ent(&[("classname", "worldspawn")]),
        ent(&[("classname", "weapon_rocketlauncher"), ("origin", "0 0 0")]),
        ent(&[("classname", "item_armor_ya"), ("origin", "500 0 0")]),
        ent(&[
            ("classname", "ammo_rocketlauncher_weak"),
            ("origin", "0 0 0"),
        ]),
        ent(&[("classname", "item_ammopack")]),
    ]
}

#[test]
fn spawns_items_and_reports_unsupported() {
    let (pickups, unsupported) = Pickups::from_entities(&lump());
    assert_eq!(pickups.all().len(), 2);
    assert_eq!(pickups.all()[0].entity, 1);
    assert_eq!(unsupported.len(), 2);
    assert_eq!(unsupported["item_ammopack"], 1);
}

#[test]
fn touch_collects_and_respawns() {
    let (mut pickups, _) = Pickups::from_entities(&lump());
    let mut player = player_at(Vec3::new(10.0, 0.0, 24.0));
    let events = pickups.touch(1_000, 0, &mut player);
    assert_eq!(events.len(), 1);
    assert!(player.inventory.owns(WeaponId::RocketLauncher));
    assert_eq!(player.inventory.ammo(WeaponId::RocketLauncher), 10);
    assert_eq!(pickups.all()[0].state, PickupState::RespawnAt(6_000));

    assert!(pickups.touch(1_008, 0, &mut player).is_empty(), "taken");
    assert!(pickups.update(5_999).is_empty());
    let events = pickups.update(6_000);
    assert!(matches!(
        events[..],
        [PickupEvent::Respawned { pickup: 0, .. }]
    ));
    assert_eq!(pickups.all()[0].state, PickupState::Available);
}

#[test]
fn far_or_dead_players_collect_nothing() {
    let (mut pickups, _) = Pickups::from_entities(&lump());
    let mut far = player_at(Vec3::new(100.0, 0.0, 24.0));
    assert!(pickups.touch(0, 0, &mut far).is_empty());
    let mut dead = player_at(Vec3::new(0.0, 0.0, 24.0));
    dead.alive = false;
    assert!(pickups.touch(0, 0, &mut dead).is_empty());
}

#[test]
fn full_players_leave_items_in_the_world() {
    let (mut pickups, _) = Pickups::from_entities(&lump());
    let mut player = player_at(Vec3::new(0.0, 0.0, 24.0));
    player.inventory.give_weapon(WeaponId::RocketLauncher, 10);
    assert!(pickups.touch(0, 0, &mut player).is_empty());
    assert_eq!(pickups.all()[0].state, PickupState::Available);
}

#[test]
fn ecs_pickups_heal_give_ammo_and_respawn_but_filter_can_hide_items() {
    use qf_sim::combat::WeaponId;
    use qf_sim::combat::pickups::PickupEvent;
    use qf_sim::combat::player::Team;
    use qf_sim::movement::player::NoclipPlayer;
    use qf_sim::sim::{Sim, SimEvent};

    let entities = [
        ent(&[("classname", "item_health_small"), ("origin", "0 0 0")]),
        ent(&[("classname", "ammo_machinegun"), ("origin", "0 0 0")]),
    ];
    let boxes = Boxes(Vec::new());
    let no_pickups = MapSpawnFilter {
        mode_tag: "arena".into(),
        team_based: true,
        max_players_in_team: 5,
        spawn_pickups: false,
        map_category: None,
        teammate_stun: None,
    };
    let filtered_map = MapEntities::spawn_with_filter(&entities, &boxes, &no_pickups);
    assert_eq!(
        filtered_map.entity_visibility(),
        vec![(0, false), (1, false)]
    );
    assert_eq!(filtered_map.trigger_count(), 0);

    let mut map = MapEntities::spawn(&entities, &boxes);
    map.init_roster();
    assert_eq!(map.add_roster_player(Team::Alpha), 0);
    map.with_player_mut(0, |player| {
        player.alive = true;
        player.health = 90.0;
    })
    .unwrap();
    let mut sim = Sim::new(map, 7);
    sim.add_player(
        0,
        WalkPlayer::from_noclip(&NoclipPlayer {
            position: Vec3::new(0.0, 0.0, 24.0),
            view_angles: qf_math::ViewAngles::ZERO,
        }),
    );
    sim.tick(&EmptyWorld, &boxes).unwrap();
    let pickups: Vec<_> = sim
        .drain_events()
        .into_iter()
        .filter_map(|event| match event {
            SimEvent::Pickup { event, origin } => Some((event, origin)),
            _ => None,
        })
        .collect();
    assert_eq!(pickups.len(), 2);
    assert!(pickups.iter().all(|(event, origin)| {
        *origin == Vec3::ZERO && matches!(event, PickupEvent::PickedUp { player: 0, .. })
    }));
    assert_eq!(sim.map_mut().get_player(0).unwrap().health, 95.0);
    assert_eq!(sim.inventory(0).unwrap().ammo(WeaponId::Machinegun), 100);
    assert_eq!(sim.entity_visibility(), vec![(0, false), (1, false)]);

    sim.map_mut()
        .set_player_motion(0, Vec3::new(500.0, 0.0, 24.0), Vec3::ZERO, 0.0, 0.0);
    let mut respawns = Vec::new();
    for _ in 1..=2_500 {
        sim.tick(&EmptyWorld, &boxes).unwrap();
        respawns.extend(
            sim.drain_events()
                .into_iter()
                .filter_map(|event| match event {
                    SimEvent::Pickup { event, origin } => Some((event, origin)),
                    _ => None,
                }),
        );
    }
    assert_eq!(respawns.len(), 2);
    assert!(
        respawns
            .iter()
            .all(|(event, _)| matches!(event, PickupEvent::Respawned { .. }))
    );
    assert_eq!(sim.entity_visibility(), vec![(0, true), (1, true)]);
}

#[test]
fn spectator_players_do_not_touch_pickups() {
    use qf_sim::combat::player::Team;
    use qf_sim::movement::player::NoclipPlayer;
    use qf_sim::sim::{Sim, SimEvent};

    let entities = [ent(&[
        ("classname", "item_health_small"),
        ("origin", "0 0 0"),
    ])];
    let boxes = Boxes(Vec::new());
    let mut map = MapEntities::spawn(&entities, &boxes);
    map.init_roster();
    assert_eq!(map.add_roster_player(Team::Spectator), 0);
    map.set_alive(0, true);
    map.set_noclip(0, false);

    let mut sim = Sim::new(map, 7);
    sim.add_player(
        0,
        WalkPlayer::from_noclip(&NoclipPlayer {
            position: Vec3::new(0.0, 0.0, 24.0),
            view_angles: qf_math::ViewAngles::ZERO,
        }),
    );
    sim.tick(&EmptyWorld, &boxes).unwrap();
    assert!(
        sim.drain_events()
            .iter()
            .all(|event| !matches!(event, SimEvent::Pickup { .. }))
    );
    assert_eq!(sim.entity_visibility(), vec![(0, true)]);
}
