//! Colour gradients and min–max parameters: the authored shapes behind
//! "colour over lifetime" and "start speed between 2 and 5".

use renew_math::Color;

use crate::curve::{Curve, CurveError, code_index};
use crate::num::{exceeds, mix, saturate, unit};

/// How a gradient moves between its keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GradientMode {
    /// Interpolates linearly between neighbouring keys.
    #[default]
    Blend,
    /// Bands: each key's value holds from the previous key's time up
    /// to its own.
    Fixed,
    /// Interpolates colour in a perceptually uniform space (Oklab):
    /// lightness changes evenly and hues pass through clean
    /// intermediates instead of dark or muddy ones. Alpha blends
    /// linearly. Costs a few cube roots per sample; bake a table for
    /// hot loops.
    Perceptual,
}

/// Linear sRGB to Oklab (lightness, green–red, blue–yellow), by way of
/// the cube roots of the long, medium and short cone responses.
///
/// Worked in `f64`, so that colours anywhere in `f32`'s range convert
/// without overflowing on the way.
fn linear_to_oklab(rgb: [f32; 3]) -> [f32; 3] {
    let [red, green, blue] = rgb.map(f64::from);
    let long = (0.412_221_46 * red + 0.536_332_55 * green + 0.051_445_995 * blue).cbrt();
    let medium = (0.211_903_5 * red + 0.680_699_5 * green + 0.107_396_96 * blue).cbrt();
    let short = (0.088_302_46 * red + 0.281_718_85 * green + 0.629_978_7 * blue).cbrt();
    [
        0.210_454_26 * long + 0.793_617_8 * medium - 0.004_072_047 * short,
        1.977_998_5 * long - 2.428_592_2 * medium + 0.450_593_7 * short,
        0.025_904_037 * long + 0.782_771_77 * medium - 0.808_675_77 * short,
    ]
    .map(saturate)
}

/// Oklab back to linear sRGB, in `f64` and saturated to `f32`'s range:
/// the cubes of a very bright colour's coordinates can pass it.
fn oklab_to_linear(lab: [f32; 3]) -> [f32; 3] {
    let [lightness, green_red, blue_yellow] = lab.map(f64::from);
    let long = (lightness + 0.396_337_78 * green_red + 0.215_803_76 * blue_yellow).powi(3);
    let medium = (lightness - 0.105_561_346 * green_red - 0.063_854_17 * blue_yellow).powi(3);
    let short = (lightness - 0.089_484_18 * green_red - 1.291_485_5 * blue_yellow).powi(3);
    [
        4.076_741_7 * long - 3.307_711_6 * medium + 0.230_969_94 * short,
        -1.268_438 * long + 2.609_757_4 * medium - 0.341_319_38 * short,
        -0.004_196_086_3 * long - 0.703_418_6 * medium + 1.707_614_7 * short,
    ]
    .map(saturate)
}

/// A colour stop: linear RGB at a position in `[0, 1]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorKey {
    /// Position along the gradient, `[0, 1]`.
    pub time: f32,
    /// Linear RGB.
    pub rgb: [f32; 3],
}

impl ColorKey {
    /// A colour stop at `time` taking `color`'s RGB (alpha ignored).
    #[must_use]
    pub fn new(time: f32, color: Color) -> Self {
        Self {
            time,
            rgb: [color.r, color.g, color.b],
        }
    }
}

/// An opacity stop at a position in `[0, 1]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AlphaKey {
    /// Position along the gradient, `[0, 1]`.
    pub time: f32,
    /// Opacity, `[0, 1]`.
    pub alpha: f32,
}

impl AlphaKey {
    /// An opacity stop.
    #[must_use]
    pub fn new(time: f32, alpha: f32) -> Self {
        Self { time, alpha }
    }
}

/// A colour ramp with independent colour and opacity keys.
///
/// Sampling is a short linear scan with no allocation; for a
/// per-particle hot loop over a fixed gradient, bake a table once with
/// [`Gradient::bake_into`]. An empty key list reads as white /
/// opaque. Colours are linear, alpha is straight.
#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    colors: Vec<ColorKey>,
    alphas: Vec<AlphaKey>,
    /// How values move between keys.
    pub mode: GradientMode,
}

impl Default for Gradient {
    fn default() -> Self {
        Self::solid(Color::WHITE)
    }
}

/// Locates `t` among sorted key times: the indices of the keys on
/// either side and the blend between them. Total for any `t` and any
/// key times: a `t` that is not a number reads as the first key, and
/// the indices returned are always in range.
fn locate(count: usize, time_of: impl Fn(usize) -> f32, t: f32) -> Option<(usize, usize, f32)> {
    let last = count.checked_sub(1)?;
    // Written so that a NaN on either side takes the first branch.
    if last == 0 || !exceeds(t, time_of(0)) {
        return Some((0, 0, 0.0));
    }
    if t >= time_of(last) {
        return Some((last, last, 0.0));
    }
    let mut upper = 1;
    while upper < last && time_of(upper) < t {
        upper += 1;
    }
    let (from, to) = (time_of(upper - 1), time_of(upper));
    let span = to - from;
    let blend = if span > 0.0 {
        unit((t - from) / span)
    } else {
        1.0
    };
    Some((upper - 1, upper, blend))
}

