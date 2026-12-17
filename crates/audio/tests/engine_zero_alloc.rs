//! The engine's allocation contract, pinned: once everything is loaded
//! and queued, the audio callback starts, steals, mixes and retires
//! voices — through buses, effects, a generator and a stream — without
//! touching the heap.
//!
//! Own process on purpose (the counters are process-wide), and a single
//! test so that no sibling allocates alongside. Only `AudioRenderer::fill`
//! runs inside the measured windows: that is the audio thread's whole
//! path. The game-thread calls that feed it are made before each window.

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

use std::sync::Arc;

use renew_audio::effects::{
    Chorus, ChorusParams, Compressor, CompressorParams, Delay, DelayParams, Reverb, ReverbParams,
};
use renew_audio::generators::{CombustionEngine, EngineProfile};
use renew_audio::{
    BusId, Emitter, EngineConfig, MemoryDecoder, PlayParams, SoundData, SpatialMode, StartTime,
    engine,
};
use renew_memory::CountingAllocator;
use renew_memory::counters::{quiet_window, snapshot};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

const RATE: u32 = 48_000;

fn tone(frequency: f32, frames: usize) -> SoundData {
    let samples = (0..frames)
        .map(|n| 0.1 * (std::f32::consts::TAU * frequency * n as f32 / RATE as f32).sin())
        .collect();
    SoundData::new(1, RATE, samples)
}

#[test]
#[cfg_attr(
    feature = "sanitized",
    ignore = "allocation counting is invalid under instrumented allocators"
)]
fn the_audio_callback_mixes_a_busy_scene_without_touching_the_heap() {
    let mut config = EngineConfig::new(2, RATE);
    config.max_voices = 64;
    config.max_real_voices = 16;
    config.spatial_mode = SpatialMode::Headphones;
    let (mut audio, mut renderer) = engine(config);
    let effects = audio.create_bus("effects", BusId::MASTER).expect("bus");
    let reverb = audio.create_bus("reverb", BusId::MASTER).expect("bus");
    let rate = RATE as f32;
    audio
        .add_effect(reverb, Box::new(Reverb::new(rate, ReverbParams::default())))
        .expect("slot");
    audio
        .add_effect(effects, Box::new(Delay::new(rate, DelayParams::default())))
        .expect("slot");
    audio
        .add_effect(
            effects,
            Box::new(Chorus::new(rate, ChorusParams::default())),
        )
        .expect("slot");
    audio
        .add_effect(
            BusId::MASTER,
            Box::new(Compressor::new(rate, CompressorParams::default())),
        )
        .expect("slot");
    audio.set_reverb_bus(Some(reverb));
    let short = audio.load_sound(tone(440.0, 2000)).expect("loads");
    let long = audio.load_sound(tone(330.0, 96_000)).expect("loads");
    let (motor, _controls) = CombustionEngine::new(EngineProfile::inline(4), 1);
    audio
        .play_generator(Box::new(motor), &PlayParams::new().bus(effects))
        .expect("plays");
    let stream = Arc::new(tone(220.0, 480_000));
    audio
        .play_stream(
            Box::new(MemoryDecoder::new(stream)),
            &PlayParams::new().looping(true),
        )
        .expect("plays");
    let mut out = vec![0.0_f32; 1024];
    for _ in 0..8 {
        renderer.fill(&mut out);
    }

    let mut round = 0_u64;
    // Which half was loud, for the message if every window is: the
    // game-side calls and the callback are counted apart inside the
    // window, with plain integers, so the split costs no allocation.
    let mut game = (0_u64, 0_u64, 0_isize);
    let mut callback = (0_u64, 0_u64, 0_isize);
    let verdict = quiet_window(5, || {
        let start = snapshot();
        // Game side, outside the callback: a burst of voices that start
        // at scattered frames, overflow the real-voice cap, get stolen
        // and stopped. None of this is the measured path, and none of it
        // allocates either.
        round += 1;
        for index in 0..40_u64 {
            let mut emitter = Emitter::at([index as f32 - 20.0, 0.0, 4.0]);
            emitter.velocity = [3.0, 0.0, 0.0];
            emitter.reverb_send = 0.3;
            let params = PlayParams::new()
                .bus(effects)
                .pitch(0.8 + index as f32 * 0.02)
                .priority((index % 7) as u8)
                .start(StartTime::AfterFrames(index * 97))
                .emitter(emitter);
            let sound = if index % 3 == 0 { long } else { short };
            if let Some(voice) = audio.play(sound, &params)
                && index % 5 == 0
            {
                audio.stop_at(voice, audio.clock() + 6000 + round, 0.01);
            }
        }
        let between = snapshot();
        for _ in 0..24 {
            renderer.fill(&mut out);
        }
        let end = snapshot();
        let delta = |a: &renew_memory::counters::Snapshot, b: &renew_memory::counters::Snapshot| {
            (
                b.allocations - a.allocations,
                b.deallocations - a.deallocations,
                b.bytes_in_use.cast_signed() - a.bytes_in_use.cast_signed(),
            )
        };
        game = delta(&start, &between);
        callback = delta(&between, &end);
    });
    if let Err(activity) = verdict {
        panic!(
            "the renderer was loud in every window (last: {activity}; game side +{} allocations,              +{} deallocations, {} bytes; callback +{} allocations, +{} deallocations, {} bytes)",
            game.0, game.1, game.2, callback.0, callback.1, callback.2
        );
    }
    assert!(
        out.iter().any(|sample| *sample != 0.0),
        "the gate measured a path that produces no sound, which measures nothing"
    );
    // The handles of everything that finished come back on the game side.
    audio.update();
    assert!(audio.stats().real_voices <= 16);
}
