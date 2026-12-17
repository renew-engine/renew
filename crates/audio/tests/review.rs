//! Regression tests for defects found in review: each one renders the
//! scenario that was wrong and measures that it no longer is.

// A test file: measuring a buffer is arithmetic between sample counts
// and floats throughout, and set-up outside `#[test]` uses `expect`.
#![allow(
    clippy::expect_used,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::float_cmp,
    clippy::too_many_lines,
    clippy::similar_names
)]

use std::f32::consts::{FRAC_1_SQRT_2, TAU};
use std::sync::Arc;

use renew_audio::analysis::{channel, db_to_gain, goertzel, max_step, peak, rms};
use renew_audio::effects::{
    Biquad, Chorus, ChorusParams, Compressor, CompressorParams, Effect, FilterKind, Limiter,
    LimiterParams,
};
use renew_audio::generators::{CombustionEngine, EngineProfile, Tone};
use renew_audio::music::{MusicPlayer, MusicSync, MusicTrack, Transition};
use renew_audio::synth::{Adsr, Waveform};
use renew_audio::{
    AudioEngine, AudioError, AudioEvent, AudioRenderer, BusId, ContainerMode, EngineConfig,
    FadeCurve, FinishReason, FnDecoder, MemoryDecoder, PlayParams, Snapshot, SoundContainer,
    SoundData, StartTime, engine, wave,
};

const RATE: u32 = 48_000;

fn plain() -> (AudioEngine, AudioRenderer) {
    let mut config = EngineConfig::new(2, RATE);
    config.master_limiter = false;
    engine(config)
}

fn sine(frequency: f32, amplitude: f32, frames: usize) -> SoundData {
    let samples = (0..frames)
        .map(|n| amplitude * (TAU * frequency * n as f32 / RATE as f32).sin())
        .collect();
    SoundData::new(1, RATE, samples)
}

fn steady(level: f32, frames: usize) -> SoundData {
    SoundData::new(1, RATE, vec![level; frames])
}

fn left(out: &[f32]) -> Vec<f32> {
    channel(out, 2, 0)
}

fn events(audio: &mut AudioEngine) -> Vec<AudioEvent> {
    audio.update();
    std::iter::from_fn(|| audio.poll_event()).collect()
}

fn all_finite(out: &[f32]) -> bool {
    out.iter()
        .all(|sample| sample.is_finite() && sample.abs() <= 1.0)
}

// ---- B1 ----------------------------------------------------------------

#[test]
fn ordinary_out_of_range_values_do_not_stop_the_callback() {
    // A limiter ceiling of +800 dB set through the engine.
    let (mut audio, mut renderer) = engine(EngineConfig::new(2, RATE));
    let bus = audio.create_bus("effects", BusId::MASTER).expect("bus");
    let limiter = Limiter::new(RATE as f32, LimiterParams::default());
    let slot = audio.add_effect(bus, Box::new(limiter)).expect("slot");
    let tone = audio.load_sound(sine(440.0, 0.5, 96_000)).expect("loads");
    audio
        .play(tone, &PlayParams::new().bus(bus))
        .expect("plays");
    audio.set_effect_param(bus, slot, Limiter::CEILING_DB, 800.0);
    assert!(all_finite(&renderer.render_to_vec(9600)));

    // Effects built from values no range allows.
    for bad in [800.0, f32::NAN, f32::INFINITY] {
        let limiter = Limiter::new(
            RATE as f32,
            LimiterParams {
                ceiling_db: bad,
                release: bad,
                lookahead: bad,
            },
        );
        let chorus = Chorus::new(
            RATE as f32,
            ChorusParams {
                delay_ms: bad,
                depth_ms: bad,
                ..ChorusParams::default()
            },
        );
        let filter = Biquad::new(0.0, FilterKind::Peaking, bad, bad, bad);
        audio.add_effect(bus, Box::new(limiter)).expect("slot");
        audio.add_effect(bus, Box::new(chorus)).expect("slot");
        let slot = audio.add_effect(bus, Box::new(filter)).expect("slot");
        assert!(
            all_finite(&renderer.render_to_vec(4800)),
            "built with {bad}"
        );
        for remove in [slot - 2, slot - 1, slot] {
            audio.remove_effect(bus, remove);
        }
    }

    // An engine-sound profile for a slow engine.
    let mut profile = EngineProfile::inline(4);
    profile.max_rpm = 40.0;
    let (motor, controls) = CombustionEngine::new(profile, 1);
    controls.load.set(1.0);
    audio
        .play_generator(Box::new(motor), &PlayParams::new())
        .expect("plays");
    let out = renderer.render_to_vec(48_000);
    assert!(all_finite(&out));
    assert!(rms(&out[48_000..]) > 1.0e-4, "and it is still heard");
}

/// An effect that accepts any parameter id and states no ranges.
struct Open;

impl Effect for Open {
    fn process(&mut self, _left: &mut [f32], _right: &mut [f32]) {}
    fn set_param(&mut self, _param: u32, _value: f32) {}
    fn reset(&mut self) {}
}

