//! Bus effects: filters, equaliser, delay, reverb, dynamics, distortion
//! and chorus.
//!
//! Every effect processes a stereo block in place and is built on the
//! game thread (construction allocates its delay lines) before it crosses
//! to the audio thread, where processing allocates nothing. Parameters
//! are addressed by the `pub const` identifiers on each type and are
//! smoothed inside the effect, so a value set from a slider or blended by
//! a snapshot never steps the signal.
//!
//! # Hostile numbers
//!
//! Effects are total. Every parameter has a documented range: a value
//! outside it is held to the nearest end, and a NaN is ignored by
//! `set_param` (in a constructor it becomes the end of the range nearest
//! zero). A sample rate outside 1 kHz..768 kHz is held to that range.
//! Every `process` first scrubs its input — a NaN sample becomes silence
//! and anything beyond ±1024 is held there — so no filter state, delay
//! line or envelope can be poisoned, and nothing here can panic whatever
//! it is handed.

use crate::analysis::db_to_gain;
use crate::num::{self, BUS_LIMIT, Limit, scrub_block};
use crate::spsc::{self, RingReader, RingWriter};

/// A stereo, in-place audio processor that lives on a bus.
pub trait Effect: Send {
    /// Process one block; both slices have the same length.
    fn process(&mut self, left: &mut [f32], right: &mut [f32]);
    /// Set the parameter `param` (one of the type's `pub const` ids);
    /// unknown ids are ignored. The change is smoothed.
    fn set_param(&mut self, param: u32, value: f32);
    /// Report every parameter this effect has as `(id, current target)`.
    /// Called on the game thread when the effect is added to a bus, so a
    /// snapshot knows where each parameter started. The default reports
    /// none.
    fn params(&self, visit: &mut dyn FnMut(u32, f32)) {
        let _ = visit;
    }
    /// The range `set_param` holds `param` to, as `(lowest, highest)`, or
    /// `None` for an id this effect does not know or does not range.
    /// Asked on the game thread, when the effect is added to a bus, for
    /// each id [`params`](Self::params) reports, so the engine can hold a
    /// value to its range before it records or sends it. An effect that
    /// ranges any of those ids is taken to have reported all of its
    /// parameters: the engine then drops a setting for any other id. The
    /// default ranges nothing, and the engine forwards every finite value
    /// as it is.
    fn param_range(&self, param: u32) -> Option<(f32, f32)> {
        let _ = param;
        None
    }
    /// Clear all internal state (delay lines, envelopes) to silence.
    fn reset(&mut self);
}

/// A value far below audibility that keeps recursive filters out of
/// the denormal range, where arithmetic can be many times slower: added
/// inside a feedback path, it stops a decaying tail from ever getting
/// there.
pub(crate) const ANTI_DENORMAL: f32 = 1.0e-18;

/// The range of a wet, dry or level parameter (linear gain, either polarity).
const LEVEL: (f32, f32) = (-8.0, 8.0);

/// A one-pole parameter smoother that keeps its value inside a range.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Smooth {
    pub(crate) current: f32,
    pub(crate) target: f32,
    coeff: f32,
    lo: f32,
    hi: f32,
}

impl Smooth {
    /// A smoother at `value` (held to `range`) closing ~63% of a step
    /// every `seconds`.
    pub(crate) fn new(value: f32, range: (f32, f32), sample_rate: f32, seconds: f32) -> Self {
        let value = if value.is_nan() {
            0.0_f32.limit(range.0, range.1)
        } else {
            value.limit(range.0, range.1)
        };
        Self {
            current: value,
            target: value,
            coeff: one_pole_coeff(
                1.0 / (std::f32::consts::TAU * seconds.max(1.0e-4)),
                sample_rate,
            ),
            lo: range.0,
            hi: range.1,
        }
    }

    /// Aim at `value`, held to the range. A NaN is ignored.
    pub(crate) fn set(&mut self, value: f32) {
        if !value.is_nan() {
            self.target = value.limit(self.lo, self.hi);
        }
    }

    #[inline]
    pub(crate) fn next(&mut self) -> f32 {
        let gap = self.target - self.current;
        // Arrives when close, and also when `current` is somehow not a
        // number: the comparison is false for NaN.
        if gap.abs() >= 1.0e-9 {
            self.current += gap * self.coeff;
        } else {
            self.current = self.target;
        }
        self.current
    }

    /// Advance `steps` samples at once.
    pub(crate) fn advance(&mut self, steps: usize) -> f32 {
        let remain = (1.0 - self.coeff).powi(steps.min(1 << 20) as i32);
        let next = self.target + (self.current - self.target) * remain;
        self.current = if next.is_finite() { next } else { self.target };
        self.current
    }

    pub(crate) fn settled(&self) -> bool {
        (self.target - self.current).abs() <= 1.0e-6 * self.target.abs().max(1.0)
    }

    /// Jump to the target.
    pub(crate) fn snap(&mut self) {
        self.current = self.target;
    }

    /// The range every value is held to.
    pub(crate) fn range(&self) -> (f32, f32) {
        (self.lo, self.hi)
    }
}

/// The coefficient `k` of `state += (x - state) * k` for a one-pole
/// low-pass at `cutoff` Hz. Always in `0..=1`, whatever it is given.
#[must_use]
pub(crate) fn one_pole_coeff(cutoff: f32, sample_rate: f32) -> f32 {
    let cutoff = cutoff.limit(0.0, 1.0e6);
    (1.0 - (-std::f32::consts::TAU * cutoff / num::rate(sample_rate)).exp()).limit(0.0, 1.0)
}

/// The response shape of a [`Biquad`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterKind {
    /// 12 dB/octave low-pass.
    LowPass,
    /// 12 dB/octave high-pass.
    HighPass,
    /// Band-pass with unity gain at the centre.
    BandPass,
    /// Band-reject.
    Notch,
    /// Bell boost or cut of `gain_db` at the centre.
    Peaking,
    /// Shelf boosting or cutting below the corner.
    LowShelf,
    /// Shelf boosting or cutting above the corner.
    HighShelf,
}

/// The range of a filter corner in Hz (further held below Nyquist).
const FREQUENCY_RANGE: (f32, f32) = (10.0, 384_000.0);
/// The range of a filter's quality factor.
const Q_RANGE: (f32, f32) = (0.05, 100.0);
/// The range of a filter's gain in dB.
const GAIN_DB_RANGE: (f32, f32) = (-60.0, 60.0);

/// Normalised second-order filter coefficients. Held in double precision:
/// a corner a few hertz above zero puts the poles so close to the unit
/// circle that single precision cannot place them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoeffs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl BiquadCoeffs {
    /// Coefficients that pass the signal unchanged.
    const IDENTITY: Self = Self {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    /// Design a filter of `kind` at `frequency` Hz with quality `q`;
    /// `gain_db` matters only to the peaking and shelving kinds.
    ///
    /// Total: `sample_rate` is held to 1 kHz..768 kHz, `frequency` to
    /// 10 Hz..0.49 of the rate, `q` to 0.05..100 and `gain_db` to ±60;
    /// a NaN takes the low end of its range.
    #[must_use]
    pub fn design(
        kind: FilterKind,
        sample_rate: f32,
        frequency: f32,
        q: f32,
        gain_db: f32,
    ) -> Self {
        let rate = f64::from(num::rate(sample_rate));
        let frequency =
            f64::from(frequency.limit(FREQUENCY_RANGE.0, FREQUENCY_RANGE.1)).min(rate * 0.49);
        let q = f64::from(q.limit(Q_RANGE.0, Q_RANGE.1));
        let gain_db = f64::from(gain_db.limit(GAIN_DB_RANGE.0, GAIN_DB_RANGE.1));
        let w0 = std::f64::consts::TAU * frequency / rate;
        let (sin, cos) = w0.sin_cos();
        // 1 - cos(w) as 2 sin^2(w/2): the subtraction loses everything
        // at low corners.
        let half_sin = (w0 * 0.5).sin();
        let one_minus_cos = 2.0 * half_sin * half_sin;
        let one_plus_cos = 2.0 - one_minus_cos;
        let alpha = sin / (2.0 * q);
        let a = 10.0_f64.powf(gain_db / 40.0);
        let (b0, b1, b2, a0, a1, a2) = match kind {
            FilterKind::LowPass => (
                one_minus_cos * 0.5,
                one_minus_cos,
                one_minus_cos * 0.5,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            ),
            FilterKind::HighPass => (
                one_plus_cos * 0.5,
                -one_plus_cos,
                one_plus_cos * 0.5,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            ),
            FilterKind::BandPass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            FilterKind::Notch => (1.0, -2.0 * cos, 1.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            FilterKind::Peaking => (
                1.0 + alpha * a,
                -2.0 * cos,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos,
                1.0 - alpha / a,
            ),
            FilterKind::LowShelf => {
                let s = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos + s),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                    a * ((a + 1.0) - (a - 1.0) * cos - s),
                    (a + 1.0) + (a - 1.0) * cos + s,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                    (a + 1.0) + (a - 1.0) * cos - s,
                )
            }
            FilterKind::HighShelf => {
                let s = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos + s),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                    a * ((a + 1.0) + (a - 1.0) * cos - s),
                    (a + 1.0) - (a - 1.0) * cos + s,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos),
                    (a + 1.0) - (a - 1.0) * cos - s,
                )
            }
        };
        if a0.abs() < 1.0e-12 {
            return Self::IDENTITY;
        }
        let inv = 1.0 / a0;
        let coeffs = Self {
            b0: b0 * inv,
            b1: b1 * inv,
            b2: b2 * inv,
            a1: a1 * inv,
            a2: a2 * inv,
        };
        let finite = [coeffs.b0, coeffs.b1, coeffs.b2, coeffs.a1, coeffs.a2]
            .iter()
            .all(|value| value.is_finite());
        if finite { coeffs } else { Self::IDENTITY }
    }

    /// The filter's gain (linear magnitude) at `frequency` Hz.
    #[must_use]
    pub fn response(&self, sample_rate: f32, frequency: f32) -> f32 {
        let w = std::f64::consts::TAU * f64::from(frequency) / f64::from(num::rate(sample_rate));
        // Evaluated with 1 - cos terms so that it stays accurate where
        // the numerator and denominator both nearly cancel.
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let num_re = self.b0 + self.b1 * c1 + self.b2 * c2;
        let num_im = -(self.b1 * s1 + self.b2 * s2);
        let den_re = 1.0 + self.a1 * c1 + self.a2 * c2;
        let den_im = -(self.a1 * s1 + self.a2 * s2);
        let power =
            (num_re * num_re + num_im * num_im) / (den_re * den_re + den_im * den_im).max(1.0e-300);
        num::finite_or(power.sqrt() as f32, 0.0)
    }
}

/// The two delayed values of one channel of a biquad (transposed direct form II).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BiquadState {
    z1: f64,
    z2: f64,
}

impl BiquadState {
    #[inline]
    pub(crate) fn tick(&mut self, c: &BiquadCoeffs, x: f32) -> f32 {
        let x = f64::from(x);
        let y = c.b0 * x + self.z1;
        self.z1 = c.b1 * x - c.a1 * y + self.z2 + 1.0e-30;
        self.z2 = c.b2 * x - c.a2 * y;
        y as f32
    }

    /// Whether the state holds nothing but ordinary numbers.
    pub(crate) fn is_sane(&self) -> bool {
        self.z1.is_finite() && self.z2.is_finite()
    }
}

/// How often smoothed filter parameters are turned into coefficients.
const CONTROL_PERIOD: usize = 32;

/// A second-order filter with smoothed frequency, Q and gain.
pub struct Biquad {
    kind: FilterKind,
    sample_rate: f32,
    frequency: Smooth,
    q: Smooth,
    gain_db: Smooth,
    coeffs: BiquadCoeffs,
    state: [BiquadState; 2],
}

impl Biquad {
    /// Parameter: centre or corner frequency in Hz (10..384 000, and
    /// below 0.49 of the sample rate).
    pub const FREQUENCY: u32 = 0;
    /// Parameter: quality factor, 0.05..100 (0.707 is a flat pass-band).
    pub const Q: u32 = 1;
    /// Parameter: gain in dB, ±60 (peaking and shelving kinds).
    pub const GAIN_DB: u32 = 2;

