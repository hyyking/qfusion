//! Client-side game audio glue.
//!
//! [`crate::audio::FrameAudio`] bundles one render/simulation frame of listener, weapon, movement, trigger,
//! projectile, pickup, and mover data. [`crate::audio::GameSound`] owns the default audio device and runtime
//! system, schedules static and speaker/mover preloads, translates simulation events into non-blocking
//! audio requests, and polls asynchronous load diagnostics. Construction fails when the default audio
//! device or audio loading worker cannot be started.

use std::collections::VecDeque;
use std::sync::Arc;

use qf_audio::spatial::{RaycastWorld, RoomReverb, estimate_room_reverb};
use qf_audio::system::{AudioCompletionError, AudioCompletionOutcome};
use qf_audio::{AudioDevice, AudioError, AudioSystem};
use qf_content::assets::paths::sounds;
use qf_content::assets::{AssetKind, AssetManager, AssetReference};
use qf_sim::combat::{Inventory, Projectile, WeaponEvent, WeaponId};
use qf_sim::entities::{MoverPose, TriggerEvent};
use qf_sim::movement::pmove::{PmEvent, PredictedEvent};
use qf_sim::sound::{
    ATTN_NORM, MoverSounds, SOUND_ROCKET_EXPLOSION, SOUND_TELEPORT_IN, SOUND_TELEPORT_OUT,
    SOUND_WEAPON_HIT, SoundChannel, SoundEvent, SoundName, SoundPosition, WeaponSounds,
    sound_for_pmove_event,
};

use crate::session::{AttributedMovementEvent, AudioInitData, CombatFeedback, SessionActiveView};

const EXPLOSION_SOUND: &str = SOUND_ROCKET_EXPLOSION;
const TEST_SOUND: &str = sounds::MENU_OK;
const LOCAL_ECHO_LIMIT_MS: u64 = 1_000;
const LOCAL_ECHO_CAPACITY: usize = 64;
const LOCAL_ECHO_TICK_WINDOW: u32 = 125;

/// Distinct local predicted shot credits. Protocol WeaponEvents have no shot ID or command sequence.
/// This is therefore conservative identity policy, not perfect echo correlation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalEchoKind {
    Fired,
    Tracer,
}

/// Identity used to correlate a local prediction with one server echo.
/// Missing identity is represented by None and is never treated as a match.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalEchoIdentity {
    pub slot: usize,
    pub weapon: WeaponId,
    pub kind: LocalEchoKind,
    pub server_tick: u32,
}

#[derive(Clone, Copy, Debug)]
struct EchoCredit {
    identity: LocalEchoIdentity,
    created_at_ms: u64,
}

/// Bounded, frame-time echo-credit registry.
///
/// It is intentionally conservative: stale credits, missing identity, remote slots, and unmatched
/// server events pass through. The authority-side net layer remains the primary correlator because
/// weapon events themselves have no shot ID.
pub struct LocalEchoPolicy {
    credits: VecDeque<EchoCredit>,
    now_ms: u64,
}

impl Default for LocalEchoPolicy {
    fn default() -> Self {
        Self {
            credits: VecDeque::with_capacity(LOCAL_ECHO_CAPACITY),
            now_ms: 0,
        }
    }
}

impl LocalEchoPolicy {
    /// Advance the bounded lifetime clock by a real frame duration.
    pub fn advance(&mut self, dt: f32) {
        let elapsed_ms = (dt.max(0.0) * 1_000.0).min(u64::MAX as f32) as u64;
        self.now_ms = self.now_ms.saturating_add(elapsed_ms);
        self.credits.retain(|credit| {
            self.now_ms.saturating_sub(credit.created_at_ms) <= LOCAL_ECHO_LIMIT_MS
        });
    }

    /// Record exactly one local predicted Fired or Tracer credit.
    pub fn record(&mut self, identity: LocalEchoIdentity) {
        if self.credits.len() == LOCAL_ECHO_CAPACITY {
            self.credits.pop_front();
        }
        self.credits.push_back(EchoCredit {
            identity,
            created_at_ms: self.now_ms,
        });
    }

