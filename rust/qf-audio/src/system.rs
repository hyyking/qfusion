//! Non-blocking control-side audio requests and asynchronous load completions.
//!
//! [`AudioSystem`] owns a background loader and a [`MixerHandle`]. Asset reads,
//! caching, and decoding happen on the loader thread; callers enqueue play,
//! stream, and preload requests, then poll for completion results. The mixer
//! callback remains independent of content I/O.

use std::collections::{HashMap, HashSet};
use std::fmt;

use qf_sim::sound::{
    PlayerSound, SOUND_JUMPPAD, SOUND_LAUNCHPAD, SOUND_TELEPORT_IN, SOUND_TELEPORT_OUT,
    SOUND_WALLJUMP_FAILED, SoundChannel, SoundEvent, SoundName, SoundPosition,
    WEAPON_AND_ITEM_SOUNDS,
};

use crate::cache::{SoundError, SoundSource};
use crate::mixer::{
    AudioStatsSnapshot, Buffer, Command, MixerHandle, Placement, PlayParams, Priority, VoiceId,
};
use crate::spatial::{Listener, RoomReverb};
use crate::worker::{
    AssetRequest, AudioWorker, LoadedBuffer, LoadedStream, WorkerQueueError, WorkerRequest,
    WorkerResult,
};

/// Initial master volume used by [`AudioSystem::new`].
pub const DEFAULT_MASTER_VOLUME: f32 = 0.8;
/// Player-model directory used until [`AudioSystem::set_player_model`] replaces it.
pub const DEFAULT_PLAYER_MODEL: &str = "padpork";
const LOCAL_PLAYER_ENTITY: u32 = u32::MAX;
const MAX_PENDING_REQUESTS: usize = 256;
const MAX_TRACKED_STREAMS: usize = 128;

fn channel_number(channel: SoundChannel) -> u8 {
    match channel {
        SoundChannel::Auto => 0,
        SoundChannel::Pain => 1,
        SoundChannel::Voice => 2,
        SoundChannel::Item => 3,
        SoundChannel::Body => 4,
        SoundChannel::MuzzleFlash => 5,
    }
}

fn variants(sound: PlayerSound) -> u32 {
    match sound {
        PlayerSound::Jump | PlayerSound::Dash | PlayerSound::WallJump => 2,
        PlayerSound::Fall(_) => 1,
    }
}

/// Resolves a model-dependent player sound to its stock asset path.
pub fn player_sound_path(model: &str, sound: PlayerSound, variant: u32) -> String {
    let n = variant % variants(sound) + 1;
    let file = match sound {
        PlayerSound::Jump => format!("jump_{n}"),
        PlayerSound::Dash => format!("dash_{n}"),
        PlayerSound::WallJump => format!("wj_{n}"),
        PlayerSound::Fall(level) => format!("fall_{}", level.min(2)),
    };
    qf_content::assets::paths::player_sound(model, &file)
}

/// Returns the stock asset names used by built-in sounds and player events.
pub fn builtin_sound_paths(model: &str) -> Vec<String> {
    let mut paths = vec![
        SOUND_TELEPORT_IN.to_string(),
        SOUND_TELEPORT_OUT.to_string(),
        SOUND_JUMPPAD.to_string(),
        SOUND_LAUNCHPAD.to_string(),
        SOUND_WALLJUMP_FAILED.to_string(),
    ];
    for sound in [PlayerSound::Jump, PlayerSound::Dash, PlayerSound::WallJump] {
        for variant in 0..variants(sound) {
            paths.push(player_sound_path(model, sound, variant));
        }
    }
    for level in 0..3 {
        paths.push(player_sound_path(model, PlayerSound::Fall(level), 0));
    }
    paths.extend(
        WEAPON_AND_ITEM_SOUNDS
            .iter()
            .map(|sound| (*sound).to_string()),
    );
    paths
}

/// Identity returned by a non-blocking load or playback request.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct AudioRequestId(u64);

impl AudioRequestId {
    /// Returns the opaque numeric request identifier.
    pub fn get(self) -> u64 {
        self.0
    }
}

/// Failure while creating the asynchronous audio system.
#[derive(Debug)]
pub enum AudioSystemError {
    /// The background loader thread could not be started.
    WorkerStart(String),
    /// The initial master-volume command could not enter the mixer queue.
    MixerQueueFull,
}

impl fmt::Display for AudioSystemError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WorkerStart(error) => write!(f, "could not start audio loading worker: {error}"),
            Self::MixerQueueFull => write!(f, "audio mixer command queue is full"),
        }
    }
}

impl std::error::Error for AudioSystemError {}

/// Immediate failure to enqueue or control an asynchronous audio request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AudioRequestError {
    /// The bounded background loading queue is full.
    QueueFull,
    /// The background loading worker has stopped.
    WorkerStopped,
    /// The mixer command queue is full.
    MixerQueueFull,
    /// Too many asynchronous requests are awaiting polling.
    TooManyPendingRequests,
    /// The system already tracks its maximum number of active or pending streams.
    TooManyStreams,
}

impl fmt::Display for AudioRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::QueueFull => write!(f, "audio loading request queue is full"),
            Self::WorkerStopped => write!(f, "audio loading worker has stopped"),
            Self::MixerQueueFull => write!(f, "audio mixer command queue is full"),
            Self::TooManyPendingRequests => {
                write!(f, "too many audio requests are awaiting completion polling")
            }
            Self::TooManyStreams => write!(f, "audio stream limit reached"),
        }
    }
}

impl std::error::Error for AudioRequestError {}