    /// A filter of `kind` at `frequency` Hz. Out-of-range values are
    /// held to the ranges given on the parameter ids.
    #[must_use]
    pub fn new(sample_rate: f32, kind: FilterKind, frequency: f32, q: f32, gain_db: f32) -> Self {
        let sample_rate = num::rate(sample_rate);
        let frequency = Smooth::new(frequency, FREQUENCY_RANGE, sample_rate, 0.02);
        let q = Smooth::new(q, Q_RANGE, sample_rate, 0.02);
        let gain_db = Smooth::new(gain_db, GAIN_DB_RANGE, sample_rate, 0.02);
        Self {
            kind,
            sample_rate,
            coeffs: BiquadCoeffs::design(
                kind,
                sample_rate,
                frequency.target,
                q.target,
                gain_db.target,
            ),
            frequency,
            q,
            gain_db,
            state: [BiquadState::default(); 2],
        }
    }

    /// The coefficients currently in use.
    #[must_use]
    pub fn coeffs(&self) -> BiquadCoeffs {
        self.coeffs
    }
}

impl Effect for Biquad {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        scrub_block(left, BUS_LIMIT);
        scrub_block(right, BUS_LIMIT);
        if !(self.state[0].is_sane() && self.state[1].is_sane()) {
            self.state = [BiquadState::default(); 2];
        }
        for (l, r) in left
            .chunks_mut(CONTROL_PERIOD)
            .zip(right.chunks_mut(CONTROL_PERIOD))
        {
            if !(self.frequency.settled() && self.q.settled() && self.gain_db.settled()) {
                let frequency = self.frequency.advance(l.len());
                let q = self.q.advance(l.len());
                let gain = self.gain_db.advance(l.len());
                self.coeffs = BiquadCoeffs::design(self.kind, self.sample_rate, frequency, q, gain);
            }
            for sample in l.iter_mut() {
                *sample = self.state[0].tick(&self.coeffs, *sample);
            }
            for sample in r.iter_mut() {
                *sample = self.state[1].tick(&self.coeffs, *sample);
            }
        }
    }

    fn set_param(&mut self, param: u32, value: f32) {
        match param {
            Self::FREQUENCY => self.frequency.set(value),
            Self::Q => self.q.set(value),
            Self::GAIN_DB => self.gain_db.set(value),
            _ => {}
        }
    }

    fn params(&self, visit: &mut dyn FnMut(u32, f32)) {
        visit(Self::FREQUENCY, self.frequency.target);
        visit(Self::Q, self.q.target);
        visit(Self::GAIN_DB, self.gain_db.target);
    }

    fn param_range(&self, param: u32) -> Option<(f32, f32)> {
        match param {
            Self::FREQUENCY => Some(self.frequency.range()),
            Self::Q => Some(self.q.range()),
            Self::GAIN_DB => Some(self.gain_db.range()),
            _ => None,
        }
    }

    fn reset(&mut self) {
        self.state = [BiquadState::default(); 2];
        self.frequency.snap();
        self.q.snap();
        self.gain_db.snap();
        self.coeffs = BiquadCoeffs::design(
            self.kind,
            self.sample_rate,
            self.frequency.target,
            self.q.target,
            self.gain_db.target,
        );
    }
}

/// One band of a [`ParametricEq`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqBand {
    /// The band's shape.
    pub kind: FilterKind,
    /// Centre or corner frequency in Hz.
    pub frequency: f32,
    /// Quality factor.
    pub q: f32,
    /// Gain in dB.
    pub gain_db: f32,
}

/// A chain of filter bands. Parameter ids are
/// `band * ParametricEq::PARAMS_PER_BAND + Biquad::{FREQUENCY, Q, GAIN_DB}`.
pub struct ParametricEq {
    bands: Vec<Biquad>,
}

impl ParametricEq {
    /// Parameter ids reserved per band.
    pub const PARAMS_PER_BAND: u32 = 4;
    /// The most bands an equaliser holds; further ones are dropped.
    pub const MAX_BANDS: usize = 16;

    /// An equaliser with the given bands (at most
    /// [`MAX_BANDS`](Self::MAX_BANDS)), applied in order.
    #[must_use]
    pub fn new(sample_rate: f32, bands: &[EqBand]) -> Self {
        Self {
            bands: bands
                .iter()
                .take(Self::MAX_BANDS)
                .map(|band| {
                    Biquad::new(sample_rate, band.kind, band.frequency, band.q, band.gain_db)
                })
                .collect(),
        }
    }
}

impl Effect for ParametricEq {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        for band in &mut self.bands {
            band.process(left, right);
        }
    }

    fn set_param(&mut self, param: u32, value: f32) {
        let band = (param / Self::PARAMS_PER_BAND) as usize;
        if let Some(band) = self.bands.get_mut(band) {
            band.set_param(param % Self::PARAMS_PER_BAND, value);
        }
    }

    fn params(&self, visit: &mut dyn FnMut(u32, f32)) {
        for (index, band) in self.bands.iter().enumerate() {
            let base = index as u32 * Self::PARAMS_PER_BAND;
            band.params(&mut |param, value| visit(base + param, value));
        }
    }

    fn param_range(&self, param: u32) -> Option<(f32, f32)> {
        self.bands
            .get((param / Self::PARAMS_PER_BAND) as usize)?
            .param_range(param % Self::PARAMS_PER_BAND)
    }

    fn reset(&mut self) {
        for band in &mut self.bands {
            band.reset();
        }
    }
}

/// A circular delay line read at a fractional distance behind the write head.
#[derive(Debug, Clone)]
pub(crate) struct DelayLine {
    data: Vec<f32>,
    write: usize,
}

impl DelayLine {
    pub(crate) fn new(len: usize) -> Self {
        Self {
            data: vec![0.0; len.clamp(8, 1 << 26)],
            write: 0,
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, value: f32) {
        let len = self.data.len();
        if let Some(slot) = self.data.get_mut(self.write) {
            *slot = value;
        }
        self.write += 1;
        if self.write >= len {
            self.write = 0;
        }
    }

    /// The value written `delay` samples before the next write (`delay >= 1`).
    #[inline]
    pub(crate) fn read(&self, delay: f32) -> f32 {
        let len = self.data.len();
        let delay = delay.limit(1.0, (len - 2) as f32);
        let whole = (delay as usize).min(len - 1);
        let frac = delay - whole as f32;
        let a = (self.write + len - whole) % len;
        let b = if a == 0 { len - 1 } else { a - 1 };
        self.data[a] + (self.data[b] - self.data[a]) * frac
    }

    /// [`read`](Self::read) with four-point (Catmull-Rom) interpolation:
    /// flatter at high frequencies, for delays inside a feedback loop
    /// where every pass through the interpolator is paid again.
    #[inline]
    pub(crate) fn read_cubic(&self, delay: f32) -> f32 {
        let len = self.data.len();
        let delay = delay.limit(2.0, (len - 3) as f32);
        let whole = (delay as usize).min(len - 1);
        let t = delay - whole as f32;
        // Samples at delays whole-1, whole, whole+1, whole+2.
        let mut index = (self.write + len - whole + 1) % len;
        let mut taps = [0.0_f32; 4];
        for tap in &mut taps {
            *tap = self.data[index];
            index = if index == 0 { len - 1 } else { index - 1 };
        }
        let [p0, p1, p2, p3] = taps;
        let a = -0.5 * p0 + 1.5 * p1 - 1.5 * p2 + 0.5 * p3;
        let b = p0 - 2.5 * p1 + 2.0 * p2 - 0.5 * p3;
        let c = -0.5 * p0 + 0.5 * p2;
        ((a * t + b) * t + c) * t + p1
    }

    pub(crate) fn clear(&mut self) {
        self.data.fill(0.0);
    }
}

/// Settings for a [`Delay`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DelayParams {
    /// Left delay time in seconds (0.0005..`max_time`).
    pub time_left: f32,
    /// Right delay time in seconds (0.0005..`max_time`).
    pub time_right: f32,
    /// How much of the delayed signal is fed back (0..0.98).
    pub feedback: f32,
    /// Low-pass corner inside the feedback path, in Hz (20..24 000).
    pub damping_hz: f32,
    /// Level of the delayed signal (±8).
    pub wet: f32,
    /// Level of the direct signal (±8).
    pub dry: f32,
    /// Bounce echoes between the channels instead of keeping them apart.
    pub ping_pong: bool,
    /// The longest time either side may be set to, in seconds (0.01..10).
    pub max_time: f32,
}

impl Default for DelayParams {
    fn default() -> Self {
        Self {
            time_left: 0.3,
            time_right: 0.3,
            feedback: 0.35,
            damping_hz: 6000.0,
            wet: 0.35,
            dry: 1.0,
            ping_pong: false,
            max_time: 2.0,
        }
    }
}

const DAMPING_RANGE: (f32, f32) = (20.0, 24_000.0);

/// A stereo feedback delay. Changing the time glides (tape style).
pub struct Delay {
    sample_rate: f32,
    lines: [DelayLine; 2],
    time: [Smooth; 2],
    feedback: Smooth,
    wet: Smooth,
    dry: Smooth,
    damping_hz: f32,
    damp_coeff: f32,
    damp: [f32; 2],
    ping_pong: bool,
}

impl Delay {
    /// Parameter: left time in seconds (0.0005..`max_time`).
    pub const TIME_LEFT: u32 = 0;
    /// Parameter: right time in seconds (0.0005..`max_time`).
    pub const TIME_RIGHT: u32 = 1;
    /// Parameter: feedback amount (0..0.98).
    pub const FEEDBACK: u32 = 2;
    /// Parameter: feedback low-pass corner in Hz (20..24 000).
    pub const DAMPING_HZ: u32 = 3;
    /// Parameter: wet level (±8).
    pub const WET: u32 = 4;
    /// Parameter: dry level (±8).
    pub const DRY: u32 = 5;

    /// A delay with the given settings, each held to its range.
    #[must_use]
    pub fn new(sample_rate: f32, params: DelayParams) -> Self {
        let sample_rate = num::rate(sample_rate);
        let max_time = if params.max_time.is_nan() {
            2.0
        } else {
            params.max_time.limit(0.01, 10.0)
        };
        let len = (max_time * sample_rate) as usize + 8;
        let time = (0.0005, max_time);
        let damping_hz =
            num::finite_or(params.damping_hz, 6000.0).limit(DAMPING_RANGE.0, DAMPING_RANGE.1);
        Self {
            sample_rate,
            lines: [DelayLine::new(len), DelayLine::new(len)],
            time: [
                Smooth::new(params.time_left, time, sample_rate, 0.08),
                Smooth::new(params.time_right, time, sample_rate, 0.08),
            ],
            feedback: Smooth::new(params.feedback, (0.0, 0.98), sample_rate, 0.02),
            wet: Smooth::new(params.wet, LEVEL, sample_rate, 0.02),
            dry: Smooth::new(params.dry, LEVEL, sample_rate, 0.02),
            damping_hz,
            damp_coeff: one_pole_coeff(damping_hz, sample_rate),
            damp: [0.0; 2],
            ping_pong: params.ping_pong,
        }
    }
}

