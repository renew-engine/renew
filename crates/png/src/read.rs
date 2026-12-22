//! The full reader: every PNG the specification defines, in its own
//! sample layout.
//!
//! [`crate::decode::decode`] answers one question — "give me 8-bit RGBA" —
//! and refuses interlaced files and depths below eight. This module is the
//! reader without those refusals and without the narrowing:
//!
//! - every colour type at every legal depth: 1, 2, 4, 8 and 16 bits;
//! - Adam7 interlacing;
//! - palettes, with `tRNS` giving them an alpha channel;
//! - `tRNS` on greyscale and truecolour (one transparent shade or colour);
//! - 16-bit samples kept at 16 bits;
//! - `gAMA` and `sRGB` handed to the caller, not applied.
//!
//! The result is a [`Picture`] in the narrowest [`Layout`] that holds the
//! file exactly: greyscale stays one channel, sixteen bits stay sixteen.
//! Sub-byte greys are scaled to the full eight-bit range and palettes are
//! expanded to colour, because neither survives as a texture format.
//!
//! Sixteen-bit samples are returned **little-endian**, the order a GPU on
//! every supported target wants, not the big-endian order of the file.
//!
//! Refusals are the same named [`DecodeError`]s as the narrow decoder's:
//! every chunk's CRC is checked and every field is validated before it is
//! used to size anything.

// Sample arithmetic narrows on purpose, after masking or clamping; and a
// row of samples reads more clearly as `chunks_exact(n)` than as arrays.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::chunks_exact_to_as_chunks
)]

use crate::decode::DecodeError;
use crate::inflate::inflate_reserving;

/// How the samples of a [`Picture`] are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Layout {
    /// One 8-bit grey sample per pixel.
    Grey8,
    /// Grey then alpha, 8 bits each.
    GreyAlpha8,
    /// Red, green, blue, 8 bits each.
    Rgb8,
    /// Red, green, blue, alpha, 8 bits each.
    Rgba8,
    /// One 16-bit grey sample per pixel.
    Grey16,
    /// Grey then alpha, 16 bits each.
    GreyAlpha16,
    /// Red, green, blue, 16 bits each.
    Rgb16,
    /// Red, green, blue, alpha, 16 bits each.
    Rgba16,
}

impl Layout {
    /// Samples per pixel.
    #[must_use]
    pub const fn channels(self) -> usize {
        match self {
            Self::Grey8 | Self::Grey16 => 1,
            Self::GreyAlpha8 | Self::GreyAlpha16 => 2,
            Self::Rgb8 | Self::Rgb16 => 3,
            Self::Rgba8 | Self::Rgba16 => 4,
        }
    }

    /// Bytes per sample: one or two.
    #[must_use]
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::Grey8 | Self::GreyAlpha8 | Self::Rgb8 | Self::Rgba8 => 1,
            Self::Grey16 | Self::GreyAlpha16 | Self::Rgb16 | Self::Rgba16 => 2,
        }
    }

    /// Bytes per pixel.
    #[must_use]
    pub const fn bytes_per_pixel(self) -> usize {
        self.channels() * self.bytes_per_sample()
    }
}

/// A decoded PNG in its own layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    /// Pixels across.
    pub width: u32,
    /// Pixels down.
    pub height: u32,
    /// How `data` is laid out.
    pub layout: Layout,
    /// `width * height * layout.bytes_per_pixel()` bytes, top row first;
    /// 16-bit samples little-endian.
    pub data: Vec<u8>,
    /// The `gAMA` chunk: the file's gamma times 100 000 (45 455 for the
    /// usual 1/2.2, 100 000 for linear samples). `None` when absent.
    pub gamma: Option<u32>,
    /// The `sRGB` chunk's rendering intent, 0 to 3. Its presence says the
    /// samples are sRGB-encoded.
    pub srgb_intent: Option<u8>,
    /// The `pHYs` chunk: pixels per unit across, pixels per unit down, and
    /// the unit — 1 for the metre, 0 when the two numbers give only the
    /// pixel aspect ratio. `None` when absent.
    pub pixel_density: Option<(u32, u32, u8)>,
    /// Whether the file was Adam7-interlaced.
    pub interlaced: bool,
    /// The bit depth the file stored: 1, 2, 4, 8 or 16.
    pub source_depth: u8,
    /// The colour type the file stored: 0, 2, 3, 4 or 6.
    pub source_colour: u8,
}

/// The most bytes the filtered stream or the output may occupy, whatever
/// the caller's [`Limits`].
const CEILING: usize = 1 << 30;

/// Caps [`read_with`] applies to the header, before anything is
/// decompressed or allocated on the header's say-so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The widest picture accepted, in pixels.
    pub max_width: u32,
    /// The tallest picture accepted, in pixels.
    pub max_height: u32,
    /// The most bytes [`Picture::data`] may occupy, in the picture's own
    /// [`Layout`]. The decompressed stream held while decoding is never
    /// larger than the picture plus two bytes per row, so the working
    /// memory of a read stays under about twice this plus the file's
    /// compressed data. Values above 1 GiB act as 1 GiB.
    pub max_bytes: usize,
}

impl Default for Limits {
    /// No cap on either side by itself, and 1 GiB.
    fn default() -> Self {
        Self {
            max_width: u32::MAX,
            max_height: u32::MAX,
            max_bytes: CEILING,
        }
    }
}

/// What a file's header chunks say, read without decompressing anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    /// Pixels across.
    pub width: u32,
    /// Pixels down.
    pub height: u32,
    /// The layout [`read`] returns the pixels in.
    pub layout: Layout,
    /// The `gAMA` chunk, as [`Picture::gamma`].
    pub gamma: Option<u32>,
    /// The `sRGB` chunk's rendering intent, as [`Picture::srgb_intent`].
    pub srgb_intent: Option<u8>,
    /// The `pHYs` chunk, as [`Picture::pixel_density`].
    pub pixel_density: Option<(u32, u32, u8)>,
    /// Whether the file is Adam7-interlaced.
    pub interlaced: bool,
    /// The bit depth the file stores: 1, 2, 4, 8 or 16.
    pub source_depth: u8,
    /// The colour type the file stores: 0, 2, 3, 4 or 6.
    pub source_colour: u8,
}

