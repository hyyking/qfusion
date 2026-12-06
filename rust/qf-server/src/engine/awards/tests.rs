use super::WeaponComboTracker;
use qf_protocol::WeaponComboAward;
use qf_sim::combat::WeaponId;

#[test]
fn rocket_to_electrobolt_is_awarded_only_on_the_killing_hit() {
    let mut combos = WeaponComboTracker::default();
    assert_eq!(
        combos.record_hit(0, 1, WeaponId::RocketLauncher, 0, false),
        None
    );
    assert_eq!(
        combos.record_hit(0, 1, WeaponId::Electrobolt, 8, false),
        None
    );

    combos.record_hit(0, 1, WeaponId::RocketLauncher, 16, false);
    assert_eq!(
        combos.record_hit(0, 1, WeaponId::Electrobolt, 24, true),
        Some(WeaponComboAward::RocketToElectrobolt)
    );
    assert_eq!(
        combos.record_hit(0, 1, WeaponId::Electrobolt, 32, true),
        None
    );
}

#[test]
fn weapon_combos_are_per_attacker_and_target() {
    let mut combos = WeaponComboTracker::default();
    combos.record_hit(0, 1, WeaponId::RocketLauncher, 0, false);
    assert_eq!(
        combos.record_hit(0, 2, WeaponId::Electrobolt, 8, true),
        None
    );
    combos.record_hit(0, 1, WeaponId::RocketLauncher, 16, false);
    assert_eq!(
        combos.record_hit(1, 1, WeaponId::Electrobolt, 24, true),
        None
    );
    combos.record_hit(0, 1, WeaponId::RocketLauncher, 32, false);
    assert_eq!(
        combos.record_hit(0, 1, WeaponId::Electrobolt, 40, true),
        Some(WeaponComboAward::RocketToElectrobolt)
    );
}

#[test]
fn laser_and_gunblade_followups_require_the_same_target_and_strict_window() {
    let mut laser = WeaponComboTracker::default();
    laser.record_hit(0, 1, WeaponId::Lasergun, 100, false);
    assert_eq!(
        laser.record_hit(0, 1, WeaponId::Electrobolt, 299, true),
        Some(WeaponComboAward::LasergunToElectrobolt)
    );

    let mut laser_at_boundary = WeaponComboTracker::default();
    laser_at_boundary.record_hit(0, 1, WeaponId::Lasergun, 100, false);
    assert_eq!(
        laser_at_boundary.record_hit(0, 1, WeaponId::Electrobolt, 300, true),
        None
    );

    let mut gunblade = WeaponComboTracker::default();
    gunblade.record_hit(0, 1, WeaponId::Gunblade, 100, false);
    assert_eq!(
        gunblade.record_hit(0, 1, WeaponId::Gunblade, 499, true),
        Some(WeaponComboAward::GunbladeCombo)
    );

    let mut gunblade_at_boundary = WeaponComboTracker::default();
    gunblade_at_boundary.record_hit(0, 1, WeaponId::Gunblade, 100, false);
    assert_eq!(
        gunblade_at_boundary.record_hit(0, 1, WeaponId::Gunblade, 500, true),
        None
    );
}

#[test]
fn landing_keeps_only_lasergun_combos_and_missed_laser_cancels_them() {
    let mut combos = WeaponComboTracker::default();
    combos.record_hit(0, 1, WeaponId::RocketLauncher, 0, false);
    combos.reset_landed_target(1);
    assert_eq!(
        combos.record_hit(0, 1, WeaponId::Electrobolt, 8, true),
        None
    );

    combos.record_hit(0, 2, WeaponId::Lasergun, 16, false);
    combos.reset_landed_target(2);
    assert_eq!(
        combos.record_hit(0, 2, WeaponId::Electrobolt, 24, true),
        Some(WeaponComboAward::LasergunToElectrobolt)
    );

    combos.record_hit(0, 3, WeaponId::Lasergun, 32, false);
    combos.reset_lasergun_for(0);
    assert_eq!(
        combos.record_hit(0, 3, WeaponId::Electrobolt, 40, true),
        None
    );
}
