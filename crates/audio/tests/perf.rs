//! A measurement, not a gate: how much of one core a full scene costs.
//!
//! Ignored by default because wall time on a shared machine proves
//! nothing as a pass/fail. Run it when the number is wanted:
//!
//! ```text
//! cargo test -p renew-audio --release --test perf -- --ignored --nocapture
//! ```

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

use renew_audio::effects::{Delay, DelayParams, Reverb, ReverbParams, ReverbPreset};
use renew_audio::generators::{CombustionEngine, EngineProfile, Tone};
use renew_audio::synth::{Adsr, Waveform};
use renew_audio::{BusId, Emitter, EngineConfig, PlayParams, SoundData, SpatialMode, engine};

const RATE: u32 = 48_000;

fn scene(mode: SpatialMode, pitched: bool) -> (f64, f64) {
    let mut config = EngineConfig::new(2, RATE);
    config.spatial_mode = mode;
    let (mut audio, mut renderer) = engine(config);
    let effects = audio.create_bus("effects", BusId::MASTER).expect("bus");
    let reverb = audio.create_bus("reverb", BusId::MASTER).expect("bus");
    let echo = audio.create_bus("echo", BusId::MASTER).expect("bus");
    let rate = RATE as f32;
    audio
        .add_effect(
            reverb,
            Box::new(Reverb::new(rate, ReverbParams::preset(ReverbPreset::Hall))),
        )
        .expect("slot");
    audio
        .add_effect(echo, Box::new(Delay::new(rate, DelayParams::default())))
        .expect("slot");
    audio.set_reverb_bus(Some(reverb));
    audio.set_bus_send(effects, echo, 0.3).expect("send");
    let samples = (0..RATE as usize)
        .map(|n| 0.05 * (std::f32::consts::TAU * 440.0 * n as f32 / rate).sin())
        .collect();
    let sound = audio
        .load_sound(SoundData::new(1, RATE, samples))
        .expect("loads");
    let mut voices = Vec::new();
    for index in 0..64 {
        let angle = index as f32 * 0.4;
        let mut emitter = Emitter::at([angle.cos() * 8.0, 1.0, angle.sin() * 8.0]);
        emitter.velocity = [angle.sin() * 5.0, 0.0, -angle.cos() * 5.0];
        emitter.reverb_send = 0.25;
        let pitch = if pitched {
            0.7 + index as f32 * 0.01
        } else {
            1.0
        };
        if !pitched {
            emitter.doppler = 0.0;
        }
        let params = PlayParams::new()
            .bus(effects)
            .looping(true)
            .pitch(pitch)
            .emitter(emitter);
        voices.push(audio.play(sound, &params).expect("plays"));
    }
    let mut out = vec![0.0_f32; 512 * 2];
    for _ in 0..50 {
        renderer.fill(&mut out);
    }
    assert_eq!(audio.stats().real_voices, 64);
    // Many short runs, each shorter than a scheduler time slice: on a
    // busy machine the fastest is the nearest thing to what the code
    // itself costs, and the median says how busy the machine was.
    let seconds = 0.25;
    let buffers = (seconds * f64::from(RATE) / 512.0) as usize;
    let mut percents = Vec::new();
    let mut step = 0_usize;
    for _ in 0..120 {
        // A measurement of the renderer from outside, not a clock inside it.
        #[allow(clippy::disallowed_methods)]
        let started = std::time::Instant::now();
        for _ in 0..buffers {
            step += 1;
            if step.is_multiple_of(2) {
                // The game moving things, as it would every frame.
                for (index, voice) in voices.iter().enumerate() {
                    let angle = index as f32 * 0.4 + step as f32 * 0.002;
                    audio.set_emitter_position(
                        *voice,
                        [angle.cos() * 8.0, 1.0, angle.sin() * 8.0],
                        [angle.sin() * 5.0, 0.0, -angle.cos() * 5.0],
                    );
                }
            }
            renderer.fill(&mut out);
        }
        let rendered = buffers as f64 * 512.0 / f64::from(RATE);
        percents.push(started.elapsed().as_secs_f64() / rendered * 100.0);
    }
    percents.sort_by(f64::total_cmp);
    (percents[0], percents[percents.len() / 2])
}

#[test]
#[ignore = "a wall-time measurement; run explicitly in release"]
fn sixty_four_positioned_voices_and_two_effect_buses() {
    for (name, mode, pitched) in [
        ("speakers, natural pitch", SpatialMode::Speakers, false),
        (
            "speakers, every voice pitched + Doppler",
            SpatialMode::Speakers,
            true,
        ),
        ("headphones, natural pitch", SpatialMode::Headphones, false),
        (
            "headphones, every voice pitched + Doppler",
            SpatialMode::Headphones,
            true,
        ),
    ] {
        let (best, median) = scene(mode, pitched);
        println!("{name}: {best:.2}% of one core (median of 120 runs {median:.2}%)");
    }
}