/// Outcome from a completed asynchronous request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AudioCompletionOutcome {
    /// A one-shot sound was queued for the mixer.
    OneShotStarted { voice_id: VoiceId },
    /// A keyed looping sound was queued for the mixer.
    LoopStarted { voice_id: VoiceId },
    /// A streaming voice was queued for the mixer.
    StreamStarted { voice_id: VoiceId },
    /// A non-looping stream finished or its mixer consumer was dropped.
    StreamEnded,
    /// A preload batch finished.
    Preloaded { loaded: usize },
    /// Loading or mixer-command delivery failed.
    Failed(AudioCompletionError),
    /// The request was superseded or cancelled before playback started.
    Cancelled,
}

/// Detailed failure from an asynchronous request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AudioCompletionError {
    /// The asset could not be found or decoded.
    Load(SoundError),
    /// The mixer command queue was full when the asset became ready.
    MixerQueueFull,
}

/// Pollable result of a preload, one-shot, or streaming request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AudioCompletion {
    /// Request associated with this result.
    pub request_id: AudioRequestId,
    /// Completed operation or its failure.
    pub outcome: AudioCompletionOutcome,
    /// First-occurrence diagnostics, including fallback substitutions and preload errors.
    pub diagnostics: Vec<String>,
}

struct LoopState {
    path: String,
    voice_id: VoiceId,
    request_id: AudioRequestId,
    params: PlayParams,
    generation: u64,
    active: bool,
}

enum PendingAction {
    Play {
        name: String,
        params: PlayParams,
        room: RoomReverb,
        generation: u64,
    },
    LoopStart {
        key: u32,
        name: String,
        generation: u64,
    },
    Stream {
        name: String,
        voice_id: VoiceId,
        params: PlayParams,
        generation: u64,
    },
    Preload,
}

/// Asynchronous adapter between simulation sound events and a real-time mixer.
///
/// Every asset miss is read and decoded on a bounded background worker. Use
/// [`Self::request_event`], [`Self::request_stream`], or [`Self::request_preload`]
/// to enqueue work, then call [`Self::poll_completions`] regularly to dispatch
/// ready mixer commands and collect failures.
pub struct AudioSystem {
    handle: MixerHandle,
    worker: AudioWorker,
    player_model: String,
    loops: HashMap<u32, LoopState>,
    pending: HashMap<AudioRequestId, PendingAction>,
    streams: HashMap<AudioRequestId, (VoiceId, String)>,
    completed: Vec<AudioCompletion>,
    reported: HashSet<String>,
    fallbacks: HashMap<String, String>,
    rng: u32,
    next_request: u64,
    generation: u64,
}

impl AudioSystem {
    /// Creates an audio system and starts its background source-loading worker.
    ///
    /// `source` is moved to the worker. Source reads and decoding never occur in
    /// this constructor's caller after it returns.
    pub fn new<S: SoundSource>(
        mut handle: MixerHandle,
        source: S,
    ) -> Result<Self, AudioSystemError> {
        let worker = AudioWorker::new(source)
            .map_err(|error| AudioSystemError::WorkerStart(error.to_string()))?;
        if !handle.send(Command::SetMasterVolume(DEFAULT_MASTER_VOLUME)) {
            return Err(AudioSystemError::MixerQueueFull);
        }
        Ok(Self {
            handle,
            worker,
            player_model: DEFAULT_PLAYER_MODEL.to_string(),
            loops: HashMap::new(),
            pending: HashMap::new(),
            streams: HashMap::new(),
            completed: Vec::new(),
            reported: HashSet::new(),
            fallbacks: HashMap::new(),
            rng: 0x2545_f491,
            next_request: 0,
            generation: 0,
        })
    }

    /// Changes the model used to resolve player sound names for future requests.
    pub fn set_player_model(&mut self, model: &str) {
        self.player_model = model.to_string();
    }

    /// Sends a new master volume to the mixer.
    pub fn set_master_volume(&mut self, volume: f32) {
        self.try_set_master_volume(volume);
    }

    /// Attempts to queue a master-volume change.
    pub fn try_set_master_volume(&mut self, volume: f32) -> bool {
        self.handle.send(Command::SetMasterVolume(volume))
    }

    /// Sends a listener origin and yaw to the mixer.
    pub fn set_listener(&mut self, origin: qf_math::Vec3, yaw_degrees: f32) {
        self.handle.send(Command::SetListener(Listener::from_yaw(
            origin,
            yaw_degrees,
        )));
    }

    /// Registers an exact-name fallback used only when the requested asset is missing.
    pub fn add_fallback(&mut self, name: &str, fallback: &str) {
        self.fallbacks
            .insert(name.to_string(), fallback.to_string());
    }

    /// Returns the number of mixer commands rejected by a full control ring.
    pub fn dropped_commands(&self) -> u64 {
        self.handle.dropped_commands()
    }

    /// Returns a point-in-time snapshot of mixer runtime counters.
    pub fn stats(&self) -> AudioStatsSnapshot {
        self.handle.stats()
    }

    /// Enqueues an asynchronous preload batch.
    ///
    /// Successfully decoded buffers are retained by the worker cache. Missing,
    /// corrupt, or unsupported assets are returned as diagnostics when the batch
    /// completes.
    pub fn request_preload<I, N>(&mut self, names: I) -> Result<AudioRequestId, AudioRequestError>
    where
        I: IntoIterator<Item = N>,
        N: AsRef<str>,
    {
        self.ensure_pending_capacity()?;
        let assets = names
            .into_iter()
            .map(|name| self.asset_request(name.as_ref()))
            .collect();
        let id = self.next_request_id();
        self.worker
            .request(WorkerRequest::Preload { id: id.0, assets })
            .map_err(map_worker_queue_error)?;
        self.pending.insert(id, PendingAction::Preload);
        Ok(id)
    }

