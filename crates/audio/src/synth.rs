//! Procedural sound: the generator seam, lock-free parameters, and the
//! building blocks a generator is made of.
//!
//! A [`Generator`] is a sample callback that runs on the audio thread as
//! the source of a voice, so it gets everything a voice gets — volume,
//! pitch, 3D, buses. The game steers it through [`Param`]s: shared
//! atomics, written from any thread and read by the generator without a
//! lock, which the generator smooths itself. Worked generators built
//! from these blocks live in [`crate::generators`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::num::Limit;

/// A sample callback that runs on the audio thread as a voice's source.
///
/// `render` must not allocate, lock or block.
pub trait Generator: Send {
    /// Samples per frame this generator writes (1 or 2).
    fn channels(&self) -> u16 {
        1
    }

    /// Size any internal buffers for `sample_rate`. Called once on the
    /// game thread before the generator crosses to the audio thread, so
    /// that `render` never has to allocate.
    fn prepare(&mut self, sample_rate: f32) {
        let _ = sample_rate;
    }

    /// Fill `out` (interleaved, a whole number of frames) at
    /// `sample_rate` frames per second. Return `false` to end the voice
    /// after this buffer.
    fn render(&mut self, out: &mut [f32], sample_rate: f32) -> bool;

    /// Move on by `frames` frames without producing them; return `false`
    /// once finished, as [`render`](Self::render) does. The engine calls
    /// this instead of `render` while the voice has no real slot (see
    /// `EngineConfig::max_real_voices`), so a one-shot that is never heard
    /// still ends on time. `scratch` is a buffer the engine lends, free to
    /// overwrite.
    ///
    /// The provided version renders into `scratch` and throws the result
    /// away: always right, but an unheard voice then costs what a heard
    /// one does. A generator that can move its state on more cheaply —
    /// a note only has to walk its envelope; a continuous sound only has
    /// to keep its controls current — should override it. Same rules as
    /// `render`: no allocation, no lock.
    fn skip(&mut self, frames: usize, sample_rate: f32, scratch: &mut [f32]) -> bool {
        let channels = usize::from(self.channels()).clamp(1, 2);
        let capacity = scratch.len() / channels;
        let mut left = frames;
        while left > 0 && capacity > 0 {
            let take = left.min(capacity);
            if !self.render(&mut scratch[..take * channels], sample_rate) {
                return false;
            }
            left -= take;
        }
        true
    }
}

/// A [`Generator`] made from a closure.
pub struct FnGenerator<F> {
    channels: u16,
    render: F,
}

impl<F> FnGenerator<F>
where
    F: FnMut(&mut [f32], f32) -> bool + Send,
{
    /// Wrap `render(out, sample_rate) -> keep_going` writing `channels`
    /// samples per frame.
    pub fn new(channels: u16, render: F) -> Self {
        Self { channels, render }
    }
}

impl<F> Generator for FnGenerator<F>
where
    F: FnMut(&mut [f32], f32) -> bool + Send,
{
    fn channels(&self) -> u16 {
        self.channels
    }

    fn render(&mut self, out: &mut [f32], sample_rate: f32) -> bool {
        (self.render)(out, sample_rate)
    }
}

/// A lock-free `f32` shared between the game and a generator.
///
/// Cloning shares the same value. Writes are wait-free; the reader sees
/// the latest value written and is expected to smooth it.
#[derive(Debug, Clone)]
pub struct Param(Arc<AtomicU32>);

impl Param {
    /// A parameter holding `value`.
    #[must_use]
    pub fn new(value: f32) -> Self {
        Self(Arc::new(AtomicU32::new(value.to_bits())))
    }

    /// Store a new value.
    pub fn set(&self, value: f32) {
        self.0.store(value.to_bits(), Ordering::Relaxed);
    }

    /// The latest value stored.
    #[must_use]
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

/// A one-pole smoother for values read from a [`Param`].
#[derive(Debug, Clone, Copy)]
pub struct Smoothed {
    value: f32,
    seconds: f32,
    coeff: f32,
    rate: f32,
}

impl Smoothed {
    /// A smoother starting at `value` that closes ~63% of a step every
    /// `seconds`. A `value` that is not a number starts at zero, and a
    /// target that is not a number is ignored by [`tick`](Self::tick).
    #[must_use]
    pub fn new(value: f32, seconds: f32) -> Self {
        Self {
            value: if value.is_finite() { value } else { 0.0 },
            seconds: seconds.limit(1.0e-4, 3600.0),
            coeff: 1.0,
            rate: 0.0,
        }
    }

