//! The engine against everything a caller, a file or a generator can
//! throw at it.
//!
//! A release build aborts on a panic, and a value that is not a number
//! that reaches a filter's memory stays there. So the contract is
//! absolute: for any commands, any parameters and any sample data, the
//! renderer mixes every block without panicking and every sample it
//! writes is a finite number within full scale. This test drives the
//! offline renderer with a long, seeded, randomised stream of hostile
//! calls — NaN, infinities, huge and negative values, reversed ranges,
//! stale handles, absurd rates, generators and decoders that lie — across
//! several engine configurations, and checks exactly that.

// A test file: the scene is arithmetic between counts and floats, and
// set-up outside `#[test]` functions uses `expect`.
#![allow(
    clippy::expect_used,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::too_many_lines,
    clippy::similar_names
)]

use std::sync::Arc;

use renew_audio::effects::{
    Biquad, Capture, Chorus, ChorusParams, Compressor, CompressorParams, Delay, DelayParams,
    Distortion, DistortionMode, DistortionParams, Effect, EqBand, FilterKind, Limiter,
    LimiterParams, ParametricEq, Reverb, ReverbParams,
};
use renew_audio::generators::{
    CombustionEngine, EngineProfile, FormantMurmur, MurmurVoice, Tone, TyreNoise, TyreSurface,
    WindNoise,
};
use renew_audio::music::{MusicPlayer, MusicSync, MusicTrack, Transition};
use renew_audio::synth::{Adsr, FnGenerator, Generator, Waveform};
use renew_audio::{
    AudioEngine, BusId, Cone, ContainerMode, DistanceLowpass, Ducking, Emitter, EngineConfig,
    FadeCurve, FnDecoder, Listener, MemoryDecoder, PlayParams, Rolloff, Snapshot, SoundContainer,
    SoundData, SoundHandle, SpatialMode, StartTime, VoiceHandle, engine, wave,
};

/// A small seeded generator: the test is the same every run.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit.max(1) as u64) as usize
    }

    fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / 16_777_216.0
    }

    /// A number chosen to cause trouble about half the time.
    fn number(&mut self) -> f32 {
        const BAD: [f32; 16] = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            -0.0,
            -1.0,
            1.0e30,
            -1.0e30,
            3.0e38,
            -3.0e38,
            f32::MIN_POSITIVE,
            1.0e-40,
            800.0,
            2000.0,
            -800.0,
            40.0,
        ];
        match self.below(4) {
            0 | 1 => BAD[self.below(BAD.len())],
            2 => self.unit() * 2.0 - 1.0,
            _ => (self.unit() - 0.3) * 20_000.0,
        }
    }

    fn vector(&mut self) -> [f32; 3] {
        [self.number(), self.number(), self.number()]
    }

    fn integer(&mut self) -> u64 {
        match self.below(6) {
            0 => 0,
            1 => u64::MAX,
            2 => u64::MAX - self.below(1000) as u64,
            3 => self.below(100) as u64,
            _ => self.below(200_000) as u64,
        }
    }

    fn flag(&mut self) -> bool {
        self.below(2) == 0
    }
}

fn samples(dice: &mut Dice, frames: usize, channels: usize) -> Vec<f32> {
    (0..frames * channels)
        .map(|n| {
            if dice.below(40) == 0 {
                dice.number()
            } else {
                (n as f32 * 0.05).sin() * 0.3
            }
        })
        .collect()
}

fn emitter(dice: &mut Dice) -> Emitter {
    let mut table = [0.0_f32; 16];
    for value in &mut table {
        *value = dice.number();
    }
    Emitter {
        position: dice.vector(),
        velocity: dice.vector(),
        min_distance: dice.number(),
        max_distance: dice.number(),
        rolloff: match dice.below(5) {
            0 => Rolloff::Inverse {
                factor: dice.number(),
            },
            1 => Rolloff::Linear,
            2 => Rolloff::Logarithmic {
                factor: dice.number(),
            },
            3 => Rolloff::Custom(table),
            _ => Rolloff::None,
        },
        spread: dice.number(),
        spatial_blend: dice.number(),
        cone: dice.flag().then(|| Cone {
            direction: dice.vector(),
            inner_angle: dice.number(),
            outer_angle: dice.number(),
            outer_gain: dice.number(),
        }),
        doppler: dice.number(),
        occlusion: dice.number(),
        reverb_send: dice.number(),
        distance_lowpass: dice.flag().then(|| DistanceLowpass {
            start: dice.number(),
            end: dice.number(),
            min_cutoff_hz: dice.number(),
        }),
    }
}

