//! Public player state and fixed-tick movement through `Sim`, `MapEntities` and the adapter.

use qf_math::Vec3;
use qf_sim::entities::{BrushModels, MapEntities};
use qf_sim::movement::player::{NoclipPlayer, TICK_DURATION};
use qf_sim::movement::walk::{ModeSimulation, MovementMode, WalkCommand, WalkPlayer};
use qf_sim::sim::{Sim, SimEvent};

use support::{entity::ent, floor::Floor};

#[path = "support"]
mod support {
    pub(super) mod entity;
    pub(super) mod floor;
    pub(super) mod player_level;
    pub(super) mod players;
}

#[path = "sim_interface/players.rs"]
mod players;

struct Models;

impl BrushModels for Models {
    fn model_bounds(&self, index: usize) -> Option<(Vec3, Vec3)> {
        match index {
            0 => Some((Vec3::ZERO, Vec3::ZERO)),
            1 => Some((Vec3::new(-32.0, -32.0, -8.0), Vec3::new(32.0, 32.0, 8.0))),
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

fn map() -> MapEntities {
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
    ];
    MapEntities::spawn(&lump, &Models)
}

fn command(tick: usize) -> WalkCommand {
    WalkCommand {
        forward: 1.0,
        right: if tick % 90 < 20 { 0.5 } else { 0.0 },
        up: if tick % 70 == 5 { 1.0 } else { 0.0 },
        special: tick % 110 == 40,
        zoom: false,
        view_angles: qf_math::ViewAngles::new(0.0, (tick as f32 * 0.7).sin() * 25.0, 0.0),
    }
}

fn start() -> NoclipPlayer {
    NoclipPlayer {
        position: Vec3::new(-140.0, 0.0, 24.0),
        view_angles: qf_math::ViewAngles::ZERO,
    }
}

#[test]
fn sim_matches_the_mode_simulation_adapter() {
    let mut adapter = ModeSimulation::new(start());
    adapter.toggle_mode();
    adapter.set_entities(map());

    let mut sim = Sim::new(map(), 1);
    sim.add_player(0, WalkPlayer::from_noclip(&start()));

    let mut saw_trigger = false;
    for tick in 0..400 {
        let command = command(tick);
        adapter
            .advance_frame_with_entities(&Floor, &Models, TICK_DURATION, command)
            .unwrap();
        sim.push_input(0, command);
        sim.tick(&Floor, &Models).unwrap();

        let MovementMode::Walk(walker) = adapter.mode() else {
            unreachable!()
        };
        let view = sim.view();
        assert_eq!(view.tick, tick as u64 + 1);
        assert_eq!(view.players.len(), 1);
        assert_eq!(view.players[0].origin, walker.state.origin, "tick {tick}");
        assert_eq!(view.players[0].velocity, walker.state.velocity);
        assert_eq!(view.players[0].eye, walker.eye_position());
        assert_eq!(view.players[0].view_angles, walker.view_angles);
        assert_eq!(view.movers, adapter.entities().unwrap().mover_poses());

        let mut expected: Vec<SimEvent> = adapter
            .take_events()
            .into_iter()
            .map(|event| SimEvent::Pmove { slot: 0, event })
            .collect();
        expected.extend(
            adapter
                .drain_trigger_events()
                .into_iter()
                .map(SimEvent::from),
        );
        saw_trigger |= expected.iter().any(|e| matches!(e, SimEvent::Trigger(_)));
        assert_eq!(sim.drain_events(), expected, "events at tick {tick}");
    }
    assert!(saw_trigger, "the scene must fire the jump pad");
    assert_eq!(sim.map().tick(), adapter.entities().unwrap().tick());
}

#[test]
fn same_inputs_give_the_same_hash_and_different_inputs_do_not() {
    let run = |turn: f32| {
        let mut sim = Sim::new(map(), 9);
        sim.add_player(0, WalkPlayer::from_noclip(&start()));
        for tick in 0..120 {
            let mut command = command(tick);
            command.view_angles[1] += turn;
            sim.push_input(0, command);
            sim.tick(&Floor, &Models).unwrap();
        }
        sim.state_hash()
    };
    assert_eq!(run(0.0), run(0.0));
    assert_ne!(run(0.0), run(15.0));
}

#[test]
fn fixed_ticks_are_independent_of_render_frame_grouping() {
    use qf_math::ViewAngles;
    use qf_sim::movement::player::{FixedStepSimulation, PlayerCommand};
    use std::time::Duration;

    let player = NoclipPlayer {
        position: Vec3::ZERO,
        view_angles: ViewAngles::ZERO,
    };
    let command = PlayerCommand {
        forward: 1.0,
        right: 0.25,
        view_angles: ViewAngles::new(5.0, 30.0, 0.0),
        ..Default::default()
    };
    let mut thirty_hz = FixedStepSimulation::new(player);
    let mut one_forty_four_hz = FixedStepSimulation::new(player);
    for _ in 0..29 {
        thirty_hz
            .advance_frame(Duration::from_nanos(33_333_333), command)
            .unwrap();
    }
    thirty_hz
        .advance_frame(Duration::from_nanos(33_333_343), command)
        .unwrap();
    for _ in 0..143 {
        one_forty_four_hz
            .advance_frame(Duration::from_nanos(6_944_444), command)
            .unwrap();
    }
    one_forty_four_hz
        .advance_frame(Duration::from_nanos(6_944_508), command)
        .unwrap();

    assert_eq!(thirty_hz, one_forty_four_hz);
    assert!((thirty_hz.player().position.length() - 320.0).abs() < 0.01);
}