impl Gradient {
    /// A gradient from explicit colour and opacity keys (each list is
    /// sorted by time; times are clamped to `[0, 1]`, and a time that
    /// is not a number becomes 0).
    #[must_use]
    pub fn new(colors: &[ColorKey], alphas: &[AlphaKey]) -> Self {
        let mut colors: Vec<ColorKey> = colors
            .iter()
            .map(|key| ColorKey {
                time: unit(key.time),
                rgb: key.rgb,
            })
            .collect();
        let mut alphas: Vec<AlphaKey> = alphas
            .iter()
            .map(|key| AlphaKey {
                time: unit(key.time),
                alpha: key.alpha,
            })
            .collect();
        colors.sort_by(|a, b| a.time.total_cmp(&b.time));
        alphas.sort_by(|a, b| a.time.total_cmp(&b.time));
        Self {
            colors,
            alphas,
            mode: GradientMode::Blend,
        }
    }

    /// One colour everywhere.
    #[must_use]
    pub fn solid(color: Color) -> Self {
        Self::new(&[ColorKey::new(0.0, color)], &[AlphaKey::new(0.0, color.a)])
    }

    /// A blend from `from` at 0 to `to` at 1, alpha included.
    #[must_use]
    pub fn two(from: Color, to: Color) -> Self {
        Self::from_colors(&[(0.0, from), (1.0, to)])
    }

    /// A gradient whose colour and opacity keys both come from
    /// `stops`: `(position, colour with alpha)`.
    #[must_use]
    pub fn from_colors(stops: &[(f32, Color)]) -> Self {
        let colors: Vec<ColorKey> = stops.iter().map(|(t, c)| ColorKey::new(*t, *c)).collect();
        let alphas: Vec<AlphaKey> = stops.iter().map(|(t, c)| AlphaKey::new(*t, c.a)).collect();
        Self::new(&colors, &alphas)
    }

    /// A gradient from `(position, [r, g, b, a])` stops — the bare
    /// array form of [`Gradient::from_colors`].
    #[must_use]
    pub fn from_rgba(stops: &[(f32, [f32; 4])]) -> Self {
        let colors: Vec<ColorKey> = stops
            .iter()
            .map(|(time, c)| ColorKey {
                time: *time,
                rgb: [c[0], c[1], c[2]],
            })
            .collect();
        let alphas: Vec<AlphaKey> = stops.iter().map(|(t, c)| AlphaKey::new(*t, c[3])).collect();
        Self::new(&colors, &alphas)
    }

    /// The same gradient with a different interpolation mode.
    #[must_use]
    pub fn with_mode(mut self, mode: GradientMode) -> Self {
        self.mode = mode;
        self
    }

    /// The colour keys, sorted by time.
    #[must_use]
    pub fn color_keys(&self) -> &[ColorKey] {
        &self.colors
    }

    /// The opacity keys, sorted by time.
    #[must_use]
    pub fn alpha_keys(&self) -> &[AlphaKey] {
        &self.alphas
    }

    /// Linear RGBA at `t` (clamped to `[0, 1]`; a `t` that is not a
    /// number reads as 0, which is what `age / lifetime` gives for an
    /// instance with no lifetime).
    #[must_use]
    pub fn sample_rgba(&self, t: f32) -> [f32; 4] {
        let t = unit(t);
        let fixed = self.mode == GradientMode::Fixed;
        let rgb = match locate(self.colors.len(), |i| self.colors[i].time, t) {
            None => [1.0; 3],
            Some((low, high, blend)) => {
                let (a, b) = (self.colors[low].rgb, self.colors[high].rgb);
                // Blended without overflow: stops near the ends of
                // `f32`'s range still give finite colours between them.
                let blend3 = |a: [f32; 3], b: [f32; 3]| {
                    [
                        mix(a[0], b[0], blend),
                        mix(a[1], b[1], blend),
                        mix(a[2], b[2], blend),
                    ]
                };
                if fixed || low == high {
                    b
                } else if self.mode == GradientMode::Perceptual {
                    oklab_to_linear(blend3(linear_to_oklab(a), linear_to_oklab(b)))
                } else {
                    blend3(a, b)
                }
            }
        };
        let alpha = match locate(self.alphas.len(), |i| self.alphas[i].time, t) {
            None => 1.0,
            Some((low, high, blend)) => {
                let (a, b) = (self.alphas[low].alpha, self.alphas[high].alpha);
                if fixed || low == high {
                    b
                } else {
                    mix(a, b, blend)
                }
            }
        };
        [rgb[0], rgb[1], rgb[2], alpha]
    }

    /// The colour at `t` (clamped to `[0, 1]`).
    #[must_use]
    pub fn sample(&self, t: f32) -> Color {
        Color::from_array(self.sample_rgba(t))
    }

