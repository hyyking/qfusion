use qf_content::bsp::entities::Entity;
use qf_math::Vec3;
use qf_sim::entities::{BrushModels, MapEntities};

use super::{empty::EmptyWorld as Void, entity::ent};

pub(crate) struct Models;

impl BrushModels for Models {
    fn model_bounds(&self, index: usize) -> Option<(Vec3, Vec3)> {
        match index {
            0 => Some((Vec3::ZERO, Vec3::ZERO)),
            1 => Some((Vec3::ZERO, Vec3::new(64.0, 64.0, 128.0))),
            _ => None,
        }
    }

    fn box_touches_model(&self, _: usize, _: Vec3, _: Vec3, _: Vec3) -> bool {
        false
    }
}

pub(crate) fn lump() -> Vec<Entity> {
    vec![
        ent(&[("classname", "worldspawn")]),
        ent(&[
            ("classname", "func_door"),
            ("model", "*1"),
            ("speed", "100"),
        ]),
        ent(&[
            ("classname", "target_delay"),
            ("targetname", "d"),
            ("wait", "1"),
        ]),
        ent(&[("classname", "info_null")]),
        ent(&[("classname", "trigger_always"), ("target", "d")]),
        ent(&[("classname", "target_position"), ("targetname", "p")]),
    ]
}

pub(crate) fn run(map: &mut MapEntities, ticks: i64) {
    map.activate(1, 8);
    for tick in 1..=ticks {
        let time = tick * 8;
        map.think(time);
        map.step_movers(&Models, &Void, time, None);
    }
}
