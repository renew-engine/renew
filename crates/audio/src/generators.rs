//! Worked generators: sounds that are computed rather than recorded.
//!
//! Each is a [`Generator`] steered through [`Param`]s — a combustion
//! engine voiced from rpm and load, a formant murmur that sounds like
//! speech without saying anything, tyre noise from speed and slip, wind
//! from airspeed, and a plain enveloped tone. They are general models
//! with their character in data (a profile struct), so a game tunes
//! numbers rather than writing DSP; and they are the pattern to copy when
//! a game does need its own.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::effects::{
    ANTI_DENORMAL, BiquadCoeffs, BiquadState, DelayLine, FilterKind, one_pole_coeff,
};
use crate::num::Limit;
use crate::synth::{Adsr, Generator, Noise, NoiseColor, Oscillator, Param, Smoothed, Waveform};

/// How often slowly-moving filter coefficients are recomputed, in frames.
const CONTROL: usize = 32;

/// The character of a [`CombustionEngine`]: layout, exhaust and intake.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineProfile {
    /// Crank degrees per firing cycle: 720 four-stroke, 360 two-stroke or rotary.
    pub cycle_degrees: f32,
    /// The crank angle at which each cylinder fires, in degrees (at most 16).
    pub firing_angles: Vec<f32>,
    /// The exhaust bank (0 or 1) each cylinder feeds; empty means every
    /// cylinder feeds both pipes (an inline engine).
    pub banks: Vec<u8>,
    /// Engine speed at idle, in revolutions per minute.
    pub idle_rpm: f32,
    /// Engine speed at the limiter, in revolutions per minute.
    pub max_rpm: f32,
    /// Combustion pulse time constant at idle, in milliseconds.
    pub pulse_ms: f32,
    /// Pulse shape: 0 a round thump .. 1 a sharp crack.
    pub sharpness: f32,
    /// Noise riding on each pulse (0..1).
    pub pulse_noise: f32,
    /// Header resonator loop delay in milliseconds.
    pub header_ms: f32,
    /// Header reflection (negative for an open end), -0.95..0.95.
    pub header_reflection: f32,
    /// Tail-pipe resonator loop delay in milliseconds.
    pub pipe_ms: f32,
    /// Tail-pipe reflection, -0.95..0.95.
    pub pipe_reflection: f32,
    /// High-frequency loss in the reflections (0 bright .. 0.95 dark).
    pub damping: f32,
    /// How much longer the second bank's pipes are (stereo decorrelation).
    pub stereo_spread: f32,
    /// Muffler low-pass corner with the throttle closed, in Hz.
    pub muffler_hz: f32,
    /// Muffler resonance.
    pub muffler_q: f32,
    /// Extra muffler corner at full load and speed, in Hz.
    pub open_up_hz: f32,
    /// Combustion level with the throttle shut, relative to full load.
    pub off_throttle: f32,
    /// Intake pulse level (does not depend on throttle).
    pub intake: f32,
    /// Intake runner resonance in Hz.
    pub intake_hz: f32,
    /// Intake resonance sharpness.
    pub intake_q: f32,
    /// Firing-time jitter (0 clockwork .. 1 ragged).
    pub jitter: f32,
    /// Per-pulse level variation (0..1).
    pub variation: f32,
    /// How much the idle speed wanders (0..1).
    pub idle_hunt: f32,
    /// Rate of pops on a closed throttle at speed (0 none .. 2 constant).
    pub overrun_crackle: f32,
    /// Output gain.
    pub gain: f32,
}

impl EngineProfile {
    /// The same profile with every number held to a range the model is
    /// defined for, so no profile — a data file's, a slider's — can make
    /// the generator misbehave. A NaN takes the value of `inline(4)`.
    ///
    /// Ranges: `cycle_degrees` 180..1440; at most 16 firing angles, each
    /// wrapped into the cycle (none means one cylinder at 0); `idle_rpm`
    /// 60..30 000 and `max_rpm` above it up to 60 000; `pulse_ms` 0.05..10;
    /// `header_ms` 0.1..20; `pipe_ms` 0.1..50; reflections ±0.95; `damping`
    /// 0..0.95; `stereo_spread` 0..0.5; `muffler_hz` 50..20 000;
    /// `muffler_q` 0.3..10; `open_up_hz` 0..20 000; `intake_hz` 20..5000;
    /// `intake_q` 0.3..20; `intake` 0..4; `jitter`, `idle_hunt` 0..2;
    /// `overrun_crackle` 0..4; `gain` 0..16; the rest 0..1.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        let base = Self::inline(4);
        let held = |value: f32, fallback: f32, lo: f32, hi: f32| {
            crate::num::finite_or(value, fallback).limit(lo, hi)
        };
        self.cycle_degrees = held(self.cycle_degrees, base.cycle_degrees, 180.0, 1440.0);
        let cycle = self.cycle_degrees;
        self.firing_angles.truncate(MAX_CYLINDERS);
        for angle in &mut self.firing_angles {
            let finite = crate::num::finite_or(*angle, 0.0).limit(-1.0e6, 1.0e6);
            *angle = (finite - (finite / cycle).floor() * cycle).limit(0.0, cycle);
        }
        if self.firing_angles.is_empty() {
            self.firing_angles.push(0.0);
        }
        self.banks.truncate(MAX_CYLINDERS);
        self.idle_rpm = held(self.idle_rpm, base.idle_rpm, 60.0, 30_000.0);
        self.max_rpm = held(self.max_rpm, base.max_rpm, self.idle_rpm + 1.0, 60_000.0);
        self.pulse_ms = held(self.pulse_ms, base.pulse_ms, 0.05, 10.0);
        self.sharpness = held(self.sharpness, base.sharpness, 0.0, 1.0);
        self.pulse_noise = held(self.pulse_noise, base.pulse_noise, 0.0, 1.0);
        self.header_ms = held(self.header_ms, base.header_ms, 0.1, 20.0);
        self.header_reflection = held(self.header_reflection, base.header_reflection, -0.95, 0.95);
        self.pipe_ms = held(self.pipe_ms, base.pipe_ms, 0.1, 50.0);
        self.pipe_reflection = held(self.pipe_reflection, base.pipe_reflection, -0.95, 0.95);
        self.damping = held(self.damping, base.damping, 0.0, 0.95);
        self.stereo_spread = held(self.stereo_spread, base.stereo_spread, 0.0, 0.5);
        self.muffler_hz = held(self.muffler_hz, base.muffler_hz, 50.0, 20_000.0);
        self.muffler_q = held(self.muffler_q, base.muffler_q, 0.3, 10.0);
        self.open_up_hz = held(self.open_up_hz, base.open_up_hz, 0.0, 20_000.0);
        self.off_throttle = held(self.off_throttle, base.off_throttle, 0.0, 1.0);
        self.intake = held(self.intake, base.intake, 0.0, 4.0);
        self.intake_hz = held(self.intake_hz, base.intake_hz, 20.0, 5000.0);
        self.intake_q = held(self.intake_q, base.intake_q, 0.3, 20.0);
        self.jitter = held(self.jitter, base.jitter, 0.0, 2.0);
        self.variation = held(self.variation, base.variation, 0.0, 1.0);
        self.idle_hunt = held(self.idle_hunt, base.idle_hunt, 0.0, 2.0);
        self.overrun_crackle = held(self.overrun_crackle, base.overrun_crackle, 0.0, 4.0);
        self.gain = held(self.gain, base.gain, 0.0, 16.0);
        self
    }

    /// An even-firing four-stroke inline engine with `cylinders` cylinders.
    #[must_use]
    pub fn inline(cylinders: u8) -> Self {
        let count = cylinders.clamp(1, 16);
        Self {
            cycle_degrees: 720.0,
            firing_angles: (0..count)
                .map(|index| f32::from(index) * 720.0 / f32::from(count))
                .collect(),
            banks: Vec::new(),
            idle_rpm: 900.0,
            max_rpm: 7500.0,
            pulse_ms: 0.5,
            sharpness: 0.5,
            pulse_noise: 0.3,
            header_ms: 1.8,
            header_reflection: -0.4,
            pipe_ms: 6.0,
            pipe_reflection: -0.35,
            damping: 0.4,
            stereo_spread: 0.06,
            muffler_hz: 1100.0,
            muffler_q: 1.1,
            open_up_hz: 1700.0,
            off_throttle: 0.35,
            intake: 0.35,
            intake_hz: 420.0,
            intake_q: 2.2,
            jitter: 0.3,
            variation: 0.3,
            idle_hunt: 0.3,
            overrun_crackle: 0.3,
            gain: 1.5,
        }
    }

    /// A 90-degree V-twin: two cylinders firing 270 degrees apart, one
    /// pipe each — the uneven, loping beat.
    #[must_use]
    pub fn v_twin() -> Self {
        Self {
            firing_angles: vec![0.0, 270.0],
            banks: vec![0, 1],
            pulse_ms: 0.7,
            idle_rpm: 950.0,
            max_rpm: 8500.0,
            muffler_hz: 900.0,
            open_up_hz: 1500.0,
            ..Self::inline(2)
        }
    }

    /// A cross-plane V8: even firing overall, uneven within each bank,
    /// which is where its burble comes from.
    #[must_use]
    pub fn cross_plane_v8() -> Self {
        Self {
            banks: vec![0, 1, 0, 0, 1, 0, 1, 1],
            pulse_ms: 0.9,
            sharpness: 0.35,
            idle_rpm: 700.0,
            max_rpm: 6500.0,
            header_ms: 2.4,
            pipe_ms: 8.5,
            muffler_hz: 650.0,
            open_up_hz: 1400.0,
            ..Self::inline(8)
        }
    }

    /// An even-firing two-stroke with `cylinders` cylinders: one pulse
    /// per cylinder per revolution, bright and raspy.
    #[must_use]
    pub fn two_stroke(cylinders: u8) -> Self {
        let count = cylinders.clamp(1, 16);
        Self {
            cycle_degrees: 360.0,
            firing_angles: (0..count)
                .map(|index| f32::from(index) * 360.0 / f32::from(count))
                .collect(),
            pulse_ms: 0.3,
            sharpness: 0.7,
            pulse_noise: 0.6,
            header_ms: 0.8,
            pipe_ms: 3.2,
            pipe_reflection: -0.75,
            damping: 0.2,
            idle_rpm: 1400.0,
            max_rpm: 10_500.0,
            muffler_hz: 1500.0,
            open_up_hz: 2400.0,
            ..Self::inline(count)
        }
    }
}

