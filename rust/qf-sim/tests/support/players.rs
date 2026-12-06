use qf_math::Vec3;
use qf_sim::entities::BrushModels;
use qf_sim::movement::walk::WalkPlayer;

pub(crate) struct Models;

impl BrushModels for Models {
    fn model_bounds(&self, index: usize) -> Option<(Vec3, Vec3)> {
        match index {
            0 => Some((Vec3::ZERO, Vec3::ZERO)),
            1 => Some((Vec3::new(-32.0, -64.0, -8.0), Vec3::new(32.0, 64.0, 8.0))),
            2 => Some((Vec3::new(200.0, -64.0, 0.0), Vec3::new(232.0, 64.0, 128.0))),
            3 => Some((Vec3::new(-32.0, -64.0, -32.0), Vec3::new(32.0, 64.0, 32.0))),
            _ => None,
        }
    }

    fn box_touches_model(&self, index: usize, origin: Vec3, mins: Vec3, maxs: Vec3) -> bool {
        let (lo, hi) = self.model_bounds(index).unwrap();
        (0..3).all(|axis| {
            mins[axis] <= hi[axis] + origin[axis] && maxs[axis] >= lo[axis] + origin[axis]
        })
    }
}

pub(crate) fn walker() -> WalkPlayer {
    let mut player = WalkPlayer::from_noclip(&qf_sim::movement::player::NoclipPlayer {
        position: Vec3::new(-140.0, 0.0, 0.0),
        view_angles: qf_math::ViewAngles::ZERO,
    });
    player.state.origin = Vec3::new(-140.0, 0.0, 24.0);
    player
}