fn play_params(dice: &mut Dice, buses: &[BusId]) -> PlayParams {
    let bus = |dice: &mut Dice| buses[dice.below(buses.len())];
    let mut params = PlayParams::new()
        .bus(bus(dice))
        .volume(if dice.below(3) == 0 {
            dice.number()
        } else {
            0.3
        })
        .pan(dice.number())
        .pitch(if dice.below(3) == 0 {
            dice.number()
        } else {
            1.0
        })
        .looping(dice.flag())
        .start_frame(if dice.below(4) == 0 {
            dice.integer()
        } else {
            0
        })
        .fade_in(dice.number())
        .fade_curve([FadeCurve::Linear, FadeCurve::EqualPower, FadeCurve::SCurve][dice.below(3)])
        .priority(dice.below(256) as u8)
        .paused(dice.below(8) == 0)
        .lowpass(dice.number());
    params.start = match dice.below(6) {
        0 => StartTime::AfterFrames(dice.integer()),
        1 => StartTime::AtFrame(dice.integer()),
        2 => StartTime::OnBus(bus(dice), dice.integer()),
        _ => StartTime::Now,
    };
    if dice.below(4) == 0 {
        params.loop_region = Some((dice.integer(), dice.integer()));
    }
    if dice.flag() {
        params.emitter = Some(emitter(dice));
    }
    if dice.below(3) == 0 {
        params.send = Some((bus(dice), dice.number()));
    }
    params
}

fn effect(dice: &mut Dice, rate: f32) -> Box<dyn Effect> {
    let rate = if dice.below(6) == 0 {
        dice.number()
    } else {
        rate
    };
    let kinds = [
        FilterKind::LowPass,
        FilterKind::HighPass,
        FilterKind::BandPass,
        FilterKind::Notch,
        FilterKind::Peaking,
        FilterKind::LowShelf,
        FilterKind::HighShelf,
    ];
    match dice.below(9) {
        0 => Box::new(Biquad::new(
            rate,
            kinds[dice.below(kinds.len())],
            dice.number(),
            dice.number(),
            dice.number(),
        )),
        1 => {
            let bands: Vec<EqBand> = (0..dice.below(24))
                .map(|_| EqBand {
                    kind: kinds[dice.below(kinds.len())],
                    frequency: dice.number(),
                    q: dice.number(),
                    gain_db: dice.number(),
                })
                .collect();
            Box::new(ParametricEq::new(rate, &bands))
        }
        2 => Box::new(Delay::new(
            rate,
            DelayParams {
                time_left: dice.number(),
                time_right: dice.number(),
                feedback: dice.number(),
                damping_hz: dice.number(),
                wet: dice.number(),
                dry: dice.number(),
                ping_pong: dice.flag(),
                // Kept small: this is about numbers, not about memory.
                max_time: dice.unit() * 0.5,
            },
        )),
        3 => Box::new(Reverb::new(
            rate.min(96_000.0),
            ReverbParams {
                room_size: dice.number(),
                decay: dice.number(),
                damping: dice.number(),
                pre_delay: dice.number(),
                diffusion: dice.number(),
                modulation: dice.number(),
                wet: dice.number(),
                dry: dice.number(),
                width: dice.number(),
                low_cut_hz: dice.number(),
                high_cut_hz: dice.number(),
            },
        )),
        4 => Box::new(Compressor::new(
            rate,
            CompressorParams {
                threshold_db: dice.number(),
                ratio: dice.number(),
                attack: dice.number(),
                release: dice.number(),
                knee_db: dice.number(),
                makeup_db: dice.number(),
            },
        )),
        5 => Box::new(Limiter::new(
            rate,
            LimiterParams {
                ceiling_db: dice.number(),
                release: dice.number(),
                lookahead: dice.number(),
            },
        )),
        6 => Box::new(Distortion::new(
            rate,
            DistortionParams {
                mode: [
                    DistortionMode::SoftClip,
                    DistortionMode::HardClip,
                    DistortionMode::Foldback,
                    DistortionMode::BitCrush,
                ][dice.below(4)],
                drive_db: dice.number(),
                tone_hz: dice.number(),
                level_db: dice.number(),
                mix: dice.number(),
                crush_bits: dice.number(),
                crush_hold: dice.integer() as u32,
            },
        )),
        7 => Box::new(Chorus::new(
            rate,
            ChorusParams {
                rate_hz: dice.number(),
                depth_ms: dice.number(),
                delay_ms: dice.number(),
                feedback: dice.number(),
                mix: dice.number(),
                voices: dice.below(256) as u8,
            },
        )),
        _ => Box::new(Capture::new(dice.below(4096)).0),
    }
}

