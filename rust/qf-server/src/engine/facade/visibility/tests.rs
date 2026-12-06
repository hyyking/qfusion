use super::*;
use crate::gametype::RhaiGametypeHost;
use crate::settings::MatchSettings;
use qf_protocol::ServerFlags;
use qf_sim::entities::BrushModels;
use qf_sim::movement::pmove::{PmTrace, PmoveWorld};
use std::sync::{
    Mutex,
    atomic::{AtomicU32, AtomicUsize, Ordering},
};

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
        MatchSettings::new(),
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

#[derive(Default)]
struct DirectionalWorld {
    open_ray: Mutex<Option<(Vec3, Vec3)>>,
    cross_rays: Mutex<Vec<(Vec3, Vec3)>>,
}

impl PmoveWorld for DirectionalWorld {
    fn trace(&self, start: Vec3, _: Vec3, _: Vec3, end: Vec3, _: u32) -> PmTrace {
        let mut trace = PmTrace::miss(end);
        if start[0] != end[0] {
            self.cross_rays.lock().unwrap().push((start, end));
            if *self.open_ray.lock().unwrap() != Some((start, end)) {
                trace.fraction = 0.5;
            }
        }
        trace
    }

    fn point_contents(&self, _: Vec3) -> u32 {
        0
    }
}

impl BrushModels for DirectionalWorld {
    fn model_bounds(&self, _: usize) -> Option<(Vec3, Vec3)> {
        None
    }

    fn box_touches_model(&self, _: usize, _: Vec3, _: Vec3, _: Vec3) -> bool {
        false
    }
}

#[test]
fn wire_hull_and_lookahead_remain_directional_and_sample_exactly() {
    let world = Arc::new(DirectionalWorld::default());
    let game = test_game(world.clone(), world.clone());
    let player = |origin| PlayerProjection {
        team: Team::Alpha,
        alive: true,
        health: 100.0,
        armor: 0.0,
        pmove: PmoveState::new(origin),
        view_angles: ViewAngles::ZERO,
        noclip: false,
    };
    let mut players = BTreeMap::from([
        (0, player(Vec3::ZERO)),
        (1, player(Vec3::new(100.0, 0.0, 0.0))),
    ]);
    let viewer_eye = players[&0].eye_position();
    let target_eye = players[&1].eye_position();
    let samples = Impl::wire_hull_sample_points(&players[&1].pmove);
    *world.open_ray.lock().unwrap() = Some((viewer_eye, samples[6]));

    let (current, lookahead) = game.wire_visibility_matrix(&players, &[]);
    let width = qf_protocol::types::MAX_SLOTS as usize;
    assert!(current[1]);
    assert!(!current[width]);
    assert!(!lookahead[1]);
    assert!(!lookahead[width]);
    let rays = world.cross_rays.lock().unwrap();
    let actual: Vec<_> = rays
        .iter()
        .filter_map(|(start, end)| (*start == viewer_eye).then_some(*end))
        .collect();
    let expected: Vec<_> = std::iter::once(target_eye).chain(samples).collect();
    assert_eq!(actual, expected);
    drop(rays);

    players.get_mut(&0).unwrap().pmove.velocity = Vec3::new(0.0, 100.0, 0.0);
    let future_eye = viewer_eye + Vec3::new(0.0, 100.0, 0.0) * WIRE_LOOKAHEAD_SECONDS;
    *world.open_ray.lock().unwrap() = Some((future_eye, samples[6]));
    world.cross_rays.lock().unwrap().clear();
    let (current, lookahead) = game.wire_visibility_matrix(&players, &[]);
    assert!(!current[1]);
    assert!(!current[width]);
    assert!(lookahead[1]);
    assert!(!lookahead[width]);
    let rays = world.cross_rays.lock().unwrap();
    let actual: Vec<_> = rays
        .iter()
        .filter_map(|(start, end)| (*start == future_eye).then_some(*end))
        .collect();
    let expected: Vec<_> = std::iter::once(target_eye)
        .chain(samples[3..].iter().copied())
        .collect();
    assert_eq!(actual, expected);
}

#[derive(Default)]
struct RayWorld {
    world_fraction: AtomicU32,
    model_fraction: AtomicU32,
    model_traces: AtomicUsize,
}

impl PmoveWorld for RayWorld {
    fn trace(&self, _: Vec3, _: Vec3, _: Vec3, end: Vec3, _: u32) -> PmTrace {
        let mut trace = PmTrace::miss(end);
        trace.fraction = f32::from_bits(self.world_fraction.load(Ordering::Relaxed));
        trace
    }

    fn point_contents(&self, _: Vec3) -> u32 {
        0
    }
}

impl BrushModels for RayWorld {
    fn model_bounds(&self, _: usize) -> Option<(Vec3, Vec3)> {
        None
    }

    fn box_touches_model(&self, _: usize, _: Vec3, _: Vec3, _: Vec3) -> bool {
        false
    }

    fn trace_model(
        &self,
        _: usize,
        _: &ModelPose,
        (_, end, _, _): (Vec3, Vec3, Vec3, Vec3),
        _: u32,
    ) -> Option<qf_content::bsp::Trace> {
        self.model_traces.fetch_add(1, Ordering::Relaxed);
        Some(qf_content::bsp::Trace {
            fraction: f32::from_bits(self.model_fraction.load(Ordering::Relaxed)),
            end_position: end,
            plane: None,
            contents: 0,
            surface_flags: 0,
            shader: None,
            start_solid: false,
            all_solid: false,
        })
    }
}

