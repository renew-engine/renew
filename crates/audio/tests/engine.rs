//! The engine judged by numbers.
//!
//! Nothing here is listened to. Every claim the engine makes about what
//! is heard — levels after gain and fades, the pan law, distance
//! attenuation, Doppler pitch, filter response, the limiter's ceiling,
//! loops without clicks, sample-accurate starts — is rendered offline and
//! measured.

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

use std::f32::consts::{FRAC_1_SQRT_2, TAU};
use std::sync::Arc;

use renew_audio::analysis::{channel, db_to_gain, goertzel, max_step, peak, rms, zero_crossings};
use renew_audio::effects::{Biquad, BiquadCoeffs, Capture, FilterKind};
use renew_audio::generators::Tone;
use renew_audio::synth::{Adsr, Waveform};
use renew_audio::{
    AudioEngine, AudioEvent, AudioRenderer, BusId, ContainerMode, Ducking, Emitter, EngineConfig,
    FinishReason, Listener, Marker, MemoryDecoder, PlayParams, Rolloff, Snapshot, SoundContainer,
    SoundData, SpatialMode, StartTime, WavDecoder, engine, wave,
};

const RATE: u32 = 48_000;

/// An engine with the master limiter off, so levels are exact.
fn plain() -> (AudioEngine, AudioRenderer) {
    let mut config = EngineConfig::new(2, RATE);
    config.master_limiter = false;
    engine(config)
}

fn sine_at(rate: u32, frequency: f32, amplitude: f32, frames: usize) -> SoundData {
    let samples = (0..frames)
        .map(|n| amplitude * (TAU * frequency * n as f32 / rate as f32).sin())
        .collect();
    SoundData::new(1, rate, samples)
}

fn sine(frequency: f32, amplitude: f32, frames: usize) -> SoundData {
    sine_at(RATE, frequency, amplitude, frames)
}

fn left(out: &[f32]) -> Vec<f32> {
    channel(out, 2, 0)
}

fn right(out: &[f32]) -> Vec<f32> {
    channel(out, 2, 1)
}

fn events(audio: &mut AudioEngine) -> Vec<AudioEvent> {
    audio.update();
    std::iter::from_fn(|| audio.poll_event()).collect()
}

#[test]
fn gain_reaches_the_output_at_the_level_the_pan_law_gives() {
    let (mut audio, mut renderer) = plain();
    let sound = audio.load_sound(sine(1000.0, 0.5, 48_000)).expect("loads");
    audio
        .play(sound, &PlayParams::new().volume(0.5))
        .expect("plays");
    let out = renderer.render_to_vec(24_000);
    // A mono source at the centre is −3 dB a side.
    let expected = 0.5 * 0.5 * FRAC_1_SQRT_2;
    let l = left(&out);
    assert!((peak(&l) - expected).abs() < 1e-3, "{}", peak(&l));
    assert!((rms(&l) - expected * FRAC_1_SQRT_2).abs() < 1e-3);
    assert!((goertzel(&l, RATE as f32, 1000.0) - expected).abs() < 1e-3);
    assert_eq!(l, right(&out));
}

#[test]
fn the_pan_law_is_equal_power_and_stereo_sources_balance() {
    let level = |pan: f32| {
        let (mut audio, mut renderer) = plain();
        let sound = audio.load_sound(sine(1000.0, 0.8, 9600)).expect("loads");
        audio
            .play(sound, &PlayParams::new().pan(pan))
            .expect("plays");
        let out = renderer.render_to_vec(4800);
        (peak(&left(&out)), peak(&right(&out)))
    };
    let (l, r) = level(-1.0);
    assert!((l - 0.8).abs() < 1e-3 && r < 1e-6, "{l} {r}");
    let (l, r) = level(1.0);
    assert!(l < 1e-6 && (r - 0.8).abs() < 1e-3, "{l} {r}");
    for pan in [-0.6, -0.2, 0.0, 0.35, 0.9] {
        let (l, r) = level(pan);
        assert!(
            ((l * l + r * r).sqrt() - 0.8).abs() < 2e-3,
            "pan {pan}: {l} {r}"
        );
    }

    // A stereo source at the centre passes both channels whole; panning
    // left turns the right side down and leaves the left alone.
    let (mut audio, mut renderer) = plain();
    let stereo = sine(1000.0, 0.5, 9600).to_stereo();
    let sound = audio.load_sound(stereo).expect("loads");
    let voice = audio.play(sound, &PlayParams::new()).expect("plays");
    let out = renderer.render_to_vec(4800);
    assert!((peak(&left(&out)) - 0.5).abs() < 1e-3 && (peak(&right(&out)) - 0.5).abs() < 1e-3);
    audio.set_pan(voice, -1.0);
    let out = renderer.render_to_vec(4800);
    let tail = &out[4800..];
    assert!(
        (peak(&left(tail)) - 0.5).abs() < 1e-3 && peak(&right(tail)) < 1e-4,
        "{} {}",
        peak(&left(tail)),
        peak(&right(tail))
    );
}

#[test]
fn fades_move_the_level_along_their_curve_and_a_stop_ends_the_voice() {
    let (mut audio, mut renderer) = plain();
    let sound = audio.load_sound(sine(1000.0, 1.0, 480_000)).expect("loads");
    let voice = audio
        .play(sound, &PlayParams::new().pan(-1.0).fade_in(0.5))
        .expect("plays");
    let out = left(&renderer.render_to_vec(36_000));
    // Linear fade: a quarter of the way in, a quarter of the level.
    let quarter = rms(&out[5760..6240]) / FRAC_1_SQRT_2;
    let half = rms(&out[11_760..12_240]) / FRAC_1_SQRT_2;
    let full = rms(&out[30_000..]) / FRAC_1_SQRT_2;
    assert!((quarter - 0.25).abs() < 0.01, "{quarter}");
    assert!((half - 0.5).abs() < 0.01, "{half}");
    assert!((full - 1.0).abs() < 0.005, "{full}");
    // No step anywhere is bigger than the sine's own slope allows.
    assert!(max_step(&out) < TAU * 1000.0 / RATE as f32 * 1.02);

    audio.stop(voice, 0.25);
    let out = left(&renderer.render_to_vec(24_000));
    let midway = rms(&out[5760..6240]) / FRAC_1_SQRT_2;
    assert!((midway - 0.5).abs() < 0.02, "{midway}");
    assert_eq!(peak(&out[12_200..]), 0.0);
    assert!(max_step(&out) < TAU * 1000.0 / RATE as f32 * 1.02);
    assert!(events(&mut audio).contains(&AudioEvent::VoiceFinished {
        voice,
        reason: FinishReason::Stopped
    }));
    assert!(!audio.is_active(voice));
}