    /// Consume only an exact live identity match.
    pub fn consume(&mut self, identity: Option<LocalEchoIdentity>) -> bool {
        let Some(identity) = identity else {
            return false;
        };
        self.credits.retain(|credit| {
            self.now_ms.saturating_sub(credit.created_at_ms) <= LOCAL_ECHO_LIMIT_MS
        });
        let index = self.credits.iter().position(|credit| {
            let expected = credit.identity;
            if expected.slot != identity.slot
                || expected.weapon != identity.weapon
                || expected.kind != identity.kind
            {
                return false;
            }
            let delta = identity.server_tick.wrapping_sub(expected.server_tick);
            let distance = if delta < 0x8000_0000 {
                delta
            } else {
                delta.wrapping_neg()
            };
            distance <= LOCAL_ECHO_TICK_WINDOW
        });
        match index {
            Some(index) => {
                self.credits.remove(index);
                true
            }
            None => false,
        }
    }
}

/// Translate an authorized remote Pmove event using the emitted actor origin.
///
/// Local actor echoes are not re-emitted: the local frame's predicted Pmove remains the sole
/// local movement mix. Unknown/remote-attributed sources never use listener-eye coordinates.
pub fn attributed_movement_sound(
    event: AttributedMovementEvent,
    local_player: usize,
) -> Option<SoundEvent> {
    if event.actor == local_player {
        return None;
    }
    let mut sound = sound_for_pmove_event(event.kind);
    match &mut sound {
        SoundEvent::Play { position, .. } => {
            *position = SoundPosition::World {
                origin: event.origin,
                attenuation: ATTN_NORM,
            };
        }
        _ => return None,
    }
    Some(sound)
}

/// Translate only attributed trigger types that have a real spatial source/destination.
///
/// An absent actor means unknown source; the event is omitted rather than assigned to the local
/// listener or another player. No prior/current listener eye is used.
pub fn attributed_trigger_sounds(event: &TriggerEvent, _local_player: usize) -> Vec<SoundEvent> {
    match event {
        TriggerEvent::JumpPad {
            actor: Some(_),
            origin,
            ..
        } => {
            vec![SoundEvent::Play {
                sound: SoundName::Path(qf_sim::sound::SOUND_JUMPPAD.into()),
                position: SoundPosition::World {
                    origin: *origin,
                    attenuation: ATTN_NORM,
                },
                volume: 1.0,
                channel: SoundChannel::Auto,
            }]
        }
        TriggerEvent::Teleport {
            actor: Some(_),
            origin,
            destination,
            ..
        } => vec![
            qf_sim::sound::teleport_sound(*origin, false),
            qf_sim::sound::teleport_sound(destination.origin, true),
        ],
        TriggerEvent::JumpPad { actor: None, .. } | TriggerEvent::Teleport { actor: None, .. } => {
            Vec::new()
        }
        _ => Vec::new(),
    }
}

/// Translate recipient-filtered actual applied damage.
///
/// Victim damage is intentionally not a fabricated hit confirmation. Only a HitConfirm whose
/// attacker is the local slot produces the existing local hit-confirm tier.
pub fn combat_feedback_sounds(feedback: &[CombatFeedback], local_player: usize) -> Vec<SoundEvent> {
    let mut damage = 0.0f32;
    for item in feedback {
        if let CombatFeedback::HitConfirm {
            attacker,
            applied_damage,
            ..
        } = *item
            && attacker == local_player
            && applied_damage > 0.0
        {
            damage += applied_damage;
        }
    }
    if damage <= 0.0 {
        return Vec::new();
    }
    let tier = match damage {
        d if d >= 70.0 => 3,
        d if d >= 35.0 => 2,
        d if d >= 15.0 => 1,
        _ => 0,
    };
    vec![SoundEvent::Play {
        sound: SoundName::Path(SOUND_WEAPON_HIT[tier].into()),
        position: SoundPosition::Local,
        volume: 1.0,
        channel: SoundChannel::Auto,
    }]
}