#[test]
fn an_effect_parameter_is_held_to_its_range_where_it_enters() {
    let (mut audio, mut renderer) = engine(EngineConfig::new(2, RATE));
    let bus = audio.create_bus("effects", BusId::MASTER).expect("bus");
    let limiter = Limiter::new(RATE as f32, LimiterParams::default());
    let limiter = audio.add_effect(bus, Box::new(limiter)).expect("slot");
    let filter = Biquad::new(RATE as f32, FilterKind::Peaking, 1000.0, 1.0, 0.0);
    let filter = audio.add_effect(bus, Box::new(filter)).expect("slot");
    audio.set_effect_param(bus, limiter, Limiter::CEILING_DB, 800.0);
    audio.set_effect_param(bus, filter, Biquad::GAIN_DB, -2000.0);
    audio.set_effect_param(bus, filter, Biquad::FREQUENCY, f32::INFINITY);
    // Ids the effect does not have, and a slot with nothing in it.
    audio.set_effect_param(bus, filter, 77, 1.0);
    audio.set_effect_param(bus, 6, Biquad::GAIN_DB, 1.0);
    let params = audio.capture_snapshot().effect_params;
    let value = |slot: usize, param: u32| {
        params
            .iter()
            .find(|entry| entry.0 == bus && entry.1 == slot && entry.2 == param)
            .map(|entry| entry.3)
    };
    assert_eq!(value(limiter, Limiter::CEILING_DB), Some(0.0));
    assert_eq!(value(filter, Biquad::GAIN_DB), Some(-60.0));
    assert_eq!(
        value(filter, Biquad::FREQUENCY),
        Some(1000.0),
        "infinity ignored"
    );
    assert_eq!(value(filter, 77), None);
    assert_eq!(value(6, Biquad::GAIN_DB), None);

    // An effect that states no ranges gets what it is sent, but what the
    // game side remembers of it is bounded.
    let open = audio.add_effect(bus, Box::new(Open)).expect("slot");
    for param in 0..10_000 {
        audio.set_effect_param(bus, open, param, 1.0e30);
    }
    let remembered = audio
        .capture_snapshot()
        .effect_params
        .iter()
        .filter(|entry| entry.0 == bus && entry.1 == open)
        .count();
    assert!(remembered <= 256, "{remembered}");
    let _ = events(&mut audio);
    assert!(all_finite(&renderer.render_to_vec(4800)));
}

// ---- B2 ----------------------------------------------------------------

#[test]
fn a_bad_sample_or_a_wild_parameter_does_not_outlive_its_cause() {
    // The level of a clean 500 Hz tone two seconds after the cause was removed.
    let recovered = |cause: &dyn Fn(&mut AudioEngine, BusId, usize, usize)| {
        let (mut audio, mut renderer) = engine(EngineConfig::new(2, RATE));
        let bus = audio.create_bus("effects", BusId::MASTER).expect("bus");
        let filter = Biquad::new(RATE as f32, FilterKind::Peaking, 1000.0, 1.0, 0.0);
        let filter = audio.add_effect(bus, Box::new(filter)).expect("slot");
        let compressor = Compressor::new(RATE as f32, CompressorParams::default());
        let compressor = audio.add_effect(bus, Box::new(compressor)).expect("slot");
        let tone = audio.load_sound(sine(500.0, 0.05, 480_000)).expect("loads");
        audio
            .play(tone, &PlayParams::new().bus(bus).pan(-1.0))
            .expect("plays");
        let mut out = renderer.render_to_vec(4800);
        cause(&mut audio, bus, filter, compressor);
        out.extend(renderer.render_to_vec(24_000));
        audio.set_effect_param(bus, filter, Biquad::GAIN_DB, 0.0);
        audio.set_effect_param(bus, compressor, Compressor::MAKEUP_DB, 0.0);
        out.extend(renderer.render_to_vec(96_000));
        assert!(
            all_finite(&out),
            "every sample written is a number in range"
        );
        let last = left(&out[out.len() - 19_200..]);
        goertzel(&last, RATE as f32, 500.0)
    };
    let clean = recovered(&|_, _, _, _| {});
    assert!(clean > 0.04, "{clean}");

    // A 64-bit float file holding 1e300, and 32-bit samples of ±3e38 on
    // two voices at once.
    let wild_file = |values: &[f64]| {
        let data: Vec<u8> = values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        let mut bytes = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&3_u16.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&RATE.to_le_bytes());
        bytes.extend_from_slice(&(RATE * 8).to_le_bytes());
        bytes.extend_from_slice(&8_u16.to_le_bytes());
        bytes.extend_from_slice(&64_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&data);
        bytes
    };
    let huge = wild_file(&vec![1.0e300; 4800]);
    let after = recovered(&|audio, bus, _, _| {
        let bad = audio.load_wav(&huge).expect("decodes, held to range");
        assert!(
            audio
                .sound(bad)
                .expect("loaded")
                .samples
                .iter()
                .all(|s| s.abs() <= 8.0)
        );
        audio.play(bad, &PlayParams::new().bus(bus));
        audio.play(bad, &PlayParams::new().bus(bus));
    });
    assert!(
        (after / clean - 1.0).abs() < 0.05,
        "a huge float file: {after} vs {clean}"
    );

    let after = recovered(&|audio, bus, _, _| {
        let wild = encode_wild_f32();
        let bad = audio.load_wav(&wild).expect("decodes");
        audio.play(bad, &PlayParams::new().bus(bus));
        audio.play(bad, &PlayParams::new().bus(bus));
        // And samples handed over directly, not through a file.
        let direct = SoundData::new(1, RATE, vec![f32::NAN, f32::INFINITY, -3.0e38, 0.1]);
        let direct = audio.load_sound(direct).expect("loads, scrubbed");
        audio.play(direct, &PlayParams::new().bus(bus).looping(true));
    });
    assert!(after.is_finite());

    // Parameters far outside any range, for half a second, then put back.
    let after = recovered(&|audio, bus, filter, _| {
        audio.set_effect_param(bus, filter, Biquad::GAIN_DB, 2000.0);
    });
    assert!(
        (after / clean - 1.0).abs() < 0.05,
        "filter gain 2000 dB: {after} vs {clean}"
    );
    let after = recovered(&|audio, bus, _, compressor| {
        audio.set_effect_param(bus, compressor, Compressor::MAKEUP_DB, 800.0);
    });
    assert!(
        (after / clean - 1.0).abs() < 0.05,
        "make-up 800 dB: {after} vs {clean}"
    );
}