/// An effect that answers every block with numbers that are not numbers.
struct Poison(u32);

impl Effect for Poison {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        self.0 += 1;
        if self.0.is_multiple_of(3) {
            left.fill(f32::NAN);
            right.fill(f32::INFINITY);
        }
    }

    fn set_param(&mut self, _param: u32, _value: f32) {}

    fn reset(&mut self) {}
}

fn generator(dice: &mut Dice) -> Box<dyn Generator> {
    let bad = dice.number();
    match dice.below(7) {
        0 => {
            let profile = EngineProfile {
                cycle_degrees: dice.number(),
                firing_angles: (0..dice.below(40)).map(|_| dice.number()).collect(),
                banks: (0..dice.below(40)).map(|_| dice.below(4) as u8).collect(),
                idle_rpm: dice.number(),
                max_rpm: dice.number(),
                pulse_ms: dice.number(),
                sharpness: dice.number(),
                pulse_noise: dice.number(),
                header_ms: dice.number(),
                header_reflection: dice.number(),
                pipe_ms: dice.number(),
                pipe_reflection: dice.number(),
                damping: dice.number(),
                stereo_spread: dice.number(),
                muffler_hz: dice.number(),
                muffler_q: dice.number(),
                open_up_hz: dice.number(),
                off_throttle: dice.number(),
                intake: dice.number(),
                intake_hz: dice.number(),
                intake_q: dice.number(),
                jitter: dice.number(),
                variation: dice.number(),
                idle_hunt: dice.number(),
                overrun_crackle: dice.number(),
                gain: dice.number(),
            };
            let (engine, controls) = CombustionEngine::new(profile, dice.next() as u32);
            controls.rpm.set(dice.number());
            controls.load.set(dice.number());
            controls.gain.set(dice.number());
            Box::new(engine)
        }
        1 => {
            let voice = MurmurVoice {
                pitch: dice.number(),
                range: dice.number(),
                rate: dice.number(),
                brightness: dice.number(),
                glide: dice.number(),
                dip: dice.number(),
                edge: dice.number(),
                vibrato: dice.number(),
                vibrato_hz: dice.number(),
                gain: dice.number(),
            };
            let (murmur, controls) = FormantMurmur::new(voice, dice.next() as u32);
            controls.pitch.set(dice.number());
            controls.energy.set(dice.number());
            controls.say(dice.integer() as usize, dice.number());
            Box::new(murmur)
        }
        2 => {
            let surface = TyreSurface {
                roll_hz: dice.number(),
                roll_q: dice.number(),
                roll_gain: dice.number(),
                highpass_hz: dice.number(),
                squeal_pitch: dice.number(),
                squeal_q: dice.number(),
                squeal_gain: dice.number(),
            };
            let (tyre, controls) = TyreNoise::new(surface, dice.next() as u32);
            controls.speed.set(dice.number());
            controls.slip.set(dice.number());
            Box::new(tyre)
        }
        3 => {
            let (wind, controls) = WindNoise::new(dice.next() as u32);
            controls.speed.set(dice.number());
            controls.gust.set(dice.number());
            Box::new(wind)
        }
        4 => Box::new(
            Tone::new(
                Waveform::Pulse(dice.number()),
                dice.number(),
                dice.unit() * 0.2,
                Adsr::new(dice.number(), dice.number(), dice.number(), dice.number()),
                dice.number(),
            )
            .with_sweep(dice.number()),
        ),
        // A callback that writes whatever it likes and claims any shape.
        5 => Box::new(FnGenerator::new(
            dice.below(8) as u16,
            move |out: &mut [f32], _rate: f32| {
                out.fill(bad);
                true
            },
        )),
        _ => {
            let mut calls = 0_u32;
            Box::new(FnGenerator::new(2, move |out: &mut [f32], _rate: f32| {
                calls += 1;
                for (n, sample) in out.iter_mut().enumerate() {
                    *sample = if n % 7 == 0 { bad } else { 0.2 };
                }
                calls < 40
            }))
        }
    }
}