#[test]
fn pause_holds_the_position_and_seek_moves_it() {
    let (mut audio, mut renderer) = plain();
    // A ramp, so the sample value says where playback is.
    let ramp: Vec<f32> = (0..96_000).map(|n| n as f32 / 96_000.0).collect();
    let sound = audio
        .load_sound(SoundData::new(1, RATE, ramp))
        .expect("loads");
    let voice = audio
        .play(sound, &PlayParams::new().pan(-1.0))
        .expect("plays");
    let _ = renderer.render_to_vec(4800);
    audio.pause(voice, 0.0);
    let out = left(&renderer.render_to_vec(9600));
    assert!(peak(&out[1000..]) == 0.0, "a paused voice is silent");
    audio.update();
    let held = audio.position(voice).expect("still active");
    audio.resume(voice, 0.0);
    let out = left(&renderer.render_to_vec(4800));
    // Playback continues from where it stopped, not from where time went.
    let resumed = out[4799] * 96_000.0;
    assert!(
        (resumed - (held as f32 + 4800.0)).abs() < 600.0,
        "{resumed} vs {held}"
    );

    audio.seek(voice, 80_000);
    let out = left(&renderer.render_to_vec(2400));
    let after = out[2399] * 96_000.0;
    assert!((after - 82_300.0).abs() < 300.0, "{after}");
    assert!(max_step(&out) < 0.02, "a seek dips rather than clicks");
}

#[test]
fn a_delayed_start_lands_on_the_exact_frame() {
    let (mut audio, mut renderer) = plain();
    let mut click = vec![0.0_f32; 64];
    click[0] = 1.0;
    let sound = audio
        .load_sound(SoundData::new(1, RATE, click))
        .expect("loads");
    let params = PlayParams::new().pan(-1.0);
    audio
        .play(sound, &params.start(StartTime::AfterFrames(1000)))
        .expect("plays");
    audio
        .play(sound, &params.start(StartTime::AtFrame(5003)))
        .expect("plays");
    let out = left(&renderer.render_to_vec(8000));
    let hits: Vec<usize> = out
        .iter()
        .enumerate()
        .filter(|(_, s)| **s != 0.0)
        .map(|(n, _)| n)
        .collect();
    assert_eq!(hits, [1000, 5003]);
}

#[test]
fn a_loop_is_continuous_at_natural_and_shifted_pitch() {
    for pitch in [1.0_f32, 1.37, 0.61] {
        let (mut audio, mut renderer) = plain();
        // Ten whole periods: the loop point joins the wave to itself.
        let sound = audio.load_sound(sine(1000.0, 0.5, 480)).expect("loads");
        audio
            .play(
                sound,
                &PlayParams::new().pan(-1.0).pitch(pitch).looping(true),
            )
            .expect("plays");
        let out = left(&renderer.render_to_vec(48_000));
        let frequency = 1000.0 * pitch;
        let slope = TAU * frequency / RATE as f32 * 0.5;
        assert!(
            max_step(&out[64..]) < slope * 1.05 + 1e-3,
            "pitch {pitch}: {}",
            max_step(&out[64..])
        );
        let level = goertzel(&out[4800..], RATE as f32, frequency);
        assert!((level - 0.5).abs() < 0.01, "pitch {pitch}: level {level}");
        let crossings = zero_crossings(&out) as f32;
        assert!(
            (crossings - frequency).abs() < 3.0,
            "pitch {pitch}: {crossings}"
        );
    }

    // An intro plays once, then the loop region repeats.
    let (mut audio, mut renderer) = plain();
    let mut samples = vec![0.25_f32; 480];
    samples.extend(sine(1000.0, 0.5, 480).samples);
    let sound = audio
        .load_sound(SoundData::new(1, RATE, samples))
        .expect("loads");
    let voice = audio
        .play(sound, &PlayParams::new().pan(-1.0).loop_region(480, 960))
        .expect("plays");
    let out = left(&renderer.render_to_vec(9600));
    assert!(out[..480].iter().all(|s| (*s - 0.25).abs() < 1e-6));
    assert!((goertzel(&out[480..], RATE as f32, 1000.0) - 0.5).abs() < 0.01);
    assert!(out[480..].iter().all(|s| s.abs() <= 0.5001));
    let looped = events(&mut audio)
        .iter()
        .filter(|event| **event == AudioEvent::Looped { voice })
        .count();
    assert!((18..=20).contains(&looped), "{looped}");
}

#[test]
fn distance_cones_and_occlusion_attenuate_as_configured() {
    let level = |emitter: Emitter| {
        let (mut audio, mut renderer) = plain();
        let sound = audio.load_sound(sine(500.0, 1.0, 9600)).expect("loads");
        audio.set_listener(&Listener::default());
        audio
            .play(sound, &PlayParams::new().emitter(emitter))
            .expect("plays");
        let out = renderer.render_to_vec(9600);
        let (l, r) = (
            goertzel(&left(&out), RATE as f32, 500.0),
            goertzel(&right(&out), RATE as f32, 500.0),
        );
        (l * l + r * r).sqrt()
    };
    let mut emitter = Emitter::at([0.0, 0.0, 10.0]);
    emitter.doppler = 0.0;
    assert!((level(emitter) - 0.1).abs() < 0.002, "inverse at 10 m");
    emitter.position = [0.0, 0.0, 2.0];
    assert!((level(emitter) - 0.5).abs() < 0.005, "inverse at 2 m");
    emitter.position = [0.0, 0.0, 0.5];
    assert!(
        (level(emitter) - 1.0).abs() < 0.005,
        "inside the minimum distance"
    );
    emitter.rolloff = Rolloff::Linear;
    emitter.max_distance = 21.0;
    emitter.position = [0.0, 0.0, 11.0];
    assert!((level(emitter) - 0.5).abs() < 0.005, "linear half way");
    emitter.rolloff = Rolloff::Logarithmic { factor: 1.5 };
    emitter.position = [0.0, 0.0, 4.0];
    assert!((level(emitter) - 0.125).abs() < 0.003, "4^-1.5");
    // Off to the side the level is the same; only the balance moves.
    emitter.rolloff = Rolloff::Inverse { factor: 1.0 };
    emitter.position = [-10.0, 0.0, 0.0];
    assert!((level(emitter) - 0.1).abs() < 0.002, "to the right");

    // Occlusion dulls as well as quietens: the same emitter, a high tone.
    let high = |occlusion: f32| {
        let (mut audio, mut renderer) = plain();
        let sound = audio.load_sound(sine(6000.0, 1.0, 9600)).expect("loads");
        let mut emitter = Emitter::at([0.0, 0.0, 1.0]);
        emitter.occlusion = occlusion;
        audio
            .play(sound, &PlayParams::new().emitter(emitter))
            .expect("plays");
        goertzel(
            &left(&renderer.render_to_vec(9600))[2400..],
            RATE as f32,
            6000.0,
        )
    };
    assert!(
        high(1.0) < high(0.0) * 0.01,
        "{} vs {}",
        high(1.0),
        high(0.0)
    );
}

