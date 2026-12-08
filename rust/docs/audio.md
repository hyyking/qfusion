# Game Audio Architecture

Audio is split across three crates so gameplay simulation stays device-free and deterministic while real-time mixing uses a lock-free command queue and preallocated callback buffers:

```text
qf-sim::sound (pure descriptors)
  SoundEvent / SpeakerSet / MoverSounds / pmove & trigger mappers
        │
        ▼
qf-client::audio (frame routing; content mounting is owned by qf-client::content)
  owns AudioDevice, updates listener, routes movement/trigger/mover/explosion events; content mounting is owned by qf-client::content
        │
        ▼
qf-audio (async loading, chunk decoding, cache, spatialization, mixer, cpal output)
  AudioSystem ──bounded requests──▶ loader worker (source read/cache/decode)
       ▲                                  │
       └──────── poll completions ────────┘
  MixerHandle ══ command SPSC ══▶ Mixer (128 voices) ──▶ cpal stream
  stream-pump worker ══ bounded PCM SPSC ══▶ Mixer stream voice
```

---

## Simulation Sound Layer (`qf-sim/src/sound/`)

`rust/qf-sim/src/sound/` (`mod.rs`, `types.rs`, `events.rs`, `speakers.rs`, `movers.rs`, `weapons.rs`) defines pure data types with no dependency on `qf-audio` or `cpal`:

- **`SoundEvent`**:
  - `Play { sound: SoundName, position: SoundPosition, volume: f32, channel: SoundChannel }`
  - `LoopStart { key: u32, sound: SoundName, position: SoundPosition, volume: f32 }`
  - `LoopStop { key: u32 }`
- **`SoundPosition` & Attenuation**: `Local` (full volume, centered) or `World { origin, attenuation }` using legacy OpenAL rolloff constants from `gs_public.h` (`ATTN_NONE = 0.0`, `ATTN_DISTANT = 0.5`, `ATTN_NORM = 1.0`, `ATTN_IDLE = 2.5`, `ATTN_STATIC = 5.0`, `ATTN_WHISPER = 10.0`).
- **`SoundChannel`**: `Auto`, `Pain`, `Voice`, `Item`, `Body`, `MuzzleFlash` (non-`Auto` channels replace any active voice on the same entity + channel).
- **Event mappers**:
  - `sound_for_pmove_event`: Maps `PmEvent::{Jump, DoubleJump, JumpPad}` -> `PlayerSound::Jump`, `Dash` -> `PlayerSound::Dash`, `WallJump` -> `PlayerSound::WallJump`, `WallJumpFailed` -> `sounds/world/ft_walljump_failed`, and `Fall` -> `PlayerSound::Fall(0..=2)` by damage parameter.
  - Liquid transitions: entering or completely leaving water/slime plays `sounds/world/water_in` / `water_out`; lava uses `sounds/world/lava_in` / `lava_out`. Partial-depth changes do not emit a cue.
  - `sounds_for_trigger_event`: Emits world jump-pad sound (`sounds/world/jumppad`) and teleporter exit/entry sounds (`tele_out` at pre-frame origin, `tele_in` at post-frame origin).
  - `SpeakerSet`: Parses `target_speaker` entities (`LOOPED_ON`, `LOOPED_OFF`, `GLOBAL`, `RELATIVE`, `ACTIVATOR`, `attenuation`, `volume`, `noise`), emitting initial ambient loops and `targetname`-triggered toggles/one-shots while reporting malformed speakers as warnings.
  - `MoverSounds`: Parses `func_door`, `func_door_rotating`, and `func_plat` entities (`G_AssignMoverSounds` defaults: `sounds/movers/door_start`, `door_stop`, looping `elevator_move`, plus `noise_start`/`noise_stop`/`noise` overrides and `silent`). Tracks per-frame `MoverPose` deltas (`0.1 s` idle threshold) to emit positioned start/move/stop `SoundEvent`s at brush-model centers (`ATTN_STATIC`) without adding audio state to `Sim`.
  - `WeaponSounds` & `sound_for_pickup_event`: Translates `WeaponEvent`s, live `Projectile`s, and local `Inventory` transitions into weapon fire sounds, weapon switch (`weapon_switch`) and empty-ammo clicks (`weapon_noammo`), Lasergun fire/continuous hum/stop (`laser_strong_fire` / `laser_strong_hum` / `laser_strong_stop`), moving projectile flyby loops (`rocket_fly_strong`, `plasmagun_strong_fly`), grenade bounce sounds (`gren_strong_bounce*`), impact/ricochet/explosion sounds (with Riotgun pellet and damage hit-ding coalescing), and item pickup/respawn sounds.

---

## Audio Engine (`qf-audio`)

