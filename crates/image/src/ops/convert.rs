//! Format conversion, transfer curves, premultiplication and channel
//! shuffling.

use crate::image::try_filled;
use crate::{Error, Image, PixelFormat};

/// One sRGB-encoded value (0..1) as linear light.
#[must_use]
pub fn srgb_to_linear(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// One linear-light value as sRGB-encoded (0..1 in, 0..1 out; values
/// outside are clamped).
#[must_use]
pub fn linear_to_srgb(value: f32) -> f32 {
    let value = value.clamp(0.0, 1.0);
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

/// The decode curve for every 8-bit value.
pub(crate) fn decode_table() -> [f32; 256] {
    let mut table = [0.0f32; 256];
    for (index, entry) in table.iter_mut().enumerate() {
        *entry = srgb_to_linear(index as f32 / 255.0);
    }
    table
}

/// An image as RGBA floats in its **stored** channel order: one- and
/// two-channel formats fill red (and green), the rest read 0 with alpha 1.
/// With `linear`, sRGB-flagged colour channels are decoded to linear light.
pub(crate) struct Floats {
    pub(crate) width: usize,
    pub(crate) height: usize,
    /// Four floats per pixel.
    pub(crate) data: Vec<f32>,
}

impl Floats {
    /// A zeroed buffer of a size the caller chose: refused as
    /// [`Error::TooLarge`] when it cannot be allocated.
    pub(crate) fn new(width: usize, height: usize) -> Result<Self, Error> {
        let len = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or(Error::TooLarge {
                width: width as u32,
                height: height as u32,
            })?;
        Ok(Self {
            width,
            height,
            data: try_filled(len, 0.0, width as u32, height as u32)?,
        })
    }

    pub(crate) fn from_image(image: &Image, linear: bool) -> Self {
        let format = image.format();
        let size = format.bytes_per_pixel();
        let decode = linear && image.is_srgb();
        let table = decode_table();
        // In a two-channel image the second channel is data or alpha,
        // never colour.
        let colour = match format.channels() {
            1 | 2 => 1,
            _ => 3,
        };
        let eight = format.bytes_per_channel() == 1;
        let mut data = Vec::with_capacity(image.width() as usize * image.height() as usize * 4);
        for bytes in image.data().chunks_exact(size) {
            let mut value = format.load(bytes);
            if decode {
                for (channel, sample) in value.iter_mut().enumerate().take(colour) {
                    *sample = if eight {
                        table[usize::from(bytes[channel])]
                    } else {
                        srgb_to_linear(*sample)
                    };
                }
            }
            data.extend_from_slice(&value);
        }
        Self {
            width: image.width() as usize,
            height: image.height() as usize,
            data,
        }
    }

    /// Back to an image of `format`, the same size as an image that already
    /// exists. With `encode`, colour channels are sRGB-encoded on the way;
    /// `srgb` is the flag the result carries.
    pub(crate) fn into_image(self, format: PixelFormat, srgb: bool, encode: bool) -> Image {
        let mut data = vec![0u8; self.width * self.height * format.bytes_per_pixel()];
        self.store(&mut data, format, encode);
        Image::from_parts(self.width as u32, self.height as u32, format, srgb, data)
    }

    /// As [`Self::into_image`] for a size the caller chose: refused as
    /// [`Error::TooLarge`] when it cannot be allocated.
    pub(crate) fn try_into_image(
        self,
        format: PixelFormat,
        srgb: bool,
        encode: bool,
    ) -> Result<Image, Error> {
        let (width, height) = (self.width as u32, self.height as u32);
        let len = self.width * self.height * format.bytes_per_pixel();
        let mut data = try_filled(len, 0u8, width, height)?;
        self.store(&mut data, format, encode);
        Ok(Image::from_parts(width, height, format, srgb, data))
    }

    fn store(&self, data: &mut [u8], format: PixelFormat, encode: bool) {
        let size = format.bytes_per_pixel();
        let colour = match format.channels() {
            1 | 2 => 1,
            _ => 3,
        };
        for (bytes, value) in data.chunks_exact_mut(size).zip(self.data.chunks_exact(4)) {
            let mut value = [value[0], value[1], value[2], value[3]];
            if encode {
                for sample in value.iter_mut().take(colour) {
                    *sample = linear_to_srgb(*sample);
                }
            }
            format.store(value, bytes);
        }
    }
}

/// Convert to another pixel format and transfer curve.
///
/// Widening treats a one-channel image as grey — `(r, r, r, 1)` — and a
/// two-channel image as grey with alpha — `(r, r, r, g)`. Narrowing keeps
/// red for one channel, and red and alpha for two. For raw channel moves
/// use [`swizzle`].
///
/// `srgb` is how the result's colour channels are encoded; when it differs
/// from the source the values are converted, not relabelled. A float
/// result is always linear.
#[must_use]
pub fn convert(image: &Image, format: PixelFormat, srgb: bool) -> Image {
    let srgb = srgb && !format.is_float();
    if image.format() == format && image.is_srgb() == srgb {
        return image.clone();
    }
    let source = image.format();
    let (from_size, to_size) = (source.bytes_per_pixel(), format.bytes_per_pixel());
    let decode = image.is_srgb() && !srgb;
    let encode = !image.is_srgb() && srgb;
    let table = decode_table();
    let eight = source.bytes_per_channel() == 1;
    let mut data = vec![0u8; image.width() as usize * image.height() as usize * to_size];
    for (target, bytes) in data
        .chunks_exact_mut(to_size)
        .zip(image.data().chunks_exact(from_size))
    {
        let stored = source.load(bytes);
        let mut value = match source.channels() {
            1 => [stored[0], stored[0], stored[0], 1.0],
            2 => [stored[0], stored[0], stored[0], stored[1]],
            _ => stored,
        };
        if decode {
            for sample in value.iter_mut().take(3) {
                *sample = if eight {
                    table[(*sample * 255.0 + 0.5) as usize & 255]
                } else {
                    srgb_to_linear(*sample)
                };
            }
        } else if encode {
            for sample in value.iter_mut().take(3) {
                *sample = linear_to_srgb(*sample);
            }
        }
        let out = match format.channels() {
            2 => [value[0], value[3], 0.0, 1.0],
            _ => value,
        };
        format.store(out, target);
    }
    Image::from_parts(image.width(), image.height(), format, srgb, data)
}

/// The same format with linear colour channels.
#[must_use]
pub fn to_linear(image: &Image) -> Image {
    convert(image, image.format(), false)
}

/// The same format with sRGB-encoded colour channels (a float image is
/// returned unchanged: floats are always linear).
#[must_use]
pub fn to_srgb(image: &Image) -> Image {
    convert(image, image.format(), true)
}

/// Multiply colour by alpha, in linear light. Formats without alpha are
/// returned unchanged.
#[must_use]
pub fn premultiply(image: &Image) -> Image {
    scale_by_alpha(image, false)
}

/// Divide colour by alpha, in linear light; pixels with zero alpha stay
/// black. Formats without alpha are returned unchanged.
#[must_use]
pub fn unpremultiply(image: &Image) -> Image {
    scale_by_alpha(image, true)
}

fn scale_by_alpha(image: &Image, divide: bool) -> Image {
    if image.format().channels() != 4 {
        return image.clone();
    }
    let mut floats = Floats::from_image(image, true);
    for pixel in floats.data.chunks_exact_mut(4) {
        let alpha = pixel[3];
        let factor = if !divide {
            alpha
        } else if alpha > 0.0 {
            1.0 / alpha
        } else {
            0.0
        };
        for channel in &mut pixel[..3] {
            *channel *= factor;
        }
    }
    floats.into_image(image.format(), image.is_srgb(), image.is_srgb())
}

/// Where a channel of a swizzled or packed image comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Channel {
    /// The first stored channel.
    R,
    /// The second stored channel (0 when the source has one channel).
    G,
    /// The third stored channel (0 when the source has fewer).
    B,
    /// The fourth stored channel (1 when the source has fewer).
    A,
    /// Constant 0.
    Zero,
    /// Constant 1.
    One,
    /// One minus the first stored channel.
    InvR,
    /// One minus the second stored channel.
    InvG,
    /// One minus the third stored channel.
    InvB,
    /// One minus the fourth stored channel.
    InvA,
}

impl Channel {
    #[inline]
    fn pick(self, value: [f32; 4]) -> f32 {
        match self {
            Self::R => value[0],
            Self::G => value[1],
            Self::B => value[2],
            Self::A => value[3],
            Self::Zero => 0.0,
            Self::One => 1.0,
            Self::InvR => 1.0 - value[0],
            Self::InvG => 1.0 - value[1],
            Self::InvB => 1.0 - value[2],
            Self::InvA => 1.0 - value[3],
        }
    }
}

/// Rearrange stored channels: output channel `i` takes `map[i]` of the
/// source. Values move as stored — no transfer curve is applied — and the
/// result keeps the source's sRGB flag. A one- or two-channel `format`
/// uses only the first entries of `map`.
#[must_use]
pub fn swizzle(image: &Image, map: [Channel; 4], format: PixelFormat) -> Image {
    let source = image.format();
    let (from_size, to_size) = (source.bytes_per_pixel(), format.bytes_per_pixel());
    let mut data = vec![0u8; image.width() as usize * image.height() as usize * to_size];
    for (target, bytes) in data
        .chunks_exact_mut(to_size)
        .zip(image.data().chunks_exact(from_size))
    {
        let value = source.load(bytes);
        format.store(map.map(|channel| channel.pick(value)), target);
    }
    Image::from_parts(image.width(), image.height(), format, image.is_srgb(), data)
}

/// Build one image from channels of up to four others — occlusion,
/// roughness and metallic into one texture, for instance.
///
/// Output channel `i` is `sources[i]`'s chosen channel, or `fill[i]` where
/// the slot is `None`. Values move as stored and the result is flagged
/// linear, which is what packed data is.
///
/// # Errors
///
/// [`Error::SizeMismatch`] when the sources differ in size, and
/// [`Error::ZeroExtent`] when there are none.
pub fn pack_channels(
    sources: [Option<(&Image, Channel)>; 4],
    fill: [f32; 4],
    format: PixelFormat,
) -> Result<Image, Error> {
    let Some((first, _)) = sources.iter().flatten().next() else {
        return Err(Error::ZeroExtent {
            width: 0,
            height: 0,
        });
    };
    let (width, height) = (first.width(), first.height());
    if sources
        .iter()
        .flatten()
        .any(|(image, _)| image.width() != width || image.height() != height)
    {
        return Err(Error::SizeMismatch);
    }
    let mut out = Image::new(width, height, format)?;
    let size = format.bytes_per_pixel();
    for (index, target) in out.data_mut().chunks_exact_mut(size).enumerate() {
        let mut value = fill;
        for (slot, source) in value.iter_mut().zip(&sources) {
            if let Some((image, channel)) = source {
                let from = image.format();
                let at = index * from.bytes_per_pixel();
                if let Some(bytes) = image.data().get(at..at + from.bytes_per_pixel()) {
                    *slot = channel.pick(from.load(bytes));
                }
            }
        }
        format.store(value, target);
    }
    Ok(out)
}