#[test]
fn a_source_to_the_right_is_louder_on_the_right_and_late_on_the_left() {
    // Loudspeakers: level only.
    let (mut audio, mut renderer) = plain();
    let sound = audio.load_sound(sine(500.0, 1.0, 9600)).expect("loads");
    let mut emitter = Emitter::at([-4.0, 0.0, 4.0]);
    emitter.rolloff = Rolloff::None;
    audio
        .play(sound, &PlayParams::new().emitter(emitter))
        .expect("plays");
    let out = renderer.render_to_vec(4800);
    let (l, r) = (peak(&left(&out)), peak(&right(&out)));
    // 45 degrees right: sin(45°) = 0.707 of the way across.
    let angle = (FRAC_1_SQRT_2 + 1.0) * std::f32::consts::FRAC_PI_4;
    assert!(
        (l - angle.cos()).abs() < 2e-3 && (r - angle.sin()).abs() < 2e-3,
        "{l} {r}"
    );

    // Headphones: a click reaches the far ear later, quieter and duller.
    let mut config = EngineConfig::new(2, RATE);
    config.master_limiter = false;
    config.spatial_mode = SpatialMode::Headphones;
    let (mut audio, mut renderer) = engine(config);
    let mut click = vec![0.0_f32; 256];
    click[0] = 1.0;
    let sound = audio
        .load_sound(SoundData::new(1, RATE, click))
        .expect("loads");
    let mut emitter = Emitter::at([-5.0, 0.0, 0.0]);
    emitter.rolloff = Rolloff::None;
    audio
        .play(sound, &PlayParams::new().emitter(emitter))
        .expect("plays");
    let out = renderer.render_to_vec(512);
    let (l, r) = (left(&out), right(&out));
    let first = |side: &[f32]| side.iter().position(|s| s.abs() > 1e-4).expect("heard");
    assert_eq!(first(&r), 0);
    // (0.0875 / 343) * (pi/2 + 1) seconds is 31.5 frames.
    assert!((30..=32).contains(&first(&l)), "{}", first(&l));
    assert!(peak(&l) < peak(&r) * 0.5, "{} vs {}", peak(&l), peak(&r));
}

#[test]
fn doppler_shifts_the_pitch_by_the_closing_speed() {
    let crossings = |velocity_z: f32| {
        let (mut audio, mut renderer) = plain();
        let sound = audio.load_sound(sine(1000.0, 0.5, 4800)).expect("loads");
        let mut emitter = Emitter::at([0.0, 0.0, 500.0]);
        emitter.velocity = [0.0, 0.0, velocity_z];
        emitter.rolloff = Rolloff::None;
        audio
            .play(sound, &PlayParams::new().looping(true).emitter(emitter))
            .expect("plays");
        zero_crossings(&left(&renderer.render_to_vec(48_000)))
    };
    // Approaching at a tenth of the speed of sound: 1000 * 343 / (343 - 34.3).
    let towards = crossings(-34.3) as f32;
    assert!((towards - 1111.1).abs() < 3.0, "{towards}");
    let away = crossings(34.3) as f32;
    assert!((away - 909.1).abs() < 3.0, "{away}");
    assert!((crossings(0.0) as f32 - 1000.0).abs() < 2.0);
}

#[test]
fn a_bus_filter_has_the_response_it_was_designed_with() {
    for probe in [100.0_f32, 1000.0, 4000.0, 8000.0] {
        let (mut audio, mut renderer) = plain();
        let bus = audio.create_bus("effects", BusId::MASTER).expect("bus");
        let filter = Biquad::new(RATE as f32, FilterKind::LowPass, 1000.0, 0.707, 0.0);
        audio.add_effect(bus, Box::new(filter)).expect("slot");
        let sound = audio.load_sound(sine(probe, 0.5, 48_000)).expect("loads");
        audio
            .play(sound, &PlayParams::new().bus(bus).pan(-1.0))
            .expect("plays");
        let out = left(&renderer.render_to_vec(24_000));
        let measured = goertzel(&out[12_000..], RATE as f32, probe) / 0.5;
        let designed = BiquadCoeffs::design(FilterKind::LowPass, RATE as f32, 1000.0, 0.707, 0.0)
            .response(RATE as f32, probe);
        assert!(
            (measured - designed).abs() < 0.01,
            "{probe} Hz: {measured} vs {designed}"
        );
    }
}

#[test]
fn the_master_limiter_holds_its_ceiling() {
    let (mut audio, mut renderer) = engine(EngineConfig::new(2, RATE));
    let sound = audio.load_sound(sine(220.0, 1.0, 96_000)).expect("loads");
    for _ in 0..12 {
        audio.play(sound, &PlayParams::new()).expect("plays");
    }
    let out = renderer.render_to_vec(48_000);
    let ceiling = db_to_gain(-0.3);
    assert!(peak(&out) <= ceiling + 1e-6, "{}", peak(&out));
    assert!(peak(&out[24_000..]) > ceiling * 0.95);
    // Limited, not clipped: the crest of the wave is still round.
    let l = left(&out[48_000..]);
    let flat = l
        .windows(3)
        .filter(|w| w[0] == w[1] && w[1] == w[2] && w[0].abs() > 0.9)
        .count();
    assert!(flat < 20, "{flat} flat-topped samples");
}

