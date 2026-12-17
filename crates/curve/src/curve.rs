//! Keyframed curves: a value as a function of time, authored as keys.

use crate::animatable::{Animatable, MAX_COMPONENTS, all_finite, components, narrow, wide};
use crate::ease::{bezier_axis_slope, solve_bezier_axis};
use crate::num::{exceeds, finite_or, unit};

/// The tangent weight at which a weighted segment is exactly the plain
/// cubic Hermite: the Bézier handle reaches a third of the way across.
pub const DEFAULT_WEIGHT: f32 = 1.0 / 3.0;

/// How the segment *leaving* a key is interpolated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Interp {
    /// Holds the key's value until the next key.
    Constant,
    /// Straight line (shortest arc for rotations) to the next key.
    Linear,
    /// Cubic Hermite using this key's out-tangent and the next key's
    /// in-tangent, with their weights.
    #[default]
    Cubic,
}

/// How a key's tangents are obtained.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TangentMode {
    /// The authored `in_tangent` / `out_tangent` are kept as they are.
    Free,
    /// Smooth: the slope between the neighbouring keys (non-uniform
    /// Catmull–Rom); one-sided at the ends.
    #[default]
    Auto,
    /// Smooth without overshoot: per component, flat at a local
    /// extremum and limited so each segment stays monotone; flat at
    /// the ends.
    Clamped,
    /// Zero tangents.
    Flat,
    /// Each tangent points straight at its neighbouring key.
    Linear,
}

/// What a curve does outside the time range of its keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Wrap {
    /// Holds the first / last value.
    #[default]
    Clamp,
    /// Repeats the curve.
    Loop,
    /// Repeats the curve, alternately forwards and backwards.
    PingPong,
}

impl Interp {
    fn code(self) -> f32 {
        match self {
            Self::Constant => 0.0,
            Self::Linear => 1.0,
            Self::Cubic => 2.0,
        }
    }

    fn from_code(code: f32) -> Option<Self> {
        match code_index(code)? {
            0 => Some(Self::Constant),
            1 => Some(Self::Linear),
            2 => Some(Self::Cubic),
            _ => None,
        }
    }
}

impl TangentMode {
    fn code(self) -> f32 {
        match self {
            Self::Free => 0.0,
            Self::Auto => 1.0,
            Self::Clamped => 2.0,
            Self::Flat => 3.0,
            Self::Linear => 4.0,
        }
    }

    fn from_code(code: f32) -> Option<Self> {
        match code_index(code)? {
            0 => Some(Self::Free),
            1 => Some(Self::Auto),
            2 => Some(Self::Clamped),
            3 => Some(Self::Flat),
            4 => Some(Self::Linear),
            _ => None,
        }
    }
}

impl Wrap {
    pub(crate) fn code(self) -> f32 {
        match self {
            Self::Clamp => 0.0,
            Self::Loop => 1.0,
            Self::PingPong => 2.0,
        }
    }

    pub(crate) fn from_code(code: f32) -> Option<Self> {
        match code_index(code)? {
            0 => Some(Self::Clamp),
            1 => Some(Self::Loop),
            2 => Some(Self::PingPong),
            _ => None,
        }
    }
}

/// A small non-negative integer stored as a float, or `None` when the
/// float is not one.
pub(crate) fn code_index(code: f32) -> Option<u32> {
    if !(0.0..=16_777_216.0).contains(&code) || code.fract() != 0.0 {
        return None;
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "range and integrality were checked on the line above"
    )]
    let index = code as u32;
    Some(index)
}

/// Why a plain-data blob could not be turned back into a curve,
/// gradient or min–max value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CurveError {
    /// The data ends before the header or the keys it announces.
    Truncated,
    /// The header does not describe this kind of object.
    BadHeader,
    /// The key count is not a whole number or does not match the length.
    BadKeyCount,
    /// An enumeration code is not one this version writes.
    BadEnum,
    /// A time, value or weight is NaN or infinite.
    NonFinite,
}

impl core::fmt::Display for CurveError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Truncated => "curve data ends before the keys it announces",
            Self::BadHeader => "curve data header is not recognised",
            Self::BadKeyCount => "curve data key count does not match its length",
            Self::BadEnum => "curve data holds an unknown enumeration code",
            Self::NonFinite => "curve data holds a non-finite number",
        })
    }
}

impl std::error::Error for CurveError {}

/// One keyframe.
///
/// Tangents are slopes — change of value per unit of time — and are
/// only read by [`Interp::Cubic`] segments. Weights are the fraction of
/// the adjoining segment a tangent's handle spans; [`DEFAULT_WEIGHT`]
/// gives the ordinary Hermite, larger values hold the tangent's
/// direction longer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Key<T> {
    /// When the key sits, in the curve's own time unit.
    pub time: f32,
    /// The value at that time.
    pub value: T,
    /// Slope arriving at the key.
    pub in_tangent: T,
    /// Slope leaving the key.
    pub out_tangent: T,
    /// Weight of the arriving tangent, in `[0, 1]`.
    pub in_weight: f32,
    /// Weight of the leaving tangent, in `[0, 1]`.
    pub out_weight: f32,
    /// How the segment leaving this key is interpolated.
    pub interp: Interp,
    /// How the tangents are obtained whenever the curve is edited.
    pub tangent_mode: TangentMode,
}

impl<T: Animatable> Key<T> {
    fn with(time: f32, value: T, interp: Interp, tangent_mode: TangentMode) -> Self {
        Self {
            time,
            value,
            in_tangent: T::ZERO,
            out_tangent: T::ZERO,
            in_weight: DEFAULT_WEIGHT,
            out_weight: DEFAULT_WEIGHT,
            interp,
            tangent_mode,
        }
    }

    /// A smooth key: cubic, with automatic tangents.
    #[must_use]
    pub fn new(time: f32, value: T) -> Self {
        Self::with(time, value, Interp::Cubic, TangentMode::Auto)
    }

    /// A key joined to the next by a straight line.
    #[must_use]
    pub fn linear(time: f32, value: T) -> Self {
        Self::with(time, value, Interp::Linear, TangentMode::Linear)
    }

    /// A key whose value holds until the next key.
    #[must_use]
    pub fn constant(time: f32, value: T) -> Self {
        Self::with(time, value, Interp::Constant, TangentMode::Flat)
    }

    /// A smooth key whose tangent cannot cause an overshoot: flat at a
    /// peak or trough, limited elsewhere. A curve made only of such
    /// keys stays within the values of its keys.
    #[must_use]
    pub fn clamped(time: f32, value: T) -> Self {
        Self::with(time, value, Interp::Cubic, TangentMode::Clamped)
    }

    /// A cubic key with flat tangents: eases in and out of the value.
    #[must_use]
    pub fn flat(time: f32, value: T) -> Self {
        Self::with(time, value, Interp::Cubic, TangentMode::Flat)
    }

    /// A cubic key with authored tangents (slopes, value per time).
    #[must_use]
    pub fn with_tangents(time: f32, value: T, in_tangent: T, out_tangent: T) -> Self {
        Self {
            in_tangent,
            out_tangent,
            ..Self::with(time, value, Interp::Cubic, TangentMode::Free)
        }
    }

    /// The same key with tangent weights (each clamped to `[0, 1]`).
    #[must_use]
    pub fn with_weights(mut self, in_weight: f32, out_weight: f32) -> Self {
        self.in_weight = unit(in_weight);
        self.out_weight = unit(out_weight);
        self
    }

    /// The same key with a different interpolation toward the next key.
    #[must_use]
    pub fn with_interp(mut self, interp: Interp) -> Self {
        self.interp = interp;
        self
    }
}

/// Remembers which segment the last evaluation landed in, so playing a
/// curve forwards costs no search. One cursor per playing instance;
/// any cursor is valid for any curve.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CurveCursor {
    index: usize,
}