    /// Move one sample towards `target` and return the smoothed value.
    #[inline]
    pub fn tick(&mut self, target: f32, sample_rate: f32) -> f32 {
        if sample_rate != self.rate {
            self.rate = sample_rate;
            self.coeff =
                (1.0 - (-1.0 / (self.seconds * sample_rate.max(1.0))).exp()).limit(0.0, 1.0);
        }
        // A target that is not a number is not a target: hold.
        if !target.is_finite() {
            return self.value;
        }
        let gap = target - self.value;
        if gap.abs() >= 1.0e-9 {
            self.value += gap * self.coeff;
        } else {
            // Arrive, rather than creep through ever smaller numbers —
            // also the way out if the value itself is not a number.
            self.value = target;
        }
        self.value
    }

    /// The current smoothed value.
    #[must_use]
    pub fn value(&self) -> f32 {
        self.value
    }

    /// Move `frames` samples towards `target` at once (what `frames`
    /// calls of [`tick`](Self::tick) would do, in closed form) and return
    /// the value.
    pub(crate) fn advance(&mut self, target: f32, sample_rate: f32, frames: usize) -> f32 {
        if frames == 0 {
            return self.value;
        }
        self.tick(target, sample_rate);
        if frames > 1 && target.is_finite() {
            let steps = i32::try_from(frames - 1).unwrap_or(i32::MAX);
            self.value = target + (self.value - target) * (1.0 - self.coeff).powi(steps);
            // Arrived — or the value is not a number, which compares
            // false and is replaced.
            let gap = (target - self.value).abs();
            if gap < 1.0e-9 || gap.is_nan() {
                self.value = target;
            }
        }
        self.value
    }
}

/// The shape of an [`Oscillator`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Waveform {
    /// A pure sine.
    Sine,
    /// A band-limited rising sawtooth.
    Saw,
    /// A band-limited square.
    Square,
    /// A band-limited pulse with the given duty cycle (0..1).
    Pulse(f32),
    /// A band-limited triangle.
    Triangle,
}

/// The residual that rounds off a unit step at phase 0 (`PolyBLEP`).
#[inline]
fn poly_blep(t: f32, dt: f32) -> f32 {
    if t < dt {
        let x = t / dt;
        2.0 * x - x * x - 1.0
    } else if t > 1.0 - dt {
        let x = (t - 1.0) / dt;
        x * x + 2.0 * x + 1.0
    } else {
        0.0
    }
}

/// A band-limited oscillator: its discontinuities are rounded so the
/// harmonics above Nyquist do not fold back as aliasing.
#[derive(Debug, Clone, Copy)]
pub struct Oscillator {
    waveform: Waveform,
    phase: f32,
    integrator: f32,
}

impl Oscillator {
    /// An oscillator of the given shape starting at phase 0.
    #[must_use]
    pub fn new(waveform: Waveform) -> Self {
        Self {
            waveform,
            phase: 0.0,
            integrator: -1.0,
        }
    }

    /// Change the shape.
    pub fn set_waveform(&mut self, waveform: Waveform) {
        self.waveform = waveform;
    }

    /// The current phase in `[0, 1)`.
    #[must_use]
    pub fn phase(&self) -> f32 {
        self.phase
    }

    /// Produce one sample in `[-1, 1]` at `frequency` Hz and advance.
    #[inline]
    pub fn tick(&mut self, frequency: f32, sample_rate: f32) -> f32 {
        let dt = (frequency / sample_rate.max(1.0)).limit(0.0, 0.5);
        let t = self.phase;
        let pulse = |width: f32| {
            let mut value = if t < width { 1.0 } else { -1.0 };
            value += poly_blep(t, dt);
            let shifted = t + 1.0 - width;
            value -= poly_blep(shifted - shifted.floor(), dt);
            value
        };
        let out = match self.waveform {
            Waveform::Sine => (std::f32::consts::TAU * t).sin(),
            Waveform::Saw => 2.0 * t - 1.0 - poly_blep(t, dt),
            Waveform::Square => pulse(0.5),
            Waveform::Pulse(width) => pulse(width.limit(0.02, 0.98)),
            Waveform::Triangle => {
                // The integral of a band-limited square, leaked slightly
                // so rounding cannot walk it off centre.
                self.integrator += 4.0 * dt * pulse(0.5);
                self.integrator *= 1.0 - 0.05 * dt;
                self.integrator
            }
        };
        self.phase += dt;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }
        out
    }
}