#[test]
fn bus_volume_mute_solo_meters_and_snapshots() {
    let (mut audio, mut renderer) = plain();
    let music = audio.create_bus("music", BusId::MASTER).expect("bus");
    let effects = audio.create_bus("effects", BusId::MASTER).expect("bus");
    assert_eq!(audio.bus("music"), Some(music));
    assert_eq!(audio.bus_count(), 3);
    assert_eq!(audio.bus_info(effects), Some(("effects", BusId::MASTER)));
    assert_eq!(audio.bus_at(1), Some(music));
    assert_eq!(audio.bus_at(3), None);
    let low = audio.load_sound(sine(500.0, 0.5, 480_000)).expect("loads");
    let high = audio.load_sound(sine(2000.0, 0.5, 480_000)).expect("loads");
    audio
        .play(low, &PlayParams::new().bus(music).pan(-1.0))
        .expect("plays");
    audio
        .play(high, &PlayParams::new().bus(effects).pan(-1.0))
        .expect("plays");
    let levels = |renderer: &mut AudioRenderer| {
        let _ = renderer.render_to_vec(9600);
        let out = left(&renderer.render_to_vec(9600));
        (
            goertzel(&out, RATE as f32, 500.0),
            goertzel(&out, RATE as f32, 2000.0),
        )
    };
    let (m, e) = levels(&mut renderer);
    assert!((m - 0.5).abs() < 0.005 && (e - 0.5).abs() < 0.005);
    let meter = audio.meter(music);
    assert!(
        (meter.peak[0] - 0.5).abs() < 0.01 && (meter.rms[0] - 0.5 * FRAC_1_SQRT_2).abs() < 0.02
    );
    assert!(meter.peak[1] < 1e-6);

    audio.set_bus_volume(music, 0.5, 0.05);
    let (m, e) = levels(&mut renderer);
    assert!(
        (m - 0.25).abs() < 0.005 && (e - 0.5).abs() < 0.005,
        "{m} {e}"
    );

    audio.set_bus_solo(effects, true);
    let (m, e) = levels(&mut renderer);
    assert!(m < 1e-4 && (e - 0.5).abs() < 0.005, "{m} {e}");
    audio.set_bus_solo(effects, false);
    audio.set_bus_mute(effects, true);
    let (m, e) = levels(&mut renderer);
    assert!((m - 0.25).abs() < 0.005 && e < 1e-4, "{m} {e}");
    audio.set_bus_mute(effects, false);

    // Two snapshots, blended half and half.
    let loud = Snapshot::new()
        .bus_volume(music, 1.0)
        .bus_volume(effects, 0.2);
    let quiet = Snapshot::new()
        .bus_volume(music, 0.2)
        .bus_volume(effects, 1.0);
    audio.blend_snapshots(&[(&loud, 0.5), (&quiet, 0.5)], 0.05);
    let (m, e) = levels(&mut renderer);
    assert!(
        (m - 0.3).abs() < 0.005 && (e - 0.3).abs() < 0.005,
        "{m} {e}"
    );
    assert_eq!(audio.capture_snapshot().bus_volumes[1], (music, 0.6));

    // A send adds the bus to another without changing where it already goes.
    audio.apply_snapshot(&loud, 0.0);
    audio.set_bus_send(effects, music, 1.0).expect("send");
    assert!(
        audio.set_bus_send(music, effects, 1.0).is_err(),
        "a cycle is refused"
    );
    let (_, e) = levels(&mut renderer);
    assert!(
        (e - 0.2).abs() < 0.005,
        "direct 0.1 plus 0.1 through the music bus: {e}"
    );
}

#[test]
fn a_loud_key_bus_ducks_the_bus_listening_to_it() {
    let (mut audio, mut renderer) = plain();
    let music = audio.create_bus("music", BusId::MASTER).expect("bus");
    let voice_bus = audio.create_bus("voice", BusId::MASTER).expect("bus");
    audio.set_bus_ducking(music, Some(Ducking::keyed_from(voice_bus)));
    let bed = audio.load_sound(sine(500.0, 0.5, 480_000)).expect("loads");
    let line = audio.load_sound(sine(2000.0, 0.5, 48_000)).expect("loads");
    audio
        .play(bed, &PlayParams::new().bus(music).pan(-1.0))
        .expect("plays");
    let before = goertzel(&left(&renderer.render_to_vec(9600)), RATE as f32, 500.0);
    audio
        .play(line, &PlayParams::new().bus(voice_bus).pan(-1.0))
        .expect("plays");
    let _ = renderer.render_to_vec(24_000);
    let during = goertzel(&left(&renderer.render_to_vec(9600)), RATE as f32, 500.0);
    // The key peaks at −6 dB, 24 dB over the threshold; 4:1 asks for 18 dB
    // and the cap holds it to 12.
    assert!(
        (during / before - db_to_gain(-12.0)).abs() < 0.02,
        "{}",
        during / before
    );
    let _ = renderer.render_to_vec(96_000);
    let after = goertzel(&left(&renderer.render_to_vec(9600)), RATE as f32, 500.0);
    assert!((after / before - 1.0).abs() < 0.02, "{}", after / before);
}

#[test]
fn voices_beyond_the_cap_go_virtual_and_priority_decides_who_is_heard() {
    let mut config = EngineConfig::new(2, RATE);
    config.master_limiter = false;
    config.max_real_voices = 8;
    config.max_voices = 48;
    let (mut audio, mut renderer) = engine(config);
    let filler = audio.load_sound(sine(300.0, 0.05, 4800)).expect("loads");
    let important = audio.load_sound(sine(3000.0, 0.05, 4800)).expect("loads");
    let mut voices = Vec::new();
    for _ in 0..40 {
        voices.push(
            audio
                .play(filler, &PlayParams::new().priority(10))
                .expect("plays"),
        );
    }
    let key = audio
        .play(important, &PlayParams::new().priority(200).volume(0.01))
        .expect("plays");
    let out = left(&renderer.render_to_vec(2400));
    let stats = audio.stats();
    assert_eq!((stats.real_voices, stats.virtual_voices), (8, 33));
    // The quiet high-priority voice is among the eight; seven fillers join it.
    assert!(goertzel(&out, RATE as f32, 3000.0) > 0.01 * 0.05 * FRAC_1_SQRT_2 * 0.9);
    let fillers = goertzel(&out, RATE as f32, 300.0) / (0.05 * FRAC_1_SQRT_2);
    assert!((fillers - 7.0).abs() < 0.1, "{fillers}");

    // Virtual voices still reach their end and say so.
    let _ = renderer.render_to_vec(4800);
    let finished = events(&mut audio)
        .iter()
        .filter(|event| {
            matches!(
                event,
                AudioEvent::VoiceFinished {
                    reason: FinishReason::Ended,
                    ..
                }
            )
        })
        .count();
    assert_eq!(finished, 41);
    assert!(!audio.is_active(key) && voices.iter().all(|voice| !audio.is_active(*voice)));

    // With every handle taken, a new voice steals the oldest of the lowest priority.
    let long = audio.load_sound(sine(300.0, 0.05, 480_000)).expect("loads");
    let first = audio
        .play(long, &PlayParams::new().priority(5))
        .expect("plays");
    for _ in 1..48 {
        audio
            .play(long, &PlayParams::new().priority(50))
            .expect("plays");
    }
    assert!(
        audio.play(long, &PlayParams::new().priority(1)).is_none(),
        "nothing lower to steal"
    );
    assert!(audio.play(long, &PlayParams::new().priority(50)).is_some());
    assert!(!audio.is_active(first));
}