/// The handles that steer a [`CombustionEngine`] from the game thread.
#[derive(Debug, Clone)]
pub struct EngineControls {
    /// Engine speed in revolutions per minute.
    pub rpm: Param,
    /// Throttle / load, 0 closed .. 1 wide open.
    pub load: Param,
    /// Output gain multiplier.
    pub gain: Param,
}

const MAX_CYLINDERS: usize = 16;

/// One exhaust path: a header resonator into a pipe resonator.
struct ExhaustPath {
    header: DelayLine,
    pipe: DelayLine,
    header_len: f32,
    pipe_len: f32,
    header_damp: f32,
    pipe_damp: f32,
    muffler: BiquadState,
    dc_in: f32,
    dc_out: f32,
}

/// A combustion engine voiced from rpm and load.
///
/// One pressure pulse per cylinder at its firing angle excites two
/// exhaust paths — each a pair of damped feedback delays standing in for
/// the header and the tail pipe — followed by a resonant muffler that
/// opens with load. An intake resonance carries on when the throttle
/// shuts, and a closed throttle at speed crackles. Pulse timing and level
/// vary a little every firing and the idle hunts, so a held speed still
/// breathes. Output is stereo (one bank a side) and bounded.
pub struct CombustionEngine {
    profile: EngineProfile,
    rpm_param: Param,
    load_param: Param,
    gain_param: Param,
    rpm: Smoothed,
    load: Smoothed,
    gain: Smoothed,
    angle: f32,
    /// Jittered firing angle for each cylinder's next pulse.
    fire_at: [f32; MAX_CYLINDERS],
    /// Crank degrees turned since each cylinder last fired.
    since: [f32; MAX_CYLINDERS],
    /// Decaying pulse level per cylinder, and its rounded shadow.
    pulse: [f32; MAX_CYLINDERS],
    round: [f32; MAX_CYLINDERS],
    paths: [ExhaustPath; 2],
    muffler: BiquadCoeffs,
    intake_coeffs: BiquadCoeffs,
    intake: BiquadState,
    noise: Noise,
    hunt: f32,
    hunt_target: f32,
    pop: f32,
    control: usize,
    configured_rate: f32,
}

impl CombustionEngine {
    /// An engine with the given character; `seed` fixes its variations.
    /// The profile is passed through [`EngineProfile::sanitized`] first,
    /// and the controls are held to their ranges as they are read (rpm
    /// 60..1.2 × `max_rpm`, load 0..1, gain 0..16; a NaN holds the last
    /// value).
    #[must_use]
    pub fn new(profile: EngineProfile, seed: u32) -> (Self, EngineControls) {
        let profile = profile.sanitized();
        let controls = EngineControls {
            rpm: Param::new(profile.idle_rpm),
            load: Param::new(0.0),
            gain: Param::new(1.0),
        };
        let path = || ExhaustPath {
            header: DelayLine::new(4),
            pipe: DelayLine::new(4),
            header_len: 1.0,
            pipe_len: 1.0,
            header_damp: 0.0,
            pipe_damp: 0.0,
            muffler: BiquadState::default(),
            dc_in: 0.0,
            dc_out: 0.0,
        };
        let mut fire_at = [0.0; MAX_CYLINDERS];
        for (slot, angle) in fire_at.iter_mut().zip(&profile.firing_angles) {
            *slot = *angle;
        }
        let engine = Self {
            rpm_param: controls.rpm.clone(),
            load_param: controls.load.clone(),
            gain_param: controls.gain.clone(),
            rpm: Smoothed::new(profile.idle_rpm, 0.03),
            load: Smoothed::new(0.0, 0.02),
            gain: Smoothed::new(1.0, 0.02),
            angle: 0.0,
            fire_at,
            since: [f32::MAX; MAX_CYLINDERS],
            pulse: [0.0; MAX_CYLINDERS],
            round: [0.0; MAX_CYLINDERS],
            paths: [path(), path()],
            muffler: BiquadCoeffs::design(FilterKind::LowPass, 48_000.0, 1000.0, 1.0, 0.0),
            intake_coeffs: BiquadCoeffs::design(FilterKind::BandPass, 48_000.0, 400.0, 2.0, 0.0),
            intake: BiquadState::default(),
            noise: Noise::new(NoiseColor::White, seed),
            hunt: 0.0,
            hunt_target: 0.0,
            pop: 0.0,
            control: 0,
            configured_rate: 0.0,
            profile,
        };
        (engine, controls)
    }

    /// Size the delay lines for a sample rate.
    fn configure(&mut self, sample_rate: f32) {
        if sample_rate == self.configured_rate {
            return;
        }
        self.configured_rate = sample_rate;
        for (index, path) in self.paths.iter_mut().enumerate() {
            let stretch = 1.0 + self.profile.stereo_spread * index as f32;
            path.header_len = (self.profile.header_ms * 0.001 * sample_rate * stretch).max(2.0);
            path.pipe_len = (self.profile.pipe_ms * 0.001 * sample_rate * stretch).max(2.0);
            path.header = DelayLine::new(path.header_len as usize + 8);
            path.pipe = DelayLine::new(path.pipe_len as usize + 8);
        }
        self.intake_coeffs = BiquadCoeffs::design(
            FilterKind::BandPass,
            sample_rate,
            self.profile.intake_hz,
            self.profile.intake_q,
            0.0,
        );
    }
}

impl Generator for CombustionEngine {
    fn channels(&self) -> u16 {
        2
    }

    fn prepare(&mut self, sample_rate: f32) {
        self.configure(crate::num::rate(sample_rate));
    }