    /// Fills `out` with evenly spaced samples from 0 to 1 inclusive — a
    /// lookup table, or the texels of a ramp texture.
    pub fn bake_into(&self, out: &mut [[f32; 4]]) {
        let count = out.len();
        for (index, slot) in out.iter_mut().enumerate() {
            #[allow(
                clippy::cast_precision_loss,
                reason = "table sizes are far below f32's exact-integer range"
            )]
            let t = if count > 1 {
                index as f32 / (count - 1) as f32
            } else {
                0.0
            };
            *slot = self.sample_rgba(t);
        }
    }

    /// The gradient as a flat list of numbers, for saving:
    /// `[mode, colour_key_count, alpha_key_count]`, then `[time, r, g,
    /// b]` per colour key, then `[time, alpha]` per opacity key.
    #[must_use]
    pub fn to_data(&self) -> Vec<f32> {
        let mut data = Vec::with_capacity(3 + 4 * self.colors.len() + 2 * self.alphas.len());
        data.push(match self.mode {
            GradientMode::Blend => 0.0,
            GradientMode::Fixed => 1.0,
            GradientMode::Perceptual => 2.0,
        });
        #[allow(
            clippy::cast_precision_loss,
            reason = "key counts are far below f32's exact-integer range"
        )]
        {
            data.push(self.colors.len() as f32);
            data.push(self.alphas.len() as f32);
        }
        for key in &self.colors {
            data.extend_from_slice(&[key.time, key.rgb[0], key.rgb[1], key.rgb[2]]);
        }
        for key in &self.alphas {
            data.extend_from_slice(&[key.time, key.alpha]);
        }
        data
    }

    /// Rebuilds a gradient from the front of `data`, returning it and
    /// how many numbers it used.
    fn read(data: &[f32]) -> Result<(Self, usize), CurveError> {
        let [mode, colors, alphas, rest @ ..] = data else {
            return Err(CurveError::Truncated);
        };
        let mode = match code_index(*mode) {
            Some(0) => GradientMode::Blend,
            Some(1) => GradientMode::Fixed,
            Some(2) => GradientMode::Perceptual,
            _ => return Err(CurveError::BadEnum),
        };
        let color_count = code_index(*colors).ok_or(CurveError::BadKeyCount)? as usize;
        let alpha_count = code_index(*alphas).ok_or(CurveError::BadKeyCount)? as usize;
        let color_len = color_count.checked_mul(4).ok_or(CurveError::BadKeyCount)?;
        let alpha_len = alpha_count.checked_mul(2).ok_or(CurveError::BadKeyCount)?;
        let body_len = color_len
            .checked_add(alpha_len)
            .ok_or(CurveError::BadKeyCount)?;
        let body = rest.get(..body_len).ok_or(CurveError::Truncated)?;
        if body.iter().any(|value| !value.is_finite()) {
            return Err(CurveError::NonFinite);
        }
        let (color_data, alpha_data) = body.split_at(color_len);
        let colors: Vec<ColorKey> = color_data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[time, r, g, b]| ColorKey {
                time,
                rgb: [r, g, b],
            })
            .collect();
        let alphas: Vec<AlphaKey> = alpha_data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[time, alpha]| AlphaKey::new(time, alpha))
            .collect();
        Ok((Self::new(&colors, &alphas).with_mode(mode), 3 + body_len))
    }

    /// Rebuilds a gradient from [`Gradient::to_data`]'s output.
    ///
    /// # Errors
    ///
    /// Reports data that is too short or too long for the key counts
    /// it announces, an unknown mode, or a non-finite number.
    pub fn from_data(data: &[f32]) -> Result<Self, CurveError> {
        let (gradient, used) = Self::read(data)?;
        if used == data.len() {
            Ok(gradient)
        } else {
            Err(CurveError::BadKeyCount)
        }
    }
}

/// A scalar parameter that may be fixed, random within a range, driven
/// by a curve, or random between two curves.
///
/// `t` is whatever the parameter varies over (normally age over
/// lifetime, `[0, 1]`); `random01` is a number in `[0, 1]` the caller
/// draws once per instance and keeps, which picks the point between
/// the bounds. This crate never draws random numbers itself.
#[derive(Clone, Debug, PartialEq)]
pub enum MinMaxCurve {
    /// Always this value.
    Constant(f32),
    /// Between these two values, by `random01`.
    Between(f32, f32),
    /// The curve at `t`, times `scale`.
    Curve {
        /// The shape.
        curve: Curve<f32>,
        /// Multiplier applied to the curve's value.
        scale: f32,
    },
    /// Between the two curves at `t`, by `random01`, times `scale`.
    BetweenCurves {
        /// Lower bound shape.
        min: Curve<f32>,
        /// Upper bound shape.
        max: Curve<f32>,
        /// Multiplier applied to the result.
        scale: f32,
    },
}

impl Default for MinMaxCurve {
    fn default() -> Self {
        Self::Constant(0.0)
    }
}

impl From<f32> for MinMaxCurve {
    fn from(value: f32) -> Self {
        Self::Constant(value)
    }
}

impl MinMaxCurve {
    /// The parameter's value at `t` for the instance whose random
    /// number is `random01` (limited to `[0, 1]`; not-a-number reads
    /// as 0). Finite bounds, curves and scale give a finite value: a
    /// result beyond `f32`'s range saturates at its largest number.
    #[must_use]
    pub fn evaluate(&self, t: f32, random01: f32) -> f32 {
        match self {
            Self::Constant(value) => *value,
            Self::Between(min, max) => mix(*min, *max, unit(random01)),
            Self::Curve { curve, scale } => scaled(curve.sample(t), *scale),
            Self::BetweenCurves { min, max, scale } => {
                scaled(mix(min.sample(t), max.sample(t), unit(random01)), *scale)
            }
        }
    }

    /// Whether the value depends on `t` (a curve is involved), so it
    /// must be re-evaluated as the instance ages.
    #[must_use]
    pub fn varies_over_time(&self) -> bool {
        matches!(self, Self::Curve { .. } | Self::BetweenCurves { .. })
    }