    /// Enqueues an asynchronous preload of the built-in sounds for the current model.
    pub fn request_preload_builtin(&mut self) -> Result<AudioRequestId, AudioRequestError> {
        self.request_preload(builtin_sound_paths(&self.player_model))
    }

    /// Enqueues a simulation sound event without reading or decoding on the caller thread.
    ///
    /// Returns `Some(id)` when loading is required. Loop updates/stops that do not
    /// need an asset load return `None`. Poll [`Self::poll_completions`] for the
    /// eventual playback result.
    pub fn request_event(
        &mut self,
        event: &SoundEvent,
    ) -> Result<Option<AudioRequestId>, AudioRequestError> {
        self.request_event_with_reverb(event, RoomReverb::DRY)
    }

    /// Enqueues an event and applies a room send to a one-shot `Play`.
    ///
    /// Loop events stay dry. Asset loading is still asynchronous.
    pub fn request_event_with_reverb(
        &mut self,
        event: &SoundEvent,
        room: RoomReverb,
    ) -> Result<Option<AudioRequestId>, AudioRequestError> {
        match event {
            SoundEvent::Play {
                sound,
                position,
                volume,
                channel,
            } => self
                .request_one_shot(*position, *volume, *channel, sound, room)
                .map(Some),
            SoundEvent::LoopStart {
                key,
                sound,
                position,
                volume,
            } => self.request_loop_start(*key, *position, *volume, sound),
            SoundEvent::LoopStop { key } => {
                self.request_loop_stop(*key)?;
                Ok(None)
            }
        }
    }

    /// Enqueues an asynchronous streaming voice request.
    ///
    /// The complete encoded asset is read by the worker, then decoded incrementally
    /// into a bounded PCM ring consumed by the mixer. Streams use `Priority::Stream`.
    pub fn request_stream(
        &mut self,
        sound: &SoundName,
        position: SoundPosition,
        volume: f32,
        looping: bool,
    ) -> Result<AudioRequestId, AudioRequestError> {
        self.ensure_pending_capacity()?;
        let pending_streams = self
            .pending
            .values()
            .filter(|action| matches!(action, PendingAction::Stream { .. }))
            .count();
        if self.streams.len() + pending_streams >= MAX_TRACKED_STREAMS {
            return Err(AudioRequestError::TooManyStreams);
        }
        let name = self.resolve(sound);
        let (placement, _) = placement_and_priority(position, false);
        let voice_id = self.handle.next_voice_id();
        let params = PlayParams {
            id: voice_id,
            priority: Priority::Stream,
            placement,
            volume: volume.clamp(0.0, 1.0),
            pitch: 1.0,
            looping,
            channel_key: None,
        };
        let id = self.next_request_id();
        self.worker
            .request(WorkerRequest::Stream {
                id: id.0,
                asset: self.asset_request(&name),
                looping,
            })
            .map_err(map_worker_queue_error)?;
        self.pending.insert(
            id,
            PendingAction::Stream {
                name,
                voice_id,
                params,
                generation: self.generation,
            },
        );
        Ok(id)
    }

    /// Stops a pending or active stream request.
    pub fn stop_stream(&mut self, id: AudioRequestId) -> Result<(), AudioRequestError> {
        if let Some((voice_id, _)) = self.streams.get(&id) {
            if !self.handle.send(Command::Stop(*voice_id)) {
                return Err(AudioRequestError::MixerQueueFull);
            }
            self.streams.remove(&id);
        }
        if self.pending.remove(&id).is_some() {
            self.completed.push(cancelled_completion(id));
        }
        Ok(())
    }

    /// Stops all voices and invalidates pending play requests.
    pub fn stop_all(&mut self) -> Result<(), AudioRequestError> {
        if !self.handle.send(Command::StopAll) {
            return Err(AudioRequestError::MixerQueueFull);
        }
        self.generation = self.generation.wrapping_add(1);
        let cancelled: Vec<_> = self
            .pending
            .iter()
            .filter_map(|(&id, action)| (!matches!(action, PendingAction::Preload)).then_some(id))
            .collect();
        for id in cancelled {
            self.pending.remove(&id);
            self.completed.push(cancelled_completion(id));
        }
        self.loops.clear();
        self.streams.clear();
        Ok(())
    }

    /// Polls ready load results, queues playback, and returns completed requests.
    ///
    /// This method never waits for the worker. A successful one-shot or stream
    /// result is sent to the mixer from the caller thread, preserving its
    /// single-producer command queue.
    pub fn poll_completions(&mut self) -> Vec<AudioCompletion> {
        let mut completed = std::mem::take(&mut self.completed);
        let results: Vec<_> = self.worker.poll().collect();
        for result in results {
            match result {
                WorkerResult::OneShot { id, result } => {
                    self.finish_one_shot(AudioRequestId(id), result, &mut completed);
                }
                WorkerResult::Stream { id, result } => {
                    self.finish_stream(AudioRequestId(id), result, &mut completed);
                }
                WorkerResult::StreamError { id, error } => {
                    let request_id = AudioRequestId(id);
                    if let Some((voice_id, name)) = self.streams.remove(&request_id) {
                        self.handle.send(Command::Stop(voice_id));
                        let diagnostics = self.once_report(&name, error.to_string());
                        completed.push(AudioCompletion {
                            request_id,
                            outcome: AudioCompletionOutcome::Failed(AudioCompletionError::Load(
                                error,
                            )),
                            diagnostics,
                        });
                    }
                }
                WorkerResult::StreamEnded { id } => {
                    if self.streams.remove(&AudioRequestId(id)).is_some() {
                        completed.push(AudioCompletion {
                            request_id: AudioRequestId(id),
                            outcome: AudioCompletionOutcome::StreamEnded,
                            diagnostics: Vec::new(),
                        });
                    }
                }
                WorkerResult::Preload {
                    id,
                    loaded,
                    reports,
                } => {
                    let request_id = AudioRequestId(id);
                    if matches!(
                        self.pending.remove(&request_id),
                        Some(PendingAction::Preload)
                    ) {
                        let diagnostics = reports
                            .into_iter()
                            .filter_map(|report| {
                                self.once_report(&report, report.clone()).into_iter().next()
                            })
                            .collect();
                        completed.push(AudioCompletion {
                            request_id,
                            outcome: AudioCompletionOutcome::Preloaded { loaded },
                            diagnostics,
                        });
                    }
                }
            }
        }
        completed
    }