    fn render(&mut self, out: &mut [f32], sample_rate: f32) -> bool {
        let sample_rate = crate::num::rate(sample_rate);
        self.configure(sample_rate);
        let profile = &self.profile;
        let cylinders = profile.firing_angles.len().min(MAX_CYLINDERS);
        let cycle = profile.cycle_degrees.max(1.0);
        let span = (profile.max_rpm - profile.idle_rpm).max(1.0);
        let damp_coeff = 1.0 - profile.damping.limit(0.0, 0.95);
        let round_coeff = one_pole_coeff(2500.0, sample_rate);
        let pop_decay = (-1.0 / (0.006 * sample_rate)).exp();
        for frame in out.as_chunks_mut::<2>().0 {
            // `limit` would turn a NaN into the low end; a NaN control is
            // passed through instead, and the smoother holds its value.
            let held = |value: f32, lo: f32, hi: f32| {
                if value.is_nan() {
                    value
                } else {
                    value.limit(lo, hi)
                }
            };
            let load = self
                .load
                .tick(held(self.load_param.get(), 0.0, 1.0), sample_rate);
            let rpm_in = held(self.rpm_param.get(), 60.0, profile.max_rpm * 1.2);
            let rpm = self.rpm.tick(rpm_in, sample_rate);
            let speed = ((rpm - profile.idle_rpm) / span).limit(0.0, 1.0);

            if self.control == 0 {
                self.control = CONTROL;
                // Idle hunt: a slow random walk that fades out with speed and load.
                if self.noise.unit() < 0.01 {
                    self.hunt_target = self.noise.white();
                }
                self.hunt += (self.hunt_target - self.hunt) * 0.01;
                let cutoff = profile.muffler_hz + profile.open_up_hz * load * (0.3 + 0.7 * speed);
                self.muffler = BiquadCoeffs::design(
                    FilterKind::LowPass,
                    sample_rate,
                    cutoff,
                    profile.muffler_q,
                    0.0,
                );
            }
            self.control -= 1;

            let hunting = profile.idle_hunt * 0.03 * (1.0 - speed) * (1.0 - load);
            let degrees_per_sample = rpm * (1.0 + self.hunt * hunting) * 6.0 / sample_rate;
            let previous = self.angle;
            self.angle += degrees_per_sample;
            let wrapped = self.angle >= cycle;
            if wrapped {
                self.angle -= cycle;
            }

            // Fire every cylinder whose angle was crossed this sample.
            let level = profile.off_throttle + (1.0 - profile.off_throttle) * load;
            let decay = (-1.0
                / (profile.pulse_ms * 0.001 * (1.0 - 0.6 * speed) * sample_rate).max(1.0))
            .exp();
            let mut bank = [0.0_f32; 2];
            let mut intake = 0.0;
            for cylinder in 0..cylinders {
                let at = self.fire_at[cylinder];
                let crossed = if wrapped {
                    at > previous || at <= self.angle
                } else {
                    at > previous && at <= self.angle
                };
                self.since[cylinder] = (self.since[cylinder] + degrees_per_sample).min(1.0e9);
                // A cylinder fires once per cycle however its angle is jittered.
                if crossed && self.since[cylinder] > cycle * 0.5 {
                    self.since[cylinder] = 0.0;
                    let wobble = 1.0 + profile.variation * 0.5 * self.noise.white();
                    self.pulse[cylinder] += level * wobble;
                    let jitter = profile.jitter * 6.0 * self.noise.white() * (1.0 - 0.5 * speed);
                    let base = profile.firing_angles[cylinder] + jitter;
                    self.fire_at[cylinder] = base - (base / cycle).floor() * cycle;
                    intake += 1.0;
                }
                let pulse = self.pulse[cylinder];
                self.round[cylinder] += (pulse - self.round[cylinder]) * round_coeff;
                // Between firings both run down towards nothing. Left to
                // it they would sit in the denormal range, where every
                // multiply costs many times more — an idling engine has
                // long gaps — so they stop at zero instead.
                if self.round[cylinder] < 1.0e-12 {
                    self.round[cylinder] = 0.0;
                }
                let faded = pulse * decay;
                self.pulse[cylinder] = if faded < 1.0e-12 { 0.0 } else { faded };
                let shaped =
                    pulse * profile.sharpness + self.round[cylinder] * (1.0 - profile.sharpness);
                let grit = 1.0 + profile.pulse_noise * self.noise.white();
                let value = shaped * grit;
                match profile.banks.get(cylinder) {
                    Some(0) => bank[0] += value,
                    Some(_) => bank[1] += value,
                    None => {
                        bank[0] += value * 0.5;
                        bank[1] += value * 0.5;
                    }
                }
            }

            // Overrun: pops on a shut throttle at speed.
            let lift = (1.0 - load * 6.0).max(0.0) * speed;
            if profile.overrun_crackle > 0.0
                && self.noise.unit() < profile.overrun_crackle * lift * 14.0 / sample_rate
            {
                self.pop = 0.6 + 0.4 * self.noise.unit();
            }
            let pop = self.pop * self.noise.white();
            self.pop *= pop_decay;
            if self.pop < 1.0e-9 {
                self.pop = 0.0;
            }

            let intake_out = self.intake.tick(&self.intake_coeffs, intake) * profile.intake;
            let induction = self.noise.white() * 0.05 * load * speed;
            for (channel, path) in self.paths.iter_mut().enumerate() {
                let input = bank[channel] + pop;
                let reflected = path.header.read(path.header_len);
                path.header_damp += (reflected - path.header_damp) * damp_coeff + ANTI_DENORMAL;
                let header_out =
                    input + profile.header_reflection.limit(-0.95, 0.95) * path.header_damp;
                path.header.push(header_out);
                let reflected = path.pipe.read(path.pipe_len);
                path.pipe_damp += (reflected - path.pipe_damp) * damp_coeff + ANTI_DENORMAL;
                let pipe_out =
                    header_out + profile.pipe_reflection.limit(-0.95, 0.95) * path.pipe_damp;
                path.pipe.push(pipe_out);
                let muffled = path.muffler.tick(&self.muffler, pipe_out) + intake_out + induction;
                // DC blocker, then a bounded soft clip.
                let blocked = muffled - path.dc_in + 0.995 * path.dc_out + ANTI_DENORMAL;
                path.dc_in = muffled;
                path.dc_out = blocked;
                let driven = blocked * profile.gain;
                frame[channel] = driven / (1.0 + driven.abs());
            }
            let gain = self
                .gain
                .tick(held(self.gain_param.get(), 0.0, 16.0), sample_rate);
            // A little of each bank on the other side keeps it from splitting in two.
            let (left, right) = (frame[0], frame[1]);
            frame[0] = (left * 0.75 + right * 0.25) * gain;
            frame[1] = (right * 0.75 + left * 0.25) * gain;
        }
        true
    }

    /// An engine runs until it is stopped, so an unheard one only keeps
    /// its controls current: when it is heard again it is at the speed and
    /// load the game has set, not gliding there from where it was.
    fn skip(&mut self, frames: usize, sample_rate: f32, _scratch: &mut [f32]) -> bool {
        let sample_rate = crate::num::rate(sample_rate);
        let held = |value: f32, lo: f32, hi: f32| {
            if value.is_nan() {
                value
            } else {
                value.limit(lo, hi)
            }
        };
        let max_rpm = self.profile.max_rpm * 1.2;
        self.load
            .advance(held(self.load_param.get(), 0.0, 1.0), sample_rate, frames);
        self.rpm.advance(
            held(self.rpm_param.get(), 60.0, max_rpm),
            sample_rate,
            frames,
        );
        self.gain
            .advance(held(self.gain_param.get(), 0.0, 16.0), sample_rate, frames);
        true
    }
}

/// The voice of a [`FormantMurmur`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MurmurVoice {
    /// Centre pitch in Hz.
    pub pitch: f32,
    /// Melodic range in semitones.
    pub range: f32,
    /// Syllables per second.
    pub rate: f32,
    /// Formant scale: below 1 darker and larger, above 1 brighter and smaller.
    pub brightness: f32,
    /// Glide time between syllables, in seconds.
    pub glide: f32,
    /// How far the level dips between syllables (0 legato .. 1 staccato).
    pub dip: f32,
    /// Harmonic richness of the source (0 soft .. 1 buzzy).
    pub edge: f32,
    /// Vibrato depth as a fraction of pitch.
    pub vibrato: f32,
    /// Vibrato rate in Hz.
    pub vibrato_hz: f32,
    /// Output gain.
    pub gain: f32,
}

