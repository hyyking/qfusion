use qf_sim::entities::MapEntities;

use super::{entity::ent, players::Models};

pub(crate) fn map() -> MapEntities {
    let lump = [
        ent(&[("classname", "worldspawn"), ("gravity", "800")]),
        ent(&[
            ("classname", "trigger_push"),
            ("model", "*1"),
            ("target", "t"),
        ]),
        ent(&[
            ("classname", "target_position"),
            ("targetname", "t"),
            ("origin", "150 0 96"),
        ]),
        ent(&[
            ("classname", "func_door"),
            ("model", "*2"),
            ("speed", "100"),
        ]),
    ];
    MapEntities::spawn(&lump, &Models)
}