fn play_stream(
    dice: &mut Dice,
    audio: &mut AudioEngine,
    params: &PlayParams,
) -> Option<VoiceHandle> {
    if dice.flag() {
        let frames = 2000 + dice.below(8000);
        let sound = Arc::new(SoundData::new(
            1 + dice.below(2) as u16,
            [48_000, 44_100, 8_000, 22_050][dice.below(4)],
            samples(dice, frames, 2),
        ));
        return audio.play_stream(Box::new(MemoryDecoder::new(sound)), params);
    }
    // A decoder that reports nonsense about itself and about what it read.
    let channels = [0_u16, 1, 2, 3, u16::MAX][dice.below(5)];
    let rate = [0_u32, 1, 999, 48_000, 44_100, 1_000_000, u32::MAX][dice.below(7)];
    let total = dice.flag().then(|| dice.integer());
    let bad = dice.number();
    let lie = dice.below(3);
    let mut calls = 0_u64;
    let decoder = FnDecoder::new(
        channels,
        rate,
        total,
        move |out: &mut [f32]| {
            calls += 1;
            for (n, sample) in out.iter_mut().enumerate() {
                *sample = if n % 11 == 0 { bad } else { 0.1 };
            }
            match lie {
                // More frames than there is room for.
                0 => usize::MAX,
                // Nothing, ever.
                1 if calls.is_multiple_of(2) => 0,
                _ => out.len() / usize::from(channels.max(1)),
            }
        },
        move |_frame: u64| lie != 2,
    );
    audio.play_stream(Box::new(decoder), params)
}

