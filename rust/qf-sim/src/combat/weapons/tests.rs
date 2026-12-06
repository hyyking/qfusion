use super::*;

#[test]
fn table_is_indexed_by_id() {
    for id in WeaponId::ALL {
        assert_eq!(id.def().id, id);
    }
}

#[test]
fn legacy_spot_values() {
    let rl = WeaponId::RocketLauncher.def();
    assert_eq!(
        (rl.damage, rl.knockback, rl.splash_radius),
        (90.0, 100.0, 100.0)
    );
    assert_eq!((rl.speed, rl.refire_ms, rl.ammo_max), (1150.0, 900, 10));
    let rg = WeaponId::Riotgun.def();
    assert_eq!(
        (rg.projectiles_per_shot, rg.damage, rg.spread),
        (20, 5.0, 160.0)
    );
    let mg = WeaponId::Machinegun.def();
    assert_eq!((mg.refire_ms, mg.ammo_pickup, mg.low_ammo), (50, 100, 20));
    assert!(WeaponId::Lasergun.def().smooth_refire);
    assert_eq!(WeaponId::Shockwave.def().switch_up_ms, 300);
    let eb = WeaponId::Electrobolt.def();
    assert_eq!(eb.timeout, 900);
    assert_eq!(eb.ray_range, ELECTROBOLT_RANGE as f32);
}

#[test]
fn hitscan_and_projectile_classification() {
    for id in [
        WeaponId::Machinegun,
        WeaponId::Riotgun,
        WeaponId::Lasergun,
        WeaponId::Electrobolt,
        WeaponId::Instagun,
    ] {
        assert!(id.def().is_instant() && !id.def().is_projectile(), "{id:?}");
    }
    for id in [
        WeaponId::Gunblade,
        WeaponId::GrenadeLauncher,
        WeaponId::RocketLauncher,
        WeaponId::Plasmagun,
        WeaponId::Shockwave,
    ] {
        assert!(id.def().is_projectile() && !id.def().is_instant(), "{id:?}");
    }
}

#[test]
fn names_resolve() {
    assert_eq!(WeaponId::from_name("RL"), Some(WeaponId::RocketLauncher));
    assert_eq!(WeaponId::from_name("gunblade"), Some(WeaponId::Gunblade));
    assert_eq!(
        WeaponId::from_name("weapon_electrobolt"),
        Some(WeaponId::Electrobolt)
    );
    for (name, id) in [
        ("gb", WeaponId::Gunblade),
        ("mg", WeaponId::Machinegun),
        ("rg", WeaponId::Riotgun),
        ("gl", WeaponId::GrenadeLauncher),
        ("rl", WeaponId::RocketLauncher),
        ("pg", WeaponId::Plasmagun),
        ("lg", WeaponId::Lasergun),
        ("eb", WeaponId::Electrobolt),
        ("sw", WeaponId::Shockwave),
    ] {
        assert_eq!(WeaponId::from_name(name), Some(id));
    }
    assert_eq!(WeaponId::from_name("nope"), None);
}