/// The spectrum of a [`Noise`] source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoiseColor {
    /// Equal power per hertz.
    White,
    /// Equal power per octave (−3 dB/octave).
    Pink,
    /// −6 dB/octave: a rumble.
    Brown,
}

/// A seeded noise source; the same seed gives the same samples.
#[derive(Debug, Clone, Copy)]
pub struct Noise {
    color: NoiseColor,
    state: u32,
    pink: [f32; 7],
    brown: f32,
}

impl Noise {
    /// A noise source of the given colour and seed.
    #[must_use]
    pub fn new(color: NoiseColor, seed: u32) -> Self {
        Self {
            color,
            state: seed | 1,
            pink: [0.0; 7],
            brown: 0.0,
        }
    }

    /// One uniformly distributed sample in `[-1, 1)`, whatever the colour.
    #[inline]
    pub fn white(&mut self) -> f32 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.state = x;
        (x >> 8) as f32 * (2.0 / 16_777_216.0) - 1.0
    }

    /// One uniformly distributed value in `[0, 1)`.
    #[inline]
    pub fn unit(&mut self) -> f32 {
        (self.white() + 1.0) * 0.5
    }

    /// One sample of the configured colour, roughly within `[-1, 1]`.
    #[expect(
        clippy::excessive_precision,
        reason = "the pinking filter's coefficients as published"
    )]
    #[inline]
    pub fn tick(&mut self) -> f32 {
        let white = self.white();
        match self.color {
            NoiseColor::White => white,
            NoiseColor::Pink => {
                let p = &mut self.pink;
                p[0] = 0.998_86 * p[0] + white * 0.055_517_9;
                p[1] = 0.993_32 * p[1] + white * 0.075_075_9;
                p[2] = 0.969_00 * p[2] + white * 0.153_852_0;
                p[3] = 0.866_50 * p[3] + white * 0.310_485_6;
                p[4] = 0.550_00 * p[4] + white * 0.532_952_2;
                p[5] = -0.761_6 * p[5] - white * 0.016_898_0;
                let out = p[0] + p[1] + p[2] + p[3] + p[4] + p[5] + p[6] + white * 0.536_2;
                p[6] = white * 0.115_926;
                out * 0.11
            }
            NoiseColor::Brown => {
                self.brown = (self.brown + 0.02 * white) / 1.02;
                self.brown * 3.5
            }
        }
    }
}

/// How close (-120 dB) an envelope segment comes to its goal before it
/// arrives there.
const ENVELOPE_FLOOR: f32 = 1.0e-6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdsrStage {
    Idle,
    Attack,
    Decay,
    Release,
}

/// An attack–decay–sustain–release envelope.
#[derive(Debug, Clone, Copy)]
pub struct Adsr {
    /// Time to rise to full level, in seconds.
    pub attack: f32,
    /// Time to fall to the sustain level, in seconds.
    pub decay: f32,
    /// Level held while the gate stays open (0..1; below 1e-6, -120 dB,
    /// it is silence).
    pub sustain: f32,
    /// Time to fall to silence after the gate closes, in seconds.
    pub release: f32,
    stage: AdsrStage,
    level: f32,
}

impl Adsr {
    /// An idle envelope with the given times (seconds) and sustain level.
    #[must_use]
    pub fn new(attack: f32, decay: f32, sustain: f32, release: f32) -> Self {
        Self {
            attack,
            decay,
            sustain,
            release,
            stage: AdsrStage::Idle,
            level: 0.0,
        }
    }

    /// Open (`true`) or close (`false`) the gate.
    pub fn gate(&mut self, on: bool) {
        self.stage = if on {
            AdsrStage::Attack
        } else if self.stage == AdsrStage::Idle {
            AdsrStage::Idle
        } else {
            AdsrStage::Release
        };
    }