#[test]
fn markers_and_the_end_of_a_sound_are_reported() {
    let (mut audio, mut renderer) = plain();
    let mut data = sine(440.0, 0.2, 24_000);
    data.markers = vec![
        Marker { frame: 100, id: 7 },
        Marker {
            frame: 20_000,
            id: 9,
        },
    ];
    let sound = audio.load_sound(data).expect("loads");
    let voice = audio.play(sound, &PlayParams::new()).expect("plays");
    let _ = renderer.render_to_vec(12_000);
    assert_eq!(events(&mut audio), [AudioEvent::Marker { voice, id: 7 }]);
    assert!(audio.is_active(voice));
    let _ = renderer.render_to_vec(24_000);
    assert_eq!(
        events(&mut audio),
        [
            AudioEvent::Marker { voice, id: 9 },
            AudioEvent::VoiceFinished {
                voice,
                reason: FinishReason::Ended
            }
        ]
    );
    // With no device, time can still be made to pass.
    let voice = audio.play(sound, &PlayParams::new()).expect("plays");
    renderer.advance(30_000);
    // The clock counts whole blocks mixed: the 66 000 frames asked for so
    // far, rounded up to the block.
    assert_eq!(audio.clock(), 66_048);
    assert!(events(&mut audio).contains(&AudioEvent::VoiceFinished {
        voice,
        reason: FinishReason::Ended
    }));
    // Unloading a sound stops what is playing it.
    let voice = audio.play(sound, &PlayParams::new()).expect("plays");
    let _ = renderer.render_to_vec(256);
    audio.unload_sound(sound);
    let _ = renderer.render_to_vec(256);
    assert!(events(&mut audio).contains(&AudioEvent::VoiceFinished {
        voice,
        reason: FinishReason::Stopped
    }));
    assert!(audio.play(sound, &PlayParams::new()).is_none());
}

#[test]
fn a_stream_plays_loops_and_ends_without_holding_the_sound_decoded() {
    // One second of 441 Hz at 44.1 kHz: whole periods, so it loops cleanly,
    // and a rate the voice has to convert on the fly.
    let source = sine_at(44_100, 441.0, 0.5, 44_100).to_stereo();
    let bytes: Arc<[u8]> = wave::encode_pcm16(&source.samples, 2, 44_100).into();
    let (mut audio, mut renderer) = plain();
    let decoder = WavDecoder::new(Arc::clone(&bytes)).expect("wav");
    let voice = audio
        .play_stream(Box::new(decoder), &PlayParams::new().looping(true))
        .expect("plays");
    let mut out = Vec::new();
    for _ in 0..300 {
        audio.update();
        out.extend(renderer.render_to_vec(480));
    }
    let l = left(&out);
    assert!((goertzel(&l[4800..], RATE as f32, 441.0) - 0.5).abs() < 0.01);
    assert!(max_step(&l[64..]) < TAU * 441.0 / RATE as f32 * 0.5 * 1.1 + 1e-3);
    let seen = events(&mut audio);
    assert!(
        seen.iter()
            .all(|event| !matches!(event, AudioEvent::StreamUnderrun { .. })),
        "{seen:?}"
    );
    assert!(audio.is_active(voice) && audio.stats().streams == 1);

    // Without the loop it ends after its one second.
    audio.set_looping(voice, false);
    for _ in 0..500 {
        audio.update();
        let _ = renderer.render_to_vec(480);
    }
    assert!(events(&mut audio).contains(&AudioEvent::VoiceFinished {
        voice,
        reason: FinishReason::Ended
    }));
    assert_eq!(audio.stats().streams, 0);

    // Intro then loop, through the decoder seam.
    let mut samples = vec![0.25_f32; 4800];
    samples.extend(sine(1000.0, 0.5, 4800).samples);
    let sound = Arc::new(SoundData::new(1, RATE, samples));
    audio
        .play_stream(
            Box::new(MemoryDecoder::new(sound)),
            &PlayParams::new().pan(-1.0).loop_region(4800, 9600),
        )
        .expect("plays");
    let mut out = Vec::new();
    for _ in 0..100 {
        audio.update();
        out.extend(renderer.render_to_vec(480));
    }
    let l = left(&out);
    assert!(l[..4800].iter().all(|s| (*s - 0.25).abs() < 1e-6));
    assert!((goertzel(&l[4800..], RATE as f32, 1000.0) - 0.5).abs() < 0.01);
}

#[test]
fn a_generator_is_a_voice_and_rendering_is_deterministic() {
    let scene = || {
        let (mut audio, mut renderer) = engine(EngineConfig::new(2, RATE));
        let tone = Tone::new(
            Waveform::Saw,
            220.0,
            0.1,
            Adsr::new(0.005, 0.05, 0.6, 0.1),
            0.4,
        );
        let voice = audio
            .play_generator(Box::new(tone), &PlayParams::new().pitch(1.5))
            .expect("plays");
        let sound = audio.load_sound(sine(700.0, 0.3, 9600)).expect("loads");
        audio
            .play(
                sound,
                &PlayParams::new().emitter(Emitter::at([3.0, 0.0, 2.0])),
            )
            .expect("plays");
        let mut out = renderer.render_to_vec(4800);
        audio.set_volume(voice, 0.5, 0.05);
        out.extend(renderer.render_to_vec(19_200));
        (out, events(&mut audio), voice)
    };
    let (first, seen, voice) = scene();
    let (second, _, _) = scene();
    assert!(
        first == second,
        "the same commands must give the same samples"
    );
    // A 220 Hz saw played at 1.5x is a 330 Hz saw.
    assert!(goertzel(&left(&first[..9600]), RATE as f32, 330.0) > 0.05);
    assert!(seen.contains(&AudioEvent::VoiceFinished {
        voice,
        reason: FinishReason::Ended
    }));
}

