use super::*;
use crate::movement::pmove::{PMF_CROUCH_SLIDING, PMFEAT_DEFAULT, PmTrace};

struct OpenWorld;

impl PmoveWorld for OpenWorld {
    fn trace(
        &self,
        _start: Vec3,
        _mins: Vec3,
        _maxs: Vec3,
        end: Vec3,
        _contents_mask: u32,
    ) -> PmTrace {
        PmTrace::miss(end)
    }

    fn point_contents(&self, _point: Vec3) -> u32 {
        0
    }
}

#[test]
fn crouching_does_not_enable_optional_slide_feature() {
    let noclip = NoclipPlayer {
        position: Vec3::new(0.0, 0.0, 100.0),
        view_angles: ViewAngles::ZERO,
    };
    let mut player = WalkPlayer::from_noclip(&noclip);
    player.state.velocity = Vec3::new(450.0, 0.0, 0.0);

    player
        .step(
            &OpenWorld,
            WalkCommand {
                up: -1.0,
                ..Default::default()
            },
        )
        .unwrap();

    assert_eq!(player.state.stats.features, PMFEAT_DEFAULT);
    assert_eq!(player.state.flags & PMF_CROUCH_SLIDING, 0);
}