impl Effect for Delay {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        scrub_block(left, BUS_LIMIT);
        scrub_block(right, BUS_LIMIT);
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let feedback = self.feedback.next();
            let wet = self.wet.next();
            let dry = self.dry.next();
            let tap_l = self.lines[0].read(self.time[0].next() * self.sample_rate);
            let tap_r = self.lines[1].read(self.time[1].next() * self.sample_rate);
            self.damp[0] += (tap_l - self.damp[0]) * self.damp_coeff + ANTI_DENORMAL;
            self.damp[1] += (tap_r - self.damp[1]) * self.damp_coeff + ANTI_DENORMAL;
            if self.ping_pong {
                self.lines[0].push((*l + *r) * 0.5 + self.damp[1] * feedback);
                self.lines[1].push(self.damp[0] * feedback);
            } else {
                self.lines[0].push(*l + self.damp[0] * feedback);
                self.lines[1].push(*r + self.damp[1] * feedback);
            }
            *l = *l * dry + tap_l * wet;
            *r = *r * dry + tap_r * wet;
        }
    }

    fn set_param(&mut self, param: u32, value: f32) {
        match param {
            Self::TIME_LEFT => self.time[0].set(value),
            Self::TIME_RIGHT => self.time[1].set(value),
            Self::FEEDBACK => self.feedback.set(value),
            Self::DAMPING_HZ if !value.is_nan() => {
                self.damping_hz = value.limit(DAMPING_RANGE.0, DAMPING_RANGE.1);
                self.damp_coeff = one_pole_coeff(self.damping_hz, self.sample_rate);
            }
            Self::WET => self.wet.set(value),
            Self::DRY => self.dry.set(value),
            _ => {}
        }
    }

    fn params(&self, visit: &mut dyn FnMut(u32, f32)) {
        visit(Self::TIME_LEFT, self.time[0].target);
        visit(Self::TIME_RIGHT, self.time[1].target);
        visit(Self::FEEDBACK, self.feedback.target);
        visit(Self::DAMPING_HZ, self.damping_hz);
        visit(Self::WET, self.wet.target);
        visit(Self::DRY, self.dry.target);
    }

    fn param_range(&self, param: u32) -> Option<(f32, f32)> {
        match param {
            Self::TIME_LEFT | Self::TIME_RIGHT => Some(self.time[0].range()),
            Self::FEEDBACK => Some(self.feedback.range()),
            Self::DAMPING_HZ => Some(DAMPING_RANGE),
            Self::WET | Self::DRY => Some(LEVEL),
            _ => None,
        }
    }

    fn reset(&mut self) {
        for line in &mut self.lines {
            line.clear();
        }
        self.damp = [0.0; 2];
        for smooth in &mut self.time {
            smooth.snap();
        }
        self.feedback.snap();
        self.wet.snap();
        self.dry.snap();
    }
}

/// Named starting points for a [`Reverb`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReverbPreset {
    /// A furnished small room.
    SmallRoom,
    /// A medium room.
    Room,
    /// A concert hall.
    Hall,
    /// A very large stone space with a long, bright tail.
    Cathedral,
    /// A large, dark, diffuse cave.
    Cave,
    /// A dense, bright plate.
    Plate,
    /// A stadium: long pre-delay, long decay.
    Arena,
    /// A small tiled room: short and bright.
    Bathroom,
    /// A long hard tube.
    Tunnel,
}

/// Settings for a [`Reverb`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReverbParams {
    /// Scale of the delay network (0.2 tiny .. 3 enormous; 1 is a room).
    pub room_size: f32,
    /// Time for the tail to fall 60 dB, in seconds (0.05..600).
    pub decay: f32,
    /// How much faster high frequencies die (0 none .. 1 heavy).
    pub damping: f32,
    /// Gap before the first reflection, in seconds (0..0.25).
    pub pre_delay: f32,
    /// Smearing of the input (0 grainy .. 1 smooth).
    pub diffusion: f32,
    /// Slow movement of the delay lengths that breaks up ringing (0..1).
    pub modulation: f32,
    /// Level of the reverberated signal (±8).
    pub wet: f32,
    /// Level of the direct signal (±8; 0 on a send bus).
    pub dry: f32,
    /// Stereo width of the tail (0 mono .. 1 full).
    pub width: f32,
    /// High-pass corner applied to what enters the network, in Hz (1..2000).
    pub low_cut_hz: f32,
    /// Low-pass corner applied to what enters the network, in Hz (500..24 000).
    pub high_cut_hz: f32,
}

impl ReverbParams {
    /// The settings of a named preset, fully wet (for a send bus).
    #[must_use]
    pub fn preset(preset: ReverbPreset) -> Self {
        let (room_size, decay, damping, pre_delay, diffusion, modulation, low_cut_hz, high_cut_hz) =
            match preset {
                ReverbPreset::SmallRoom => (0.45, 0.45, 0.55, 0.004, 0.75, 0.15, 120.0, 9000.0),
                ReverbPreset::Room => (0.8, 0.9, 0.45, 0.010, 0.8, 0.2, 100.0, 11_000.0),
                ReverbPreset::Hall => (1.6, 2.4, 0.4, 0.022, 0.85, 0.3, 80.0, 12_000.0),
                ReverbPreset::Cathedral => (2.6, 6.0, 0.25, 0.045, 0.9, 0.35, 60.0, 13_000.0),
                ReverbPreset::Cave => (2.2, 4.0, 0.7, 0.030, 0.95, 0.5, 50.0, 6000.0),
                ReverbPreset::Plate => (0.7, 1.6, 0.15, 0.0, 1.0, 0.25, 150.0, 16_000.0),
                ReverbPreset::Arena => (3.0, 4.5, 0.5, 0.080, 0.8, 0.3, 90.0, 9000.0),
                ReverbPreset::Bathroom => (0.35, 0.7, 0.1, 0.002, 0.7, 0.1, 150.0, 15_000.0),
                ReverbPreset::Tunnel => (1.3, 3.2, 0.3, 0.012, 0.55, 0.15, 90.0, 10_000.0),
            };
        Self {
            room_size,
            decay,
            damping,
            pre_delay,
            diffusion,
            modulation,
            wet: 1.0,
            dry: 0.0,
            width: 1.0,
            low_cut_hz,
            high_cut_hz,
        }
    }
}

impl Default for ReverbParams {
    fn default() -> Self {
        Self::preset(ReverbPreset::Room)
    }
}

const FDN_LINES: usize = 8;
/// Delay-line lengths at `room_size` 1, in seconds: mutually incommensurate.
const FDN_TIMES: [f32; FDN_LINES] = [
    0.029_71, 0.037_13, 0.041_17, 0.043_73, 0.049_09, 0.053_33, 0.059_93, 0.067_31,
];
const FDN_MAX_SIZE: f32 = 3.0;
const OUT_LEFT: [f32; FDN_LINES] = [1.0, -1.0, 1.0, 1.0, -1.0, 1.0, -1.0, -1.0];
const OUT_RIGHT: [f32; FDN_LINES] = [1.0, 1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0];
/// Diffuser lengths in seconds, two per channel.
const DIFFUSER_TIMES: [[f32; 2]; 2] = [[0.004_77, 0.012_73], [0.005_13, 0.011_37]];
const UNIT: (f32, f32) = (0.0, 1.0);
const ROOM_RANGE: (f32, f32) = (0.2, FDN_MAX_SIZE);
const DECAY_RANGE: (f32, f32) = (0.05, 600.0);
const LOW_CUT_RANGE: (f32, f32) = (1.0, 2000.0);
const HIGH_CUT_RANGE: (f32, f32) = (500.0, 24_000.0);

struct Allpass {
    line: DelayLine,
    len: f32,
}

impl Allpass {
    #[inline]
    fn tick(&mut self, x: f32, g: f32) -> f32 {
        let delayed = self.line.read(self.len);
        let y = delayed - g * x;
        self.line.push(x + g * y);
        y
    }
}

/// A feedback-delay-network reverb: eight delay lines mixed through an
/// orthogonal matrix, with per-line damping, input diffusion, pre-delay
/// and slow modulation.
pub struct Reverb {
    sample_rate: f32,
    lines: Vec<DelayLine>,
    /// Current (slewed) and target length of each line, in samples.
    length: [f32; FDN_LINES],
    length_target: [f32; FDN_LINES],
    gain: [f32; FDN_LINES],
    gain_target: [f32; FDN_LINES],
    damp_state: [f32; FDN_LINES],
    /// Damping as the caller gave it (0..1), smoothed as a coefficient.
    damping: f32,
    damp_coeff: Smooth,
    diffusers: [[Allpass; 2]; 2],
    diffusion: Smooth,
    pre_delay: [DelayLine; 2],
    pre_delay_time: Smooth,
    low_cut: [f32; 2],
    low_cut_hz: f32,
    low_cut_coeff: f32,
    high_cut: [f32; 2],
    high_cut_hz: f32,
    high_cut_coeff: f32,
    wet: Smooth,
    dry: Smooth,
    width: Smooth,
    normalise: Smooth,
    room_size: f32,
    decay: f32,
    modulation: f32,
    lfo_phase: f32,
    control: usize,
}

impl Reverb {
    /// Parameter: network scale (0.2..3).
    pub const ROOM_SIZE: u32 = 0;
    /// Parameter: decay time (RT60) in seconds (0.05..600).
    pub const DECAY: u32 = 1;
    /// Parameter: high-frequency damping (0..1).
    pub const DAMPING: u32 = 2;
    /// Parameter: pre-delay in seconds (0..0.25).
    pub const PRE_DELAY: u32 = 3;
    /// Parameter: input diffusion (0..1).
    pub const DIFFUSION: u32 = 4;
    /// Parameter: modulation depth (0..1).
    pub const MODULATION: u32 = 5;
    /// Parameter: wet level (±8).
    pub const WET: u32 = 6;
    /// Parameter: dry level (±8).
    pub const DRY: u32 = 7;
    /// Parameter: stereo width (0..1).
    pub const WIDTH: u32 = 8;
    /// Parameter: input high-pass corner in Hz (1..2000).
    pub const LOW_CUT_HZ: u32 = 9;
    /// Parameter: input low-pass corner in Hz (500..24 000).
    pub const HIGH_CUT_HZ: u32 = 10;

    /// A reverb with the given settings, each held to its range.
    #[must_use]
    pub fn new(sample_rate: f32, params: ReverbParams) -> Self {
        let sample_rate = num::rate(sample_rate);
        let held =
            |value: f32, range: (f32, f32)| num::finite_or(value, range.0).limit(range.0, range.1);
        let lines = FDN_TIMES
            .iter()
            .map(|time| DelayLine::new((time * FDN_MAX_SIZE * 1.05 * sample_rate) as usize + 64))
            .collect();
        let diffuser = |time: f32| Allpass {
            line: DelayLine::new((time * sample_rate) as usize + 8),
            len: (time * sample_rate).max(1.0),
        };
        let pre_len = (0.25 * sample_rate) as usize + 8;
        let damping = held(params.damping, UNIT);
        let low_cut_hz = held(params.low_cut_hz, LOW_CUT_RANGE);
        let high_cut_hz = held(params.high_cut_hz, HIGH_CUT_RANGE);
        let mut reverb = Self {
            sample_rate,
            lines,
            length: [2.0; FDN_LINES],
            length_target: [2.0; FDN_LINES],
            gain: [0.0; FDN_LINES],
            gain_target: [0.0; FDN_LINES],
            damp_state: [0.0; FDN_LINES],
            damping,
            damp_coeff: Smooth::new(1.0 - damping * 0.8, (0.2, 1.0), sample_rate, 0.03),
            diffusers: [
                [
                    diffuser(DIFFUSER_TIMES[0][0]),
                    diffuser(DIFFUSER_TIMES[0][1]),
                ],
                [
                    diffuser(DIFFUSER_TIMES[1][0]),
                    diffuser(DIFFUSER_TIMES[1][1]),
                ],
            ],
            diffusion: Smooth::new(
                held(params.diffusion, UNIT) * 0.7,
                (0.0, 0.7),
                sample_rate,
                0.03,
            ),
            pre_delay: [DelayLine::new(pre_len), DelayLine::new(pre_len)],
            pre_delay_time: Smooth::new(params.pre_delay, (0.0, 0.25), sample_rate, 0.08),
            low_cut: [0.0; 2],
            low_cut_hz,
            low_cut_coeff: one_pole_coeff(low_cut_hz, sample_rate),
            high_cut: [0.0; 2],
            high_cut_hz,
            high_cut_coeff: one_pole_coeff(high_cut_hz, sample_rate),
            wet: Smooth::new(params.wet, LEVEL, sample_rate, 0.02),
            dry: Smooth::new(params.dry, LEVEL, sample_rate, 0.02),
            width: Smooth::new(params.width, UNIT, sample_rate, 0.02),
            normalise: Smooth::new(1.0, (0.0, 1.0), sample_rate, 0.03),
            room_size: held(params.room_size, ROOM_RANGE),
            decay: held(params.decay, DECAY_RANGE),
            modulation: held(params.modulation, UNIT),
            lfo_phase: 0.0,
            control: 0,
        };
        reverb.retarget();
        reverb.length = reverb.length_target;
        reverb.gain = reverb.gain_target;
        reverb.normalise.snap();
        reverb
    }