    /// The largest magnitude the parameter can take for constant
    /// forms, or the scaled largest key magnitude for curve forms — a
    /// cheap bound for sizing buffers and culling volumes.
    #[must_use]
    pub fn max_magnitude(&self) -> f32 {
        let peak = |curve: &Curve<f32>| {
            curve
                .keys()
                .iter()
                .fold(0.0f32, |acc, key| acc.max(key.value.abs()))
        };
        match self {
            Self::Constant(value) => value.abs(),
            Self::Between(min, max) => min.abs().max(max.abs()),
            Self::Curve { curve, scale } => peak(curve) * scale.abs(),
            Self::BetweenCurves { min, max, scale } => peak(min).max(peak(max)) * scale.abs(),
        }
    }

    /// The parameter as a flat list of numbers, for saving: a kind
    /// code, then the constants or `[scale, curve_length, curve…]` per
    /// curve.
    #[must_use]
    pub fn to_data(&self) -> Vec<f32> {
        fn push_curve(data: &mut Vec<f32>, curve: &Curve<f32>) {
            let curve_data = curve.to_data();
            #[allow(
                clippy::cast_precision_loss,
                reason = "curve blobs are far below f32's exact-integer range"
            )]
            data.push(curve_data.len() as f32);
            data.extend_from_slice(&curve_data);
        }
        match self {
            Self::Constant(value) => vec![0.0, *value],
            Self::Between(min, max) => vec![1.0, *min, *max],
            Self::Curve { curve, scale } => {
                let mut data = vec![2.0, *scale];
                push_curve(&mut data, curve);
                data
            }
            Self::BetweenCurves { min, max, scale } => {
                let mut data = vec![3.0, *scale];
                push_curve(&mut data, min);
                push_curve(&mut data, max);
                data
            }
        }
    }

    /// Rebuilds a parameter from [`MinMaxCurve::to_data`]'s output.
    ///
    /// # Errors
    ///
    /// Reports an unknown kind code, missing numbers, a non-finite
    /// constant, or a damaged embedded curve.
    pub fn from_data(data: &[f32]) -> Result<Self, CurveError> {
        fn take_curve(data: &[f32]) -> Result<(Curve<f32>, &[f32]), CurveError> {
            let (length, rest) = data.split_first().ok_or(CurveError::Truncated)?;
            let length = code_index(*length).ok_or(CurveError::BadKeyCount)? as usize;
            let blob = rest.get(..length).ok_or(CurveError::Truncated)?;
            Ok((Curve::from_data(blob)?, &rest[length..]))
        }
        let finite = |value: f32| {
            if value.is_finite() {
                Ok(value)
            } else {
                Err(CurveError::NonFinite)
            }
        };
        let (kind, rest) = data.split_first().ok_or(CurveError::Truncated)?;
        match (code_index(*kind), rest) {
            (Some(0), [value]) => Ok(Self::Constant(finite(*value)?)),
            (Some(1), [min, max]) => Ok(Self::Between(finite(*min)?, finite(*max)?)),
            (Some(2), [scale, rest @ ..]) => {
                let (curve, tail) = take_curve(rest)?;
                if !tail.is_empty() {
                    return Err(CurveError::BadKeyCount);
                }
                Ok(Self::Curve {
                    curve,
                    scale: finite(*scale)?,
                })
            }
            (Some(3), [scale, rest @ ..]) => {
                let (min, rest) = take_curve(rest)?;
                let (max, tail) = take_curve(rest)?;
                if !tail.is_empty() {
                    return Err(CurveError::BadKeyCount);
                }
                Ok(Self::BetweenCurves {
                    min,
                    max,
                    scale: finite(*scale)?,
                })
            }
            (Some(0..=3), _) => Err(CurveError::Truncated),
            _ => Err(CurveError::BadHeader),
        }
    }
}

/// `value × scale`, saturating rather than overflowing.
fn scaled(value: f32, scale: f32) -> f32 {
    let quick = value * scale;
    if quick.is_finite() {
        quick
    } else {
        saturate(f64::from(value) * f64::from(scale))
    }
}

/// Component-wise blend of two colours that cannot overflow.
fn mix_colors(a: Color, b: Color, t: f32) -> Color {
    Color::rgba(
        mix(a.r, b.r, t),
        mix(a.g, b.g, t),
        mix(a.b, b.b, t),
        mix(a.a, b.a, t),
    )
}

/// A colour parameter that may be fixed, random between two colours,
/// driven by a gradient, random between two gradients, or a random
/// pick along one gradient.
///
/// `t` and `random01` mean what they mean for [`MinMaxCurve`].
#[derive(Clone, Debug, PartialEq)]
pub enum MinMaxGradient {
    /// Always this colour.
    Color(Color),
    /// Between these two colours, by `random01`.
    Between(Color, Color),
    /// The gradient at `t`.
    Gradient(Gradient),
    /// Between the two gradients at `t`, by `random01`.
    BetweenGradients(Gradient, Gradient),
    /// The gradient at `random01`, ignoring `t`: each instance gets
    /// one colour from the ramp and keeps it.
    RandomOnGradient(Gradient),
}

impl Default for MinMaxGradient {
    fn default() -> Self {
        Self::Color(Color::WHITE)
    }
}

impl From<Color> for MinMaxGradient {
    fn from(color: Color) -> Self {
        Self::Color(color)
    }
}

