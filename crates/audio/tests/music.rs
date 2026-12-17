//! The music player, checked against the frame it promised.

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

use renew_audio::analysis::{channel, goertzel, peak, rms};
use renew_audio::music::{MusicPlayer, MusicSource, MusicSync, MusicTrack, Transition};
use renew_audio::{
    AudioEngine, AudioRenderer, BusId, Decoder, EngineConfig, MemoryDecoder, PlayParams, SoundData,
    engine,
};

const RATE: u32 = 48_000;
/// 120 beats a minute at 48 kHz.
const BEAT: usize = 24_000;

fn plain() -> (AudioEngine, AudioRenderer) {
    let mut config = EngineConfig::new(1, RATE);
    config.master_limiter = false;
    engine(config)
}

/// Four beats with a click of `level` on each.
fn click_track(level: f32) -> SoundData {
    let mut samples = vec![0.0_f32; BEAT * 4];
    for beat in 0..4 {
        samples[beat * BEAT] = level;
    }
    SoundData::new(2, RATE, samples.iter().flat_map(|s| [*s, *s]).collect())
}

fn tone(frequency: f32, frames: usize) -> SoundData {
    let samples = (0..frames)
        .flat_map(|n| {
            let s = 0.25 * (TAU * frequency * n as f32 / RATE as f32).sin();
            [s, s]
        })
        .collect();
    SoundData::new(2, RATE, samples)
}

/// Render `frames`, updating the game side every 512 frames as a game would.
fn run(
    audio: &mut AudioEngine,
    music: &mut MusicPlayer,
    renderer: &mut AudioRenderer,
    frames: usize,
) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    while out.len() < frames {
        audio.update();
        music.update(audio);
        let take = 512.min(frames - out.len());
        out.extend(renderer.render_to_vec(take));
    }
    out
}

fn clicks(out: &[f32], level: f32) -> Vec<usize> {
    out.iter()
        .enumerate()
        .filter(|(_, s)| (s.abs() - level).abs() < level * 0.02)
        .map(|(n, _)| n)
        .collect()
}

#[test]
fn a_transition_on_the_bar_and_a_stinger_on_the_beat_land_on_their_frames() {
    let (mut audio, mut renderer) = plain();
    let first = audio.load_sound(click_track(0.5)).expect("loads");
    let second = audio.load_sound(click_track(0.8)).expect("loads");
    let mut one_click = vec![0.0_f32; 2000];
    one_click[0] = 0.1;
    let hit = audio
        .load_sound(SoundData::new(1, RATE, one_click))
        .expect("loads");
    let mut music = MusicPlayer::new(BusId::MASTER);
    let track = |audio: &AudioEngine, sound| {
        MusicTrack::from_sound(audio, sound)
            .expect("known")
            .looping(true)
            .with_tempo(120.0, 4, 0)
    };
    let a = music.add_track(track(&audio, first));
    let b = music.add_track(track(&audio, second));
    assert!(music.play(&mut audio, a, Transition::CUT));
    let start = music.track_start_frame().expect("scheduled") as usize;
    let mut out = run(&mut audio, &mut music, &mut renderer, 30_000);
    // Past the first beat: a stinger asks for the next beat, the switch for the next bar.
    music
        .stinger(
            &mut audio,
            hit,
            MusicSync::NextBeat,
            &PlayParams::new().pan(-1.0),
        )
        .expect("plays");
    assert!(music.play(&mut audio, b, Transition::on_bar(0.0)));
    assert_eq!(music.track_start_frame(), Some((start + 4 * BEAT) as u64));
    // The end of the new track's loop is one more bar on.
    assert_eq!(
        music.next_sync_frame(&audio, MusicSync::TrackEnd),
        (start + 8 * BEAT) as u64
    );
    out.extend(run(&mut audio, &mut music, &mut renderer, 170_000));

    // Track A clicks on its four beats and is gone at the bar line; on
    // beat two the stinger's click lands on the very same frame.
    assert_eq!(clicks(&out, 0.5), [start, start + BEAT, start + 3 * BEAT]);
    assert!(
        (out[start + 2 * BEAT] - 0.55).abs() < 1e-3,
        "{}",
        out[start + 2 * BEAT]
    );
    // Track B enters exactly on that bar line and keeps the grid.
    let b_clicks = clicks(&out, 0.8);
    assert_eq!(
        &b_clicks[..3],
        [start + 4 * BEAT, start + 5 * BEAT, start + 6 * BEAT]
    );
    let beats = music.beat_position(&audio).expect("tempo");
    assert!(beats > 0.0 && beats < 8.0, "{beats}");
}