    /// Recompute line lengths and loop gains from size and decay.
    fn retarget(&mut self) {
        let size = self.room_size.limit(ROOM_RANGE.0, ROOM_RANGE.1);
        let decay = self.decay.limit(DECAY_RANGE.0, DECAY_RANGE.1);
        let mut mean_square = 0.0;
        for line in 0..FDN_LINES {
            let seconds = FDN_TIMES[line] * size;
            self.length_target[line] = (seconds * self.sample_rate).max(2.0);
            // Strictly below one: the network must always lose energy.
            self.gain_target[line] = 10.0_f32.powf(-3.0 * seconds / decay).limit(0.0, 0.9999);
            mean_square += self.gain_target[line] * self.gain_target[line];
        }
        mean_square /= FDN_LINES as f32;
        // Keep the tail's loudness independent of how long it rings.
        self.normalise
            .set((1.0 - mean_square).max(1.0e-4).sqrt() * std::f32::consts::FRAC_1_SQRT_2);
    }
}

#[inline]
fn hadamard8(v: &mut [f32; FDN_LINES]) {
    /// One over the square root of eight: keeps the mix orthonormal.
    const SCALE: f32 = 0.353_553_4;
    let mut span = 1;
    while span < FDN_LINES {
        let mut start = 0;
        while start < FDN_LINES {
            for i in start..start + span {
                let a = v[i];
                let b = v[i + span];
                v[i] = a + b;
                v[i + span] = a - b;
            }
            start += span * 2;
        }
        span *= 2;
    }
    for value in v.iter_mut() {
        *value *= SCALE;
    }
}

/// A cheap sine-like wave over a phase in `[0, 1)`.
#[inline]
fn parabolic_sine(phase: f32) -> f32 {
    let x = 2.0 * (phase - phase.floor()) - 1.0;
    4.0 * x * (1.0 - x.abs())
}

impl Effect for Reverb {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        scrub_block(left, BUS_LIMIT);
        scrub_block(right, BUS_LIMIT);
        let mod_depth = self.modulation * 0.0006 * self.sample_rate;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            if self.control == 0 {
                self.control = CONTROL_PERIOD;
                self.lfo_phase += 0.7 * CONTROL_PERIOD as f32 / self.sample_rate;
                self.lfo_phase -= self.lfo_phase.floor();
            }
            self.control -= 1;

            let wet = self.wet.next();
            let dry = self.dry.next();
            let width = self.width.next();
            let normalise = self.normalise.next();
            let damp = self.damp_coeff.next();
            let diffusion = self.diffusion.next();
            let pre = (self.pre_delay_time.next() * self.sample_rate).max(1.0);

            // Input conditioning: pre-delay, band limit, diffusion.
            let mut input = [*l + ANTI_DENORMAL, *r + ANTI_DENORMAL];
            for channel in 0..2 {
                self.pre_delay[channel].push(input[channel]);
                let mut x = self.pre_delay[channel].read(pre);
                self.low_cut[channel] += (x - self.low_cut[channel]) * self.low_cut_coeff;
                x -= self.low_cut[channel];
                self.high_cut[channel] += (x - self.high_cut[channel]) * self.high_cut_coeff;
                x = self.high_cut[channel];
                for stage in &mut self.diffusers[channel] {
                    x = stage.tick(x, diffusion);
                }
                input[channel] = x;
            }

            // Read the network, damp, mix, write back.
            let mut taps = [0.0_f32; FDN_LINES];
            let (mut out_l, mut out_r) = (0.0, 0.0);
            for line in 0..FDN_LINES {
                self.length[line] += (self.length_target[line] - self.length[line]) * 0.0005;
                self.gain[line] += (self.gain_target[line] - self.gain[line]) * 0.001;
                let wobble = parabolic_sine(self.lfo_phase + line as f32 * 0.125) * mod_depth;
                let tap = self.lines[line].read_cubic(self.length[line] + wobble + mod_depth);
                out_l += tap * OUT_LEFT[line];
                out_r += tap * OUT_RIGHT[line];
                self.damp_state[line] += (tap * self.gain[line] - self.damp_state[line]) * damp;
                taps[line] = self.damp_state[line];
            }
            hadamard8(&mut taps);
            for line in 0..FDN_LINES {
                // Cubic reads can overshoot a little on every pass; the
                // hold keeps a pathological input from compounding.
                self.lines[line].push((taps[line] + input[line % 2] * 0.5).limit(-1.0e6, 1.0e6));
            }

            let mid = (out_l + out_r) * 0.5;
            let side = (out_l - out_r) * 0.5 * width;
            *l = *l * dry + (mid + side) * normalise * wet;
            *r = *r * dry + (mid - side) * normalise * wet;
        }
    }

    fn set_param(&mut self, param: u32, value: f32) {
        if value.is_nan() {
            return;
        }
        match param {
            Self::ROOM_SIZE => {
                self.room_size = value.limit(ROOM_RANGE.0, ROOM_RANGE.1);
                self.retarget();
            }
            Self::DECAY => {
                self.decay = value.limit(DECAY_RANGE.0, DECAY_RANGE.1);
                self.retarget();
            }
            Self::DAMPING => {
                self.damping = value.limit(0.0, 1.0);
                self.damp_coeff.set(1.0 - self.damping * 0.8);
            }
            Self::PRE_DELAY => self.pre_delay_time.set(value),
            Self::DIFFUSION => self.diffusion.set(value.limit(0.0, 1.0) * 0.7),
            Self::MODULATION => self.modulation = value.limit(0.0, 1.0),
            Self::WET => self.wet.set(value),
            Self::DRY => self.dry.set(value),
            Self::WIDTH => self.width.set(value),
            Self::LOW_CUT_HZ => {
                self.low_cut_hz = value.limit(LOW_CUT_RANGE.0, LOW_CUT_RANGE.1);
                self.low_cut_coeff = one_pole_coeff(self.low_cut_hz, self.sample_rate);
            }
            Self::HIGH_CUT_HZ => {
                self.high_cut_hz = value.limit(HIGH_CUT_RANGE.0, HIGH_CUT_RANGE.1);
                self.high_cut_coeff = one_pole_coeff(self.high_cut_hz, self.sample_rate);
            }
            _ => {}
        }
    }

    fn params(&self, visit: &mut dyn FnMut(u32, f32)) {
        visit(Self::ROOM_SIZE, self.room_size);
        visit(Self::DECAY, self.decay);
        visit(Self::DAMPING, self.damping);
        visit(Self::PRE_DELAY, self.pre_delay_time.target);
        visit(Self::DIFFUSION, self.diffusion.target / 0.7);
        visit(Self::MODULATION, self.modulation);
        visit(Self::WET, self.wet.target);
        visit(Self::DRY, self.dry.target);
        visit(Self::WIDTH, self.width.target);
        visit(Self::LOW_CUT_HZ, self.low_cut_hz);
        visit(Self::HIGH_CUT_HZ, self.high_cut_hz);
    }

    fn param_range(&self, param: u32) -> Option<(f32, f32)> {
        match param {
            Self::ROOM_SIZE => Some(ROOM_RANGE),
            Self::DECAY => Some(DECAY_RANGE),
            Self::DAMPING | Self::DIFFUSION | Self::MODULATION | Self::WIDTH => Some(UNIT),
            Self::PRE_DELAY => Some(self.pre_delay_time.range()),
            Self::WET | Self::DRY => Some(LEVEL),
            Self::LOW_CUT_HZ => Some(LOW_CUT_RANGE),
            Self::HIGH_CUT_HZ => Some(HIGH_CUT_RANGE),
            _ => None,
        }
    }

    fn reset(&mut self) {
        for line in &mut self.lines {
            line.clear();
        }
        for line in &mut self.pre_delay {
            line.clear();
        }
        for channel in &mut self.diffusers {
            for stage in channel {
                stage.line.clear();
            }
        }
        self.damp_state = [0.0; FDN_LINES];
        self.low_cut = [0.0; 2];
        self.high_cut = [0.0; 2];
        self.length = self.length_target;
        self.gain = self.gain_target;
        for smooth in [
            &mut self.damp_coeff,
            &mut self.diffusion,
            &mut self.pre_delay_time,
            &mut self.wet,
            &mut self.dry,
            &mut self.width,
            &mut self.normalise,
        ] {
            smooth.snap();
        }
    }
}

/// Settings for a [`Compressor`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompressorParams {
    /// Level above which gain is reduced, in dBFS (-80..0).
    pub threshold_db: f32,
    /// Input dB per output dB above the threshold (1 off .. 100).
    pub ratio: f32,
    /// Time to react to a rising level, in seconds (0.0001..1).
    pub attack: f32,
    /// Time to recover, in seconds (0.001..5).
    pub release: f32,
    /// Width of the soft knee around the threshold, in dB (0..40).
    pub knee_db: f32,
    /// Gain applied after compression, in dB (±40).
    pub makeup_db: f32,
}

impl Default for CompressorParams {
    fn default() -> Self {
        Self {
            threshold_db: -18.0,
            ratio: 4.0,
            attack: 0.005,
            release: 0.12,
            knee_db: 6.0,
            makeup_db: 0.0,
        }
    }
}

impl CompressorParams {
    /// The same settings with every field held to its range (a NaN
    /// takes the default).
    fn held(self) -> Self {
        let default = Self::default();
        let held = |value: f32, fallback: f32, lo: f32, hi: f32| {
            num::finite_or(value, fallback).limit(lo, hi)
        };
        let range = |param: u32| COMPRESSOR_RANGES[param as usize];
        Self {
            threshold_db: held(
                self.threshold_db,
                default.threshold_db,
                range(Compressor::THRESHOLD_DB).0,
                range(Compressor::THRESHOLD_DB).1,
            ),
            ratio: held(
                self.ratio,
                default.ratio,
                range(Compressor::RATIO).0,
                range(Compressor::RATIO).1,
            ),
            attack: held(
                self.attack,
                default.attack,
                range(Compressor::ATTACK).0,
                range(Compressor::ATTACK).1,
            ),
            release: held(
                self.release,
                default.release,
                range(Compressor::RELEASE).0,
                range(Compressor::RELEASE).1,
            ),
            knee_db: held(
                self.knee_db,
                default.knee_db,
                range(Compressor::KNEE_DB).0,
                range(Compressor::KNEE_DB).1,
            ),
            makeup_db: held(
                self.makeup_db,
                default.makeup_db,
                range(Compressor::MAKEUP_DB).0,
                range(Compressor::MAKEUP_DB).1,
            ),
        }
    }
}

/// The range of each [`Compressor`] parameter, indexed by its id.
const COMPRESSOR_RANGES: [(f32, f32); 6] = [
    (-80.0, 0.0),
    (1.0, 100.0),
    (0.0001, 1.0),
    (0.001, 5.0),
    (0.0, 40.0),
    (-40.0, 40.0),
];

/// A stereo-linked feed-forward compressor with a soft knee.
pub struct Compressor {
    sample_rate: f32,
    params: CompressorParams,
    attack_coeff: f32,
    release_coeff: f32,
    /// Current gain reduction in dB (zero or negative).
    reduction_db: f32,
    makeup: Smooth,
}

impl Compressor {
    /// Parameter: threshold in dBFS (-80..0).
    pub const THRESHOLD_DB: u32 = 0;
    /// Parameter: ratio (1..100).
    pub const RATIO: u32 = 1;
    /// Parameter: attack in seconds (0.0001..1).
    pub const ATTACK: u32 = 2;
    /// Parameter: release in seconds (0.001..5).
    pub const RELEASE: u32 = 3;
    /// Parameter: knee width in dB (0..40).
    pub const KNEE_DB: u32 = 4;
    /// Parameter: make-up gain in dB (±40).
    pub const MAKEUP_DB: u32 = 5;

    /// A compressor with the given settings, each held to its range.
    #[must_use]
    pub fn new(sample_rate: f32, params: CompressorParams) -> Self {
        let sample_rate = num::rate(sample_rate);
        let params = params.held();
        let mut compressor = Self {
            sample_rate,
            params,
            attack_coeff: 0.0,
            release_coeff: 0.0,
            reduction_db: 0.0,
            makeup: Smooth::new(
                db_to_gain(params.makeup_db),
                (0.01, 100.0),
                sample_rate,
                0.02,
            ),
        };
        compressor.update_times();
        compressor
    }

    fn update_times(&mut self) {
        let coeff = |seconds: f32| 1.0 - (-1.0 / (seconds.max(1.0e-4) * self.sample_rate)).exp();
        self.attack_coeff = coeff(self.params.attack);
        self.release_coeff = coeff(self.params.release);
    }