impl MinMaxGradient {
    /// The colour at `t` for the instance whose random number is
    /// `random01`.
    #[must_use]
    pub fn evaluate(&self, t: f32, random01: f32) -> Color {
        match self {
            Self::Color(color) => *color,
            Self::Between(min, max) => mix_colors(*min, *max, unit(random01)),
            Self::Gradient(gradient) => gradient.sample(t),
            Self::BetweenGradients(min, max) => {
                mix_colors(min.sample(t), max.sample(t), unit(random01))
            }
            Self::RandomOnGradient(gradient) => gradient.sample(random01),
        }
    }

    /// Whether the colour depends on `t`.
    #[must_use]
    pub fn varies_over_time(&self) -> bool {
        matches!(self, Self::Gradient(_) | Self::BetweenGradients(..))
    }

    /// The parameter as a flat list of numbers, for saving: a kind
    /// code, then RGBA per colour or a [`Gradient::to_data`] blob per
    /// gradient.
    #[must_use]
    pub fn to_data(&self) -> Vec<f32> {
        match self {
            Self::Color(color) => {
                let mut data = vec![0.0];
                data.extend_from_slice(&color.to_array());
                data
            }
            Self::Between(min, max) => {
                let mut data = vec![1.0];
                data.extend_from_slice(&min.to_array());
                data.extend_from_slice(&max.to_array());
                data
            }
            Self::Gradient(gradient) => {
                let mut data = vec![2.0];
                data.extend(gradient.to_data());
                data
            }
            Self::BetweenGradients(min, max) => {
                let mut data = vec![3.0];
                data.extend(min.to_data());
                data.extend(max.to_data());
                data
            }
            Self::RandomOnGradient(gradient) => {
                let mut data = vec![4.0];
                data.extend(gradient.to_data());
                data
            }
        }
    }

    /// Rebuilds a parameter from [`MinMaxGradient::to_data`]'s output.
    ///
    /// # Errors
    ///
    /// Reports an unknown kind code, missing or surplus numbers, a
    /// non-finite colour, or a damaged embedded gradient.
    pub fn from_data(data: &[f32]) -> Result<Self, CurveError> {
        let color = |c: &[f32]| {
            if c.iter().all(|value| value.is_finite()) {
                Ok(Color::rgba(c[0], c[1], c[2], c[3]))
            } else {
                Err(CurveError::NonFinite)
            }
        };
        let (kind, rest) = data.split_first().ok_or(CurveError::Truncated)?;
        match code_index(*kind) {
            Some(0) if rest.len() == 4 => Ok(Self::Color(color(rest)?)),
            Some(1) if rest.len() == 8 => Ok(Self::Between(color(&rest[..4])?, color(&rest[4..])?)),
            Some(0 | 1) => Err(CurveError::Truncated),
            Some(2) => Ok(Self::Gradient(Gradient::from_data(rest)?)),
            Some(3) => {
                let (min, used) = Gradient::read(rest)?;
                Ok(Self::BetweenGradients(
                    min,
                    Gradient::from_data(&rest[used..])?,
                ))
            }
            Some(4) => Ok(Self::RandomOnGradient(Gradient::from_data(rest)?)),
            _ => Err(CurveError::BadHeader),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curve::Key;

    fn close(a: [f32; 4], b: [f32; 4]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
    }

    fn fire() -> Gradient {
        Gradient::new(
            &[
                ColorKey::new(0.0, Color::rgb(1.0, 1.0, 0.0)),
                ColorKey::new(0.5, Color::rgb(1.0, 0.0, 0.0)),
                ColorKey::new(1.0, Color::rgb(0.0, 0.0, 0.0)),
            ],
            &[AlphaKey::new(0.2, 1.0), AlphaKey::new(1.0, 0.0)],
        )
    }

    #[test]
    fn a_gradient_blends_colour_and_alpha_independently() {
        let gradient = fire();
        assert!(close(gradient.sample_rgba(0.0), [1.0, 1.0, 0.0, 1.0]));
        assert!(close(gradient.sample_rgba(0.25), [1.0, 0.5, 0.0, 0.9375]));
        assert!(close(gradient.sample_rgba(0.75), [0.5, 0.0, 0.0, 0.3125]));
        assert!(close(gradient.sample_rgba(1.0), [0.0, 0.0, 0.0, 0.0]));
        assert!(close(gradient.sample_rgba(7.0), [0.0, 0.0, 0.0, 0.0]));
        let mut table = [[0.0; 4]; 5];
        gradient.bake_into(&mut table);
        assert!(close(table[2], gradient.sample_rgba(0.5)));
        assert!(close(
            Gradient::default().sample_rgba(0.3),
            [1.0, 1.0, 1.0, 1.0]
        ));
    }

    /// B1: the default gradient has one stop, and `age / lifetime` is
    /// NaN for an instance with no lifetime at age zero.
    #[test]
    fn a_one_stop_gradient_survives_a_position_that_is_not_a_number() {
        let nothing = 0.0f32 / 0.0f32.max(0.0);
        assert!(nothing.is_nan());
        assert!(close(Gradient::default().sample_rgba(nothing), [1.0; 4]));
        let red = Gradient::solid(Color::RED);
        assert!(close(red.sample_rgba(nothing), [1.0, 0.0, 0.0, 1.0]));
        let pick = MinMaxGradient::RandomOnGradient(Gradient::default()).evaluate(0.5, nothing);
        assert!(close(pick.to_array(), [1.0; 4]));
        // One alpha key, several colour keys, and a key whose own time
        // is not a number.
        let mixed = Gradient::new(
            &[ColorKey::new(nothing, Color::BLUE)],
            &[AlphaKey::new(0.3, 0.5)],
        );
        assert!(close(mixed.sample_rgba(0.5), [0.0, 0.0, 1.0, 0.5]));
        assert!(close(fire().sample_rgba(nothing), fire().sample_rgba(0.0)));
    }

    #[test]
    fn hostile_numbers_never_panic_and_finite_gradients_stay_finite() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            -1.0,
            1.0e30,
            0.5,
        ];
        let finite = [
            Gradient::default(),
            Gradient::new(&[], &[]),
            fire(),
            fire().with_mode(GradientMode::Fixed),
            fire().with_mode(GradientMode::Perceptual),
        ];
        for t in bad {
            for gradient in &finite {
                assert!(gradient.sample_rgba(t).iter().all(|c| c.is_finite()), "{t}");
                let chosen =
                    MinMaxGradient::BetweenGradients(gradient.clone(), fire()).evaluate(t, t);
                assert!(chosen.to_array().iter().all(|c| c.is_finite()), "{t}");
            }
            for x in bad {
                let wild =
                    Gradient::from_rgba(&[(x, [x, t, 0.0, 1.0]), (t, [0.0; 4]), (0.5, [1.0; 4])]);
                let _ = (wild.sample(x), wild.sample(t));
                let _ = Gradient::from_data(&wild.to_data());
                let _ = Gradient::from_data(&[x, t, x]);
                let _ = MinMaxCurve::from_data(&[x, t]);
                let _ = MinMaxGradient::from_data(&[x, t, x, t, x]);
                let range = MinMaxCurve::Between(1.0, 3.0).evaluate(x, t);
                assert!((1.0..=3.0).contains(&range), "{range}");
            }
        }
    }

