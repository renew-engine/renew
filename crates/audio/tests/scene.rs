//! A scripted scene, rendered offline and written out as a WAV.
//!
//! This is the engine used the way a game would use it for twelve
//! seconds: music with a beat grid behind a bus that ducks under speech,
//! a car driving past the listener (a generated engine and tyres on one
//! moving emitter, with Doppler and a reverb send), footsteps from a
//! container, wind, interface tones, a snapshot that muffles the world
//! and lets it go again. The result is checked for sanity and for being
//! the same on a second run, and left under the target directory for
//! anyone who does have ears.

// A test file: helpers outside `#[test]` functions set scenes up with
// `expect`, and measuring a buffer is arithmetic between sample counts
// and floats throughout.
#![allow(
    clippy::expect_used,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::float_cmp,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::many_single_char_names
)]

use std::f32::consts::TAU;
use std::sync::Arc;

use renew_audio::analysis::{db_to_gain, peak, rms};
use renew_audio::effects::{
    Biquad, Compressor, CompressorParams, FilterKind, Reverb, ReverbParams, ReverbPreset,
};
use renew_audio::generators::{
    CombustionEngine, EngineProfile, FormantMurmur, MurmurVoice, Tone, TyreNoise, TyreSurface,
    WindNoise,
};
use renew_audio::music::{MusicPlayer, MusicSource, MusicSync, MusicTrack, Transition};
use renew_audio::synth::{Adsr, Waveform};
use renew_audio::{
    BusId, ContainerMode, Decoder, Ducking, Emitter, EngineConfig, Listener, MemoryDecoder,
    PlayParams, Snapshot, SoundContainer, SoundData, SpatialMode, engine, wave,
};

const RATE: u32 = 48_000;
const SECONDS: usize = 12;
/// The game's frame: 100 updates a second.
const STEP: usize = 480;

/// Two bars of a plucked arpeggio at 120 beats a minute, as a stereo loop.
fn music_loop(root: f32, level: f32) -> SoundData {
    let beat = RATE as usize / 2;
    let mut samples = vec![0.0_f32; beat * 8 * 2];
    let steps = [0.0_f32, 7.0, 12.0, 16.0, 12.0, 7.0, 19.0, 12.0];
    for (index, semitones) in steps.iter().enumerate() {
        let frequency = root * 2.0_f32.powf(semitones / 12.0);
        for n in 0..beat {
            let t = n as f32 / RATE as f32;
            let envelope = (1.0 - (-t * 400.0).exp()) * (-t * 5.0).exp();
            let value = level
                * envelope
                * ((TAU * frequency * t).sin() + 0.3 * (TAU * 2.0 * frequency * t).sin());
            let at = (index * beat + n) * 2;
            samples[at] += value * (0.6 + 0.4 * (index % 2) as f32);
            samples[at + 1] += value * (1.0 - 0.4 * (index % 2) as f32);
        }
    }
    SoundData::new(2, RATE, samples)
}

/// A short thud: decaying low-passed noise, different for each seed.
fn footstep(seed: u32) -> SoundData {
    let mut state = seed;
    let mut low = 0.0_f32;
    let samples = (0..4800)
        .map(|n| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let white = (state >> 8) as f32 / 8_388_608.0 - 1.0;
            low += (white - low) * 0.15;
            low * (-(n as f32) / 500.0).exp() * 0.9
        })
        .collect();
    SoundData::new(1, RATE, samples)
}