#[test]
fn stems_start_together_and_fade_independently() {
    let (mut audio, mut renderer) = plain();
    let low = audio.load_sound(tone(400.0, 48_000)).expect("loads");
    let high = Arc::new(tone(1600.0, 48_000));
    let factory = {
        let high = Arc::clone(&high);
        Arc::new(move || Some(Box::new(MemoryDecoder::new(Arc::clone(&high))) as Box<dyn Decoder>))
    };
    let mut music = MusicPlayer::new(BusId::MASTER);
    let track = MusicTrack::from_sound(&audio, low)
        .expect("known")
        .looping(true)
        .with_stem(MusicSource::Stream(factory), 1.0);
    let id = music.add_track(track);
    assert!(music.play(&mut audio, id, Transition::CUT));
    let start = music.track_start_frame().expect("scheduled") as usize;
    let out = run(&mut audio, &mut music, &mut renderer, 48_000);
    assert!(peak(&out[..start]) == 0.0 && out[start + 30].abs() > 0.0);
    let both = &out[start + 4800..];
    assert!((goertzel(both, RATE as f32, 400.0) - 0.25).abs() < 0.01);
    assert!((goertzel(both, RATE as f32, 1600.0) - 0.25).abs() < 0.01);

    music.set_stem_volume(&mut audio, 1, 0.0, 0.1);
    let out = run(&mut audio, &mut music, &mut renderer, 48_000);
    let after = &out[24_000..];
    assert!((goertzel(after, RATE as f32, 400.0) - 0.25).abs() < 0.01);
    assert!(goertzel(after, RATE as f32, 1600.0) < 1e-3);
}

#[test]
fn a_playlist_crossfades_from_one_track_into_the_next_without_a_dip() {
    let (mut audio, mut renderer) = plain();
    let one = audio.load_sound(tone(400.0, 48_000)).expect("loads");
    let two = audio.load_sound(tone(1600.0, 48_000)).expect("loads");
    let mut music = MusicPlayer::new(BusId::MASTER);
    let a = music.add_track(MusicTrack::from_sound(&audio, one).expect("known"));
    let b = music.add_track(MusicTrack::from_sound(&audio, two).expect("known"));
    music.play_playlist(&mut audio, &[a, b], false, 0.2);
    let start = music.track_start_frame().expect("scheduled") as usize;
    let out = run(&mut audio, &mut music, &mut renderer, 120_000);
    let stereo_gain = 1.0; // a stereo source at the centre passes whole
    let level = 0.25 * stereo_gain;
    // First track alone, then both across the fade, then the second alone.
    let alone = &out[start + 9600..start + 19_200];
    assert!((goertzel(alone, RATE as f32, 400.0) - level).abs() < 0.01);
    assert!(goertzel(alone, RATE as f32, 1600.0) < 1e-3);
    // The second starts a cross-fade before the first ends...
    let second_start = start + 48_000 - 9600;
    assert_eq!(music.current(), Some(b));
    let middle = &out[second_start + 3840..second_start + 5760];
    // ...and with equal-power curves the level holds through the middle.
    let expected = level * std::f32::consts::FRAC_1_SQRT_2;
    assert!(
        (rms(middle) - expected).abs() < expected * 0.1,
        "{}",
        rms(middle)
    );
    let later = &out[second_start + 19_200..second_start + 38_400];
    assert!((goertzel(later, RATE as f32, 1600.0) - level).abs() < 0.01);
    assert!(goertzel(later, RATE as f32, 400.0) < 1e-3);
    // And after the last track, silence.
    assert_eq!(peak(&out[second_start + 48_200..]), 0.0);
    let _ = channel(&out, 1, 0);
}