fn encode_wild_f32() -> Vec<u8> {
    let wild: Vec<f32> = (0..4800)
        .map(|n| if n % 2 == 0 { 3.0e38 } else { -3.0e38 })
        .collect();
    wave::encode_f32(&wild, 1, RATE)
}

// ---- M1 ----------------------------------------------------------------

#[test]
fn a_fade_in_starts_from_nothing_however_short_it_is() {
    for (seconds, frames) in [(0.002, 96.0), (0.010, 480.0), (0.050, 2400.0)] {
        for curve in [FadeCurve::Linear, FadeCurve::EqualPower, FadeCurve::SCurve] {
            let (mut audio, mut renderer) = plain();
            let sound = audio.load_sound(steady(1.0, 48_000)).expect("loads");
            let params = PlayParams::new()
                .pan(-1.0)
                .fade_in(seconds)
                .fade_curve(curve);
            audio.play(sound, &params).expect("plays");
            let out = left(&renderer.render_to_vec(4800));
            // The first sample of an N-frame fade is about 1/N of the
            // way up (the equal-power curve rises pi/2 times faster).
            assert!(
                out[0] < 2.0 / frames,
                "{seconds} s {curve:?}: first sample {}",
                out[0]
            );
            assert!(
                max_step(&out) < 2.0 / frames,
                "{seconds} s {curve:?}: {}",
                max_step(&out)
            );
            assert!((out[4799] - 1.0).abs() < 1.0e-3);
        }
    }
    // Scheduled mid-block, on a level source: still no step.
    let (mut audio, mut renderer) = plain();
    let sound = audio.load_sound(steady(0.8, 48_000)).expect("loads");
    let params = PlayParams::new()
        .pan(-1.0)
        .fade_in(0.005)
        .start(StartTime::AtFrame(300));
    audio.play(sound, &params).expect("plays");
    let out = left(&renderer.render_to_vec(2400));
    assert_eq!(peak(&out[..300]), 0.0);
    assert!(max_step(&out) < 0.8 * 2.0 / 240.0, "{}", max_step(&out));
    // A cross-fade takes the same path.
    let from = audio
        .play(sound, &PlayParams::new().pan(-1.0))
        .expect("plays");
    let _ = renderer.render_to_vec(2400);
    audio.crossfade(from, sound, &PlayParams::new().pan(-1.0), 0.02);
    let out = left(&renderer.render_to_vec(4800));
    assert!(max_step(&out) < 0.02, "{}", max_step(&out));
}

// ---- M2 is guarded where the state is visible: effects::tests and
// ---- generators::tests check that no state is left denormal.

// ---- M3 ----------------------------------------------------------------