impl Default for MurmurVoice {
    fn default() -> Self {
        Self {
            pitch: 160.0,
            range: 4.0,
            rate: 12.0,
            brightness: 1.0,
            glide: 0.05,
            dip: 0.5,
            edge: 0.5,
            vibrato: 0.0,
            vibrato_hz: 5.0,
            gain: 0.2,
        }
    }
}

/// The handles that steer a [`FormantMurmur`].
#[derive(Debug, Clone)]
pub struct MurmurControls {
    /// Above 0.5 the voice speaks; below it falls silent after the
    /// current syllable.
    pub speaking: Param,
    /// Pitch multiplier (1 the voice's own pitch).
    pub pitch: Param,
    /// Energy: scales level and rate together (1 normal, 2 shouting).
    pub energy: Param,
    /// Counts syllables asked for with [`say`](Self::say).
    spoken: Arc<AtomicU32>,
    said_vowel: Param,
    said_semitones: Param,
}

impl MurmurControls {
    /// How many vowels a murmur knows.
    pub const VOWELS: usize = VOWELS.len();

    /// Speak one syllable now: vowel `vowel` (wrapped into
    /// [`VOWELS`](Self::VOWELS)), `semitones` away from the voice's
    /// pitch. With `speaking` at zero this is the only thing the voice
    /// says, so a game can drive it letter by letter from the text it is
    /// revealing and the two cannot drift apart. Syllables asked for
    /// within a few milliseconds of each other merge into the last.
    pub fn say(&self, vowel: usize, semitones: f32) {
        self.said_vowel.set((vowel % VOWELS.len()) as f32);
        self.said_semitones.set(semitones);
        self.spoken.fetch_add(1, Ordering::Release);
    }
}

/// First and second formant of six soft vowels, in Hz.
const VOWELS: [(f32, f32); 6] = [
    (760.0, 1250.0),
    (520.0, 1750.0),
    (360.0, 2050.0),
    (560.0, 950.0),
    (420.0, 900.0),
    (600.0, 1300.0),
];

/// Speech-like babble: a pitched source through moving vowel formants,
/// one random syllable after another. It carries rhythm, pitch contour
/// and vowel colour — the feel of a voice — without any words.
pub struct FormantMurmur {
    voice: MurmurVoice,
    speaking: Param,
    pitch_param: Param,
    energy: Param,
    spoken: Arc<AtomicU32>,
    said_vowel: Param,
    said_semitones: Param,
    /// The value of `spoken` already acted on.
    heard: u32,
    source: Oscillator,
    soft: Oscillator,
    noise: Noise,
    formant: [Smoothed; 2],
    target: (f32, f32),
    pitch: Smoothed,
    pitch_target: f32,
    level: Smoothed,
    filters: [BiquadState; 3],
    coeffs: [BiquadCoeffs; 3],
    /// Frames left in the current syllable, and its total length.
    remaining: f32,
    length: f32,
    silent: bool,
    vibrato_phase: f32,
    control: usize,
}

impl FormantMurmur {
    /// A murmuring voice; `seed` fixes the syllables it will choose.
    ///
    /// The voice's numbers are held to the ranges the model is defined
    /// for (a NaN takes the default): `pitch` 20..2000 Hz, `range` 0..48
    /// semitones, `rate` 0.5..40, `brightness` 0.25..4, `glide` 0.001..2 s,
    /// `dip` and `edge` 0..1, `vibrato` 0..0.5, `vibrato_hz` 0.1..20,
    /// `gain` 0..8.
    #[must_use]
    pub fn new(voice: MurmurVoice, seed: u32) -> (Self, MurmurControls) {
        let base = MurmurVoice::default();
        let held = |value: f32, fallback: f32, lo: f32, hi: f32| {
            crate::num::finite_or(value, fallback).limit(lo, hi)
        };
        let voice = MurmurVoice {
            pitch: held(voice.pitch, base.pitch, 20.0, 2000.0),
            range: held(voice.range, base.range, 0.0, 48.0),
            rate: held(voice.rate, base.rate, 0.5, 40.0),
            brightness: held(voice.brightness, base.brightness, 0.25, 4.0),
            glide: held(voice.glide, base.glide, 0.001, 2.0),
            dip: held(voice.dip, base.dip, 0.0, 1.0),
            edge: held(voice.edge, base.edge, 0.0, 1.0),
            vibrato: held(voice.vibrato, base.vibrato, 0.0, 0.5),
            vibrato_hz: held(voice.vibrato_hz, base.vibrato_hz, 0.1, 20.0),
            gain: held(voice.gain, base.gain, 0.0, 8.0),
        };
        let controls = MurmurControls {
            speaking: Param::new(1.0),
            pitch: Param::new(1.0),
            energy: Param::new(1.0),
            spoken: Arc::new(AtomicU32::new(0)),
            said_vowel: Param::new(0.0),
            said_semitones: Param::new(0.0),
        };
        let flat = BiquadCoeffs::design(FilterKind::BandPass, 48_000.0, 500.0, 4.0, 0.0);
        let murmur = Self {
            voice,
            speaking: controls.speaking.clone(),
            pitch_param: controls.pitch.clone(),
            energy: controls.energy.clone(),
            spoken: Arc::clone(&controls.spoken),
            said_vowel: controls.said_vowel.clone(),
            said_semitones: controls.said_semitones.clone(),
            heard: 0,
            source: Oscillator::new(Waveform::Saw),
            soft: Oscillator::new(Waveform::Triangle),
            noise: Noise::new(NoiseColor::White, seed),
            formant: [
                Smoothed::new(600.0, voice.glide.max(0.005)),
                Smoothed::new(1300.0, voice.glide.max(0.005)),
            ],
            target: (600.0, 1300.0),
            pitch: Smoothed::new(voice.pitch, voice.glide.max(0.005)),
            pitch_target: voice.pitch,
            level: Smoothed::new(0.0, 0.012),
            filters: [BiquadState::default(); 3],
            coeffs: [flat; 3],
            remaining: 0.0,
            length: 1.0,
            silent: true,
            vibrato_phase: 0.0,
            control: 0,
        };
        (murmur, controls)
    }
}

impl Generator for FormantMurmur {
    fn render(&mut self, out: &mut [f32], sample_rate: f32) -> bool {
        let sample_rate = crate::num::rate(sample_rate);
        let voice = self.voice;
        self.take_spoken(sample_rate);
        for sample in out.iter_mut() {
            let energy = self.energy.get().limit(0.1, 4.0);
            if self.remaining <= 0.0 {
                self.next_syllable(sample_rate, energy);
            }
            let progress = 1.0 - self.remaining / self.length;
            self.remaining -= 1.0;

            if self.control == 0 {
                self.control = CONTROL;
                let f1 = self.formant[0].value();
                let f2 = self.formant[1].value();
                self.coeffs = [
                    BiquadCoeffs::design(FilterKind::BandPass, sample_rate, f1, 5.0, 0.0),
                    BiquadCoeffs::design(FilterKind::BandPass, sample_rate, f2, 7.0, 0.0),
                    BiquadCoeffs::design(
                        FilterKind::BandPass,
                        sample_rate,
                        2700.0 * voice.brightness,
                        6.0,
                        0.0,
                    ),
                ];
            }
            self.control -= 1;
            self.formant[0].tick(self.target.0, sample_rate);
            self.formant[1].tick(self.target.1, sample_rate);

            self.vibrato_phase += voice.vibrato_hz / sample_rate;
            self.vibrato_phase -= self.vibrato_phase.floor();
            let vibrato = 1.0 + voice.vibrato * (std::f32::consts::TAU * self.vibrato_phase).sin();
            let pitch = self.pitch.tick(self.pitch_target, sample_rate)
                * self.pitch_param.get().limit(0.25, 4.0)
                * vibrato;

            // A syllable swells and dips; a rest closes the mouth.
            let shape = (std::f32::consts::PI * progress).sin();
            let open = if self.silent {
                0.0
            } else {
                1.0 - voice.dip * (1.0 - shape)
            };
            let level = self.level.tick(open, sample_rate);

            let buzz = self.source.tick(pitch, sample_rate);
            let hum = self.soft.tick(pitch, sample_rate);
            let breath = self.noise.white() * 0.03;
            let excitation = buzz * voice.edge + hum * (1.0 - voice.edge) + breath;
            let voiced = self.filters[0].tick(&self.coeffs[0], excitation)
                + self.filters[1].tick(&self.coeffs[1], excitation) * 0.7
                + self.filters[2].tick(&self.coeffs[2], excitation) * 0.25;
            *sample = voiced * level * voice.gain * energy.sqrt() * 2.0;
        }
        true
    }

