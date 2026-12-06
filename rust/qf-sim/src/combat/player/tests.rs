use super::*;

#[test]
fn armor_absorbs_two_thirds_and_degrades() {
    let mut player = Player::new(Team::Alpha);
    player.alive = true;
    player.give_inventory();
    assert!(!player.take_damage(30.0));
    assert!((player.health - (100.0 - 30.0 * 0.34)).abs() < 1e-3);
    assert!((player.armor - (100.0 - 30.0 * 0.66)).abs() < 1e-3);
}

#[test]
fn empty_armor_passes_damage_through() {
    let mut player = Player::new(Team::Beta);
    player.alive = true;
    player.health = 50.0;
    assert!(player.take_damage(50.0));
    assert!(!player.alive);
    assert_eq!(player.health, 0.0);
}

#[test]
fn dead_players_take_no_damage() {
    let mut player = Player::new(Team::Beta);
    assert!(!player.take_damage(500.0));
}

#[test]
fn spectator_team_metadata() {
    assert_eq!(Team::Alpha.index(), 0);
    assert_eq!(Team::Beta.index(), 1);
    assert_eq!(Team::Spectator.index(), 2);
    assert_eq!(Team::from_index(0), Some(Team::Alpha));
    assert_eq!(Team::from_index(1), Some(Team::Beta));
    assert_eq!(Team::from_index(2), Some(Team::Spectator));
    assert_eq!(Team::from_index(3), None);
    assert!(Team::Spectator.is_spectator());
    assert!(!Team::Spectator.is_playing());
    assert!(Team::Alpha.is_playing());
    assert_eq!(Team::Spectator.other(), Team::Spectator);
}
#[test]
fn forward_follows_yaw_and_pitch() {
    let mut player = Player::new(Team::Alpha);
    player.yaw = 90.0;
    let forward = player.forward();
    assert!(forward[0].abs() < 1e-5 && (forward[1] - 1.0).abs() < 1e-5);
    player.pitch = 90.0;
    assert!((player.forward()[2] + 1.0).abs() < 1e-5);
}
