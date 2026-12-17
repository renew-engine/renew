//! Resampling: separable filters that widen when shrinking, applied in
//! linear light with alpha-weighted colour.

use super::convert::Floats;
use crate::image::try_filled;
use crate::{Error, Image};

/// The reconstruction filter of a resize.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Filter {
    /// Area average: each source pixel counts by how much of it the target
    /// pixel covers, so every ratio is exact (not only halving); blocky
    /// when enlarging.
    Box,
    /// Linear interpolation (a triangle filter two pixels wide).
    Bilinear,
    /// Catmull–Rom cubic: sharper than bilinear with mild overshoot.
    Bicubic,
    /// Lanczos with three lobes: the sharpest, with visible ringing on
    /// hard edges.
    Lanczos3,
}

impl Filter {
    /// Half the filter's width in source pixels at scale one.
    const fn support(self) -> f32 {
        match self {
            Self::Box => 0.5,
            Self::Bilinear => 1.0,
            Self::Bicubic => 2.0,
            Self::Lanczos3 => 3.0,
        }
    }

    fn weight(self, x: f32) -> f32 {
        let x = x.abs();
        match self {
            Self::Box => {
                if x <= 0.5 {
                    1.0
                } else {
                    0.0
                }
            }
            Self::Bilinear => (1.0 - x).max(0.0),
            Self::Bicubic => {
                if x < 1.0 {
                    (1.5 * x - 2.5) * x * x + 1.0
                } else if x < 2.0 {
                    ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0
                } else {
                    0.0
                }
            }
            Self::Lanczos3 => {
                if x < 1.0e-6 {
                    1.0
                } else if x < 3.0 {
                    let a = std::f32::consts::PI * x;
                    3.0 * a.sin() * (a / 3.0).sin() / (a * a)
                } else {
                    0.0
                }
            }
        }
    }
}

/// What lies past the edge of an image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Edge {
    /// The edge pixel repeats.
    Clamp,
    /// The image tiles.
    Wrap,
}

/// How to resize.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResizeOptions {
    /// The reconstruction filter.
    pub filter: Filter,
    /// What the filter reads past the edges.
    pub edge: Edge,
    /// Filter in linear light: sRGB-flagged colour is decoded first and
    /// re-encoded after. Turn off only to match a tool that does not.
    pub linear_light: bool,
    /// Weight colour by alpha while filtering, so transparent pixels do not
    /// bleed their colour into opaque neighbours. Where everything the
    /// filter reads is fully transparent, the colour is the unweighted
    /// average instead, so colour kept under zero alpha survives. Where a
    /// bicubic or Lanczos filter's negative lobes cancel most of the alpha
    /// (between opaque and clear pixels), the colour's excursion outside
    /// the colours it read is scaled down to the most the same filter
    /// could overshoot in an opaque picture.
    /// Applies to four-channel formats; turn off when the fourth channel is
    /// data, not opacity.
    pub alpha_weighted: bool,
}

impl Default for ResizeOptions {
    /// Bicubic, clamped, linear light, alpha-weighted.
    fn default() -> Self {
        Self {
            filter: Filter::Bicubic,
            edge: Edge::Clamp,
            linear_light: true,
            alpha_weighted: true,
        }
    }
}

/// For each output position: the source indices it reads and their
/// weights, summing to one.
struct Taps {
    /// `(first tap, tap count)` per output position.
    spans: Vec<(usize, usize)>,
    indices: Vec<u32>,
    weights: Vec<f32>,
    /// The sum of the absolute weights per output position: one where no
    /// weight is negative.
    gains: Vec<f32>,
}

