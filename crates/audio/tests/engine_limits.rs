//! The engine at its edges, judged by numbers: a renderer that has
//! stopped running, handles and buses that belong to someone else,
//! voices nobody can hear, streams that cannot keep up, and a game that
//! forgets to collect what the audio thread hands back.

// A test file: helpers outside `#[test]` functions set scenes up with
// `expect`, and measuring a buffer is arithmetic between sample counts
// and floats throughout.
#![allow(
    clippy::expect_used,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::float_cmp,
    clippy::too_many_lines
)]

use std::f32::consts::{FRAC_1_SQRT_2, TAU};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use renew_audio::analysis::{channel, peak};
use renew_audio::effects::{Biquad, FilterKind};
use renew_audio::{
    AudioEngine, AudioError, AudioEvent, AudioRenderer, BLOCK_FRAMES, BusId, Decoder, Ducking,
    Effect, EngineConfig, FinishReason, Generator, Listener, MAX_BUSES, MAX_SENDS, Marker,
    MemoryDecoder, PlayParams, SoundData, StartTime, engine, wave::WaveError,
};

const RATE: u32 = 48_000;
/// Commands the game side holds back before it refuses new work.
const BACKLOG_LIMIT: usize = 1 << 16;

fn config() -> EngineConfig {
    let mut config = EngineConfig::new(2, RATE);
    config.master_limiter = false;
    config
}

fn sine(frequency: f32, amplitude: f32, frames: usize) -> SoundData {
    let samples = (0..frames)
        .map(|n| amplitude * (TAU * frequency * n as f32 / RATE as f32).sin())
        .collect();
    SoundData::new(1, RATE, samples)
}

fn events(audio: &mut AudioEngine) -> Vec<AudioEvent> {
    audio.update();
    std::iter::from_fn(|| audio.poll_event()).collect()
}

fn finished(events: &[AudioEvent], voice: renew_audio::VoiceHandle) -> Option<FinishReason> {
    events.iter().find_map(|event| match event {
        AudioEvent::VoiceFinished { voice: v, reason } if *v == voice => Some(*reason),
        _ => None,
    })
}

/// Queue cheap commands until `pending_commands` reaches `count`: the
/// renderer is not running, so they wait on the game side.
fn stall_until(audio: &mut AudioEngine, voice: renew_audio::VoiceHandle, count: usize) {
    while audio.pending_commands() < count {
        audio.pause(voice, 0.0);
        audio.resume(voice, 0.0);
    }
}

/// Render and collect until nothing waits on the game side.
fn drain(audio: &mut AudioEngine, renderer: &mut AudioRenderer) {
    while audio.pending_commands() > 0 {
        renderer.advance(BLOCK_FRAMES);
        audio.update();
    }
    renderer.advance(BLOCK_FRAMES);
    audio.update();
}

/// A setting made twice while the renderer is stalled waits once: the
/// second replaces the first.
fn settles(
    audio: &mut AudioEngine,
    what: &str,
    grows: usize,
    mut set: impl FnMut(&mut AudioEngine, bool),
) {
    let before = audio.pending_commands();
    set(audio, false);
    let once = audio.pending_commands();
    assert_eq!(once - before, grows, "{what}: the first setting waits");
    set(audio, true);
    assert_eq!(
        audio.pending_commands(),
        once,
        "{what}: the second replaces it"
    );
}

/// An effect that reports the parameters it was built with, as given.
struct Reporting(Vec<(u32, f32)>);

impl Effect for Reporting {
    fn process(&mut self, _left: &mut [f32], _right: &mut [f32]) {}

    fn set_param(&mut self, _param: u32, _value: f32) {}

    fn params(&self, visit: &mut dyn FnMut(u32, f32)) {
        for (param, value) in &self.0 {
            visit(*param, *value);
        }
    }

    fn reset(&mut self) {}
}

