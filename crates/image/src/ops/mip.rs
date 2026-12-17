//! Mip chains, with a mode for normal maps and alpha-coverage
//! preservation for cut-outs; and normal maps from height.

use super::convert::Floats;
use super::resize::{Edge, Filter, resample};
use crate::{Error, Image, PixelFormat};

/// What the pixels of a mip chain mean, which decides how they are
/// averaged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MipKind {
    /// Colour: averaged in linear light, weighted by alpha.
    Color,
    /// A tangent-space normal map stored as `n · ½ + ½`: vectors are
    /// averaged and renormalised at every level. Two-channel images hold X
    /// and Y, and Z is rebuilt for the averaging.
    Normal,
    /// Independent data channels: averaged as stored, no transfer curve
    /// and no alpha weighting.
    Data,
}

/// How to build a mip chain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MipOptions {
    /// The filter that makes each level from the one above.
    pub filter: Filter,
    /// What the filter reads past the edges; [`Edge::Wrap`] for textures
    /// that tile.
    pub edge: Edge,
    /// What the pixels mean.
    pub kind: MipKind,
    /// Keep the fraction of pixels whose alpha passes this cut-off the
    /// same at every level, by scaling each level's alpha. Without it,
    /// alpha-tested foliage and fences thin out and vanish with distance.
    pub alpha_coverage: Option<f32>,
    /// Stop after this many levels, counting the source. `None` goes down
    /// to 1×1.
    pub max_levels: Option<u32>,
    /// In [`MipKind::Color`] with four channels, weight colour by alpha as
    /// [`super::ResizeOptions::alpha_weighted`] does (fully transparent
    /// areas keep their unweighted colour). Turn off when the fourth channel
    /// is not opacity, or to average colour exactly as stored.
    pub alpha_weighted: bool,
}

impl Default for MipOptions {
    /// Box filter, clamped, colour, no coverage preservation, full chain,
    /// alpha-weighted.
    fn default() -> Self {
        Self {
            filter: Filter::Box,
            edge: Edge::Clamp,
            kind: MipKind::Color,
            alpha_coverage: None,
            max_levels: None,
            alpha_weighted: true,
        }
    }
}

/// How many levels a full chain has: `floor(log2(max(width, height))) + 1`.
#[must_use]
pub const fn mip_level_count(width: u32, height: u32) -> u32 {
    let longest = if width > height { width } else { height };
    if longest == 0 {
        0
    } else {
        32 - longest.leading_zeros()
    }
}

/// The fraction of pixels whose alpha is above `cutoff`. An image without
/// an alpha channel is fully covered.
#[must_use]
pub fn alpha_coverage(image: &Image, cutoff: f32) -> f32 {
    if image.format().channels() != 4 {
        return 1.0;
    }
    let size = image.format().bytes_per_pixel();
    let passing = image
        .data()
        .chunks_exact(size)
        .filter(|bytes| image.format().load(bytes)[3] > cutoff)
        .count();
    passing as f32 / (image.width() as f32 * image.height() as f32)
}

/// The factor that brings the coverage of `floats` at `cutoff` to `target`.
fn coverage_scale(floats: &Floats, cutoff: f32, target: f32) -> f32 {
    let count = (floats.width * floats.height) as f32;
    let covered = |scale: f32| {
        floats
            .data
            .chunks_exact(4)
            .filter(|pixel| pixel[3] * scale > cutoff)
            .count() as f32
            / count
    };
    let (mut low, mut high) = (0.0f32, 8.0f32);
    for _ in 0..16 {
        let middle = low.midpoint(high);
        if covered(middle) < target {
            low = middle;
        } else {
            high = middle;
        }
    }
    // Alpha takes few distinct values at small levels, so coverage moves
    // in steps: take whichever side of the step lands nearer the target.
    if (covered(high) - target).abs() <= (covered(low) - target).abs() {
        high
    } else {
        low
    }
}

/// Stored normals to vectors: integer formats are biased, floats are not.
fn decode_normals(floats: &mut Floats, format: PixelFormat) {
    let biased = !format.is_float();
    let two = format.channels() == 2;
    for pixel in floats.data.chunks_exact_mut(4) {
        if biased {
            pixel[0] = pixel[0] * 2.0 - 1.0;
            pixel[1] = pixel[1] * 2.0 - 1.0;
            pixel[2] = pixel[2] * 2.0 - 1.0;
        }
        if two {
            pixel[2] = (1.0 - pixel[0] * pixel[0] - pixel[1] * pixel[1])
                .max(0.0)
                .sqrt();
        }
    }
}

/// Vectors back to stored normals, unit length.
fn encode_normals(floats: &mut Floats, format: PixelFormat) {
    let biased = !format.is_float();
    for pixel in floats.data.chunks_exact_mut(4) {
        let length = (pixel[0] * pixel[0] + pixel[1] * pixel[1] + pixel[2] * pixel[2]).sqrt();
        let normal = if length > 1.0e-6 {
            [pixel[0] / length, pixel[1] / length, pixel[2] / length]
        } else {
            [0.0, 0.0, 1.0]
        };
        for (channel, value) in pixel.iter_mut().zip(normal) {
            *channel = if biased { value * 0.5 + 0.5 } else { value };
        }
    }
}