fn render_scene() -> Vec<f32> {
    let mut config = EngineConfig::new(2, RATE);
    config.spatial_mode = SpatialMode::Headphones;
    let (mut audio, mut renderer) = engine(config);
    let rate = RATE as f32;

    // The mix: five buses under the master and a reverb return.
    let music_bus = audio.create_bus("music", BusId::MASTER).expect("bus");
    let effects = audio.create_bus("effects", BusId::MASTER).expect("bus");
    let ambience = audio.create_bus("ambience", BusId::MASTER).expect("bus");
    let voice_bus = audio.create_bus("voice", BusId::MASTER).expect("bus");
    let interface = audio.create_bus("interface", BusId::MASTER).expect("bus");
    let reverb = audio.create_bus("reverb", BusId::MASTER).expect("bus");
    audio
        .add_effect(
            reverb,
            Box::new(Reverb::new(rate, ReverbParams::preset(ReverbPreset::Hall))),
        )
        .expect("slot");
    audio.set_reverb_bus(Some(reverb));
    let muffle = audio
        .add_effect(
            effects,
            Box::new(Biquad::new(rate, FilterKind::LowPass, 18_000.0, 0.707, 0.0)),
        )
        .expect("slot");
    audio
        .add_effect(
            BusId::MASTER,
            Box::new(Compressor::new(rate, CompressorParams::default())),
        )
        .expect("slot");
    audio.set_bus_ducking(music_bus, Some(Ducking::keyed_from(voice_bus)));
    audio.set_bus_volume(music_bus, 0.7, 0.0);
    let open = Snapshot::new()
        .bus_volume(effects, 1.0)
        .bus_volume(ambience, 0.8)
        .effect_param(effects, muffle, Biquad::FREQUENCY, 18_000.0);
    let underwater = Snapshot::new()
        .bus_volume(effects, 0.6)
        .bus_volume(ambience, 0.3)
        .effect_param(effects, muffle, Biquad::FREQUENCY, 500.0);
    audio.apply_snapshot(&open, 0.0);

    // Music: two tracks on one beat grid; the second is a stream with a
    // quiet second stem that is brought in later.
    let first = audio.load_sound(music_loop(220.0, 0.25)).expect("loads");
    let second = Arc::new(music_loop(293.66, 0.25));
    let pad = Arc::new(music_loop(146.83, 0.2));
    let stream = |data: &Arc<SoundData>| {
        let data = Arc::clone(data);
        MusicSource::Stream(Arc::new(move || {
            Some(Box::new(MemoryDecoder::new(Arc::clone(&data))) as Box<dyn Decoder>)
        }))
    };
    let mut music = MusicPlayer::new(music_bus);
    let track_a = music.add_track(
        MusicTrack::from_sound(&audio, first)
            .expect("known")
            .looping(true)
            .with_tempo(120.0, 4, 0),
    );
    let mut track = MusicTrack::from_sound(&audio, first)
        .expect("known")
        .looping(true)
        .with_tempo(120.0, 4, 0)
        .with_stem(stream(&pad), 0.0);
    track.stems[0].source = stream(&second);
    let track_b = music.add_track(track);
    music.play(&mut audio, track_a, Transition::CUT);

    // The world: a car that drives past, wind, footsteps.
    let (motor, motor_controls) = CombustionEngine::new(EngineProfile::inline(4), 11);
    let (tyres, tyre_controls) = TyreNoise::new(TyreSurface::TARMAC, 12);
    let (wind, wind_controls) = WindNoise::new(13);
    let car_at = |t: f32| [40.0 - 16.0 * t, 0.5, 6.0];
    let mut car = Emitter::at(car_at(0.0));
    car.min_distance = 4.0;
    car.reverb_send = 0.25;
    car.velocity = [-16.0, 0.0, 0.0];
    let motor_voice = audio
        .play_generator(
            Box::new(motor),
            &PlayParams::new().bus(effects).emitter(car).fade_in(0.5),
        )
        .expect("plays");
    let tyre_voice = audio
        .play_generator(
            Box::new(tyres),
            &PlayParams::new().bus(effects).emitter(car).volume(0.8),
        )
        .expect("plays");
    audio
        .play_generator(
            Box::new(wind),
            &PlayParams::new().bus(ambience).fade_in(2.0).volume(0.5),
        )
        .expect("plays");
    let steps: Vec<_> = (1..=4)
        .map(|seed| audio.load_sound(footstep(seed)).expect("loads"))
        .collect();
    let mut footsteps = SoundContainer::new(steps, ContainerMode::Shuffle)
        .with_pitch_variation(1.5)
        .with_volume_variation(4.0)
        .with_max_instances(3);
    let (murmur, murmur_controls) = FormantMurmur::new(MurmurVoice::default(), 21);
    murmur_controls.speaking.set(0.0);
    let mut murmur = Some(murmur);

    let mut out = Vec::with_capacity(SECONDS * RATE as usize * 2);
    for step in 0..SECONDS * RATE as usize / STEP {
        let t = step as f32 * STEP as f32 / rate;
        audio.set_listener(&Listener::default());

        // The car accelerates in, lifts off as it passes, and is gone.
        let position = car_at(t);
        audio.set_emitter_position(motor_voice, position, [-16.0, 0.0, 0.0]);
        audio.set_emitter_position(tyre_voice, position, [-16.0, 0.0, 0.0]);
        let lifting = t > 2.6 && t < 3.6;
        motor_controls
            .rpm
            .set(1800.0 + 3500.0 * (t / 5.0).min(1.0) - if lifting { 1200.0 } else { 0.0 });
        motor_controls.load.set(if lifting { 0.0 } else { 0.8 });
        tyre_controls.speed.set(0.6);
        tyre_controls.slip.set(if lifting { 0.7 } else { 0.0 });
        wind_controls.speed.set(0.3 + 0.3 * (t / 12.0));

        match step {
            // Interface tones.
            50 | 1100 => {
                let tone = Tone::new(
                    Waveform::Triangle,
                    880.0,
                    0.06,
                    Adsr::new(0.002, 0.03, 0.5, 0.08),
                    0.25,
                )
                .with_sweep(if step == 50 { 6.0 } else { -6.0 });
                audio.play_generator(Box::new(tone), &PlayParams::new().bus(interface));
            }
            // On the next bar, the second track; later its pad comes up.
            330 => {
                music.play(
                    &mut audio,
                    track_b,
                    Transition {
                        sync: MusicSync::NextBar,
                        fade_out: 0.5,
                        fade_in: 0.0,
                    },
                );
            }
            520 => music.set_stem_volume(&mut audio, 1, 1.0, 1.5),
            // Speech starts, and the music gets out of its way.
            600 => {
                if let Some(murmur) = murmur.take() {
                    audio.play_generator(
                        Box::new(murmur),
                        &PlayParams::new().bus(voice_bus).pan(-0.2),
                    );
                }
                murmur_controls.speaking.set(1.0);
            }
            850 => murmur_controls.speaking.set(0.0),
            // The world goes under water and comes back.
            900 => audio.apply_snapshot(&underwater, 0.4),
            1020 => audio.blend_snapshots(&[(&open, 0.75), (&underwater, 0.25)], 0.6),
            1150 => music.stop(&mut audio, 0.45),
            _ => {}
        }
        // Somebody walks around the listener.
        if (60..900).contains(&step) && step % 45 == 0 {
            let angle = step as f32 * 0.01;
            let mut emitter = Emitter::at([angle.cos() * 3.0, 0.0, angle.sin() * 3.0]);
            emitter.reverb_send = 0.35;
            audio.play_container(
                &mut footsteps,
                &PlayParams::new().bus(effects).emitter(emitter),
            );
        }

        audio.update();
        music.update(&mut audio);
        while audio.poll_event().is_some() {}
        out.extend(renderer.render_to_vec(STEP));
    }
    out
}