#[test]
fn a_mono_device_gets_the_average_and_extra_channels_stay_silent() {
    let mut config = EngineConfig::new(1, RATE);
    config.master_limiter = false;
    let (mut audio, mut renderer) = engine(config);
    let sound = audio.load_sound(sine(1000.0, 0.5, 9600)).expect("loads");
    audio.play(sound, &PlayParams::new()).expect("plays");
    let out = renderer.render_to_vec(4800);
    assert!((peak(&out) - 0.5 * FRAC_1_SQRT_2).abs() < 1e-3);

    let mut config = EngineConfig::new(6, RATE);
    config.master_limiter = false;
    let (mut audio, mut renderer) = engine(config);
    let sound = audio.load_sound(sine(1000.0, 0.5, 9600)).expect("loads");
    audio.play(sound, &PlayParams::new()).expect("plays");
    let out = renderer.render_to_vec(4800);
    assert!(peak(&channel(&out, 6, 1)) > 0.3 && peak(&channel(&out, 6, 4)) == 0.0);
}

#[test]
fn a_paused_bus_holds_its_voices_and_a_stopped_bus_ends_them() {
    let (mut audio, mut renderer) = plain();
    let world = audio.create_bus("world", BusId::MASTER).expect("bus");
    let effects = audio.create_bus("effects", world).expect("bus");
    let interface = audio.create_bus("interface", BusId::MASTER).expect("bus");
    let ramp: Vec<f32> = (0..96_000).map(|n| n as f32 / 96_000.0).collect();
    let sound = audio
        .load_sound(SoundData::new(1, RATE, ramp))
        .expect("loads");
    let tone = audio.load_sound(sine(2000.0, 0.25, 96_000)).expect("loads");
    let held = audio
        .play(sound, &PlayParams::new().bus(effects).pan(-1.0))
        .expect("plays");
    let free = audio
        .play(tone, &PlayParams::new().bus(interface).pan(1.0))
        .expect("plays");
    let _ = renderer.render_to_vec(4800);

    // Pausing the parent holds the child's voice; the other bus plays on.
    audio.set_bus_paused(world, true, 0.0);
    let out = renderer.render_to_vec(24_000);
    assert_eq!(peak(&left(&out)[400..]), 0.0);
    assert!((peak(&right(&out)) - 0.25).abs() < 1e-3);
    audio.update();
    let position = audio.position(held).expect("still alive");
    assert!((4800..5400).contains(&position), "{position}");
    // A voice started while the bus is paused waits with it.
    let late = audio
        .play(tone, &PlayParams::new().bus(effects).pan(-1.0))
        .expect("plays");
    let out = renderer.render_to_vec(4800);
    assert_eq!(peak(&left(&out)), 0.0);

    audio.set_bus_paused(world, false, 0.0);
    let out = left(&renderer.render_to_vec(4800));
    assert!(
        goertzel(&out, RATE as f32, 2000.0) > 0.2,
        "the late voice starts on resume"
    );
    assert!(max_step(&out) < 0.25 * TAU * 2000.0 / RATE as f32 * 1.1 + 0.01);

    audio.stop_bus(world, 0.05);
    let _ = renderer.render_to_vec(9600);
    let seen = events(&mut audio);
    for voice in [held, late] {
        assert!(seen.contains(&AudioEvent::VoiceFinished {
            voice,
            reason: FinishReason::Stopped
        }));
    }
    assert!(audio.is_active(free));
}

#[test]
fn a_bus_pitch_slows_everything_under_it_and_nothing_else() {
    let (mut audio, mut renderer) = plain();
    let world = audio.create_bus("world", BusId::MASTER).expect("bus");
    let effects = audio.create_bus("effects", world).expect("bus");
    let interface = audio.create_bus("interface", BusId::MASTER).expect("bus");
    let sound = audio.load_sound(sine(1000.0, 0.5, 480)).expect("loads");
    let params = PlayParams::new().looping(true);
    audio
        .play(sound, &params.bus(effects).pan(-1.0))
        .expect("plays");
    audio
        .play(sound, &params.bus(interface).pan(1.0))
        .expect("plays");
    audio.set_bus_pitch(world, 0.5, 0.25);
    let _ = renderer.render_to_vec(24_000);
    let out = renderer.render_to_vec(48_000);
    let slowed = zero_crossings(&left(&out)) as f32;
    let untouched = zero_crossings(&right(&out)) as f32;
    assert!((slowed - 500.0).abs() < 3.0, "{slowed}");
    assert!((untouched - 1000.0).abs() < 2.0, "{untouched}");
    // The glide down is a glide: no step in the wave on the way.
    audio.set_bus_pitch(world, 1.0, 0.1);
    let out = left(&renderer.render_to_vec(9600));
    assert!(max_step(&out) < 0.5 * TAU * 1000.0 / RATE as f32 * 1.05);
}

#[test]
fn a_capture_tap_hands_the_game_what_a_bus_carried() {
    let (mut audio, mut renderer) = plain();
    let bus = audio.create_bus("voice", BusId::MASTER).expect("bus");
    let (tap, mut reader) = Capture::new(48_000);
    audio.add_effect(bus, Box::new(tap)).expect("slot");
    let sound = audio.load_sound(sine(1000.0, 0.5, 9600)).expect("loads");
    audio
        .play(sound, &PlayParams::new().bus(bus))
        .expect("plays");
    let out = renderer.render_to_vec(4800);
    // The tap sits before the fader, so turning the bus down changes
    // what is heard and not what is captured.
    audio.set_bus_volume(bus, 0.0, 0.0);
    let _ = renderer.render_to_vec(4800);
    let mut captured = vec![0.0_f32; 9600 * 2 + 512];
    let frames = reader.read(&mut captured);
    // Rendering runs in whole blocks, so the tap is up to one block ahead.
    assert!((9600..9600 + 128).contains(&frames), "{frames}");
    assert_eq!(&captured[..4800 * 2], &out[..]);
    assert!((peak(&captured[4800 * 2..9600 * 2]) - 0.5 * FRAC_1_SQRT_2).abs() < 1e-3);
    assert_eq!(reader.available_frames(), 0);
}