struct Header {
    width: usize,
    height: usize,
    depth: u8,
    colour: u8,
    interlaced: bool,
}

impl Header {
    const fn channels(&self) -> usize {
        match self.colour {
            0 | 3 => 1,
            2 => 3,
            4 => 2,
            _ => 4,
        }
    }

    /// Bytes one filtered row of `width` pixels occupies, without its
    /// filter byte.
    const fn row_bytes(&self, width: usize) -> usize {
        (width * self.channels() * self.depth as usize).div_ceil(8)
    }

    /// The distance the filters call "the pixel to the left".
    const fn filter_step(&self) -> usize {
        let bits = self.channels() * self.depth as usize;
        if bits < 8 { 1 } else { bits / 8 }
    }
}

/// Adam7: `(x0, y0, dx, dy)` for each of the seven passes.
const PASSES: [(usize, usize, usize, usize); 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

/// The chunks a read needs, gathered in one walk.
struct Chunks<'a> {
    header: Header,
    palette: &'a [u8],
    transparency: &'a [u8],
    /// Every `IDAT` body, joined; empty when only the headers were wanted.
    data: Vec<u8>,
    gamma: Option<u32>,
    srgb_intent: Option<u8>,
    pixel_density: Option<(u32, u32, u8)>,
}

/// Walk the chunks, checking each one's checksum. `IHDR` must come first,
/// as the specification requires, and is held to `limits` as soon as it is
/// read; the chunks that describe the pixels (`PLTE`, `tRNS`, `gAMA`,
/// `sRGB`) count only before the first `IDAT`, where they must stand. With
/// `headers_only` the walk stops at the first `IDAT`.
// One loop over the chunks with a branch per chunk type; apart, the
// branches would share every local through arguments.
#[allow(clippy::too_many_lines)]
fn walk<'a>(
    bytes: &'a [u8],
    limits: &Limits,
    headers_only: bool,
) -> Result<Chunks<'a>, DecodeError> {
    let signature = crate::SIGNATURE;
    if bytes.get(..signature.len()) != Some(&signature[..]) {
        return Err(DecodeError::NotAPng);
    }
    let mut header: Option<Header> = None;
    let mut palette: &[u8] = &[];
    let mut transparency: &[u8] = &[];
    let mut data: Vec<u8> = Vec::new();
    let mut seen_data = false;
    let mut gamma = None;
    let mut srgb_intent = None;
    let mut pixel_density = None;
    let mut ended = false;

    let mut at = signature.len();
    while let Some(head) = bytes.get(at..at + 8) {
        let declared = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let id = [head[4], head[5], head[6], head[7]];
        let body_at = at + 8;
        let available = bytes.len() - body_at;
        if declared.saturating_add(4) > available {
            return Err(DecodeError::ChunkOverruns {
                id,
                at,
                declared,
                available,
            });
        }
        let body = &bytes[body_at..body_at + declared];
        let tail = &bytes[body_at + declared..body_at + declared + 4];
        let stated = u32::from_be_bytes([tail[0], tail[1], tail[2], tail[3]]);
        let found = crate::checksum(id, body);
        if stated != found {
            return Err(DecodeError::BadChecksum {
                id,
                declared: stated,
                found,
            });
        }
        // Nothing but the header may come first: a reader that sized
        // anything from a chunk before it would be reading a decoy.
        if (header.is_none()) != (&id == b"IHDR") {
            return Err(DecodeError::BadHeader);
        }
        let early = !seen_data;
        match &id {
            b"IHDR" => {
                let read = read_header(body)?;
                if read.width as u64 > u64::from(limits.max_width)
                    || read.height as u64 > u64::from(limits.max_height)
                {
                    return Err(DecodeError::TooLarge {
                        width: read.width as u32,
                        height: read.height as u32,
                    });
                }
                header = Some(read);
            }
            b"PLTE" if early => palette = body,
            b"tRNS" if early => transparency = body,
            b"gAMA" if early => {
                if let Some(&[a, b, c, d]) = body.get(..4) {
                    gamma = Some(u32::from_be_bytes([a, b, c, d]));
                }
            }
            b"sRGB" if early => srgb_intent = body.first().copied(),
            b"pHYs" if early => {
                if let Some(&[x0, x1, x2, x3, y0, y1, y2, y3, unit]) = body.get(..9) {
                    let x = u32::from_be_bytes([x0, x1, x2, x3]);
                    let y = u32::from_be_bytes([y0, y1, y2, y3]);
                    pixel_density = Some((x, y, unit));
                }
            }
            b"IDAT" => {
                seen_data = true;
                if headers_only {
                    break;
                }
                data.extend_from_slice(body);
            }
            b"IEND" => {
                ended = true;
                break;
            }
            _ => {}
        }
        at = body_at + declared + 4;
    }

    let header = header.ok_or(DecodeError::BadHeader)?;
    if !ended && (!headers_only || !seen_data) {
        return Err(DecodeError::MissingEnd);
    }
    if !seen_data {
        return Err(DecodeError::NoImageData);
    }
    if header.colour == 3 && palette.len() < 3 {
        return Err(DecodeError::BadPalette {
            entries: 0,
            index: 0,
        });
    }
    Ok(Chunks {
        header,
        palette,
        transparency,
        data,
        gamma,
        srgb_intent,
        pixel_density,
    })
}