    /// The static curve: gain change in dB for an input level in dB.
    fn curve(&self, level_db: f32) -> f32 {
        let slope = 1.0 / self.params.ratio.max(1.0) - 1.0;
        let over = level_db - self.params.threshold_db;
        let knee = self.params.knee_db.max(0.0);
        if 2.0 * over < -knee {
            0.0
        } else if knee > 0.0 && 2.0 * over.abs() <= knee {
            slope * (over + knee * 0.5) * (over + knee * 0.5) / (2.0 * knee)
        } else {
            slope * over
        }
    }
}

impl Effect for Compressor {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        scrub_block(left, BUS_LIMIT);
        scrub_block(right, BUS_LIMIT);
        let floor = db_to_gain(self.params.threshold_db - self.params.knee_db.max(0.0) * 0.5);
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let level = l.abs().max(r.abs());
            let target = if level <= floor {
                0.0
            } else {
                self.curve(20.0 * level.log10())
            };
            let coeff = if target < self.reduction_db {
                self.attack_coeff
            } else {
                self.release_coeff
            };
            self.reduction_db += (target - self.reduction_db) * coeff;
            // Zero when recovered — and when the state is not a number,
            // for which every comparison is false.
            if !(self.reduction_db < -1.0e-6 && self.reduction_db > -200.0) {
                self.reduction_db = 0.0;
            }
            let mut gain = self.makeup.next();
            if self.reduction_db < -1.0e-3 {
                gain *= db_to_gain(self.reduction_db);
            }
            *l *= gain;
            *r *= gain;
        }
    }

    fn set_param(&mut self, param: u32, value: f32) {
        if value.is_nan() {
            return;
        }
        match param {
            Self::THRESHOLD_DB => self.params.threshold_db = value,
            Self::RATIO => self.params.ratio = value,
            Self::ATTACK => self.params.attack = value,
            Self::RELEASE => self.params.release = value,
            Self::KNEE_DB => self.params.knee_db = value,
            Self::MAKEUP_DB => self.params.makeup_db = value,
            _ => return,
        }
        self.params = self.params.held();
        self.makeup.set(db_to_gain(self.params.makeup_db));
        self.update_times();
    }

    fn params(&self, visit: &mut dyn FnMut(u32, f32)) {
        visit(Self::THRESHOLD_DB, self.params.threshold_db);
        visit(Self::RATIO, self.params.ratio);
        visit(Self::ATTACK, self.params.attack);
        visit(Self::RELEASE, self.params.release);
        visit(Self::KNEE_DB, self.params.knee_db);
        visit(Self::MAKEUP_DB, self.params.makeup_db);
    }

    fn param_range(&self, param: u32) -> Option<(f32, f32)> {
        COMPRESSOR_RANGES.get(param as usize).copied()
    }

    fn reset(&mut self) {
        self.reduction_db = 0.0;
        self.makeup.snap();
    }
}

/// Settings for a [`Limiter`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimiterParams {
    /// The level no output sample exceeds, in dBFS (-60..0).
    pub ceiling_db: f32,
    /// Time to recover after a peak, in seconds (0.001..5).
    pub release: f32,
    /// How far ahead the limiter sees, in seconds (0.0005..0.05); also
    /// its latency.
    pub lookahead: f32,
}

impl Default for LimiterParams {
    fn default() -> Self {
        Self {
            ceiling_db: -0.3,
            release: 0.08,
            lookahead: 0.003,
        }
    }
}

const CEILING_DB_RANGE: (f32, f32) = (-60.0, 0.0);
const LIMITER_RELEASE_RANGE: (f32, f32) = (0.001, 5.0);

/// A look-ahead brick-wall limiter.
///
/// The signal is delayed by the look-ahead while the gain needed for
/// each incoming sample is found, held as a sliding minimum over the
/// window and averaged over the same window — so the gain has always
/// finished falling, smoothly, by the time the peak that asked for it
/// leaves the delay. No output sample exceeds the ceiling.
pub struct Limiter {
    sample_rate: f32,
    ceiling_db: f32,
    release: f32,
    ceiling: Smooth,
    release_coeff: f32,
    window: usize,
    delay: [Vec<f32>; 2],
    position: usize,
    /// Monotonic queue for the sliding minimum of the wanted gain.
    queue_value: Vec<f32>,
    queue_index: Vec<u64>,
    queue_head: usize,
    queue_len: usize,
    counter: u64,
    envelope: f32,
    box_ring: Vec<f32>,
    box_sum: f32,
}

impl Limiter {
    /// Parameter: ceiling in dBFS (-60..0).
    pub const CEILING_DB: u32 = 0;
    /// Parameter: release in seconds (0.001..5).
    pub const RELEASE: u32 = 1;

    /// A limiter with the given settings, each held to its range.
    #[must_use]
    pub fn new(sample_rate: f32, params: LimiterParams) -> Self {
        let sample_rate = num::rate(sample_rate);
        let default = LimiterParams::default();
        let lookahead = num::finite_or(params.lookahead, default.lookahead).limit(0.0005, 0.05);
        let window = ((lookahead * sample_rate) as usize).clamp(2, 1 << 16);
        let ceiling_db = num::finite_or(params.ceiling_db, default.ceiling_db)
            .limit(CEILING_DB_RANGE.0, CEILING_DB_RANGE.1);
        let release = num::finite_or(params.release, default.release)
            .limit(LIMITER_RELEASE_RANGE.0, LIMITER_RELEASE_RANGE.1);
        Self {
            sample_rate,
            ceiling_db,
            release,
            ceiling: Smooth::new(
                db_to_gain(ceiling_db),
                (db_to_gain(CEILING_DB_RANGE.0), 1.0),
                sample_rate,
                0.02,
            ),
            release_coeff: 1.0 - (-1.0 / (release * sample_rate)).exp(),
            window,
            delay: [vec![0.0; window], vec![0.0; window]],
            position: 0,
            queue_value: vec![1.0; window + 1],
            queue_index: vec![0; window + 1],
            queue_head: 0,
            queue_len: 0,
            counter: 0,
            envelope: 1.0,
            box_ring: vec![1.0; window],
            box_sum: window as f32,
        }
    }

    /// The delay this limiter adds, in frames.
    #[must_use]
    pub fn latency_frames(&self) -> usize {
        self.window - 1
    }

    #[inline]
    fn sliding_min(&mut self, value: f32) -> f32 {
        let cap = self.queue_value.len();
        while self.queue_len > 0 {
            let back = (self.queue_head + self.queue_len - 1) % cap;
            if self.queue_value[back] >= value {
                self.queue_len -= 1;
            } else {
                break;
            }
        }
        // The window bounds the queue; the guard keeps the arithmetic
        // total even if that invariant were ever broken.
        if self.queue_len >= cap {
            self.queue_len = 0;
        }
        let slot = (self.queue_head + self.queue_len) % cap;
        self.queue_value[slot] = value;
        self.queue_index[slot] = self.counter;
        self.queue_len += 1;
        while self.queue_len > 1
            && self.queue_index[self.queue_head] + self.window as u64 <= self.counter
        {
            self.queue_head = (self.queue_head + 1) % cap;
            self.queue_len -= 1;
        }
        self.counter += 1;
        self.queue_value[self.queue_head]
    }
}

impl Effect for Limiter {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        scrub_block(left, BUS_LIMIT);
        scrub_block(right, BUS_LIMIT);
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let ceiling = self.ceiling.next();
            let level = l.abs().max(r.abs());
            let wanted = if level > ceiling {
                ceiling / level
            } else {
                1.0
            };
            let minimum = self.sliding_min(wanted);
            self.envelope = minimum.min(self.envelope + (1.0 - self.envelope) * self.release_coeff);
            if !self.envelope.is_finite() {
                self.envelope = minimum;
            }

            self.box_sum += self.envelope - self.box_ring[self.position];
            self.box_ring[self.position] = self.envelope;
            // The newest sample goes in where the oldest comes out: the
            // sample read here entered `window - 1` frames ago.
            self.delay[0][self.position] = *l;
            self.delay[1][self.position] = *r;
            self.position += 1;
            if self.position >= self.window {
                self.position = 0;
                // Re-sum once per lap so rounding cannot accumulate.
                self.box_sum = self.box_ring.iter().sum();
            }
            let gain = (self.box_sum / self.window as f32).limit(0.0, 1.0);
            *l = (self.delay[0][self.position] * gain).limit(-ceiling, ceiling);
            *r = (self.delay[1][self.position] * gain).limit(-ceiling, ceiling);
        }
    }

    fn set_param(&mut self, param: u32, value: f32) {
        if value.is_nan() {
            return;
        }
        match param {
            Self::CEILING_DB => {
                self.ceiling_db = value.limit(CEILING_DB_RANGE.0, CEILING_DB_RANGE.1);
                self.ceiling.set(db_to_gain(self.ceiling_db));
            }
            Self::RELEASE => {
                self.release = value.limit(LIMITER_RELEASE_RANGE.0, LIMITER_RELEASE_RANGE.1);
                self.release_coeff = 1.0 - (-1.0 / (self.release * self.sample_rate)).exp();
            }
            _ => {}
        }
    }

    fn params(&self, visit: &mut dyn FnMut(u32, f32)) {
        visit(Self::CEILING_DB, self.ceiling_db);
        visit(Self::RELEASE, self.release);
    }

    fn param_range(&self, param: u32) -> Option<(f32, f32)> {
        match param {
            Self::CEILING_DB => Some(CEILING_DB_RANGE),
            Self::RELEASE => Some(LIMITER_RELEASE_RANGE),
            _ => None,
        }
    }

    fn reset(&mut self) {
        for channel in &mut self.delay {
            channel.fill(0.0);
        }
        self.box_ring.fill(1.0);
        self.box_sum = self.window as f32;
        self.envelope = 1.0;
        self.queue_len = 0;
        self.queue_head = 0;
        self.ceiling.snap();
    }
}

/// The transfer curve of a [`Distortion`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DistortionMode {
    /// Smooth saturation (hyperbolic tangent).
    SoftClip,
    /// Flat clipping at full scale.
    HardClip,
    /// The wave folds back on itself past full scale.
    Foldback,
    /// Quantise to a few bits and hold samples (digital grit).
    BitCrush,
}

/// Settings for a [`Distortion`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DistortionParams {
    /// The transfer curve.
    pub mode: DistortionMode,
    /// Gain into the curve, in dB (-20..60).
    pub drive_db: f32,
    /// Low-pass corner after the curve, in Hz (100..24 000).
    pub tone_hz: f32,
    /// Output gain, in dB (-60..20).
    pub level_db: f32,
    /// Blend of processed against direct signal (0 dry .. 1 wet).
    pub mix: f32,
    /// Bit depth for [`DistortionMode::BitCrush`] (1..16).
    pub crush_bits: f32,
    /// Sample-hold length in frames for [`DistortionMode::BitCrush`] (1..4096).
    pub crush_hold: u32,
}

impl Default for DistortionParams {
    fn default() -> Self {
        Self {
            mode: DistortionMode::SoftClip,
            drive_db: 12.0,
            tone_hz: 8000.0,
            level_db: -6.0,
            mix: 1.0,
            crush_bits: 8.0,
            crush_hold: 4,
        }
    }
}

const DRIVE_DB_RANGE: (f32, f32) = (-20.0, 60.0);
const TONE_RANGE: (f32, f32) = (100.0, 24_000.0);
const LEVEL_DB_RANGE: (f32, f32) = (-60.0, 20.0);

/// A waveshaper with drive, tone, level and mix.
pub struct Distortion {
    sample_rate: f32,
    mode: DistortionMode,
    drive_db: f32,
    level_db: f32,
    tone_hz: f32,
    /// Quantisation steps for the bit crusher.
    crush_steps: f32,
    crush_hold: u32,
    drive: Smooth,
    level: Smooth,
    mix: Smooth,
    tone_coeff: f32,
    tone: [f32; 2],
    held: [f32; 2],
    hold_count: u32,
}

impl Distortion {
    /// Parameter: drive in dB (-20..60).
    pub const DRIVE_DB: u32 = 0;
    /// Parameter: tone low-pass corner in Hz (100..24 000).
    pub const TONE_HZ: u32 = 1;
    /// Parameter: output level in dB (-60..20).
    pub const LEVEL_DB: u32 = 2;
    /// Parameter: wet/dry mix (0..1).
    pub const MIX: u32 = 3;