#[test]
fn a_voice_low_pass_and_an_equal_power_crossfade() {
    let (mut audio, mut renderer) = plain();
    let high = audio.load_sound(sine(8000.0, 0.5, 96_000)).expect("loads");
    let voice = audio
        .play(high, &PlayParams::new().pan(-1.0).lowpass(500.0))
        .expect("plays");
    let out = left(&renderer.render_to_vec(9600));
    assert!(goertzel(&out[4800..], RATE as f32, 8000.0) < 0.5 * 0.02);
    audio.set_lowpass(voice, 20_000.0);
    let out = left(&renderer.render_to_vec(9600));
    assert!((goertzel(&out[4800..], RATE as f32, 8000.0) - 0.5).abs() < 0.01);
    audio.stop(voice, 0.0);
    let _ = renderer.render_to_vec(960);

    // Two uncorrelated tones crossing with equal-power curves: the power
    // through the middle of the fade stays where it was.
    let one = audio.load_sound(sine(400.0, 0.5, 96_000)).expect("loads");
    let two = audio.load_sound(sine(1700.0, 0.5, 96_000)).expect("loads");
    let params = PlayParams::new().pan(-1.0);
    let from = audio.play(one, &params).expect("plays");
    let before = rms(&left(&renderer.render_to_vec(9600)));
    audio.crossfade(from, two, &params, 0.5).expect("plays");
    let out = left(&renderer.render_to_vec(24_000));
    let middle = rms(&out[9600..14_400]);
    assert!((middle / before - 1.0).abs() < 0.03, "{}", middle / before);
    let after = left(&renderer.render_to_vec(9600));
    assert!((goertzel(&after, RATE as f32, 1700.0) - 0.5).abs() < 0.01);
    assert!(goertzel(&after, RATE as f32, 400.0) < 1e-3);
}

#[test]
fn a_stream_seeks_and_a_closure_decoder_plugs_in() {
    let (mut audio, mut renderer) = plain();
    // A ramp behind two closures: the sample value says where the stream is.
    let total = 480_000_u64;
    let cursor = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (reader, seeker) = (Arc::clone(&cursor), Arc::clone(&cursor));
    let decoder = renew_audio::FnDecoder::new(
        1,
        RATE,
        Some(total),
        move |out: &mut [f32]| {
            let at = reader.load(std::sync::atomic::Ordering::Relaxed);
            let take = (out.len() as u64).min(total - at);
            for (offset, sample) in out.iter_mut().take(take as usize).enumerate() {
                *sample = (at + offset as u64) as f32 / total as f32;
            }
            reader.store(at + take, std::sync::atomic::Ordering::Relaxed);
            take as usize
        },
        move |frame: u64| {
            seeker.store(frame.min(total), std::sync::atomic::Ordering::Relaxed);
            true
        },
    );
    let voice = audio
        .play_stream(Box::new(decoder), &PlayParams::new().pan(-1.0))
        .expect("plays");
    let mut run = |audio: &mut AudioEngine, frames: usize| {
        let mut out = Vec::new();
        for _ in 0..frames / 480 {
            audio.update();
            out.extend(left(&renderer.render_to_vec(480)));
        }
        out
    };
    let out = run(&mut audio, 4800);
    assert!((out[4799] * total as f32 - 4799.0).abs() < 1.0);
    // Decoded ahead, but not all of it: two seconds of buffer, not ten.
    let decoded = cursor.load(std::sync::atomic::Ordering::Relaxed);
    assert!((90_000..=110_000).contains(&decoded), "{decoded}");

    audio.seek(voice, 400_000);
    let out = run(&mut audio, 4800);
    let now = out[4799] * total as f32;
    assert!((now - 404_700.0).abs() < 300.0, "{now}");
    assert!(
        max_step(&out) < 0.02,
        "a stream seek dips rather than clicks"
    );
    // And it runs out at the end of the ramp.
    let _ = run(&mut audio, 96_000);
    assert!(events(&mut audio).contains(&AudioEvent::VoiceFinished {
        voice,
        reason: FinishReason::Ended
    }));
}

#[test]
fn containers_choose_in_their_mode_and_vary_what_they_play() {
    let (mut audio, mut renderer) = plain();
    // Four sounds told apart by their level.
    let levels = [0.1_f32, 0.2, 0.3, 0.4];
    let sounds: Vec<_> = levels
        .iter()
        .map(|level| {
            audio
                .load_sound(SoundData::new(1, RATE, vec![*level; 64]))
                .expect("loads")
        })
        .collect();
    let mut picks = |audio: &mut AudioEngine, container: &mut SoundContainer, count: usize| {
        let mut heard = Vec::new();
        for _ in 0..count {
            audio
                .play_container(container, &PlayParams::new().pan(-1.0))
                .expect("plays");
            let out = left(&renderer.render_to_vec(256));
            let level = peak(&out);
            heard.push(
                levels
                    .iter()
                    .position(|l| (l - level).abs() < 0.01)
                    .expect("one of the four"),
            );
        }
        heard
    };
    let mut round_robin = SoundContainer::new(sounds.clone(), ContainerMode::RoundRobin);
    assert_eq!(picks(&mut audio, &mut round_robin, 6), [0, 1, 2, 3, 0, 1]);

    let mut shuffle = SoundContainer::new(sounds.clone(), ContainerMode::Shuffle);
    let heard = picks(&mut audio, &mut shuffle, 40);
    for pass in heard.chunks(4) {
        let mut sorted = pass.to_vec();
        sorted.sort_unstable();
        assert_eq!(
            sorted,
            [0, 1, 2, 3],
            "every pass plays each sound once: {heard:?}"
        );
    }
    assert!(heard.windows(2).all(|pair| pair[0] != pair[1]), "{heard:?}");

    let mut random = SoundContainer::new(sounds.clone(), ContainerMode::Random);
    let heard = picks(&mut audio, &mut random, 60);
    assert!(
        heard.windows(2).all(|pair| pair[0] != pair[1]),
        "never twice running: {heard:?}"
    );
    assert!((0..4).all(|sound| heard.contains(&sound)));

    // Variation: pitch moves within its range, volume only ever down.
    let tone = audio.load_sound(sine(1000.0, 0.5, 4800)).expect("loads");
    let mut varied = SoundContainer::new(vec![tone], ContainerMode::Random)
        .with_pitch_variation(2.0)
        .with_volume_variation(6.0);
    let mut pitches = Vec::new();
    for _ in 0..12 {
        audio
            .play_container(&mut varied, &PlayParams::new().pan(-1.0))
            .expect("plays");
        let out = left(&renderer.render_to_vec(9600));
        let heard = &out[..3600];
        let level = peak(heard);
        assert!(
            level <= 0.5 * 1.02 && level >= 0.5 * db_to_gain(-6.0) * 0.98,
            "{level}"
        );
        pitches.push(zero_crossings(heard) as f32 / 3600.0 * RATE as f32);
    }
    let (low, high) = (
        1000.0 * 2.0_f32.powf(-2.0 / 12.0),
        1000.0 * 2.0_f32.powf(2.0 / 12.0),
    );
    assert!(
        pitches
            .iter()
            .all(|pitch| *pitch > low - 20.0 && *pitch < high + 20.0),
        "{pitches:?}"
    );
    assert!(
        pitches.iter().any(|pitch| (pitch - 1000.0).abs() > 15.0),
        "{pitches:?}"
    );

    // An instance limit stops the oldest to make room.
    let long = audio.load_sound(sine(300.0, 0.1, 96_000)).expect("loads");
    let mut limited =
        SoundContainer::new(vec![long], ContainerMode::RoundRobin).with_max_instances(2);
    let voices: Vec<_> = (0..4)
        .map(|_| {
            let voice = audio
                .play_container(&mut limited, &PlayParams::new())
                .expect("plays");
            let _ = renderer.render_to_vec(2400);
            audio.update();
            voice
        })
        .collect();
    let _ = renderer.render_to_vec(2400);
    audio.update();
    let alive: Vec<bool> = voices.iter().map(|voice| audio.is_active(*voice)).collect();
    assert_eq!(alive, [false, false, true, true]);
}