/// A value as a function of time, defined by keys sorted by time.
///
/// An empty curve evaluates to [`Animatable::REST`]; a single key is a
/// constant. Keys may share a time, which makes a step: the later key
/// wins from that instant on.
#[derive(Clone, Debug, PartialEq)]
pub struct Curve<T> {
    keys: Vec<Key<T>>,
    /// Behaviour before the first key.
    pub pre_wrap: Wrap,
    /// Behaviour after the last key.
    pub post_wrap: Wrap,
}

impl<T: Animatable> Default for Curve<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// The most keys [`Curve::from_fn`] will make, whatever it is asked
/// for: a count is a number a caller computed, and must not be able to
/// ask for all of memory.
const MAX_SAMPLES: usize = 65_536;

/// Where a requested time lands once the wrap modes have been applied.
#[derive(Clone, Copy)]
struct Folded {
    /// The time inside the key range.
    time: f32,
    /// The request was before the first key and is being held there.
    before_start: bool,
    /// The request was outside the keys and is being held at an end,
    /// so the value is not changing.
    held: bool,
    /// The request fell on a backwards leg of a ping-pong.
    reversed: bool,
}

/// The time between two keys in `f64`, where it cannot overflow.
fn gap(from: f32, to: f32) -> f64 {
    f64::from(to) - f64::from(from)
}

/// The slope from one key to another. Worked in `f64` and saturated:
/// finite keys always give a finite slope, however large their values
/// or however close their times.
fn slope<T: Animatable>(from: &Key<T>, to: &Key<T>) -> T {
    let span = gap(from.time, to.time);
    if span.is_nan() || span <= 0.0 {
        return T::ZERO;
    }
    let (a, b) = (wide(from.value), wide(to.value));
    narrow(core::array::from_fn(|i| (b[i] - a[i]) / span))
}

/// The overshoot-free tangent at `current`: per component, zero at a
/// local extremum, otherwise the Catmull–Rom slope limited to three
/// times the gentler neighbouring secant (the monotone-cubic bound).
/// Worked in `f64` and saturated, like [`slope`].
fn clamped_tangent<T: Animatable>(previous: &Key<T>, current: &Key<T>, next: &Key<T>) -> T {
    let before = gap(previous.time, current.time);
    let after = gap(current.time, next.time);
    if !(before > 0.0 && after > 0.0) {
        return T::ZERO;
    }
    let p = wide(previous.value);
    let c = wide(current.value);
    let n = wide(next.value);
    let mut out = [0.0f64; MAX_COMPONENTS];
    for index in 0..T::COMPONENTS.min(MAX_COMPONENTS) {
        let secant_in = (c[index] - p[index]) / before;
        let secant_out = (n[index] - c[index]) / after;
        // Written so that a NaN component takes the flat branch.
        let agreement = secant_in * secant_out;
        if agreement.is_nan() || agreement <= 0.0 {
            continue;
        }
        let smooth = (n[index] - p[index]) / (before + after);
        let limit = 3.0 * secant_in.abs().min(secant_out.abs());
        out[index] = smooth.max(-limit).min(limit);
    }
    narrow(out)
}

/// A fraction already in `[0, 1]` back in `f32`.
fn unit_f32(u: f64) -> f32 {
    #[allow(
        clippy::cast_possible_truncation,
        reason = "a fraction in [0, 1], limited again on the way out"
    )]
    let narrow = u as f32;
    unit(narrow)
}

/// Whether a cubic segment uses its tangent weights (a Bézier) rather
/// than the plain Hermite they reduce to at [`DEFAULT_WEIGHT`].
fn is_weighted<T>(from: &Key<T>, to: &Key<T>) -> bool {
    (from.out_weight - DEFAULT_WEIGHT).abs() > 1.0e-4
        || (to.in_weight - DEFAULT_WEIGHT).abs() > 1.0e-4
}

impl<T: Animatable> Curve<T> {
    /// An empty curve.
    #[must_use]
    pub fn new() -> Self {
        Self {
            keys: Vec::new(),
            pre_wrap: Wrap::Clamp,
            post_wrap: Wrap::Clamp,
        }
    }

    /// A curve through `keys`, sorted by time (keys sharing a time keep
    /// their given order) with every non-free tangent resolved.
    #[must_use]
    pub fn from_keys(mut keys: Vec<Key<T>>) -> Self {
        keys.sort_by(|a, b| a.time.total_cmp(&b.time));
        let mut curve = Self {
            keys,
            pre_wrap: Wrap::Clamp,
            post_wrap: Wrap::Clamp,
        };
        curve.resolve();
        curve
    }

    /// A curve that is `value` at every time.
    #[must_use]
    pub fn constant(value: T) -> Self {
        Self::from_keys(vec![Key::constant(0.0, value)])
    }

    /// A straight line from `v0` at `t0` to `v1` at `t1`.
    #[must_use]
    pub fn linear(t0: f32, v0: T, t1: f32, v1: T) -> Self {
        Self::from_keys(vec![Key::linear(t0, v0), Key::linear(t1, v1)])
    }

    /// A smooth move from `v0` at `t0` to `v1` at `t1` with zero slope
    /// at both ends.
    #[must_use]
    pub fn ease_in_out(t0: f32, v0: T, t1: f32, v1: T) -> Self {
        Self::from_keys(vec![Key::flat(t0, v0), Key::flat(t1, v1)])
    }

    /// A curve of straight segments through `(time, value)` points.
    #[must_use]
    pub fn from_points(points: &[(f32, T)]) -> Self {
        Self::from_keys(
            points
                .iter()
                .map(|(time, value)| Key::linear(*time, *value))
                .collect(),
        )
    }

    /// A smooth curve through `(time, value)` points, with automatic
    /// tangents.
    #[must_use]
    pub fn smooth(points: &[(f32, T)]) -> Self {
        Self::from_keys(
            points
                .iter()
                .map(|(time, value)| Key::new(*time, *value))
                .collect(),
        )
    }