fn test_game(world: Arc<dyn GameWorld>, models: Arc<dyn GameModels>) -> Impl {
    let script = r#"
        fn spawn_filter() { #{mode_tag: "test", team_based: false, spawn_pickups: false, max_players_in_team: 0} }
        fn init(g) { }
        fn tick(g) { }
    "#;
    Impl::with_world(
        ServerConfig {
            seed: 1,
            max_clients: 64,
            flags: ServerFlags {
                pure: false,
                cheats: false,
                instagib: false,
            },
        },
        world,
        models,
        &[],
        &[],
        Box::new(RhaiGametypeHost::compile(script).unwrap()),
        MatchSettings::new(),
    )
    .unwrap()
}

#[test]
fn boolean_los_short_circuits_without_changing_exact_swept_fraction() {
    let world = Arc::new(RayWorld::default());
    let game = test_game(world.clone(), world.clone());
    let mover = [qf_sim::entities::MoverPose {
        entity: 1,
        model: 1,
        origin: Vec3::new(5.0, 0.0, 0.0),
        angles: Vec3::new(0.0, 45.0, 0.0),
    }];
    let end = Vec3::new(10.0, 0.0, 0.0);
    world
        .world_fraction
        .store(0.6_f32.to_bits(), Ordering::Relaxed);
    world
        .model_fraction
        .store(0.2_f32.to_bits(), Ordering::Relaxed);
    assert_eq!(game.trace_fraction(Vec3::ZERO, end, &mover), 0.2);
    assert_eq!(world.model_traces.load(Ordering::Relaxed), 1);
    assert!(!game.trace_los(Vec3::ZERO, end, &mover));
    assert_eq!(world.model_traces.load(Ordering::Relaxed), 1);

    world
        .world_fraction
        .store(1.0_f32.to_bits(), Ordering::Relaxed);
    assert!(!game.trace_los(Vec3::ZERO, end, &mover));
    assert_eq!(world.model_traces.load(Ordering::Relaxed), 2);
    world
        .model_fraction
        .store(1.0_f32.to_bits(), Ordering::Relaxed);
    assert!(game.trace_los(Vec3::ZERO, end, &mover));
    world
        .model_fraction
        .store(f32::NAN.to_bits(), Ordering::Relaxed);
    assert!(!game.trace_los(Vec3::ZERO, end, &mover));
    assert!(!game.trace_los(Vec3::new(f32::NAN, 0.0, 0.0), end, &mover));
}

fn world_loop(key: u32, volume: f32) -> NetGameEvent {
    NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStart {
        key,
        sound: qf_sim::sound::SoundName::Path(format!("sounds/world/{key}")),
        position: qf_sim::sound::SoundPosition::World {
            origin: Vec3::new(key as f32, 0.0, 0.0),
            attenuation: 1.0,
        },
        volume,
    })
}

#[test]
fn loop_reconciliation_preserves_payload_restart_order_and_late_join() {
    use crate::test_world::EmptyWorld;
    use qf_sim::movement::player::NoclipPlayer;

    let world = Arc::new(EmptyWorld);
    let mut game = test_game(world.clone(), world);
    for slot in [0, 1] {
        game.sim.add_player(
            slot,
            WalkPlayer::from_noclip(&NoclipPlayer {
                position: Vec3::ZERO,
                view_angles: ViewAngles::ZERO,
            }),
        );
        game.sim
            .map_mut()
            .with_player_mut(usize::from(slot), |player| player.team = Team::Spectator)
            .unwrap();
    }
    let viewer = SlotId::new(0).unwrap();
    let late = SlotId::new(1).unwrap();
    let first = world_loop(10, 0.5);
    let second = world_loop(20, 0.5);
    assert_eq!(
        game.filter_events_for_recipient(viewer, &[second.clone(), first.clone()]),
        vec![first.clone(), second.clone()]
    );
    assert!(game.filter_events_for_recipient(viewer, &[]).is_empty());

    let changed = world_loop(10, 0.75);
    assert_eq!(
        game.filter_events_for_recipient(viewer, std::slice::from_ref(&changed)),
        vec![changed.clone()]
    );
    let stop = NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStop { key: 10 });
    let restarted = world_loop(10, 1.0);
    assert_eq!(
        game.filter_events_for_recipient(viewer, &[first.clone(), stop.clone(), restarted.clone()]),
        vec![first, stop.clone(), restarted.clone()]
    );
    assert_eq!(
        game.filter_events_for_recipient(late, &[]),
        vec![restarted, second.clone()]
    );
    assert_eq!(
        game.filter_events_for_recipient(viewer, std::slice::from_ref(&stop)),
        vec![stop]
    );
    assert!(game.filter_events_for_recipient(viewer, &[]).is_empty());

    let local = NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStart {
        key: 20,
        sound: qf_sim::sound::SoundName::Path("sounds/local".into()),
        position: qf_sim::sound::SoundPosition::Local,
        volume: 1.0,
    });
    assert_eq!(
        game.filter_events_for_recipient(viewer, std::slice::from_ref(&local)),
        vec![local]
    );
    assert!(game.filter_events_for_recipient(viewer, &[]).is_empty());
}
