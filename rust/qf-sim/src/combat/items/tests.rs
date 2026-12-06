use super::*;

#[test]
fn classnames_are_unique_and_resolve() {
    for (index, def) in ITEM_DEFS.iter().enumerate() {
        assert_eq!(item_by_classname(def.classname), Some(ItemId(index)));
    }
    assert_eq!(
        item_by_classname("ITEM_QUAD").map(|i| i.def().name),
        Some("Quad Damage")
    );
    assert_eq!(item_by_classname("ammo_rocketlauncher_weak"), None);
    assert_eq!(item_by_classname("weapon_gunblade"), None);
}

#[test]
fn legacy_quantities_and_respawns() {
    let ga = item_by_classname("item_armor_ga").unwrap().def();
    assert_eq!((ga.quantity, ga.max, ga.respawn_ms), (50, 100, 25_000));
    let rl = item_by_classname("weapon_rocketlauncher").unwrap().def();
    assert_eq!((rl.amount(), rl.respawn_ms), (10, 5_000));
    let mg = item_by_classname("ammo_machinegun").unwrap().def();
    assert_eq!((mg.amount(), mg.respawn_ms), (100, 20_000));
    let mega = item_by_classname("item_health_mega").unwrap().def();
    assert_eq!(mega.respawn_ms, 20_000);
    assert_eq!(
        item_by_classname("item_quad").unwrap().def().respawn_ms,
        90_000
    );
}