#[test]
fn a_track_over_a_stream_plays_at_the_rate_and_length_it_was_given() {
    let (mut audio, mut renderer) = plain();
    let source = Arc::new(tone(1000.0, 24_000));
    let factory: renew_audio::music::DecoderFactory = {
        let source = Arc::clone(&source);
        Arc::new(
            move || Some(Box::new(MemoryDecoder::new(Arc::clone(&source))) as Box<dyn Decoder>),
        )
    };
    let mut music = MusicPlayer::new(BusId::MASTER);
    assert_eq!(music.bus(), BusId::MASTER);
    let id = music.add_track(MusicTrack::from_stream(factory, RATE, Some(24_000)));
    let track = music.track(id).expect("added");
    assert_eq!(
        (track.sample_rate, track.length_frames),
        (RATE, Some(24_000))
    );
    assert_eq!(track.stems.len(), 1);
    assert!(!track.looping && track.tempo.is_none());

    let fade = Transition::crossfade(0.25);
    assert_eq!(
        (fade.sync, fade.fade_out, fade.fade_in),
        (MusicSync::Immediate, 0.25, 0.25)
    );
    assert!(music.play(&mut audio, id, Transition::CUT));
    let start = music.track_start_frame().expect("scheduled") as usize;
    let out = run(&mut audio, &mut music, &mut renderer, 48_000);
    let playing = &out[start + 4800..start + 19_200];
    assert!((goertzel(playing, RATE as f32, 1000.0) - 0.25).abs() < 0.01);
    // Half a second long, then silence.
    assert_eq!(peak(&out[start + 24_200..]), 0.0);
}

#[test]
fn without_a_tempo_a_beat_or_bar_is_now_and_a_stinger_keeps_its_own_bus() {
    let (mut audio, mut renderer) = plain();
    let stings = audio.create_bus("stings", BusId::MASTER).expect("bus");
    let bed = audio.load_sound(tone(400.0, 96_000)).expect("loads");
    let hit = audio.load_sound(click_track(0.5)).expect("loads");
    let mut music = MusicPlayer::new(BusId::MASTER);
    let id = music.add_track(MusicTrack::from_sound(&audio, bed).expect("known"));
    assert!(music.play(&mut audio, id, Transition::CUT));
    let _ = run(&mut audio, &mut music, &mut renderer, 4_800);
    let now = music.next_sync_frame(&audio, MusicSync::Immediate);
    assert_eq!(music.next_sync_frame(&audio, MusicSync::NextBeat), now);
    assert_eq!(music.next_sync_frame(&audio, MusicSync::NextBar), now);

    let voice = music
        .stinger(
            &mut audio,
            hit,
            MusicSync::NextBeat,
            &PlayParams::new().bus(stings),
        )
        .expect("plays");
    let _ = run(&mut audio, &mut music, &mut renderer, 9_600);
    assert!(audio.is_active(voice));
    // It went where it was sent, not to the music's bus alone.
    assert!(audio.meter(stings).peak[0] > 0.4);
}

#[test]
fn pausing_stopping_and_a_playlist_of_unknown_tracks_leave_the_player_consistent() {
    let (mut audio, mut renderer) = plain();
    let mut music = MusicPlayer::new(BusId::MASTER);
    // Stopping with nothing playing is nothing.
    music.stop(&mut audio, 0.1);
    assert_eq!(music.current(), None);
    assert!(!music.is_paused());
    music.pause(&mut audio, 0.0);
    assert!(music.is_paused());
    music.resume(&mut audio, 0.0);
    assert!(!music.is_paused());

    // A track id from another player names nothing here.
    let mut other = MusicPlayer::new(BusId::MASTER);
    let sound = audio.load_sound(tone(400.0, 4_800)).expect("loads");
    for _ in 0..3 {
        other.add_track(MusicTrack::from_sound(&audio, sound).expect("known"));
    }
    let stranger = other.add_track(MusicTrack::from_sound(&audio, sound).expect("known"));
    assert!(!music.play(&mut audio, stranger, Transition::CUT));
    music.play_playlist(&mut audio, &[stranger], false, 0.0);
    let out = run(&mut audio, &mut music, &mut renderer, 4_800);
    assert_eq!(music.current(), None);
    assert_eq!(peak(&out), 0.0);
}