/// One frame of data consumed by [`GameSound::update`].
pub struct FrameAudio<'a> {
    /// Listener world-space position `[x, y, z]`.
    pub eye: [f32; 3],
    /// Listener yaw angle in degrees.
    pub yaw: f32,
    /// Optional collision query used to estimate reverb around local jump voices.
    pub acoustic_world: Option<&'a dyn RaycastWorld>,
    /// Local session player slot.
    pub local_player: usize,
    /// Local player's inventory, if it has been created.
    pub inventory: Option<&'a Inventory>,
    /// Whether the local player is currently holding fire.
    pub fire_held: bool,
    /// Movement/prediction events produced by this frame's simulation step.
    pub movement: &'a [PredictedEvent],
    /// Trigger events that may emit positional or mover-related sounds.
    pub triggers: &'a [TriggerEvent],
    /// Weapon events that may start or stop weapon voices.
    pub weapons: &'a [WeaponEvent],
    /// Active projectiles used for looping/travel sound state.
    pub projectiles: &'a [Projectile],
    /// Pickup and direct sound events from this frame.
    pub pickups: &'a [SoundEvent],
    /// Current mover poses used to update mover sound motion.
    pub movers: &'a [MoverPose],
    /// Real frame duration in seconds.
    pub dt: f32,
}

impl RaycastWorld for SessionActiveView {
    fn cast_ray(
        &self,
        origin: qf_math::Vec3,
        direction: qf_math::Vec3,
        max_distance: f32,
    ) -> Option<f32> {
        if !max_distance.is_finite() || max_distance <= 0.0 {
            return None;
        }
        let trace = self.trace_solid(
            origin,
            qf_math::Vec3::ZERO,
            qf_math::Vec3::ZERO,
            origin + direction * max_distance,
        );
        if trace.start_solid || trace.fraction >= 1.0 {
            None
        } else {
            Some((trace.end_position - origin).length())
        }
    }
}

fn is_reverberant_jump(event: PmEvent) -> bool {
    matches!(
        event,
        PmEvent::Jump | PmEvent::DoubleJump | PmEvent::JumpPad | PmEvent::WallJump
    )
}

/// Default-device-backed client audio runtime.
///
/// The held audio device and system keep the audio callback alive.  The mover and weapon
/// helpers maintain state between frames; direct simulation sounds are forwarded immediately.
pub struct GameSound {
    _device: AudioDevice,
    system: AudioSystem,
    pending_master_volume: Option<f32>,
    reverb_amount: f32,
    movers: MoverSounds,
    weapons: WeaponSounds,
    echo_policy: LocalEchoPolicy,
    last_eye: Option<[f32; 3]>,
}

impl GameSound {
    /// Start default audio and asynchronously preload a session's static, speaker, mover, and test assets.
    ///
    /// Static sound references are preloaded, as are the menu test sound, rocket explosion,
    /// and teleporter fallback chain.  Initial speaker events are handled immediately after
    /// construction.  Speaker and mover warnings are reported through tracing.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError`] if the default audio device or audio system initialization fails.
    pub fn from_ecs(
        assets: Arc<AssetManager>,
        static_assets: Arc<[AssetReference]>,
        speaker_sounds: &[String],
        initial_speaker_events: &[SoundEvent],
        speaker_warnings: &[qf_sim::sound::SpeakerWarning],
        mover_specs: Vec<qf_sim::sound::MoverSound>,
    ) -> Result<Self, AudioError> {
        Self::from_ecs_with_volume(
            assets,
            static_assets,
            speaker_sounds,
            initial_speaker_events,
            speaker_warnings,
            mover_specs,
            qf_audio::system::DEFAULT_MASTER_VOLUME,
        )
    }

