use super::*;
use crate::combat::player::Team;
use crate::combat::weapons::WeaponId;

impl Pickups {
    pub(crate) fn get_mut_for_test(&mut self, index: usize) -> Option<&mut Pickup> {
        self.items.get_mut(index)
    }
}

fn player_at(origin: Vec3) -> Player {
    let mut player = Player::new(Team::Alpha);
    player.alive = true;
    player.health = 100.0;
    player.origin = origin;
    player
}

#[test]
fn armor_follows_legacy_tiers() {
    let ya = item_by_classname("item_armor_ya").unwrap().def();
    let ga = item_by_classname("item_armor_ga").unwrap().def();
    let shard = item_by_classname("item_armor_shard").unwrap().def();
    let mut player = player_at(Vec3::ZERO);
    assert!(apply_item(&mut player, ya));
    assert_eq!(player.armor, 75.0);
    assert!(apply_item(&mut player, ya));
    assert_eq!(player.armor, 125.0, "capped at the yellow ceiling");
    assert!(!apply_item(&mut player, ya));
    assert!(!apply_item(&mut player, ga), "green is capped at 100");
    assert!(apply_item(&mut player, shard));
    assert_eq!(player.armor, 130.0);
}

#[test]
fn health_respects_limits() {
    let medium = item_by_classname("item_health_medium").unwrap().def();
    let small = item_by_classname("item_health_small").unwrap().def();
    let mega = item_by_classname("item_health_mega").unwrap().def();
    let mut player = player_at(Vec3::ZERO);
    player.health = 90.0;
    assert!(apply_item(&mut player, medium));
    assert_eq!(player.health, 100.0);
    assert!(!apply_item(&mut player, medium));
    assert!(apply_item(&mut player, small));
    assert_eq!(player.health, 105.0);
    assert!(apply_item(&mut player, mega));
    assert_eq!(player.health, 200.0);
}

#[test]
fn powerups_add_seconds() {
    let quad = item_by_classname("item_quad").unwrap().def();
    let mut player = player_at(Vec3::ZERO);
    assert!(apply_item(&mut player, quad));
    assert_eq!(
        player
            .inventory
            .powerup_seconds(crate::combat::items::Powerup::Quad),
        31
    );
}

#[test]
fn touch_bounds_cover_item_and_player_origins() {
    let item = item_bounds(Vec3::new(10.0, 20.0, 30.0));
    assert!(item.intersects(&player_touch_bounds(Vec3::new(10.0, 20.0, 30.0))));
    assert!(!item.intersects(&player_touch_bounds(Vec3::new(100.0, 20.0, 30.0))));
}

#[test]
fn apply_item_parts_updates_individual_components() {
    let mut health = 90.0;
    let mut armor = 0.0;
    let mut inventory = Inventory::default();
    let mut stats = BTreeMap::from([("score".to_owned(), 7)]);

    assert!(apply_item_parts(
        &mut health,
        &mut armor,
        &mut inventory,
        &mut stats,
        item_by_classname("item_health_medium").unwrap().def(),
    ));
    assert_eq!(health, 100.0);

    assert!(apply_item_parts(
        &mut health,
        &mut armor,
        &mut inventory,
        &mut stats,
        item_by_classname("item_armor_ya").unwrap().def(),
    ));
    assert_eq!(armor, 75.0);

    assert!(apply_item_parts(
        &mut health,
        &mut armor,
        &mut inventory,
        &mut stats,
        item_by_classname("weapon_rocketlauncher").unwrap().def(),
    ));
    assert!(inventory.owns(WeaponId::RocketLauncher));
    assert_eq!(stats["score"], 7);
}

#[test]
fn respawn_state_transitions_at_the_due_time() {
    let item = item_by_classname("weapon_rocketlauncher").unwrap();
    let mut state = PickupState::RespawnAt(100);
    assert_eq!(respawn_if_due(&mut state, 7, item, 99), None);
    assert_eq!(state, PickupState::RespawnAt(100));
    assert_eq!(
        respawn_if_due(&mut state, 7, item, 100),
        Some(PickupEvent::Respawned { pickup: 7, item })
    );
    assert_eq!(state, PickupState::Available);
    assert_eq!(respawn_if_due(&mut state, 7, item, 100), None);
}