/// Build a mip chain: the source first, then each level half the size of
/// the one before (rounded down, never below one) until 1×1 or
/// [`MipOptions::max_levels`].
///
/// # Errors
///
/// [`Error::TooLarge`] when a level cannot be allocated.
pub fn mip_chain(image: &Image, options: &MipOptions) -> Result<Vec<Image>, Error> {
    let format = image.format();
    let levels = mip_level_count(image.width(), image.height())
        .min(options.max_levels.unwrap_or(u32::MAX))
        .max(1);
    let colour = options.kind == MipKind::Color;
    let weighted = colour && options.alpha_weighted && format.channels() == 4;
    let encode = colour && image.is_srgb();
    let coverage = options
        .alpha_coverage
        .filter(|_| format.channels() == 4)
        .map(|cutoff| (cutoff, alpha_coverage(image, cutoff)))
        // Nothing to preserve when every pixel passes or none does.
        .filter(|(_, target)| *target > 0.0 && *target < 1.0);

    // The working copy stays in filter space from level to level, so
    // rounding to the stored format never compounds. With alpha weighting
    // each level is filtered weighted and divided back, so fully
    // transparent areas take their colour from the level above, unweighted
    // (see `resample`).
    let mut current = Floats::from_image(image, colour);
    if options.kind == MipKind::Normal {
        decode_normals(&mut current, format);
    }
    let mut chain = Vec::with_capacity(levels as usize);
    chain.push(image.clone());
    for _ in 1..levels {
        let width = (current.width / 2).max(1);
        let height = (current.height / 2).max(1);
        current = resample(
            &current,
            width,
            height,
            options.filter,
            options.edge,
            weighted,
        )?;
        let mut level = Floats {
            width,
            height,
            data: current.data.clone(),
        };
        match options.kind {
            MipKind::Normal => encode_normals(&mut level, format),
            MipKind::Color => {
                for value in &mut level.data {
                    *value = value.max(0.0);
                }
            }
            MipKind::Data => {}
        }
        if let Some((cutoff, target)) = coverage {
            let scale = coverage_scale(&level, cutoff, target);
            for pixel in level.data.chunks_exact_mut(4) {
                pixel[3] = (pixel[3] * scale).min(1.0);
            }
        }
        chain.push(level.try_into_image(format, image.is_srgb(), encode)?);
    }
    Ok(chain)
}

/// A tangent-space normal map from a height map.
///
/// Height is the first stored channel. `strength` scales the slopes: 1
/// treats the full height range as one pixel tall, larger is steeper.
/// `wrap` makes the result tile when the height map does. The result is
/// linear [`PixelFormat::Rgba8`] holding `n · ½ + ½` with +Y up (green
/// brightens where the surface faces the top of the image) and alpha 1.
/// A `strength` that is not finite draws a flat map; a slope that comes out
/// NaN (from NaN or infinite heights) counts as flat, and an overflowing
/// one as the steepest representable.
#[must_use]
pub fn normal_from_height(height: &Image, strength: f32, wrap: bool) -> Image {
    let strength = if strength.is_finite() { strength } else { 0.0 };
    // Bounded so that the squares below stay finite.
    let finite = |slope: f32| {
        if slope.is_nan() {
            0.0
        } else {
            slope.clamp(-1.0e18, 1.0e18)
        }
    };
    let (wide, tall) = (height.width() as i64, height.height() as i64);
    let floats = Floats::from_image(height, false);
    let at = |x: i64, y: i64| -> f32 {
        let (x, y) = if wrap {
            (x.rem_euclid(wide), y.rem_euclid(tall))
        } else {
            (x.clamp(0, wide - 1), y.clamp(0, tall - 1))
        };
        floats.data[(y * wide + x) as usize * 4]
    };
    let mut data = Vec::with_capacity((wide * tall * 4) as usize);
    for y in 0..tall {
        for x in 0..wide {
            // Sobel: slope to the right and slope down the image.
            let right = (at(x + 1, y - 1) + 2.0 * at(x + 1, y) + at(x + 1, y + 1)
                - at(x - 1, y - 1)
                - 2.0 * at(x - 1, y)
                - at(x - 1, y + 1))
                / 8.0;
            let down = (at(x - 1, y + 1) + 2.0 * at(x, y + 1) + at(x + 1, y + 1)
                - at(x - 1, y - 1)
                - 2.0 * at(x, y - 1)
                - at(x + 1, y - 1))
                / 8.0;
            let normal = [finite(-right * strength), finite(down * strength), 1.0];
            let length = (normal[0] * normal[0] + normal[1] * normal[1] + 1.0).sqrt();
            for value in normal {
                data.push(((value / length * 0.5 + 0.5) * 255.0 + 0.5) as u8);
            }
            data.push(255);
        }
    }
    Image::from_parts(
        height.width(),
        height.height(),
        PixelFormat::Rgba8,
        false,
        data,
    )
}
