use super::*;
use WeaponId::*;

fn armed() -> Inventory {
    let mut inv = Inventory::default();
    inv.give_weapon(Gunblade, 0);
    inv.give_weapon(RocketLauncher, 5);
    inv.give_weapon(Machinegun, 0);
    inv
}

fn run(inv: &mut Inventory, ms: u32) {
    for _ in 0..ms / 8 + 1 {
        inv.tick(8);
    }
}

#[test]
fn first_weapon_is_raised() {
    let mut inv = armed();
    assert_eq!(inv.selected(), Some(Gunblade));
    assert_eq!(inv.state(), WeaponState::SwitchingUp);
    assert!(!inv.can_fire());
    run(&mut inv, 50);
    assert_eq!(inv.state(), WeaponState::Ready);
    assert!(inv.can_fire(), "gunblade costs no ammo");
}

#[test]
fn switching_goes_down_then_up() {
    let mut inv = armed();
    run(&mut inv, 50);
    assert!(inv.request_select(RocketLauncher));
    assert_eq!(inv.state(), WeaponState::SwitchingDown);
    assert_eq!(inv.selected(), Some(Gunblade));
    assert_eq!(inv.pending(), Some(RocketLauncher));
    run(&mut inv, 50);
    assert_eq!(inv.state(), WeaponState::SwitchingUp);
    assert_eq!(inv.selected(), Some(RocketLauncher));
    run(&mut inv, 50);
    assert_eq!((inv.state(), inv.pending()), (WeaponState::Ready, None));
}

#[test]
fn select_rejects_unowned_and_current() {
    let mut inv = armed();
    run(&mut inv, 50);
    assert!(!inv.request_select(Lasergun));
    assert!(!inv.request_select(Gunblade));
}

#[test]
fn reselecting_during_switch_changes_target_without_restarting() {
    let mut inv = armed();
    run(&mut inv, 50);
    inv.request_select(RocketLauncher);
    inv.tick(8);
    let left = inv.state_remaining_ms();
    assert!(inv.request_select(Machinegun));
    assert_eq!(inv.state_remaining_ms(), left);
    run(&mut inv, 50);
    assert_eq!(inv.selected(), Some(Machinegun));
}

#[test]
fn infinite_ammo_fires_without_consuming_and_clear_resets() {
    let mut inv = Inventory::default();
    inv.give_weapon(RocketLauncher, 0);
    inv.set_infinite_ammo(true);
    assert!(inv.infinite_ammo());
    assert!(inv.has_ammo(RocketLauncher));
    assert!(inv.spend_shot(RocketLauncher));
    assert_eq!(inv.ammo(RocketLauncher), 0);
    inv.clear();
    assert!(!inv.infinite_ammo());
    assert!(!inv.has_ammo(RocketLauncher));
    assert!(!inv.spend_shot(RocketLauncher));
}
#[test]
fn ammo_is_capped_and_shots_are_paid() {
    let mut inv = armed();
    assert!(inv.add_ammo(RocketLauncher, 100));
    assert_eq!(inv.ammo(RocketLauncher), 10);
    assert!(!inv.add_ammo(RocketLauncher, 1));
    assert!(inv.spend_shot(RocketLauncher));
    assert_eq!(inv.ammo(RocketLauncher), 9);
    assert!(!inv.spend_shot(Machinegun));
    assert_eq!(inv.ammo(Machinegun), 0);
}

#[test]
fn loadout_ammo_may_exceed_pickup_cap() {
    let mut inv = Inventory::default();
    inv.give_weapon(Lasergun, 180);
    assert_eq!(inv.ammo(Lasergun), 180);
}

#[test]
fn pickup_weapon_adds_default_ammo_once_full() {
    let mut inv = Inventory::default();
    assert!(inv.pickup_weapon(RocketLauncher));
    assert_eq!(inv.ammo(RocketLauncher), 10);
    assert!(!inv.pickup_weapon(RocketLauncher), "owned and full");
    inv.spend_shot(RocketLauncher);
    assert!(inv.pickup_weapon(RocketLauncher));
    assert_eq!(inv.ammo(RocketLauncher), 10);
}

#[test]
fn cycle_skips_empty_and_unowned() {
    let inv = armed();
    assert_eq!(inv.cycle(1), Some(RocketLauncher));
    assert_eq!(
        inv.cycle(-1),
        Some(RocketLauncher),
        "machinegun has no ammo"
    );
    let mut inv = inv;
    inv.set_ammo(Machinegun, 10);
    assert_eq!(inv.cycle(1), Some(Machinegun));
    assert_eq!(inv.cycle(-1), Some(RocketLauncher));
}

#[test]
fn best_weapon_prefers_stronger_with_ammo() {
    let mut inv = armed();
    assert_eq!(inv.best_weapon(), Some(RocketLauncher));
    inv.set_ammo(RocketLauncher, 0);
    assert_eq!(inv.best_weapon(), Some(Gunblade));
    assert!(inv.select_best() || inv.selected() == Some(Gunblade));
}

#[test]
fn refire_returns_to_ready() {
    let mut inv = armed();
    run(&mut inv, 50);
    inv.begin_refire();
    assert_eq!(inv.state(), WeaponState::Firing);
    assert_eq!(inv.state_remaining_ms(), 600);
    run(&mut inv, 600);
    assert!(inv.can_fire());
}