    fn request_one_shot(
        &mut self,
        position: SoundPosition,
        volume: f32,
        channel: SoundChannel,
        sound: &SoundName,
        room: RoomReverb,
    ) -> Result<AudioRequestId, AudioRequestError> {
        self.ensure_pending_capacity()?;
        let name = self.resolve(sound);
        let id = self.next_request_id();
        let voice_id = self.handle.next_voice_id();
        let (placement, priority) = placement_and_priority(position, false);
        let channel = channel_number(channel);
        let channel_key = (channel != 0 && matches!(placement, Placement::Local))
            .then_some((LOCAL_PLAYER_ENTITY, channel));
        let params = PlayParams {
            id: voice_id,
            priority,
            placement,
            volume: volume.clamp(0.0, 1.0),
            pitch: 1.0,
            looping: false,
            channel_key,
        };
        self.worker
            .request(WorkerRequest::OneShot {
                id: id.0,
                asset: self.asset_request(&name),
            })
            .map_err(map_worker_queue_error)?;
        self.pending.insert(
            id,
            PendingAction::Play {
                name,
                params,
                room,
                generation: self.generation,
            },
        );
        Ok(id)
    }

    fn request_loop_start(
        &mut self,
        key: u32,
        position: SoundPosition,
        volume: f32,
        sound: &SoundName,
    ) -> Result<Option<AudioRequestId>, AudioRequestError> {
        let path = self.resolve(sound);
        let (placement, priority) = placement_and_priority(position, true);
        if let Some(active) = self.loops.get(&key)
            && active.path == path
        {
            if active.active
                && !self.handle.send(Command::Update {
                    id: active.voice_id,
                    placement,
                    volume: volume.clamp(0.0, 1.0),
                })
            {
                return Err(AudioRequestError::MixerQueueFull);
            }
            let active = self.loops.get_mut(&key).expect("loop entry was checked");
            active.params.placement = placement;
            active.params.volume = volume.clamp(0.0, 1.0);
            return Ok(None);
        }

        self.ensure_pending_capacity()?;
        let id = self.next_request_id();
        let voice_id = self.handle.next_voice_id();
        let params = PlayParams {
            id: voice_id,
            priority,
            placement,
            volume: volume.clamp(0.0, 1.0),
            pitch: 1.0,
            looping: true,
            channel_key: None,
        };
        self.worker
            .request(WorkerRequest::OneShot {
                id: id.0,
                asset: self.asset_request(&path),
            })
            .map_err(map_worker_queue_error)?;

        if let Some(old) = self.loops.get(&key) {
            if old.active && !self.handle.send(Command::Stop(old.voice_id)) {
                return Err(AudioRequestError::MixerQueueFull);
            }
        }
        if let Some(old) = self.loops.remove(&key)
            && !old.active
        {
            self.pending.remove(&old.request_id);
            self.completed.push(cancelled_completion(old.request_id));
        }
        self.pending.insert(
            id,
            PendingAction::LoopStart {
                key,
                name: path.clone(),
                generation: self.generation,
            },
        );
        self.loops.insert(
            key,
            LoopState {
                path,
                voice_id,
                request_id: id,
                params,
                generation: self.generation,
                active: false,
            },
        );
        Ok(Some(id))
    }

    fn request_loop_stop(&mut self, key: u32) -> Result<(), AudioRequestError> {
        let Some(active) = self.loops.get(&key) else {
            return Ok(());
        };
        if active.active && !self.handle.send(Command::Stop(active.voice_id)) {
            return Err(AudioRequestError::MixerQueueFull);
        }
        let active = self.loops.remove(&key).expect("loop entry was checked");
        if !active.active {
            self.pending.remove(&active.request_id);
            self.completed.push(cancelled_completion(active.request_id));
        }
        Ok(())
    }

