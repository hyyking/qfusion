use qf_math::{Vec3, ViewAngles};
use qf_sim::entities::{BrushModels, MapEntities};
use qf_sim::movement::player::NoclipPlayer;
use qf_sim::movement::pmove::{CONTENTS_LAVA, CONTENTS_SLIME, CONTENTS_WATER, PmTrace, PmoveWorld};
use qf_sim::movement::walk::WalkPlayer;
use qf_sim::sim::{Sim, SimEvent};
use qf_sim::sound::{
    ATTN_NORM, SOUND_LAVA_IN, SOUND_LAVA_OUT, SOUND_WATER_IN, SOUND_WATER_OUT, SoundChannel,
    SoundEvent, SoundName, SoundPosition,
};

struct LiquidWorld {
    contents: u32,
}

impl PmoveWorld for LiquidWorld {
    fn trace(&self, _start: Vec3, _mins: Vec3, _maxs: Vec3, end: Vec3, _mask: u32) -> PmTrace {
        PmTrace::miss(end)
    }

    fn point_contents(&self, _point: Vec3) -> u32 {
        self.contents
    }
}

struct Models;

impl BrushModels for Models {
    fn model_bounds(&self, _index: usize) -> Option<(Vec3, Vec3)> {
        None
    }

    fn box_touches_model(&self, _index: usize, _origin: Vec3, _mins: Vec3, _maxs: Vec3) -> bool {
        false
    }
}

fn new_sim() -> Sim {
    let mut sim = Sim::new(MapEntities::spawn(&[], &Models), 0);
    sim.add_player(
        0,
        WalkPlayer::from_noclip(&NoclipPlayer {
            position: Vec3::new(0.0, 0.0, 24.0),
            view_angles: ViewAngles::ZERO,
        }),
    );
    sim
}

fn tick_sounds(sim: &mut Sim, world: &LiquidWorld) -> Vec<SoundEvent> {
    sim.tick(world, &Models).unwrap();
    sim.drain_events()
        .into_iter()
        .filter_map(|event| match event {
            SimEvent::Sound(sound) => Some(sound),
            _ => None,
        })
        .collect()
}

fn assert_transition(sim: &Sim, events: &[SoundEvent], path: &str) {
    let origin = sim.view().players[0].origin;
    assert_eq!(
        events,
        &[SoundEvent::Play {
            sound: SoundName::Path(path.into()),
            position: SoundPosition::World {
                origin,
                attenuation: ATTN_NORM,
            },
            volume: 1.0,
            channel: SoundChannel::Auto,
        }]
    );
}

#[test]
fn liquid_entry_and_exit_emit_legacy_world_sounds_once() {
    let mut sim = new_sim();
    let mut world = LiquidWorld { contents: 0 };

    assert!(tick_sounds(&mut sim, &world).is_empty());

    world.contents = CONTENTS_WATER;
    let sounds = tick_sounds(&mut sim, &world);
    assert_transition(&sim, &sounds, SOUND_WATER_IN);
    assert!(tick_sounds(&mut sim, &world).is_empty());

    world.contents = 0;
    let sounds = tick_sounds(&mut sim, &world);
    assert_transition(&sim, &sounds, SOUND_WATER_OUT);

    world.contents = CONTENTS_LAVA | CONTENTS_WATER;
    let sounds = tick_sounds(&mut sim, &world);
    assert_transition(&sim, &sounds, SOUND_LAVA_IN);

    world.contents = 0;
    let sounds = tick_sounds(&mut sim, &world);
    assert_transition(&sim, &sounds, SOUND_LAVA_OUT);

    world.contents = CONTENTS_SLIME;
    let sounds = tick_sounds(&mut sim, &world);
    assert_transition(&sim, &sounds, SOUND_WATER_IN);
}

#[test]
fn respawning_does_not_play_a_stale_liquid_exit_sound() {
    let mut sim = new_sim();
    let mut world = LiquidWorld {
        contents: CONTENTS_WATER,
    };

    let sounds = tick_sounds(&mut sim, &world);
    assert_transition(&sim, &sounds, SOUND_WATER_IN);

    world.contents = 0;
    sim.add_player(
        0,
        WalkPlayer::from_noclip(&NoclipPlayer {
            position: Vec3::new(0.0, 0.0, 24.0),
            view_angles: ViewAngles::ZERO,
        }),
    );
    assert!(tick_sounds(&mut sim, &world).is_empty());
}
