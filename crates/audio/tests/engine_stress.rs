//! The engine's two halves run against each other on two threads.
//!
//! The renderer goes to a thread of its own and fills buffers as fast as
//! it can — a callback with no deadline to hide behind — while the game
//! half floods it: voices started, moved, stopped and stolen, sounds
//! loaded and unloaded, buses and effects changed, a stream pumped. What
//! this proves is that nothing is lost or corrupted when both sides run
//! flat out, that every voice the game started is eventually reported
//! finished, and, under the scheduled sanitizer runs, that there is no
//! data race in the queues or the shared counters.
//!
//! The renderer's thread comes from the platform crate's named-thread
//! seam, the engine's only thread-spawning door, tests included.

// A test file: helpers outside `#[test]` functions set scenes up with
// `expect`, and the scene is arithmetic between counts and floats.
#![allow(
    clippy::expect_used,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use renew_audio::effects::{Biquad, Delay, DelayParams, FilterKind};
use renew_audio::generators::Tone;
use renew_audio::synth::{Adsr, Waveform};
use renew_audio::{
    AudioEvent, AudioRenderer, BusId, Emitter, EngineConfig, MemoryDecoder, PlayParams, SoundData,
    engine,
};
use renew_platform::thread;

const RATE: u32 = 48_000;

fn tone(frequency: f32, frames: usize) -> SoundData {
    let samples = (0..frames)
        .map(|n| 0.05 * (std::f32::consts::TAU * frequency * n as f32 / RATE as f32).sin())
        .collect();
    SoundData::new(1, RATE, samples)
}

#[test]
fn the_game_half_floods_the_renderer_and_every_voice_is_accounted_for() {
    // The renderer must be able to cross to the audio thread.
    fn assert_send<T: Send>() {}
    assert_send::<AudioRenderer>();
    assert_send::<renew_audio::AudioEngine>();

    let mut config = EngineConfig::new(2, RATE);
    config.max_voices = 64;
    config.max_real_voices = 12;
    let (mut audio, mut renderer) = engine(config);

    let done = Arc::new(AtomicBool::new(false));
    let fills = Arc::new(AtomicU64::new(0));
    let callback = {
        let (done, fills) = (Arc::clone(&done), Arc::clone(&fills));
        thread::spawn_named("audio-engine-stress", move || {
            let mut out = vec![0.0_f32; 512];
            let mut finite = true;
            while !done.load(Ordering::Acquire) {
                renderer.fill(&mut out);
                finite &= out.iter().all(|sample| sample.is_finite());
                fills.fetch_add(1, Ordering::Release);
            }
            // Drain what was still queued when the game stopped.
            for _ in 0..2000 {
                renderer.fill(&mut out);
                finite &= out.iter().all(|sample| sample.is_finite());
            }
            finite
        })
        .expect("the platform crate can spawn a named thread")
    };

    let effects = audio.create_bus("effects", BusId::MASTER).expect("bus");
    let echo = audio
        .add_effect(
            effects,
            Box::new(Delay::new(RATE as f32, DelayParams::default())),
        )
        .expect("slot");
    let short = audio.load_sound(tone(440.0, 1500)).expect("loads");
    let stream = Arc::new(tone(220.0, 20_000));
    audio
        .play_stream(Box::new(MemoryDecoder::new(stream)), &PlayParams::new())
        .expect("plays");

    let mut started = 1_u64;
    let mut finished = 0_u64;
    let mut scratch_sound = None;
    let drain = |audio: &mut renew_audio::AudioEngine, finished: &mut u64| {
        audio.update();
        while let Some(event) = audio.poll_event() {
            if matches!(event, AudioEvent::VoiceFinished { .. }) {
                *finished += 1;
            }
        }
    };
    for round in 0..4000_u32 {
        let wobble = round as f32 * 0.01;
        let params = PlayParams::new()
            .bus(effects)
            .pitch(0.8 + (round % 7) as f32 * 0.07)
            .priority((round % 5) as u8)
            .emitter(Emitter::at([wobble.sin() * 6.0, 0.0, wobble.cos() * 6.0]));
        if let Some(voice) = audio.play(short, &params) {
            started += 1;
            match round % 6 {
                0 => audio.stop(voice, 0.005),
                1 => audio.set_emitter_position(voice, [1.0, 0.0, 1.0], [4.0, 0.0, 0.0]),
                2 => audio.pause(voice, 0.0),
                3 => audio.seek(voice, 700),
                _ => audio.set_volume(voice, 0.5, 0.01),
            }
            if round % 6 == 2 {
                audio.resume(voice, 0.0);
            }
        }
        if round % 50 == 0 {
            let tone = Tone::new(
                Waveform::Square,
                330.0,
                0.01,
                Adsr::new(0.001, 0.01, 0.5, 0.01),
                0.05,
            );
            if audio
                .play_generator(Box::new(tone), &PlayParams::new())
                .is_some()
            {
                started += 1;
            }
            audio.set_effect_param(
                effects,
                echo,
                Delay::FEEDBACK,
                0.2 + wobble.sin().abs() * 0.3,
            );
            audio.set_bus_volume(effects, 0.5 + wobble.cos().abs() * 0.5, 0.02);
        }
        if round % 400 == 0 {
            // Sounds and effects come and go while voices play.
            if let Some(old) = scratch_sound.take() {
                audio.unload_sound(old);
            }
            scratch_sound = audio.load_sound(tone(660.0, 900)).ok();
            let filter = Biquad::new(RATE as f32, FilterKind::LowPass, 4000.0, 0.7, 0.0);
            if let Ok(slot) = audio.add_effect(BusId::MASTER, Box::new(filter)) {
                audio.remove_effect(BusId::MASTER, slot);
            }
        }
        if let Some(sound) = scratch_sound
            && round % 9 == 0
            && audio.play(sound, &PlayParams::new()).is_some()
        {
            started += 1;
        }
        drain(&mut audio, &mut finished);
        if round % 8 == 0 {
            // Let the callback get a turn however the scheduler feels.
            let seen = fills.load(Ordering::Acquire);
            let mut spins = 0_u32;
            while fills.load(Ordering::Acquire) == seen && spins < 2_000_000 {
                std::hint::spin_loop();
                spins += 1;
            }
        }
    }
    audio.stop_all(0.0);
    // Everything started must come back as finished: no handle may leak.
    let mut patience = 0_u32;
    while finished < started && patience < 20_000_000 {
        drain(&mut audio, &mut finished);
        std::hint::spin_loop();
        patience += 1;
    }
    done.store(true, Ordering::Release);
    let finite = callback.join().expect("the callback thread finished");
    drain(&mut audio, &mut finished);

    assert!(finite, "a mixed buffer must never carry NaN or infinity");
    assert!(
        fills.load(Ordering::Acquire) > 100,
        "the callback ran alongside the game"
    );
    assert!(started > 500, "the flood got through: {started}");
    assert_eq!(
        finished, started,
        "every voice started is reported finished exactly once"
    );
    assert_eq!(audio.stats().active_handles, 0);
    assert_eq!(audio.stats().streams, 0);
}