#[test]
fn music_keeps_its_schedule_through_a_pause_and_a_change_of_pitch() {
    // A playlist of two two-second tracks, paused for a second in the
    // first. Each must still be heard for all of its two seconds.
    let mut config = EngineConfig::new(1, RATE);
    config.master_limiter = false;
    let (mut audio, mut renderer) = engine(config);
    let bus = audio.create_bus("music", BusId::MASTER).expect("bus");
    // Stereo, so that the mono device gets the level as written.
    let tone = |frequency: f32| sine(frequency, 0.25, 96_000).to_stereo();
    let one = audio.load_sound(tone(400.0)).expect("loads");
    let two = audio.load_sound(tone(1600.0)).expect("loads");
    let mut music = MusicPlayer::new(bus);
    let a = music.add_track(MusicTrack::from_sound(&audio, one).expect("known"));
    let b = music.add_track(MusicTrack::from_sound(&audio, two).expect("known"));
    music.play_playlist(&mut audio, &[a, b], false, 0.0);
    let mut out = Vec::new();
    let mut run =
        |audio: &mut AudioEngine, music: &mut MusicPlayer, frames: usize, out: &mut Vec<f32>| {
            for _ in 0..frames / 480 {
                audio.update();
                music.update(audio);
                out.extend(renderer.render_to_vec(480));
            }
        };
    run(&mut audio, &mut music, 24_000, &mut out);
    music.pause(&mut audio, 0.0);
    run(&mut audio, &mut music, 48_000, &mut out);
    music.resume(&mut audio, 0.0);
    run(&mut audio, &mut music, 216_000, &mut out);

    // How long each tone is present, in 10 ms windows.
    let heard = |frequency: f32| {
        out.chunks(480)
            .filter(|window| goertzel(window, RATE as f32, frequency) > 0.2)
            .count() as f32
            * 0.01
    };
    assert!(
        (heard(400.0) - 2.0).abs() < 0.05,
        "first track heard for {} s",
        heard(400.0)
    );
    assert!(
        (heard(1600.0) - 2.0).abs() < 0.05,
        "second track heard for {} s",
        heard(1600.0)
    );
    // The join is gapless: no frame between them is silent, none overlaps.
    let first_of_b = out
        .chunks(480)
        .position(|window| goertzel(window, RATE as f32, 1600.0) > 0.2)
        .expect("heard");
    let quiet = out[(first_of_b - 3) * 480..(first_of_b + 3) * 480]
        .chunks(96)
        .filter(|window| rms(window) < 0.1)
        .count();
    assert_eq!(quiet, 0, "a hole at the join");

    // A bar-line transition after a pause and at half speed still lands
    // on the outgoing track's own beat.
    let mut config = EngineConfig::new(1, RATE);
    config.master_limiter = false;
    let (mut audio, mut renderer) = engine(config);
    let bus = audio.create_bus("music", BusId::MASTER).expect("bus");
    let beat = 12_000_usize;
    let clicks = |level: f32| {
        let mut samples = vec![0.0_f32; beat * 4];
        for index in 0..4 {
            samples[index * beat] = level;
        }
        SoundData::new(1, RATE, samples).to_stereo()
    };
    let first = audio.load_sound(clicks(0.5)).expect("loads");
    let second = audio.load_sound(clicks(0.8)).expect("loads");
    let mut music = MusicPlayer::new(bus);
    let track = |audio: &AudioEngine, sound| {
        MusicTrack::from_sound(audio, sound)
            .expect("known")
            .looping(true)
            .with_tempo(240.0, 4, 0)
    };
    let a = music.add_track(track(&audio, first));
    let b = music.add_track(track(&audio, second));
    music.play(&mut audio, a, Transition::CUT);
    let mut out = Vec::new();
    let mut run =
        |audio: &mut AudioEngine, music: &mut MusicPlayer, frames: usize, out: &mut Vec<f32>| {
            for _ in 0..frames / 480 {
                audio.update();
                music.update(audio);
                out.extend(renderer.render_to_vec(480));
            }
        };
    run(&mut audio, &mut music, 14_400, &mut out);
    music.pause(&mut audio, 0.0);
    run(&mut audio, &mut music, 33_600, &mut out);
    music.resume(&mut audio, 0.0);
    run(&mut audio, &mut music, 4_800, &mut out);
    // 19 200 frames played, less the scheduling lead: a beat and a bit,
    // however long the pause was.
    let beats = music.beat_position(&audio).expect("tempo");
    assert!(
        beats > 1.0 && beats < 1.6,
        "the beat count follows the music: {beats}"
    );
    music.play(&mut audio, b, Transition::on_bar(0.0));
    run(&mut audio, &mut music, 96_000, &mut out);
    let at = |level: f32| {
        out.iter()
            .enumerate()
            .filter(|(_, sample)| (sample.abs() - level).abs() < level * 0.05)
            .map(|(index, _)| index)
            .collect::<Vec<_>>()
    };
    let (a_clicks, b_clicks) = (at(0.5), at(0.8));
    let last_a = *a_clicks.last().expect("the first track clicked");
    let first_b = *b_clicks.first().expect("the second track clicked");
    assert!(first_b > last_a);
    assert_eq!(
        (first_b - last_a) % beat,
        0,
        "off the beat by {}",
        (first_b - last_a) % beat
    );
    assert_eq!(
        a_clicks.len(),
        4,
        "one bar of the first track, pause or no pause: {a_clicks:?}"
    );

    // The clock the music keeps time by runs at the music's own pitch.
    let before = audio.bus_clock(bus);
    audio.set_bus_pitch(bus, 0.5, 0.0);
    run(&mut audio, &mut music, 48_000, &mut out);
    let moved = audio.bus_clock(bus) - before;
    assert!(
        (moved as i64 - 24_000).abs() < 400,
        "half speed for a second: {moved}"
    );
}

// ---- M4 ----------------------------------------------------------------

#[test]
fn a_stalled_callback_loses_no_command() {
    let (mut audio, mut renderer) = plain();
    let music = audio.create_bus("music", BusId::MASTER).expect("bus");
    let sound = audio.load_sound(sine(440.0, 0.5, 4800)).expect("loads");
    let voice = audio
        .play(sound, &PlayParams::new().looping(true))
        .expect("plays");
    let _ = renderer.render_to_vec(4800);
    // The callback stops running; the game does not.
    for step in 0..5000 {
        audio.set_pan(voice, (step % 200) as f32 / 100.0 - 1.0);
        audio.set_bus_volume(music, 0.5, 0.0);
    }
    audio.set_bus_mute(music, true);
    audio.stop(voice, 0.0);
    // The callback comes back.
    for _ in 0..100 {
        audio.update();
        let _ = renderer.render_to_vec(480);
    }
    audio.update();
    assert!(!audio.is_active(voice), "the stop was not lost");
    let out = renderer.render_to_vec(4800);
    assert_eq!(peak(&out), 0.0);
    // And the mirror agrees with what the audio thread was told.
    assert_eq!(audio.bus_volume(music), Some(0.5));
    let tone = audio
        .play(sound, &PlayParams::new().bus(music).looping(true))
        .expect("plays");
    let out = renderer.render_to_vec(4800);
    assert_eq!(peak(&out), 0.0, "the mute arrived");
    audio.stop(tone, 0.0);
}