- **Decoding (`decode.rs`)**: Supports WAV (8/16/24/32-bit PCM and float, mono/stereo) and Ogg Vorbis (`lewton`). `StreamingDecoder` yields bounded interleaved `f32` chunks; ordinary short sounds still become reusable PCM buffers.
- **Caching (`cache.rs`)**: The worker-private `SoundCache` resolves legacy WAV/OGG candidate names and caches one-shot buffers and load failures. `AudioSystem` exposes non-blocking preload/play requests and pollable completions; callers cannot perform synchronous asset loads through the audio system.
- **Streaming input**: The worker reads the complete encoded asset through `SoundSource::read`, then incrementally decodes PCM into a bounded SPSC ring. This bounds decoded PCM residency and keeps I/O/decode off the callback, but encoded input remains resident for the stream lifetime (especially relevant to WAV). VFS incremental reads are not part of this milestone.
- **Spatialization (`spatial.rs`)**: Implements legacy OpenAL `AL_INVERSE_DISTANCE_CLAMPED` attenuation (`ref_distance = 250.0`, `max_distance = 8000.0`, `gain = ref / (ref + rolloff * (clamp(d, ref, max) - ref))`) and cosine-shaped stereo panning from the listener's right vector (`Listener::from_yaw`). Its `RaycastWorld` interface samples six cardinal and eight corner directions to estimate a capped reverb send from nearby solid geometry; clear rays contribute no send.
- **Real-time Mixer & Device (`mixer.rs`, `device.rs`)**:
  - Preallocates **128 voices** with priority tiers (`Ambient < Loop < OneShot < Local < Stream`); when full, steals the lowest-priority (then oldest) voice.
  - Supports looping, pitch scaling, linear resampling to the output device's sample rate, per-block gain smoothing ramps, click-free stop fade-outs, and output clamping across `cpal` `f32`/`i16`/`u16` streams (mono, stereo, or multi-channel front pair).
  - Stream voices consume bounded PCM rings without callback I/O, locks, or allocation. Underruns render silence and increment `stream_underruns`.
  - Uses a preallocated stereo comb/all-pass reverb bus for voices carrying a room send; ordinary sounds stay dry and callback rendering does not allocate.
  - Commands cross from `MixerHandle` into the `cpal` callback over a lock-free `rtrb` SPSC ring buffer (overflow increments `dropped_commands()` without blocking).
- **Front-end System (`system.rs`)**: `AudioSystem` owns the loading worker, sets default master volume (`0.8`), resolves player sounds, tracks loop voices, and reports request results through `poll_completions`. `request_event`, `request_stream`, and `request_preload` are non-blocking; `stop_all` invalidates pending playback. Missing-only fallbacks remain opt-in and never hide decode failures.

---

## Client Integration & Testing

`qf-client::audio::GameSound` (`rust/qf-client/src/audio.rs`) content mounted by `qf-client::content` via `--game-dir` packs and the map `.pk3`; `GameSound` registers the `tele_out -> tele_in` stock-pack fallback, schedules built-in player/world/explosion/mover/speaker preloads, starts `LOOPED_ON` map speakers, polls audio completions, updates listener position/yaw every frame, and plays:

- Local player `pmove` sounds and `TriggerEvent` sounds.
- `MoverSounds` transitions from live `MoverPose`s.
- `WeaponSounds` fire, switch, no-ammo, Lasergun hum/stop, moving projectile flyby loops, grenade bounces, weapon impacts/explosions, hit confirmation dings, and freeplay item pickup/respawn sounds.
- Bomb-site detonation blasts (`GameSound::play_explosions` -> `sounds/weapons/rocket_strong_explosion` at `ATTN_NORM`).
- On-demand UI test sound (`B` -> `sounds/menu/ok`), retrying `AudioDevice::start_default()` if no audio device was available at startup.

For local successful jump, double-jump, jump-pad, and wall-jump voices, the client passes its current solid-world raycaster (BSP plus movers) to `qf-audio`; the estimated room send controls only that voice's reverb, leaving other sounds unchanged.

From the main or in-game menu select **Settings → Sound** to adjust master volume and
reverb amount, each from 0% to 100%. A 0% reverb amount makes jump voices dry; 100%
preserves the full raycast-derived room effect. Volume changes affect active sounds
immediately, while reverb changes apply to subsequent jump voices. Both values are saved
in `audio.toml` under the QFusion configuration directory (`%APPDATA%\qfusion` on Windows,
or `$XDG_CONFIG_HOME/qfusion` / `$HOME/.config/qfusion` elsewhere). Existing audio settings
files without `reverb_amount` retain the default 100% setting.

`rust/qf-audio/tests/offline_render.rs` exercises async one-shot loading, real Ogg stream rendering, and `Mixer` headlessly without an audio device against real Warsow packs when `QF_BASEWSW` (or a default install) is available.

---

## Render-Only Effect Lights

Bomb explosion events also create a warm dynamic light with a 0.6-second linear fade. The render client selects the four brightest lights for the world lightmap stage and lit model shading; no light state is fed back into the simulation. Use repeatable `--shot-light x,y,z` with `--screenshot` for headless visual checks. Projectile flight lights are outside this explosion-light path.

---

## Planned Audio Additions

- **Additional gameplay cues**: Surface-material footsteps, full-submersion underwater ambience, pain/death sounds, and wiring the selected player model to its sound set.
- **Entity and map integration**: General persistent emitter handles, `target_speaker` triggering from ECS `Use` events, and custom-gametype ambient/speaker metadata.
- **Mix controls and music feature**: Per-category buses/volume controls and background-music selection/playlist behavior. The stream API is present, but no client music UI or playlist integration is included yet.