impl Taps {
    fn new(source: usize, target: usize, filter: Filter, edge: Edge) -> Self {
        let scale = source as f32 / target as f32;
        // Shrinking stretches the filter so every source pixel is counted.
        let stretch = scale.max(1.0);
        let reach = filter.support() * stretch;
        let last = source as i64 - 1;
        let mut taps = Self {
            spans: Vec::with_capacity(target),
            indices: Vec::new(),
            weights: Vec::new(),
            gains: Vec::with_capacity(target),
        };
        for position in 0..target {
            let centre = (position as f32 + 0.5) * scale - 0.5;
            // The box filter is an area average: the target pixel covers
            // `scale` source pixels, and each counts by how much of it is
            // covered, so odd ratios are as exact as halving.
            let (low, high) = (centre - 0.5 * scale, centre + 0.5 * scale);
            let (first, end) = if filter == Filter::Box {
                ((low - 0.5).floor() as i64, (high + 0.5).ceil() as i64)
            } else {
                (
                    (centre - reach).ceil() as i64,
                    (centre + reach).floor() as i64,
                )
            };
            let start = taps.indices.len();
            let mut total = 0.0f32;
            for tap in first..=end {
                let weight = if filter == Filter::Box {
                    let at = tap as f32;
                    (high.min(at + 0.5) - low.max(at - 0.5)).max(0.0)
                } else {
                    filter.weight((tap as f32 - centre) / stretch)
                };
                if weight == 0.0 {
                    continue;
                }
                let index = match edge {
                    Edge::Clamp => tap.clamp(0, last),
                    Edge::Wrap => tap.rem_euclid(source as i64),
                };
                taps.indices.push(index as u32);
                taps.weights.push(weight);
                total += weight;
            }
            if total.abs() < 1.0e-6 {
                // Nothing in reach: fall back to the nearest pixel.
                taps.indices.truncate(start);
                taps.weights.truncate(start);
                taps.indices
                    .push((centre.round() as i64).clamp(0, last) as u32);
                taps.weights.push(1.0);
            } else {
                for weight in &mut taps.weights[start..] {
                    *weight /= total;
                }
            }
            taps.gains.push(
                taps.weights[start..]
                    .iter()
                    .map(|weight| weight.abs())
                    .sum(),
            );
            taps.spans.push((start, taps.indices.len() - start));
        }
        taps
    }

    /// The source indices and weights of output position `at`.
    fn of(&self, at: usize) -> impl Iterator<Item = (usize, f32)> + '_ {
        let (start, count) = self.spans.get(at).copied().unwrap_or((0, 0));
        self.indices[start..start + count]
            .iter()
            .zip(&self.weights[start..start + count])
            .map(|(index, weight)| (*index as usize, *weight))
    }

    /// The average number of taps per output position.
    fn mean_count(&self) -> f64 {
        self.indices.len() as f64 / self.spans.len().max(1) as f64
    }
}

/// Below this, a filtered alpha counts as fully transparent.
const CLEAR: f32 = 1.0e-6;