    fn from_ecs_with_volume(
        assets: Arc<AssetManager>,
        static_assets: Arc<[AssetReference]>,
        speaker_sounds: &[String],
        initial_speaker_events: &[SoundEvent],
        speaker_warnings: &[qf_sim::sound::SpeakerWarning],
        mover_specs: Vec<qf_sim::sound::MoverSound>,
        master_volume: f32,
    ) -> Result<Self, AudioError> {
        let (device, handle) = AudioDevice::start_default()?;
        let mut system = AudioSystem::new(handle, assets)
            .map_err(|error| AudioError::System(error.to_string()))?;
        let mut pending_master_volume = Some(master_volume);
        if !try_apply_master_volume(&mut system, &mut pending_master_volume) {
            tracing::warn!("audio command queue full; retrying master volume");
        }
        system.add_fallback(SOUND_TELEPORT_OUT, SOUND_TELEPORT_IN);
        system
            .request_preload(
                static_assets
                    .iter()
                    .filter(|asset| asset.kind == AssetKind::Sound)
                    .map(|asset| asset.path.as_str()),
            )
            .map_err(|error| AudioError::System(error.to_string()))?;
        system
            .request_preload([TEST_SOUND, EXPLOSION_SOUND])
            .map_err(|error| AudioError::System(error.to_string()))?;
        system
            .request_preload(speaker_sounds.iter().map(String::as_str))
            .map_err(|error| AudioError::System(error.to_string()))?;
        for warning in speaker_warnings {
            tracing::warn!(entity = warning.entity, message = %warning.message, "target_speaker warning");
        }
        for mover in &mover_specs {
            system
                .request_preload(
                    [&mover.start, &mover.stop, &mover.moving]
                        .into_iter()
                        .flatten()
                        .map(String::as_str),
                )
                .map_err(|error| AudioError::System(error.to_string()))?;
        }
        for event in initial_speaker_events {
            if let Err(error) = system.request_event(event) {
                tracing::warn!(%error, "could not queue initial speaker sound");
            }
        }
        let mut sound = Self {
            _device: device,
            system,
            pending_master_volume,
            reverb_amount: crate::config::audio::DEFAULT_REVERB_AMOUNT,
            movers: MoverSounds::from_specs(mover_specs),
            weapons: WeaponSounds::default(),
            echo_policy: LocalEchoPolicy::default(),
            last_eye: None,
        };
        sound.print_reports();
        Ok(sound)
    }

    /// Construct audio state from [`crate::session::AudioInitData`].
    ///
    /// This clones the session's asset references and mover specifications into the audio
    /// runtime.  Initial speaker events and warnings are forwarded as in [`Self::from_ecs`].
    ///
    /// # Errors
    ///
    /// Returns [`AudioError`] if default audio cannot be started or initialized.
    pub fn from_init(init: &AudioInitData) -> Result<Self, AudioError> {
        Self::from_init_with_volume(init, qf_audio::system::DEFAULT_MASTER_VOLUME)
    }

    pub(crate) fn from_init_with_volume(
        init: &AudioInitData,
        master_volume: f32,
    ) -> Result<Self, AudioError> {
        Self::from_ecs_with_volume(
            Arc::clone(&init.assets),
            Arc::clone(&init.static_assets),
            &init.speaker_sounds,
            &init.initial_speaker_events,
            &init.speaker_warnings,
            init.mover_specs.clone(),
            master_volume,
        )
    }

    /// Apply a master-volume change, retrying if the mixer queue is full.
    pub fn set_master_volume(&mut self, volume: f32) {
        let already_pending = self.pending_master_volume.is_some();
        self.pending_master_volume = Some(volume);
        if !try_apply_master_volume(&mut self.system, &mut self.pending_master_volume)
            && !already_pending
        {
            tracing::warn!("audio command queue full; retrying master volume");
        }
    }

    /// Set the scale for raycast-derived reverb on local jump voices.
    pub fn set_reverb_amount(&mut self, amount: f32) {
        if !amount.is_finite() {
            tracing::warn!(amount, "invalid reverb amount ignored");
            return;
        }
        self.reverb_amount = amount.clamp(0.0, 1.0);
    }

    /// Record or advance the bounded local echo policy. This compatibility API is for callers
    /// with an agreed server tick; WeaponEvents themselves have no shot ID or command sequence.
    pub fn record_local_echo(&mut self, identity: LocalEchoIdentity) {
        self.echo_policy.record(identity);
    }

