//! Headless end-to-end render: async asset requests -> mixer -> PCM, no device.
//! Uses the Warsow install for real ogg/wav content and skips when it is absent
//! (override the location with `QF_BASEWSW`).

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use qf_audio::AudioSystem;
use qf_audio::mixer::{self, Mixer};
use qf_audio::system::{AudioCompletion, AudioCompletionOutcome, AudioRequestId};
use qf_content::bsp::entities::parse_entities;
use qf_content::vfs::Vfs;
use qf_sim::sound::{
    ATTN_IDLE, PlayerSound, SoundChannel, SoundEvent, SoundName, SoundPosition, SpeakerSet,
};

const RATE: u32 = 48_000;

fn game_vfs() -> Option<Vfs> {
    let dir = PathBuf::from(r"C:\Program Files (x86)\Warsow 2.1\basewsw");
    let dir = std::env::var_os("QF_BASEWSW").map_or(dir, PathBuf::from);
    if !dir.is_dir() {
        eprintln!("skipping: {} not found", dir.display());
        return None;
    }
    let mut vfs = Vfs::new();
    vfs.mount_pk3_dir(&dir).ok()?;
    Some(vfs)
}

fn peak(samples: &[f32]) -> f32 {
    samples
        .iter()
        .fold(0.0, |maximum, sample| maximum.max(sample.abs()))
}

fn wait_for(
    audio: &mut AudioSystem,
    mixer: &mut Mixer,
    request_id: AudioRequestId,
) -> AudioCompletion {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let completions = audio.poll_completions();
        mixer.render(&mut [0.0; 2]);
        if let Some(completion) = completions
            .into_iter()
            .find(|completion| completion.request_id == request_id)
        {
            return completion;
        }
        assert!(Instant::now() < deadline, "audio request timed out");
        thread::sleep(Duration::from_millis(1));
    }
}

fn preload<I, N>(audio: &mut AudioSystem, mixer: &mut Mixer, names: I) -> AudioCompletion
where
    I: IntoIterator<Item = N>,
    N: AsRef<str>,
{
    let id = audio.request_preload(names).expect("preload is queued");
    wait_for(audio, mixer, id)
}

fn dispatch(audio: &mut AudioSystem, mixer: &mut Mixer, events: &[SoundEvent]) {
    for event in events {
        if let Some(id) = audio.request_event(event).expect("sound request is queued") {
            let completion = wait_for(audio, mixer, id);
            assert!(
                !matches!(completion.outcome, AudioCompletionOutcome::Failed(_)),
                "sound request failed: {completion:?}"
            );
        }
    }
}

#[test]
fn real_content_renders_and_pans() {
    let Some(vfs) = game_vfs() else { return };
    let (handle, mut mixer) = mixer::create(RATE);
    let mut audio = AudioSystem::new(handle, vfs).expect("audio worker starts");
    let preload = audio.request_preload_builtin().expect("preload is queued");
    let completion = wait_for(&mut audio, &mut mixer, preload);
    let AudioCompletionOutcome::Preloaded { .. } = completion.outcome else {
        panic!("unexpected preload result: {completion:?}");
    };
    assert!(
        completion.diagnostics.len() == 1 && completion.diagnostics[0].contains("tele_out"),
        "unexpected reports: {:#?}",
        completion.diagnostics
    );

    audio.set_listener(qf_math::Vec3::ZERO, 0.0);
    let id = audio
        .request_event(&SoundEvent::Play {
            sound: SoundName::Player(PlayerSound::Dash),
            position: SoundPosition::Local,
            volume: 1.0,
            channel: SoundChannel::Body,
        })
        .unwrap()
        .unwrap();
    assert!(matches!(
        wait_for(&mut audio, &mut mixer, id).outcome,
        AudioCompletionOutcome::OneShotStarted { .. }
    ));
    let mut out = vec![0.0; RATE as usize / 10 * 2];
    mixer.render(&mut out);
    assert!(peak(&out) > 0.01, "decoded ogg is audible");
    mixer.render(&mut vec![0.0; RATE as usize * 4]);
    assert_eq!(mixer.active_voices(), 0);

    let id = audio
        .request_event(&SoundEvent::Play {
            sound: SoundName::Path("sounds/world/tele_in".into()),
            position: SoundPosition::World {
                origin: qf_math::Vec3::new(0.0, -400.0, 0.0),
                attenuation: ATTN_IDLE,
            },
            volume: 1.0,
            channel: SoundChannel::Auto,
        })
        .unwrap()
        .unwrap();
    assert!(matches!(
        wait_for(&mut audio, &mut mixer, id).outcome,
        AudioCompletionOutcome::OneShotStarted { .. }
    ));
    let mut out = vec![0.0; RATE as usize / 4 * 2];
    mixer.render(&mut out);
    let left: Vec<f32> = out.iter().step_by(2).copied().collect();
    let right: Vec<f32> = out.iter().skip(1).step_by(2).copied().collect();
    assert!(peak(&right) > 0.001);
    assert!(
        peak(&left) < 1e-6,
        "hard-right source is silent on the left"
    );
}