/// Counts its own drops.
struct Counted(Arc<AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// A generator of `length` frames of a constant, that uses the provided
/// `skip` while unheard.
struct Constant {
    left: usize,
    _drops: Counted,
}

impl Generator for Constant {
    fn render(&mut self, out: &mut [f32], _sample_rate: f32) -> bool {
        out.fill(0.25);
        self.left = self.left.saturating_sub(out.len());
        self.left > 0
    }
}

fn constant(frames: usize, drops: &Arc<AtomicUsize>) -> Box<dyn Generator> {
    Box::new(Constant {
        left: frames,
        _drops: Counted(Arc::clone(drops)),
    })
}

/// A decoder over a sound that cannot seek.
struct Unseekable(MemoryDecoder);

impl Decoder for Unseekable {
    fn channels(&self) -> u16 {
        self.0.channels()
    }

    fn sample_rate(&self) -> u32 {
        self.0.sample_rate()
    }

    fn total_frames(&self) -> Option<u64> {
        self.0.total_frames()
    }

    fn read(&mut self, out: &mut [f32]) -> usize {
        self.0.read(out)
    }

    fn seek(&mut self, _frame: u64) -> bool {
        false
    }
}

#[test]
fn every_error_reads_as_a_sentence() {
    let cases = [
        (AudioError::TooManySounds, "every sound slot is in use"),
        (AudioError::TooManyBuses, "every bus slot is in use"),
        (AudioError::UnknownBus, "no such bus"),
        (
            AudioError::TooManyEffects,
            "every effect slot on the bus is in use",
        ),
        (
            AudioError::TooManySends,
            "every send slot on the bus is in use",
        ),
        (
            AudioError::SendCycle,
            "the send would route a bus into itself",
        ),
        (
            AudioError::QueueFull,
            "the audio thread has not run for a long while; new work is refused",
        ),
        (AudioError::EmptySound, "the sound has no playable samples"),
        (
            AudioError::UnsupportedRate,
            "the sample rate is outside 1 kHz..768 kHz",
        ),
        (AudioError::Wave(WaveError::MissingData), "no `data` chunk"),
    ];
    for (error, text) in cases {
        assert_eq!(error.to_string(), text);
    }
}

#[test]
fn a_stalled_renderer_keeps_one_of_each_setting_refuses_new_work_and_recovers() {
    let mut config = config();
    config.command_capacity = 64;
    let (mut audio, mut renderer) = engine(config);
    let sound = audio.load_sound(sine(1000.0, 0.5, 48_000)).expect("loads");
    let fx = audio.create_bus("fx", BusId::MASTER).expect("bus");
    let aux = audio.create_bus("aux", BusId::MASTER).expect("bus");
    let dry = audio.create_bus("dry", BusId::MASTER).expect("bus");
    let slot = audio
        .add_effect(
            fx,
            Box::new(Biquad::new(
                RATE as f32,
                FilterKind::Peaking,
                1000.0,
                1.0,
                0.0,
            )),
        )
        .expect("effect");
    let voice = audio
        .play(sound, &PlayParams::new().looping(true))
        .expect("plays");
    stall_until(&mut audio, voice, 1);

    // Every kind of setting, twice: only the later of each waits.
    settles(&mut audio, "volume", 1, |a, last| {
        a.set_volume(voice, if last { 0.5 } else { 0.1 }, 0.0);
    });
    settles(&mut audio, "pitch", 1, |a, last| {
        a.set_pitch(voice, if last { 1.0 } else { 2.0 }, 0.0);
    });
    settles(&mut audio, "pan", 1, |a, last| {
        a.set_pan(voice, if last { -1.0 } else { 0.5 });
    });
    settles(&mut audio, "looping", 1, |a, last| {
        a.set_looping(voice, last);
    });
    settles(&mut audio, "send", 1, |a, last| {
        a.set_send(voice, aux, if last { 0.0 } else { 0.7 });
    });
    settles(&mut audio, "emitter position", 1, |a, last| {
        a.set_emitter_position(voice, [if last { 0.0 } else { 3.0 }, 0.0, 0.0], [0.0; 3]);
    });
    settles(&mut audio, "occlusion", 1, |a, last| {
        a.set_occlusion(voice, if last { 0.0 } else { 0.5 });
    });
    settles(&mut audio, "low-pass", 1, |a, last| {
        a.set_lowpass(voice, if last { 24_000.0 } else { 200.0 });
    });
    settles(&mut audio, "listener", 1, |a, _| {
        a.set_listener(&Listener::default());
    });
    settles(&mut audio, "reverb bus", 1, |a, last| {
        a.set_reverb_bus((!last).then_some(aux));
    });
    settles(&mut audio, "bus volume", 1, |a, last| {
        a.set_bus_volume(fx, if last { 0.3 } else { 0.2 }, 0.0);
    });
    settles(&mut audio, "duck gain", 1, |a, last| {
        a.set_bus_duck_gain(fx, if last { 1.0 } else { 0.5 }, 0.0);
    });
    settles(&mut audio, "bus pitch", 1, |a, last| {
        a.set_bus_pitch(fx, if last { 1.0 } else { 0.5 }, 0.0);
    });
    settles(&mut audio, "bus pause", 1, |a, last| {
        a.set_bus_paused(fx, !last, 0.0);
    });
    settles(&mut audio, "bus mute", 1, |a, last| {
        a.set_bus_mute(fx, !last);
    });
    // A new send also republishes the processing order: two settings.
    settles(&mut audio, "bus send", 2, |a, last| {
        a.set_bus_send(fx, aux, if last { 0.0 } else { 0.5 })
            .expect("send");
    });
    settles(&mut audio, "ducking", 1, |a, last| {
        a.set_bus_ducking(fx, (!last).then(|| Ducking::keyed_from(aux)));
    });
    settles(&mut audio, "effect parameter", 1, |a, last| {
        a.set_effect_param(fx, slot, Biquad::GAIN_DB, if last { 0.0 } else { 6.0 });
    });
    settles(&mut audio, "bypass", 1, |a, last| {
        a.set_effect_bypass(fx, slot, !last);
    });

    // Once the renderer runs again, the later values are the ones heard:
    // half volume, hard left, natural pitch.
    drain(&mut audio, &mut renderer);
    let out = renderer.render_to_vec(4800);
    let left = channel(&out, 2, 0);
    assert!((peak(&left) - 0.25).abs() < 0.005, "{}", peak(&left));
    assert!(peak(&channel(&out, 2, 1)) < 1e-3);
    assert_eq!(audio.bus_volume(fx), Some(0.3));

    // With 65 536 commands waiting, new work is refused by name and
    // takes nothing with it; settings are still taken.
    stall_until(&mut audio, voice, BACKLOG_LIMIT);
    let handles = audio.stats().active_handles;
    assert_eq!(
        audio.load_sound(sine(500.0, 0.5, 100)),
        Err(AudioError::QueueFull)
    );
    assert!(audio.play(sound, &PlayParams::new()).is_none());
    let drops = Arc::new(AtomicUsize::new(0));
    assert!(
        audio
            .play_generator(constant(100, &drops), &PlayParams::new())
            .is_none()
    );
    assert_eq!(
        drops.load(Ordering::Relaxed),
        1,
        "the refused generator is freed here"
    );
    assert_eq!(audio.stats().active_handles, handles);
    let refused = audio.add_effect(aux, Box::new(Reporting(Vec::new())));
    assert_eq!(refused.err(), Some(AudioError::QueueFull));
    audio.set_bus_volume(fx, 0.7, 0.0);
    assert_eq!(audio.bus_volume(fx), Some(0.7));

    // Four times as many, and settings are refused too: what the game
    // side remembers stays what the renderer will be told.
    stall_until(&mut audio, voice, BACKLOG_LIMIT * 4);
    audio.set_bus_volume(fx, 0.1, 0.0);
    assert_eq!(audio.bus_volume(fx), Some(0.7));
    assert_eq!(
        audio.create_bus("late", BusId::MASTER),
        Err(AudioError::QueueFull)
    );
    assert_eq!(audio.bus_count(), 4);
    assert_eq!(
        audio.set_bus_send(aux, dry, 0.5),
        Err(AudioError::QueueFull)
    );
    assert_eq!(audio.set_bus_send(fx, aux, 0.9), Err(AudioError::QueueFull));
    audio.set_effect_param(fx, slot, Biquad::GAIN_DB, 12.0);
    audio.remove_effect(fx, slot);
    let gain = |audio: &AudioEngine| {
        audio
            .capture_snapshot()
            .effect_params
            .iter()
            .find(|entry| entry.0 == fx && entry.1 == slot && entry.2 == Biquad::GAIN_DB)
            .map(|entry| entry.3)
    };
    assert_eq!(
        gain(&audio),
        Some(0.0),
        "the refused value and removal are not recorded"
    );

    drain(&mut audio, &mut renderer);
    // The refused send left no route behind: the reverse is no cycle.
    assert_eq!(audio.set_bus_send(dry, aux, 0.5), Ok(()));
    assert!(audio.load_sound(sine(500.0, 0.5, 100)).is_ok());
    assert!(audio.play(sound, &PlayParams::new()).is_some());
}

#[test]
fn buses_that_do_not_exist_here_are_refused_and_change_nothing() {
    let (mut other, _other_renderer) = engine(config());
    for name in ["a", "b", "c"] {
        other.create_bus(name, BusId::MASTER).expect("bus");
    }
    let foreign = other.bus_at(3).expect("a bus of the other engine");

    let mut config = config();
    config.command_capacity = 64;
    let (mut audio, _renderer) = engine(config);
    let sound = audio.load_sound(sine(1000.0, 0.5, 4800)).expect("loads");
    let voice = audio.play(sound, &PlayParams::new()).expect("plays");
    stall_until(&mut audio, voice, 1);
    let waiting = audio.pending_commands();

    assert_eq!(audio.create_bus("x", foreign), Err(AudioError::UnknownBus));
    assert_eq!(
        audio.set_bus_send(foreign, BusId::MASTER, 1.0),
        Err(AudioError::UnknownBus)
    );
    let refused = audio.add_effect(foreign, Box::new(Reporting(Vec::new())));
    assert_eq!(refused.err(), Some(AudioError::UnknownBus));
    audio.set_bus_paused(foreign, true, 0.0);
    audio.stop_bus(foreign, 0.0);
    audio.set_bus_mute(foreign, true);
    audio.set_bus_solo(foreign, true);
    audio.set_bus_ducking(foreign, None);
    audio.set_bus_ducking(BusId::MASTER, Some(Ducking::keyed_from(foreign)));
    audio.set_reverb_bus(Some(foreign));
    assert_eq!(audio.pending_commands(), waiting, "nothing was sent");
    assert_eq!(audio.bus_clock(foreign), 0);
    assert_eq!(audio.bus_count(), 1);
}

#[test]
fn a_voice_sent_to_a_bus_that_does_not_exist_here_plays_on_the_master() {
    let (mut other, _other_renderer) = engine(config());
    other.create_bus("a", BusId::MASTER).expect("bus");
    let foreign = other.bus_at(1).expect("a bus of the other engine");
    let (mut audio, mut renderer) = engine(config());
    let sound = audio.load_sound(sine(1000.0, 0.5, 4800)).expect("loads");
    audio
        .play(sound, &PlayParams::new().bus(foreign).pan(-1.0))
        .expect("plays");
    let left = channel(&renderer.render_to_vec(2400), 2, 0);
    assert!((peak(&left) - 0.5).abs() < 1e-3, "{}", peak(&left));
    assert!(audio.meter(BusId::MASTER).peak[0] > 0.49);
}

#[test]
fn a_stream_whose_looping_is_turned_off_at_a_waiting_wrap_plays_on_to_its_end() {
    let samples: Vec<f32> = (0..1000).map(|n| 0.1 + 0.0005 * n as f32).collect();
    let sound = Arc::new(SoundData::new(1, RATE, samples));
    let (mut audio, mut renderer) = engine(config());
    let voice = audio
        .play_stream(
            Box::new(MemoryDecoder::new(sound)),
            &PlayParams::new().pan(-1.0).looping(true).loop_region(0, 2),
        )
        .expect("plays");
    // A wrap is owed and cannot be described yet; then looping goes off.
    audio.update();
    audio.update();
    audio.set_looping(voice, false);
    audio.update();
    let mut left = Vec::new();
    for _ in 0..100 {
        audio.update();
        left.extend(channel(&renderer.render_to_vec(BLOCK_FRAMES), 2, 0));
    }
    // What was decoded ahead plays out, then the rest of the source
    // from the region's end, in order, to the last frame.
    let tail_start = left
        .iter()
        .position(|s| (s - 0.101).abs() < 1e-6)
        .expect("plays past the region");
    for (k, sample) in left[tail_start..tail_start + 998].iter().enumerate() {
        let want = 0.1 + 0.0005 * (k + 2) as f32;
        assert!((sample - want).abs() < 1e-5, "{k}: {sample} for {want}");
    }
    assert!(left[tail_start + 998..].iter().all(|s| *s == 0.0));
    assert_eq!(
        finished(&events(&mut audio), voice),
        Some(FinishReason::Ended)
    );
}

#[test]
fn a_voice_moved_out_of_hearing_while_fading_to_a_pause_holds_there() {
    let mut config = config();
    config.max_real_voices = 1;
    let (mut audio, mut renderer) = engine(config);
    let sound = audio.load_sound(sine(1000.0, 0.5, 48_000)).expect("loads");
    let fading = audio.play(sound, &PlayParams::new()).expect("plays");
    let _ = renderer.render_to_vec(BLOCK_FRAMES * 2);
    audio.pause(fading, 0.1);
    let _ = renderer.render_to_vec(BLOCK_FRAMES);
    let loud = audio.load_sound(sine(200.0, 0.5, 48_000)).expect("loads");
    audio
        .play(loud, &PlayParams::new().priority(255))
        .expect("plays");
    let _ = renderer.render_to_vec(9_600);
    audio.update();
    assert!(audio.is_active(fading));
    assert_eq!(
        audio.stats().virtual_voices,
        0,
        "paused, so not even unheard"
    );
    let held = audio.position(fading);
    let _ = renderer.render_to_vec(4_800);
    audio.update();
    assert_eq!(audio.position(fading), held);
}

#[test]
fn the_bus_table_and_each_bus_s_sends_are_bounded() {
    let (mut audio, _renderer) = engine(config());
    let mut buses = Vec::new();
    while audio.bus_count() < MAX_BUSES {
        buses.push(audio.create_bus("bus", BusId::MASTER).expect("bus"));
    }
    assert_eq!(
        audio.create_bus("one more", BusId::MASTER),
        Err(AudioError::TooManyBuses)
    );
    for target in &buses[1..=MAX_SENDS] {
        audio.set_bus_send(buses[0], *target, 0.5).expect("send");
    }
    assert_eq!(
        audio.set_bus_send(buses[0], buses[MAX_SENDS + 1], 0.5),
        Err(AudioError::TooManySends)
    );
    // Changing the gain of a send it already has is not one more.
    assert_eq!(audio.set_bus_send(buses[0], buses[1], 0.25), Ok(()));
}

#[test]
fn an_effect_s_parameters_are_remembered_once_each_and_only_as_numbers() {
    let (mut audio, _renderer) = engine(config());
    let slot = audio
        .add_effect(
            BusId::MASTER,
            Box::new(Reporting(vec![(1, 0.3), (1, 0.9), (2, f32::NAN), (4, 0.5)])),
        )
        .expect("effect");
    let mut remembered: Vec<(u32, f32)> = audio
        .capture_snapshot()
        .effect_params
        .iter()
        .filter(|entry| entry.0 == BusId::MASTER && entry.1 == slot)
        .map(|entry| (entry.2, entry.3))
        .collect();
    remembered.sort_by_key(|entry| entry.0);
    assert_eq!(remembered, [(1, 0.3), (4, 0.5)]);
}

#[test]
fn events_not_collected_for_a_long_while_keep_the_latest_four_thousand() {
    let (mut audio, mut renderer) = engine(config());
    let mut sound = sine(1000.0, 0.1, 48_000);
    // A marker every eight frames: sixteen to a block.
    sound.markers = (0..6_000)
        .map(|id| Marker {
            frame: u64::from(id) * 8,
            id,
        })
        .collect();
    let sound = audio.load_sound(sound).expect("loads");
    audio.play(sound, &PlayParams::new()).expect("plays");
    for _ in 0..300 {
        renderer.advance(BLOCK_FRAMES);
        audio.update();
    }
    let ids: Vec<u32> = std::iter::from_fn(|| audio.poll_event())
        .filter_map(|event| match event {
            AudioEvent::Marker { id, .. } => Some(id),
            _ => None,
        })
        .collect();
    // 300 blocks crossed some 4800 markers: what is kept is the latest
    // 4096 of them, in order, and the oldest were let go.
    assert_eq!(ids.len(), 4096);
    assert!(ids.windows(2).all(|pair| pair[1] == pair[0] + 1));
    let last = *ids.last().expect("kept");
    assert!((4799..4810).contains(&last), "{last}");
}

#[test]
fn the_renderer_reports_its_configuration_and_the_limiter_s_delay() {
    let mut click = vec![0.0_f32; 4800];
    click[0] = 0.5;
    for limiter in [false, true] {
        let mut config = EngineConfig::new(2, RATE);
        config.master_limiter = limiter;
        let (mut audio, mut renderer) = engine(config);
        assert_eq!(renderer.config().sample_rate, RATE);
        assert_eq!(renderer.config().channels, 2);
        let latency = renderer.latency_frames();
        assert_eq!(latency > 0, limiter);
        let sound = audio
            .load_sound(SoundData::new(1, RATE, click.clone()))
            .expect("loads");
        audio.play(sound, &PlayParams::new()).expect("plays");
        let left = channel(&renderer.render_to_vec(2400), 2, 0);
        let first = left.iter().position(|s| s.abs() > 1e-6);
        // The click arrives exactly as late as the renderer says.
        assert_eq!(first, Some(latency));
        assert!((left[latency] - 0.5 * FRAC_1_SQRT_2).abs() < 1e-4);
    }
}

#[test]
fn a_stream_that_cannot_seek_is_not_started_part_way_and_ignores_a_seek() {
    let tone = Arc::new(sine(440.0, 0.5, 48_000));
    let (mut audio, mut renderer) = engine(config());
    let decoder = Box::new(Unseekable(MemoryDecoder::new(Arc::clone(&tone))));
    assert!(
        audio
            .play_stream(decoder, &PlayParams::new().start_frame(1000))
            .is_none()
    );
    assert_eq!(audio.stats().active_handles, 0);

    let (mut reference, mut reference_renderer) = engine(config());
    let expected = {
        let decoder = Box::new(MemoryDecoder::new(Arc::clone(&tone)));
        reference
            .play_stream(decoder, &PlayParams::new())
            .expect("plays");
        reference_renderer.render_to_vec(9600)
    };
    let decoder = Box::new(Unseekable(MemoryDecoder::new(Arc::clone(&tone))));
    let voice = audio
        .play_stream(decoder, &PlayParams::new())
        .expect("plays");
    let mut out = renderer.render_to_vec(4800);
    audio.seek(voice, 30_000);
    out.extend(renderer.render_to_vec(4800));
    assert_eq!(out, expected, "the stream carried on where it was");
}

#[test]
fn a_stream_looping_a_two_frame_region_keeps_playing_it_exactly() {
    let samples: Vec<f32> = (0..1000).map(|n| 0.1 + 0.0005 * n as f32).collect();
    let sound = Arc::new(SoundData::new(1, RATE, samples));
    let (mut audio, mut renderer) = engine(config());
    let voice = audio
        .play_stream(
            Box::new(MemoryDecoder::new(sound)),
            &PlayParams::new().looping(true).loop_region(0, 2),
        )
        .expect("plays");
    // Every wrap the queue can describe is decoded at once; asked again
    // before any is played, the stream owes the next wrap and waits.
    audio.update();
    audio.update();
    let mut left = Vec::new();
    for _ in 0..80 {
        audio.update();
        left.extend(channel(&renderer.render_to_vec(BLOCK_FRAMES), 2, 0));
    }
    for (n, sample) in left.iter().enumerate() {
        let want = if n % 2 == 0 { 0.1 } else { 0.1005 } * FRAC_1_SQRT_2;
        assert!((sample - want).abs() < 1e-6, "frame {n}: {sample}");
    }
    assert!(audio.is_active(voice));
}

#[test]
fn a_stereo_stream_left_without_updates_runs_dry_into_silence_and_says_so() {
    let frames = 96_000;
    let samples: Vec<f32> = (0..frames * 2)
        .map(|n| if n % 2 == 0 { 0.5 } else { -0.5 })
        .collect();
    let sound = Arc::new(SoundData::new(2, RATE, samples));
    let (mut audio, mut renderer) = engine(config());
    let voice = audio
        .play_stream(Box::new(MemoryDecoder::new(sound)), &PlayParams::new())
        .expect("plays");
    // A quarter of a second is decoded at the start; a second is asked for.
    let out = renderer.render_to_vec(48_000);
    let (left, right) = (channel(&out, 2, 0), channel(&out, 2, 1));
    assert!((left[1000] - 0.5).abs() < 1e-4 && (right[1000] + 0.5).abs() < 1e-4);
    assert!(
        left[24_000..]
            .iter()
            .chain(&right[24_000..])
            .all(|s| *s == 0.0)
    );
    let events = events(&mut audio);
    assert!(events.contains(&AudioEvent::StreamUnderrun { voice }));
}

/// An engine with one real voice, taken by a loud voice that never ends.
fn crowded() -> (AudioEngine, AudioRenderer) {
    let mut config = config();
    config.max_real_voices = 1;
    config.max_voices = 8;
    let (mut audio, renderer) = engine(config);
    let hog = audio.load_sound(sine(200.0, 0.5, 48_000)).expect("loads");
    audio
        .play(hog, &PlayParams::new().priority(255).looping(true))
        .expect("plays");
    (audio, renderer)
}

#[test]
fn an_unheard_voice_stopped_before_its_start_ends_without_ever_beginning() {
    let (mut audio, mut renderer) = crowded();
    let sound = audio.load_sound(sine(1000.0, 0.5, 4800)).expect("loads");
    let voice = audio
        .play(sound, &PlayParams::new().start(StartTime::AtFrame(10_000)))
        .expect("plays");
    audio.stop_at(voice, 2_000, 0.0);
    let _ = renderer.render_to_vec(BLOCK_FRAMES * 2);
    assert!(audio.is_active(voice));
    let _ = renderer.render_to_vec(2_048);
    assert_eq!(
        finished(&events(&mut audio), voice),
        Some(FinishReason::Stopped)
    );
    assert!(audio.clock() < 10_000);
}

#[test]
fn an_unheard_voice_keeps_its_stop_time_and_its_pause() {
    let (mut audio, mut renderer) = crowded();
    let sound = audio.load_sound(sine(1000.0, 0.5, 48_000)).expect("loads");
    let stopping = audio.play(sound, &PlayParams::new()).expect("plays");
    let pausing = audio.play(sound, &PlayParams::new()).expect("plays");
    let _ = renderer.render_to_vec(BLOCK_FRAMES);
    assert_eq!(audio.stats().virtual_voices, 2);
    audio.stop_at(stopping, 1_000, 0.0);
    audio.pause(pausing, 0.01);
    let _ = renderer.render_to_vec(768);
    assert!(
        finished(&events(&mut audio), stopping).is_none(),
        "not before its time"
    );
    let _ = renderer.render_to_vec(2_048);
    assert_eq!(
        finished(&events(&mut audio), stopping),
        Some(FinishReason::Stopped)
    );
    // The paused voice is still there, no longer advancing.
    assert!(audio.is_active(pausing));
    assert_eq!(audio.stats().virtual_voices, 0);
    let held = audio.position(pausing);
    let _ = renderer.render_to_vec(4_800);
    audio.update();
    assert_eq!(audio.position(pausing), held);
    audio.resume(pausing, 0.0);
    let _ = renderer.render_to_vec(BLOCK_FRAMES * 2);
    assert_eq!(audio.stats().virtual_voices, 1);
}

#[test]
fn an_unheard_generator_moves_on_and_ends_on_time() {
    let (mut audio, mut renderer) = crowded();
    let drops = Arc::new(AtomicUsize::new(0));
    let voice = audio
        .play_generator(constant(1_000, &drops), &PlayParams::new())
        .expect("plays");
    let _ = renderer.render_to_vec(768);
    assert!(finished(&events(&mut audio), voice).is_none());
    let _ = renderer.render_to_vec(512);
    assert_eq!(
        finished(&events(&mut audio), voice),
        Some(FinishReason::Ended)
    );
    assert_eq!(
        drops.load(Ordering::Relaxed),
        1,
        "and is freed on this side"
    );
}

#[test]
fn a_loop_region_that_ends_before_the_sound_does_repeats() {
    let (mut audio, mut renderer) = engine(config());
    // A ramp, so every source frame is told apart by its value.
    let ramp: Vec<f32> = (0..48_000).map(|n| n as f32 / 48_000.0).collect();
    let sound = audio
        .load_sound(SoundData::new(1, RATE, ramp))
        .expect("loads");
    let voice = audio
        .play(
            sound,
            &PlayParams::new().pan(-1.0).loop_region(1_000, 1_100),
        )
        .expect("plays");
    let left = channel(&renderer.render_to_vec(4_800), 2, 0);
    // The intro once, then frames 1000..1100 over and over.
    assert!((left[999] - 999.0 / 48_000.0).abs() < 1e-6);
    for (n, sample) in left.iter().enumerate().skip(1_000) {
        let frame = 1_000 + (n - 1_000) % 100;
        assert!(
            (sample - frame as f32 / 48_000.0).abs() < 1e-6,
            "frame {n}: {sample}"
        );
    }
    let looped = events(&mut audio)
        .iter()
        .filter(|event| **event == AudioEvent::Looped { voice })
        .count();
    assert!(looped >= 30, "{looped}");
}

#[test]
fn a_looping_voice_moved_out_of_hearing_mid_loop_stays_inside_its_loop() {
    let mut config = config();
    config.max_real_voices = 1;
    let (mut audio, mut renderer) = engine(config);
    let sound = audio.load_sound(sine(300.0, 0.5, 48_000)).expect("loads");
    // An eight-frame loop read at 1.5: the reader is always further ahead
    // than the loop is long.
    let looping = audio
        .play(
            sound,
            &PlayParams::new()
                .looping(true)
                .loop_region(1_000, 1_008)
                .pitch(1.5)
                .start_frame(1_000),
        )
        .expect("plays");
    let _ = renderer.render_to_vec(BLOCK_FRAMES * 4);
    let loud = audio.load_sound(sine(200.0, 0.5, 4_800)).expect("loads");
    audio
        .play(loud, &PlayParams::new().priority(255))
        .expect("plays");
    for _ in 0..8 {
        let _ = renderer.render_to_vec(BLOCK_FRAMES);
        audio.update();
        assert_eq!(audio.stats().real_voices, 1);
        let position = audio.position(looping).expect("active");
        assert!((1_000..1_008).contains(&position), "{position}");
    }
}

#[test]
fn markers_are_reported_again_on_every_lap_and_after_a_voice_is_heard_again() {
    let (mut audio, mut renderer) = engine(config());
    let mut lap = sine(1000.0, 0.1, 4_800);
    lap.markers = vec![Marker { frame: 100, id: 1 }];
    let lap = audio.load_sound(lap).expect("loads");
    audio
        .play(lap, &PlayParams::new().looping(true))
        .expect("plays");
    let _ = renderer.render_to_vec(4_800 * 3);
    let laps = events(&mut audio)
        .iter()
        .filter(|event| matches!(event, AudioEvent::Marker { id: 1, .. }))
        .count();
    assert_eq!(laps, 3);

    // Heard, then not, then heard again. Unheard voices raise no marker
    // events (the README says so); once heard again, the next marker is
    // found and reported exactly once.
    let mut config = config();
    config.max_real_voices = 1;
    let (mut audio, mut renderer) = engine(config);
    let mut marked = sine(1000.0, 0.1, 48_000);
    marked.markers = vec![
        Marker {
            frame: 3_000,
            id: 7,
        },
        Marker {
            frame: 20_000,
            id: 8,
        },
    ];
    let marked = audio.load_sound(marked).expect("loads");
    let quiet = audio.play(marked, &PlayParams::new()).expect("plays");
    let _ = renderer.render_to_vec(1_024);
    let loud = audio.load_sound(sine(200.0, 0.5, 4_800)).expect("loads");
    audio
        .play(loud, &PlayParams::new().priority(255))
        .expect("plays");
    let _ = renderer.render_to_vec(2_048);
    assert!(audio.is_active(quiet));
    let _ = renderer.render_to_vec(24_000);
    let ids: Vec<u32> = events(&mut audio)
        .iter()
        .filter_map(|event| match event {
            AudioEvent::Marker { voice, id } if *voice == quiet => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(ids, [8]);
}

#[test]
fn what_the_game_never_collects_is_held_for_it_up_to_a_bound_and_freed_when_it_does() {
    let mut config = config();
    config.max_voices = 1;
    let (mut audio, mut renderer) = engine(config);
    let drops = Arc::new(AtomicUsize::new(0));
    // Each new generator takes the only voice from the one before.
    for _ in 0..400 {
        audio
            .play_generator(constant(usize::MAX, &drops), &PlayParams::new())
            .expect("steals the voice");
        let _ = renderer.render_to_vec(BLOCK_FRAMES);
    }
    let early = drops.load(Ordering::Relaxed);
    // Most were kept for the game thread; once its queue and the overflow
    // beside it were full, the rest could not wait.
    assert!(early > 0 && early < 399, "{early}");
    for _ in 0..4 {
        audio.update();
        let _ = renderer.render_to_vec(BLOCK_FRAMES);
    }
    audio.update();
    assert_eq!(drops.load(Ordering::Relaxed), 399);
}