    /// A distortion with the given settings, each held to its range.
    #[must_use]
    pub fn new(sample_rate: f32, params: DistortionParams) -> Self {
        let sample_rate = num::rate(sample_rate);
        let default = DistortionParams::default();
        let held = |value: f32, fallback: f32, range: (f32, f32)| {
            num::finite_or(value, fallback).limit(range.0, range.1)
        };
        let drive_db = held(params.drive_db, default.drive_db, DRIVE_DB_RANGE);
        let level_db = held(params.level_db, default.level_db, LEVEL_DB_RANGE);
        let tone_hz = held(params.tone_hz, default.tone_hz, TONE_RANGE);
        let bits = held(params.crush_bits, default.crush_bits, (1.0, 16.0));
        Self {
            sample_rate,
            mode: params.mode,
            drive_db,
            level_db,
            tone_hz,
            crush_steps: 2.0_f32.powf(bits - 1.0),
            crush_hold: params.crush_hold.clamp(1, 4096),
            drive: Smooth::new(
                db_to_gain(drive_db),
                (db_to_gain(DRIVE_DB_RANGE.0), db_to_gain(DRIVE_DB_RANGE.1)),
                sample_rate,
                0.02,
            ),
            level: Smooth::new(
                db_to_gain(level_db),
                (db_to_gain(LEVEL_DB_RANGE.0), db_to_gain(LEVEL_DB_RANGE.1)),
                sample_rate,
                0.02,
            ),
            mix: Smooth::new(params.mix, UNIT, sample_rate, 0.02),
            tone_coeff: one_pole_coeff(tone_hz, sample_rate),
            tone: [0.0; 2],
            held: [0.0; 2],
            hold_count: 0,
        }
    }

    #[inline]
    fn shape(&self, x: f32) -> f32 {
        match self.mode {
            DistortionMode::SoftClip => x.tanh(),
            DistortionMode::HardClip => x.limit(-1.0, 1.0),
            DistortionMode::Foldback => {
                // Reflect at ±1: a triangle wave over the input.
                let t = (x + 1.0) * 0.25;
                let t = t - t.floor();
                1.0 - 4.0 * (t - 0.5).abs()
            }
            DistortionMode::BitCrush => {
                (x.limit(-1.0, 1.0) * self.crush_steps).round() / self.crush_steps
            }
        }
    }
}

impl Effect for Distortion {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        scrub_block(left, BUS_LIMIT);
        scrub_block(right, BUS_LIMIT);
        let crush = self.mode == DistortionMode::BitCrush;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let drive = self.drive.next();
            let level = self.level.next();
            let mix = self.mix.next();
            let mut wet = [self.shape(*l * drive), self.shape(*r * drive)];
            if crush {
                if self.hold_count == 0 {
                    self.held = wet;
                    self.hold_count = self.crush_hold.max(1);
                }
                self.hold_count -= 1;
                wet = self.held;
            }
            for channel in 0..2 {
                self.tone[channel] +=
                    (wet[channel] - self.tone[channel]) * self.tone_coeff + ANTI_DENORMAL;
            }
            *l = *l * (1.0 - mix) + self.tone[0] * level * mix;
            *r = *r * (1.0 - mix) + self.tone[1] * level * mix;
        }
    }

    fn set_param(&mut self, param: u32, value: f32) {
        if value.is_nan() {
            return;
        }
        match param {
            Self::DRIVE_DB => {
                self.drive_db = value.limit(DRIVE_DB_RANGE.0, DRIVE_DB_RANGE.1);
                self.drive.set(db_to_gain(self.drive_db));
            }
            Self::TONE_HZ => {
                self.tone_hz = value.limit(TONE_RANGE.0, TONE_RANGE.1);
                self.tone_coeff = one_pole_coeff(self.tone_hz, self.sample_rate);
            }
            Self::LEVEL_DB => {
                self.level_db = value.limit(LEVEL_DB_RANGE.0, LEVEL_DB_RANGE.1);
                self.level.set(db_to_gain(self.level_db));
            }
            Self::MIX => self.mix.set(value),
            _ => {}
        }
    }

    fn params(&self, visit: &mut dyn FnMut(u32, f32)) {
        visit(Self::DRIVE_DB, self.drive_db);
        visit(Self::TONE_HZ, self.tone_hz);
        visit(Self::LEVEL_DB, self.level_db);
        visit(Self::MIX, self.mix.target);
    }

    fn param_range(&self, param: u32) -> Option<(f32, f32)> {
        match param {
            Self::DRIVE_DB => Some(DRIVE_DB_RANGE),
            Self::TONE_HZ => Some(TONE_RANGE),
            Self::LEVEL_DB => Some(LEVEL_DB_RANGE),
            Self::MIX => Some(self.mix.range()),
            _ => None,
        }
    }

    fn reset(&mut self) {
        self.tone = [0.0; 2];
        self.held = [0.0; 2];
        self.hold_count = 0;
        self.drive.snap();
        self.level.snap();
        self.mix.snap();
    }
}

/// Settings for a [`Chorus`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChorusParams {
    /// Modulation rate in Hz (0.01..20).
    pub rate_hz: f32,
    /// Modulation depth in milliseconds (0..20, and below the delay).
    pub depth_ms: f32,
    /// Centre delay in milliseconds (0.5..60; 1–3 flanges, 10–30 choruses).
    pub delay_ms: f32,
    /// Feedback around the delay (±0.95).
    pub feedback: f32,
    /// Blend of the modulated signal (0 dry .. 1 wet).
    pub mix: f32,
    /// Modulated copies per channel, 1..=3.
    pub voices: u8,
}

impl Default for ChorusParams {
    fn default() -> Self {
        Self {
            rate_hz: 0.8,
            depth_ms: 3.0,
            delay_ms: 18.0,
            feedback: 0.1,
            mix: 0.5,
            voices: 2,
        }
    }
}

/// A multi-voice modulated delay: chorus at long delays, flanger at short.
pub struct Chorus {
    sample_rate: f32,
    lines: [DelayLine; 2],
    phase: f32,
    rate: Smooth,
    depth: Smooth,
    delay: Smooth,
    feedback: Smooth,
    mix: Smooth,
    voices: usize,
}

impl Chorus {
    /// Parameter: rate in Hz (0.01..20).
    pub const RATE_HZ: u32 = 0;
    /// Parameter: depth in milliseconds (0..20).
    pub const DEPTH_MS: u32 = 1;
    /// Parameter: centre delay in milliseconds (0.5..60).
    pub const DELAY_MS: u32 = 2;
    /// Parameter: feedback (±0.95).
    pub const FEEDBACK: u32 = 3;
    /// Parameter: wet/dry mix (0..1).
    pub const MIX: u32 = 4;
    const MAX_DELAY_MS: f32 = 60.0;

    /// A chorus with the given settings, each held to its range.
    #[must_use]
    pub fn new(sample_rate: f32, params: ChorusParams) -> Self {
        let sample_rate = num::rate(sample_rate);
        let len = (Self::MAX_DELAY_MS * 2.0 * 0.001 * sample_rate) as usize + 8;
        Self {
            sample_rate,
            lines: [DelayLine::new(len), DelayLine::new(len)],
            phase: 0.0,
            rate: Smooth::new(params.rate_hz, (0.01, 20.0), sample_rate, 0.05),
            depth: Smooth::new(params.depth_ms, (0.0, 20.0), sample_rate, 0.05),
            delay: Smooth::new(
                params.delay_ms,
                (0.5, Self::MAX_DELAY_MS),
                sample_rate,
                0.05,
            ),
            feedback: Smooth::new(params.feedback, (-0.95, 0.95), sample_rate, 0.02),
            mix: Smooth::new(params.mix, UNIT, sample_rate, 0.02),
            voices: usize::from(params.voices.clamp(1, 3)),
        }
    }
}

impl Effect for Chorus {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        scrub_block(left, BUS_LIMIT);
        scrub_block(right, BUS_LIMIT);
        let per_ms = self.sample_rate * 0.001;
        let scale = 1.0 / self.voices as f32;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            self.phase += self.rate.next() / self.sample_rate;
            self.phase -= self.phase.floor();
            if !self.phase.is_finite() {
                self.phase = 0.0;
            }
            let centre = self.delay.next().limit(0.5, Self::MAX_DELAY_MS);
            let depth = self.depth.next().limit(0.0, centre - 0.25);
            let feedback = self.feedback.next();
            let mix = self.mix.next();
            let mut wet = [0.0_f32; 2];
            for (channel, out) in wet.iter_mut().enumerate() {
                for voice in 0..self.voices {
                    let offset = voice as f32 * scale + channel as f32 * 0.25;
                    let lfo = parabolic_sine(self.phase + offset);
                    *out += self.lines[channel].read((centre + lfo * depth) * per_ms + 1.0);
                }
                *out *= scale;
            }
            self.lines[0].push(*l + wet[0] * feedback + ANTI_DENORMAL);
            self.lines[1].push(*r + wet[1] * feedback + ANTI_DENORMAL);
            *l = *l * (1.0 - mix) + wet[0] * mix;
            *r = *r * (1.0 - mix) + wet[1] * mix;
        }
    }

    fn set_param(&mut self, param: u32, value: f32) {
        match param {
            Self::RATE_HZ => self.rate.set(value),
            Self::DEPTH_MS => self.depth.set(value),
            Self::DELAY_MS => self.delay.set(value),
            Self::FEEDBACK => self.feedback.set(value),
            Self::MIX => self.mix.set(value),
            _ => {}
        }
    }

    fn params(&self, visit: &mut dyn FnMut(u32, f32)) {
        visit(Self::RATE_HZ, self.rate.target);
        visit(Self::DEPTH_MS, self.depth.target);
        visit(Self::DELAY_MS, self.delay.target);
        visit(Self::FEEDBACK, self.feedback.target);
        visit(Self::MIX, self.mix.target);
    }

    fn param_range(&self, param: u32) -> Option<(f32, f32)> {
        match param {
            Self::RATE_HZ => Some(self.rate.range()),
            Self::DEPTH_MS => Some(self.depth.range()),
            Self::DELAY_MS => Some(self.delay.range()),
            Self::FEEDBACK => Some(self.feedback.range()),
            Self::MIX => Some(self.mix.range()),
            _ => None,
        }
    }

    fn reset(&mut self) {
        for line in &mut self.lines {
            line.clear();
        }
        self.phase = 0.0;
        for smooth in [
            &mut self.rate,
            &mut self.depth,
            &mut self.delay,
            &mut self.feedback,
            &mut self.mix,
        ] {
            smooth.snap();
        }
    }
}

/// A tap on a bus: what passes through is copied, unchanged, into a
/// lock-free ring the game thread reads — for level and spectrum
/// displays, lip-sync, or recording a bus while the game runs.
pub struct Capture {
    writer: RingWriter,
}

/// The game-thread end of a [`Capture`].
pub struct CaptureReader {
    reader: RingReader,
}

impl Capture {
    /// A tap holding up to `capacity_frames` stereo frames between reads
    /// (held to 1..=16 777 216). When the reader falls that far behind,
    /// new frames are dropped until it catches up.
    #[must_use]
    pub fn new(capacity_frames: usize) -> (Self, CaptureReader) {
        let (writer, reader) = spsc::sample_ring(capacity_frames.clamp(1, 1 << 24) * 2);
        (Self { writer }, CaptureReader { reader })
    }
}

impl Effect for Capture {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let mut frames = [0.0_f32; 128];
        for (l, r) in left.chunks(64).zip(right.chunks(64)) {
            let fit = (self.writer.free() / 2).min(l.len()).min(r.len());
            for (frame, (a, b)) in frames
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(l.iter().zip(r))
            {
                *frame = [*a, *b];
            }
            self.writer.write(&frames[..fit * 2]);
        }
    }

    fn set_param(&mut self, _param: u32, _value: f32) {}

    fn reset(&mut self) {}
}

impl CaptureReader {
    /// Whole frames waiting to be read.
    #[must_use]
    pub fn available_frames(&self) -> usize {
        self.reader.available() / 2
    }

