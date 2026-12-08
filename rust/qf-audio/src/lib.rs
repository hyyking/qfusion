//! Device-independent and device-backed audio for QFusion.
//!
//! `qf-audio` provides the four stages used by the game:
//!
//! 1. [`crate::decode`] decodes WAV/Ogg Vorbis to reusable [`crate::mixer::Buffer`] values
//!    or incrementally yields PCM chunks for streaming voices.
//! 2. [`crate::mixer`] owns real-time mixing, voice allocation, priority and channel
//!    replacement, resampling, looping, stereo gain, and an optional reverb bus.
//! 3. [`crate::spatial`] implements the legacy distance and pan model and estimates
//!    room reverb from client-provided solid-world raycasts.
//! 4. [`crate::system::AudioSystem`] asynchronously loads assets, translates
//!    [`qf_sim::sound::SoundEvent`] values into mixer commands, and exposes pollable
//!    completion and failure results.
//!
//! A running [`crate::device::AudioDevice`] is the cpal-backed convenience path. It creates
//! an output stream, a [`crate::mixer::MixerHandle`], and a [`crate::mixer::Mixer`] at the
//! device's output sample rate. Device creation and stream lifetime are owned by
//! [`crate::device::AudioDevice`]; dropping it stops playback. For deterministic or
//! headless rendering, use [`crate::mixer::create`] directly instead and call
//! [`crate::mixer::Mixer::render`] with the desired stereo buffer.
//!
//! # Threading and lifetime
//!
//! [`crate::system::AudioSystem`] moves its [`crate::cache::SoundSource`] to a
//! background loader and uses a dedicated stream-pump worker. Its request
//! methods enqueue one-shot, stream, and preload work without reading or
//! decoding on the caller thread; call
//! [`crate::system::AudioSystem::poll_completions`] to dispatch ready voices and
//! receive failures. Stream PCM crosses to the mixer through a bounded SPSC ring.
//! The mixer callback performs no content I/O, locking, or stream allocation.
//!
//! The simulation/control side sends mixer commands through
//! [`crate::mixer::MixerHandle`]. A [`crate::mixer::Mixer`] must be used on the rendering
//! thread: it drains commands and renders into caller-provided interleaved stereo
//! buffers. The command queue and voice table are fixed-size. Buffers are shared
//! with `Arc`; the worker cache retains successful one-shot entries.
//!
//! # Failure contracts
//!
//! Hardware and stream failures are reported by [`crate::device::AudioError`].
//! [`crate::cache::SoundError`] reports missing content separately from decode failures.
//! Unsupported containers or formats and corrupt Ogg data are not silently
//! replaced. [`crate::system::AudioSystem`] can opt in to a fallback for a missing
//! asset, but decode failures are never substituted. Load and decode errors arrive
//! in [`crate::system::AudioCompletion`] values from
//! [`crate::system::AudioSystem::poll_completions`].
//! Queue overflow and voice priority rejection are runtime counters, not errors:
//! they are visible in [`crate::mixer::AudioStatsSnapshot`] and are also exposed through
//! the system and device wrappers.
//!
//! # Offline, device-free example
//!
//! The following creates a mixer and renders two stereo frames from a mono buffer.
//! It needs no audio hardware, virtual filesystem, or decoder data.
//!
//! ```
//! use std::sync::Arc;
//!
//! use qf_audio::mixer::{
//!     self, Buffer, Command, Placement, PlayParams, Priority, VoiceId,
//! };
//!
//! let (mut handle, mut mixer) = mixer::create(48_000);
//! let buffer = Arc::new(Buffer {
//!     name: "test-tone".into(),
//!     sample_rate: 48_000,
//!     channels: 1,
//!     samples: vec![0.25, 0.25, 0.25, 0.25].into(),
//! });
//! assert!(handle.send(Command::Play {
//!     buffer,
//!     params: PlayParams {
//!         id: VoiceId(1),
//!         priority: Priority::OneShot,
//!         placement: Placement::Local,
//!         volume: 1.0,
//!         pitch: 1.0,
//!         looping: false,
//!         channel_key: None,
//!     },
//! }));
//!
//! let mut stereo = [0.0_f32; 4];
//! mixer.render(&mut stereo);
//! assert!(stereo.iter().any(|sample| *sample != 0.0));
//! ```

pub mod cache;
pub mod decode;
pub mod device;
pub mod mixer;
pub mod spatial;
pub mod system;
mod worker;

pub use device::{AudioDevice, AudioError};
pub use mixer::{AudioStats, AudioStatsSnapshot};
pub use system::AudioSystem;