    /// Consume only a matching live local echo identity; missing/remote/stale identities pass.
    pub fn consume_authoritative_echo(&mut self, identity: Option<LocalEchoIdentity>) -> bool {
        self.echo_policy.consume(identity)
    }

    /// Translate and dispatch authorized attributed movement for remote actors.
    pub fn handle_attributed_movement(
        &mut self,
        events: &[AttributedMovementEvent],
        local_player: usize,
    ) {
        for &event in events {
            if let Some(sound) = attributed_movement_sound(event, local_player) {
                self.request_sound(&sound);
            }
        }
        self.print_reports();
    }

    /// Dispatch trigger audio using the trigger own origin/destination.
    pub fn handle_attributed_triggers(&mut self, events: &[TriggerEvent], local_player: usize) {
        for event in events {
            for sound in attributed_trigger_sounds(event, local_player) {
                self.request_sound(&sound);
            }
        }
        self.print_reports();
    }

    /// Dispatch only actual recipient-filtered hit confirmation from the authority.
    pub fn handle_combat_feedback(&mut self, feedback: &[CombatFeedback], local_player: usize) {
        for sound in combat_feedback_sounds(feedback, local_player) {
            self.request_sound(&sound);
        }
        self.print_reports();
    }

    /// Update listener, movers, movement, triggers, weapons, and pickups for one frame.
    ///
    /// `dt` is the frame duration in seconds.  The first listener update uses the current eye
    /// as both the previous and new position.  Runtime reports and dropped/active voice statistics
    /// are emitted to tracing after the frame.
    pub fn update(&mut self, frame: FrameAudio<'_>) {
        try_apply_master_volume(&mut self.system, &mut self.pending_master_volume);
        self.echo_policy.advance(frame.dt);
        for event in self.movers.update(frame.movers, frame.dt) {
            self.request_sound(&event);
        }
        let _ = self.last_eye.replace(frame.eye).unwrap_or(frame.eye);
        self.system
            .set_listener(qf_math::Vec3::from_array(frame.eye), frame.yaw);
        let jump_reverb = if frame
            .movement
            .iter()
            .any(|event| is_reverberant_jump(event.event))
        {
            frame.acoustic_world.map_or(RoomReverb::DRY, |world| {
                estimate_room_reverb(world, qf_math::Vec3::from_array(frame.eye))
                    .scaled(self.reverb_amount)
            })
        } else {
            RoomReverb::DRY
        };
        for &event in frame.movement {
            let sound = sound_for_pmove_event(event);
            if is_reverberant_jump(event.event) {
                self.request_sound_with_reverb(&sound, jump_reverb);
            } else {
                self.request_sound(&sound);
            }
        }
        for trigger in frame.triggers {
            for event in attributed_trigger_sounds(trigger, frame.local_player) {
                self.request_sound(&event);
            }
        }
        for event in self.weapons.update(
            frame.local_player,
            frame.inventory,
            frame.fire_held,
            frame.weapons,
            frame.projectiles,
            frame.dt,
        ) {
            self.request_sound(&event);
        }
        for event in frame.pickups {
            self.request_sound(event);
        }
        self.print_reports();
        let stats = self.system.stats();
        tracing::debug!(target: "qf_client::audio", active_voices = stats.active_voices, dropped_voices = stats.dropped_voices, dropped_commands = stats.dropped_commands, stream_underruns = stats.stream_underruns, callback_count = stats.callback_count, peak_callback_micros = stats.peak_callback_duration.as_micros(), "audio runtime stats");
    }

    /// Queue a slice of already-converted simulation sound events for asynchronous loading.
    ///
    /// Any completed diagnostics are printed after dispatch.
    pub fn handle_sim_sounds(&mut self, events: &[SoundEvent]) {
        for event in events {
            self.request_sound(event);
        }
        self.print_reports();
    }