/// Read the header chunks of a PNG — everything before the first `IDAT` —
/// without decompressing anything: the picture's size and the layout
/// [`read`] would return it in.
///
/// # Errors
///
/// The structural refusals of [`read`] for the part of the file it reads:
/// [`DecodeError::NotAPng`], [`DecodeError::BadHeader`] (including a first
/// chunk that is not `IHDR`), a chunk that overruns the file or fails its
/// checksum, [`DecodeError::NoImageData`] when `IEND` comes before any
/// `IDAT`, and [`DecodeError::MissingEnd`] when the file ends first.
pub fn probe(bytes: &[u8]) -> Result<Probe, DecodeError> {
    let chunks = walk(bytes, &Limits::default(), true)?;
    let header = &chunks.header;
    Ok(Probe {
        width: header.width as u32,
        height: header.height as u32,
        layout: layout_of(header, !chunks.transparency.is_empty()),
        gamma: chunks.gamma,
        srgb_intent: chunks.srgb_intent,
        pixel_density: chunks.pixel_density,
        interlaced: header.interlaced,
        source_depth: header.depth,
        source_colour: header.colour,
    })
}

/// Read a PNG of any colour type, depth and interlacing, with the default
/// [`Limits`] (1 GiB of picture).
///
/// # Errors
///
/// Every way a file can fail to be a readable PNG, by name — see
/// [`DecodeError`]. [`DecodeError::UnsupportedDepth`] here means a depth
/// the specification does not allow for the colour type, and
/// [`DecodeError::BadHeader`] includes a first chunk that is not `IHDR`.
pub fn read(bytes: &[u8]) -> Result<Picture, DecodeError> {
    read_with(bytes, &Limits::default())
}

/// Read a PNG of any colour type, depth and interlacing, refusing — before
/// anything is decompressed — a picture past `limits`.
///
/// # Errors
///
/// As [`read`], plus [`DecodeError::TooLarge`] for a picture past
/// `limits`.
// One pass over the scanlines after the chunk walk; splitting it would
// only pass the same dozen locals around.
#[allow(clippy::too_many_lines)]
pub fn read_with(bytes: &[u8], limits: &Limits) -> Result<Picture, DecodeError> {
    let Chunks {
        header,
        palette,
        transparency,
        data,
        gamma,
        srgb_intent,
        pixel_density,
    } = walk(bytes, limits, false)?;
    let palette: &[[u8; 3]] = palette.as_chunks::<3>().0;

    let too_large = DecodeError::TooLarge {
        width: header.width as u32,
        height: header.height as u32,
    };
    let layout = layout_of(&header, !transparency.is_empty());
    let out_pixel = layout.bytes_per_pixel();
    let out_len = header
        .width
        .checked_mul(header.height)
        .and_then(|pixels| pixels.checked_mul(out_pixel))
        .filter(|total| *total <= CEILING.min(limits.max_bytes))
        .ok_or(too_large)?;

    // Each pass is a small image of its own: (width, height, x0, y0, dx, dy).
    let passes: Vec<(usize, usize, usize, usize, usize, usize)> = if header.interlaced {
        PASSES
            .iter()
            .map(|&(x0, y0, dx, dy)| {
                (
                    (header.width + dx - 1 - x0.min(header.width + dx - 1)) / dx,
                    (header.height + dy - 1 - y0.min(header.height + dy - 1)) / dy,
                    x0,
                    y0,
                    dx,
                    dy,
                )
            })
            .filter(|pass| pass.0 > 0 && pass.1 > 0)
            .collect()
    } else {
        vec![(header.width, header.height, 0, 0, 1, 1)]
    };
    let mut expected = 0usize;
    for pass in &passes {
        expected = (header.row_bytes(pass.0) + 1)
            .checked_mul(pass.1)
            .and_then(|bytes| bytes.checked_add(expected))
            .filter(|total| *total <= CEILING)
            .ok_or(too_large)?;
    }

    let mut raw = decompress(&data, expected)?;
    if raw.len() != expected {
        return Err(DecodeError::BadImageLength {
            expected,
            found: raw.len(),
        });
    }

    let mut out = vec![0u8; out_len];
    let mut line = vec![0u8; header.width * out_pixel];
    let step = header.filter_step();
    let mut offset = 0usize;
    for &(width, height, x0, y0, dx, dy) in &passes {
        let row_bytes = header.row_bytes(width);
        let stride = row_bytes + 1;
        let pass = &mut raw[offset..offset + stride * height];
        unfilter(pass, height, row_bytes, step, y0, dy)?;
        for row in 0..height {
            let samples = &pass[row * stride + 1..(row + 1) * stride];
            let y = y0 + row * dy;
            if dx == 1 {
                let target = &mut out[y * width * out_pixel..(y + 1) * width * out_pixel];
                expand(samples, &header, palette, transparency, target)?;
            } else {
                let target = &mut line[..width * out_pixel];
                expand(samples, &header, palette, transparency, target)?;
                for (index, pixel) in target.chunks_exact(out_pixel).enumerate() {
                    let to = (y * header.width + x0 + index * dx) * out_pixel;
                    out[to..to + out_pixel].copy_from_slice(pixel);
                }
            }
        }
        offset += stride * height;
    }

    Ok(Picture {
        width: header.width as u32,
        height: header.height as u32,
        layout,
        data: out,
        gamma,
        srgb_intent,
        pixel_density,
        interlaced: header.interlaced,
        source_depth: header.depth,
        source_colour: header.colour,
    })
}

