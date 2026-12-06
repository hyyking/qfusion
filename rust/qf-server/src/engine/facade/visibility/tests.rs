use super::*;
use crate::gametype::RhaiGametypeHost;
use qf_protocol::ServerFlags;
use qf_sim::entities::BrushModels;
use qf_sim::movement::pmove::{PmTrace, PmoveWorld};
use std::sync::Mutex;

#[derive(Default)]
struct TraceCounts {
    points: [usize; 3],
    sweeps: [usize; 3],
    occluded: bool,
    invalid_player: Option<usize>,
}

#[derive(Default)]
struct CountingWorld(Mutex<TraceCounts>);

fn player_index(x: f32) -> usize {
    if x == 0.0 {
        0
    } else if x == 1000.0 {
        1
    } else if x == 2000.0 {
        2
    } else {
        panic!("unexpected player trace origin {x}");
    }
}

impl PmoveWorld for CountingWorld {
    fn trace(&self, start: Vec3, _: Vec3, _: Vec3, end: Vec3, _: u32) -> PmTrace {
        let mut counts = self.0.lock().unwrap();
        let mut trace = PmTrace::miss(end);
        if start == end {
            let player = player_index(start[0]);
            counts.points[player] += 1;
            if counts.invalid_player == Some(player) {
                trace.start_solid = true;
                trace.fraction = 0.0;
            }
        } else if start[0] == end[0] {
            counts.sweeps[player_index(start[0])] += 1;
        } else if counts.occluded {
            trace.fraction = 0.0;
            trace.end_position = start;
            trace.start_solid = counts.invalid_player == Some(player_index(start[0]));
        }
        trace
    }

    fn point_contents(&self, _: Vec3) -> u32 {
        0
    }
}

impl BrushModels for CountingWorld {
    fn model_bounds(&self, _: usize) -> Option<(Vec3, Vec3)> {
        None
    }

    fn box_touches_model(&self, _: usize, _: Vec3, _: Vec3, _: Vec3) -> bool {
        false
    }
}

#[test]
fn wire_visibility_reuses_player_traces_only_within_one_matrix() {
    let script = r#"
            fn spawn_filter() { #{ mode_tag: "test", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
            fn init(g) { }
            fn tick(g) { }
        "#;
    let world = Arc::new(CountingWorld::default());
    let game = Impl::with_world(
        ServerConfig {
            seed: 1,
            max_clients: 64,
            flags: ServerFlags {
                pure: false,
                cheats: false,
                instagib: false,
            },
        },
        world.clone(),
        world.clone(),
        &[],
        &[],
        Box::new(RhaiGametypeHost::compile(script).unwrap()),
        KnockbackScales::default(),
    )
    .unwrap();
    let players: BTreeMap<u8, PlayerProjection> = [(0, 0.0), (1, 1000.0), (63, 2000.0)]
        .into_iter()
        .map(|(slot, x)| {
            let mut pmove = PmoveState::new(Vec3::new(x, 0.0, 0.0));
            pmove.velocity = Vec3::new(0.0, 100.0, 0.0);
            (
                slot,
                PlayerProjection {
                    team: Team::Alpha,
                    alive: true,
                    health: 100.0,
                    armor: 0.0,
                    pmove,
                    view_angles: ViewAngles::ZERO,
                    noclip: false,
                },
            )
        })
        .collect();

    {
        let mut counts = world.0.lock().unwrap();
        *counts = TraceCounts {
            occluded: true,
            ..TraceCounts::default()
        };
    }
    let (current, lookahead) = game.wire_visibility_matrix(&players, &[]);
    assert!(current.iter().all(|visible| !visible));
    assert!(lookahead.iter().all(|visible| !visible));
    {
        let mut counts = world.0.lock().unwrap();
        assert_eq!(counts.points, [1, 1, 1]);
        assert_eq!(counts.sweeps, [1, 1, 1]);
        counts.points = [0; 3];
        counts.sweeps = [0; 3];
        counts.invalid_player = Some(0);
    }

    let (current, lookahead) = game.wire_visibility_matrix(&players, &[]);
    assert!(current.iter().all(|visible| !visible));
    assert!(lookahead.iter().all(|visible| !visible));
    {
        let mut counts = world.0.lock().unwrap();
        assert_eq!(counts.points, [1, 1, 1]);
        assert_eq!(counts.sweeps, [0, 1, 1]);
        counts.points = [0; 3];
        counts.sweeps = [0; 3];
        counts.occluded = false;
        counts.invalid_player = None;
    }

    let (current, lookahead) = game.wire_visibility_matrix(&players, &[]);
    let width = qf_protocol::types::MAX_SLOTS as usize;
    for viewer in [0_u8, 1, 63] {
        for target in [0_u8, 1, 63] {
            let key = usize::from(viewer) * width + usize::from(target);
            assert_eq!(current[key], viewer != target);
            assert!(!lookahead[key]);
        }
    }
    let counts = world.0.lock().unwrap();
    assert_eq!(counts.points, [0; 3]);
    assert_eq!(counts.sweeps, [0; 3]);
}