    fn finish_one_shot(
        &mut self,
        id: AudioRequestId,
        result: Result<LoadedBuffer, SoundError>,
        completed: &mut Vec<AudioCompletion>,
    ) {
        let Some(action) = self.pending.remove(&id) else {
            return;
        };
        match action {
            PendingAction::Play {
                name,
                params,
                room,
                generation,
            } => {
                if generation != self.generation {
                    completed.push(cancelled_completion(id));
                    return;
                }
                match result {
                    Ok(loaded) => {
                        let diagnostics = loaded
                            .fallback_used
                            .as_deref()
                            .map(|fallback| {
                                self.once_report(
                                    &name,
                                    format!("'{name}' is missing; using '{fallback}'"),
                                )
                            })
                            .unwrap_or_default();
                        if self.handle.send(play_command(loaded.buffer, params, room)) {
                            completed.push(AudioCompletion {
                                request_id: id,
                                outcome: AudioCompletionOutcome::OneShotStarted {
                                    voice_id: params.id,
                                },
                                diagnostics,
                            });
                        } else {
                            completed.push(AudioCompletion {
                                request_id: id,
                                outcome: AudioCompletionOutcome::Failed(
                                    AudioCompletionError::MixerQueueFull,
                                ),
                                diagnostics,
                            });
                        }
                    }
                    Err(error) => completed.push(AudioCompletion {
                        request_id: id,
                        diagnostics: self.once_report(&name, error.to_string()),
                        outcome: AudioCompletionOutcome::Failed(AudioCompletionError::Load(error)),
                    }),
                }
            }
            PendingAction::LoopStart {
                key,
                name,
                generation,
            } => {
                let current = self.loops.get(&key).is_some_and(|active| {
                    active.request_id == id && active.generation == generation
                });
                if !current || generation != self.generation {
                    completed.push(cancelled_completion(id));
                    return;
                }
                match result {
                    Ok(loaded) => {
                        let active = self.loops.get(&key).expect("matching loop entry exists");
                        let params = active.params;
                        let diagnostics = loaded
                            .fallback_used
                            .as_deref()
                            .map(|fallback| {
                                self.once_report(
                                    &name,
                                    format!("'{name}' is missing; using '{fallback}'"),
                                )
                            })
                            .unwrap_or_default();
                        if self
                            .handle
                            .send(play_command(loaded.buffer, params, RoomReverb::DRY))
                        {
                            self.loops
                                .get_mut(&key)
                                .expect("matching loop entry exists")
                                .active = true;
                            completed.push(AudioCompletion {
                                request_id: id,
                                outcome: AudioCompletionOutcome::LoopStarted {
                                    voice_id: params.id,
                                },
                                diagnostics,
                            });
                        } else {
                            self.loops.remove(&key);
                            completed.push(AudioCompletion {
                                request_id: id,
                                outcome: AudioCompletionOutcome::Failed(
                                    AudioCompletionError::MixerQueueFull,
                                ),
                                diagnostics,
                            });
                        }
                    }
                    Err(error) => {
                        self.loops.remove(&key);
                        completed.push(AudioCompletion {
                            request_id: id,
                            diagnostics: self.once_report(&name, error.to_string()),
                            outcome: AudioCompletionOutcome::Failed(AudioCompletionError::Load(
                                error,
                            )),
                        });
                    }
                }
            }
            other => {
                self.pending.insert(id, other);
            }
        }
    }

    fn finish_stream(
        &mut self,
        id: AudioRequestId,
        result: Result<LoadedStream, SoundError>,
        completed: &mut Vec<AudioCompletion>,
    ) {
        let Some(action) = self.pending.remove(&id) else {
            return;
        };
        let PendingAction::Stream {
            name,
            voice_id,
            params,
            generation,
        } = action
        else {
            self.pending.insert(id, action);
            return;
        };
        if generation != self.generation {
            completed.push(cancelled_completion(id));
            return;
        }
        match result {
            Ok(loaded) => {
                let diagnostics = loaded
                    .fallback_used
                    .as_deref()
                    .map(|fallback| {
                        self.once_report(&name, format!("'{name}' is missing; using '{fallback}'"))
                    })
                    .unwrap_or_default();
                if self.handle.send(Command::PlayStream {
                    buffer: loaded.buffer,
                    params,
                    room: RoomReverb::DRY,
                }) {
                    self.streams.insert(id, (voice_id, name));
                    completed.push(AudioCompletion {
                        request_id: id,
                        outcome: AudioCompletionOutcome::StreamStarted { voice_id },
                        diagnostics,
                    });
                } else {
                    completed.push(AudioCompletion {
                        request_id: id,
                        outcome: AudioCompletionOutcome::Failed(
                            AudioCompletionError::MixerQueueFull,
                        ),
                        diagnostics,
                    });
                }
            }
            Err(error) => completed.push(AudioCompletion {
                request_id: id,
                diagnostics: self.once_report(&name, error.to_string()),
                outcome: AudioCompletionOutcome::Failed(AudioCompletionError::Load(error)),
            }),
        }
    }

    fn asset_request(&self, name: &str) -> AssetRequest {
        AssetRequest {
            name: name.to_string(),
            fallback: self.fallbacks.get(name).cloned(),
        }
    }

    fn next_request_id(&mut self) -> AudioRequestId {
        self.next_request = self.next_request.wrapping_add(1);
        AudioRequestId(self.next_request)
    }

    fn ensure_pending_capacity(&self) -> Result<(), AudioRequestError> {
        if self.pending.len() + self.completed.len() >= MAX_PENDING_REQUESTS {
            Err(AudioRequestError::TooManyPendingRequests)
        } else {
            Ok(())
        }
    }

    fn next_random(&mut self) -> u32 {
        let mut value = self.rng;
        value ^= value << 13;
        value ^= value >> 17;
        value ^= value << 5;
        self.rng = value;
        value
    }

    fn resolve(&mut self, name: &SoundName) -> String {
        match name {
            SoundName::Path(path) => path.clone(),
            SoundName::Player(sound) => {
                let variant = self.next_random() >> 8;
                player_sound_path(&self.player_model, *sound, variant)
            }
        }
    }

    fn once_report(&mut self, key: &str, message: String) -> Vec<String> {
        if self.reported.insert(key.trim().to_ascii_lowercase()) {
            vec![message]
        } else {
            Vec::new()
        }
    }
}