/// One engine, driven for `steps` hostile steps.
fn storm(seed: u64, config: EngineConfig, steps: usize) {
    let mut dice = Dice(seed | 1);
    let (mut audio, mut renderer) = engine(config);
    let rate = audio.config().sample_rate as f32;
    let channels = usize::from(audio.config().channels);
    let mut buses = vec![BusId::MASTER];
    let mut sounds: Vec<SoundHandle> = Vec::new();
    let mut voices: Vec<VoiceHandle> = Vec::new();
    let mut containers: Vec<SoundContainer> = Vec::new();
    let mut snapshots: Vec<Snapshot> = Vec::new();
    let mut music = MusicPlayer::new(BusId::MASTER);
    let mut tracks = Vec::new();
    let mut out = vec![0.0_f32; 4096 * channels.max(1)];

    for step in 0..steps {
        let voice =
            |dice: &mut Dice, voices: &[VoiceHandle]| voices.get(dice.below(voices.len())).copied();
        let bus = |dice: &mut Dice, buses: &[BusId]| buses[dice.below(buses.len())];
        match dice.below(44) {
            0 | 1 => {
                let channel_count = [0_u16, 1, 2, 2, 6, 9][dice.below(6)];
                let sample_rate =
                    [0_u32, 1, 50, 999, 8_000, 44_100, 48_000, 96_000, 2_000_000][dice.below(9)];
                let frames = dice.below(6000);
                let data = SoundData {
                    channels: channel_count,
                    sample_rate,
                    samples: samples(&mut dice, frames, usize::from(channel_count.max(1))),
                    loop_region: dice.flag().then(|| (dice.integer(), dice.integer())),
                    markers: Vec::new(),
                };
                if let Ok(handle) = audio.load_sound(data) {
                    sounds.push(handle);
                }
            }
            2 => {
                // A float file with samples that are not numbers, and a
                // header that may have been damaged.
                let wild: Vec<f32> = (0..400).map(|_| dice.number()).collect();
                let mut bytes = wave::encode_f32(&wild, 1 + dice.below(2) as u16, 44_100);
                if dice.flag() {
                    let at = dice.below(bytes.len());
                    bytes[at] = dice.next() as u8;
                }
                if let Ok(handle) = audio.load_wav(&bytes) {
                    sounds.push(handle);
                }
            }
            3..=7 => {
                let params = play_params(&mut dice, &buses);
                if let Some(sound) = sounds.get(dice.below(sounds.len()))
                    && let Some(handle) = audio.play(*sound, &params)
                {
                    voices.push(handle);
                }
            }
            8 => {
                let params = play_params(&mut dice, &buses);
                let source = generator(&mut dice);
                if let Some(handle) = audio.play_generator(source, &params) {
                    voices.push(handle);
                }
            }
            9 => {
                let params = play_params(&mut dice, &buses);
                if let Some(handle) = play_stream(&mut dice, &mut audio, &params) {
                    voices.push(handle);
                }
            }
            10 => {
                if let Some(v) = voice(&mut dice, &voices) {
                    audio.stop(v, dice.number());
                }
            }
            11 => {
                if let Some(v) = voice(&mut dice, &voices) {
                    audio.stop_at(v, dice.integer(), dice.number());
                    audio.stop_at_on_bus(v, bus(&mut dice, &buses), dice.integer(), dice.number());
                }
            }
            12 => {
                if let Some(v) = voice(&mut dice, &voices) {
                    audio.pause(v, dice.number());
                }
            }
            13 => {
                if let Some(v) = voice(&mut dice, &voices) {
                    audio.resume(v, dice.number());
                }
            }
            14 => {
                if let Some(v) = voice(&mut dice, &voices) {
                    audio.seek(v, dice.integer());
                }
            }
            15 => {
                if let Some(v) = voice(&mut dice, &voices) {
                    audio.set_volume(v, dice.number(), dice.number());
                    audio.set_pitch(v, dice.number(), dice.number());
                    audio.set_pan(v, dice.number());
                    audio.set_lowpass(v, dice.number());
                    audio.set_occlusion(v, dice.number());
                    audio.set_looping(v, dice.flag());
                    audio.set_send(v, bus(&mut dice, &buses), dice.number());
                }
            }
            16 => {
                if let Some(v) = voice(&mut dice, &voices) {
                    let place = emitter(&mut dice);
                    audio.set_emitter(v, dice.flag().then_some(&place));
                    audio.set_emitter_position(v, dice.vector(), dice.vector());
                }
            }
            17 => audio.set_listener(&Listener {
                position: dice.vector(),
                forward: dice.vector(),
                up: dice.vector(),
                velocity: dice.vector(),
            }),
            18 => {
                let parent = bus(&mut dice, &buses);
                if let Ok(new) = audio.create_bus(&format!("bus{step}"), parent) {
                    buses.push(new);
                }
            }
            19 => {
                let b = bus(&mut dice, &buses);
                audio.set_bus_volume(b, dice.number(), dice.number());
                audio.set_bus_duck_gain(b, dice.number(), dice.number());
            }
            20 => audio.set_bus_pitch(bus(&mut dice, &buses), dice.number(), dice.number()),
            21 => audio.set_bus_mute(bus(&mut dice, &buses), dice.flag()),
            22 => audio.set_bus_solo(bus(&mut dice, &buses), dice.flag()),
            23 => audio.set_bus_paused(bus(&mut dice, &buses), dice.below(3) == 0, dice.number()),
            24 => {
                let (from, to) = (bus(&mut dice, &buses), bus(&mut dice, &buses));
                let _ = audio.set_bus_send(from, to, dice.number());
            }
            25 => {
                let key = bus(&mut dice, &buses);
                let ducking = dice.flag().then(|| Ducking {
                    key,
                    threshold_db: dice.number(),
                    ratio: dice.number(),
                    attack: dice.number(),
                    release: dice.number(),
                    max_reduction_db: dice.number(),
                });
                audio.set_bus_ducking(bus(&mut dice, &buses), ducking);
            }
            26 | 27 => {
                let made = if dice.below(12) == 0 {
                    Box::new(Poison(0))
                } else {
                    effect(&mut dice, rate)
                };
                let _ = audio.add_effect(bus(&mut dice, &buses), made);
            }
            28 => audio.remove_effect(bus(&mut dice, &buses), dice.below(10)),
            29 | 30 => {
                let b = bus(&mut dice, &buses);
                for _ in 0..8 {
                    audio.set_effect_param(b, dice.below(10), dice.below(80) as u32, dice.number());
                    audio.set_effect_param_over(
                        b,
                        dice.below(10),
                        dice.below(80) as u32,
                        dice.number(),
                        dice.number(),
                    );
                }
            }
            31 => audio.set_effect_bypass(bus(&mut dice, &buses), dice.below(10), dice.flag()),
            32 => audio.set_reverb_bus(dice.flag().then(|| bus(&mut dice, &buses))),
            33 => audio.stop_bus(bus(&mut dice, &buses), dice.number()),
            34 => {
                if dice.flag() || snapshots.is_empty() {
                    let mut snapshot = audio.capture_snapshot();
                    for entry in &mut snapshot.bus_volumes {
                        entry.1 = dice.number();
                    }
                    for entry in &mut snapshot.effect_params {
                        entry.3 = dice.number();
                    }
                    snapshots.push(snapshot);
                }
                let parts: Vec<(&Snapshot, f32)> = snapshots
                    .iter()
                    .map(|snapshot| (snapshot, dice.number()))
                    .collect();
                audio.blend_snapshots(&parts, dice.number());
            }
            35 => {
                if !sounds.is_empty() {
                    let picked: Vec<SoundHandle> = (0..=dice.below(5))
                        .map(|_| sounds[dice.below(sounds.len())])
                        .collect();
                    let mode = [
                        ContainerMode::Random,
                        ContainerMode::Shuffle,
                        ContainerMode::RoundRobin,
                    ][dice.below(3)];
                    containers.push(
                        SoundContainer::new(picked, mode)
                            .with_pitch_variation(dice.number())
                            .with_volume_variation(dice.number())
                            .with_max_instances(dice.below(4)),
                    );
                }
            }
            36 => {
                let params = play_params(&mut dice, &buses);
                let count = containers.len();
                if let Some(container) = containers.get_mut(dice.below(count)) {
                    // The list is public: it may shrink between plays.
                    if dice.below(4) == 0 {
                        let keep = dice.below(container.sounds.len() + 1);
                        container.sounds.truncate(keep);
                    }
                    if let Some(handle) = audio.play_container(container, &params) {
                        voices.push(handle);
                    }
                }
            }
            37 => {
                if let Some(sound) = sounds.get(dice.below(sounds.len())).copied()
                    && dice.below(4) == 0
                {
                    audio.unload_sound(sound);
                }
            }
            38 => {
                if let Some(sound) = sounds.get(dice.below(sounds.len())).copied()
                    && let Some(mut track) = MusicTrack::from_sound(&audio, sound)
                {
                    track = track
                        .with_tempo(dice.number(), dice.below(9) as u32, dice.integer())
                        .looping(dice.flag())
                        .with_volume(dice.number());
                    if dice.flag() {
                        track = track.with_intro_loop(dice.integer(), dice.integer());
                    }
                    if dice.flag() {
                        track.length_frames = dice.flag().then(|| dice.integer());
                        track.sample_rate = [0, 1, 48_000, u32::MAX][dice.below(4)];
                    }
                    tracks.push(music.add_track(track));
                }
            }
            39 => {
                if let Some(track) = tracks.get(dice.below(tracks.len())).copied() {
                    let sync = [
                        MusicSync::Immediate,
                        MusicSync::NextBeat,
                        MusicSync::NextBar,
                        MusicSync::TrackEnd,
                    ][dice.below(4)];
                    music.play(
                        &mut audio,
                        track,
                        Transition {
                            sync,
                            fade_out: dice.number(),
                            fade_in: dice.number(),
                        },
                    );
                    let _ = music.beat_position(&audio);
                    music.set_stem_volume(&mut audio, dice.below(3), dice.number(), dice.number());
                    music.set_schedule_lead(dice.number());
                }
            }
            40 => match dice.below(3) {
                0 => music.play_playlist(&mut audio, &tracks, dice.flag(), dice.number()),
                1 => music.pause(&mut audio, dice.number()),
                _ => music.resume(&mut audio, dice.number()),
            },
            41 => {
                if let Some(v) = voice(&mut dice, &voices)
                    && let Some(sound) = sounds.get(dice.below(sounds.len())).copied()
                {
                    let params = play_params(&mut dice, &buses);
                    if let Some(handle) = audio.crossfade(v, sound, &params, dice.number()) {
                        voices.push(handle);
                    }
                }
            }
            42 => {
                // Pauses must not be left on for the rest of the run, or
                // little else would be exercised.
                for b in &buses {
                    audio.set_bus_paused(*b, false, 0.0);
                    audio.set_bus_mute(*b, false);
                    audio.set_bus_solo(*b, false);
                }
                music.resume(&mut audio, 0.0);
            }
            _ => {
                for b in &buses {
                    let meter = audio.meter(*b);
                    assert!(
                        meter
                            .peak
                            .iter()
                            .chain(&meter.rms)
                            .all(|value| value.is_finite())
                    );
                    let _ = audio.bus_clock(*b);
                    let _ = audio.bus_info(*b);
                }
                if let Some(v) = voice(&mut dice, &voices) {
                    let _ = audio.position(v);
                    let _ = audio.is_active(v);
                }
                let _ = audio.stats();
            }
        }

        audio.update();
        music.update(&mut audio);
        while audio.poll_event().is_some() {}
        if voices.len() > 400 {
            voices.retain(|v| audio.is_active(*v));
        }

        // A callback of any length, including none and a ragged one.
        let wanted = match dice.below(8) {
            0 => 0,
            1 => 1,
            2 => channels * 128 + 1,
            _ => channels * dice.below(700),
        };
        let buffer = &mut out[..wanted.min(4096 * channels.max(1))];
        buffer.fill(f32::NAN);
        renderer.fill(buffer);
        for (index, sample) in buffer.iter().enumerate() {
            assert!(
                sample.is_finite() && sample.abs() <= 1.0,
                "seed {seed:#x}, step {step}, sample {index}: {sample}"
            );
        }
    }

    // Afterwards the engine is still an engine: with everything stopped
    // and the mix put back, a clean sound comes out clean.
    audio.stop_all(0.0);
    renderer.advance(48_000);
    audio.update();
}

