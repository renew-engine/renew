//! Block compression: BC1, BC3, BC4 and BC5 encoders, and decoders for BC1
//! through BC5.
//!
//! Every format here stores a 4×4 block of pixels in 8 or 16 bytes. Blocks
//! run row-major from the top-left; an image whose sides are not multiples
//! of four is padded by repeating its edge pixels.

use crate::texture::{Surface, Texture, TextureFormat};
use crate::{Error, Image, PixelFormat};

/// Expand a 5:6:5 colour to 8 bits a channel.
const fn expand_565(colour: u16) -> [u8; 3] {
    let (r, g, b) = (
        (colour >> 11) as u8,
        ((colour >> 5) & 63) as u8,
        (colour & 31) as u8,
    );
    [
        (r << 3) | (r >> 2),
        (g << 2) | (g >> 4),
        (b << 3) | (b >> 2),
    ]
}

/// The four colours of a BC1 block. With `four` forced, or when the first
/// endpoint is the larger, all four are opaque; otherwise the fourth is
/// transparent black.
fn bc1_palette(c0: u16, c1: u16, four: bool) -> [[u8; 4]; 4] {
    let (a, b) = (expand_565(c0), expand_565(c1));
    let mix = |wa: u16, wb: u16, total: u16| -> [u8; 4] {
        let channel =
            |i: usize| ((u16::from(a[i]) * wa + u16::from(b[i]) * wb + total / 2) / total) as u8;
        [channel(0), channel(1), channel(2), 255]
    };
    let first = [a[0], a[1], a[2], 255];
    let second = [b[0], b[1], b[2], 255];
    if four || c0 > c1 {
        [first, second, mix(2, 1, 3), mix(1, 2, 3)]
    } else {
        [first, second, mix(1, 1, 2), [0, 0, 0, 0]]
    }
}

/// The eight values of a BC4 block.
fn bc4_palette(a0: u8, a1: u8) -> [u8; 8] {
    let (wide0, wide1) = (u16::from(a0), u16::from(a1));
    let mut values = [a0, a1, 0, 0, 0, 0, 0, 255];
    if a0 > a1 {
        for step in 1..7u16 {
            values[step as usize + 1] = (((7 - step) * wide0 + step * wide1 + 3) / 7) as u8;
        }
    } else {
        for step in 1..5u16 {
            values[step as usize + 1] = (((5 - step) * wide0 + step * wide1 + 2) / 5) as u8;
        }
    }
    values
}

/// Decode one BC1 colour block to sixteen RGBA pixels.
fn decode_colour(block: &[u8], four: bool) -> [[u8; 4]; 16] {
    let c0 = u16::from_le_bytes([block[0], block[1]]);
    let c1 = u16::from_le_bytes([block[2], block[3]]);
    let palette = bc1_palette(c0, c1, four);
    let indices = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
    let mut out = [[0u8; 4]; 16];
    for (texel, pixel) in out.iter_mut().enumerate() {
        *pixel = palette[((indices >> (texel * 2)) & 3) as usize];
    }
    out
}

/// Decode one BC4 block to sixteen values.
fn decode_channel(block: &[u8]) -> [u8; 16] {
    let palette = bc4_palette(block[0], block[1]);
    let mut bits = 0u64;
    for (index, byte) in block[2..8].iter().enumerate() {
        bits |= u64::from(*byte) << (index * 8);
    }
    let mut out = [0u8; 16];
    for (texel, value) in out.iter_mut().enumerate() {
        *value = palette[((bits >> (texel * 3)) & 7) as usize];
    }
    out
}