    /// Whether the envelope has finished its release (or never started).
    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.stage == AdsrStage::Idle
    }

    /// The level for the next sample.
    #[inline]
    pub fn tick(&mut self, sample_rate: f32) -> f32 {
        // Exponential segments reach 0.1% of their span in the stated time.
        let rate = |seconds: f32| 6.9 / (seconds.max(1.0e-4) * sample_rate.max(1.0));
        match self.stage {
            AdsrStage::Idle => self.level = 0.0,
            AdsrStage::Attack => {
                self.level += 1.0 / (self.attack.max(1.0e-4) * sample_rate.max(1.0));
                if self.level >= 1.0 {
                    self.level = 1.0;
                    self.stage = AdsrStage::Decay;
                }
            }
            AdsrStage::Decay => {
                // A sustain below -120 dB is silence. The segment arrives
                // once it is within that of the sustain level rather than
                // creeping towards it for ever — with a sustain of zero
                // it would otherwise run down into subnormal numbers,
                // which cost many times a normal one in everything the
                // level multiplies.
                let sustain = self.sustain.limit(0.0, 1.0);
                let sustain = if sustain < ENVELOPE_FLOOR {
                    0.0
                } else {
                    sustain
                };
                let next = self.level + (sustain - self.level) * rate(self.decay).min(1.0);
                // Arrived: within the floor, or so close that a step no
                // longer moves the level at all.
                self.level = if (next - sustain).abs() < ENVELOPE_FLOOR || next == self.level {
                    sustain
                } else {
                    next
                };
            }
            AdsrStage::Release => {
                self.level -= self.level * rate(self.release).min(1.0);
                if self.level < 1.0e-4 {
                    self.level = 0.0;
                    self.stage = AdsrStage::Idle;
                }
            }
        }
        self.level
    }
}

/// The shape of an [`Lfo`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LfoShape {
    /// A sine.
    Sine,
    /// A triangle.
    Triangle,
    /// A rising ramp.
    Saw,
    /// A square.
    Square,
    /// A new random level every cycle.
    SampleHold,
}

/// A low-frequency oscillator for modulating other parameters.
#[derive(Debug, Clone, Copy)]
pub struct Lfo {
    /// The wave shape.
    pub shape: LfoShape,
    /// Cycles per second.
    pub rate_hz: f32,
    phase: f32,
    held: f32,
    random: Noise,
}

impl Lfo {
    /// An oscillator of the given shape and rate; `seed` drives sample-and-hold.
    #[must_use]
    pub fn new(shape: LfoShape, rate_hz: f32, seed: u32) -> Self {
        let mut random = Noise::new(NoiseColor::White, seed);
        Self {
            shape,
            rate_hz,
            phase: 0.0,
            held: random.white(),
            random,
        }
    }