#[test]
fn a_scripted_scene_renders_the_same_twice_and_is_written_as_a_wav() {
    let out = render_scene();
    assert_eq!(out.len(), SECONDS * RATE as usize * 2);
    assert!(out.iter().all(|sample| sample.is_finite()));
    assert!(
        peak(&out) <= db_to_gain(-0.3) + 1e-6,
        "limited: {}",
        peak(&out)
    );
    // Every second of it has something in it, and none of it is a wall of noise.
    for (second, chunk) in out.chunks(RATE as usize * 2).enumerate() {
        let level = rms(chunk);
        assert!(level > 0.003 && level < 0.5, "second {second}: {level}");
    }
    assert!(
        out == render_scene(),
        "the same script must render the same samples"
    );

    let bytes = wave::encode_pcm16(&out, 2, RATE);
    let decoded = wave::decode(&bytes).expect("our own file");
    assert_eq!(decoded.frames(), (SECONDS * RATE as usize) as u64);
    let path = format!("{}/audio_scene.wav", env!("CARGO_TARGET_TMPDIR"));
    // The one place this crate's tests touch a disk: the scene is left
    // under the build's own scratch directory for a person to listen to.
    #[allow(clippy::disallowed_methods)]
    std::fs::write(&path, &bytes).expect("the target directory is writable");
}