    /// Babble runs until it is stopped: unheard, it keeps its rhythm and
    /// its contour (so a syllable asked for with `say` is spent on time,
    /// not saved up for when the voice is heard) without making a sound.
    fn skip(&mut self, frames: usize, sample_rate: f32, _scratch: &mut [f32]) -> bool {
        let sample_rate = crate::num::rate(sample_rate);
        self.take_spoken(sample_rate);
        let energy = self.energy.get().limit(0.1, 4.0);
        let mut left = frames;
        // A syllable lasts at least ~9 frames at the lowest rate, so this
        // runs a bounded number of times for a block.
        while left > 0 {
            if self.remaining <= 0.0 {
                self.next_syllable(sample_rate, energy);
            }
            let take = (self.remaining.ceil() as usize).clamp(1, left);
            self.remaining -= take as f32;
            self.formant[0].advance(self.target.0, sample_rate, take);
            self.formant[1].advance(self.target.1, sample_rate, take);
            self.pitch.advance(self.pitch_target, sample_rate, take);
            let open = if self.silent { 0.0 } else { 1.0 };
            self.level.advance(open, sample_rate, take);
            left -= take;
        }
        self.vibrato_phase += self.voice.vibrato_hz / sample_rate * frames as f32;
        self.vibrato_phase -= self.vibrato_phase.floor();
        true
    }
}

impl FormantMurmur {
    /// A syllable asked for by the game starts at once, whatever the voice
    /// was doing.
    fn take_spoken(&mut self, sample_rate: f32) {
        let voice = self.voice;
        let spoken = self.spoken.load(Ordering::Acquire);
        if spoken != self.heard {
            self.heard = spoken;
            let vowel = VOWELS[self.said_vowel.get() as usize % VOWELS.len()];
            self.target = (vowel.0 * voice.brightness, vowel.1 * voice.brightness);
            let semitones = self.said_semitones.get().limit(-48.0, 48.0);
            self.pitch_target = voice.pitch * 2.0_f32.powf(semitones / 12.0);
            self.silent = false;
            self.length = sample_rate / voice.rate.max(0.5);
            self.remaining = self.length;
        }
    }

    /// Choose the next syllable, or a rest.
    fn next_syllable(&mut self, sample_rate: f32, energy: f32) {
        let voice = self.voice;
        let speaking = self.speaking.get() > 0.5;
        let rest = self.noise.unit() < 0.12;
        self.silent = !speaking || rest;
        let vowel = VOWELS[(self.noise.unit() * 6.0) as usize % 6];
        self.target = (vowel.0 * voice.brightness, vowel.1 * voice.brightness);
        let semitones = self.noise.white() * voice.range * 0.5;
        self.pitch_target = voice.pitch * 2.0_f32.powf(semitones / 12.0);
        let rate = (voice.rate * energy.sqrt()).max(0.5);
        self.length = sample_rate / rate * (0.7 + 0.6 * self.noise.unit());
        self.remaining = self.length;
    }
}

/// How a surface sounds under a tyre.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TyreSurface {
    /// Centre of the rolling noise at rest, in Hz.
    pub roll_hz: f32,
    /// Sharpness of the rolling band.
    pub roll_q: f32,
    /// Level of the rolling noise at full speed.
    pub roll_gain: f32,
    /// High-pass corner under the rolling noise, in Hz.
    pub highpass_hz: f32,
    /// Squeal pitch relative to dry tarmac.
    pub squeal_pitch: f32,
    /// Sharpness of the squeal.
    pub squeal_q: f32,
    /// Level of the squeal at full slip.
    pub squeal_gain: f32,
}

impl TyreSurface {
    /// Smooth sealed road: a low hum and a clear squeal.
    pub const TARMAC: Self = Self {
        roll_hz: 400.0,
        roll_q: 0.5,
        roll_gain: 0.2,
        highpass_hz: 100.0,
        squeal_pitch: 1.0,
        squeal_q: 1.5,
        squeal_gain: 0.5,
    };
    /// Loose stones: loud, bright rolling and a harsh scrub.
    pub const GRAVEL: Self = Self {
        roll_hz: 1200.0,
        roll_q: 1.2,
        roll_gain: 0.5,
        highpass_hz: 200.0,
        squeal_pitch: 1.1,
        squeal_q: 0.6,
        squeal_gain: 0.45,
    };
    /// Soft ground: dull rolling and a quiet, low scrub.
    pub const DIRT: Self = Self {
        roll_hz: 600.0,
        roll_q: 1.0,
        roll_gain: 0.4,
        highpass_hz: 60.0,
        squeal_pitch: 0.65,
        squeal_q: 0.5,
        squeal_gain: 0.35,
    };
    /// Ice: almost silent rolling and a thin, high squeal.
    pub const ICE: Self = Self {
        roll_hz: 800.0,
        roll_q: 2.0,
        roll_gain: 0.1,
        highpass_hz: 300.0,
        squeal_pitch: 1.35,
        squeal_q: 2.5,
        squeal_gain: 0.55,
    };
}

/// The handles that steer a [`TyreNoise`].
#[derive(Debug, Clone)]
pub struct TyreControls {
    /// Road speed, 0 stopped .. 1 top speed.
    pub speed: Param,
    /// Slip, 0 gripping .. 1 fully sliding.
    pub slip: Param,
    surface: [Param; 7],
}

impl TyreControls {
    /// Change the surface under the tyre; the sound glides to it.
    pub fn set_surface(&self, surface: &TyreSurface) {
        let values = [
            surface.roll_hz,
            surface.roll_q,
            surface.roll_gain,
            surface.highpass_hz,
            surface.squeal_pitch,
            surface.squeal_q,
            surface.squeal_gain,
        ];
        for (param, value) in self.surface.iter().zip(values) {
            param.set(value);
        }
    }
}

/// Tyre noise from speed and slip: a rolling band of noise whose pitch
/// and level rise with speed, and a resonant squeal that comes in with
/// slip. The surface sets the character of both.
pub struct TyreNoise {
    speed_param: Param,
    slip_param: Param,
    surface_params: [Param; 7],
    surface: [Smoothed; 7],
    speed: Smoothed,
    slip: Smoothed,
    roll_noise: Noise,
    squeal_noise: Noise,
    roll: BiquadState,
    highpass: BiquadState,
    squeal: [BiquadState; 2],
    coeffs: [BiquadCoeffs; 3],
    wobble: f32,
    control: usize,
}

impl TyreNoise {
    /// Tyre noise on `surface`; `seed` fixes its noise.
    #[must_use]
    pub fn new(surface: TyreSurface, seed: u32) -> (Self, TyreControls) {
        let values = [
            surface.roll_hz,
            surface.roll_q,
            surface.roll_gain,
            surface.highpass_hz,
            surface.squeal_pitch,
            surface.squeal_q,
            surface.squeal_gain,
        ];
        let controls = TyreControls {
            speed: Param::new(0.0),
            slip: Param::new(0.0),
            surface: values.map(Param::new),
        };
        let flat = BiquadCoeffs::design(FilterKind::BandPass, 48_000.0, 500.0, 1.0, 0.0);
        let tyre = Self {
            speed_param: controls.speed.clone(),
            slip_param: controls.slip.clone(),
            surface_params: controls.surface.clone(),
            surface: values.map(|value| Smoothed::new(value, 0.1)),
            speed: Smoothed::new(0.0, 0.05),
            slip: Smoothed::new(0.0, 0.03),
            roll_noise: Noise::new(NoiseColor::Pink, seed),
            squeal_noise: Noise::new(NoiseColor::White, seed.wrapping_mul(2_654_435_761)),
            roll: BiquadState::default(),
            highpass: BiquadState::default(),
            squeal: [BiquadState::default(); 2],
            coeffs: [flat; 3],
            wobble: 0.0,
            control: 0,
        };
        (tyre, controls)
    }
}