// ---- M6 ----------------------------------------------------------------

#[test]
fn loading_a_sound_never_allocates_out_of_proportion_to_it() {
    let (mut audio, _renderer) = plain();
    // A file declaring 50 Hz is refused by the reader.
    let mut bytes = wave::encode_pcm16(&vec![0.1; 20_000], 1, 8_000);
    bytes[24..28].copy_from_slice(&50_u32.to_le_bytes());
    assert!(matches!(audio.load_wav(&bytes), Err(AudioError::Wave(_))));
    // Sound data at an absurd rate is refused by name.
    for rate in [1, 50, 999, 2_000_000] {
        let sound = SoundData::new(1, rate, vec![0.1; 20_000]);
        assert_eq!(
            audio.load_sound(sound).err(),
            Some(AudioError::UnsupportedRate)
        );
    }
    // A slow but legal rate is kept as it is rather than stretched 48x.
    let slow = audio
        .load_sound(SoundData::new(1, 1_000, vec![0.1; 20_000]))
        .expect("loads");
    assert_eq!(audio.sound(slow).expect("loaded").frames(), 20_000);
    // An ordinary rate is still converted.
    let usual = audio
        .load_sound(SoundData::new(1, 24_000, vec![0.1; 20_000]))
        .expect("loads");
    assert_eq!(audio.sound(usual).expect("loaded").frames(), 40_000);
}

// ---- M7 ----------------------------------------------------------------

#[test]
fn a_generated_one_shot_that_gets_no_real_voice_ends_on_time_unheard() {
    let mut config = EngineConfig::new(2, RATE);
    config.master_limiter = false;
    config.max_real_voices = 1;
    let (mut audio, mut renderer) = engine(config);
    let bed = audio.load_sound(sine(300.0, 0.25, 48_000)).expect("loads");
    audio
        .play(bed, &PlayParams::new().priority(200).pan(-1.0))
        .expect("plays");
    let tone = Tone::new(
        Waveform::Sine,
        3000.0,
        0.1,
        Adsr::new(0.002, 0.02, 0.7, 0.02),
        0.5,
    );
    let blip = audio
        .play_generator(Box::new(tone), &PlayParams::new().priority(10).pan(-1.0))
        .expect("plays");
    let out = left(&renderer.render_to_vec(14_400));
    assert!(
        events(&mut audio).contains(&AudioEvent::VoiceFinished {
            voice: blip,
            reason: FinishReason::Ended
        }),
        "the blip is over after its 0.12 s, heard or not"
    );
    let rest = left(&renderer.render_to_vec(57_600));
    assert!(goertzel(&out, RATE as f32, 3000.0) < 1.0e-3);
    assert!(
        goertzel(&rest, RATE as f32, 3000.0) < 1.0e-3,
        "and it does not turn up late"
    );
}

// ---- M8 ----------------------------------------------------------------

#[test]
fn a_snapshot_moves_effect_parameters_over_its_time_too() {
    let (mut audio, mut renderer) = plain();
    let bus = audio.create_bus("world", BusId::MASTER).expect("bus");
    let filter = Biquad::new(RATE as f32, FilterKind::LowPass, 18_000.0, 0.707, 0.0);
    let slot = audio.add_effect(bus, Box::new(filter)).expect("slot");
    // The effect's own starting values are known without being set.
    let open = audio.capture_snapshot();
    assert!(
        open.effect_params
            .contains(&(bus, slot, Biquad::FREQUENCY, 18_000.0))
    );
    let muffled =
        Snapshot::new()
            .bus_volume(bus, 0.25)
            .effect_param(bus, slot, Biquad::FREQUENCY, 500.0);
    let high = audio.load_sound(sine(6000.0, 0.5, 480_000)).expect("loads");
    audio
        .play(high, &PlayParams::new().bus(bus).pan(-1.0))
        .expect("plays");
    let before = goertzel(
        &left(&renderer.render_to_vec(9600))[4800..],
        RATE as f32,
        6000.0,
    );
    audio.apply_snapshot(&muffled, 2.0);
    let level = |renderer: &mut AudioRenderer| {
        goertzel(&left(&renderer.render_to_vec(4800)), RATE as f32, 6000.0)
    };
    // A tenth of the way in, the corner has moved a tenth of the way
    // (to 16 kHz): the tone is barely touched, not 40 dB down.
    let _ = renderer.render_to_vec(4800);
    let early = level(&mut renderer);
    assert!(early > before * 0.6, "after 0.2 s: {early} of {before}");
    // Half way (9 kHz) it is still mostly there, at about 5/8 the volume.
    let _ = renderer.render_to_vec(33_600);
    let middle = level(&mut renderer);
    assert!(
        middle > before * 0.3 && middle < before * 0.8,
        "after 1 s: {middle} of {before}"
    );
    // At the end the corner is at 500 Hz and the tone is gone.
    let _ = renderer.render_to_vec(57_600);
    let end = level(&mut renderer);
    assert!(end < before * 0.01, "after 2.3 s: {end} of {before}");
    // And back, over no time at all.
    audio.apply_snapshot(&open, 0.0);
    let _ = renderer.render_to_vec(9600);
    assert!((level(&mut renderer) / before - 1.0).abs() < 0.05);
}

