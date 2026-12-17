//! Audio mixing timings: the cost of rendering one 1,024-frame stereo
//! block at 48 kHz (21.3 ms of sound) with 1, 16 and 64 voices playing,
//! offline, with no device.
//!
//! Each voice plays the same one-second looping sound at its own pitch
//! and pan, so every voice resamples and every voice pans: the usual
//! case for effects. The engine's master limiter is on, as it is by
//! default. Divide the time by the voice count for the cost per voice.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use renew_audio::{EngineConfig, PlayParams, SoundData, engine};

const RATE: u32 = 48_000;
const BLOCK: usize = 1024;

/// One second of a soft-edged tone with a little harmonic content.
#[allow(
    clippy::cast_possible_truncation,
    reason = "a sample in [-0.4, 0.4] computed in f64 fits an f32"
)]
fn tone() -> SoundData {
    let samples = (0..RATE)
        .map(|frame| {
            let t = f64::from(frame) / f64::from(RATE);
            let phase = t * 220.0 * core::f64::consts::TAU;
            (phase.sin() * 0.3 + (phase * 2.0).sin() * 0.1) as f32
        })
        .collect();
    SoundData::new(1, RATE, samples)
}

fn audio(c: &mut Criterion) {
    for voices in [1_u16, 16, 64] {
        let mut config = EngineConfig::new(2, RATE);
        config.max_real_voices = 64;
        let (mut audio, mut renderer) = engine(config);
        let sound = audio.load_sound(tone());
        assert!(sound.is_ok(), "the benchmark tone must load");
        let Ok(sound) = sound else {
            return;
        };
        for voice in 0..voices {
            let spread = f32::from(voice) / f32::from(voices.max(2) - 1);
            let params = PlayParams::new()
                .volume(0.2)
                .pan(spread * 2.0 - 1.0)
                .pitch(0.8 + spread * 0.5)
                .looping(true);
            assert!(
                audio.play(sound, &params).is_some(),
                "every benchmark voice must start"
            );
        }
        let mut block = vec![0.0_f32; BLOCK * 2];
        // Two unmeasured blocks: the commands above land at the first
        // block boundary, and the voices are running by the second.
        renderer.fill(&mut block);
        renderer.fill(&mut block);
        c.bench_function(&format!("audio_mix_{voices}_voices_1024_frames"), |b| {
            b.iter(|| {
                renderer.fill(black_box(&mut block));
            });
        });
        audio.update();
    }
}

criterion_group!(benches, audio);
criterion_main!(benches);