/// Eight engine generators at a given speed: what a grid of waiting cars
/// costs. Best of several short runs, as above.
fn engines(rpm: f32) -> f64 {
    let (mut audio, mut renderer) = engine(EngineConfig::new(2, RATE));
    let mut controls = Vec::new();
    for index in 0..8_u32 {
        let profile = if index % 2 == 0 {
            EngineProfile::inline(4)
        } else {
            EngineProfile::cross_plane_v8()
        };
        let (motor, control) = CombustionEngine::new(profile, index + 1);
        control.rpm.set(rpm);
        audio
            .play_generator(Box::new(motor), &PlayParams::new().volume(0.2))
            .expect("plays");
        controls.push(control);
    }
    let mut out = vec![0.0_f32; 512 * 2];
    for _ in 0..200 {
        renderer.fill(&mut out);
    }
    let mut best = f64::MAX;
    for _ in 0..60 {
        #[allow(clippy::disallowed_methods)]
        let started = std::time::Instant::now();
        for _ in 0..24 {
            renderer.fill(&mut out);
        }
        let rendered = 24.0 * 512.0 / f64::from(RATE);
        best = best.min(started.elapsed().as_secs_f64() / rendered * 100.0);
    }
    best
}

#[test]
#[ignore = "a wall-time measurement; run explicitly in release"]
fn eight_engine_generators_idling_and_at_speed() {
    for rpm in [600.0, 900.0, 2500.0, 7000.0] {
        println!(
            "8 engine generators at {rpm} rpm: {:.2}% of one core",
            engines(rpm)
        );
    }
}

/// Best of several short runs of an engine already set up.
fn best_of(renderer: &mut renew_audio::AudioRenderer) -> f64 {
    let mut out = vec![0.0_f32; 512 * 2];
    for _ in 0..200 {
        renderer.fill(&mut out);
    }
    let mut best = f64::MAX;
    for _ in 0..60 {
        #[allow(clippy::disallowed_methods)]
        let started = std::time::Instant::now();
        for _ in 0..24 {
            renderer.fill(&mut out);
        }
        let rendered = 24.0 * 512.0 / f64::from(RATE);
        best = best.min(started.elapsed().as_secs_f64() / rendered * 100.0);
    }
    best
}

#[test]
#[ignore = "a wall-time measurement; run explicitly in release"]
fn sixteen_notes_held_open_with_and_without_a_sustain() {
    for sustain in [0.0, 0.5] {
        let (mut audio, mut renderer) = engine(EngineConfig::new(2, RATE));
        for index in 0..16 {
            let tone = Tone::new(
                Waveform::Sine,
                220.0 + 55.0 * index as f32,
                30.0,
                Adsr::new(0.001, 0.05, sustain, 0.1),
                0.05,
            );
            audio
                .play_generator(Box::new(tone), &PlayParams::new())
                .expect("plays");
        }
        // Well past the decay before measuring.
        let _ = renderer.render_to_vec(96_000);
        println!(
            "16 notes held, sustain {sustain}: {:.2}% of one core",
            best_of(&mut renderer)
        );
    }
}

#[test]
#[ignore = "a wall-time measurement; run explicitly in release"]
fn engine_generators_over_the_real_voice_cap() {
    for (voices, cap) in [(8, 64), (64, 64), (64, 8), (192, 8)] {
        let mut config = EngineConfig::new(2, RATE);
        config.max_real_voices = cap;
        let (mut audio, mut renderer) = engine(config);
        for index in 0..voices {
            let (motor, control) =
                CombustionEngine::new(EngineProfile::cross_plane_v8(), index + 1);
            control.rpm.set(900.0);
            audio
                .play_generator(Box::new(motor), &PlayParams::new().volume(0.05))
                .expect("plays");
        }
        println!(
            "{voices} engine generators, {cap} real: {:.2}% of one core",
            best_of(&mut renderer)
        );
    }
}

#[test]
#[ignore = "a wall-time measurement; run explicitly in release"]
fn eight_voices_read_far_above_their_rate() {
    for pitch in [1.5, 3.9, 7.9] {
        let (mut audio, mut renderer) = engine(EngineConfig::new(2, RATE));
        let samples = (0..RATE as usize * 4)
            .map(|n| 0.05 * (std::f32::consts::TAU * 440.0 * n as f32 / RATE as f32).sin())
            .collect();
        let sound = audio
            .load_sound(SoundData::new(1, RATE, samples))
            .expect("loads");
        for _ in 0..8 {
            audio
                .play(sound, &PlayParams::new().looping(true).pitch(pitch))
                .expect("plays");
        }
        println!(
            "8 voices at pitch {pitch}: {:.2}% of one core",
            best_of(&mut renderer)
        );
    }
}