// ---- m1 ----------------------------------------------------------------

#[test]
fn switching_an_effect_in_or_out_is_a_fade_not_a_step() {
    let (mut audio, mut renderer) = plain();
    let bus = audio.create_bus("effects", BusId::MASTER).expect("bus");
    let sound = audio.load_sound(steady(0.8, 480_000)).expect("loads");
    audio
        .play(sound, &PlayParams::new().bus(bus).pan(-1.0).fade_in(0.01))
        .expect("plays");
    let _ = renderer.render_to_vec(4800);
    // A high-pass turns the steady level into silence.
    let filter = Biquad::new(RATE as f32, FilterKind::HighPass, 200.0, 0.707, 0.0);
    let slot = audio.add_effect(bus, Box::new(filter)).expect("slot");
    let added = left(&renderer.render_to_vec(48_000));
    assert!(added[47_999].abs() < 1.0e-3);
    audio.set_effect_bypass(bus, slot, true);
    let bypassed = left(&renderer.render_to_vec(4800));
    assert!((bypassed[4799] - 0.8).abs() < 1.0e-3);
    audio.set_effect_bypass(bus, slot, false);
    let restored = left(&renderer.render_to_vec(4800));
    audio.remove_effect(bus, slot);
    let removed = left(&renderer.render_to_vec(4800));
    assert!((removed[4799] - 0.8).abs() < 1.0e-3);
    // A fade across one block moves 0.8 / 128 a frame; a filter coming
    // in on a level signal may add its own slope, but never the step.
    for (name, out) in [
        ("added", &added),
        ("bypassed", &bypassed),
        ("restored", &restored),
        ("removed", &removed),
    ] {
        assert!(max_step(out) < 0.05, "{name}: {}", max_step(out));
    }
}

// ---- m3 ----------------------------------------------------------------

#[test]
fn a_stop_before_a_start_wins_and_a_paused_start_keeps_its_fade_in() {
    let (mut audio, mut renderer) = plain();
    let sound = audio.load_sound(sine(440.0, 0.5, 96_000)).expect("loads");
    let voice = audio
        .play(sound, &PlayParams::new().start(StartTime::AtFrame(24_000)))
        .expect("plays");
    audio.stop_at(voice, 12_000, 0.0);
    let out = renderer.render_to_vec(36_000);
    assert_eq!(peak(&out), 0.0, "stopped before it was due to start");
    assert!(events(&mut audio).contains(&AudioEvent::VoiceFinished {
        voice,
        reason: FinishReason::Stopped
    }));

    let level = audio.load_sound(steady(1.0, 96_000)).expect("loads");
    let params = PlayParams::new().pan(-1.0).paused(true).fade_in(1.0);
    let voice = audio.play(level, &params).expect("plays");
    let _ = renderer.render_to_vec(4800);
    audio.resume(voice, 0.0);
    let out = left(&renderer.render_to_vec(48_000));
    // Five milliseconds in, a one-second fade is half a percent up.
    assert!(out[240 + 128] < 0.02, "{}", out[240 + 128]);
    assert!((out[24_000] - 0.5).abs() < 0.02, "{}", out[24_000]);
}

// ---- m4 ----------------------------------------------------------------

#[test]
fn a_voice_back_from_virtual_is_where_it_would_have_been() {
    let mut config = EngineConfig::new(2, RATE);
    config.master_limiter = false;
    config.max_real_voices = 1;
    let (mut audio, mut renderer) = engine(config);
    let ramp: Vec<f32> = (0..96_000).map(|n| n as f32 / 96_000.0).collect();
    let ramp = audio
        .load_sound(SoundData::new(1, RATE, ramp))
        .expect("loads");
    let silence = audio.load_sound(steady(0.0, 24_000)).expect("loads");
    let params = PlayParams::new().pan(-1.0).priority(10);
    audio.play(ramp, &params).expect("plays");
    let _ = renderer.render_to_vec(12_800);
    // Displaced for half a second by something more important.
    audio.play(silence, &params.priority(200)).expect("plays");
    let _ = renderer.render_to_vec(25_600);
    let out = left(&renderer.render_to_vec(12_800));
    // Frame n of the ramp holds n / 96000: the last sample of this
    // render is frame 51 199 of an undisturbed playback.
    let frame = out[12_799] * 96_000.0;
    assert!((frame - 51_199.0).abs() < 2.0, "{frame}");
}

// ---- m5 ----------------------------------------------------------------

#[test]
fn with_every_handle_taken_the_quietest_voice_is_the_one_stolen() {
    let mut config = EngineConfig::new(2, RATE);
    config.master_limiter = false;
    config.max_voices = 8;
    let (mut audio, mut renderer) = engine(config);
    let sound = audio.load_sound(sine(440.0, 0.5, 480_000)).expect("loads");
    let ambience = audio
        .play(sound, &PlayParams::new().looping(true))
        .expect("plays");
    let quiet: Vec<_> = (0..7)
        .map(|_| {
            audio
                .play(sound, &PlayParams::new().volume(db_to_gain(-40.0)))
                .expect("plays")
        })
        .collect();
    let _ = renderer.render_to_vec(4800);
    audio.update();
    let newcomer = audio
        .play(sound, &PlayParams::new())
        .expect("steals a handle");
    assert!(
        audio.is_active(ambience),
        "the full-level loop is not the victim"
    );
    assert!(audio.is_active(newcomer));
    assert_eq!(
        quiet
            .iter()
            .filter(|voice| !audio.is_active(**voice))
            .count(),
        1
    );
}