    /// The value for the next sample, in `[-1, 1]`.
    #[inline]
    pub fn tick(&mut self, sample_rate: f32) -> f32 {
        let t = self.phase;
        let out = match self.shape {
            LfoShape::Sine => (std::f32::consts::TAU * t).sin(),
            LfoShape::Triangle => 1.0 - 4.0 * (t - 0.5).abs(),
            LfoShape::Saw => 2.0 * t - 1.0,
            LfoShape::Square => {
                if t < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            }
            LfoShape::SampleHold => self.held,
        };
        self.phase += (self.rate_hz / sample_rate.max(1.0)).limit(0.0, 1.0);
        if self.phase >= 1.0 {
            self.phase -= self.phase.floor();
            self.held = self.random.white();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{goertzel, rms, zero_crossings};

    /// A stereo generator that counts the frames it is asked for and ends
    /// after `length` of them.
    struct Counter {
        rendered: usize,
        length: usize,
    }

    impl Generator for Counter {
        fn channels(&self) -> u16 {
            2
        }

        fn render(&mut self, out: &mut [f32], _sample_rate: f32) -> bool {
            self.rendered += out.len() / 2;
            self.rendered < self.length
        }
    }

    #[test]
    fn the_provided_skip_renders_through_scratch_and_reports_the_end() {
        let mut scratch = [0.0_f32; 300];
        let mut long = Counter {
            rendered: 0,
            length: usize::MAX,
        };
        assert!(long.skip(1000, 48_000.0, &mut scratch));
        assert_eq!(long.rendered, 1000);
        let mut short = Counter {
            rendered: 0,
            length: 500,
        };
        // The scratch holds 150 frames: the fourth piece reaches the end,
        // and nothing is rendered after it.
        assert!(!short.skip(1000, 48_000.0, &mut scratch));
        assert_eq!(short.rendered, 600);
    }

    #[test]
    fn each_lfo_shape_has_its_value_at_the_quarter_points() {
        let cases = [
            (LfoShape::Sine, [0.0, 1.0, 0.0, -1.0]),
            (LfoShape::Triangle, [-1.0, 0.0, 1.0, 0.0]),
            (LfoShape::Saw, [-1.0, -0.5, 0.0, 0.5]),
            (LfoShape::Square, [1.0, 1.0, -1.0, -1.0]),
        ];
        for (shape, expected) in cases {
            // One cycle a second, read four times a second.
            let mut lfo = Lfo::new(shape, 1.0, 3);
            for want in expected {
                let got = lfo.tick(4.0);
                assert!((got - want).abs() < 1e-6, "{shape:?}: {got} for {want}");
            }
        }
    }

    #[test]
    fn closing_the_gate_of_an_idle_envelope_leaves_it_idle() {
        let mut adsr = Adsr::new(0.01, 0.1, 0.5, 0.2);
        adsr.gate(false);
        assert!(adsr.is_idle());
        assert_eq!(adsr.tick(48_000.0), 0.0);
        adsr.gate(true);
        assert!(!adsr.is_idle());
        assert!(adsr.tick(48_000.0) > 0.0);
    }

    #[test]
    fn an_oscillator_reports_its_phase_and_changes_shape_in_place() {
        let mut changed = Oscillator::new(Waveform::Saw);
        let mut sine = Oscillator::new(Waveform::Sine);
        assert_eq!(changed.phase(), 0.0);
        for _ in 0..12 {
            changed.tick(1000.0, 48_000.0);
            sine.tick(1000.0, 48_000.0);
        }
        assert!((changed.phase() - 0.25).abs() < 1e-5, "{}", changed.phase());
        // The new shape continues from the same phase.
        changed.set_waveform(Waveform::Sine);
        assert_eq!(changed.tick(1000.0, 48_000.0), sine.tick(1000.0, 48_000.0));
        assert_eq!(changed.phase(), sine.phase());
    }

    #[test]
    fn oscillators_hold_their_pitch_and_do_not_alias_much() {
        let rate = 48_000.0;
        for waveform in [
            Waveform::Sine,
            Waveform::Saw,
            Waveform::Square,
            Waveform::Triangle,
        ] {
            let mut osc = Oscillator::new(waveform);
            let out: Vec<f32> = (0..48_000).map(|_| osc.tick(1000.0, rate)).collect();
            let crossings = zero_crossings(&out[4800..]);
            assert!((895..=905).contains(&crossings), "{waveform:?} {crossings}");
            assert!(out.iter().all(|s| s.abs() < 1.6), "{waveform:?}");
        }
        // A 5 kHz saw has harmonics at 5, 10, 15, 20 kHz; the next would be
        // 25 kHz, folding to 23 kHz. Band-limiting keeps that fold small.
        let mut osc = Oscillator::new(Waveform::Saw);
        let out: Vec<f32> = (0..48_000).map(|_| osc.tick(5000.0, rate)).collect();
        let fundamental = goertzel(&out, rate, 5000.0);
        let alias = goertzel(&out, rate, 23_000.0);
        assert!(alias < fundamental * 0.08, "alias {alias} vs {fundamental}");
    }

    #[test]
    fn noise_colours_tilt_the_spectrum_as_named() {
        let band = |color: NoiseColor, frequency: f32| {
            let mut noise = Noise::new(color, 12_345);
            let out: Vec<f32> = (0..96_000).map(|_| noise.tick()).collect();
            // Average a few probes around the frequency to tame the variance.
            (0..16)
                .map(|k| goertzel(&out, 48_000.0, frequency * (1.0 + k as f32 * 0.01)))
                .sum::<f32>()
        };
        let white = band(NoiseColor::White, 200.0) / band(NoiseColor::White, 6400.0);
        let pink = band(NoiseColor::Pink, 200.0) / band(NoiseColor::Pink, 6400.0);
        let brown = band(NoiseColor::Brown, 200.0) / band(NoiseColor::Brown, 6400.0);
        assert!(white < 3.0, "{white}");
        assert!(pink > white && brown > pink * 2.0, "{white} {pink} {brown}");
        let mut noise = Noise::new(NoiseColor::White, 7);
        let out: Vec<f32> = (0..48_000).map(|_| noise.tick()).collect();
        assert!((rms(&out) - 0.577).abs() < 0.02);
    }

    #[test]
    fn the_envelope_walks_its_stages_and_params_cross_threads() {
        let mut env = Adsr::new(0.01, 0.05, 0.5, 0.1);
        env.gate(true);
        let rate = 48_000.0;
        let attack: Vec<f32> = (0..480).map(|_| env.tick(rate)).collect();
        assert!((attack[479] - 1.0).abs() < 0.01);
        for _ in 0..9600 {
            env.tick(rate);
        }
        assert!((env.tick(rate) - 0.5).abs() < 0.01);
        env.gate(false);
        for _ in 0..9600 {
            env.tick(rate);
        }
        assert!(env.is_idle());

        let param = Param::new(1.0);
        let shared = param.clone();
        shared.set(0.25);
        assert_eq!(param.get(), 0.25);
    }

    #[test]
    fn a_percussive_envelope_held_open_never_runs_into_subnormals() {
        // Sustain zero is the ordinary percussive shape. Held open, the
        // decay must arrive at zero, not creep through numbers so small
        // that every multiplication by them is slow.
        for (decay, sustain) in [(0.01, 0.0), (0.05, 0.0), (0.05, 1.0e-40), (2.0, 0.0)] {
            let mut env = Adsr::new(0.001, decay, sustain, 0.1);
            env.gate(true);
            for step in 0..48_000 * 8 {
                let level = env.tick(48_000.0);
                assert!(
                    level == 0.0 || level.is_normal(),
                    "decay {decay} s, sustain {sustain:e}: {level:e} at {step}"
                );
            }
            assert_eq!(env.tick(48_000.0), 0.0, "decay {decay} s arrives");
        }
        // A sustain that is heard is still reached and held.
        let mut env = Adsr::new(0.001, 0.05, 0.25, 0.1);
        env.gate(true);
        let held = (0..48_000).map(|_| env.tick(48_000.0)).last();
        assert_eq!(held, Some(0.25));
    }

    #[test]
    fn hostile_numbers_leave_every_block_finite() {
        let hostile = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            -1.0,
            1.0e30,
            3.0e38,
        ];
        for bad in hostile {
            for rate in [48_000.0, 0.0, bad] {
                for waveform in [
                    Waveform::Sine,
                    Waveform::Saw,
                    Waveform::Square,
                    Waveform::Pulse(bad),
                    Waveform::Triangle,
                ] {
                    let mut osc = Oscillator::new(waveform);
                    for _ in 0..64 {
                        assert!(osc.tick(bad, rate).is_finite(), "{waveform:?} {bad} {rate}");
                        assert!(osc.tick(440.0, rate).is_finite());
                    }
                }
                let mut env = Adsr::new(bad, bad, bad, bad);
                env.gate(true);
                let mut lfo = Lfo::new(LfoShape::SampleHold, bad, 0);
                let mut smoothed = Smoothed::new(bad, bad);
                for step in 0..256 {
                    if step == 128 {
                        env.gate(false);
                    }
                    assert!(env.tick(rate).is_finite(), "envelope {bad} {rate}");
                    assert!(lfo.tick(rate).is_finite(), "lfo {bad} {rate}");
                    assert!(
                        smoothed.tick(bad, rate).is_finite(),
                        "smoother {bad} {rate}"
                    );
                    assert!(smoothed.tick(0.5, rate).is_finite());
                }
            }
        }
        // A seed of zero is still a noise source.
        let mut noise = Noise::new(NoiseColor::Pink, 0);
        assert!((0..1000).map(|_| noise.tick()).any(|sample| sample != 0.0));
    }
}
