use qf_content::bsp::entities::Entity;
use qf_math::Vec3;
use qf_sim::combat::{PlayerInput, WeaponEvent, WeaponId};
use qf_sim::entities::MapEntities;
use qf_sim::movement::{player::NoclipPlayer, walk::WalkPlayer};

use super::{empty::EmptyWorld as Models, floor::Floor};

pub(crate) fn map() -> MapEntities {
    let lump = [Entity {
        properties: [("classname".to_owned(), "worldspawn".to_owned())]
            .into_iter()
            .collect(),
    }];
    MapEntities::spawn(&lump, &Models)
}

pub(crate) fn walker(x: f32) -> WalkPlayer {
    WalkPlayer::from_noclip(&NoclipPlayer {
        position: Vec3::new(x, 0.0, 24.0),
        view_angles: qf_math::ViewAngles::ZERO,
    })
}

pub(crate) fn armed(weapon: WeaponId) -> MapEntities {
    let mut map = map();
    map.set_player(0, walker(0.0));
    map.inventory_mut(0).unwrap().give_weapon(weapon, 100);
    for tick in 0..50 {
        map.tick_players(&Floor, &Models, (tick + 1) * 8).unwrap();
    }
    map.take_weapon_events();
    map
}

pub(crate) fn fire(map: &mut MapEntities, weapon: WeaponId) -> Vec<WeaponEvent> {
    assert_eq!(map.inventory(0).unwrap().selected(), Some(weapon));
    map.push_weapon_input(
        0,
        PlayerInput {
            fire: true,
            ..Default::default()
        },
    );
    map.tick_players(&Floor, &Models, 408).unwrap();
    map.take_weapon_events()
}