fn read_header(body: &[u8]) -> Result<Header, DecodeError> {
    let Some(
        &[
            w0,
            w1,
            w2,
            w3,
            h0,
            h1,
            h2,
            h3,
            depth,
            colour,
            compression,
            filter,
            interlace,
        ],
    ) = body.get(..13)
    else {
        return Err(DecodeError::BadHeader);
    };
    let width = u32::from_be_bytes([w0, w1, w2, w3]);
    let height = u32::from_be_bytes([h0, h1, h2, h3]);
    if width == 0 || height == 0 {
        return Err(DecodeError::ZeroExtent { width, height });
    }
    if !matches!(colour, 0 | 2 | 3 | 4 | 6) {
        return Err(DecodeError::BadColourType { colour });
    }
    if compression != 0 || filter != 0 {
        return Err(DecodeError::BadMethod {
            compression,
            filter,
        });
    }
    if interlace > 1 {
        return Err(DecodeError::BadHeader);
    }
    let legal = match colour {
        0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
        3 => matches!(depth, 1 | 2 | 4 | 8),
        _ => matches!(depth, 8 | 16),
    };
    if !legal {
        return Err(DecodeError::UnsupportedDepth { depth, colour });
    }
    let (Ok(wide), Ok(tall)) = (usize::try_from(width), usize::try_from(height)) else {
        return Err(DecodeError::TooLarge { width, height });
    };
    // Eight bytes per pixel is the widest filtered row there is; if that
    // fits, every later product does.
    if wide
        .checked_mul(8)
        .and_then(|row| row.checked_mul(tall))
        .is_none()
    {
        return Err(DecodeError::TooLarge { width, height });
    }
    Ok(Header {
        width: wide,
        height: tall,
        depth,
        colour,
        interlaced: interlace == 1,
    })
}

const fn layout_of(header: &Header, transparency: bool) -> Layout {
    let wide = header.depth == 16;
    match (header.colour, transparency, wide) {
        (0, false, false) => Layout::Grey8,
        (0, false, true) => Layout::Grey16,
        (0, true, false) | (4, _, false) => Layout::GreyAlpha8,
        (0, true, true) | (4, _, true) => Layout::GreyAlpha16,
        (2, false, false) | (3, false, _) => Layout::Rgb8,
        (2, false, true) => Layout::Rgb16,
        (2, true, true) | (6, _, true) => Layout::Rgba16,
        _ => Layout::Rgba8,
    }
}

/// Strip the zlib wrapper and decompress to exactly `expected` bytes.
fn decompress(data: &[u8], expected: usize) -> Result<Vec<u8>, DecodeError> {
    let Some(&[first, second]) = data.get(..2) else {
        return Err(DecodeError::BadZlibHeader { header: [0, 0] });
    };
    let checked = ((u32::from(first) << 8) | u32::from(second)) % 31 == 0;
    if first & 0x0f != 8 || second & 0x20 != 0 || !checked {
        return Err(DecodeError::BadZlibHeader {
            header: [first, second],
        });
    }
    inflate_reserving(&data[2..], expected, expected)
        .map_err(|cause| DecodeError::Deflate { cause })
}

/// Undo the row filters of one pass in place. `first_row` and `row_step`
/// only name the row in an error.
fn unfilter(
    pass: &mut [u8],
    rows: usize,
    row_bytes: usize,
    step: usize,
    first_row: usize,
    row_step: usize,
) -> Result<(), DecodeError> {
    let stride = row_bytes + 1;
    for row in 0..rows {
        let (before, rest) = pass.split_at_mut(row * stride);
        let filter = rest[0];
        let line = &mut rest[1..stride];
        let above: &[u8] = if row > 0 {
            &before[(row - 1) * stride + 1..]
        } else {
            &[]
        };
        let up = |at: usize| above.get(at).copied().unwrap_or(0);
        match filter {
            0 => {}
            1 => {
                for at in step..row_bytes {
                    line[at] = line[at].wrapping_add(line[at - step]);
                }
            }
            2 => {
                for (value, above) in line.iter_mut().zip(above) {
                    *value = value.wrapping_add(*above);
                }
            }
            3 => {
                for at in 0..row_bytes {
                    let left = if at >= step { line[at - step] } else { 0 };
                    line[at] = line[at].wrapping_add(left.midpoint(up(at)));
                }
            }
            4 => {
                for at in 0..row_bytes {
                    let (left, corner) = if at >= step {
                        (line[at - step], up(at - step))
                    } else {
                        (0, 0)
                    };
                    line[at] = line[at].wrapping_add(paeth(left, up(at), corner));
                }
            }
            other => {
                return Err(DecodeError::BadFilter {
                    filter: other,
                    row: first_row + row * row_step,
                });
            }
        }
    }
    Ok(())
}

/// The Paeth predictor: whichever neighbour is nearest their linear
/// estimate.
const fn paeth(left: u8, up: u8, corner: u8) -> u8 {
    let estimate = left as i16 + up as i16 - corner as i16;
    let to_left = (estimate - left as i16).abs();
    let to_up = (estimate - up as i16).abs();
    let to_corner = (estimate - corner as i16).abs();
    if to_left <= to_up && to_left <= to_corner {
        left
    } else if to_up <= to_corner {
        up
    } else {
        corner
    }
}