impl Generator for TyreNoise {
    fn render(&mut self, out: &mut [f32], sample_rate: f32) -> bool {
        let sample_rate = crate::num::rate(sample_rate);
        for sample in out.iter_mut() {
            let speed = self
                .speed
                .tick(self.speed_param.get().limit(0.0, 1.5), sample_rate);
            let slip = self
                .slip
                .tick(self.slip_param.get().limit(0.0, 1.0), sample_rate);
            if self.control == 0 {
                self.control = CONTROL;
                let mut s = [0.0_f32; 7];
                for (index, value) in s.iter_mut().enumerate() {
                    // The control period stands in for one tick of the smoother.
                    *value = self.surface[index].tick(
                        self.surface_params[index].get(),
                        sample_rate / CONTROL as f32,
                    );
                }
                self.wobble += (self.squeal_noise.white() - self.wobble) * 0.05;
                let roll_hz = s[0] * (1.0 + 1.2 * speed);
                let squeal_hz = 900.0 * s[4] * (1.0 + 0.35 * slip + 0.04 * self.wobble);
                self.coeffs = [
                    BiquadCoeffs::design(FilterKind::BandPass, sample_rate, roll_hz, s[1], 0.0),
                    BiquadCoeffs::design(FilterKind::HighPass, sample_rate, s[3], 0.707, 0.0),
                    BiquadCoeffs::design(
                        FilterKind::BandPass,
                        sample_rate,
                        squeal_hz,
                        6.0 * s[5],
                        0.0,
                    ),
                ];
            }
            self.control -= 1;
            let roll_gain = self.surface[2].value().limit(0.0, 8.0);
            let squeal_gain = self.surface[6].value().limit(0.0, 8.0);

            let rolling = self
                .roll
                .tick(&self.coeffs[0], self.roll_noise.tick() * 4.0);
            let rolling = self.highpass.tick(&self.coeffs[1], rolling);
            let raw = self.squeal_noise.white();
            let first = self.squeal[0].tick(&self.coeffs[2], raw);
            let squeal = self.squeal[1].tick(&self.coeffs[2], first);
            // Rolling rises quickly then flattens; squeal needs real slip and some speed.
            let roll_level = speed.min(1.0).sqrt() * roll_gain;
            let squeal_level = slip * slip * squeal_gain * (speed * 4.0).min(1.0) * 6.0;
            *sample = rolling * roll_level + squeal * squeal_level;
        }
        true
    }

    /// Rolls until it is stopped: unheard, it only follows its controls
    /// and its surface.
    fn skip(&mut self, frames: usize, sample_rate: f32, _scratch: &mut [f32]) -> bool {
        let sample_rate = crate::num::rate(sample_rate);
        self.speed
            .advance(self.speed_param.get().limit(0.0, 1.5), sample_rate, frames);
        self.slip
            .advance(self.slip_param.get().limit(0.0, 1.0), sample_rate, frames);
        // The surface moves once per control period, as in `render`.
        let periods = frames / CONTROL;
        for (smoother, param) in self.surface.iter_mut().zip(&self.surface_params) {
            smoother.advance(param.get(), sample_rate / CONTROL as f32, periods);
        }
        true
    }
}

/// The handles that steer a [`WindNoise`].
#[derive(Debug, Clone)]
pub struct WindControls {
    /// Airspeed, 0 still .. 1 a gale.
    pub speed: Param,
    /// How much the wind gusts (0 steady .. 1 very).
    pub gust: Param,
}

/// Wind from airspeed: low rumble that brightens and whistles as it
/// rises, with slow gusts. Stereo, the two sides decorrelated.
pub struct WindNoise {
    speed_param: Param,
    gust_param: Param,
    speed: Smoothed,
    noise: [Noise; 2],
    body: [f32; 2],
    whistle: [BiquadState; 2],
    whistle_coeffs: BiquadCoeffs,
    random: Noise,
    gust: f32,
    gust_target: f32,
    body_coeff: f32,
    control: usize,
}

impl WindNoise {
    /// Wind noise; `seed` fixes its gusts.
    #[must_use]
    pub fn new(seed: u32) -> (Self, WindControls) {
        let controls = WindControls {
            speed: Param::new(0.0),
            gust: Param::new(0.3),
        };
        let wind = Self {
            speed_param: controls.speed.clone(),
            gust_param: controls.gust.clone(),
            speed: Smoothed::new(0.0, 0.2),
            noise: [
                Noise::new(NoiseColor::Pink, seed),
                Noise::new(NoiseColor::Pink, seed.wrapping_add(0x9E37_79B9)),
            ],
            body: [0.0; 2],
            whistle: [BiquadState::default(); 2],
            whistle_coeffs: BiquadCoeffs::design(FilterKind::BandPass, 48_000.0, 800.0, 3.0, 0.0),
            random: Noise::new(NoiseColor::White, seed ^ 0x5bd1_e995),
            gust: 0.0,
            gust_target: 0.0,
            body_coeff: 0.0,
            control: 0,
        };
        (wind, controls)
    }
}

impl Generator for WindNoise {
    fn channels(&self) -> u16 {
        2
    }

    fn render(&mut self, out: &mut [f32], sample_rate: f32) -> bool {
        let sample_rate = crate::num::rate(sample_rate);
        for frame in out.as_chunks_mut::<2>().0 {
            let base = self
                .speed
                .tick(self.speed_param.get().limit(0.0, 1.5), sample_rate);
            if self.control == 0 {
                self.control = CONTROL;
                if self.random.unit() < 0.004 {
                    self.gust_target = self.random.white();
                }
                self.gust += (self.gust_target - self.gust) * 0.004;
                let gusty = (base
                    * (1.0 + self.gust_param.get().limit(0.0, 1.0) * self.gust * 0.6))
                    .max(0.0);
                self.body_coeff = one_pole_coeff(150.0 + 2500.0 * gusty.powf(1.5), sample_rate);
                self.whistle_coeffs = BiquadCoeffs::design(
                    FilterKind::BandPass,
                    sample_rate,
                    600.0 + 1200.0 * gusty,
                    3.0,
                    0.0,
                );
            }
            self.control -= 1;
            let gusty =
                (base * (1.0 + self.gust_param.get().limit(0.0, 1.0) * self.gust * 0.6)).max(0.0);
            let level = gusty * gusty;
            for channel in 0..2 {
                let raw = self.noise[channel].tick() * 3.0;
                self.body[channel] += (raw - self.body[channel]) * self.body_coeff;
                let whistle = self.whistle[channel].tick(&self.whistle_coeffs, raw);
                frame[channel] = (self.body[channel] + whistle * 0.35 * gusty) * level;
            }
        }
        true
    }

    /// Wind blows until it is stopped: unheard, it only follows its speed.
    fn skip(&mut self, frames: usize, sample_rate: f32, _scratch: &mut [f32]) -> bool {
        let sample_rate = crate::num::rate(sample_rate);
        self.speed
            .advance(self.speed_param.get().limit(0.0, 1.5), sample_rate, frames);
        true
    }
}

/// A single enveloped note: an oscillator through an [`Adsr`], with an
/// optional pitch sweep. The voice ends when the envelope does.
pub struct Tone {
    oscillator: Oscillator,
    envelope: Adsr,
    frequency: f32,
    /// Frequency multiplier applied per second (1 for a steady pitch).
    sweep: f32,
    gain: f32,
    /// How long the gate stays open, in seconds.
    seconds: f32,
    /// Frames until the gate closes: a whole count, so a note of any
    /// length closes on time (a float count stops moving at 2^24).
    hold: u64,
    started: bool,
    released: bool,
}