// ---- m6 ----------------------------------------------------------------

#[test]
fn loops_report_themselves_once_a_block_and_streams_report_theirs_at_all() {
    let (mut audio, mut renderer) = plain();
    let tiny = audio
        .load_sound(SoundData::new(1, RATE, vec![0.01; 16]))
        .expect("loads");
    for _ in 0..16 {
        audio
            .play(tiny, &PlayParams::new().looping(true))
            .expect("plays");
    }
    let mut looped = 0;
    for _ in 0..100 {
        let _ = renderer.render_to_vec(480);
        looped += events(&mut audio)
            .iter()
            .filter(|event| matches!(event, AudioEvent::Looped { .. }))
            .count();
    }
    // Sixteen voices, 375 blocks: at most one notice per voice per block.
    assert!(looped <= 16 * 376, "{looped}");
    assert!(looped >= 16 * 300, "{looped}");
    audio.stop_all(0.0);
    let _ = renderer.render_to_vec(4800);
    let _ = events(&mut audio);

    // A one-second stream, looping, for three and a half seconds.
    let data = Arc::new(sine(441.0, 0.2, 48_000));
    let voice = audio
        .play_stream(
            Box::new(MemoryDecoder::new(data)),
            &PlayParams::new().looping(true),
        )
        .expect("plays");
    let mut looped = 0;
    for _ in 0..350 {
        looped += events(&mut audio)
            .iter()
            .filter(|event| **event == AudioEvent::Looped { voice })
            .count();
        let _ = renderer.render_to_vec(480);
    }
    assert_eq!(looped, 3);
    let position = audio.position(voice).expect("playing");
    assert!(
        position < 48_000,
        "a source frame, not a running total: {position}"
    );
    assert!((position as i64 - 24_000).abs() < 1_000, "{position}");
}

// ---- m7 ----------------------------------------------------------------

#[test]
fn seeking_a_stream_leaves_no_hole() {
    let (mut audio, mut renderer) = plain();
    let data = Arc::new(sine(441.0, 0.5, 480_000));
    let voice = audio
        .play_stream(
            Box::new(MemoryDecoder::new(data)),
            &PlayParams::new().pan(-1.0),
        )
        .expect("plays");
    let mut run = |audio: &mut AudioEngine, frames: usize| {
        let mut out = Vec::new();
        let mut underruns = 0;
        for _ in 0..frames / 480 {
            underruns += events(audio)
                .iter()
                .filter(|event| matches!(event, AudioEvent::StreamUnderrun { .. }))
                .count();
            out.extend(left(&renderer.render_to_vec(480)));
        }
        (out, underruns)
    };
    // Long enough for the ring to be as full as it gets.
    let _ = run(&mut audio, 192_000);
    audio.seek(voice, 100_000);
    let (out, underruns) = run(&mut audio, 9_600);
    assert_eq!(underruns, 0, "the audio after the seek was already waiting");
    // After the dip of the seek itself the tone is back and stays.
    for window in out[1_024..].chunks(480) {
        assert!(rms(window) > 0.3, "a hole after the seek: {}", rms(window));
    }
}

// ---- m8 ----------------------------------------------------------------

#[test]
fn the_pitch_range_is_the_one_documented_and_the_same_for_a_voice_unheard() {
    let position_after = |pitch: f32, real_voices: usize| {
        let mut config = EngineConfig::new(2, RATE);
        config.max_real_voices = real_voices;
        let (mut audio, mut renderer) = engine(config);
        let sound = audio.load_sound(steady(0.0, 960_000)).expect("loads");
        // With one real voice, a louder voice keeps this one virtual.
        let mask = audio.load_sound(steady(0.5, 960_000)).expect("loads");
        audio
            .play(mask, &PlayParams::new().priority(255))
            .expect("plays");
        let voice = audio
            .play(sound, &PlayParams::new().pitch(pitch).priority(1))
            .expect("plays");
        renderer.advance(48_000);
        audio.update();
        audio.position(voice).expect("playing") as f32
    };
    // Zero, negative and tiny pitches all play at the floor of 1/64; a
    // pitch of 16 plays at the ceiling of 8.
    for (pitch, expected) in [
        (0.0, 750.0),
        (-1.0, 750.0),
        (0.01, 750.0),
        (16.0, 384_000.0),
    ] {
        let real = position_after(pitch, 4);
        let unheard = position_after(pitch, 1);
        assert!(
            (real - expected).abs() < expected * 0.01 + 1100.0,
            "pitch {pitch}: {real}"
        );
        assert!(
            (unheard - expected).abs() < expected * 0.01 + 200.0,
            "pitch {pitch}, virtual: {unheard}"
        );
    }
    assert_eq!(renew_audio::MIN_PITCH, 1.0 / 64.0);
    assert_eq!(renew_audio::MAX_PITCH, 8.0);
}

// ---- m10, m11, m12 ------------------------------------------------------