/// Decompress BC1, BC2, BC3, BC4 or BC5 blocks into an image: RGBA8 for
/// the colour formats, R8 for BC4 and RG8 for BC5. The result is flagged
/// linear; set the flag from the container.
///
/// # Errors
///
/// [`Error::DataLength`] when `data` is not the blocks of a `width` ×
/// `height` surface, [`Error::Unsupported`] for BC7 (carried, not decoded)
/// and [`Error::PixelFormat`] for a format that is not block-compressed.
pub fn decode_blocks(
    format: TextureFormat,
    width: u32,
    height: u32,
    data: &[u8],
) -> Result<Image, Error> {
    let (block_bytes, out_format) = match format {
        TextureFormat::Bc1 => (8, PixelFormat::Rgba8),
        TextureFormat::Bc2 | TextureFormat::Bc3 => (16, PixelFormat::Rgba8),
        TextureFormat::Bc4 => (8, PixelFormat::R8),
        TextureFormat::Bc5 => (16, PixelFormat::Rg8),
        TextureFormat::Bc7 => {
            return Err(Error::Unsupported {
                format: crate::FileFormat::Dds,
                what: "decompressing BC7 blocks",
            });
        }
        TextureFormat::Pixels(format) => {
            return Err(Error::PixelFormat {
                format,
                operation: "block decompression",
            });
        }
    };
    // The blocks must all be there before the picture is allocated: the
    // size comes from the caller, and may come from a file.
    let expected = format.surface_bytes(width, height).unwrap_or(usize::MAX);
    if data.len() != expected {
        return Err(Error::DataLength {
            expected,
            found: data.len(),
        });
    }
    let mut image = Image::new(width, height, out_format)?;
    let (wide, tall) = (width as usize, height as usize);
    let size = out_format.bytes_per_pixel();
    let blocks_across = wide.div_ceil(4);
    let out = image.data_mut();
    for (index, block) in data.chunks_exact(block_bytes).enumerate() {
        let (block_x, block_y) = (index % blocks_across * 4, index / blocks_across * 4);
        let mut texels = [[0u8; 4]; 16];
        match format {
            TextureFormat::Bc1 => texels = decode_colour(block, false),
            TextureFormat::Bc2 => {
                texels = decode_colour(&block[8..], true);
                for (texel, pixel) in texels.iter_mut().enumerate() {
                    let nibble = (block[texel / 2] >> (texel % 2 * 4)) & 15;
                    pixel[3] = nibble * 17;
                }
            }
            TextureFormat::Bc3 => {
                texels = decode_colour(&block[8..], true);
                for (pixel, alpha) in texels.iter_mut().zip(decode_channel(block)) {
                    pixel[3] = alpha;
                }
            }
            TextureFormat::Bc4 => {
                for (pixel, value) in texels.iter_mut().zip(decode_channel(block)) {
                    pixel[0] = value;
                }
            }
            _ => {
                let (red, green) = (decode_channel(block), decode_channel(&block[8..]));
                for (texel, pixel) in texels.iter_mut().enumerate() {
                    pixel[0] = red[texel];
                    pixel[1] = green[texel];
                }
            }
        }
        for (texel, pixel) in texels.iter().enumerate() {
            let (x, y) = (block_x + texel % 4, block_y + texel / 4);
            if x < wide && y < tall {
                out[(y * wide + x) * size..][..size].copy_from_slice(&pixel[..size]);
            }
        }
    }
    Ok(image)
}

/// The sixteen RGBA pixels of the block at `(block_x, block_y)`, edge
/// pixels repeated past the image.
fn fetch(image: &Image, block_x: usize, block_y: usize) -> [[u8; 4]; 16] {
    let (wide, tall) = (image.width() as usize, image.height() as usize);
    let size = image.format().bytes_per_pixel();
    let data = image.data();
    let mut out = [[0u8, 0, 0, 255]; 16];
    for (texel, pixel) in out.iter_mut().enumerate() {
        let x = (block_x * 4 + texel % 4).min(wide - 1);
        let y = (block_y * 4 + texel / 4).min(tall - 1);
        let bytes = &data[(y * wide + x) * size..][..size];
        pixel[..size].copy_from_slice(bytes);
    }
    out
}

/// Refuse anything but 8-bit input for an encoder.
fn require_8bit(image: &Image, operation: &'static str) -> Result<(), Error> {
    if image.format().bytes_per_channel() == 1 {
        Ok(())
    } else {
        Err(Error::PixelFormat {
            format: image.format(),
            operation,
        })
    }
}

const fn pack_565(colour: [u8; 3]) -> u16 {
    // Round to the nearest representable level of each field.
    let r = (colour[0] as u16 * 31 + 127) / 255;
    let g = (colour[1] as u16 * 63 + 127) / 255;
    let b = (colour[2] as u16 * 31 + 127) / 255;
    (r << 11) | (g << 5) | b
}

/// Squared distance between two colours, green weighted as the eye does.
#[inline]
fn colour_error(a: [u8; 4], b: [u8; 4]) -> u32 {
    let d = |i: usize| i32::from(a[i]) - i32::from(b[i]);
    (d(0) * d(0) * 2 + d(1) * d(1) * 4 + d(2) * d(2)) as u32
}