impl Tone {
    /// A note at `frequency` Hz held for `seconds` before its release.
    /// `frequency` is held to 1..24 000 Hz, `seconds` to 0..3600 and
    /// `gain` to ±8; a NaN takes 440 Hz, zero seconds and zero gain.
    #[must_use]
    pub fn new(
        waveform: Waveform,
        frequency: f32,
        seconds: f32,
        envelope: Adsr,
        gain: f32,
    ) -> Self {
        Self {
            oscillator: Oscillator::new(waveform),
            envelope,
            frequency: crate::num::finite_or(frequency, 440.0).limit(1.0, 24_000.0),
            sweep: 1.0,
            gain: crate::num::finite_or(gain, 0.0).limit(-8.0, 8.0),
            seconds: crate::num::finite_or(seconds, 0.0).limit(0.0, 3600.0),
            hold: 0,
            started: false,
            released: false,
        }
    }

    /// Glide the pitch by `octaves_per_second` (negative falls).
    #[must_use]
    pub fn with_sweep(mut self, octaves_per_second: f32) -> Self {
        self.sweep =
            2.0_f32.powf(crate::num::finite_or(octaves_per_second, 0.0).limit(-16.0, 16.0));
        self
    }

    /// Open the gate on the first frame, and count the frames it stays open.
    fn open(&mut self, sample_rate: f32) {
        if !self.started {
            self.started = true;
            self.envelope.gate(true);
            // At most 3600 s at 768 kHz: well inside a `u64`.
            self.hold = (f64::from(self.seconds) * f64::from(sample_rate)).ceil() as u64;
        }
    }
}

impl Generator for Tone {
    fn render(&mut self, out: &mut [f32], sample_rate: f32) -> bool {
        let sample_rate = crate::num::rate(sample_rate);
        self.open(sample_rate);
        let per_sample = self.sweep.powf(1.0 / sample_rate.max(1.0));
        for sample in out.iter_mut() {
            if self.hold == 0 && !self.released {
                self.released = true;
                self.envelope.gate(false);
            }
            self.hold = self.hold.saturating_sub(1);
            *sample = self.oscillator.tick(self.frequency, sample_rate)
                * self.envelope.tick(sample_rate)
                * self.gain;
            self.frequency = (self.frequency * per_sample).limit(1.0, sample_rate * 0.45);
        }
        !(self.released && self.envelope.is_idle())
    }

