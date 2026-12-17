//! Regression tests for defects found in the second review: each one
//! renders the scenario that was wrong, through the offline renderer, and
//! measures that it no longer is.

// A test file: measuring a buffer is arithmetic between sample counts
// and floats throughout, and set-up outside `#[test]` uses `expect`.
#![allow(
    clippy::expect_used,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::float_cmp,
    clippy::too_many_lines,
    clippy::similar_names
)]

use std::f32::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use renew_audio::analysis::{channel, goertzel, max_step};
use renew_audio::effects::{Biquad, EqBand, FilterKind, ParametricEq};
use renew_audio::generators::Tone;
use renew_audio::music::{MusicPlayer, MusicTrack};
use renew_audio::synth::{Adsr, FnGenerator, Generator, Waveform};
use renew_audio::{
    AudioEngine, AudioEvent, AudioRenderer, BusId, EngineConfig, MemoryDecoder, PlayParams,
    Snapshot, SoundData, engine,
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

// ---- N1 ----------------------------------------------------------------

#[test]
fn a_voice_unheard_from_its_start_comes_in_without_a_step() {
    let mut config = EngineConfig::new(2, RATE);
    config.master_limiter = false;
    config.max_real_voices = 1;
    let (mut audio, mut renderer) = engine(config);
    // A full-level loop that has to wait, unheard, behind something more
    // important for a tenth of a second, and is then promoted.
    let level = audio.load_sound(steady(0.8, 48_000)).expect("loads");
    let blocker = audio.load_sound(steady(0.0, 4800)).expect("loads");
    audio
        .play(blocker, &PlayParams::new().priority(200))
        .expect("plays");
    audio
        .play(
            level,
            &PlayParams::new().priority(10).pan(-1.0).looping(true),
        )
        .expect("plays");
    let out = left(&renderer.render_to_vec(14_400));
    assert_eq!(out[1000], 0.0, "unheard while it waits");
    assert!((out[14_000] - 0.8).abs() < 1.0e-4, "then heard in full");
    // Coming in mid-content, it ramps from silence over a block: 0.8/128
    // a frame, never the 0.8 step of opening at its level.
    assert!(max_step(&out) < 0.01, "step {}", max_step(&out));

    // A voice that has not reached its start when it is promoted opens at
    // its level, as any start does: nothing is faded that need not be.
    let (mut audio, mut renderer) = plain();
    let late = audio.load_sound(steady(0.8, 4800)).expect("loads");
    audio
        .play(
            late,
            &PlayParams::new()
                .pan(-1.0)
                .start(renew_audio::StartTime::AtFrame(1000)),
        )
        .expect("plays");
    let out = left(&renderer.render_to_vec(2048));
    assert_eq!(out[999], 0.0);
    assert_eq!(out[1000], 0.8);
}

// ---- N2 ----------------------------------------------------------------

fn no_subnormal(out: &[f32]) -> Option<(usize, f32)> {
    out.iter()
        .enumerate()
        .find(|(_, sample)| **sample != 0.0 && !sample.is_normal())
        .map(|(index, sample)| (index, *sample))
}

#[test]
fn nothing_subnormal_reaches_the_device_buffer() {
    // Sixteen percussive tones (sustain zero) held open for half a
    // minute: the ordinary way an envelope decays into subnormals.
    let (mut audio, mut renderer) = engine(EngineConfig::new(2, RATE));
    for index in 0..16 {
        let tone = Tone::new(
            Waveform::Sine,
            220.0 + 55.0 * index as f32,
            30.0,
            Adsr::new(0.001, 0.05, 0.0, 0.1),
            0.05,
        );
        audio
            .play_generator(Box::new(tone), &PlayParams::new())
            .expect("plays");
    }
    let out = renderer.render_to_vec(96_000);
    assert_eq!(no_subnormal(&out), None, "percussive tones");

    // A generator the crate did not write, emitting numbers far below
    // anything audible, some of them subnormal.
    let (mut audio, mut renderer) = engine(EngineConfig::new(2, RATE));
    let mut n = 0_u32;
    let faint = FnGenerator::new(1, move |out: &mut [f32], _rate| {
        for sample in out {
            n = n.wrapping_add(1);
            *sample = if n.is_multiple_of(2) {
                1.0e-40
            } else {
                -3.0e-36
            };
        }
        true
    });
    audio
        .play_generator(Box::new(faint), &PlayParams::new().volume(0.7))
        .expect("plays");
    let out = renderer.render_to_vec(9600);
    assert_eq!(no_subnormal(&out), None, "a faint generator");
}

// ---- N3 (M8 residual) --------------------------------------------------

#[test]
fn a_snapshot_glides_every_parameter_however_many_it_moves() {
    let (mut audio, mut renderer) = plain();
    let bus = audio.create_bus("world", BusId::MASTER).expect("bus");
    // Fifteen narrow bands high above the tone, and one at the tone.
    let mut bands: Vec<EqBand> = (0..15)
        .map(|band| EqBand {
            kind: FilterKind::Peaking,
            frequency: 8000.0 + 600.0 * band as f32,
            q: 4.0,
            gain_db: 0.0,
        })
        .collect();
    bands.push(EqBand {
        kind: FilterKind::Peaking,
        frequency: 1600.0,
        q: 1.0,
        gain_db: 0.0,
    });
    let eq = ParametricEq::new(RATE as f32, &bands);
    let slot = audio.add_effect(bus, Box::new(eq)).expect("slot");
    // The snapshot moves 45 parameters that do not touch the tone, and
    // then — last — the one that does.
    let mut muffled = Snapshot::new();
    for band in 0..15_u32 {
        let id = |param: u32| band * 4 + param;
        muffled = muffled
            .effect_param(
                bus,
                slot,
                id(Biquad::FREQUENCY),
                (8000.0 + 600.0 * band as f32) * 1.02,
            )
            .effect_param(bus, slot, id(Biquad::Q), 3.0)
            .effect_param(bus, slot, id(Biquad::GAIN_DB), -1.0);
    }
    muffled = muffled.effect_param(bus, slot, 15 * 4 + Biquad::GAIN_DB, -40.0);
    let tone = audio.load_sound(sine(1600.0, 0.5, 480_000)).expect("loads");
    audio
        .play(tone, &PlayParams::new().bus(bus).pan(-1.0))
        .expect("plays");
    let level = |renderer: &mut AudioRenderer| {
        goertzel(&left(&renderer.render_to_vec(2400)), RATE as f32, 1600.0)
    };
    let _ = renderer.render_to_vec(4800);
    let before = level(&mut renderer);
    audio.apply_snapshot(&muffled, 2.0);
    // A tenth of the way through, the band is a tenth of the way down
    // (-4 dB): it glides, it does not jump to -40 dB.
    let _ = renderer.render_to_vec(7200);
    let early = level(&mut renderer);
    assert!(
        early > before * 0.45 && early < before * 0.85,
        "after 0.2 s: {early} of {before}"
    );
    let _ = renderer.render_to_vec(96_000);
    let end = level(&mut renderer);
    assert!(end < before * 0.03, "after 2.2 s: {end} of {before}");
}

/// An effect that states no ranges and records every value it is given.
struct Probe(Arc<Vec<AtomicU32>>);

impl renew_audio::effects::Effect for Probe {
    fn process(&mut self, _left: &mut [f32], _right: &mut [f32]) {}
    fn set_param(&mut self, param: u32, value: f32) {
        if let Some(cell) = self.0.get(param as usize) {
            cell.store(value.to_bits(), Ordering::Relaxed);
        }
    }
    fn params(&self, visit: &mut dyn FnMut(u32, f32)) {
        for param in 0..self.0.len() as u32 {
            visit(param, 0.0);
        }
    }
    fn reset(&mut self) {}
}

#[test]
fn an_effect_with_no_ranges_glides_every_parameter_too() {
    let (mut audio, mut renderer) = plain();
    let bus = audio.create_bus("fx", BusId::MASTER).expect("bus");
    let cells: Arc<Vec<AtomicU32>> = Arc::new((0..60).map(|_| AtomicU32::new(0)).collect());
    let slot = audio
        .add_effect(bus, Box::new(Probe(Arc::clone(&cells))))
        .expect("slot");
    let mut target = Snapshot::new();
    for param in 0..60 {
        target = target.effect_param(bus, slot, param, 1.0);
    }
    audio.apply_snapshot(&target, 1.0);
    let _ = renderer.render_to_vec(4800);
    for (param, cell) in cells.iter().enumerate() {
        let value = f32::from_bits(cell.load(Ordering::Relaxed));
        assert!(
            (0.05..0.15).contains(&value),
            "parameter {param} after a tenth of the glide: {value}"
        );
    }
    let _ = renderer.render_to_vec(48_000);
    assert!(
        cells
            .iter()
            .all(|cell| f32::from_bits(cell.load(Ordering::Relaxed)) == 1.0)
    );
}

// ---- N4 ----------------------------------------------------------------

/// A generator that counts the frames it is asked to render and to skip.
struct Counting {
    rendered: Arc<AtomicU64>,
    skipped: Arc<AtomicU64>,
}

impl Generator for Counting {
    fn render(&mut self, out: &mut [f32], _rate: f32) -> bool {
        out.fill(0.1);
        self.rendered.fetch_add(out.len() as u64, Ordering::Relaxed);
        true
    }
    fn skip(&mut self, frames: usize, _rate: f32, _scratch: &mut [f32]) -> bool {
        self.skipped.fetch_add(frames as u64, Ordering::Relaxed);
        true
    }
}

#[test]
fn an_unheard_generator_is_skipped_not_rendered() {
    let mut config = EngineConfig::new(2, RATE);
    config.master_limiter = false;
    config.max_real_voices = 1;
    let (mut audio, mut renderer) = engine(config);
    let bed = audio.load_sound(steady(0.1, 96_000)).expect("loads");
    audio
        .play(bed, &PlayParams::new().priority(200))
        .expect("plays");
    let rendered = Arc::new(AtomicU64::new(0));
    let skipped = Arc::new(AtomicU64::new(0));
    let counting = Counting {
        rendered: Arc::clone(&rendered),
        skipped: Arc::clone(&skipped),
    };
    audio
        .play_generator(Box::new(counting), &PlayParams::new().priority(10))
        .expect("plays");
    let _ = renderer.render_to_vec(48_000);
    assert_eq!(
        rendered.load(Ordering::Relaxed),
        0,
        "never rendered unheard"
    );
    let skipped = skipped.load(Ordering::Relaxed);
    assert!(
        (47_800..=48_000).contains(&skipped),
        "{skipped} frames skipped"
    );

    // The built-in note walks its envelope unheard and ends on time.
    let tone = Tone::new(
        Waveform::Sine,
        3000.0,
        0.1,
        Adsr::new(0.002, 0.02, 0.7, 0.02),
        0.5,
    );
    let blip = audio
        .play_generator(Box::new(tone), &PlayParams::new().priority(10))
        .expect("plays");
    let _ = renderer.render_to_vec(9600);
    audio.update();
    assert!(!audio.is_active(blip), "a 0.12 s note is over after 0.2 s");
}

// ---- N5 ----------------------------------------------------------------

#[test]
fn a_paused_voice_is_not_taken_for_a_silent_one_when_handles_run_out() {
    let mut config = EngineConfig::new(2, RATE);
    config.master_limiter = false;
    config.max_voices = 8;
    let (mut audio, mut renderer) = engine(config);
    let sound = audio.load_sound(sine(440.0, 0.5, 480_000)).expect("loads");
    let quiet: Vec<_> = (0..7)
        .map(|_| {
            audio
                .play(sound, &PlayParams::new().looping(true).volume(0.05))
                .expect("plays")
        })
        .collect();
    let dialogue = audio
        .play(sound, &PlayParams::new().looping(true))
        .expect("plays");
    let _ = renderer.render_to_vec(4800);
    audio.pause(dialogue, 0.01);
    let _ = renderer.render_to_vec(4800);
    audio.update();
    audio
        .play(sound, &PlayParams::new().volume(0.05))
        .expect("steals a handle");
    assert!(
        audio.is_active(dialogue),
        "the paused full-level voice is kept"
    );
    assert_eq!(quiet.iter().filter(|v| !audio.is_active(**v)).count(), 1);

    // The same when it is the bus that is paused, for a menu.
    let mut config = EngineConfig::new(2, RATE);
    config.max_voices = 2;
    let (mut audio, mut renderer) = engine(config);
    let sound = audio.load_sound(sine(440.0, 0.5, 480_000)).expect("loads");
    let sfx = audio.create_bus("sfx", BusId::MASTER).expect("bus");
    let ui = audio.create_bus("ui", BusId::MASTER).expect("bus");
    let ambience = audio
        .play(sound, &PlayParams::new().bus(sfx).looping(true))
        .expect("plays");
    let click = audio
        .play(sound, &PlayParams::new().bus(ui).volume(0.05))
        .expect("plays");
    let _ = renderer.render_to_vec(4800);
    audio.set_bus_paused(sfx, true, 0.01);
    let _ = renderer.render_to_vec(4800);
    audio.update();
    audio
        .play(sound, &PlayParams::new().bus(ui).volume(0.05))
        .expect("steals a handle");
    assert!(audio.is_active(ambience), "the held ambience is kept");
    assert!(!audio.is_active(click), "the quiet click is taken");
}

// ---- N6 ----------------------------------------------------------------

#[test]
fn a_note_longer_than_a_float_can_count_still_releases() {
    // 22 s at 768 kHz is 2^24 frames and more: a float counter stops there.
    let rate = 768_000.0;
    let mut tone = Tone::new(
        Waveform::Square,
        440.0,
        22.0,
        Adsr::new(0.001, 0.01, 0.5, 0.01),
        0.5,
    );
    let mut buffer = vec![0.0_f32; 65_536];
    let mut frames = 0_u64;
    loop {
        let more = tone.render(&mut buffer, rate);
        frames += buffer.len() as u64;
        if !more {
            break;
        }
        assert!(
            frames < 23 * 768_000,
            "still sounding after {frames} frames"
        );
    }
    assert!(frames >= 22 * 768_000, "released early, by {frames}");
}

// ---- N7 ----------------------------------------------------------------

#[test]
fn a_playlist_cross_fade_as_long_as_its_tracks_does_not_change_track_every_update() {
    for crossfade in [1.0, 2.0, 3.0] {
        let (mut audio, mut renderer) = plain();
        let bus = audio.create_bus("music", BusId::MASTER).expect("bus");
        let mut player = MusicPlayer::new(bus);
        let a = audio.load_sound(sine(220.0, 0.2, 96_000)).expect("loads");
        let b = audio.load_sound(sine(330.0, 0.2, 96_000)).expect("loads");
        let a = player.add_track(MusicTrack::from_sound(&audio, a).expect("track"));
        let b = player.add_track(MusicTrack::from_sound(&audio, b).expect("track"));
        player.play_playlist(&mut audio, &[a, b], true, crossfade);
        let mut changes = 0;
        let mut current = player.current();
        for _ in 0..300 {
            let _ = renderer.render_to_vec(480);
            audio.update();
            player.update(&mut audio);
            if player.current() != current {
                changes += 1;
                current = player.current();
            }
        }
        // Two-second tracks over three seconds: a cross-fade is at most a
        // second (half a track), so two or three hand-overs, not 300.
        assert!(
            (1..=3).contains(&changes),
            "cross-fade {crossfade} s: {changes} changes"
        );
    }
}

// ---- N8 ----------------------------------------------------------------

#[test]
fn a_stream_looping_a_short_region_keeps_its_place() {
    let (mut audio, mut renderer) = plain();
    let data = Arc::new(sine(441.0, 0.2, 48_000));
    let voice = audio
        .play_stream(
            Box::new(MemoryDecoder::new(data)),
            &PlayParams::new().looping(true).loop_region(1000, 1100),
        )
        .expect("plays");
    let mut looped = 0;
    let mut underruns = 0;
    for _ in 0..200 {
        audio.update();
        while let Some(event) = audio.poll_event() {
            match event {
                AudioEvent::Looped { .. } => looped += 1,
                AudioEvent::StreamUnderrun { .. } => underruns += 1,
                _ => {}
            }
        }
        let _ = renderer.render_to_vec(480);
        let position = audio.position(voice).expect("playing");
        assert!(
            position < 1100,
            "a source frame, never past the region: {position}"
        );
    }
    assert_eq!(underruns, 0);
    // One notice per block once looping: 750 blocks in two seconds.
    assert!((700..=750).contains(&looped), "{looped} loop notices");
}

// ---- N10 ---------------------------------------------------------------

#[test]
fn a_game_can_see_that_its_renderer_has_stopped() {
    let (mut audio, mut renderer) = plain();
    let sound = audio.load_sound(sine(440.0, 0.2, 48_000)).expect("loads");
    let voice = audio
        .play(sound, &PlayParams::new().looping(true))
        .expect("plays");
    let _ = renderer.render_to_vec(4800);
    assert_eq!(audio.pending_commands(), 0, "nothing waits in steady state");
    // The device is gone: nothing drives the renderer any more.
    let clock = audio.clock();
    for step in 0..5000 {
        audio.set_pan(voice, (step % 7) as f32 / 7.0);
        audio.set_volume(voice, 0.5, 0.0);
        audio.stop(voice, 0.0);
        audio.update();
    }
    assert_eq!(audio.clock(), clock);
    assert!(audio.pending_commands() > 0, "the backlog shows it");
    // Back again: everything that waited goes across.
    for _ in 0..40 {
        let _ = renderer.render_to_vec(4800);
        audio.update();
    }
    assert_eq!(audio.pending_commands(), 0);
}
