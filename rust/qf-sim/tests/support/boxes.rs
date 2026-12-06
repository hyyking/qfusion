use qf_math::Vec3;
use qf_sim::entities::BrushModels;

/// Axis-aligned boxes standing in for inline brush models.
pub(crate) struct Boxes(pub(crate) Vec<(Vec3, Vec3)>);

impl BrushModels for Boxes {
    fn model_bounds(&self, index: usize) -> Option<(Vec3, Vec3)> {
        self.0.get(index).copied()
    }

    fn box_touches_model(&self, index: usize, origin: Vec3, mins: Vec3, maxs: Vec3) -> bool {
        let (lo, hi) = self.0[index];
        (0..3).all(|axis| {
            mins[axis] <= hi[axis] + origin[axis] && maxs[axis] >= lo[axis] + origin[axis]
        })
    }
}