    /// N1 (gradient half): stops near the ends of `f32`'s range blend
    /// to finite colours, and min–max values saturate instead of
    /// overflowing.
    #[test]
    fn stops_near_the_limits_of_the_number_range_blend_to_finite_colours() {
        let extremes = [
            (-2.0e38f32, 2.0e38f32),
            (-f32::MAX, f32::MAX),
            (f32::MAX, f32::MAX),
        ];
        for (low, high) in extremes {
            let stops = [(0.0, [low, high, low, low]), (1.0, [high, low, high, high])];
            for mode in [GradientMode::Blend, GradientMode::Perceptual] {
                let gradient = Gradient::from_rgba(&stops).with_mode(mode);
                for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
                    let rgba = gradient.sample_rgba(t);
                    assert!(rgba.iter().all(|c| c.is_finite()), "{mode:?} {t}: {rgba:?}");
                }
                let pick =
                    MinMaxGradient::BetweenGradients(gradient.clone(), fire()).evaluate(0.5, 0.5);
                assert!(pick.to_array().iter().all(|c| c.is_finite()));
            }
            let colours = MinMaxGradient::Between(
                Color::rgba(low, low, high, high),
                Color::rgba(high, high, low, low),
            );
            assert!(
                colours
                    .evaluate(0.0, 0.5)
                    .to_array()
                    .iter()
                    .all(|c| c.is_finite())
            );
            for value in [
                MinMaxCurve::Between(low, high),
                MinMaxCurve::Curve {
                    curve: Curve::linear(0.0, low, 1.0, high),
                    scale: 10.0,
                },
                MinMaxCurve::BetweenCurves {
                    min: Curve::constant(low),
                    max: Curve::constant(high),
                    scale: -10.0,
                },
            ] {
                for t in [0.0, 0.3, 1.0] {
                    assert!(value.evaluate(t, t).is_finite(), "{value:?} {t}");
                }
            }
        }
        assert_eq!(
            MinMaxCurve::Curve {
                curve: Curve::constant(3.0e38),
                scale: 10.0
            }
            .evaluate(0.5, 0.5),
            f32::MAX
        );
    }

    #[test]
    fn fixed_mode_holds_each_key_up_to_its_time() {
        let gradient = fire().with_mode(GradientMode::Fixed);
        assert!(close(gradient.sample_rgba(0.25), [1.0, 0.0, 0.0, 0.0]));
        assert!(close(gradient.sample_rgba(0.1), [1.0, 0.0, 0.0, 1.0]));
        assert!(close(gradient.sample_rgba(0.75), [0.0, 0.0, 0.0, 0.0]));
    }

    #[test]
    fn perceptual_mode_keeps_the_keys_and_blends_through_brighter_middles() {
        for rgb in [
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.2, 0.5, 0.9],
            [1.0, 1.0, 1.0],
        ] {
            let back = oklab_to_linear(linear_to_oklab(rgb));
            assert!(
                rgb.iter().zip(back).all(|(a, b)| (a - b).abs() < 2e-4),
                "{back:?}"
            );
        }
        // White is lightness one with no chroma.
        let white = linear_to_oklab([1.0, 1.0, 1.0]);
        assert!((white[0] - 1.0).abs() < 1e-3 && white[1].abs() < 1e-3 && white[2].abs() < 1e-3);
        let plain = Gradient::two(Color::BLUE, Color::rgb(1.0, 1.0, 0.0));
        let perceptual = plain.clone().with_mode(GradientMode::Perceptual);
        assert!(close(perceptual.sample_rgba(0.0), plain.sample_rgba(0.0)));
        assert!(close(perceptual.sample_rgba(1.0), plain.sample_rgba(1.0)));
        // Blue to yellow through linear RGB passes a flat grey; in
        // Oklab the midpoint is not grey and is perceptually lighter
        // than the dark end by an even step.
        let middle = perceptual.sample_rgba(0.5);
        let lightness = |rgba: [f32; 4]| linear_to_oklab([rgba[0], rgba[1], rgba[2]])[0];
        let (low, high) = (
            lightness(plain.sample_rgba(0.0)),
            lightness(plain.sample_rgba(1.0)),
        );
        assert!((lightness(middle) - f32::midpoint(low, high)).abs() < 1e-3);
        assert_eq!(
            Gradient::from_data(&perceptual.to_data()).unwrap(),
            perceptual
        );
    }

    #[test]
    fn min_max_values_pick_between_their_bounds() {
        assert!((MinMaxCurve::Constant(3.0).evaluate(0.4, 0.9) - 3.0).abs() < 1e-6);
        assert!((MinMaxCurve::Between(2.0, 6.0).evaluate(0.4, 0.25) - 3.0).abs() < 1e-6);
        let rise = Curve::linear(0.0, 0.0f32, 1.0, 1.0);
        let fall = Curve::from_keys(vec![Key::linear(0.0, 4.0f32), Key::linear(1.0, 2.0)]);
        let single = MinMaxCurve::Curve {
            curve: rise.clone(),
            scale: 10.0,
        };
        assert!((single.evaluate(0.3, 0.0) - 3.0).abs() < 1e-5);
        let between = MinMaxCurve::BetweenCurves {
            min: rise,
            max: fall,
            scale: 2.0,
        };
        // At t = 0.5: bounds 0.5 and 3.0; halfway is 1.75; doubled.
        assert!((between.evaluate(0.5, 0.5) - 3.5).abs() < 1e-5);
        assert!((between.max_magnitude() - 8.0).abs() < 1e-6);
        let colour = MinMaxGradient::Between(Color::BLACK, Color::WHITE).evaluate(0.0, 0.25);
        assert!(close(colour.to_array(), [0.25, 0.25, 0.25, 1.0]));
        let pick = MinMaxGradient::RandomOnGradient(fire()).evaluate(0.9, 0.5);
        assert!(close(pick.to_array(), fire().sample_rgba(0.5)));
    }

    #[test]
    fn plain_data_round_trips() {
        let gradient = fire().with_mode(GradientMode::Fixed);
        assert_eq!(Gradient::from_data(&gradient.to_data()).unwrap(), gradient);
        assert_eq!(
            Gradient::from_data(&gradient.to_data()[..6]),
            Err(CurveError::Truncated)
        );
        let values = [
            MinMaxCurve::Constant(1.5),
            MinMaxCurve::Between(-1.0, 4.0),
            MinMaxCurve::Curve {
                curve: Curve::ease_in_out(0.0, 0.0, 1.0, 1.0),
                scale: 3.0,
            },
            MinMaxCurve::BetweenCurves {
                min: Curve::constant(1.0),
                max: Curve::linear(0.0, 2.0, 1.0, 5.0),
                scale: 0.5,
            },
        ];
        for value in values {
            assert_eq!(MinMaxCurve::from_data(&value.to_data()).unwrap(), value);
        }
        let colours = [
            MinMaxGradient::Color(Color::RED),
            MinMaxGradient::Between(Color::RED, Color::BLUE),
            MinMaxGradient::Gradient(fire()),
            MinMaxGradient::BetweenGradients(fire(), gradient.clone()),
            MinMaxGradient::RandomOnGradient(gradient),
        ];
        for colour in colours {
            assert_eq!(
                MinMaxGradient::from_data(&colour.to_data()).unwrap(),
                colour
            );
        }
        assert_eq!(
            MinMaxCurve::from_data(&[9.0, 1.0]),
            Err(CurveError::BadHeader)
        );
    }

    #[test]
    fn key_lists_are_exposed_sorted_and_a_one_sample_table_is_the_start() {
        let gradient = Gradient::new(
            &[
                ColorKey::new(1.0, Color::WHITE),
                ColorKey::new(0.0, Color::rgb(1.0, 0.0, 0.0)),
            ],
            &[AlphaKey::new(0.5, 0.5), AlphaKey::new(0.0, 1.0)],
        );
        let times: Vec<f32> = gradient.color_keys().iter().map(|k| k.time).collect();
        assert_eq!(times, [0.0, 1.0]);
        let times: Vec<f32> = gradient.alpha_keys().iter().map(|k| k.time).collect();
        assert_eq!(times, [0.0, 0.5]);
        let mut one = [[9.0; 4]];
        gradient.bake_into(&mut one);
        assert!(close(one[0], gradient.sample_rgba(0.0)));
    }

    #[test]
    fn a_gradient_needs_its_three_header_numbers() {
        assert_eq!(Gradient::from_data(&[0.0, 0.0]), Err(CurveError::Truncated));
        assert_eq!(Gradient::from_data(&[]), Err(CurveError::Truncated));
    }

    #[test]
    fn scalar_parameters_default_to_zero_and_report_their_extent() {
        assert_eq!(MinMaxCurve::default(), MinMaxCurve::Constant(0.0));
        assert_eq!(MinMaxCurve::from(2.5), MinMaxCurve::Constant(2.5));
        let ramp = Curve::from_keys(vec![Key::linear(0.0, -4.0f32), Key::linear(1.0, 1.0)]);
        let flat = Curve::constant(3.0f32);
        let single = MinMaxCurve::Curve {
            curve: ramp.clone(),
            scale: -2.0,
        };
        let pair = MinMaxCurve::BetweenCurves {
            min: ramp,
            max: flat,
            scale: 2.0,
        };
        assert!(single.varies_over_time());
        assert!(pair.varies_over_time());
        assert!(!MinMaxCurve::Constant(1.0).varies_over_time());
        assert!(!MinMaxCurve::Between(0.0, 1.0).varies_over_time());
        assert_eq!(MinMaxCurve::Constant(-3.0).max_magnitude(), 3.0);
        assert_eq!(MinMaxCurve::Between(-5.0, 2.0).max_magnitude(), 5.0);
        assert_eq!(single.max_magnitude(), 8.0);
        assert_eq!(pair.max_magnitude(), 8.0);
    }

    #[test]
    fn two_curve_parameters_reject_data_left_over() {
        let pair = MinMaxCurve::BetweenCurves {
            min: Curve::constant(1.0f32),
            max: Curve::constant(2.0f32),
            scale: 1.0,
        };
        let mut data = pair.to_data();
        assert_eq!(MinMaxCurve::from_data(&data), Ok(pair));
        data.push(0.0);
        assert_eq!(MinMaxCurve::from_data(&data), Err(CurveError::BadKeyCount));
    }

    #[test]
    fn colour_parameters_default_to_white_and_know_when_they_vary() {
        assert_eq!(
            MinMaxGradient::default(),
            MinMaxGradient::Color(Color::WHITE)
        );
        assert_eq!(
            MinMaxGradient::from(Color::BLACK),
            MinMaxGradient::Color(Color::BLACK)
        );
        let ramp = Gradient::two(Color::BLACK, Color::WHITE);
        assert!(MinMaxGradient::Gradient(ramp.clone()).varies_over_time());
        assert!(MinMaxGradient::BetweenGradients(ramp.clone(), ramp.clone()).varies_over_time());
        assert!(!MinMaxGradient::RandomOnGradient(ramp).varies_over_time());
        assert!(!MinMaxGradient::Color(Color::WHITE).varies_over_time());
    }

    #[test]
    fn damaged_parameter_data_is_named_for_what_is_wrong() {
        let mut data = fire().to_data();
        data.push(0.0);
        assert_eq!(Gradient::from_data(&data), Err(CurveError::BadKeyCount));
        let single = MinMaxCurve::Curve {
            curve: Curve::constant(1.0f32),
            scale: 1.0,
        };
        let mut data = single.to_data();
        data.push(0.0);
        assert_eq!(MinMaxCurve::from_data(&data), Err(CurveError::BadKeyCount));
        assert_eq!(MinMaxCurve::from_data(&[0.0]), Err(CurveError::Truncated));
        assert_eq!(
            MinMaxCurve::from_data(&[1.0, 2.0]),
            Err(CurveError::Truncated)
        );
        assert_eq!(MinMaxCurve::from_data(&[9.0]), Err(CurveError::BadHeader));
        assert_eq!(
            MinMaxGradient::from_data(&[0.0, 1.0]),
            Err(CurveError::Truncated)
        );
        assert_eq!(
            MinMaxGradient::from_data(&[1.0, 1.0, 1.0]),
            Err(CurveError::Truncated)
        );
    }

    #[test]
    fn colour_parameters_pick_by_the_instance_number() {
        let red = Color::rgb(1.0, 0.0, 0.0);
        let blue = Color::rgb(0.0, 0.0, 1.0);
        let fixed = MinMaxGradient::Color(red);
        assert_eq!(fixed.evaluate(0.7, 0.2), red);
        let pair = MinMaxGradient::Between(red, blue);
        assert_eq!(pair.evaluate(0.0, 0.0), red);
        assert_eq!(pair.evaluate(0.0, 1.0), blue);
        let mid = pair.evaluate(0.0, 0.5);
        assert!((mid.r - 0.5).abs() < 1e-5 && (mid.b - 0.5).abs() < 1e-5);
    }

    #[test]
    fn gradient_parameters_sample_at_the_age_or_the_instance_number() {
        let ramp = Gradient::two(Color::BLACK, Color::WHITE);
        let flip = Gradient::two(Color::WHITE, Color::BLACK);
        let at_age = MinMaxGradient::Gradient(ramp.clone());
        assert!((at_age.evaluate(0.25, 0.9).r - 0.25).abs() < 1e-5);
        let by_instance = MinMaxGradient::RandomOnGradient(ramp.clone());
        assert!((by_instance.evaluate(0.9, 0.25).r - 0.25).abs() < 1e-5);
        let between = MinMaxGradient::BetweenGradients(ramp, flip);
        assert!((between.evaluate(0.25, 0.0).r - 0.25).abs() < 1e-5);
        assert!((between.evaluate(0.25, 1.0).r - 0.75).abs() < 1e-5);
    }
}