    /// Play the rocket-explosion sound at each world-space origin.
    ///
    /// Origins use world coordinates; volume is `1.0` and attenuation is normal.
    pub fn play_explosions(&mut self, origins: &[qf_math::Vec3]) {
        for &origin in origins {
            self.request_sound(&SoundEvent::Play {
                sound: SoundName::Path(EXPLOSION_SOUND.into()),
                position: SoundPosition::World {
                    origin,
                    attenuation: ATTN_NORM,
                },
                volume: 1.0,
                channel: SoundChannel::Auto,
            });
        }
        self.print_reports();
    }

    /// Play the local menu test sound.
    ///
    /// This is the sound referenced by the `B` test-sound key and menu action.
    pub fn play_test_sound(&mut self) {
        self.request_sound(&SoundEvent::Play {
            sound: SoundName::Path(TEST_SOUND.into()),
            position: SoundPosition::Local,
            volume: 1.0,
            channel: SoundChannel::Auto,
        });
        self.print_reports();
    }

    fn print_reports(&mut self) {
        for completion in self.system.poll_completions() {
            if matches!(
                completion.outcome,
                AudioCompletionOutcome::Failed(AudioCompletionError::MixerQueueFull)
            ) {
                tracing::warn!(
                    request_id = completion.request_id.get(),
                    "audio mixer command queue is full"
                );
            }
            for report in completion.diagnostics {
                tracing::warn!(%report, "content diagnostic");
            }
        }
    }

    fn request_sound(&mut self, event: &SoundEvent) {
        if let Err(error) = self.system.request_event(event) {
            tracing::warn!(%error, "could not queue audio request");
        }
    }

    fn request_sound_with_reverb(&mut self, event: &SoundEvent, room: RoomReverb) {
        if let Err(error) = self.system.request_event_with_reverb(event, room) {
            tracing::warn!(%error, "could not queue audio request");
        }
    }
}