/// The best index for each pixel against a palette, and the total error.
fn assign(
    pixels: &[[u8; 4]; 16],
    palette: &[[u8; 4]; 4],
    choices: usize,
    clear: Option<&[bool; 16]>,
) -> (u32, u32) {
    let (mut indices, mut total) = (0u32, 0u32);
    for (texel, pixel) in pixels.iter().enumerate() {
        if clear.is_some_and(|clear| clear[texel]) {
            indices |= 3 << (texel * 2);
            continue;
        }
        let (mut best, mut least) = (0u32, u32::MAX);
        for (index, colour) in palette.iter().enumerate().take(choices) {
            let error = colour_error(*pixel, *colour);
            if error < least {
                least = error;
                best = index as u32;
            }
        }
        indices |= best << (texel * 2);
        total += least;
    }
    (indices, total)
}

/// Endpoints for a set of colours: the extremes along their principal
/// axis.
fn endpoints(pixels: &[[u8; 4]; 16], clear: Option<&[bool; 16]>) -> ([f32; 3], [f32; 3]) {
    let used = |texel: usize| !clear.is_some_and(|clear| clear[texel]);
    let mut mean = [0.0f32; 3];
    let mut count = 0.0f32;
    for (texel, pixel) in pixels.iter().enumerate() {
        if used(texel) {
            for (sum, channel) in mean.iter_mut().zip(pixel) {
                *sum += f32::from(*channel);
            }
            count += 1.0;
        }
    }
    if count == 0.0 {
        return ([0.0; 3], [0.0; 3]);
    }
    mean = mean.map(|sum| sum / count);
    let mut covariance = [[0.0f32; 3]; 3];
    for (texel, pixel) in pixels.iter().enumerate() {
        if used(texel) {
            let d = [0, 1, 2].map(|i| f32::from(pixel[i]) - mean[i]);
            for row in 0..3 {
                for column in 0..3 {
                    covariance[row][column] += d[row] * d[column];
                }
            }
        }
    }
    // Power iteration, started from the covariance row of the channel that
    // varies most: unlike a fixed start it cannot be orthogonal to the
    // axis it is looking for.
    let length = |v: [f32; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let dominant = (0..3)
        .max_by(|a, b| covariance[*a][*a].total_cmp(&covariance[*b][*b]))
        .unwrap_or(0);
    let mut axis = covariance[dominant];
    if length(axis) < 1.0e-6 {
        // Every pixel is the same colour.
        return (mean, mean);
    }
    axis = axis.map(|value| value / length(axis));
    for _ in 0..8 {
        let next = [0, 1, 2].map(|row| {
            covariance[row][0] * axis[0]
                + covariance[row][1] * axis[1]
                + covariance[row][2] * axis[2]
        });
        let size = length(next);
        if size < 1.0e-6 {
            break;
        }
        axis = next.map(|value| value / size);
    }
    let (mut low, mut high) = (f32::MAX, f32::MIN);
    for (texel, pixel) in pixels.iter().enumerate() {
        if used(texel) {
            let along = (0..3)
                .map(|i| (f32::from(pixel[i]) - mean[i]) * axis[i])
                .sum::<f32>();
            low = low.min(along);
            high = high.max(along);
        }
    }
    (
        [0, 1, 2].map(|i| mean[i] + axis[i] * high),
        [0, 1, 2].map(|i| mean[i] + axis[i] * low),
    )
}

/// Least-squares endpoints for a fixed index assignment in four-colour
/// mode; `None` when the system is degenerate.
fn refit(pixels: &[[u8; 4]; 16], indices: u32) -> Option<([f32; 3], [f32; 3])> {
    // Weight of the first endpoint for each index.
    const WEIGHT: [f32; 4] = [1.0, 0.0, 2.0 / 3.0, 1.0 / 3.0];
    let (mut aa, mut ab, mut bb) = (0.0f32, 0.0f32, 0.0f32);
    let (mut ax, mut bx) = ([0.0f32; 3], [0.0f32; 3]);
    for (texel, pixel) in pixels.iter().enumerate() {
        let a = WEIGHT[((indices >> (texel * 2)) & 3) as usize];
        let b = 1.0 - a;
        aa += a * a;
        ab += a * b;
        bb += b * b;
        for channel in 0..3 {
            ax[channel] += a * f32::from(pixel[channel]);
            bx[channel] += b * f32::from(pixel[channel]);
        }
    }
    let determinant = aa * bb - ab * ab;
    if determinant.abs() < 1.0e-4 {
        return None;
    }
    Some((
        [0, 1, 2].map(|i| ((ax[i] * bb - bx[i] * ab) / determinant).clamp(0.0, 255.0)),
        [0, 1, 2].map(|i| ((bx[i] * aa - ax[i] * ab) / determinant).clamp(0.0, 255.0)),
    ))
}

/// For every 8-bit level, the pair of 5- or 6-bit endpoint fields whose
/// two-thirds interpolant `(2a + b) / 3` (as [`bc1_palette`] rounds it)
/// lands nearest — the endpoints as close together as that allows. A flat
/// colour quantised straight to 5:6:5 is off by up to four levels and
/// tinted, because red and blue have one bit fewer than green; through the
/// interpolant it is off by at most one level.
struct SingleColour {
    five: [(u8, u8); 256],
    six: [(u8, u8); 256],
}

impl SingleColour {
    fn new() -> Self {
        Self {
            five: Self::table(5),
            six: Self::table(6),
        }
    }

    fn table(bits: u32) -> [(u8, u8); 256] {
        let expand = |v: u16| -> u16 {
            if bits == 5 {
                (v << 3) | (v >> 2)
            } else {
                (v << 2) | (v >> 4)
            }
        };
        // Every level some pair hits exactly, keeping the closest pair.
        let mut hits: [Option<(u8, u8, u16)>; 256] = [None; 256];
        for a in 0..1u16 << bits {
            for b in 0..1u16 << bits {
                let level = usize::from((2 * expand(a) + expand(b) + 1) / 3);
                let spread = a.abs_diff(b);
                if let Some(slot) = hits.get_mut(level)
                    && slot.is_none_or(|(_, _, best)| spread < best)
                {
                    *slot = Some((a as u8, b as u8, spread));
                }
            }
        }
        // Every endpoint level is hit (a == b), so a hit is always near.
        let mut out = [(0u8, 0u8); 256];
        for (target, entry) in out.iter_mut().enumerate() {
            let near = (0..256usize).find_map(|distance| {
                let below = target.checked_sub(distance).and_then(|at| hits[at]);
                below.or_else(|| hits.get(target + distance).copied().flatten())
            });
            if let Some((a, b, _)) = near {
                *entry = (a, b);
            }
        }
        out
    }

    /// The endpoint pair for one colour, packed 5:6:5.
    fn endpoints(&self, colour: [u8; 3]) -> (u16, u16) {
        let (r, g, b) = (
            self.five[usize::from(colour[0])],
            self.six[usize::from(colour[1])],
            self.five[usize::from(colour[2])],
        );
        let pack = |r: u8, g: u8, b: u8| (u16::from(r) << 11) | (u16::from(g) << 5) | u16::from(b);
        (pack(r.0, g.0, b.0), pack(r.1, g.1, b.1))
    }
}

/// Encode one colour block. With `punch_through`, pixels flagged clear get
/// the transparent index and the block uses three-colour mode.
fn encode_colour(
    pixels: &[[u8; 4]; 16],
    clear: Option<&[bool; 16]>,
    fit: &SingleColour,
) -> [u8; 8] {
    let round = |colour: [f32; 3]| colour.map(|value| (value + 0.5).clamp(0.0, 255.0) as u8);
    let (high, low) = endpoints(pixels, clear);
    let mut best: (u32, u16, u16, u32) = (u32::MAX, 0, 0, 0);
    if clear.is_none() {
        // The block's mean through the interpolant: exact for flat blocks
        // to a level or two, and a close palette for low-contrast ones.
        let mut sum = [0u32; 3];
        for pixel in pixels {
            for (total, value) in sum.iter_mut().zip(pixel) {
                *total += u32::from(*value);
            }
        }
        let mean = sum.map(|total| ((total + 8) / 16) as u8);
        let (a, b) = fit.endpoints(mean);
        let (c0, c1) = (a.max(b), a.min(b));
        let flat = c0 == c1;
        let palette = bc1_palette(c0, c1, true);
        let (indices, error) = assign(pixels, &palette, if flat { 1 } else { 4 }, None);
        best = (error, c0, c1, indices);
    }
    let mut candidate = (pack_565(round(high)), pack_565(round(low)));
    for pass in 0..3 {
        let (mut c0, mut c1) = candidate;
        // Four-colour mode needs c0 > c1; three-colour mode c0 <= c1.
        let want_four = clear.is_none();
        if (c0 < c1) == want_four {
            std::mem::swap(&mut c0, &mut c1);
        }
        if want_four && c0 == c1 {
            // A flat block: any index gives the one colour.
            let palette = bc1_palette(c0, c1, true);
            let (_, error) = assign(pixels, &palette, 1, None);
            if error < best.0 {
                best = (error, c0, c1, 0);
            }
            break;
        }
        let palette = bc1_palette(c0, c1, false);
        let (indices, error) = assign(pixels, &palette, if want_four { 4 } else { 3 }, clear);
        if error < best.0 {
            best = (error, c0, c1, indices);
        }
        if !want_four || pass == 2 {
            break;
        }
        match refit(pixels, indices) {
            Some((a, b)) => candidate = (pack_565(round(a)), pack_565(round(b))),
            None => break,
        }
    }
    let (_, c0, c1, indices) = best;
    let mut block = [0u8; 8];
    block[..2].copy_from_slice(&c0.to_le_bytes());
    block[2..4].copy_from_slice(&c1.to_le_bytes());
    block[4..].copy_from_slice(&indices.to_le_bytes());
    block
}

/// Encode sixteen values as one BC4 block, trying both the eight-step
/// mode and the six-step mode that keeps exact 0 and 255.
fn encode_channel(values: &[u8; 16]) -> [u8; 8] {
    let (mut low, mut high) = (255u8, 0u8);
    let (mut inner_low, mut inner_high) = (255u8, 0u8);
    for value in values {
        low = low.min(*value);
        high = high.max(*value);
        if *value != 0 && *value != 255 {
            inner_low = inner_low.min(*value);
            inner_high = inner_high.max(*value);
        }
    }
    let attempt = |a0: u8, a1: u8| -> (u32, u64) {
        let palette = bc4_palette(a0, a1);
        let (mut bits, mut total) = (0u64, 0u32);
        for (texel, value) in values.iter().enumerate() {
            let (mut best, mut least) = (0u64, u32::MAX);
            for (index, entry) in palette.iter().enumerate() {
                let error = u32::from(value.abs_diff(*entry)).pow(2);
                if error < least {
                    least = error;
                    best = index as u64;
                }
            }
            bits |= best << (texel * 3);
            total += least;
        }
        (total, bits)
    };
    let mut choice = (high, low, attempt(high, low));
    if high == low {
        choice = (high, low, (0, 0));
    } else if (low == 0 || high == 255) && inner_low <= inner_high {
        // Endpoints in ascending order select the mode with 0 and 255.
        let other = attempt(inner_low, inner_high);
        if other.0 < choice.2.0 {
            choice = (inner_low, inner_high, other);
        }
    }
    let (a0, a1, (_, bits)) = choice;
    let mut block = [a0, a1, 0, 0, 0, 0, 0, 0];
    block[2..].copy_from_slice(&bits.to_le_bytes()[..6]);
    block
}

/// Run `per_block` over every 4×4 block of an image and collect the bytes.
fn encode_blocks<const N: usize>(
    image: &Image,
    per_block: impl Fn(&[[u8; 4]; 16]) -> [u8; N],
) -> Vec<u8> {
    let (across, down) = (
        image.width().div_ceil(4) as usize,
        image.height().div_ceil(4) as usize,
    );
    let mut out = Vec::with_capacity(across * down * N);
    for block_y in 0..down {
        for block_x in 0..across {
            out.extend_from_slice(&per_block(&fetch(image, block_x, block_y)));
        }
    }
    out
}

/// Compress to BC1. Any 8-bit format is accepted (it is widened to RGBA
/// first). Pixels with alpha below 128 become transparent, using the
/// format's one-bit punch-through mode for the blocks that need it.
///
/// # Errors
///
/// [`Error::PixelFormat`] for 16-bit and float images.
pub fn encode_bc1(image: &Image) -> Result<Vec<u8>, Error> {
    require_8bit(image, "BC1 encoding")?;
    let image = crate::ops::convert(image, PixelFormat::Rgba8, image.is_srgb());
    let fit = SingleColour::new();
    Ok(encode_blocks(&image, |pixels| {
        let mut clear = [false; 16];
        for (flag, pixel) in clear.iter_mut().zip(pixels) {
            *flag = pixel[3] < 128;
        }
        encode_colour(pixels, clear.contains(&true).then_some(&clear), &fit)
    }))
}

/// Compress to BC3: BC1 colour with a separately interpolated alpha
/// channel.
///
/// # Errors
///
/// [`Error::PixelFormat`] for 16-bit and float images.
pub fn encode_bc3(image: &Image) -> Result<Vec<u8>, Error> {
    require_8bit(image, "BC3 encoding")?;
    let image = crate::ops::convert(image, PixelFormat::Rgba8, image.is_srgb());
    let fit = SingleColour::new();
    Ok(encode_blocks(&image, |pixels| {
        let mut block = [0u8; 16];
        block[..8].copy_from_slice(&encode_channel(&pixels.map(|pixel| pixel[3])));
        block[8..].copy_from_slice(&encode_colour(pixels, None, &fit));
        block
    }))
}

/// Compress one stored channel (0 to 3) to BC4.
///
/// # Errors
///
/// [`Error::PixelFormat`] for 16-bit and float images, and
/// [`Error::OutOfBounds`] for a channel the format does not have.
pub fn encode_bc4(image: &Image, channel: usize) -> Result<Vec<u8>, Error> {
    require_8bit(image, "BC4 encoding")?;
    if channel >= image.format().channels() {
        return Err(Error::OutOfBounds);
    }
    Ok(encode_blocks(image, |pixels| {
        encode_channel(&pixels.map(|pixel| pixel[channel]))
    }))
}

/// Compress the first two stored channels to BC5 — the usual home of a
/// tangent-space normal map's X and Y.
///
/// # Errors
///
/// [`Error::PixelFormat`] for 16-bit, float and one-channel images.
pub fn encode_bc5(image: &Image) -> Result<Vec<u8>, Error> {
    require_8bit(image, "BC5 encoding")?;
    if image.format().channels() < 2 {
        return Err(Error::PixelFormat {
            format: image.format(),
            operation: "BC5 encoding",
        });
    }
    Ok(encode_blocks(image, |pixels| {
        let mut block = [0u8; 16];
        block[..8].copy_from_slice(&encode_channel(&pixels.map(|pixel| pixel[0])));
        block[8..].copy_from_slice(&encode_channel(&pixels.map(|pixel| pixel[1])));
        block
    }))
}

/// Compress a mip chain (largest first) into a one-layer texture of
/// `format`: BC1, BC3, BC4 (first channel) or BC5.
///
/// # Errors
///
/// What the format's encoder reports; [`Error::Unsupported`] for BC2 and
/// BC7, which this crate does not encode; [`Error::ZeroExtent`] for an
/// empty chain.
pub fn compress_chain(mips: &[Image], format: TextureFormat) -> Result<Texture, Error> {
    let first = mips.first().ok_or(Error::ZeroExtent {
        width: 0,
        height: 0,
    })?;
    let mut surfaces = Vec::with_capacity(mips.len());
    for mip in mips {
        let data = match format {
            TextureFormat::Bc1 => encode_bc1(mip)?,
            TextureFormat::Bc3 => encode_bc3(mip)?,
            TextureFormat::Bc4 => encode_bc4(mip, 0)?,
            TextureFormat::Bc5 => encode_bc5(mip)?,
            TextureFormat::Pixels(_) => mip.data().to_vec(),
            TextureFormat::Bc2 | TextureFormat::Bc7 => {
                return Err(Error::Unsupported {
                    format: crate::FileFormat::Dds,
                    what: "encoding BC2 or BC7",
                });
            }
        };
        surfaces.push(Surface {
            width: mip.width(),
            height: mip.height(),
            data,
        });
    }
    let format = match format {
        TextureFormat::Pixels(_) => TextureFormat::Pixels(first.format()),
        other => other,
    };
    Ok(Texture {
        format,
        srgb: first.is_srgb() && !matches!(format, TextureFormat::Bc4 | TextureFormat::Bc5),
        width: first.width(),
        height: first.height(),
        layers: 1,
        cube: false,
        mip_levels: mips.len() as u32,
        surfaces,
    })
}