    /// Walks the envelope and the pitch sweep, and leaves the oscillator
    /// where it is: unheard, its phase does not matter.
    fn skip(&mut self, frames: usize, sample_rate: f32, _scratch: &mut [f32]) -> bool {
        let sample_rate = crate::num::rate(sample_rate);
        self.open(sample_rate);
        let per_sample = self.sweep.powf(1.0 / sample_rate.max(1.0));
        for _ in 0..frames {
            if self.hold == 0 && !self.released {
                self.released = true;
                self.envelope.gate(false);
            }
            self.hold = self.hold.saturating_sub(1);
            self.envelope.tick(sample_rate);
            if self.released && self.envelope.is_idle() {
                return false;
            }
        }
        let frames = i32::try_from(frames).unwrap_or(i32::MAX);
        self.frequency = (self.frequency * per_sample.powi(frames)).limit(1.0, sample_rate * 0.45);
        !(self.released && self.envelope.is_idle())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{goertzel, peak, rms};

    const RATE: f32 = 48_000.0;

    fn render(generator: &mut dyn Generator, frames: usize) -> Vec<f32> {
        let channels = usize::from(generator.channels());
        let mut out = vec![0.0_f32; frames * channels];
        for block in out.chunks_mut(128 * channels) {
            generator.render(block, RATE);
        }
        out
    }

    #[test]
    fn a_two_stroke_fires_once_per_cylinder_per_revolution() {
        // Two cylinders at 6000 rpm: 100 revolutions, 200 firings a second.
        let mut profile = EngineProfile::two_stroke(2);
        assert_eq!(profile.cycle_degrees, 360.0);
        assert_eq!(profile.firing_angles, [0.0, 180.0]);
        profile.jitter = 0.0;
        profile.variation = 0.0;
        profile.idle_hunt = 0.0;
        profile.overrun_crackle = 0.0;
        let (mut engine, controls) = CombustionEngine::new(profile, 1);
        controls.rpm.set(6000.0);
        controls.load.set(1.0);
        let out = render(&mut engine, 72_000);
        let steady = &crate::analysis::channel(&out, 2, 0)[48_000..];
        let firing = goertzel(steady, RATE, 200.0);
        assert!(firing > goertzel(steady, RATE, 150.0) * 5.0, "{firing}");
        assert!(firing > goertzel(steady, RATE, 100.0) * 2.0, "{firing}");
    }

    #[test]
    fn an_unheard_engine_arrives_at_the_speed_and_load_it_was_given() {
        let (mut engine, controls) = CombustionEngine::new(EngineProfile::inline(4), 3);
        engine.prepare(RATE);
        controls.rpm.set(4000.0);
        controls.load.set(0.75);
        controls.gain.set(2.0);
        let mut scratch = [0.0_f32; 256];
        assert!(engine.skip(48_000, RATE, &mut scratch));
        assert!(
            (engine.rpm.value() - 4000.0).abs() < 1.0,
            "{}",
            engine.rpm.value()
        );
        assert!((engine.load.value() - 0.75).abs() < 1e-3);
        assert!((engine.gain.value() - 2.0).abs() < 1e-3);
        // A speed past the profile's limit is held to it, as when heard.
        controls.rpm.set(1.0e9);
        assert!(engine.skip(48_000, RATE, &mut scratch));
        let limit = engine.profile.max_rpm * 1.2;
        assert!(
            (engine.rpm.value() - limit).abs() < 1.0,
            "{}",
            engine.rpm.value()
        );
        // A speed that is not a number is no target: the engine holds.
        controls.rpm.set(f32::NAN);
        assert!(engine.skip(48_000, RATE, &mut scratch));
        assert!(
            (engine.rpm.value() - limit).abs() < 1.0,
            "{}",
            engine.rpm.value()
        );
    }

    #[test]
    fn an_unheard_murmur_keeps_its_rhythm_and_spends_what_it_was_asked_to_say() {
        let (mut murmur, controls) = FormantMurmur::new(MurmurVoice::default(), 5);
        controls.speaking.set(0.0);
        controls.say(2, 12.0);
        let mut scratch = [0.0_f32; 64];
        assert!(murmur.skip(100, RATE, &mut scratch));
        // The syllable asked for began at once and has run 100 frames.
        let voice = murmur.voice;
        assert_eq!(
            murmur.target,
            (
                VOWELS[2].0 * voice.brightness,
                VOWELS[2].1 * voice.brightness
            )
        );
        assert!((murmur.pitch_target - voice.pitch * 2.0).abs() < 1e-3);
        assert!(!murmur.silent);
        assert!((murmur.length - murmur.remaining - 100.0).abs() < 1e-3);
        // Long after it, with nothing more said, the voice is at rest.
        assert!(murmur.skip(96_000, RATE, &mut scratch));
        assert!(murmur.silent);
        assert!(murmur.level.value() < 1e-3);
        assert!((0.0..1.0).contains(&murmur.vibrato_phase));
    }

    #[test]
    fn the_engine_fires_at_the_rate_its_rpm_and_layout_give() {
        // A four-stroke four at 3000 rpm fires 100 times a second.
        let mut profile = EngineProfile::inline(4);
        profile.jitter = 0.0;
        profile.variation = 0.0;
        profile.idle_hunt = 0.0;
        profile.overrun_crackle = 0.0;
        let (mut engine, controls) = CombustionEngine::new(profile, 1);
        controls.rpm.set(3000.0);
        controls.load.set(1.0);
        let out = render(&mut engine, 96_000);
        let left = crate::analysis::channel(&out, 2, 0);
        let steady = &left[48_000..];
        let firing = goertzel(steady, RATE, 100.0);
        assert!(firing > 0.005, "{firing}");
        assert!(firing > goertzel(steady, RATE, 75.0) * 5.0);
        assert!(firing > goertzel(steady, RATE, 137.0) * 5.0);
        assert!(peak(&out) <= 1.0);
        // Opening the throttle is louder than coasting.
        controls.load.set(0.0);
        let coasting = render(&mut engine, 96_000);
        assert!(rms(&out[96_000..]) > rms(&coasting[96_000..]) * 1.3);
    }

    #[test]
    fn tyres_and_wind_follow_their_controls() {
        let (mut tyre, controls) = TyreNoise::new(TyreSurface::TARMAC, 3);
        assert!(rms(&render(&mut tyre, 24_000)) < 1.0e-4);
        controls.speed.set(1.0);
        let rolling = render(&mut tyre, 48_000);
        assert!(rms(&rolling[24_000..]) > 0.005);
        controls.slip.set(1.0);
        let sliding = render(&mut tyre, 48_000);
        assert!(rms(&sliding[24_000..]) > rms(&rolling[24_000..]) * 1.5);
        assert!(peak(&sliding).is_finite());

        let (mut wind, controls) = WindNoise::new(5);
        controls.speed.set(0.2);
        let breeze = render(&mut wind, 96_000);
        controls.speed.set(1.0);
        let gale = render(&mut wind, 96_000);
        assert!(rms(&gale[96_000..]) > rms(&breeze[96_000..]) * 4.0);
    }

    #[test]
    fn the_murmur_speaks_and_falls_silent_and_a_tone_ends() {
        let (mut murmur, controls) = FormantMurmur::new(MurmurVoice::default(), 9);
        let speech = render(&mut murmur, 96_000);
        assert!(rms(&speech) > 0.005, "{}", rms(&speech));
        assert!(peak(&speech) < 1.5);
        controls.speaking.set(0.0);
        let quiet = render(&mut murmur, 96_000);
        assert!(rms(&quiet[48_000..]) < 1.0e-3);
        // Asked for one syllable, it says exactly one and stops again.
        controls.say(2, 3.0);
        let syllable = render(&mut murmur, 48_000);
        assert!(rms(&syllable[..4000]) > 0.005, "{}", rms(&syllable[..4000]));
        assert!(rms(&syllable[24_000..]) < 1.0e-3);

        let mut tone = Tone::new(
            Waveform::Sine,
            880.0,
            0.05,
            Adsr::new(0.002, 0.02, 0.7, 0.05),
            0.5,
        );
        let mut out = vec![0.0_f32; 128];
        let mut blocks = 0;
        while tone.render(&mut out, RATE) && blocks < 1000 {
            blocks += 1;
        }
        // 50 ms held plus a 50 ms release is about 37 blocks of 128.
        assert!((18..=60).contains(&blocks), "{blocks}");
    }

    #[test]
    fn an_idling_engine_keeps_no_state_in_the_denormal_range() {
        // Between firings the pulse states run down. A denormal is
        // neither zero nor normal, and arithmetic on one can cost ten
        // times a normal operation: an idling engine must not sit there.
        let layouts = [
            EngineProfile::inline(4),
            EngineProfile::cross_plane_v8(),
            EngineProfile::inline(12),
            EngineProfile::v_twin(),
        ];
        for profile in layouts {
            for rpm in [600.0, 900.0, 1500.0, 2500.0] {
                let (mut engine, controls) = CombustionEngine::new(profile.clone(), 5);
                controls.rpm.set(rpm);
                let mut out = vec![0.0_f32; 256];
                let mut worst = 0_usize;
                for _ in 0..750 {
                    engine.render(&mut out, RATE);
                    let states = engine
                        .pulse
                        .iter()
                        .chain(&engine.round)
                        .chain([&engine.pop])
                        .chain(engine.paths.iter().flat_map(|path| {
                            [
                                &path.header_damp,
                                &path.pipe_damp,
                                &path.dc_in,
                                &path.dc_out,
                            ]
                        }));
                    worst += states
                        .filter(|state| **state != 0.0 && !state.is_normal())
                        .count();
                }
                assert_eq!(
                    worst,
                    0,
                    "{} cylinders at {rpm} rpm",
                    profile.firing_angles.len()
                );
                assert!(
                    out.iter()
                        .all(|sample| *sample == 0.0 || sample.is_normal())
                );
            }
        }
    }

    #[test]
    fn hostile_profiles_controls_and_rates_render_finite_sound() {
        let hostile = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            -1.0,
            40.0,
            1.0e30,
            -3.0e38,
        ];
        for bad in hostile {
            let profile = EngineProfile {
                cycle_degrees: bad,
                firing_angles: vec![bad; 40],
                banks: vec![7; 40],
                idle_rpm: bad,
                max_rpm: bad,
                pulse_ms: bad,
                sharpness: bad,
                pulse_noise: bad,
                header_ms: bad,
                header_reflection: bad,
                pipe_ms: bad,
                pipe_reflection: bad,
                damping: bad,
                stereo_spread: bad,
                muffler_hz: bad,
                muffler_q: bad,
                open_up_hz: bad,
                off_throttle: bad,
                intake: bad,
                intake_hz: bad,
                intake_q: bad,
                jitter: bad,
                variation: bad,
                idle_hunt: bad,
                overrun_crackle: bad,
                gain: bad,
            };
            let voice = MurmurVoice {
                pitch: bad,
                range: bad,
                rate: bad,
                brightness: bad,
                glide: bad,
                dip: bad,
                edge: bad,
                vibrato: bad,
                vibrato_hz: bad,
                gain: bad,
            };
            let surface = TyreSurface {
                roll_hz: bad,
                roll_q: bad,
                roll_gain: bad,
                highpass_hz: bad,
                squeal_pitch: bad,
                squeal_q: bad,
                squeal_gain: bad,
            };
            let audible = profile.clone().sanitized().gain > 0.0;
            let (engine, engine_controls) = CombustionEngine::new(profile, 1);
            let (murmur, murmur_controls) = FormantMurmur::new(voice, 2);
            let (tyre, tyre_controls) = TyreNoise::new(surface, 3);
            let (wind, wind_controls) = WindNoise::new(4);
            let tone = Tone::new(
                Waveform::Pulse(bad),
                bad,
                bad,
                Adsr::new(bad, bad, bad, bad),
                bad,
            )
            .with_sweep(bad);
            let mut generators: Vec<Box<dyn Generator>> = vec![
                Box::new(engine),
                Box::new(murmur),
                Box::new(tyre),
                Box::new(wind),
                Box::new(tone),
            ];
            for (round, value) in hostile.iter().enumerate() {
                engine_controls.rpm.set(*value);
                engine_controls.load.set(*value);
                engine_controls.gain.set(*value);
                murmur_controls.speaking.set(*value);
                murmur_controls.pitch.set(*value);
                murmur_controls.energy.set(*value);
                murmur_controls.say(round * 1_000_003, *value);
                tyre_controls.speed.set(*value);
                tyre_controls.slip.set(*value);
                tyre_controls.set_surface(&surface);
                wind_controls.speed.set(*value);
                wind_controls.gust.set(*value);
                for rate in [48_000.0, *value, 0.0] {
                    for generator in &mut generators {
                        generator.prepare(rate);
                        let mut out = vec![0.0_f32; 512];
                        generator.render(&mut out, rate);
                        assert!(
                            out.iter()
                                .all(|sample| sample.is_finite() && sample.abs() < 1.0e4),
                            "built with {bad}, steered with {value}, at {rate} Hz"
                        );
                    }
                }
            }
            // Put back to sane controls, each is still a generator.
            engine_controls.rpm.set(3000.0);
            engine_controls.load.set(1.0);
            engine_controls.gain.set(1.0);
            let mut out = vec![0.0_f32; 48_000];
            generators[0].render(&mut out, 48_000.0);
            assert!(out.iter().all(|sample| sample.is_finite()));
            if audible {
                assert!(
                    rms(&out[24_000..]) > 1.0e-4,
                    "the engine built with {bad} still runs"
                );
            }
        }
    }
}