/// Resample a float buffer to `width` × `height`.
///
/// With `weighted`, colour is weighted by alpha while filtering (each tap
/// is multiplied by its alpha as it is read, so `source` is untouched) and
/// divided by the filtered alpha after, so transparent pixels do not bleed
/// their colour into opaque ones. Two cases get their colour from the
/// source pixels the filter reads instead, computed only for those output
/// pixels:
///
/// - where everything the filter reads is fully transparent, the weighted
///   colour is zero over zero; the unweighted average is used, so colour
///   kept under zero alpha survives;
/// - where the filter's negative lobes cancel much of the alpha (a small
///   but positive result between opaque and clear pixels), dividing would
///   push the colour far outside its inputs; the part outside the range of
///   the colours read is scaled down to the most the same taps could
///   overshoot in an opaque picture.
///
/// # Errors
///
/// [`Error::TooLarge`] when the buffers cannot be allocated.
pub(crate) fn resample(
    source: &Floats,
    width: usize,
    height: usize,
    filter: Filter,
    edge: Edge,
    weighted: bool,
) -> Result<Floats, Error> {
    let across = Taps::new(source.width, width, filter, edge);
    let down = Taps::new(source.height, height, filter, edge);
    // Only filters with negative lobes can cancel alpha, and only where
    // alpha varies.
    let signed = weighted
        && matches!(filter, Filter::Bicubic | Filter::Lanczos3)
        && source.data.get(3).is_some_and(|first| {
            source
                .data
                .chunks_exact(4)
                .any(|pixel| pixel[3].to_bits() != first.to_bits())
        });
    let (wide, tall) = (width as u32, height as u32);
    // Across first, into a buffer of the source's height, with the sum of
    // |weight| x alpha beside it when it is wanted.
    let mut middle = Floats::new(width, source.height)?;
    let mut middle_gain = if signed {
        try_filled(width * source.height, 0.0f32, wide, tall)?
    } else {
        Vec::new()
    };
    for (row, (input, output)) in source
        .data
        .chunks_exact(source.width * 4)
        .zip(middle.data.chunks_exact_mut(width * 4))
        .enumerate()
    {
        for (x, pixel) in output.chunks_exact_mut(4).enumerate() {
            let mut sum = [0.0f32; 4];
            if weighted {
                let mut gain = 0.0f32;
                for (index, weight) in across.of(x) {
                    let from = &input[index * 4..][..4];
                    let alpha = from[3];
                    sum[0] += from[0] * alpha * weight;
                    sum[1] += from[1] * alpha * weight;
                    sum[2] += from[2] * alpha * weight;
                    sum[3] += alpha * weight;
                    gain += alpha * weight.abs();
                }
                if signed {
                    middle_gain[row * width + x] = gain;
                }
            } else {
                for (index, weight) in across.of(x) {
                    let from = &input[index * 4..][..4];
                    for (total, value) in sum.iter_mut().zip(from) {
                        *total += value * weight;
                    }
                }
            }
            pixel.copy_from_slice(&sum);
        }
    }
    // Then down.
    let mut out = Floats::new(width, height)?;
    let mut gain = if signed {
        try_filled(width * height, 0.0f32, wide, tall)?
    } else {
        Vec::new()
    };
    let stride = width * 4;
    for (y, output) in out.data.chunks_exact_mut(stride).enumerate() {
        for (index, weight) in down.of(y) {
            let input = &middle.data[index * stride..][..stride];
            for (total, value) in output.iter_mut().zip(input) {
                *total += value * weight;
            }
            if signed {
                let input = &middle_gain[index * width..][..width];
                for (total, value) in gain[y * width..][..width].iter_mut().zip(input) {
                    *total += value * weight.abs();
                }
            }
        }
    }
    drop(middle);
    drop(middle_gain);
    if weighted {
        unweight(&mut out, source, &across, &down, &gain, (filter, edge))?;
    }
    Ok(out)
}

/// Divide weighted colour by alpha, with the two fallbacks [`resample`]
/// describes. `gain` is the filtered |weight| x alpha, empty when the
/// filter has no negative lobes.
fn unweight(
    out: &mut Floats,
    source: &Floats,
    across: &Taps,
    down: &Taps,
    gain: &[f32],
    (filter, edge): (Filter, Edge),
) -> Result<(), Error> {
    let width = out.width;
    // Fully transparent results take the unweighted average from the
    // source pixels the filter reads. Where most of the picture is clear
    // that costs more than one more pass with plain weights, so then the
    // pass is made instead.
    let clear = out
        .data
        .chunks_exact(4)
        .filter(|pixel| pixel[3] <= CLEAR)
        .count();
    let direct = clear as f64 * across.mean_count() * down.mean_count();
    let separable = (width * source.height) as f64 * across.mean_count()
        + (width * out.height) as f64 * down.mean_count();
    let plain = if clear > 0 && direct > separable {
        Some(resample(source, width, out.height, filter, edge, false)?)
    } else {
        None
    };
    for (index, pixel) in out.data.chunks_exact_mut(4).enumerate() {
        let (x, y) = (index % width, index / width);
        let alpha = pixel[3];
        if alpha <= CLEAR {
            let colour = match &plain {
                Some(plain) => {
                    let mut colour = [0.0f32; 3];
                    colour.copy_from_slice(&plain.data[index * 4..index * 4 + 3]);
                    colour
                }
                None => window_mean(source, across, down, x, y),
            };
            pixel[..3].copy_from_slice(&colour);
            continue;
        }
        for value in &mut pixel[..3] {
            *value /= alpha;
        }
        let Some(&cancelled) = gain.get(index) else {
            continue;
        };
        // The weights sum to one, so their negative part is (gain - 1) / 2,
        // and an opaque picture overshoots the colours it reads by at most
        // that much of their range. Divided by alpha, the effective weights
        // have a negative part of (cancelled / alpha - 1) / 2: where that is
        // larger, the excursion outside the range is scaled back to the
        // opaque bound.
        let gain = across.gains[x] * down.gains[y];
        if cancelled > gain * alpha * (1.0 + 1.0e-4) {
            let (low, high) = window_range(source, across, down, x, y);
            let keep = (gain - 1.0) * alpha / (cancelled - alpha);
            for ((value, low), high) in pixel[..3].iter_mut().zip(low).zip(high) {
                let inside = value.max(low).min(high);
                *value = inside + (*value - inside) * keep;
            }
        }
    }
    Ok(())
}