#[test]
fn absurd_shapes_are_refused_or_answered_never_indexed() {
    let (mut audio, mut renderer) = plain();
    // A decoder that claims a million hertz, or no channels.
    for (channels, rate) in [(2, 1_000_000), (2, 0), (0, 48_000), (3, 48_000), (1, 500)] {
        let decoder = FnDecoder::new(channels, rate, None, |_: &mut [f32]| 0, |_: u64| true);
        assert!(
            audio
                .play_stream(Box::new(decoder), &PlayParams::new())
                .is_none()
        );
    }
    // A container whose list shrinks under its shuffle bag.
    let sounds: Vec<_> = (0..6)
        .map(|_| audio.load_sound(steady(0.1, 480)).expect("loads"))
        .collect();
    let mut container = SoundContainer::new(sounds, ContainerMode::Shuffle);
    audio
        .play_container(&mut container, &PlayParams::new())
        .expect("plays");
    container.sounds.truncate(2);
    for _ in 0..12 {
        audio
            .play_container(&mut container, &PlayParams::new())
            .expect("plays");
    }
    container.sounds.clear();
    assert!(
        audio
            .play_container(&mut container, &PlayParams::new())
            .is_none()
    );
    // A configuration whose public fields were zeroed after `new`.
    let mut config = EngineConfig::new(2, RATE);
    config.sample_rate = 0;
    config.channels = 0;
    config.max_voices = 0;
    let (mut zeroed, mut zeroed_renderer) = engine(config);
    assert!(zeroed.config().sample_rate >= 1_000 && zeroed.config().channels >= 1);
    let sound = zeroed.load_sound(sine(100.0, 0.5, 4800)).expect("loads");
    zeroed.play(sound, &PlayParams::new()).expect("plays");
    assert!(all_finite(&zeroed_renderer.render_to_vec(2400)));
    assert!(all_finite(&renderer.render_to_vec(2400)));
}

// ---- m13 ---------------------------------------------------------------

#[test]
fn meters_hold_their_peak_and_a_dense_bus_graph_is_walked_once() {
    let (mut audio, mut renderer) = plain();
    let bus = audio.create_bus("effects", BusId::MASTER).expect("bus");
    let mut click = vec![0.0_f32; 4800];
    click[10] = 0.9;
    let click = audio
        .load_sound(SoundData::new(1, RATE, click))
        .expect("loads");
    audio
        .play(click, &PlayParams::new().bus(bus).pan(-1.0))
        .expect("plays");
    // Half a second later — sixty frames of a game — the peak is still there.
    let _ = renderer.render_to_vec(24_000);
    let meter = audio.meter(bus);
    assert!((meter.peak[0] - 0.9).abs() < 1.0e-3, "{:?}", meter.peak);
    // Reading took it: the next reading is of what came after.
    let _ = renderer.render_to_vec(4800);
    assert_eq!(audio.meter(bus).peak[0], 0.0);

    // Every bus sending to four others: a walk that revisited buses
    // would not finish in the life of the test.
    let mut buses = vec![bus];
    for index in 0..28 {
        buses.push(
            audio
                .create_bus(&format!("bus{index}"), BusId::MASTER)
                .expect("bus"),
        );
    }
    for from in 0..buses.len() {
        for to in from + 1..(from + 5).min(buses.len()) {
            audio
                .set_bus_send(buses[from], buses[to], 0.1)
                .expect("forward send");
        }
    }
    assert!(
        audio.set_bus_send(buses[20], buses[0], 0.1).is_err(),
        "a cycle is still refused"
    );
    audio.set_bus_solo(buses[14], true);
    audio.set_bus_solo(buses[14], false);
    assert!(all_finite(&renderer.render_to_vec(2400)));
}

#[test]
fn the_offset_that_hides_a_cut_lasts_as_long_at_any_rate() {
    for rate in [48_000_u32, 192_000] {
        let mut config = EngineConfig::new(2, rate);
        config.master_limiter = false;
        let (mut audio, mut renderer) = engine(config);
        let sound = audio
            .load_sound(SoundData::new(1, rate, vec![0.8; rate as usize]))
            .expect("loads");
        audio
            .play(sound, &PlayParams::new().pan(-1.0))
            .expect("plays");
        let _ = renderer.render_to_vec(1280);
        audio.unload_sound(sound);
        let out = left(&renderer.render_to_vec(rate as usize / 100));
        // Half a millisecond after the cut the offset is about half gone
        // (it decays over 0.68 ms), not long gone.
        let at = out[rate as usize / 2000];
        assert!(at > 0.25 && at < 0.55, "{rate} Hz: {at}");
    }
}

#[test]
fn a_centre_panned_voice_is_still_at_the_level_the_pan_law_gives() {
    // The firewall and the scrubbing are transparent to ordinary signal.
    let (mut audio, mut renderer) = engine(EngineConfig::new(2, RATE));
    let sound = audio.load_sound(sine(1000.0, 0.5, 48_000)).expect("loads");
    audio.play(sound, &PlayParams::new()).expect("plays");
    let out = left(&renderer.render_to_vec(24_000));
    let level = goertzel(&out[4800..], RATE as f32, 1000.0);
    assert!((level - 0.5 * FRAC_1_SQRT_2).abs() < 1.0e-3, "{level}");
    let _ = MusicSync::Immediate;
}