    /// Read captured frames into `out` (interleaved stereo); returns the
    /// frames read.
    pub fn read(&mut self, out: &mut [f32]) -> usize {
        let frames = (out.len() / 2).min(self.available_frames());
        self.reader.read(&mut out[..frames * 2]) / 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{goertzel, peak, rms};

    const RATE: f32 = 48_000.0;

    fn sine(freq: f32, amplitude: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|n| amplitude * (std::f32::consts::TAU * freq * n as f32 / RATE).sin())
            .collect()
    }

    fn run(effect: &mut dyn Effect, input: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let mut left = input.to_vec();
        let mut right = input.to_vec();
        for (l, r) in left.chunks_mut(128).zip(right.chunks_mut(128)) {
            effect.process(l, r);
        }
        (left, right)
    }

    #[test]
    fn every_effect_states_a_range_for_each_parameter_it_has_and_none_for_others() {
        let effects: [Box<dyn Effect>; 6] = [
            Box::new(Biquad::new(RATE, FilterKind::Peaking, 1000.0, 1.0, 6.0)),
            Box::new(Delay::new(RATE, DelayParams::default())),
            Box::new(Reverb::new(RATE, ReverbParams::default())),
            Box::new(Limiter::new(RATE, LimiterParams::default())),
            Box::new(Distortion::new(RATE, DistortionParams::default())),
            Box::new(Chorus::new(RATE, ChorusParams::default())),
        ];
        for effect in &effects {
            let mut ids = Vec::new();
            effect.params(&mut |param, _| ids.push(param));
            assert_ne!(ids, [] as [u32; 0]);
            for id in ids {
                let (lo, hi) = effect
                    .param_range(id)
                    .expect("a stated parameter has a range");
                assert!(lo <= hi, "{id}: {lo}..{hi}");
            }
            assert_eq!(effect.param_range(9_999), None);
        }
    }

    #[test]
    fn every_reverb_preset_rings_and_the_long_ones_ring_longer() {
        let presets = [
            ReverbPreset::SmallRoom,
            ReverbPreset::Room,
            ReverbPreset::Hall,
            ReverbPreset::Cathedral,
            ReverbPreset::Cave,
            ReverbPreset::Plate,
            ReverbPreset::Arena,
            ReverbPreset::Bathroom,
            ReverbPreset::Tunnel,
        ];
        let mut impulse = vec![0.0_f32; 48_000];
        impulse[0] = 1.0;
        let tail = |preset: ReverbPreset| {
            let params = ReverbParams::preset(preset);
            assert!(params.decay > 0.0 && params.room_size > 0.0, "{preset:?}");
            let mut reverb = Reverb::new(RATE, params);
            let (left, right) = run(&mut reverb, &impulse);
            assert!(
                left.iter().chain(&right).all(|s| s.is_finite()),
                "{preset:?}"
            );
            assert!(rms(&left) > 1e-4, "{preset:?} is silent");
            // What is left half a second after the impulse.
            rms(&left[24_000..])
        };
        let tails: Vec<f32> = presets.iter().map(|preset| tail(*preset)).collect();
        // A cathedral (six seconds) outlasts a bathroom (0.7 s) by far.
        assert!(tails[3] > tails[7] * 10.0, "{tails:?}");
    }

    #[test]
    fn the_compressor_curve_is_flat_below_the_knee_round_inside_it_and_straight_above() {
        let compressor = Compressor::new(
            RATE,
            CompressorParams {
                threshold_db: -20.0,
                ratio: 4.0,
                knee_db: 6.0,
                ..CompressorParams::default()
            },
        );
        assert_eq!(compressor.curve(-60.0), 0.0);
        assert_eq!(compressor.curve(-23.0), 0.0);
        // At the threshold, inside the knee: an eighth of the knee's
        // reduction at the slope, -0.75 * 3^2 / 12.
        assert!((compressor.curve(-20.0) + 0.5625).abs() < 1e-6);
        // Ten above: three quarters of it taken off.
        assert!((compressor.curve(-10.0) + 7.5).abs() < 1e-6);
    }

    #[test]
    fn a_filter_whose_memory_went_bad_starts_again_from_silence() {
        let input = sine(1000.0, 0.5, 512);
        let mut fresh = Biquad::new(RATE, FilterKind::LowPass, 2000.0, 0.707, 0.0);
        let mut damaged = Biquad::new(RATE, FilterKind::LowPass, 2000.0, 0.707, 0.0);
        damaged.state[1].z2 = f64::NAN;
        assert_eq!(run(&mut damaged, &input), run(&mut fresh, &input));
    }

    #[test]
    fn a_limiter_whose_lookahead_queue_overfilled_still_holds_its_ceiling() {
        let mut limiter = Limiter::new(RATE, LimiterParams::default());
        let cap = limiter.queue_value.len();
        limiter.queue_value.fill(0.0);
        limiter.queue_len = cap;
        let (left, right) = run(&mut limiter, &sine(200.0, 4.0, 9600));
        let ceiling = db_to_gain(-0.3);
        assert!(peak(&left) <= ceiling * 1.001 && peak(&right) <= ceiling * 1.001);
        // And it is still limiting, not muting.
        assert!(peak(&left[4800..]) > ceiling * 0.9);
    }

    #[test]
    fn a_chorus_whose_phase_went_bad_carries_on_from_the_start_of_its_cycle() {
        let input = sine(440.0, 0.5, 4800);
        let mut fresh = Chorus::new(RATE, ChorusParams::default());
        let mut damaged = Chorus::new(RATE, ChorusParams::default());
        damaged.phase = f32::NAN;
        let (left, right) = run(&mut damaged, &input);
        assert!(damaged.phase.is_finite());
        // One sample of its modulation behind a fresh chorus, which no
        // one could hear.
        let (fresh_left, fresh_right) = run(&mut fresh, &input);
        for (a, b) in left
            .iter()
            .chain(&right)
            .zip(fresh_left.iter().chain(&fresh_right))
        {
            assert!((a - b).abs() < 1e-3, "{a} {b}");
        }
        assert!(rms(&left) > 0.01);
    }

    #[test]
    fn filters_measure_what_their_design_predicts() {
        let cases = [
            (FilterKind::LowPass, 1000.0, 0.707, 0.0),
            (FilterKind::HighPass, 1000.0, 0.707, 0.0),
            (FilterKind::BandPass, 1000.0, 2.0, 0.0),
            (FilterKind::Notch, 1000.0, 2.0, 0.0),
            (FilterKind::Peaking, 1000.0, 1.0, 6.0),
            (FilterKind::LowShelf, 1000.0, 0.707, -9.0),
            (FilterKind::HighShelf, 1000.0, 0.707, 9.0),
        ];
        for (kind, frequency, q, gain) in cases {
            let mut filter = Biquad::new(RATE, kind, frequency, q, gain);
            for probe in [100.0, 1000.0, 8000.0] {
                filter.reset();
                let (out, _) = run(&mut filter, &sine(probe, 0.5, 24_000));
                let measured = goertzel(&out[12_000..], RATE, probe) / 0.5;
                let expected = filter.coeffs().response(RATE, probe);
                assert!(
                    (measured - expected).abs() < 0.02,
                    "{kind:?} at {probe}: measured {measured}, designed {expected}"
                );
            }
        }
        // And the designs themselves are the textbook ones.
        let low = BiquadCoeffs::design(FilterKind::LowPass, RATE, 1000.0, 0.707, 0.0);
        assert!((low.response(RATE, 1000.0) - 0.707).abs() < 0.01);
        assert!(low.response(RATE, 10_000.0) < 0.02);
        let peak_filter = BiquadCoeffs::design(FilterKind::Peaking, RATE, 1000.0, 1.0, 6.0);
        assert!((peak_filter.response(RATE, 1000.0) - db_to_gain(6.0)).abs() < 0.01);
    }

    #[test]
    fn a_low_corner_at_a_high_rate_still_passes_what_is_below_it() {
        // 10 Hz at 192 kHz: single-precision coefficients were 6 dB out.
        for (rate, corner) in [(48_000.0, 10.0), (192_000.0, 40.0), (192_000.0, 10.0)] {
            let mut filter = Biquad::new(rate, FilterKind::LowPass, corner, 0.707, 0.0);
            let designed = filter.coeffs().response(rate, 0.01);
            assert!(
                (designed - 1.0).abs() < 0.005,
                "{corner} Hz at {rate}: {designed}"
            );
            // Run it: a steady level must come through at that level.
            let mut left = vec![0.5_f32; (rate * 1.5) as usize];
            let mut right = left.clone();
            for (l, r) in left.chunks_mut(128).zip(right.chunks_mut(128)) {
                filter.process(l, r);
            }
            let settled = left[left.len() - 1];
            assert!(
                (settled - 0.5).abs() < 0.005,
                "{corner} Hz at {rate}: {settled}"
            );
        }
    }

    #[test]
    fn the_limiter_never_exceeds_its_ceiling_and_leaves_quiet_signal_alone() {
        let params = LimiterParams::default();
        let ceiling = db_to_gain(params.ceiling_db);
        let mut limiter = Limiter::new(RATE, params);
        let mut loud = sine(220.0, 4.0, 48_000);
        loud[10_000] = 20.0;
        let (out, _) = run(&mut limiter, &loud);
        assert!(peak(&out) <= ceiling + 1.0e-6, "{}", peak(&out));
        assert!(peak(&out[24_000..]) > ceiling * 0.9);

        let mut limiter = Limiter::new(RATE, params);
        let quiet = sine(220.0, 0.25, 4800);
        let (out, _) = run(&mut limiter, &quiet);
        let latency = limiter.latency_frames();
        for n in latency..quiet.len() {
            assert!((out[n] - quiet[n - latency]).abs() < 1.0e-6);
        }
    }

    #[test]
    fn the_compressor_reduces_by_its_ratio() {
        let mut compressor = Compressor::new(
            RATE,
            CompressorParams {
                threshold_db: -20.0,
                ratio: 4.0,
                knee_db: 0.0,
                ..CompressorParams::default()
            },
        );
        // A 0 dBFS sine is 20 dB over: 4:1 leaves 5 dB over, so -15 dBFS peak.
        let (out, _) = run(&mut compressor, &sine(1000.0, 1.0, 48_000));
        let level = crate::analysis::gain_to_db(peak(&out[40_000..]));
        assert!((level + 15.0).abs() < 1.0, "{level}");
    }

    #[test]
    fn the_reverb_rings_for_about_its_decay_time_and_stays_bounded() {
        let mut reverb = Reverb::new(
            RATE,
            ReverbParams {
                decay: 1.0,
                // Undamped, every frequency decays at the stated rate.
                damping: 0.0,
                ..ReverbParams::preset(ReverbPreset::Room)
            },
        );
        let mut input = vec![0.0_f32; 96_000];
        // A deterministic burst of low-passed noise: the delay lines are
        // read with interpolation, which takes a little extra off the top
        // octaves on every pass, so the stated decay is measured where it
        // applies exactly.
        let (mut low_a, mut low_b) = (0.0_f32, 0.0_f32);
        for (n, sample) in input.iter_mut().take(2400).enumerate() {
            let white = (n * 7919 % 1013) as f32 / 506.5 - 1.0;
            low_a += (white - low_a) * 0.05;
            low_b += (low_a - low_b) * 0.05;
            *sample = low_b * 2.0;
        }
        let (left, right) = run(&mut reverb, &input);
        let early = rms(&left[4800..9600]);
        let late = rms(&left[52_800..57_600]);
        let drop_db = crate::analysis::gain_to_db(late / early);
        // One second later the tail should be near 60 dB down.
        assert!((-66.0..=-54.0).contains(&drop_db), "{drop_db}");
        assert!(early > 0.005 && peak(&left) < 2.0, "{early}");
        // Left and right are decorrelated, not copies.
        let difference: f32 = left.iter().zip(&right).map(|(a, b)| (a - b).abs()).sum();
        assert!(difference > 1.0);
    }

    #[test]
    fn fractional_delay_reads_land_between_their_neighbours() {
        let mut line = DelayLine::new(64);
        for n in 0..40 {
            line.push(n as f32);
        }
        // The last value pushed was 39; a delay of `d` reads 40 - d.
        assert!((line.read(1.0) - 39.0).abs() < 1e-6);
        assert!((line.read(10.25) - 29.75).abs() < 1e-5);
        assert!((line.read_cubic(10.0) - 30.0).abs() < 1e-5);
        assert!((line.read_cubic(10.25) - 29.75).abs() < 1e-4);
        assert!((line.read_cubic(17.6) - 22.4).abs() < 1e-4);
        // Hostile distances are answered, not indexed.
        for delay in [f32::NAN, f32::INFINITY, -5.0, 1.0e30] {
            assert!(line.read(delay).is_finite() && line.read_cubic(delay).is_finite());
        }
    }