#[test]
fn speaker_names_resolve_and_ambient_loop_runs() {
    let Some(vfs) = game_vfs() else { return };
    let speakers = SpeakerSet::from_entities(
        &parse_entities(
            r#"{ "classname" "target_speaker" "origin" "0 0 0" "noise" "sounds/ambient/ceilingfan.ogg"
                "attenuation" "3" "spawnflags" "1" }
               { "classname" "target_speaker" "origin" "0 0 0" "noise" "sounds/world/dong.wav" "spawnflags" "16" }"#,
        )
        .unwrap(),
    );
    let (handle, mut mixer) = mixer::create(RATE);
    let mut audio = AudioSystem::new(handle, vfs).expect("audio worker starts");
    let preloaded = preload(
        &mut audio,
        &mut mixer,
        speakers
            .speakers
            .iter()
            .map(|speaker| speaker.noise.clone()),
    );
    assert!(preloaded.diagnostics.is_empty());
    dispatch(&mut audio, &mut mixer, &speakers.initial_events());
    audio.set_listener(qf_math::Vec3::new(100.0, 0.0, 0.0), 0.0);
    let mut out = vec![0.0; RATE as usize * 2];
    for _ in 0..30 {
        mixer.render(&mut out);
    }
    assert_eq!(mixer.active_voices(), 1, "loop outlives the sample length");
    assert!(
        peak(&out) > 0.0001,
        "ambient loop was silent; peak={} underruns={}",
        peak(&out),
        mixer.stats().stream_underruns
    );
}

#[test]
fn missing_content_is_reported_asynchronously() {
    let Some(vfs) = game_vfs() else { return };
    let (handle, mut mixer) = mixer::create(RATE);
    let mut audio = AudioSystem::new(handle, vfs).expect("audio worker starts");
    let completion = preload(&mut audio, &mut mixer, ["sounds/definitely/missing"]);
    assert!(matches!(
        completion.outcome,
        AudioCompletionOutcome::Preloaded { loaded: 0 }
    ));
    assert_eq!(completion.diagnostics.len(), 1);
    assert!(completion.diagnostics[0].contains("not found"));
}

#[test]
fn weapon_fire_flyby_and_impact_sounds_render_from_real_packs() {
    use qf_math::Vec3;
    use qf_sim::combat::{Projectile, WeaponEvent, WeaponId};
    use qf_sim::sound::WeaponSounds;

    let Some(vfs) = game_vfs() else { return };
    let (handle, mut mixer) = mixer::create(RATE);
    let mut audio = AudioSystem::new(handle, vfs).expect("audio worker starts");
    let _ = preload(
        &mut audio,
        &mut mixer,
        qf_audio::system::builtin_sound_paths("padpork"),
    );
    audio.set_listener(Vec3::ZERO, 0.0);

    let mut sounds = WeaponSounds::default();
    let mut rocket = Projectile {
        id: 1,
        owner: 0,
        weapon: WeaponId::RocketLauncher,
        origin: Vec3::new(100.0, 200.0, 0.0),
        velocity: Vec3::new(1150.0, -400.0, 0.0),
        age_ms: 16,
    };
    let events = sounds.update(
        0,
        None,
        true,
        &[WeaponEvent::Fired {
            player: 0,
            weapon: WeaponId::RocketLauncher,
            origin: Vec3::ZERO,
            direction: Vec3::X,
        }],
        std::slice::from_ref(&rocket),
        0.016,
    );
    dispatch(&mut audio, &mut mixer, &events);

    let mut out = vec![0.0; RATE as usize / 10 * 2];
    mixer.render(&mut out);
    assert!(peak(&out) > 0.01, "rocket fire + fly loop are audible");

    rocket.origin = Vec3::new(200.0, -200.0, 0.0);
    let events = sounds.update(0, None, false, &[], std::slice::from_ref(&rocket), 0.016);
    dispatch(&mut audio, &mut mixer, &events);
    mixer.render(&mut out);
    assert!(peak(&out) > 0.005);

    let events = sounds.update(
        0,
        None,
        false,
        &[WeaponEvent::Impact {
            weapon: WeaponId::RocketLauncher,
            origin: rocket.origin,
            normal: -Vec3::X,
            victim: None,
        }],
        &[],
        0.016,
    );
    dispatch(&mut audio, &mut mixer, &events);
    mixer.render(&mut out);
    assert!(peak(&out) > 0.01, "rocket explosion is audible");
}

#[test]
fn ogg_stream_decodes_incrementally_and_loops() {
    let Some(vfs) = game_vfs() else { return };
    let (handle, mut mixer) = mixer::create(RATE);
    let mut audio = AudioSystem::new(handle, vfs).expect("audio worker starts");
    let id = audio
        .request_stream(
            &SoundName::Path("sounds/weapons/rocket_fly_strong".into()),
            SoundPosition::Local,
            1.0,
            true,
        )
        .expect("stream request is queued");
    assert!(matches!(
        wait_for(&mut audio, &mut mixer, id).outcome,
        AudioCompletionOutcome::StreamStarted { .. }
    ));

    let mut out = vec![0.0; 2048 * 2];
    for _ in 0..20 {
        mixer.render(&mut out);
        thread::sleep(Duration::from_millis(43));
    }
    assert!(
        peak(&out) > 0.0001,
        "stream was silent; peak={} underruns={}",
        peak(&out),
        mixer.stats().stream_underruns
    );
    audio.stop_stream(id).unwrap();
    mixer.render(&mut [0.0; 2]);
    assert_eq!(mixer.active_voices(), 0);
}
