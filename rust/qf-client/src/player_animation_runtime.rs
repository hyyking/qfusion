use std::collections::{BTreeMap, HashSet, VecDeque};

use qf_content::assets::{AssetManager, paths::models};
use qf_content::iqm::{IqmBoneRotation, IqmFrameSample};
use qf_content::player_animation::{
    AnimationChannel, FrameSample, PlayerAnimation, PlayerAnimationConfig, PlayerAnimationState,
    PlayerPart,
};
use qf_math::{Angles, Vec3, angle_mod};
use qf_render::model::SkeletalPose;
use qf_sim::combat::WeaponId;
use qf_sim::movement::pmove::{
    MASK_PLAYERSOLID, MASK_WATER, PLAYER_CROUCH_MAXS, PLAYER_STAND_MAXS, PLAYER_STAND_MINS,
    PmEvent, PmoveWorld, STEP_SIZE,
};

use crate::content::LoadedMap;
use crate::player_animation_inputs::{
    PlayerAnimationEventKind, PlayerAnimationInputs, PlayerAnimationPart, TimedAnimationEvent,
    classify_actor_animation_event_for_pose, classify_jump_animation, classify_player_animation,
};
use crate::session::SessionSnapshot;

pub(crate) fn motion_environment(
    world: &dyn PmoveWorld,
    origin: Vec3,
    crouching: bool,
) -> (bool, bool) {
    let maxs = if crouching {
        PLAYER_CROUCH_MAXS
    } else {
        PLAYER_STAND_MAXS
    };
    let trace = world.trace(
        origin,
        PLAYER_STAND_MINS,
        maxs,
        origin - Vec3::Z * (1.6 * STEP_SIZE),
        MASK_PLAYERSOLID,
    );
    let airborne = trace.entity == -1
        || (trace.fraction < 1.0 && trace.plane_normal.z < 0.7 && !trace.start_solid);
    let feet = origin + Vec3::Z * (PLAYER_STAND_MINS.z + 1.0);
    let in_water = world.point_contents(feet) & MASK_WATER != 0;
    let swimming =
        in_water && (airborne || world.point_contents(feet + Vec3::Z * 26.0) & MASK_WATER != 0);
    (airborne, swimming)
}