    #[test]
    fn delay_echo_arrives_on_time_at_its_wet_level() {
        let mut delay = Delay::new(
            RATE,
            DelayParams {
                time_left: 0.1,
                time_right: 0.1,
                feedback: 0.0,
                wet: 0.5,
                damping_hz: 20_000.0,
                ..DelayParams::default()
            },
        );
        let mut input = vec![0.0_f32; 9600];
        input[0] = 1.0;
        let (out, _) = run(&mut delay, &input);
        assert!((out[0] - 1.0).abs() < 1.0e-6);
        let echo = out[4700..4900].iter().fold(0.0_f32, |a, s| a.max(s.abs()));
        assert!(echo > 0.3 && echo <= 0.5, "{echo}");
        assert!(peak(&out[100..4700]) < 1.0e-4);
    }

    #[test]
    fn distortion_chorus_and_equaliser_do_what_their_parameters_say() {
        // Soft clipping bounds the wave and adds odd harmonics.
        let mut drive = Distortion::new(
            RATE,
            DistortionParams {
                drive_db: 20.0,
                level_db: 0.0,
                tone_hz: 20_000.0,
                ..DistortionParams::default()
            },
        );
        let (out, _) = run(&mut drive, &sine(500.0, 0.5, 24_000));
        assert!(peak(&out) <= 1.0);
        let third = goertzel(&out[4800..], RATE, 1500.0);
        assert!(
            third > 0.1 && goertzel(&out[4800..], RATE, 1000.0) < 0.01,
            "{third}"
        );
        // Foldback of a wave within full scale changes nothing.
        let mut fold = Distortion::new(
            RATE,
            DistortionParams {
                mode: DistortionMode::Foldback,
                drive_db: 0.0,
                level_db: 0.0,
                tone_hz: 24_000.0,
                ..DistortionParams::default()
            },
        );
        let quiet = sine(500.0, 0.5, 4800);
        let (out, _) = run(&mut fold, &quiet);
        let worst = out
            .iter()
            .zip(&quiet)
            .skip(64)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(worst < 0.05, "{worst}");

        // A chorus with no mix is the input; with mix it moves but stays bounded.
        let input = sine(440.0, 0.5, 24_000);
        let mut dry = Chorus::new(
            RATE,
            ChorusParams {
                mix: 0.0,
                ..ChorusParams::default()
            },
        );
        let (out, _) = run(&mut dry, &input);
        assert_eq!(out, input);
        let mut wet = Chorus::new(RATE, ChorusParams::default());
        let (left, right) = run(&mut wet, &input);
        assert!(peak(&left) < 1.0 && rms(&left[4800..]) > 0.1);
        assert!(
            left.iter().zip(&right).any(|(a, b)| (a - b).abs() > 0.01),
            "the sides differ"
        );

        // An equaliser is its bands in series.
        let bands = [
            EqBand {
                kind: FilterKind::LowShelf,
                frequency: 200.0,
                q: 0.707,
                gain_db: 6.0,
            },
            EqBand {
                kind: FilterKind::Peaking,
                frequency: 2000.0,
                q: 2.0,
                gain_db: -12.0,
            },
        ];
        let mut eq = ParametricEq::new(RATE, &bands);
        for probe in [80.0, 2000.0, 9000.0] {
            eq.reset();
            let (out, _) = run(&mut eq, &sine(probe, 0.25, 24_000));
            let measured = goertzel(&out[12_000..], RATE, probe) / 0.25;
            let designed: f32 = bands
                .iter()
                .map(|band| {
                    BiquadCoeffs::design(band.kind, RATE, band.frequency, band.q, band.gain_db)
                        .response(RATE, probe)
                })
                .product();
            assert!(
                (measured - designed).abs() < 0.02,
                "{probe}: {measured} vs {designed}"
            );
        }
        // And a band can be moved while it runs, without a step.
        eq.set_param(ParametricEq::PARAMS_PER_BAND + Biquad::GAIN_DB, 12.0);
        let (out, _) = run(&mut eq, &sine(2000.0, 0.25, 24_000));
        assert!((goertzel(&out[12_000..], RATE, 2000.0) / 0.25 - db_to_gain(12.0)).abs() < 0.05);
        assert!(crate::analysis::max_step(&out) < 0.25 * db_to_gain(12.0) * 0.27);
    }

    /// Every built-in effect, built from the given settings.
    fn every_effect(rate: f32, value: f32) -> Vec<(&'static str, Box<dyn Effect>)> {
        let kinds = [
            FilterKind::LowPass,
            FilterKind::HighPass,
            FilterKind::BandPass,
            FilterKind::Notch,
            FilterKind::Peaking,
            FilterKind::LowShelf,
            FilterKind::HighShelf,
        ];
        let mut effects: Vec<(&'static str, Box<dyn Effect>)> = kinds
            .iter()
            .map(|kind| {
                let filter: Box<dyn Effect> =
                    Box::new(Biquad::new(rate, *kind, value, value, value));
                ("biquad", filter)
            })
            .collect();
        let band = EqBand {
            kind: FilterKind::Peaking,
            frequency: value,
            q: value,
            gain_db: value,
        };
        effects.push(("eq", Box::new(ParametricEq::new(rate, &[band; 40]))));
        effects.push((
            "delay",
            Box::new(Delay::new(
                rate,
                DelayParams {
                    time_left: value,
                    time_right: value,
                    feedback: value,
                    damping_hz: value,
                    wet: value,
                    dry: value,
                    ping_pong: value > 0.0,
                    max_time: value,
                },
            )),
        ));
        effects.push((
            "reverb",
            Box::new(Reverb::new(
                rate,
                ReverbParams {
                    room_size: value,
                    decay: value,
                    damping: value,
                    pre_delay: value,
                    diffusion: value,
                    modulation: value,
                    wet: value,
                    dry: value,
                    width: value,
                    low_cut_hz: value,
                    high_cut_hz: value,
                },
            )),
        ));
        effects.push((
            "compressor",
            Box::new(Compressor::new(
                rate,
                CompressorParams {
                    threshold_db: value,
                    ratio: value,
                    attack: value,
                    release: value,
                    knee_db: value,
                    makeup_db: value,
                },
            )),
        ));
        effects.push((
            "limiter",
            Box::new(Limiter::new(
                rate,
                LimiterParams {
                    ceiling_db: value,
                    release: value,
                    lookahead: value,
                },
            )),
        ));
        for mode in [
            DistortionMode::SoftClip,
            DistortionMode::HardClip,
            DistortionMode::Foldback,
            DistortionMode::BitCrush,
        ] {
            effects.push((
                "distortion",
                Box::new(Distortion::new(
                    rate,
                    DistortionParams {
                        mode,
                        drive_db: value,
                        tone_hz: value,
                        level_db: value,
                        mix: value,
                        crush_bits: value,
                        crush_hold: value as u32,
                    },
                )),
            ));
        }
        effects.push((
            "chorus",
            Box::new(Chorus::new(
                rate,
                ChorusParams {
                    rate_hz: value,
                    depth_ms: value,
                    delay_ms: value,
                    feedback: value,
                    mix: value,
                    voices: value as u8,
                },
            )),
        ));
        effects
    }

    const HOSTILE: [f32; 12] = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        1.0e30,
        -1.0e30,
        0.0,
        -0.0,
        -1.0,
        800.0,
        2000.0,
        f32::MIN_POSITIVE,
        3.0e38,
    ];

    #[test]
    fn no_parameter_rate_or_sample_can_break_an_effect() {
        let clean = sine(440.0, 0.25, 2048);
        for rate in [48_000.0, 0.0, 3.0, f32::NAN, f32::INFINITY, -44_100.0] {
            for built_with in HOSTILE {
                for (name, mut effect) in every_effect(rate, built_with) {
                    // Every id, every hostile value, with audio running.
                    for (round, value) in HOSTILE.iter().enumerate() {
                        for param in 0..72 {
                            effect.set_param(param, *value);
                        }
                        let mut left = clean[..256].to_vec();
                        let mut right = clean[..256].to_vec();
                        // Hostile samples among the clean ones.
                        left[round] = *value;
                        right[255 - round] = HOSTILE[(round + 5) % HOSTILE.len()];
                        for (l, r) in left.chunks_mut(128).zip(right.chunks_mut(128)) {
                            effect.process(l, r);
                        }
                        assert!(
                            left.iter().chain(&right).all(|sample| sample.is_finite()),
                            "{name} built with {built_with} at {rate} Hz, set to {value}"
                        );
                    }
                    // And it is still an effect afterwards: sane settings
                    // and clean input give finite, bounded output.
                    let mut reported = Vec::new();
                    effect.params(&mut |param, value| reported.push((param, value)));
                    assert!(
                        reported.iter().all(|(_, value)| value.is_finite()),
                        "{name}"
                    );
                    for param in 0..72 {
                        effect.set_param(param, 0.5);
                    }
                    effect.reset();
                    let (left, right) = run(effect.as_mut(), &clean);
                    let worst = peak(&left).max(peak(&right));
                    assert!(worst.is_finite() && worst < 1.0e3, "{name}: {worst}");
                }
            }
        }
    }

    #[test]
    fn one_wild_parameter_does_not_outlive_its_correction() {
        // The settings a reviewer found fatal: a ceiling of +800 dB, a
        // filter gain of +2000 dB, make-up of +800 dB — each then put back.
        let mut limiter = Limiter::new(RATE, LimiterParams::default());
        limiter.set_param(Limiter::CEILING_DB, 800.0);
        let (out, _) = run(&mut limiter, &sine(220.0, 4.0, 9600));
        assert!(peak(&out) <= 1.0 + 1.0e-6, "held to 0 dBFS: {}", peak(&out));

        let mut filter = Biquad::new(RATE, FilterKind::Peaking, 1000.0, 1.0, 0.0);
        filter.set_param(Biquad::GAIN_DB, 2000.0);
        let (out, _) = run(&mut filter, &sine(1000.0, 0.5, 24_000));
        assert!(peak(&out).is_finite());
        filter.set_param(Biquad::GAIN_DB, 0.0);
        let (out, _) = run(&mut filter, &sine(1000.0, 0.5, 24_000));
        assert!((goertzel(&out[12_000..], RATE, 1000.0) - 0.5).abs() < 0.01);

        let mut compressor = Compressor::new(RATE, CompressorParams::default());
        compressor.set_param(Compressor::MAKEUP_DB, 800.0);
        let (out, _) = run(&mut compressor, &sine(1000.0, 0.01, 24_000));
        assert!(peak(&out).is_finite());
        compressor.set_param(Compressor::MAKEUP_DB, 0.0);
        let (out, _) = run(&mut compressor, &sine(1000.0, 0.01, 24_000));
        assert!((peak(&out[12_000..]) - 0.01).abs() < 0.001);
    }

    #[test]
    fn a_silent_tail_never_leaves_state_in_the_denormal_range() {
        // A denormal is neither zero nor normal, and arithmetic on one can
        // cost many times a normal operation. After a burst and a long
        // silence no output of any effect may be one.
        let mut input = sine(300.0, 0.5, 4800);
        input.extend(std::iter::repeat_n(0.0, 96_000 * 3));
        for tone_hz in [500.0, 1000.0, 3000.0, 8000.0] {
            let mut distortion = Distortion::new(
                RATE,
                DistortionParams {
                    tone_hz,
                    ..DistortionParams::default()
                },
            );
            let _ = run(&mut distortion, &input);
            for state in distortion.tone {
                assert!(
                    state == 0.0 || state.is_normal(),
                    "tone at {tone_hz}: {state:e}"
                );
            }
        }
        for (name, mut effect) in every_effect(RATE, 0.5) {
            let (left, right) = run(effect.as_mut(), &input);
            let tail = left[left.len() - 4800..]
                .iter()
                .chain(&right[right.len() - 4800..]);
            for sample in tail {
                assert!(*sample == 0.0 || sample.is_normal(), "{name}: {sample:e}");
            }
        }
    }
}