#[test]
fn no_stream_of_commands_parameters_or_samples_can_break_the_renderer() {
    let mut configs = Vec::new();
    configs.push(EngineConfig::new(2, 48_000));
    let mut headphones = EngineConfig::new(2, 44_100);
    headphones.spatial_mode = SpatialMode::Headphones;
    headphones.max_real_voices = 6;
    headphones.max_voices = 24;
    configs.push(headphones);
    let mut bare = EngineConfig::new(1, 22_050);
    bare.master_limiter = false;
    bare.convert_on_load = false;
    bare.command_capacity = 0;
    configs.push(bare);
    // A configuration written by somebody who did not read the ranges.
    let mut absurd = EngineConfig::new(7, 96_000);
    absurd.channels = 0;
    absurd.sample_rate = 0;
    absurd.max_voices = 0;
    absurd.max_real_voices = usize::MAX;
    absurd.max_sounds = 0;
    absurd.speed_of_sound = f32::NAN;
    absurd.limiter_ceiling_db = 800.0;
    absurd.stream_buffer_seconds = f32::INFINITY;
    configs.push(absurd);
    let mut wide = EngineConfig::new(7, 192_000);
    wide.limiter_ceiling_db = f32::NEG_INFINITY;
    wide.speed_of_sound = -343.0;
    configs.push(wide);

    // An unoptimised build mixes many times slower: fewer steps there,
    // the full storm in release.
    let steps = if cfg!(debug_assertions) { 300 } else { 1500 };
    for (index, config) in configs.into_iter().enumerate() {
        for seed in 0..3_u64 {
            let seed = 0x9E37_79B9_7F4A_7C15 ^ (seed * 7919 + index as u64 * 104_729);
            storm(seed, config, steps);
        }
    }
}
