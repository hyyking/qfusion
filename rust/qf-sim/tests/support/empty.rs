use qf_math::Vec3;
use qf_sim::entities::BrushModels;
use qf_sim::movement::pmove::{PmTrace, PmoveWorld};

pub(crate) struct EmptyWorld;

impl PmoveWorld for EmptyWorld {
    fn trace(&self, _: Vec3, _: Vec3, _: Vec3, end: Vec3, _: u32) -> PmTrace {
        PmTrace::miss(end)
    }

    fn point_contents(&self, _: Vec3) -> u32 {
        0
    }
}

impl BrushModels for EmptyWorld {
    fn model_bounds(&self, _: usize) -> Option<(Vec3, Vec3)> {
        None
    }

    fn box_touches_model(&self, _: usize, _: Vec3, _: Vec3, _: Vec3) -> bool {
        false
    }
}