/// One row of file samples into one row of output pixels.
fn expand(
    samples: &[u8],
    header: &Header,
    palette: &[[u8; 3]],
    transparency: &[u8],
    out: &mut [u8],
) -> Result<(), DecodeError> {
    let depth = usize::from(header.depth);
    let has_key = !transparency.is_empty();
    // A `tRNS` value is written as sixteen bits whatever the depth.
    let key = |channel: usize| -> u16 {
        match transparency.get(channel * 2..channel * 2 + 2) {
            Some(pair) => u16::from_be_bytes([pair[0], pair[1]]),
            None => 0,
        }
    };
    let packed = |index: usize| -> u8 {
        let bit = index * depth;
        let byte = samples.get(bit / 8).copied().unwrap_or(0);
        (byte >> (8 - depth - bit % 8)) & ((1u16 << depth) - 1) as u8
    };
    match (header.colour, depth) {
        (0, 16) => {
            let width = if has_key { 4 } else { 2 };
            for (pixel, source) in out.chunks_exact_mut(width).zip(samples.chunks_exact(2)) {
                pixel[0] = source[1];
                pixel[1] = source[0];
                if has_key {
                    let clear = u16::from_be_bytes([source[0], source[1]]) == key(0);
                    let alpha = if clear { 0 } else { 0xFF };
                    pixel[2] = alpha;
                    pixel[3] = alpha;
                }
            }
        }
        (0, _) => {
            let scale = (255 / ((1u16 << depth) - 1)) as u8;
            let width = if has_key { 2 } else { 1 };
            for (index, pixel) in out.chunks_exact_mut(width).enumerate() {
                let value = if depth == 8 {
                    samples.get(index).copied().unwrap_or(0)
                } else {
                    packed(index)
                };
                pixel[0] = value * scale;
                if has_key {
                    pixel[1] = if u16::from(value) == key(0) { 0 } else { 255 };
                }
            }
        }
        (3, _) => {
            let width = if has_key { 4 } else { 3 };
            for (index, pixel) in out.chunks_exact_mut(width).enumerate() {
                let entry = usize::from(if depth == 8 {
                    samples.get(index).copied().unwrap_or(0)
                } else {
                    packed(index)
                });
                let colour = palette.get(entry).ok_or(DecodeError::BadPalette {
                    entries: palette.len(),
                    index: entry,
                })?;
                pixel[..3].copy_from_slice(colour);
                if has_key {
                    pixel[3] = transparency.get(entry).copied().unwrap_or(255);
                }
            }
        }
        (2, 8) if has_key => {
            for (pixel, source) in out.chunks_exact_mut(4).zip(samples.chunks_exact(3)) {
                pixel[..3].copy_from_slice(source);
                let clear = (0..3).all(|c| u16::from(source[c]) == key(c));
                pixel[3] = if clear { 0 } else { 255 };
            }
        }
        (2, 16) if has_key => {
            for (pixel, source) in out.chunks_exact_mut(8).zip(samples.chunks_exact(6)) {
                let mut clear = true;
                for channel in 0..3 {
                    let (high, low) = (source[channel * 2], source[channel * 2 + 1]);
                    pixel[channel * 2] = low;
                    pixel[channel * 2 + 1] = high;
                    clear &= u16::from_be_bytes([high, low]) == key(channel);
                }
                let alpha = if clear { 0 } else { 0xFF };
                pixel[6] = alpha;
                pixel[7] = alpha;
            }
        }
        (_, 16) => {
            // Same channels, bytes swapped to little-endian.
            for (pair, source) in out.chunks_exact_mut(2).zip(samples.chunks_exact(2)) {
                pair[0] = source[1];
                pair[1] = source[0];
            }
        }
        _ => {
            let count = out.len().min(samples.len());
            out[..count].copy_from_slice(&samples[..count]);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(id: [u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&u32::try_from(body.len()).unwrap_or(0).to_be_bytes());
        out.extend_from_slice(&id);
        out.extend_from_slice(body);
        out.extend_from_slice(&crate::checksum(id, body).to_be_bytes());
        out
    }

    /// A PNG from header fields, optional chunks and the unfiltered
    /// scanline bytes of each pass.
    fn file(
        width: u32,
        height: u32,
        fields: [u8; 5],
        extra: &[([u8; 4], Vec<u8>)],
        raw: &[u8],
    ) -> Vec<u8> {
        let mut header = Vec::new();
        header.extend_from_slice(&width.to_be_bytes());
        header.extend_from_slice(&height.to_be_bytes());
        header.extend_from_slice(&fields);
        let mut out = crate::SIGNATURE.to_vec();
        out.extend_from_slice(&chunk(*b"IHDR", &header));
        for (id, body) in extra {
            out.extend_from_slice(&chunk(*id, body));
        }
        out.extend_from_slice(&chunk(*b"IDAT", &crate::write::zlib(raw)));
        out.extend_from_slice(&chunk(*b"IEND", &[]));
        out
    }

    /// Pack `values` (one per pixel) at `depth` bits into filter-0 rows.
    fn packed_rows(values: &[u8], width: usize, depth: usize) -> Vec<u8> {
        let mut raw = Vec::new();
        for row in values.chunks(width) {
            raw.push(0);
            let mut bytes = vec![0u8; (row.len() * depth).div_ceil(8)];
            for (index, value) in row.iter().enumerate() {
                let bit = index * depth;
                bytes[bit / 8] |= value << (8 - depth - bit % 8);
            }
            raw.extend_from_slice(&bytes);
        }
        raw
    }

    #[test]
    fn sub_byte_greys_scale_to_eight_bits() {
        for (depth, scale) in [(1usize, 255u8), (2, 85), (4, 17)] {
            let (width, height) = (13usize, 5usize);
            let values: Vec<u8> = (0..width * height)
                .map(|at| (at * 7 % (1 << depth)) as u8)
                .collect();
            let png = file(
                13,
                5,
                [depth as u8, 0, 0, 0, 0],
                &[],
                &packed_rows(&values, width, depth),
            );
            let picture = read(&png).expect("decodes");
            assert_eq!(picture.layout, Layout::Grey8);
            assert_eq!(picture.source_depth, depth as u8);
            let want: Vec<u8> = values.iter().map(|value| value * scale).collect();
            assert_eq!(picture.data, want, "depth {depth}");
        }
    }

    #[test]
    fn palettes_expand_and_trns_gives_them_alpha() {
        let palette = vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
        let values: Vec<u8> = (0..6 * 4).map(|at| (at % 4) as u8).collect();
        for depth in [2usize, 4, 8] {
            let raw = packed_rows(&values, 6, depth);
            let opaque = file(
                6,
                4,
                [depth as u8, 3, 0, 0, 0],
                &[(*b"PLTE", palette.clone())],
                &raw,
            );
            let picture = read(&opaque).expect("decodes");
            assert_eq!(picture.layout, Layout::Rgb8);
            assert_eq!(&picture.data[..6], &[10, 20, 30, 40, 50, 60]);

            let clear = file(
                6,
                4,
                [depth as u8, 3, 0, 0, 0],
                &[(*b"PLTE", palette.clone()), (*b"tRNS", vec![0, 128])],
                &raw,
            );
            let picture = read(&clear).expect("decodes");
            assert_eq!(picture.layout, Layout::Rgba8);
            assert_eq!(
                &picture.data[..12],
                &[10, 20, 30, 0, 40, 50, 60, 128, 70, 80, 90, 255]
            );
        }
        // An index past the palette is refused by name.
        let short = file(
            6,
            4,
            [8, 3, 0, 0, 0],
            &[(*b"PLTE", vec![1, 2, 3])],
            &packed_rows(&values, 6, 8),
        );
        assert!(matches!(
            read(&short),
            Err(DecodeError::BadPalette {
                entries: 1,
                index: 1
            })
        ));
    }

    #[test]
    fn a_transparent_shade_or_colour_becomes_an_alpha_channel() {
        let grey = file(
            3,
            1,
            [8, 0, 0, 0, 0],
            &[(*b"tRNS", vec![0, 7])],
            &[0, 5, 7, 9],
        );
        let picture = read(&grey).expect("decodes");
        assert_eq!(picture.layout, Layout::GreyAlpha8);
        assert_eq!(picture.data, [5, 255, 7, 0, 9, 255]);

        let rgb16 = file(
            2,
            1,
            [16, 2, 0, 0, 0],
            &[(*b"tRNS", vec![1, 2, 3, 4, 5, 6])],
            &[0, 1, 2, 3, 4, 5, 6, 9, 9, 9, 9, 9, 9],
        );
        let picture = read(&rgb16).expect("decodes");
        assert_eq!(picture.layout, Layout::Rgba16);
        assert_eq!(
            picture.data,
            [2, 1, 4, 3, 6, 5, 0, 0, 9, 9, 9, 9, 9, 9, 255, 255],
            "samples are little-endian and the keyed pixel is clear"
        );
    }

    #[test]
    fn adam7_images_come_back_in_place() {
        for (width, height) in [(1usize, 1usize), (3, 2), (13, 11), (16, 16), (33, 9)] {
            let pixels: Vec<u8> = (0..width * height * 4)
                .map(|at| (at * 31 % 251) as u8)
                .collect();
            let mut raw = Vec::new();
            for (x0, y0, dx, dy) in PASSES {
                if x0 >= width || y0 >= height {
                    continue;
                }
                for y in (y0..height).step_by(dy) {
                    raw.push(0);
                    for x in (x0..width).step_by(dx) {
                        raw.extend_from_slice(&pixels[(y * width + x) * 4..][..4]);
                    }
                }
            }
            let png = file(width as u32, height as u32, [8, 6, 0, 0, 1], &[], &raw);
            let picture = read(&png).unwrap_or_else(|e| panic!("{width}x{height}: {e:?}"));
            assert!(picture.interlaced);
            assert_eq!(picture.data, pixels, "{width}x{height}");
            // The narrow decoder still refuses it by name.
            assert_eq!(crate::decode::decode(&png), Err(DecodeError::Interlaced));
        }
    }

    #[test]
    fn interlaced_packed_palette_images_decode() {
        let (width, height) = (11usize, 7usize);
        let values: Vec<u8> = (0..width * height).map(|at| (at % 2) as u8).collect();
        let mut raw = Vec::new();
        for (x0, y0, dx, dy) in PASSES {
            for y in (y0..height).step_by(dy) {
                let row: Vec<u8> = (x0..width)
                    .step_by(dx)
                    .map(|x| values[y * width + x])
                    .collect();
                raw.extend_from_slice(&packed_rows(&row, row.len(), 1));
            }
        }
        let png = file(
            11,
            7,
            [1, 3, 0, 0, 1],
            &[(*b"PLTE", vec![0, 0, 0, 255, 255, 255])],
            &raw,
        );
        let picture = read(&png).expect("decodes");
        let want: Vec<u8> = values.iter().flat_map(|value| [value * 255; 3]).collect();
        assert_eq!(picture.data, want);
    }

    #[test]
    fn the_wide_reader_agrees_with_the_narrow_one_and_survives_truncation() {
        let bytes: &[u8] =
            include_bytes!("../tests/fixtures/png_decode/dynamic-huffman-filtered.png");
        let narrow = crate::decode::decode(bytes).expect("decodes");
        let wide = read(bytes).expect("decodes");
        assert_eq!((wide.width, wide.height), (narrow.width, narrow.height));
        assert_eq!(wide.layout, Layout::Rgb8);
        for (rgb, rgba) in wide.data.chunks(3).zip(narrow.pixels.chunks(4)) {
            assert_eq!(rgb, &rgba[..3]);
        }
        for keep in (0..bytes.len()).step_by(bytes.len() / 60 + 1) {
            assert!(read(&bytes[..keep]).is_err(), "{keep} bytes decoded");
        }
        assert!(matches!(
            read(&file(1, 1, [4, 6, 0, 0, 0], &[], &[0; 5])),
            Err(DecodeError::UnsupportedDepth {
                depth: 4,
                colour: 6
            })
        ));
    }

    #[test]
    fn limits_bind_before_anything_is_decompressed_and_the_header_comes_first() {
        let values: Vec<u8> = (0..64 * 32).map(|at| (at % 7) as u8).collect();
        let png = file(64, 32, [8, 0, 0, 0, 0], &[], &packed_rows(&values, 64, 8));
        assert_eq!(read(&png).map(|p| p.layout), Ok(Layout::Grey8));
        // A stream that is not even zlib: a refusal by size must come
        // first, so nothing was inflated to reach it.
        let mut broken = file(64, 32, [8, 0, 0, 0, 0], &[], &[]);
        let idat = broken
            .windows(4)
            .position(|w| w == b"IDAT")
            .expect("an IDAT");
        broken[idat + 4] = 0;
        let refit = |bytes: &mut Vec<u8>| {
            // Repair the IDAT checksum after the edit.
            let length = u32::from_be_bytes([
                bytes[idat - 4],
                bytes[idat - 3],
                bytes[idat - 2],
                bytes[idat - 1],
            ]) as usize;
            let body = bytes[idat + 4..idat + 4 + length].to_vec();
            let crc = crate::checksum(*b"IDAT", &body).to_be_bytes();
            bytes[idat + 4 + length..idat + 8 + length].copy_from_slice(&crc);
        };
        refit(&mut broken);
        assert!(matches!(
            read(&broken),
            Err(DecodeError::BadZlibHeader { .. })
        ));
        for limits in [
            Limits {
                max_bytes: 64 * 32 - 1,
                ..Limits::default()
            },
            Limits {
                max_width: 63,
                ..Limits::default()
            },
            Limits {
                max_height: 31,
                ..Limits::default()
            },
        ] {
            assert_eq!(
                read_with(&broken, &limits),
                Err(DecodeError::TooLarge {
                    width: 64,
                    height: 32
                })
            );
        }
        let exact = Limits {
            max_width: 64,
            max_height: 32,
            max_bytes: 64 * 32,
        };
        assert!(read_with(&png, &exact).is_ok());
        let nothing = Limits {
            max_width: 0,
            max_height: 0,
            max_bytes: 0,
        };
        assert!(matches!(
            read_with(&png, &nothing),
            Err(DecodeError::TooLarge { .. })
        ));
        let everything = Limits {
            max_width: u32::MAX,
            max_height: u32::MAX,
            max_bytes: usize::MAX,
        };
        assert!(read_with(&png, &everything).is_ok());

        // A decoy chunk holding a small "header" before the real one is
        // refused, whatever it holds; so is a second header.
        let mut decoy = crate::SIGNATURE.to_vec();
        let mut small = Vec::new();
        small.extend_from_slice(&1u32.to_be_bytes());
        small.extend_from_slice(&1u32.to_be_bytes());
        small.extend_from_slice(&[8, 0, 0, 0, 0]);
        decoy.extend_from_slice(&chunk(*b"deCy", &small));
        decoy.extend_from_slice(&png[8..]);
        assert_eq!(read(&decoy), Err(DecodeError::BadHeader));
        assert_eq!(probe(&decoy), Err(DecodeError::BadHeader));
        let mut twice = png[..33].to_vec();
        twice.extend_from_slice(&png[8..]);
        assert_eq!(read(&twice), Err(DecodeError::BadHeader));

        // The probe reads the size and layout without the pixel data.
        let keyed = file(5, 3, [16, 0, 0, 0, 0], &[(*b"tRNS", vec![0, 1])], &[]);
        let header = probe(&keyed).expect("headers are whole");
        assert_eq!((header.width, header.height), (5, 3));
        assert_eq!(header.layout, Layout::GreyAlpha16);
        // A transparency key after the data does not count, in either.
        let mut late = png[..png.len() - 12].to_vec();
        late.extend_from_slice(&chunk(*b"tRNS", &[0, 1]));
        late.extend_from_slice(&chunk(*b"IEND", &[]));
        assert_eq!(read(&late).map(|p| p.layout), Ok(Layout::Grey8));
        assert_eq!(probe(&late).map(|p| p.layout), Ok(Layout::Grey8));
    }

    /// Valid framing around arbitrary header choices and scanline bytes:
    /// the checksum never rescues the reader here, so this is the path
    /// where a wrong length or index would show.
    #[test]
    fn arbitrary_headers_and_scanline_bytes_never_panic() {
        const KINDS: [(u8, u8, usize); 15] = [
            (0, 1, 1),
            (0, 2, 1),
            (0, 4, 1),
            (0, 8, 1),
            (0, 16, 1),
            (2, 8, 3),
            (2, 16, 3),
            (3, 1, 1),
            (3, 2, 1),
            (3, 4, 1),
            (3, 8, 1),
            (4, 8, 2),
            (4, 16, 2),
            (6, 8, 4),
            (6, 16, 4),
        ];
        let mut seed = 0x7f4a_7c15u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut decoded = 0;
        for _ in 0..4000 {
            let (width, height) = (1 + next() as usize % 20, 1 + next() as usize % 12);
            let (colour, depth, channels) = KINDS[next() as usize % KINDS.len()];
            let interlaced = next() % 2 == 1;
            // The length of every filtered row, pass by pass.
            let row = |pixels: usize| (pixels * channels * usize::from(depth)).div_ceil(8) + 1;
            let mut rows: Vec<usize> = Vec::new();
            if interlaced {
                for (x0, y0, dx, dy) in PASSES {
                    let across = (width + dx - 1 - x0) / dx;
                    let down = (height + dy - 1 - y0) / dy;
                    if across > 0 {
                        rows.extend(std::iter::repeat_n(row(across), down));
                    }
                }
            } else {
                rows.extend(std::iter::repeat_n(row(width), height));
            }
            // Usually well-formed rows of arbitrary samples behind a valid
            // filter byte; sometimes an undefined filter, sometimes a
            // stream of the wrong length altogether.
            let mut raw: Vec<u8> = Vec::new();
            if next() % 8 == 0 {
                raw = (0..next() as usize % 600).map(|_| next() as u8).collect();
            } else {
                for length in rows {
                    raw.push(if next() % 64 == 0 {
                        5 + (next() % 250) as u8
                    } else {
                        (next() % 5) as u8
                    });
                    raw.extend((1..length).map(|_| next() as u8));
                }
            }
            let mut extra = Vec::new();
            if colour == 3 || next() % 4 == 0 {
                let entries = 1 + next() as usize % 40;
                extra.push((*b"PLTE", (0..entries * 3).map(|_| next() as u8).collect()));
            }
            if next() % 2 == 0 {
                extra.push((
                    *b"tRNS",
                    (0..next() as usize % 9).map(|_| next() as u8).collect(),
                ));
            }
            let fields = [depth, colour, 0, 0, u8::from(interlaced)];
            let png = file(width as u32, height as u32, fields, &extra, &raw);
            if let Ok(picture) = read(&png) {
                decoded += 1;
                assert_eq!(
                    picture.data.len(),
                    width * height * picture.layout.bytes_per_pixel()
                );
            }
        }
        assert!(
            decoded > 300,
            "only {decoded} of the files decoded; the test is not reaching the pixel paths"
        );
    }

    /// A grey 8-bit file of the given extent with `extra` chunks before the data.
    fn grey(width: u32, height: u32, extra: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
        let raw = vec![0u8; (width as usize + 1) * height as usize];
        file(width, height, [8, 0, 0, 0, 0], extra, &raw)
    }

    #[test]
    fn a_flipped_body_byte_names_the_chunk_whose_checksum_failed() {
        let mut png = grey(2, 2, &[]);
        let ihdr = png.windows(4).position(|w| w == b"IHDR").expect("IHDR");
        png[ihdr + 4] ^= 1;
        assert!(matches!(
            read(&png),
            Err(DecodeError::BadChecksum { id, .. }) if id == *b"IHDR"
        ));
    }

    #[test]
    fn density_and_gamma_chunks_are_reported_and_short_ones_ignored() {
        let mut density = Vec::new();
        density.extend_from_slice(&2835u32.to_be_bytes());
        density.extend_from_slice(&5670u32.to_be_bytes());
        density.push(1);
        let png = grey(
            2,
            2,
            &[
                (*b"pHYs", density.clone()),
                (*b"gAMA", 45455u32.to_be_bytes().to_vec()),
                (*b"sRGB", vec![2]),
            ],
        );
        let picture = read(&png).expect("decodes");
        assert_eq!(picture.pixel_density, Some((2835, 5670, 1)));
        assert_eq!(picture.gamma, Some(45455));
        assert_eq!(picture.srgb_intent, Some(2));
        let found = probe(&png).expect("probes");
        assert_eq!(found.pixel_density, Some((2835, 5670, 1)));

        let short = grey(
            2,
            2,
            &[(*b"pHYs", density[..8].to_vec()), (*b"gAMA", vec![0, 1])],
        );
        let picture = read(&short).expect("decodes");
        assert_eq!(picture.pixel_density, None);
        assert_eq!(picture.gamma, None);
    }

    fn header_body(width: u32, height: u32, fields: [u8; 5]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&width.to_be_bytes());
        body.extend_from_slice(&height.to_be_bytes());
        body.extend_from_slice(&fields);
        body
    }

    /// A file whose header chunk body is `ihdr` and whose data chunk body is `idat`.
    fn with_chunks(ihdr: &[u8], idat: Option<&[u8]>, end: bool) -> Vec<u8> {
        let mut out = crate::SIGNATURE.to_vec();
        out.extend_from_slice(&chunk(*b"IHDR", ihdr));
        if let Some(idat) = idat {
            out.extend_from_slice(&chunk(*b"IDAT", idat));
        }
        if end {
            out.extend_from_slice(&chunk(*b"IEND", &[]));
        }
        out
    }

    #[test]
    fn a_file_without_its_end_or_its_data_is_refused() {
        let header = header_body(2, 2, [8, 0, 0, 0, 0]);
        let data = crate::write::zlib(&[0; 6]);
        let no_end = with_chunks(&header, Some(&data), false);
        assert_eq!(read(&no_end), Err(DecodeError::MissingEnd));
        assert!(probe(&no_end).is_ok(), "a probe stops at the data");
        let no_data = with_chunks(&header, None, true);
        assert_eq!(read(&no_data), Err(DecodeError::NoImageData));
    }

    #[test]
    fn a_palette_image_without_a_palette_is_refused() {
        let png = file(2, 2, [8, 3, 0, 0, 0], &[], &[0; 6]);
        assert_eq!(
            read(&png),
            Err(DecodeError::BadPalette {
                entries: 0,
                index: 0
            })
        );
    }

    #[test]
    fn every_malformed_header_is_named() {
        let broken =
            |body: &[u8]| read(&with_chunks(body, Some(&crate::write::zlib(&[0; 8])), true));
        assert_eq!(
            broken(&[0; 12]),
            Err(DecodeError::BadHeader),
            "twelve bytes is not a header"
        );
        assert_eq!(
            broken(&header_body(0, 4, [8, 0, 0, 0, 0])),
            Err(DecodeError::ZeroExtent {
                width: 0,
                height: 4
            })
        );
        assert_eq!(
            broken(&header_body(4, 4, [8, 5, 0, 0, 0])),
            Err(DecodeError::BadColourType { colour: 5 })
        );
        for (compression, filter) in [(1, 0), (0, 1)] {
            assert_eq!(
                broken(&header_body(4, 4, [8, 0, compression, filter, 0])),
                Err(DecodeError::BadMethod {
                    compression,
                    filter
                })
            );
        }
        assert_eq!(
            broken(&header_body(4, 4, [8, 0, 0, 0, 2])),
            Err(DecodeError::BadHeader),
            "interlace method 2 does not exist"
        );
        assert_eq!(
            broken(&header_body(4, 4, [16, 3, 0, 0, 0])),
            Err(DecodeError::UnsupportedDepth {
                depth: 16,
                colour: 3
            })
        );
        assert_eq!(
            broken(&header_body(u32::MAX, u32::MAX, [8, 0, 0, 0, 0])),
            Err(DecodeError::TooLarge {
                width: u32::MAX,
                height: u32::MAX
            }),
            "a product no machine word holds"
        );
    }

    #[test]
    fn image_data_too_short_for_a_zlib_header_is_refused() {
        let png = with_chunks(&header_body(2, 2, [8, 0, 0, 0, 0]), Some(&[0x78]), true);
        assert_eq!(
            read(&png),
            Err(DecodeError::BadZlibHeader { header: [0, 0] })
        );
    }
}