    /// A curve that approximates `function` over `[start, end]` with
    /// `samples` evenly spaced keys (at least two, at most 65 536)
    /// joined by straight segments — for turning a formula into data.
    #[must_use]
    pub fn from_fn(
        samples: usize,
        start: f32,
        end: f32,
        mut function: impl FnMut(f32) -> T,
    ) -> Self {
        let samples = samples.clamp(2, MAX_SAMPLES);
        let mut keys = Vec::with_capacity(samples);
        for index in 0..samples {
            #[allow(
                clippy::cast_precision_loss,
                reason = "sample counts are far below f32's exact-integer range"
            )]
            let time = start + (end - start) * (index as f32 / (samples - 1) as f32);
            keys.push(Key::linear(time, function(time)));
        }
        Self::from_keys(keys)
    }

    /// The same curve with the given behaviour outside its keys.
    #[must_use]
    pub fn with_wrap(mut self, pre: Wrap, post: Wrap) -> Self {
        self.pre_wrap = pre;
        self.post_wrap = post;
        self
    }

    /// Makes the curve repeat without a kink: sets both wrap modes to
    /// [`Wrap::Loop`] and gives the first and last keys one shared
    /// tangent, the slope from the key before the last to the key
    /// after the first, taken across the seam.
    ///
    /// The two end keys become [`TangentMode::Free`] so the seam
    /// survives later edits and saving; the first and last keys should
    /// hold the same value (otherwise the loop jumps whatever the
    /// tangents are). Needs at least three keys to have neighbours on
    /// both sides; with fewer only the wrap modes change.
    pub fn close_loop(&mut self) {
        self.pre_wrap = Wrap::Loop;
        self.post_wrap = Wrap::Loop;
        let count = self.keys.len();
        let span = self.duration();
        if count < 3 || span <= 0.0 {
            return;
        }
        let before = Key {
            time: self.keys[count - 2].time - span,
            ..self.keys[count - 2]
        };
        let tangent = slope(&before, &self.keys[1]);
        for index in [0, count - 1] {
            let key = &mut self.keys[index];
            key.in_tangent = tangent;
            key.out_tangent = tangent;
            key.tangent_mode = TangentMode::Free;
        }
    }

    /// Inserts a key in time order (after any key sharing its time) and
    /// re-resolves tangents. Returns the key's index.
    pub fn add_key(&mut self, key: Key<T>) -> usize {
        let index = self.keys.partition_point(|k| k.time <= key.time);
        self.keys.insert(index, key);
        self.resolve();
        index
    }

    /// Removes and returns the key at `index`, or `None` when there is
    /// no such key.
    pub fn remove_key(&mut self, index: usize) -> Option<Key<T>> {
        if index >= self.keys.len() {
            return None;
        }
        let key = self.keys.remove(index);
        self.resolve();
        Some(key)
    }

    /// Replaces the key at `index` (appending when `index` is past the
    /// end), keeping the keys sorted. Returns the key's new index.
    pub fn set_key(&mut self, index: usize, key: Key<T>) -> usize {
        if index < self.keys.len() {
            self.keys.remove(index);
        }
        self.add_key(key)
    }

    /// The keys, in time order, with resolved tangents.
    #[must_use]
    pub fn keys(&self) -> &[Key<T>] {
        &self.keys
    }

    /// How many keys the curve has.
    #[must_use]
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether the curve has no keys.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Time of the first key; zero for an empty curve.
    #[must_use]
    pub fn start_time(&self) -> f32 {
        self.keys.first().map_or(0.0, |key| key.time)
    }

    /// Time of the last key; zero for an empty curve.
    #[must_use]
    pub fn end_time(&self) -> f32 {
        self.keys.last().map_or(0.0, |key| key.time)
    }

    /// Time between the first and last key.
    #[must_use]
    pub fn duration(&self) -> f32 {
        self.end_time() - self.start_time()
    }

    /// The value at `time`, found by binary search.
    ///
    /// Before the first key and after the last the wrap modes apply.
    /// A `time` that is not a number reads as the start of the curve;
    /// an infinite one reads as the nearer end, or as the start when
    /// that side loops.
    #[must_use]
    pub fn sample(&self, time: f32) -> T {
        match self.keys.as_slice() {
            [] => T::REST,
            [only] => only.value,
            keys => {
                let folded = self.fold(time);
                if folded.before_start {
                    // Keys sharing the first time make a step at that
                    // instant; before it, the first of them holds.
                    return keys[0].value;
                }
                Self::evaluate(keys, Self::segment(keys, folded.time), folded.time)
            }
        }
    }

    /// The value at `time`, starting the search from where `cursor`
    /// last landed: constant time when playback moves steadily forward,
    /// a binary search after a jump. Agrees with [`Curve::sample`] for
    /// every time.
    pub fn sample_with(&self, cursor: &mut CurveCursor, time: f32) -> T {
        match self.keys.as_slice() {
            [] => T::REST,
            [only] => only.value,
            keys => {
                let folded = self.fold(time);
                if folded.before_start {
                    cursor.index = 0;
                    return keys[0].value;
                }
                let time = folded.time;
                let last_segment = keys.len() - 2;
                let mut index = cursor.index.min(last_segment);
                let inside = |i: usize| keys[i].time <= time && time < keys[i + 1].time;
                if !inside(index) {
                    index = if index < last_segment && inside(index + 1) {
                        index + 1
                    } else {
                        Self::segment(keys, time)
                    };
                }
                cursor.index = index;
                Self::evaluate(keys, index, time)
            }
        }
    }

    /// The rate of change at `time`, in value per unit time,
    /// differentiated exactly from the segment's own formula.
    ///
    /// At a key it is the slope of the segment leaving the key, and at
    /// the last key the slope arriving. It is zero where the value is
    /// held: on a constant segment, outside the keys under
    /// [`Wrap::Clamp`], and for a curve with fewer than two keys. On
    /// the backwards leg of a ping-pong the sign is reversed, as the
    /// motion is. For rotations this is the component-wise rate of the
    /// quaternion, not an angular velocity.
    #[must_use]
    pub fn sample_derivative(&self, time: f32) -> T {
        let keys = self.keys.as_slice();
        if keys.len() < 2 {
            return T::ZERO;
        }
        let folded = self.fold(time);
        if folded.held {
            return T::ZERO;
        }
        let rate = Self::slope_at(keys, Self::segment(keys, folded.time), folded.time);
        if folded.reversed {
            rate.scale(-1.0)
        } else {
            rate
        }
    }

    /// Fills `out` with evenly spaced samples from the first key's time
    /// to the last key's time inclusive — a lookup table.
    pub fn bake_into(&self, out: &mut [T]) {
        let count = out.len();
        let start = f64::from(self.start_time());
        let span = gap(self.start_time(), self.end_time());
        let mut cursor = CurveCursor::default();
        for (index, slot) in out.iter_mut().enumerate() {
            #[allow(
                clippy::cast_precision_loss,
                reason = "table sizes are far below f64's exact-integer range"
            )]
            let fraction = if count > 1 {
                index as f64 / (count - 1) as f64
            } else {
                0.0
            };
            // In `f64`: the span between keys at the ends of `f32`'s
            // range is not itself an `f32`.
            #[allow(
                clippy::cast_possible_truncation,
                reason = "a time between the first and last key, both f32"
            )]
            let time = (start + span * fraction) as f32;
            *slot = self.sample_with(&mut cursor, time);
        }
    }

    /// The curve as a flat list of numbers, for saving:
    /// `[pre_wrap, post_wrap, key_count]` then, per key,
    /// `[time, interp, tangent_mode, in_weight, out_weight, value…,
    /// in_tangent…, out_tangent…]`.
    #[must_use]
    pub fn to_data(&self) -> Vec<f32> {
        let stride = 5 + 3 * T::COMPONENTS;
        let mut data = Vec::with_capacity(3 + stride * self.keys.len());
        data.push(self.pre_wrap.code());
        data.push(self.post_wrap.code());
        #[allow(
            clippy::cast_precision_loss,
            reason = "key counts are far below f32's exact-integer range"
        )]
        data.push(self.keys.len() as f32);
        let mut scratch = [0.0; MAX_COMPONENTS];
        let width = T::COMPONENTS.min(MAX_COMPONENTS);
        for key in &self.keys {
            data.extend_from_slice(&[
                key.time,
                key.interp.code(),
                key.tangent_mode.code(),
                key.in_weight,
                key.out_weight,
            ]);
            for part in [key.value, key.in_tangent, key.out_tangent] {
                part.write(&mut scratch);
                data.extend_from_slice(&scratch[..width]);
            }
        }
        data
    }

    /// Rebuilds a curve from [`Curve::to_data`]'s output.
    ///
    /// # Errors
    ///
    /// Reports data that is too short, announces a key count it does
    /// not hold, carries an unknown enumeration code, or contains a
    /// non-finite number.
    pub fn from_data(data: &[f32]) -> Result<Self, CurveError> {
        let [pre, post, count, rest @ ..] = data else {
            return Err(CurveError::Truncated);
        };
        let pre_wrap = Wrap::from_code(*pre).ok_or(CurveError::BadEnum)?;
        let post_wrap = Wrap::from_code(*post).ok_or(CurveError::BadEnum)?;
        let count = code_index(*count).ok_or(CurveError::BadKeyCount)? as usize;
        let width = T::COMPONENTS.min(MAX_COMPONENTS);
        let stride = 5 + 3 * width;
        let needed = count.checked_mul(stride).ok_or(CurveError::BadKeyCount)?;
        if rest.len() < needed {
            return Err(CurveError::Truncated);
        }
        if rest.len() > needed {
            return Err(CurveError::BadKeyCount);
        }
        if rest.iter().any(|value| !value.is_finite()) {
            return Err(CurveError::NonFinite);
        }
        let mut keys = Vec::with_capacity(count);
        for chunk in rest.chunks_exact(stride) {
            let (head, body) = chunk.split_at(5);
            keys.push(Key {
                time: head[0],
                interp: Interp::from_code(head[1]).ok_or(CurveError::BadEnum)?,
                tangent_mode: TangentMode::from_code(head[2]).ok_or(CurveError::BadEnum)?,
                in_weight: unit(head[3]),
                out_weight: unit(head[4]),
                value: T::read(&body[..width]),
                in_tangent: T::read(&body[width..2 * width]),
                out_tangent: T::read(&body[2 * width..]),
            });
        }
        Ok(Self::from_keys(keys).with_wrap(pre_wrap, post_wrap))
    }

    /// Brings consecutive values into the same representation and
    /// recomputes every tangent whose mode asks for it.
    fn resolve(&mut self) {
        // Rotations first: each key's quaternion is moved into the
        // hemisphere of the key before it, so tangent arithmetic and
        // cubic blends never cross the double cover.
        for index in 1..self.keys.len() {
            let reference = self.keys[index - 1].value;
            let key = &mut self.keys[index];
            let near = key.value.near(reference);
            if components(near).map(f32::to_bits) != components(key.value).map(f32::to_bits) {
                key.value = near;
                key.in_tangent = key.in_tangent.scale(-1.0);
                key.out_tangent = key.out_tangent.scale(-1.0);
            }
        }
        for index in 0..self.keys.len() {
            let current = self.keys[index];
            // A neighbour sharing this key's time is the other half of
            // a step, not a point to curve toward: that side is an end.
            let previous = index
                .checked_sub(1)
                .map(|i| self.keys[i])
                .filter(|p| p.time < current.time);
            let next = self
                .keys
                .get(index + 1)
                .copied()
                .filter(|n| n.time > current.time);
            let (in_tangent, out_tangent) = match current.tangent_mode {
                TangentMode::Free => continue,
                TangentMode::Flat => (T::ZERO, T::ZERO),
                TangentMode::Linear => {
                    let arriving = previous.as_ref().map(|p| slope(p, &current));
                    let leaving = next.as_ref().map(|n| slope(&current, n));
                    (
                        arriving.or(leaving).unwrap_or(T::ZERO),
                        leaving.or(arriving).unwrap_or(T::ZERO),
                    )
                }
                TangentMode::Auto => {
                    let tangent = match (previous.as_ref(), next.as_ref()) {
                        (Some(p), Some(n)) => slope(p, n),
                        (Some(p), None) => slope(p, &current),
                        (None, Some(n)) => slope(&current, n),
                        (None, None) => T::ZERO,
                    };
                    (tangent, tangent)
                }
                TangentMode::Clamped => {
                    let tangent = match (previous.as_ref(), next.as_ref()) {
                        (Some(p), Some(n)) => clamped_tangent(p, &current, n),
                        _ => T::ZERO,
                    };
                    (tangent, tangent)
                }
            };
            let key = &mut self.keys[index];
            key.in_tangent = in_tangent;
            key.out_tangent = out_tangent;
        }
    }

    /// `time` folded into the key range according to the wrap modes.
    fn fold(&self, time: f32) -> Folded {
        let start = self.start_time();
        let end = self.end_time();
        let span = end - start;
        let inside = |time: f32| Folded {
            time,
            before_start: false,
            held: false,
            reversed: false,
        };
        // Not-a-number has no place on the time line: read the start.
        let time = if time.is_nan() { start } else { time };
        let mode = if time < start {
            self.pre_wrap
        } else if time > end || (time >= end && self.post_wrap == Wrap::Loop) {
            // A looping curve owns [start, end): the end itself is the
            // start of the next pass, so the loop has one value there.
            self.post_wrap
        } else {
            return inside(time);
        };
        // A zero or broken span leaves nothing to fold over, and an
        // infinite time has no phase: both read as the start.
        let phase = |period: f32| finite_or((time - start).rem_euclid(period), 0.0);
        match mode {
            Wrap::Loop if span > 0.0 => inside(start + phase(span)),
            Wrap::PingPong if span > 0.0 => {
                let folded = phase(2.0 * span);
                if folded > span {
                    Folded {
                        reversed: true,
                        ..inside(start + (2.0 * span - folded))
                    }
                } else {
                    inside(start + folded)
                }
            }
            _ => Folded {
                time: if time < start { start } else { end },
                before_start: time < start,
                held: true,
                reversed: false,
            },
        }
    }

    /// Index of the key starting the segment that holds `time`.
    /// Requires at least two keys.
    fn segment(keys: &[Key<T>], time: f32) -> usize {
        keys.partition_point(|key| key.time <= time)
            .saturating_sub(1)
            .min(keys.len().saturating_sub(2))
    }

    /// Where `time` sits between two keys, `[0, 1]`, worked out in
    /// `f64` so that keys at the ends of `f32`'s range still have a
    /// finite span. Requires `from < to`.
    fn fraction(from: f32, to: f32, time: f32) -> f32 {
        let u = (f64::from(time) - f64::from(from)) / gap(from, to);
        #[allow(
            clippy::cast_possible_truncation,
            reason = "a fraction, limited to [0, 1] on the way out"
        )]
        let narrow = unit(u as f32);
        narrow
    }

    /// Evaluates segment `index` (between keys `index` and `index + 1`).
    ///
    /// Total for finite keys: the sum is done in `f32` and, only when
    /// that overflows, again in `f64` with the result saturated to the
    /// largest finite value — so finite keys never sample to infinity or
    /// NaN, whatever their values, tangents and times.
    fn evaluate(keys: &[Key<T>], index: usize, time: f32) -> T {
        let from = &keys[index];
        let to = &keys[index + 1];
        if time >= to.time {
            return to.value;
        }
        // Written so that key times that are not numbers hold.
        if !exceeds(to.time, from.time) || time <= from.time {
            return from.value;
        }
        let u = Self::fraction(from.time, to.time, time);
        let span = to.time - from.time;
        let quick = match from.interp {
            Interp::Constant => return from.value,
            Interp::Linear => T::lerp(from.value, to.value, u),
            Interp::Cubic => {
                if is_weighted(from, to) {
                    // A cubic Bézier in (time, value): find the
                    // parameter whose time coordinate is `u`, then read
                    // the value coordinate there.
                    let out_weight = unit(from.out_weight);
                    let in_weight = unit(to.in_weight);
                    let s = solve_bezier_axis(out_weight, 1.0 - in_weight, u);
                    let inv = 1.0 - s;
                    let handle_out = from.value.add(from.out_tangent.scale(out_weight * span));
                    let handle_in = to.value.sub(to.in_tangent.scale(in_weight * span));
                    from.value
                        .scale(inv * inv * inv)
                        .add(handle_out.scale(3.0 * inv * inv * s))
                        .add(handle_in.scale(3.0 * inv * s * s))
                        .add(to.value.scale(s * s * s))
                } else {
                    let u2 = u * u;
                    let u3 = u2 * u;
                    from.value
                        .scale(2.0 * u3 - 3.0 * u2 + 1.0)
                        .add(from.out_tangent.scale((u3 - 2.0 * u2 + u) * span))
                        .add(to.value.scale(3.0 * u2 - 2.0 * u3))
                        .add(to.in_tangent.scale((u3 - u2) * span))
                }
            }
        };
        // Arithmetic on finite numbers only leaves the finite range by
        // overflowing, and an overflow never comes back: one check of
        // the result catches every case.
        if all_finite(quick) {
            quick.finish()
        } else {
            Self::evaluate_wide(from, to, u).finish()
        }
    }

    /// [`Curve::evaluate`]'s formulas per component in `f64`,
    /// saturated: the slow path for values or tangents so large that
    /// the `f32` sum overflowed. Requires `from.time < to.time`.
    fn evaluate_wide(from: &Key<T>, to: &Key<T>, u: f32) -> T {
        let span = gap(from.time, to.time);
        let (v0, v1) = (wide(from.value), wide(to.value));
        let (m0, m1) = (wide(from.out_tangent), wide(to.in_tangent));
        let u = f64::from(u);
        narrow(match from.interp {
            Interp::Constant => v0,
            Interp::Linear => core::array::from_fn(|i| v0[i] + (v1[i] - v0[i]) * u),
            Interp::Cubic if is_weighted(from, to) => {
                let out_weight = unit(from.out_weight);
                let in_weight = unit(to.in_weight);
                let s = f64::from(solve_bezier_axis(out_weight, 1.0 - in_weight, unit_f32(u)));
                let (w0, w1) = (f64::from(out_weight) * span, f64::from(in_weight) * span);
                let inv = 1.0 - s;
                core::array::from_fn(|i| {
                    let handle_out = v0[i] + m0[i] * w0;
                    let handle_in = v1[i] - m1[i] * w1;
                    v0[i] * inv * inv * inv
                        + handle_out * 3.0 * inv * inv * s
                        + handle_in * 3.0 * inv * s * s
                        + v1[i] * s * s * s
                })
            }
            Interp::Cubic => {
                let (u2, u3) = (u * u, u * u * u);
                core::array::from_fn(|i| {
                    v0[i] * (2.0 * u3 - 3.0 * u2 + 1.0)
                        + m0[i] * (u3 - 2.0 * u2 + u) * span
                        + v1[i] * (3.0 * u2 - 2.0 * u3)
                        + m1[i] * (u3 - u2) * span
                })
            }
        })
    }

    /// The rate of change inside segment `index` at `time`: the
    /// derivative of exactly the formula [`Curve::evaluate`] uses.
    ///
    /// Like [`Curve::evaluate`], redone in `f64` and saturated when the
    /// `f32` arithmetic overflows: a steep but finite curve reports the
    /// largest finite rate, never infinity.
    fn slope_at(keys: &[Key<T>], index: usize, time: f32) -> T {
        let from = &keys[index];
        let to = &keys[index + 1];
        if !exceeds(to.time, from.time) {
            return T::ZERO;
        }
        let span = to.time - from.time;
        let u = Self::fraction(from.time, to.time, time);
        let quick = match from.interp {
            Interp::Constant => return T::ZERO,
            Interp::Linear => T::lerp_derivative(from.value, to.value, u).scale(1.0 / span),
            Interp::Cubic => {
                if is_weighted(from, to) {
                    // Value and time are both cubics in the parameter
                    // `s`: the slope is their derivatives' quotient.
                    let out_weight = unit(from.out_weight);
                    let in_weight = unit(to.in_weight);
                    let s = solve_bezier_axis(out_weight, 1.0 - in_weight, u);
                    let inv = 1.0 - s;
                    let handle_out = from.value.add(from.out_tangent.scale(out_weight * span));
                    let handle_in = to.value.sub(to.in_tangent.scale(in_weight * span));
                    let value_rate = handle_out
                        .sub(from.value)
                        .scale(3.0 * inv * inv)
                        .add(handle_in.sub(handle_out).scale(6.0 * inv * s))
                        .add(to.value.sub(handle_in).scale(3.0 * s * s));
                    // Where the time axis stands still the curve is
                    // vertical; report a large slope, not an infinite one.
                    let time_rate = bezier_axis_slope(out_weight, 1.0 - in_weight, s).max(1.0e-6);
                    value_rate.scale(1.0 / (time_rate * span))
                } else {
                    let u2 = u * u;
                    from.value
                        .scale(6.0 * u2 - 6.0 * u)
                        .add(from.out_tangent.scale((3.0 * u2 - 4.0 * u + 1.0) * span))
                        .add(to.value.scale(6.0 * u - 6.0 * u2))
                        .add(to.in_tangent.scale((3.0 * u2 - 2.0 * u) * span))
                        .scale(1.0 / span)
                }
            }
        };
        if all_finite(quick) {
            quick
        } else {
            Self::slope_at_wide(from, to, u)
        }
    }

    /// [`Curve::slope_at`] per component in `f64`, saturated. Requires
    /// `from.time < to.time`. Rotations take the chord's rate, which is
    /// what the overflow path can offer for values that large.
    fn slope_at_wide(from: &Key<T>, to: &Key<T>, u: f32) -> T {
        let span = gap(from.time, to.time);
        let (v0, v1) = (wide(from.value), wide(to.value));
        let (m0, m1) = (wide(from.out_tangent), wide(to.in_tangent));
        let u = f64::from(u);
        narrow(match from.interp {
            Interp::Constant => [0.0; MAX_COMPONENTS],
            Interp::Linear => core::array::from_fn(|i| (v1[i] - v0[i]) / span),
            Interp::Cubic if is_weighted(from, to) => {
                let out_weight = unit(from.out_weight);
                let in_weight = unit(to.in_weight);
                let s32 = solve_bezier_axis(out_weight, 1.0 - in_weight, unit_f32(u));
                let s = f64::from(s32);
                let (w0, w1) = (f64::from(out_weight) * span, f64::from(in_weight) * span);
                let inv = 1.0 - s;
                let time_rate =
                    f64::from(bezier_axis_slope(out_weight, 1.0 - in_weight, s32).max(1.0e-6));
                core::array::from_fn(|i| {
                    let handle_out = v0[i] + m0[i] * w0;
                    let handle_in = v1[i] - m1[i] * w1;
                    ((handle_out - v0[i]) * 3.0 * inv * inv
                        + (handle_in - handle_out) * 6.0 * inv * s
                        + (v1[i] - handle_in) * 3.0 * s * s)
                        / (time_rate * span)
                })
            }
            Interp::Cubic => {
                let u2 = u * u;
                core::array::from_fn(|i| {
                    (v0[i] * (6.0 * u2 - 6.0 * u) + v1[i] * (6.0 * u - 6.0 * u2)) / span
                        + m0[i] * (3.0 * u2 - 4.0 * u + 1.0)
                        + m1[i] * (3.0 * u2 - 2.0 * u)
                })
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use renew_math::{Quat, Vec3};

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn a_curve_passes_through_its_keys_and_between_them() {
        let curve = Curve::from_keys(vec![
            Key::linear(0.0, 0.0f32),
            Key::linear(1.0, 10.0),
            Key::constant(2.0, 4.0),
            Key::linear(3.0, 8.0),
        ]);
        assert!(close(curve.sample(0.0), 0.0));
        assert!(close(curve.sample(1.0), 10.0));
        assert!(close(curve.sample(0.25), 2.5));
        assert!(close(curve.sample(1.5), 7.0));
        assert!(close(curve.sample(2.5), 4.0), "constant holds");
        assert!(close(curve.sample(3.0), 8.0));
        assert!(close(curve.sample(-5.0), 0.0), "clamped before");
        assert!(close(curve.sample(9.0), 8.0), "clamped after");
    }

    #[test]
    fn convenience_constructors_agree_with_keys() {
        let line = Curve::from_points(&[(0.0, 1.0f32), (2.0, 5.0)]);
        assert!(close(line.sample(0.5), 2.0));
        let square = Curve::from_fn(65, 0.0, 2.0, |x| x * x);
        assert!((square.sample(1.3) - 1.69).abs() < 1e-3);
        let bend = Curve::smooth(&[(0.0, 0.0f32), (1.0, 1.0), (2.0, 0.0)]);
        assert!(close(bend.sample(1.0), 1.0) && bend.sample(0.5) > 0.5);
        assert_eq!(Curve::<f32>::new().sample(3.0).to_bits(), 0.0f32.to_bits());
    }

    #[test]
    fn the_derivative_matches_the_slope() {
        let line = Curve::linear(0.0, 1.0f32, 4.0, 9.0);
        assert!((line.sample_derivative(2.0) - 2.0).abs() < 1e-3);
        let eased = Curve::ease_in_out(0.0, 0.0f32, 2.0, 1.0);
        // Smoothstep's steepest slope is 1.5 over its (two unit) span.
        assert!((eased.sample_derivative(1.0) - 0.75).abs() < 1e-3);
        assert!(Curve::constant(3.0f32).sample_derivative(0.5).abs() < 1e-9);
    }

    #[test]
    fn a_closed_loop_has_no_kink_at_the_seam() {
        let keys = vec![
            Key::new(0.0, 0.0f32),
            Key::new(1.0, 2.0),
            Key::new(3.0, -1.0),
            Key::new(4.0, 0.0),
        ];
        let open = Curve::from_keys(keys.clone()).with_wrap(Wrap::Loop, Wrap::Loop);
        let mut closed = Curve::from_keys(keys);
        closed.close_loop();
        let kink = |curve: &Curve<f32>| {
            (curve.sample_derivative(0.01) - curve.sample_derivative(3.99)).abs()
        };
        assert!(kink(&open) > 0.5, "one-sided end tangents do not match");
        assert!(kink(&closed) < 0.1, "{}", kink(&closed));
        assert!(close(closed.sample(4.0), 0.0) && close(closed.sample(8.5), closed.sample(0.5)));
        // The seam's slope: from (3 - 4, -1) to (1, 2), i.e. 3 over 2.
        assert!((closed.sample_derivative(0.0) - 1.5).abs() < 0.05);
        let reloaded = Curve::<f32>::from_data(&closed.to_data()).unwrap();
        assert_eq!(reloaded, closed);
    }

    /// M8: two keys at one time are a step; the curve on either side
    /// must not bend toward the other half.
    #[test]
    fn a_step_made_of_two_keys_leaves_its_neighbours_flat() {
        for make in [
            Key::new as fn(f32, f32) -> Key<f32>,
            Key::linear,
            Key::clamped,
        ] {
            let curve = Curve::from_keys(vec![
                make(0.0, 0.0),
                make(1.0, 0.0),
                make(1.0, 10.0),
                make(2.0, 10.0),
            ]);
            for step in 0..=200u8 {
                let t = f32::from(step) * 0.01;
                let value = curve.sample(t);
                let expected = if t < 1.0 { 0.0 } else { 10.0 };
                assert!((value - expected).abs() < 1e-4, "at {t}: {value}");
            }
        }
        // A sloped approach to a step keeps its slope right up to it.
        let ramp = Curve::from_keys(vec![
            Key::new(0.0, 0.0f32),
            Key::new(1.0, 2.0),
            Key::new(1.0, 10.0),
            Key::new(2.0, 14.0),
        ]);
        assert!(close(ramp.sample(0.5), 1.0) && close(ramp.sample(1.5), 12.0));
    }

    /// m3: the derivative is exact at the ends and far from zero.
    #[test]
    fn the_derivative_is_exact_at_the_ends_at_large_times_and_for_every_segment_kind() {
        let line = Curve::linear(0.0, 0.0f32, 4.0, 8.0);
        for t in [0.0f32, 1.3, 4.0] {
            assert!(close(line.sample_derivative(t), 2.0), "at {t}");
        }
        assert!(
            close(line.sample_derivative(-1.0), 0.0) && close(line.sample_derivative(5.0), 0.0)
        );
        let far = Curve::linear(100_000.0, 0.0f32, 100_001.0, 1.0);
        assert!(close(far.sample_derivative(100_000.5), 1.0));
        // Against a central difference in double precision, for plain
        // and weighted cubics, with wrapping.
        let curves = [
            Curve::smooth(&[(0.0, 0.0f32), (1.0, 2.0), (2.5, -1.0), (4.0, 0.5)]),
            Curve::from_keys(vec![
                Key::with_tangents(0.0, 0.0f32, 0.0, 3.0).with_weights(0.3, 0.7),
                Key::with_tangents(2.0, 1.0, -1.0, 0.5).with_weights(0.6, 0.2),
                Key::with_tangents(4.0, 0.0, 2.0, 0.0).with_weights(0.4, 0.4),
            ]),
        ];
        for curve in curves {
            let wrapped = curve.clone().with_wrap(Wrap::PingPong, Wrap::Loop);
            for (subject, times) in [
                (&curve, [0.4f32, 1.7, 3.1, 3.9]),
                (&wrapped, [-0.6f32, -2.2, 5.3, 9.9]),
            ] {
                for t in times {
                    let h = 1.0e-3;
                    let numeric = (f64::from(subject.sample(t + h))
                        - f64::from(subject.sample(t - h)))
                        / f64::from(2.0 * h);
                    let analytic = f64::from(subject.sample_derivative(t));
                    assert!(
                        (analytic - numeric).abs() < 5e-3,
                        "at {t}: {analytic} {numeric}"
                    );
                }
            }
        }
        assert!(close(
            Curve::from_keys(vec![Key::constant(0.0, 1.0f32), Key::new(1.0, 5.0)])
                .sample_derivative(0.5),
            0.0
        ));
    }

    /// N1 (the tangent-overflow request): finite keys give finite
    /// tangents, finite samples and derivatives, and plain data the
    /// curve itself accepts back.
    #[test]
    fn finite_keys_give_finite_tangents_samples_and_a_round_trip() {
        let curves = [
            // A value change near the top of the range.
            Curve::from_keys(vec![Key::new(0.0, 3.0e38f32), Key::new(1.0, -3.0e38)]),
            Curve::from_keys(vec![
                Key::new(0.0, -2.0e38f32),
                Key::new(1.0, 0.0),
                Key::new(2.0, 2.0e38),
            ]),
            Curve::from_keys(vec![
                Key::clamped(0.0, -3.0e38f32),
                Key::clamped(1.0, 0.0),
                Key::clamped(2.0, 3.0e38),
            ]),
            Curve::from_keys(vec![Key::linear(0.0, 3.0e38f32), Key::linear(1.0, -3.0e38)]),
            // Ordinary values, key times very close together.
            Curve::from_keys(vec![Key::new(0.0, 0.0f32), Key::new(1.0e-30, 1.0e10)]),
            Curve::from_keys(vec![Key::new(0.0, 100.0f32), Key::new(1.0e-38, 0.0)]),
            Curve::from_keys(vec![Key::new(0.0, 5.0f32), Key::new(1.0e-45, 5.0)]),
            // Key times at the far ends of the range.
            Curve::from_keys(vec![Key::new(-3.0e38, 0.0f32), Key::new(3.0e38, 1.0)]),
            // Authored tangents as steep as `f32` allows, plain and
            // weighted.
            Curve::from_keys(vec![
                Key::with_tangents(0.0, 0.0f32, f32::MAX, f32::MAX),
                Key::with_tangents(100.0, 0.0, -f32::MAX, f32::MAX),
            ]),
            Curve::from_keys(vec![
                Key::with_tangents(0.0, 0.0f32, f32::MAX, f32::MAX).with_weights(0.9, 0.9),
                Key::with_tangents(100.0, 3.0e38, f32::MAX, f32::MAX).with_weights(0.9, 0.9),
            ]),
        ];
        for (index, curve) in curves.iter().enumerate() {
            for key in curve.keys() {
                assert!(
                    key.in_tangent.is_finite() && key.out_tangent.is_finite(),
                    "curve {index}: {key:?}"
                );
            }
            let (start, end) = (f64::from(curve.start_time()), f64::from(curve.end_time()));
            let mut cursor = CurveCursor::default();
            for step in 0..=64u8 {
                #[allow(
                    clippy::cast_possible_truncation,
                    reason = "a time inside the curve's own range"
                )]
                let t = (start + (end - start) * f64::from(step) / 64.0) as f32;
                let value = curve.sample(t);
                assert!(value.is_finite(), "curve {index} at {t}: {value}");
                assert_eq!(curve.sample_with(&mut cursor, t).to_bits(), value.to_bits());
                let rate = curve.sample_derivative(t);
                assert!(rate.is_finite(), "curve {index} rate at {t}: {rate}");
            }
            let mut table = [0.0f32; 9];
            curve.bake_into(&mut table);
            assert!(
                table.iter().all(|v| v.is_finite()),
                "curve {index}: {table:?}"
            );
            let back = Curve::<f32>::from_data(&curve.to_data());
            assert_eq!(back.as_ref(), Ok(curve), "curve {index}");
        }
        // The overflow is saturated, not replaced by something else:
        // the line between ±3e38 still passes through zero halfway.
        assert!(curves[3].sample(0.5).abs() < 1.0e32);
        assert!(curves[0].sample(0.25) > 0.0 && curves[0].sample(0.75) < 0.0);
        // Rotations keyed a hair apart turn the right way between them.
        let axis = Vec3::new(0.0, 1.0, 0.0);
        let turning = Curve::from_keys(vec![
            Key::new(0.0, Quat::IDENTITY),
            Key::new(1.0e-40, Quat::from_axis_angle(axis, 1.0)),
        ]);
        for key in turning.keys() {
            assert!(all_finite(key.in_tangent) && all_finite(key.out_tangent));
        }
        let half = turning.sample(0.5e-40);
        assert!(
            half.dot(Quat::from_axis_angle(axis, 0.5)).abs() > 0.99,
            "{half:?}"
        );
    }

    /// m15: the edges of the key range.
    #[test]
    fn the_edges_of_the_key_range_read_consistently() {
        // Keys sharing the first time: before them the first holds, at
        // and after them the later one.
        let step = Curve::from_keys(vec![
            Key::linear(0.0, 1.0f32),
            Key::linear(0.0, 2.0),
            Key::linear(1.0, 3.0),
        ]);
        assert!(close(step.sample(-1.0), 1.0) && close(step.sample(0.0), 2.0));
        let mut cursor = CurveCursor::default();
        assert!(close(step.sample_with(&mut cursor, -1.0), 1.0));
        // A loop has one value at its seam, whichever pass asks.
        let looped = Curve::linear(0.0, 5.0f32, 1.0, 7.0).with_wrap(Wrap::Loop, Wrap::Loop);
        assert!(close(looped.sample(1.0), 5.0) && close(looped.sample(2.0), 5.0));
        assert!(close(looped.sample(-1.0), 5.0) && close(looped.sample(0.999), 6.998));
        // Without looping the end is the last key.
        assert!(close(Curve::linear(0.0, 5.0f32, 1.0, 7.0).sample(1.0), 7.0));
    }

    #[test]
    fn hostile_numbers_never_panic_and_finite_curves_stay_finite() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            0.0,
            -1.0,
            1.0e30,
        ];
        let wraps = [Wrap::Clamp, Wrap::Loop, Wrap::PingPong];
        let shapes = [
            Curve::<f32>::new(),
            Curve::constant(2.0),
            Curve::smooth(&[(0.0, 0.0), (1.0, 2.0), (1.0, 5.0), (3.0, -1.0)]),
            Curve::from_keys(vec![
                Key::with_tangents(0.0, 0.0, 0.0, 3.0).with_weights(1.0, 1.0),
                Key::with_tangents(2.0, 1.0, -1.0, 0.5).with_weights(1.0, 1.0),
            ]),
        ];
        for time in bad {
            for shape in &shapes {
                for pre in wraps {
                    for post in wraps {
                        let curve = shape.clone().with_wrap(pre, post);
                        let mut cursor = CurveCursor::default();
                        let value = curve.sample(time);
                        assert!(value.is_finite(), "{time} {pre:?} {post:?}: {value}");
                        assert_eq!(
                            curve.sample_with(&mut cursor, time).to_bits(),
                            value.to_bits()
                        );
                        assert!(curve.sample_derivative(time).is_finite());
                    }
                }
            }
            // Not a number reads as the start of the curve.
            assert!(close(
                Curve::linear(1.0, 4.0f32, 2.0, 6.0).sample(f32::NAN),
                4.0
            ));
            for x in bad {
                let wild = Curve::from_keys(vec![
                    Key::new(x, time),
                    Key::clamped(time, x),
                    Key::with_tangents(1.0, 2.0, x, time).with_weights(x, time),
                    Key::linear(2.0, x),
                ])
                .with_wrap(Wrap::PingPong, Wrap::Loop);
                let mut cursor = CurveCursor::default();
                let _ = (
                    wild.sample(x),
                    wild.sample_with(&mut cursor, time),
                    wild.sample_derivative(x),
                );
                let _ = Curve::<f32>::from_data(&wild.to_data());
                let _ = Curve::<Vec3>::from_data(&[x, time, x, time, x]);
                let mut looped = wild.clone();
                looped.close_loop();
                looped.add_key(Key::new(time, x));
                let _ = looped.remove_key(usize::MAX);
                let mut table = [0.0f32; 5];
                looped.bake_into(&mut table);
                let turning = Curve::from_keys(vec![
                    Key::new(0.0, Quat::new(x, time, 0.0, 1.0)),
                    Key::new(1.0, Quat::IDENTITY),
                ]);
                let _ = (turning.sample(x), turning.sample_derivative(time));
            }
        }
        // A count is clamped, not trusted.
        assert_eq!(Curve::from_fn(usize::MAX, 0.0, 1.0, |x| x).len(), 65_536);
        assert_eq!(Curve::from_fn(0, 0.0, 1.0, |x| x).len(), 2);
    }

    #[test]
    fn cubic_segments_follow_their_tangents() {
        // Flat tangents at both ends make the Hermite a smoothstep.
        let curve = Curve::ease_in_out(0.0, 0.0f32, 2.0, 1.0);
        assert!(close(curve.sample(1.0), 0.5));
        assert!(close(curve.sample(0.5), 0.15625));
        // Authored slopes of one over a unit segment reproduce the line.
        let line = Curve::from_keys(vec![
            Key::with_tangents(0.0, 0.0f32, 1.0, 1.0),
            Key::with_tangents(1.0, 1.0, 1.0, 1.0),
        ]);
        assert!(close(line.sample(0.3), 0.3));
        // Weighted at one third is the same curve; other weights still
        // hit the keys and stay finite.
        let weighted = Curve::from_keys(vec![
            Key::with_tangents(0.0, 0.0f32, 0.0, 0.0).with_weights(0.3, 0.8),
            Key::with_tangents(1.0, 1.0, 0.0, 0.0).with_weights(0.8, 0.3),
        ]);
        assert!(close(weighted.sample(0.0), 0.0));
        assert!(close(weighted.sample(1.0), 1.0));
        assert!(close(weighted.sample(0.5), 0.5), "symmetric weights");
        assert!(weighted.sample(0.2) < Curve::ease_in_out(0.0, 0.0f32, 1.0, 1.0).sample(0.2));
    }

    #[test]
    fn clamped_tangents_never_overshoot_and_auto_ones_may() {
        let values = [0.0f32, 0.0, 1.0, 1.0, 0.2];
        let build = |make: fn(f32, f32) -> Key<f32>| {
            Curve::from_keys(
                (0u8..)
                    .zip(values.iter())
                    .map(|(i, v)| make(f32::from(i), *v))
                    .collect(),
            )
        };
        let clamped = build(Key::clamped);
        let auto = build(Key::new);
        let mut auto_overshoots = false;
        for step in 0..=400u16 {
            let t = f32::from(step) * 0.01;
            let value = clamped.sample(t);
            assert!((-1e-5..=1.0 + 1e-5).contains(&value), "{t}: {value}");
            auto_overshoots |= !(0.0..=1.0).contains(&auto.sample(t));
        }
        assert!(auto_overshoots, "Catmull-Rom should ring past a plateau");
    }

    #[test]
    fn wrap_modes_fold_time() {
        let curve = Curve::linear(1.0, 0.0f32, 3.0, 2.0).with_wrap(Wrap::PingPong, Wrap::Loop);
        assert!(close(curve.sample(3.5), 0.5), "loop after");
        assert!(close(curve.sample(7.5), 0.5), "loop twice");
        assert!(close(curve.sample(0.5), 0.5), "ping-pong before");
        assert!(close(curve.sample(-1.5), 1.5), "ping-pong second leg");
    }

    #[test]
    fn the_cursor_agrees_with_the_search_in_any_order() {
        let curve = Curve::from_keys(
            (0..12u8)
                .map(|i| Key::new(f32::from(i) * 0.5, f32::from(i * i % 7)))
                .collect(),
        );
        let mut cursor = CurveCursor::default();
        for time in [0.0, 0.1, 0.6, 0.7, 5.4, 5.5, 2.0, 0.0, 3.3, 5.49, 9.0, -1.0] {
            let direct = curve.sample(time);
            let cached = curve.sample_with(&mut cursor, time);
            assert!(close(direct, cached), "{time}: {direct} vs {cached}");
        }
    }

    #[test]
    fn rotations_interpolate_on_the_sphere_across_the_double_cover() {
        let axis = Vec3::new(0.0, 1.0, 0.0);
        let a = Quat::from_axis_angle(axis, 0.0);
        let b = Quat::from_axis_angle(axis, 1.0);
        let b_negated = Quat::new(-b.x, -b.y, -b.z, -b.w);
        for make in [Key::linear as fn(f32, Quat) -> Key<Quat>, Key::new] {
            let curve = Curve::from_keys(vec![make(0.0, a), make(1.0, b_negated)]);
            let half = curve.sample(0.5);
            let expected = Quat::from_axis_angle(axis, 0.5);
            let dot = half.dot(expected).abs();
            assert!(dot > 0.9999, "{half:?}");
        }
    }

    #[test]
    fn plain_data_round_trips_and_rejects_damage() {
        let curve = Curve::from_keys(vec![
            Key::new(0.0, Vec3::new(1.0, 2.0, 3.0)),
            Key::with_tangents(1.0, Vec3::new(4.0, 5.0, 6.0), Vec3::ZERO, Vec3::X)
                .with_weights(0.5, 0.25),
            Key::constant(2.5, Vec3::new(-1.0, 0.0, 1.0)),
        ])
        .with_wrap(Wrap::Loop, Wrap::PingPong);
        let data = curve.to_data();
        let back = Curve::<Vec3>::from_data(&data).unwrap();
        assert_eq!(back, curve);
        assert_eq!(
            Curve::<Vec3>::from_data(&data[..data.len() - 1]),
            Err(CurveError::Truncated)
        );
        let mut bad = data.clone();
        bad[4] = 9.0;
        assert_eq!(Curve::<Vec3>::from_data(&bad), Err(CurveError::BadEnum));
        bad = data;
        bad[3] = f32::NAN;
        assert_eq!(Curve::<Vec3>::from_data(&bad), Err(CurveError::NonFinite));
    }

    #[test]
    fn errors_describe_themselves_and_keys_can_change_interpolation() {
        let all = [
            CurveError::Truncated,
            CurveError::BadHeader,
            CurveError::BadKeyCount,
            CurveError::BadEnum,
            CurveError::NonFinite,
        ];
        let texts: Vec<String> = all.iter().map(ToString::to_string).collect();
        for (i, a) in texts.iter().enumerate() {
            assert_ne!(a, "");
            for b in &texts[i + 1..] {
                assert_ne!(a, b, "each error reads differently");
            }
        }
        let boxed: Box<dyn std::error::Error> = Box::new(CurveError::BadEnum);
        assert!(boxed.to_string().contains("enumeration"));
        let key = Key::new(0.0, 1.0f32).with_interp(Interp::Constant);
        assert_eq!(key.interp, Interp::Constant);
    }

    #[test]
    fn editing_keys_keeps_them_sorted_and_reports_what_changed() {
        let mut curve = Curve::<f32>::default();
        assert!(curve.is_empty());
        assert_eq!(curve.len(), 0);
        curve.add_key(Key::linear(0.0, 0.0));
        curve.add_key(Key::linear(2.0, 2.0));
        assert!(!curve.is_empty());
        assert!(curve.remove_key(5).is_none());
        // Moving the first key past the second re-sorts and says where it went.
        let at = curve.set_key(0, Key::linear(3.0, 9.0));
        assert_eq!(at, 1);
        assert_eq!(curve.keys()[0].time, 2.0);
        // Past the end appends.
        let at = curve.set_key(10, Key::linear(4.0, 1.0));
        assert_eq!(at, 2);
        let removed = curve.remove_key(0).unwrap();
        assert_eq!(removed.time, 2.0);
        assert_eq!(curve.len(), 2);
    }

    #[test]
    fn closing_a_loop_needs_three_keys_and_a_span() {
        let mut two = Curve::from_keys(vec![Key::new(0.0, 0.0f32), Key::new(1.0, 1.0)]);
        two.close_loop();
        assert_eq!(two.pre_wrap, Wrap::Loop);
        assert_eq!(two.post_wrap, Wrap::Loop);
        assert_eq!(
            two.keys()[0].tangent_mode,
            TangentMode::Auto,
            "too few keys to match"
        );
        let mut three = Curve::from_keys(vec![
            Key::new(0.0, 0.0f32),
            Key::new(1.0, 1.0),
            Key::new(2.0, 0.0),
        ]);
        three.close_loop();
        assert_eq!(three.keys()[0].out_tangent, three.keys()[2].in_tangent);
    }

    #[test]
    fn a_table_of_one_sample_is_the_start_value() {
        let curve = Curve::linear(1.0, 5.0f32, 3.0, 9.0);
        let mut one = [0.0f32];
        curve.bake_into(&mut one);
        assert!(close(one[0], 5.0));
        let mut three = [0.0f32; 3];
        curve.bake_into(&mut three);
        assert!(close(three[1], 7.0) && close(three[2], 9.0));
    }

    #[test]
    fn a_clamped_tangent_needs_neighbours_in_strict_time_order() {
        let a = Key::clamped(1.0, 0.0f32);
        let b = Key::clamped(1.0, 5.0f32);
        let c = Key::clamped(2.0, 9.0f32);
        assert_eq!(clamped_tangent(&a, &b, &c), 0.0);
        assert_eq!(clamped_tangent(&Key::clamped(0.0, 0.0f32), &a, &a), 0.0);
    }

    #[test]
    fn the_wide_paths_treat_a_constant_segment_as_a_hold() {
        // Public sampling never needs the wide path for a constant
        // segment, but the path is total: it holds the value (not a
        // number reads as zero) and has no slope.
        let to = Key::linear(1.0, 8.0f32);
        let held = Key::constant(0.0, 4.0f32);
        assert_eq!(Curve::evaluate_wide(&held, &to, 0.5), 4.0);
        let nan = Key::constant(0.0, f32::NAN);
        assert_eq!(Curve::evaluate_wide(&nan, &to, 0.5), 0.0);
        assert_eq!(Curve::slope_at_wide(&held, &to, 0.5), 0.0);
    }

    #[test]
    fn damaged_curve_data_is_named_for_what_is_wrong() {
        assert_eq!(
            Curve::<f32>::from_data(&[0.0, 0.0]),
            Err(CurveError::Truncated)
        );
        assert_eq!(TangentMode::from_code(9.0), None);
        assert_eq!(TangentMode::from_code(-1.0), None);
    }
}