/// The unweighted filtered colour at output `(x, y)`, from the source.
fn window_mean(source: &Floats, across: &Taps, down: &Taps, x: usize, y: usize) -> [f32; 3] {
    let mut colour = [0.0f32; 3];
    for (row, vertical) in down.of(y) {
        let line = &source.data[row * source.width * 4..][..source.width * 4];
        for (column, horizontal) in across.of(x) {
            let weight = vertical * horizontal;
            for (total, value) in colour.iter_mut().zip(&line[column * 4..column * 4 + 3]) {
                *total += value * weight;
            }
        }
    }
    colour
}

/// The range of the colours that count toward output `(x, y)` when
/// weighted by alpha: every tap with a weight and some opacity.
fn window_range(
    source: &Floats,
    across: &Taps,
    down: &Taps,
    x: usize,
    y: usize,
) -> ([f32; 3], [f32; 3]) {
    let (mut low, mut high) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for (row, _) in down.of(y) {
        let line = &source.data[row * source.width * 4..][..source.width * 4];
        for (column, _) in across.of(x) {
            let pixel = &line[column * 4..column * 4 + 4];
            if pixel[3] > 0.0 {
                for channel in 0..3 {
                    low[channel] = low[channel].min(pixel[channel]);
                    high[channel] = high[channel].max(pixel[channel]);
                }
            }
        }
    }
    (low, high)
}

/// Resize with the default options and the given filter.
///
/// # Errors
///
/// [`Error::ZeroExtent`] or [`Error::TooLarge`] for the target size.
pub fn resize(image: &Image, width: u32, height: u32, filter: Filter) -> Result<Image, Error> {
    resize_with(
        image,
        width,
        height,
        &ResizeOptions {
            filter,
            ..ResizeOptions::default()
        },
    )
}

/// Resize to `width` × `height`.
///
/// # Errors
///
/// [`Error::ZeroExtent`] or [`Error::TooLarge`] for the target size.
pub fn resize_with(
    image: &Image,
    width: u32,
    height: u32,
    options: &ResizeOptions,
) -> Result<Image, Error> {
    crate::image::byte_len(width, height, image.format())?;
    if (width, height) == (image.width(), image.height()) {
        return Ok(image.clone());
    }
    let weighted = options.alpha_weighted && image.format().channels() == 4;
    let floats = Floats::from_image(image, options.linear_light);
    let mut out = resample(
        &floats,
        width as usize,
        height as usize,
        options.filter,
        options.edge,
        weighted,
    )?;
    drop(floats);
    if options.linear_light {
        // Filters with negative lobes can undershoot; light cannot.
        for value in &mut out.data {
            *value = value.max(0.0);
        }
    }
    out.try_into_image(
        image.format(),
        image.is_srgb(),
        options.linear_light && image.is_srgb(),
    )
}