fn play_command(buffer: std::sync::Arc<Buffer>, params: PlayParams, room: RoomReverb) -> Command {
    if room.send() > 0.0 {
        Command::PlayWithReverb {
            buffer,
            params,
            room,
        }
    } else {
        Command::Play { buffer, params }
    }
}

fn placement_and_priority(position: SoundPosition, looping: bool) -> (Placement, Priority) {
    match position {
        SoundPosition::World {
            origin,
            attenuation,
        } if attenuation > 0.0 => (
            Placement::World {
                origin: origin.to_array(),
                rolloff: attenuation,
            },
            if looping {
                Priority::Loop
            } else {
                Priority::OneShot
            },
        ),
        _ => (
            Placement::Local,
            if looping {
                Priority::Loop
            } else {
                Priority::Local
            },
        ),
    }
}

fn map_worker_queue_error(error: WorkerQueueError) -> AudioRequestError {
    match error {
        WorkerQueueError::Full => AudioRequestError::QueueFull,
        WorkerQueueError::Stopped => AudioRequestError::WorkerStopped,
    }
}

fn cancelled_completion(request_id: AudioRequestId) -> AudioCompletion {
    AudioCompletion {
        request_id,
        outcome: AudioCompletionOutcome::Cancelled,
        diagnostics: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::tests::make_wav;
    use crate::mixer::{self, Mixer};
    use crate::spatial::{RaycastWorld, estimate_room_reverb};
    use qf_sim::sound::{ATTN_NORM, SoundChannel};
    use std::collections::HashMap;
    use std::sync::{Arc, Barrier};
    use std::thread;
    use std::time::{Duration, Instant};

    const RATE: u32 = 8000;

    #[derive(Default)]
    struct Files(HashMap<String, Vec<u8>>);

    impl SoundSource for Files {
        fn read(&self, path: &str) -> Option<Vec<u8>> {
            self.0.get(path).cloned()
        }
    }

    fn system(files: &[(&str, Vec<u8>)]) -> (AudioSystem, Mixer) {
        let (handle, mixer) = mixer::create(RATE);
        let mut source = Files::default();
        for (name, data) in files {
            source.0.insert(name.to_string(), data.clone());
        }
        (
            AudioSystem::new(handle, source).expect("audio worker starts"),
            mixer,
        )
    }

    fn tone() -> Vec<u8> {
        make_wav(RATE, 1, &[16384; 800])
    }

    fn render(mixer: &mut Mixer, frames: usize) -> Vec<f32> {
        let mut output = vec![0.0; frames * 2];
        mixer.render(&mut output);
        output
    }

    fn peak(samples: &[f32]) -> f32 {
        samples
            .iter()
            .fold(0.0, |maximum, sample| maximum.max(sample.abs()))
    }

    fn wait_for(
        system: &mut AudioSystem,
        mixer: &mut Mixer,
        request_id: AudioRequestId,
    ) -> AudioCompletion {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let mut out = [0.0; 2];
            mixer.render(&mut out);
            if let Some(completion) = system
                .poll_completions()
                .into_iter()
                .find(|completion| completion.request_id == request_id)
            {
                return completion;
            }
            assert!(Instant::now() < deadline, "audio request timed out");
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn play_local(system: &mut AudioSystem, name: &str) -> AudioRequestId {
        system
            .request_event(&SoundEvent::Play {
                sound: SoundName::Path(name.into()),
                position: SoundPosition::Local,
                volume: 1.0,
                channel: SoundChannel::Auto,
            })
            .expect("request is queued")
            .expect("one-shot creates a request")
    }

    #[test]
    fn asset_reads_happen_off_the_requesting_thread() {
        struct ThreadSource {
            caller: thread::ThreadId,
            bytes: Vec<u8>,
        }

        impl SoundSource for ThreadSource {
            fn read(&self, _path: &str) -> Option<Vec<u8>> {
                assert_ne!(thread::current().id(), self.caller);
                Some(self.bytes.clone())
            }
        }

        let (handle, mut mixer) = mixer::create(RATE);
        let mut system = AudioSystem::new(
            handle,
            ThreadSource {
                caller: thread::current().id(),
                bytes: tone(),
            },
        )
        .expect("audio worker starts");
        let id = play_local(&mut system, "sounds/thread");
        let completion = wait_for(&mut system, &mut mixer, id);
        assert!(matches!(
            &completion.outcome,
            AudioCompletionOutcome::OneShotStarted { .. }
        ));
    }

    #[test]
    fn asynchronous_one_shot_reaches_the_mixer() {
        let (mut system, mut mixer) = system(&[("sounds/a.wav", tone())]);
        let id = play_local(&mut system, "sounds/a");
        let completion = wait_for(&mut system, &mut mixer, id);
        assert!(matches!(
            completion.outcome,
            AudioCompletionOutcome::OneShotStarted { .. }
        ));
        let mut out = [0.0; 2];
        mixer.render(&mut out);
        assert_eq!(out, [0.4, 0.4]);
    }

    #[test]
    fn missing_asset_is_reported_as_an_async_failure() {
        let (mut system, mut mixer) = system(&[]);
        let id = play_local(&mut system, "sounds/missing");
        let completion = wait_for(&mut system, &mut mixer, id);
        assert!(matches!(
            completion.outcome,
            AudioCompletionOutcome::Failed(AudioCompletionError::Load(SoundError::NotFound { .. }))
        ));
        assert_eq!(completion.diagnostics.len(), 1);
    }

    #[test]
    fn pending_requests_are_bounded_until_completions_are_polled() {
        let (handle, _mixer) = mixer::create(RATE);
        let mut system = AudioSystem::new(handle, Files::default()).expect("audio worker starts");
        let event = SoundEvent::Play {
            sound: SoundName::Path("sounds/missing".into()),
            position: SoundPosition::Local,
            volume: 1.0,
            channel: SoundChannel::Auto,
        };
        for _ in 0..MAX_PENDING_REQUESTS {
            system
                .request_event(&event)
                .expect("request queue has capacity");
        }
        assert_eq!(
            system.request_event(&event),
            Err(AudioRequestError::TooManyPendingRequests)
        );
    }

    #[test]
    fn fallback_only_applies_to_missing_assets() {
        let (mut system, mut mixer) = system(&[("sounds/a.wav", tone())]);
        system.add_fallback("sounds/b", "sounds/a");
        let id = play_local(&mut system, "sounds/b");
        let completion = wait_for(&mut system, &mut mixer, id);
        assert!(matches!(
            completion.outcome,
            AudioCompletionOutcome::OneShotStarted { .. }
        ));
        assert_eq!(completion.diagnostics.len(), 1);
        assert!(completion.diagnostics[0].contains("using 'sounds/a'"));
    }

    #[test]
    fn pending_loop_updates_do_not_start_duplicate_voices() {
        let (mut system, mut mixer) = system(&[("sounds/loop.wav", tone())]);
        let event = SoundEvent::LoopStart {
            key: 7,
            sound: SoundName::Path("sounds/loop".into()),
            position: SoundPosition::Local,
            volume: 0.5,
        };
        let id = system
            .request_event(&event)
            .expect("request is queued")
            .expect("new loop loads asset");
        assert_eq!(system.request_event(&event).unwrap(), None);
        let completion = wait_for(&mut system, &mut mixer, id);
        assert!(matches!(
            completion.outcome,
            AudioCompletionOutcome::LoopStarted { .. }
        ));
        mixer.render(&mut [0.0; 2]);
        assert_eq!(mixer.active_voices(), 1);
        system
            .request_event(&SoundEvent::LoopStop { key: 7 })
            .unwrap();
        mixer.render(&mut [0.0; 2]);
        assert_eq!(mixer.active_voices(), 0);
    }

    #[test]
    fn moving_loop_updates_position_without_restarting() {
        let mut samples = vec![0i16; 200];
        samples.extend(std::iter::repeat_n(16384i16, 200));
        let (mut system, mut mixer) = system(&[("sounds/fly.wav", make_wav(RATE, 1, &samples))]);
        system.set_listener(qf_math::Vec3::ZERO, 0.0);
        system.set_master_volume(1.0);
        let first = SoundEvent::LoopStart {
            key: 77,
            sound: SoundName::Path("sounds/fly".into()),
            position: SoundPosition::World {
                origin: qf_math::Vec3::new(0.0, 250.0, 0.0),
                attenuation: ATTN_NORM,
            },
            volume: 1.0,
        };
        let id = system.request_event(&first).unwrap().unwrap();
        assert!(matches!(
            wait_for(&mut system, &mut mixer, id).outcome,
            AudioCompletionOutcome::LoopStarted { .. }
        ));
        render(&mut mixer, 210);

        let moved = SoundEvent::LoopStart {
            key: 77,
            sound: SoundName::Path("sounds/fly".into()),
            position: SoundPosition::World {
                origin: qf_math::Vec3::new(0.0, -250.0, 0.0),
                attenuation: ATTN_NORM,
            },
            volume: 1.0,
        };
        assert_eq!(system.request_event(&moved).unwrap(), None);
        let output = render(&mut mixer, 64);
        assert!(
            output[output.len() - 1] > 0.2,
            "loop continued through the buffer after its source moved"
        );
        assert_eq!(mixer.active_voices(), 1);
    }

    #[test]
    fn stream_request_starts_and_stops_without_blocking() {
        let (mut system, mut mixer) = system(&[("sounds/stream.wav", tone())]);
        let id = system
            .request_stream(
                &SoundName::Path("sounds/stream".into()),
                SoundPosition::Local,
                1.0,
                true,
            )
            .unwrap();
        let completion = wait_for(&mut system, &mut mixer, id);
        assert!(matches!(
            completion.outcome,
            AudioCompletionOutcome::StreamStarted { .. }
        ));
        let mut out = [0.0; 2];
        mixer.render(&mut out);
        assert!(out[0] > 0.0);
        system.stop_stream(id).unwrap();
        mixer.render(&mut [0.0; 2]);
        assert_eq!(mixer.active_voices(), 0);
    }

    #[test]
    fn stream_pump_continues_during_a_blocked_asset_read() {
        struct BlockingSource {
            bytes: Vec<u8>,
            entered: std::sync::Arc<Barrier>,
            release: std::sync::Arc<Barrier>,
        }

        impl SoundSource for BlockingSource {
            fn read(&self, path: &str) -> Option<Vec<u8>> {
                match path {
                    "sounds/stream.wav" => Some(self.bytes.clone()),
                    "sounds/slow.wav" => {
                        self.entered.wait();
                        self.release.wait();
                        Some(self.bytes.clone())
                    }
                    _ => None,
                }
            }
        }

        let entered = std::sync::Arc::new(Barrier::new(2));
        let release = std::sync::Arc::new(Barrier::new(2));
        let (handle, mut mixer) = mixer::create(RATE);
        let mut system = AudioSystem::new(
            handle,
            BlockingSource {
                bytes: tone(),
                entered: Arc::clone(&entered),
                release: Arc::clone(&release),
            },
        )
        .expect("audio workers start");
        let stream_id = system
            .request_stream(
                &SoundName::Path("sounds/stream.wav".into()),
                SoundPosition::Local,
                1.0,
                true,
            )
            .unwrap();
        assert!(matches!(
            wait_for(&mut system, &mut mixer, stream_id).outcome,
            AudioCompletionOutcome::StreamStarted { .. }
        ));

        let slow_id = play_local(&mut system, "sounds/slow.wav");
        entered.wait();
        let mut peak_sample = 0.0f32;
        for _ in 0..15 {
            peak_sample = peak_sample.max(peak(&render(&mut mixer, 320)));
            thread::sleep(Duration::from_millis(40));
        }
        release.wait();
        assert!(peak_sample > 0.1, "stream became silent while loading");
        assert!(
            mixer.stats().stream_underruns < u64::from(RATE / 100),
            "unexpected stream starvation: {} frames",
            mixer.stats().stream_underruns
        );
        assert!(matches!(
            wait_for(&mut system, &mut mixer, slow_id).outcome,
            AudioCompletionOutcome::OneShotStarted { .. }
        ));

        system.stop_stream(stream_id).unwrap();
        render(&mut mixer, 1000);
        assert_eq!(mixer.active_voices(), 0);
    }

    #[test]
    fn short_streams_report_end_and_release_their_tracking_slot() {
        let (mut system, mut mixer) =
            system(&[("sounds/short.wav", make_wav(RATE, 1, &[16384; 4]))]);
        let id = system
            .request_stream(
                &SoundName::Path("sounds/short".into()),
                SoundPosition::Local,
                1.0,
                false,
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut completions = Vec::new();
        while !completions.iter().any(|completion: &AudioCompletion| {
            completion.request_id == id && completion.outcome == AudioCompletionOutcome::StreamEnded
        }) {
            completions.extend(system.poll_completions());
            mixer.render(&mut [0.0; 2]);
            assert!(Instant::now() < deadline, "stream end timed out");
            thread::sleep(Duration::from_millis(1));
        }
        assert!(completions.iter().any(|completion| {
            completion.request_id == id
                && matches!(
                    completion.outcome,
                    AudioCompletionOutcome::StreamStarted { .. }
                )
        }));
        render(&mut mixer, 8);
        assert_eq!(mixer.active_voices(), 0);
    }

    #[test]
    fn stop_all_cancels_pending_playback() {
        let (mut system, mut mixer) = system(&[("sounds/a.wav", tone())]);
        let id = play_local(&mut system, "sounds/a");
        system.stop_all().unwrap();
        let completions = system.poll_completions();
        assert!(completions.iter().any(|completion| {
            completion.request_id == id && completion.outcome == AudioCompletionOutcome::Cancelled
        }));
        mixer.render(&mut [0.0; 2]);
        assert_eq!(mixer.active_voices(), 0);
    }

    #[test]
    fn preload_completes_asynchronously_with_missing_reports() {
        let (mut system, mut mixer) = system(&[]);
        let id = system.request_preload(["sounds/missing"]).unwrap();
        let completion = wait_for(&mut system, &mut mixer, id);
        assert!(matches!(
            completion.outcome,
            AudioCompletionOutcome::Preloaded { loaded: 0 }
        ));
        assert_eq!(completion.diagnostics.len(), 1);
        assert!(completion.diagnostics[0].contains("not found"));
    }

    #[test]
    fn player_sound_paths_follow_legacy_names() {
        assert_eq!(
            player_sound_path("padpork", PlayerSound::Jump, 0),
            "sounds/players/padpork/jump_1"
        );
        assert_eq!(
            player_sound_path("padpork", PlayerSound::WallJump, 3),
            "sounds/players/padpork/wj_2"
        );
        assert_eq!(
            player_sound_path("x", PlayerSound::Fall(2), 9),
            "sounds/players/x/fall_2"
        );
        assert!(builtin_sound_paths("padpork").contains(&"sounds/world/tele_in".to_string()));
    }

    #[test]
    fn room_reverb_reaches_the_player_jump_voice_after_async_load() {
        struct CloseWalls;

        impl RaycastWorld for CloseWalls {
            fn cast_ray(
                &self,
                _origin: qf_math::Vec3,
                _direction: qf_math::Vec3,
                _max_distance: f32,
            ) -> Option<f32> {
                Some(64.0)
            }
        }

        let impulse = make_wav(RATE, 1, &[16384]);
        let (mut system, mut mixer) = system(&[
            ("sounds/players/padpork/jump_1.wav", impulse.clone()),
            ("sounds/players/padpork/jump_2.wav", impulse),
        ]);
        system.set_master_volume(1.0);
        let id = system
            .request_event_with_reverb(
                &SoundEvent::Play {
                    sound: SoundName::Player(PlayerSound::Jump),
                    position: SoundPosition::Local,
                    volume: 1.0,
                    channel: SoundChannel::Body,
                },
                estimate_room_reverb(&CloseWalls, qf_math::Vec3::ZERO),
            )
            .unwrap()
            .unwrap();
        let completion = wait_for(&mut system, &mut mixer, id);
        assert!(matches!(
            completion.outcome,
            AudioCompletionOutcome::OneShotStarted { .. }
        ));
        let mut output = vec![0.0; 6000 * 2];
        mixer.render(&mut output);
        assert!(output[512..2000].iter().any(|sample| sample.abs() > 1e-5));
        assert_eq!(mixer.active_voices(), 0);
    }
}