#[test]
fn sends_carry_a_voice_to_a_second_bus_at_the_level_asked() {
    // The second bus stands in for a reverb return: with no effect on it,
    // what arrives there is simply added to the mix, so it can be measured.
    let level = |send: Option<f32>, reverb_send: f32, distance: f32| {
        let (mut audio, mut renderer) = plain();
        let wet = audio.create_bus("wet", BusId::MASTER).expect("bus");
        audio.set_reverb_bus(Some(wet));
        let sound = audio.load_sound(sine(500.0, 1.0, 9600)).expect("loads");
        let mut emitter = Emitter::at([0.0, 0.0, distance]);
        emitter.reverb_send = reverb_send;
        emitter.doppler = 0.0;
        let mut params = PlayParams::new().emitter(emitter);
        if let Some(gain) = send {
            params = params.send(wet, gain);
        }
        audio.play(sound, &params).expect("plays");
        let out = renderer.render_to_vec(9600);
        goertzel(&left(&out), RATE as f32, 500.0) / FRAC_1_SQRT_2
    };
    // Dry at 4 m is a quarter.
    assert!((level(None, 0.0, 4.0) - 0.25).abs() < 0.003);
    // An explicit send is post-fader: half of the dry level again.
    assert!((level(Some(0.5), 0.0, 4.0) - 0.375).abs() < 0.003);
    // The emitter's reverb send falls with the square root of the distance
    // gain: 0.5 * sqrt(0.25) = 0.25 at 4 m, 0.5 * sqrt(1/16) = 0.125 at 16 m.
    assert!((level(None, 0.5, 4.0) - 0.5).abs() < 0.005);
    assert!((level(None, 0.5, 16.0) - (0.0625 + 0.125)).abs() < 0.003);
}

#[test]
fn values_that_are_not_numbers_never_reach_the_output() {
    let (mut audio, mut renderer) = engine(EngineConfig::new(2, RATE));
    let bus = audio.create_bus("effects", BusId::MASTER).expect("bus");
    let filter = Biquad::new(RATE as f32, FilterKind::LowPass, 2000.0, 0.7, 0.0);
    let slot = audio.add_effect(bus, Box::new(filter)).expect("slot");
    let sound = audio.load_sound(sine(500.0, 0.5, 96_000)).expect("loads");
    let good = audio
        .play(sound, &PlayParams::new().bus(bus).pan(-1.0))
        .expect("plays");
    // Everything a careless caller can hand over.
    let mut lost = Emitter::at([f32::NAN, 0.0, f32::INFINITY]);
    lost.velocity = [f32::NAN; 3];
    audio.play(
        sound,
        &PlayParams::new()
            .bus(bus)
            .volume(f32::NAN)
            .pitch(f32::INFINITY),
    );
    let wandering = audio
        .play(sound, &PlayParams::new().bus(bus).emitter(lost))
        .expect("plays");
    audio.set_volume(good, f32::NAN, 0.0);
    audio.set_pitch(good, f32::NAN, 0.1);
    audio.set_pan(good, f32::NAN);
    audio.set_bus_volume(bus, f32::NAN, 0.0);
    audio.set_effect_param(bus, slot, Biquad::FREQUENCY, f32::NAN);
    let noisy = renew_audio::synth::FnGenerator::new(1, |out: &mut [f32], _rate| {
        out.fill(f32::NAN);
        true
    });
    audio.play_generator(Box::new(noisy), &PlayParams::new().bus(bus));
    let out = renderer.render_to_vec(24_000);
    assert!(out.iter().all(|sample| sample.is_finite()));
    // The sane voice is still there at its level, untouched by the rest.
    let level = goertzel(&left(&out)[12_000..], RATE as f32, 500.0);
    assert!((level - 0.5).abs() < 0.02, "{level}");
    // And the lost emitter is heard again once it has a position.
    audio.set_emitter_position(wandering, [0.0, 0.0, 1.0], [0.0; 3]);
    let out = renderer.render_to_vec(24_000);
    let level = goertzel(&left(&out)[12_000..], RATE as f32, 500.0);
    assert!(level > 0.7, "{level}");
}

#[test]
fn a_voice_cut_short_leaves_no_step_behind() {
    // A slow wave caught at its crest is the worst thing to cut: the
    // output would fall from the crest to nothing in one sample.
    let slope = 0.5 * TAU * 100.0 / RATE as f32;
    let cut =
        |how: &dyn Fn(&mut AudioEngine, renew_audio::SoundHandle, renew_audio::VoiceHandle)| {
            let (mut audio, mut renderer) = plain();
            let sound = audio.load_sound(sine(100.0, 0.5, 48_000)).expect("loads");
            let voice = audio
                .play(sound, &PlayParams::new().pan(-1.0).looping(true))
                .expect("plays");
            // 0.0975 s: three quarters of a cycle short of ten, on a block edge.
            let mut out = left(&renderer.render_to_vec(4736));
            how(&mut audio, sound, voice);
            out.extend(left(&renderer.render_to_vec(4800)));
            assert!(out[4735].abs() > 0.3, "cut near the crest: {}", out[4735]);
            assert!(
                peak(&out[4736 + 2400..]) < 1e-4,
                "and it is gone afterwards"
            );
            max_step(&out)
        };
    // Unloading the sound removes the voice at once; so does stealing it.
    let unloaded = cut(&|audio, sound, _| audio.unload_sound(sound));
    assert!(
        unloaded < slope * 4.0,
        "{unloaded} against a slope of {slope}"
    );
    // A stop with no fade asked for still takes its two milliseconds.
    let stopped = cut(&|audio, _, voice| audio.stop(voice, 0.0));
    assert!(
        stopped < slope * 4.0,
        "{stopped} against a slope of {slope}"
    );
}