fn normalized_angle(angle: f32) -> f32 {
    let wrapped = angle_mod(angle);
    if wrapped > 180.0 {
        wrapped - 360.0
    } else {
        wrapped
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct BodyAngles {
    lower: [f32; 2],
    upper: [f32; 2],
    head: [f32; 2],
}

fn body_angles(velocity: Vec3, yaw: f32, yaw_velocity: f32, view_pitch: f32) -> BodyAngles {
    let velocity = Vec3::new(velocity.x, velocity.y, 0.0);
    let mut lean = BodyAngles::default();
    if velocity.length_fast() * 0.04 > 1.0 {
        let axis = Angles::from_yaw(yaw).to_axis();
        let front = 0.04 * velocity.dot(axis.rows[0]);
        if front.abs() > 0.1 {
            lean.lower[0] += front;
            lean.upper[0] -= front * 0.25;
            lean.head[0] -= front * 0.5;
        }
        let turning = front * 0.001 * yaw_velocity * 75.0;
        lean.lower[1] -= turning * 0.5;
        lean.upper[1] += turning * 1.75;
        lean.head[1] -= turning * 0.35;

        let side = 0.04 * velocity.dot(axis.rows[1]);
        if side.abs() > 1.0 {
            lean.lower[1] -= side * 0.5;
            lean.upper[1] += side * 0.5;
            lean.head[1] += side * 0.25;
        }
        lean.lower[0] = lean.lower[0].clamp(-45.0, 45.0);
        lean.lower[1] = lean.lower[1].clamp(-15.0, 15.0);
        lean.upper[0] = lean.upper[0].clamp(-45.0, 45.0);
        lean.upper[1] = lean.upper[1].clamp(-20.0, 20.0);
        lean.head[0] = lean.head[0].clamp(-45.0, 45.0);
        lean.head[1] = lean.head[1].clamp(-20.0, 20.0);
    }
    let entity_pitch = -view_pitch;
    lean.upper[0] += entity_pitch;
    lean.head[0] += entity_pitch / 3.0;
    for angle in lean
        .lower
        .iter_mut()
        .chain(&mut lean.upper)
        .chain(&mut lean.head)
    {
        *angle = normalized_angle(*angle);
    }
    lean
}

#[derive(Default)]
struct MotionHistory {
    last_tick: Option<u32>,
    last_yaw: Option<f32>,
    samples: VecDeque<(Vec3, f32)>,
}

impl MotionHistory {
    fn update(&mut self, snapshot_tick: u32, velocity: Vec3, yaw: f32) -> (Vec3, f32) {
        if self.last_tick != Some(snapshot_tick) {
            let yaw_delta = self
                .last_yaw
                .map_or(0.0, |previous| normalized_angle(yaw - previous))
                .clamp(-35.0, 35.0);
            self.last_tick = Some(snapshot_tick);
            self.last_yaw = Some(yaw);
            self.samples
                .push_back((Vec3::new(velocity.x, velocity.y, 0.0), yaw_delta));
            if self.samples.len() > 3 {
                self.samples.pop_front();
            }
        }
        let count = self.samples.len() as f32;
        let (velocity, yaw) = self
            .samples
            .iter()
            .fold((Vec3::ZERO, 0.0), |(velocity, yaw), (v, y)| {
                (velocity + *v, yaw + *y)
            });
        (velocity / count, yaw / count)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct AnimationInput {
    pub slot: usize,
    pub teleport_seq: u8,
    pub velocity: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub crouching: bool,
    pub airborne: bool,
    pub swimming: bool,
    pub weapon: Option<WeaponId>,
}

struct PlayerState {
    teleport_seq: u8,
    playback: PlayerAnimationState,
    motion: MotionHistory,
    last_sample_ms: u64,
    jumped_left: bool,
    pain_rng: qf_sim::rng::Rng,
}

impl PlayerState {
    fn new(slot: usize, teleport_seq: u8) -> Self {
        Self {
            teleport_seq,
            playback: PlayerAnimationState::default(),
            motion: MotionHistory::default(),
            last_sample_ms: 0,
            jumped_left: false,
            pain_rng: qf_sim::rng::Rng::substream(slot as u64, u64::from(teleport_seq), 0),
        }
    }
}

pub(crate) struct PlayerAnimator {
    config: PlayerAnimationConfig,
    upper_root: Option<usize>,
    upper_rotators: Vec<usize>,
    head_rotators: Vec<usize>,
    players: BTreeMap<usize, PlayerState>,
    pending: Vec<TimedAnimationEvent>,
}

impl PlayerAnimator {
    pub fn load(assets: &AssetManager) -> Result<Self, String> {
        Self::load_model(
            assets,
            models::DEFAULT_PLAYER_MODEL,
            models::DEFAULT_PLAYER_ANIMATION,
        )
    }

    pub fn load_model(
        assets: &AssetManager,
        model_path: &str,
        animation_path: &str,
    ) -> Result<Self, String> {
        let model = assets.iqm(model_path).map_err(|error| error.to_string())?;
        if model.joints.is_empty() || model.frames.is_empty() {
            return Err(format!("{} has no skeletal animation frames", model_path));
        }
        let text = assets
            .read(animation_path)
            .map_err(|error| format!("{animation_path}: {error}"))?;
        let config = PlayerAnimationConfig::parse(&text, model.frames.len())
            .map_err(|error| format!("{animation_path}: {error}"))?;
        let resolve = |name: &str| {
            model
                .joints
                .iter()
                .position(|joint| joint.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| format!("animation bone '{name}' is missing"))
        };
        let upper_root = config
            .upper_root
            .as_deref()
            .map(|name| resolve(name))
            .transpose()?;
        let upper_rotators = config
            .upper_rotators
            .iter()
            .map(|name| resolve(name))
            .collect::<Result<Vec<_>, _>>()?;
        let head_rotators = config
            .head_rotators
            .iter()
            .map(|name| resolve(name))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            config,
            upper_root,
            upper_rotators,
            head_rotators,
            players: BTreeMap::new(),
            pending: Vec::new(),
        })
    }

    pub fn update(
        &mut self,
        now_ms: u64,
        presentation_time: Option<(u32, f32)>,
        snapshot_tick: u32,
        inputs: &[AnimationInput],
        events: &[TimedAnimationEvent],
    ) -> BTreeMap<usize, SkeletalPose> {
        const MAX_PENDING: usize = 4096;
        const TICK_MS: f64 = 8.0;
        // Keep room for events timestamped before the local session began.
        const CLOCK_ORIGIN_MS: u64 = (u32::MAX as u64 + 1) * 8;
        let now_ms = now_ms.saturating_add(CLOCK_ORIGIN_MS);

        let visible: HashSet<_> = inputs.iter().map(|input| input.slot).collect();
        self.players.retain(|slot, _| visible.contains(slot));
        self.pending.retain(|event| visible.contains(&event.actor));
        let mut reset = HashSet::new();
        for input in inputs {
            if self
                .players
                .get(&input.slot)
                .is_some_and(|state| state.teleport_seq != input.teleport_seq)
            {
                self.players.remove(&input.slot);
                reset.insert(input.slot);
            }
            self.players
                .entry(input.slot)
                .or_insert_with(|| PlayerState::new(input.slot, input.teleport_seq));
        }
        self.pending.retain(|event| !reset.contains(&event.actor));
        self.pending.extend(
            events
                .iter()
                .copied()
                .filter(|event| visible.contains(&event.actor) && !reset.contains(&event.actor)),
        );
        if self.pending.len() > MAX_PENDING {
            let excess = self.pending.len() - MAX_PENDING;
            self.pending.drain(..excess);
            tracing::warn!(dropped = excess, "player animation event queue overflow");
        }

        let mut due = Vec::new();
        if let Some((tick, fraction)) = presentation_time {
            self.pending
                .sort_by_key(|event| event.server_tick.wrapping_sub(tick) as i32);
            let split = self
                .pending
                .partition_point(|event| (event.server_tick.wrapping_sub(tick) as i32) <= 0);
            due.extend(self.pending.drain(..split).map(|event| {
                let delta_ticks = event.server_tick.wrapping_sub(tick) as i32;
                let age_ms =
                    ((f64::from(fraction) - f64::from(delta_ticks)) * TICK_MS).max(0.0) as u64;
                (event, now_ms.saturating_sub(age_ms))
            }));
        }

        let mut poses = BTreeMap::new();
        for input in inputs {
            let state = self
                .players
                .get_mut(&input.slot)
                .expect("player registered");
            let (velocity, yaw_velocity) =
                state
                    .motion
                    .update(snapshot_tick, input.velocity, input.yaw);
            let (lower, upper) = classify_player_animation(PlayerAnimationInputs {
                velocity,
                yaw: input.yaw,
                crouching: input.crouching,
                airborne: input.airborne,
                swimming: input.swimming,
                weapon: input.weapon,
            });
            state
                .playback
                .set_animation(PlayerPart::Lower, AnimationChannel::Base, lower);
            state
                .playback
                .set_animation(PlayerPart::Upper, AnimationChannel::Base, upper);
            for (event, started_ms) in due.iter().filter(|(event, _)| event.actor == input.slot) {
                let Some((part, animation)) =
                    event_animation(state, &event.kind, velocity, input.yaw)
                else {
                    continue;
                };
                state.playback.set_animation_at(
                    part,
                    AnimationChannel::Event,
                    animation,
                    *started_ms,
                );
                let sample_time = (*started_ms).max(state.last_sample_ms).min(now_ms);
                state.playback.sample(sample_time, &self.config);
                state.last_sample_ms = sample_time;
            }
            let frames = state.playback.sample(now_ms, &self.config);
            state.last_sample_ms = now_ms;
            let angles = body_angles(velocity, input.yaw, yaw_velocity, input.pitch);
            let mut rotations =
                Vec::with_capacity(self.upper_rotators.len() + self.head_rotators.len());
            append_rotations(&mut rotations, &self.upper_rotators, angles.upper);
            append_rotations(&mut rotations, &self.head_rotators, angles.head);
            poses.insert(
                input.slot,
                SkeletalPose {
                    lower: iqm_frame(frames[0]),
                    upper: iqm_frame(frames[1]),
                    upper_root: self.upper_root,
                    rotations,
                    root_pitch_roll: angles.lower,
                },
            );
        }
        poses
    }

    pub fn update_snapshot(
        &mut self,
        now_ms: u64,
        snapshot: &SessionSnapshot,
        events: &[TimedAnimationEvent],
        map: &LoadedMap,
    ) -> BTreeMap<usize, SkeletalPose> {
        let bsp = qf_sim::movement::bsp_world::BspWorld::new(&map.bsp);
        let world = qf_sim::entities::MoverWorld::new(&bsp, map.bsp.as_ref(), &snapshot.movers);
        let inputs = snapshot
            .players
            .iter()
            .filter(|player| {
                !player.is_local && player.alive && snapshot.chase_target != Some(player.slot)
            })
            .map(|player| {
                let (airborne, swimming) = motion_environment(&world, player.origin, player.crouch);
                AnimationInput {
                    slot: player.slot,
                    teleport_seq: player.teleport_seq,
                    velocity: player.velocity,
                    yaw: player.yaw,
                    pitch: player.pitch,
                    crouching: player.crouch,
                    airborne,
                    swimming,
                    weapon: player.held_weapon,
                }
            })
            .collect::<Vec<_>>();
        let presentation = snapshot.presentation_time;
        self.update(
            now_ms,
            presentation.map(|time| (time.tick, time.fraction)),
            presentation.map_or((now_ms / 8) as u32, |time| time.source_tick),
            &inputs,
            events,
        )
    }
}

fn event_animation(
    state: &mut PlayerState,
    kind: &PlayerAnimationEventKind,
    velocity: Vec3,
    yaw: f32,
) -> Option<(PlayerPart, PlayerAnimation)> {
    if matches!(kind, PlayerAnimationEventKind::Pain)
        || matches!(
            kind,
            PlayerAnimationEventKind::Pmove(event)
                if event.event == PmEvent::Fall && event.parameter > 10
        )
    {
        let animation = match state.pain_rng.below(3) {
            0 => PlayerAnimation::TorsoPain1,
            1 => PlayerAnimation::TorsoPain2,
            _ => PlayerAnimation::TorsoPain3,
        };
        return Some((PlayerPart::Upper, animation));
    }
    if let PlayerAnimationEventKind::Pmove(event) = kind {
        match event.event {
            PmEvent::Dash => {
                state.jumped_left = true;
                if !(0..=3).contains(&event.parameter) {
                    tracing::warn!(
                        direction = event.parameter,
                        "invalid dash animation direction"
                    );
                    return None;
                }
            }
            PmEvent::WallJump | PmEvent::WallJumpFailed
                if event.parameter < 0
                    || event.parameter as usize
                        >= qf_sim::movement::directions::DIRECTIONS.len() =>
            {
                tracing::warn!(direction = event.parameter, "invalid wall-jump direction");
            }
            PmEvent::Jump => {
                let horizontal = Vec3::new(velocity.x, velocity.y, 0.0);
                if horizontal.length() >= 100.0
                    && horizontal
                        .normalized_or(Vec3::ZERO)
                        .dot(Angles::from_yaw(yaw).to_vectors().forward)
                        > 0.25
                {
                    state.jumped_left = !state.jumped_left;
                }
                return Some((
                    PlayerPart::Lower,
                    classify_jump_animation(velocity, yaw, state.jumped_left),
                ));
            }
            _ => {}
        }
    }
    classify_actor_animation_event_for_pose(kind, yaw).map(|(part, animation)| {
        let part = match part {
            PlayerAnimationPart::Lower => PlayerPart::Lower,
            PlayerAnimationPart::Upper => PlayerPart::Upper,
        };
        (part, animation)
    })
}

fn iqm_frame(frame: FrameSample) -> IqmFrameSample {
    IqmFrameSample {
        old_frame: frame.old_frame,
        frame: frame.frame,
        fraction: frame.fraction,
    }
}

fn append_rotations(rotations: &mut Vec<IqmBoneRotation>, joints: &[usize], angles: [f32; 2]) {
    if joints.is_empty() {
        return;
    }
    let count = joints.len() as f32;
    rotations.extend(joints.iter().map(|&joint| IqmBoneRotation {
        joint,
        angles: [angles[0] / count, 0.0, angles[1] / count],
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use qf_content::iqm::IqmAnimationRig;
    use qf_sim::movement::pmove::{CONTENTS_WATER, PmTrace, PredictedEvent};

    fn animation_test_controller() -> PlayerAnimator {
        let config = (0..49)
            .map(|index| format!("{} {} 0 10\n", index * 4, index * 4 + 3))
            .collect::<String>();
        PlayerAnimator {
            config: PlayerAnimationConfig::parse(config.as_bytes(), 196).unwrap(),
            upper_root: None,
            upper_rotators: Vec::new(),
            head_rotators: Vec::new(),
            players: BTreeMap::new(),
            pending: Vec::new(),
        }
    }

    fn animation_test_input(slot: usize, speed: f32, teleport_seq: u8) -> AnimationInput {
        AnimationInput {
            slot,
            teleport_seq,
            velocity: Vec3::new(speed, 0.0, 0.0),
            yaw: 0.0,
            pitch: 0.0,
            crouching: false,
            airborne: false,
            swimming: false,
            weapon: None,
        }
    }

    struct TestWorld {
        grounded: bool,
        water_top: f32,
    }

    impl PmoveWorld for TestWorld {
        fn trace(&self, _start: Vec3, _mins: Vec3, _maxs: Vec3, end: Vec3, _mask: u32) -> PmTrace {
            if self.grounded {
                PmTrace {
                    fraction: 0.5,
                    end_position: end,
                    plane_normal: Vec3::Z,
                    surface_flags: 0,
                    contents: 0,
                    entity: 0,
                    start_solid: false,
                    all_solid: false,
                }
            } else {
                PmTrace::miss(end)
            }
        }

        fn point_contents(&self, point: Vec3) -> u32 {
            if point.z <= self.water_top {
                CONTENTS_WATER
            } else {
                0
            }
        }
    }

    #[test]
    fn animation_environment_distinguishes_shallow_and_airborne_water() {
        let mut world = TestWorld {
            grounded: true,
            water_top: -20.0,
        };
        assert_eq!(
            motion_environment(&world, Vec3::ZERO, false),
            (false, false)
        );
        world.grounded = false;
        assert_eq!(motion_environment(&world, Vec3::ZERO, false), (true, true));
        world.grounded = true;
        world.water_top = 8.0;
        assert_eq!(motion_environment(&world, Vec3::ZERO, true), (false, true));
    }

    #[test]
    fn animation_lean_combines_motion_and_view_pitch() {
        let angles = body_angles(Vec3::new(300.0, 0.0, 0.0), 0.0, 0.0, 30.0);
        assert!((angles.lower[0] - 12.0).abs() < 0.02);
        assert!((angles.upper[0] + 33.0).abs() < 0.02);
        assert!((angles.head[0] + 16.0).abs() < 0.02);
        let sideways = body_angles(Vec3::new(0.0, 300.0, 0.0), 0.0, 0.0, 0.0);
        assert!((sideways.lower[1] + 6.0).abs() < 0.02);
        assert!((sideways.upper[1] - 6.0).abs() < 0.02);
    }

    #[test]
    fn animation_motion_history_samples_each_snapshot_once() {
        let mut history = MotionHistory::default();
        history.update(1, Vec3::new(30.0, 0.0, 0.0), 179.0);
        history.update(1, Vec3::new(90.0, 0.0, 0.0), 179.0);
        let (velocity, yaw_velocity) = history.update(2, Vec3::new(60.0, 0.0, 0.0), -179.0);
        assert_eq!(velocity, Vec3::new(45.0, 0.0, 0.0));
        assert!((yaw_velocity - 1.0).abs() < 0.01);
    }

    #[test]
    fn animation_players_have_independent_playback() {
        let mut animator = animation_test_controller();
        let inputs = [
            animation_test_input(1, 0.0, 0),
            animation_test_input(2, 300.0, 0),
        ];
        let first = animator.update(1_000, Some((100, 0.0)), 100, &inputs, &[]);
        assert_ne!(first[&1].lower.frame, first[&2].lower.frame);
        let later = animator.update(1_100, Some((112, 0.5)), 112, &inputs, &[]);
        assert_ne!(first[&1].lower.frame, later[&1].lower.frame);
        assert_ne!(later[&1].lower.frame, later[&2].lower.frame);
    }

    #[test]
    fn animation_events_wait_for_presentation_and_reset_on_teleport() {
        let mut animator = animation_test_controller();
        let mut input = animation_test_input(1, 0.0, 0);
        let base = animator.update(1_000, Some((100, 0.0)), 100, &[input], &[])[&1]
            .lower
            .frame;
        let event = TimedAnimationEvent {
            actor: 1,
            server_tick: 102,
            kind: PlayerAnimationEventKind::Pmove(PredictedEvent {
                event: PmEvent::Dash,
                parameter: 0,
            }),
        };
        let before = animator.update(1_008, Some((101, 0.0)), 101, &[input], &[event]);
        assert_eq!(before[&1].lower.frame, base);
        let during = animator.update(1_016, Some((102, 0.0)), 102, &[input], &[]);
        assert_ne!(during[&1].lower.frame, base);
        input.teleport_seq = 1;
        let after = animator.update(1_024, Some((103, 0.0)), 103, &[input], &[]);
        assert_eq!(after[&1].lower.frame, base);
    }

    #[test]
    fn animation_late_event_uses_its_server_tick() {
        let mut animator = animation_test_controller();
        let input = animation_test_input(1, 0.0, 0);
        animator.update(0, Some((100, 0.0)), 100, &[input], &[]);
        let event = TimedAnimationEvent {
            actor: 1,
            server_tick: 91,
            kind: PlayerAnimationEventKind::Pmove(PredictedEvent {
                event: PmEvent::Dash,
                parameter: 0,
            }),
        };
        let poses = animator.update(8, Some((101, 0.0)), 101, &[input], &[event]);
        assert!(
            poses[&1].lower.fraction > 0.7,
            "late animation must already be in progress"
        );
    }

    #[test]
    fn animation_redaction_discards_queued_actor_events() {
        let mut animator = animation_test_controller();
        let input = animation_test_input(1, 0.0, 0);
        let initial = animator.update(1_000, Some((100, 0.0)), 100, &[input], &[]);
        let base = initial[&1].lower.frame;
        let event = TimedAnimationEvent {
            actor: 1,
            server_tick: 102,
            kind: PlayerAnimationEventKind::Pmove(PredictedEvent {
                event: PmEvent::Dash,
                parameter: 0,
            }),
        };
        animator.update(1_008, Some((101, 0.0)), 101, &[input], &[event]);
        animator.update(1_012, Some((101, 0.5)), 101, &[], &[]);
        let visible_again = animator.update(1_016, Some((102, 0.0)), 102, &[input], &[]);
        assert_eq!(visible_again[&1].lower.frame, base);
    }

    #[test]
    fn animation_event_order_survives_server_tick_wrap() {
        let mut animator = animation_test_controller();
        let input = animation_test_input(1, 0.0, 0);
        let event = TimedAnimationEvent {
            actor: 1,
            server_tick: 0,
            kind: PlayerAnimationEventKind::Pmove(PredictedEvent {
                event: PmEvent::Dash,
                parameter: 0,
            }),
        };
        let before = animator.update(0, Some((u32::MAX, 0.0)), u32::MAX, &[input], &[event]);
        let after = animator.update(8, Some((0, 0.0)), 0, &[input], &[]);
        assert_ne!(before[&1].lower.frame, after[&1].lower.frame);
    }

    #[test]
    fn animation_running_jumps_alternate_legs() {
        let mut animator = animation_test_controller();
        let input = animation_test_input(1, 300.0, 0);
        animator.update(1_000, Some((100, 0.0)), 100, &[input], &[]);
        let jump = |server_tick| TimedAnimationEvent {
            actor: 1,
            server_tick,
            kind: PlayerAnimationEventKind::Pmove(PredictedEvent {
                event: PmEvent::Jump,
                parameter: 0,
            }),
        };
        let first = animator.update(1_008, Some((101, 0.0)), 101, &[input], &[jump(101)]);
        let second = animator.update(1_016, Some((102, 0.0)), 102, &[input], &[jump(102)]);
        assert_ne!(first[&1].lower.frame, second[&1].lower.frame);
    }

    #[test]
    fn animation_jump_pad_plays_neutral_jump() {
        let mut state = PlayerState::new(1, 0);
        let event = PlayerAnimationEventKind::Pmove(PredictedEvent {
            event: PmEvent::JumpPad,
            parameter: 0,
        });
        assert_eq!(
            event_animation(&mut state, &event, Vec3::ZERO, 0.0),
            Some((PlayerPart::Lower, PlayerAnimation::LegsJumpNeutral))
        );
    }

    #[test]
    fn animation_pain_uses_multiple_legacy_reactions() {
        let mut state = PlayerState::new(1, 0);
        let reactions = (0..16)
            .filter_map(|_| {
                event_animation(&mut state, &PlayerAnimationEventKind::Pain, Vec3::ZERO, 0.0)
            })
            .map(|(_, animation)| animation)
            .collect::<HashSet<_>>();
        assert!(reactions.len() > 1);
    }

    #[test]
    fn animation_stock_player_config_and_frames_drive_skinning() {
        let directory = std::env::var_os("QF_BASEWSW")
            .or_else(|| std::env::var_os("WARSOW_BASEWSW"))
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(r"C:\Program Files (x86)\Warsow 2.1\basewsw")
            });
        let archive = directory.join("data0_21pure.pk3");
        if !archive.is_file() {
            eprintln!("skipped: {} not found", archive.display());
            return;
        }
        let mut assets = AssetManager::new();
        assets.mount_pk3(&archive).unwrap();
        let mut animator = PlayerAnimator::load(&assets).unwrap();
        let rig = IqmAnimationRig::new(assets.iqm(models::DEFAULT_PLAYER_MODEL).unwrap()).unwrap();
        let input = animation_test_input(1, 300.0, 0);
        let first = animator.update(1_000, Some((100, 0.0)), 100, &[input], &[]);
        let later = animator.update(1_277, Some((134, 0.625)), 134, &[input], &[]);
        let bake = |pose: &SkeletalPose| {
            rig.bake(pose.lower, pose.upper, pose.upper_root, &pose.rotations)
                .unwrap()
        };
        let first = bake(&first[&1]);
        let later = bake(&later[&1]);
        assert!(
            first.surfaces.iter().zip(&later.surfaces).any(|(a, b)| {
                a.positions
                    .iter()
                    .zip(&b.positions)
                    .any(|(a, b)| (*a - *b).length_squared() > 0.0001)
            }),
            "stock player geometry did not change between animation times"
        );
    }
}