fn try_apply_master_volume(system: &mut AudioSystem, pending: &mut Option<f32>) -> bool {
    if let Some(volume) = *pending {
        if !system.try_set_master_volume(volume) {
            return false;
        }
        *pending = None;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use qf_math::Vec3;
    use qf_sim::entities::Destination;
    use qf_sim::movement::pmove::{PmEvent, PredictedEvent};

    #[test]
    fn master_volume_retries_a_full_queue_and_changes_active_audio() {
        use qf_audio::mixer::{self, Buffer, Command, Placement, PlayParams, Priority, VoiceId};

        let (mut handle, mut mixer) = mixer::create(48_000);
        let buffer = Arc::new(Buffer {
            name: "volume-test".into(),
            sample_rate: 48_000,
            channels: 1,
            samples: vec![0.5; 16].into_boxed_slice(),
        });
        assert!(handle.send(Command::Play {
            buffer: Arc::clone(&buffer),
            params: PlayParams {
                id: VoiceId(1),
                priority: Priority::Local,
                placement: Placement::Local,
                volume: 1.0,
                pitch: 1.0,
                looping: true,
                channel_key: None,
            },
        }));
        for _ in 0..510 {
            assert!(handle.send(Command::SetMasterVolume(0.8)));
        }
        let mut system =
            AudioSystem::new(handle, Arc::new(AssetManager::new())).expect("audio worker starts");
        let mut pending = Some(0.0);
        assert!(!try_apply_master_volume(&mut system, &mut pending));
        assert_eq!(pending, Some(0.0));

        mixer.render(&mut []);
        pending = Some(0.5);
        assert!(try_apply_master_volume(&mut system, &mut pending));
        assert_eq!(pending, None);
        let mut output = [0.0; 2];
        mixer.render(&mut output);
        assert_eq!(output, [0.25, 0.25]);

        pending = Some(0.0);
        assert!(try_apply_master_volume(&mut system, &mut pending));
        mixer.render(&mut output);
        assert_eq!(output, [0.0, 0.0]);
    }

    #[test]
    fn attributed_local_and_remote_movement_mix_is_actor_correct() {
        let origin = Vec3::new(100.0, 200.0, 300.0);
        let kind = PredictedEvent {
            event: PmEvent::Jump,
            parameter: 0,
        };
        assert!(
            attributed_movement_sound(
                AttributedMovementEvent {
                    actor: 2,
                    server_tick: 0,
                    kind,
                    origin
                },
                2,
            )
            .is_none(),
            "the local predicted jump remains the sole local mix"
        );
        let remote = attributed_movement_sound(
            AttributedMovementEvent {
                actor: 3,
                server_tick: 0,
                kind,
                origin,
            },
            2,
        )
        .unwrap();
        assert!(
            matches!(
                remote,
                SoundEvent::Play {
                    position: SoundPosition::World { origin: source, .. },
                    ..
                } if source == origin
            ),
            "remote movement must use the emitted world origin"
        );
    }

    #[test]
    fn triggers_use_true_origin_destination_and_unknown_actor_is_omitted() {
        let origin = Vec3::new(11.0, 12.0, 13.0);
        let destination = Vec3::new(21.0, 22.0, 23.0);
        let teleport = TriggerEvent::Teleport {
            entity: 7,
            actor: Some(3),
            origin,
            destination: Destination {
                origin: destination,
                angles: Vec3::ZERO,
            },
            velocity: Vec3::ZERO,
        };
        let sounds = attributed_trigger_sounds(&teleport, 2);
        assert_eq!(sounds.len(), 2);
        assert!(
            matches!(
                &sounds[0],
                SoundEvent::Play { position: SoundPosition::World { origin: source, .. }, .. }
                    if *source == origin
            ),
            "exit uses the trigger origin"
        );
        assert!(
            matches!(
                &sounds[1],
                SoundEvent::Play { position: SoundPosition::World { origin: source, .. }, .. }
                    if *source == destination
            ),
            "entry uses the true teleport destination"
        );

        let unknown = TriggerEvent::JumpPad {
            entity: 8,
            actor: None,
            origin: Vec3::new(99.0, 99.0, 99.0),
            velocity: Vec3::Z,
        };
        assert!(attributed_trigger_sounds(&unknown, 2).is_empty());
    }

    #[test]
    fn echo_policy_rejects_missing_stale_remote_and_unmatched_identity() {
        let mut policy = LocalEchoPolicy::default();
        let identity = LocalEchoIdentity {
            slot: 2,
            weapon: WeaponId::Instagun,
            kind: LocalEchoKind::Fired,
            server_tick: 10,
        };
        policy.record(identity);
        assert!(!policy.consume(None));
        assert!(!policy.consume(Some(LocalEchoIdentity {
            slot: 3,
            ..identity
        })));
        assert!(!policy.consume(Some(LocalEchoIdentity {
            server_tick: 300,
            ..identity
        })));
        assert!(policy.consume(Some(identity)));
        assert!(
            !policy.consume(Some(identity)),
            "one credit is consumed once"
        );

        policy.record(identity);
        policy.advance(1.1);
        assert!(
            !policy.consume(Some(identity)),
            "expired identity passes through"
        );
    }

    #[test]
    fn actual_local_hit_confirmation_is_tiered_but_victim_damage_is_not_invented() {
        let feedback = [
            CombatFeedback::VictimDamage {
                victim: 2,
                applied_damage: 25.0,
            },
            CombatFeedback::HitConfirm {
                attacker: 2,
                victim: 3,
                applied_damage: 25.0,
            },
        ];
        let sounds = combat_feedback_sounds(&feedback, 2);
        assert_eq!(sounds.len(), 1);
        assert!(
            matches!(
                &sounds[0],
                SoundEvent::Play {
                    position: SoundPosition::Local,
                    sound: SoundName::Path(path),
                    ..
                } if path.as_str() == qf_sim::sound::SOUND_WEAPON_HIT[1]
            ),
            "25 applied damage maps to tier 1 local confirmation"
        );

        let remote = [CombatFeedback::HitConfirm {
            attacker: 3,
            victim: 2,
            applied_damage: 25.0,
        }];
        assert!(combat_feedback_sounds(&remote, 2).is_empty());
        assert!(
            combat_feedback_sounds(
                &[CombatFeedback::VictimDamage {
                    victim: 2,
                    applied_damage: 25.0
                }],
                2
            )
            .is_empty()
        );
    }
}
