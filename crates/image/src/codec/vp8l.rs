//! WebP lossless (VP8L): prefix-coded ARGB with backward references, a
//! colour cache and four reversible transforms.

use super::{FileFormat, Limits};
use crate::image::try_capacity;
use crate::{Error, PixelFormat};

const fn malformed(what: &'static str) -> Error {
    Error::Malformed {
        format: FileFormat::WebP,
        what,
    }
}

/// Reads bits least-significant first.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u64,
    count: u32,
}

impl<'a> Bits<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            acc: 0,
            count: 0,
        }
    }

    /// Whether more bits have been consumed than the data holds.
    fn starved(&self) -> bool {
        self.pos * 8 - self.count as usize > self.data.len() * 8
    }

    #[inline]
    fn fill(&mut self) {
        while self.count <= 56 {
            let byte = self.data.get(self.pos).copied().unwrap_or(0);
            self.pos += 1;
            self.acc |= u64::from(byte) << self.count;
            self.count += 8;
        }
    }

    /// The next `count` bits (0..=32).
    #[inline]
    fn read(&mut self, count: u32) -> u32 {
        if count == 0 {
            return 0;
        }
        if self.count < count {
            self.fill();
        }
        let value = (self.acc & ((1u64 << count) - 1)) as u32;
        self.acc >>= count;
        self.count -= count;
        value
    }

    #[inline]
    fn bit(&mut self) -> bool {
        self.read(1) == 1
    }
}

/// A canonical prefix code.
struct Code {
    /// Indexed by the next eight bits: `(length << 16) | symbol`, zero when
    /// the code is longer.
    fast: Vec<u32>,
    /// How many codes there are of each length.
    per_length: [u16; 16],
    /// Symbols in canonical order.
    symbols: Vec<u16>,
    /// The symbol of a code with one symbol, which costs no bits.
    only: Option<u16>,
}

impl Code {
    fn from_lengths(lengths: &[u8]) -> Result<Self, Error> {
        let mut per_length = [0u16; 16];
        for length in lengths {
            per_length[usize::from(*length & 15)] += 1;
        }
        per_length[0] = 0;
        let used: u32 = per_length.iter().map(|count| u32::from(*count)).sum();
        let mut code = Self {
            fast: Vec::new(),
            per_length,
            symbols: Vec::with_capacity(used as usize),
            only: None,
        };
        if used == 0 {
            return Err(malformed("a prefix code with no symbols"));
        }
        if used == 1 {
            code.only = lengths
                .iter()
                .position(|length| *length != 0)
                .map(|at| at as u16);
            return Ok(code);
        }
        // The lengths must fill the code space exactly.
        let mut space = 1i64;
        for count in &per_length[1..] {
            space = space * 2 - i64::from(*count);
        }
        if space != 0 {
            return Err(malformed("prefix code lengths"));
        }
        let mut offsets = [0u16; 17];
        for length in 1..16 {
            offsets[length + 1] = offsets[length] + per_length[length];
        }
        code.symbols = vec![0; used as usize];
        code.fast = vec![0; 256];
        let mut next = [0u32; 16];
        let mut first = 0u32;
        for (length, slot) in next.iter_mut().enumerate().skip(1) {
            *slot = first;
            first = (first + u32::from(per_length[length])) << 1;
        }
        for (symbol, length) in lengths.iter().enumerate() {
            let length = usize::from(*length);
            if length == 0 {
                continue;
            }
            code.symbols[usize::from(offsets[length])] = symbol as u16;
            offsets[length] += 1;
            let value = next[length];
            next[length] += 1;
            if length <= 8 {
                // Codes arrive most significant bit first in a stream read
                // least significant first, so the table is bit-reversed.
                let reversed = (value.reverse_bits() >> (32 - length)) as usize;
                let mut at = reversed;
                while at < 256 {
                    code.fast[at] = ((length as u32) << 16) | symbol as u32;
                    at += 1 << length;
                }
            }
        }
        Ok(code)
    }

    #[inline]
    fn read(&self, bits: &mut Bits<'_>) -> u16 {
        if let Some(symbol) = self.only {
            return symbol;
        }
        if bits.count < 16 {
            bits.fill();
        }
        let entry = self.fast[(bits.acc & 255) as usize];
        if entry != 0 {
            let length = entry >> 16;
            bits.acc >>= length;
            bits.count -= length;
            return entry as u16;
        }
        // Longer codes: walk the canonical ranges one bit at a time.
        let (mut value, mut first, mut index) = (0i32, 0i32, 0i32);
        for length in 1..16 {
            value |= bits.read(1) as i32;
            let count = i32::from(self.per_length[length]);
            if value - count < first {
                return self
                    .symbols
                    .get((index + value - first) as usize)
                    .copied()
                    .unwrap_or(0);
            }
            index += count;
            first = (first + count) << 1;
            value <<= 1;
        }
        0
    }
}

/// The order the code-length code's own lengths are stored in.
const LENGTH_ORDER: [usize; 19] = [
    17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
];

fn read_code(bits: &mut Bits<'_>, alphabet: usize) -> Result<Code, Error> {
    let mut lengths = vec![0u8; alphabet];
    if bits.bit() {
        // A simple code: one or two symbols named outright.
        let two = bits.bit();
        let width = if bits.bit() { 8 } else { 1 };
        let first = bits.read(width) as usize;
        *lengths
            .get_mut(first)
            .ok_or(malformed("prefix code symbol"))? = 1;
        if two {
            let second = bits.read(8) as usize;
            *lengths
                .get_mut(second)
                .ok_or(malformed("prefix code symbol"))? = 1;
        }
    } else {
        let mut meta = [0u8; 19];
        let count = 4 + bits.read(4) as usize;
        for slot in LENGTH_ORDER.iter().take(count) {
            meta[*slot] = bits.read(3) as u8;
        }
        let meta = Code::from_lengths(&meta)?;
        let mut budget = if bits.bit() {
            let width = 2 + 2 * bits.read(3);
            2 + bits.read(width) as usize
        } else {
            alphabet
        };
        if budget > alphabet {
            return Err(malformed("prefix code symbol count"));
        }
        let mut previous = 8u8;
        let mut at = 0;
        while at < alphabet && budget > 0 {
            budget -= 1;
            let symbol = meta.read(bits);
            let (value, repeat) = match symbol {
                0..=15 => {
                    if symbol != 0 {
                        previous = symbol as u8;
                    }
                    (symbol as u8, 1)
                }
                16 => (previous, 3 + bits.read(2) as usize),
                17 => (0, 3 + bits.read(3) as usize),
                _ => (0, 11 + bits.read(7) as usize),
            };
            let run = lengths
                .get_mut(at..at + repeat)
                .ok_or(malformed("prefix code run"))?;
            run.fill(value);
            at += repeat;
        }
    }
    if bits.starved() {
        return Err(Error::Truncated {
            format: FileFormat::WebP,
            at: bits.data.len(),
        });
    }
    Code::from_lengths(&lengths)
}

/// The five codes of one prefix group.
struct Group {
    green: Code,
    red: Code,
    blue: Code,
    alpha: Code,
    distance: Code,
}

impl Group {
    /// The heap and inline bytes the group occupies.
    fn bytes(&self) -> usize {
        [
            &self.green,
            &self.red,
            &self.blue,
            &self.alpha,
            &self.distance,
        ]
        .iter()
        .map(|code| size_of::<Code>() + code.fast.len() * 4 + code.symbols.len() * 2)
        .sum()
    }
}

/// Short distances name nearby pixels: `(dx, dy)` for codes 1 to 120,
/// meaning `dx + dy * width` pixels back. Transcribed (numbers only) from
/// the distance map of the WebP lossless bitstream specification, RFC 9649
/// ("WebP Image Format"), in its section on LZ77 backward references,
/// where it is listed as `(xi, yi)` pairs.
const NEAR: [(i8, i8); 120] = [
    (0, 1),
    (1, 0),
    (1, 1),
    (-1, 1),
    (0, 2),
    (2, 0),
    (1, 2),
    (-1, 2),
    (2, 1),
    (-2, 1),
    (2, 2),
    (-2, 2),
    (0, 3),
    (3, 0),
    (1, 3),
    (-1, 3),
    (3, 1),
    (-3, 1),
    (2, 3),
    (-2, 3),
    (3, 2),
    (-3, 2),
    (0, 4),
    (4, 0),
    (1, 4),
    (-1, 4),
    (4, 1),
    (-4, 1),
    (3, 3),
    (-3, 3),
    (2, 4),
    (-2, 4),
    (4, 2),
    (-4, 2),
    (0, 5),
    (3, 4),
    (-3, 4),
    (4, 3),
    (-4, 3),
    (5, 0),
    (1, 5),
    (-1, 5),
    (5, 1),
    (-5, 1),
    (2, 5),
    (-2, 5),
    (5, 2),
    (-5, 2),
    (4, 4),
    (-4, 4),
    (3, 5),
    (-3, 5),
    (5, 3),
    (-5, 3),
    (0, 6),
    (6, 0),
    (1, 6),
    (-1, 6),
    (6, 1),
    (-6, 1),
    (2, 6),
    (-2, 6),
    (6, 2),
    (-6, 2),
    (4, 5),
    (-4, 5),
    (5, 4),
    (-5, 4),
    (3, 6),
    (-3, 6),
    (6, 3),
    (-6, 3),
    (0, 7),
    (7, 0),
    (1, 7),
    (-1, 7),
    (5, 5),
    (-5, 5),
    (7, 1),
    (-7, 1),
    (4, 6),
    (-4, 6),
    (6, 4),
    (-6, 4),
    (2, 7),
    (-2, 7),
    (7, 2),
    (-7, 2),
    (3, 7),
    (-3, 7),
    (7, 3),
    (-7, 3),
    (5, 6),
    (-5, 6),
    (6, 5),
    (-6, 5),
    (8, 0),
    (4, 7),
    (-4, 7),
    (7, 4),
    (-7, 4),
    (8, 1),
    (8, 2),
    (6, 6),
    (-6, 6),
    (8, 3),
    (5, 7),
    (-5, 7),
    (7, 5),
    (-7, 5),
    (8, 4),
    (6, 7),
    (-6, 7),
    (7, 6),
    (-7, 6),
    (8, 5),
    (7, 7),
    (-7, 7),
    (8, 6),
    (8, 7),
];

/// A length or distance from its prefix symbol and extra bits.
fn prefixed(bits: &mut Bits<'_>, symbol: u32) -> usize {
    if symbol < 4 {
        return symbol as usize + 1;
    }
    let extra = (symbol - 2) >> 1;
    let offset = (2 + (symbol & 1)) << extra;
    (offset + bits.read(extra)) as usize + 1
}

/// Decode one entropy-coded image of `width` × `height` ARGB pixels. Only
/// the main image (`top`) may carry a meta prefix image.
fn decode_pixels(
    bits: &mut Bits<'_>,
    width: usize,
    height: usize,
    top: bool,
    budget: usize,
) -> Result<Vec<u32>, Error> {
    let cache_bits = if bits.bit() { bits.read(4) } else { 0 };
    if cache_bits > 11 {
        return Err(malformed("colour cache size"));
    }
    let mut cache = vec![0u32; if cache_bits > 0 { 1 << cache_bits } else { 0 }];

    let (mut meta_bits, mut meta_width, mut meta) = (0u32, 0usize, Vec::new());
    let mut group_count = 1usize;
    if top && bits.bit() {
        meta_bits = bits.read(3) + 2;
        meta_width = width.div_ceil(1 << meta_bits);
        meta = decode_pixels(
            bits,
            meta_width,
            height.div_ceil(1 << meta_bits),
            false,
            budget,
        )?;
        for entry in &mut meta {
            *entry = (*entry >> 8) & 0xFFFF;
            group_count = group_count.max(*entry as usize + 1);
        }
    }
    // A stream may name up to 65536 groups of five codes each; what they
    // occupy counts against the caller's memory limit like pixels do.
    let mut groups = Vec::new();
    let mut retained = 0usize;
    for _ in 0..group_count {
        let group = Group {
            green: read_code(bits, 256 + 24 + cache.len())?,
            red: read_code(bits, 256)?,
            blue: read_code(bits, 256)?,
            alpha: read_code(bits, 256)?,
            distance: read_code(bits, 40)?,
        };
        retained += group.bytes();
        if retained > budget {
            return Err(Error::TooLarge {
                width: width as u32,
                height: height as u32,
            });
        }
        groups.push(group);
    }

    let total = width * height;
    let mut pixels: Vec<u32> = try_capacity(total, width as u32, height as u32)?;
    let remember = |cache: &mut [u32], pixel: u32| {
        if cache_bits > 0 {
            cache[(pixel.wrapping_mul(0x1E35_A7BD) >> (32 - cache_bits)) as usize] = pixel;
        }
    };
    while pixels.len() < total {
        let (x, y) = (pixels.len() % width, pixels.len() / width);
        let group = if meta.is_empty() {
            &groups[0]
        } else {
            let index = meta[(y >> meta_bits) * meta_width + (x >> meta_bits)] as usize;
            &groups[index]
        };
        let symbol = u32::from(group.green.read(bits));
        if symbol < 256 {
            let red = u32::from(group.red.read(bits));
            let blue = u32::from(group.blue.read(bits));
            let alpha = u32::from(group.alpha.read(bits));
            let pixel = (alpha << 24) | (red << 16) | (symbol << 8) | blue;
            remember(&mut cache, pixel);
            pixels.push(pixel);
        } else if symbol < 256 + 24 {
            let length = prefixed(bits, symbol - 256);
            let symbol = u32::from(group.distance.read(bits));
            let code = prefixed(bits, symbol);
            let distance = if code > 120 {
                code - 120
            } else {
                let (dx, dy) = NEAR[code - 1];
                (isize::from(dx) + isize::from(dy) * width as isize).max(1) as usize
            };
            if distance > pixels.len() {
                return Err(malformed("a backward reference before the first pixel"));
            }
            for _ in 0..length.min(total - pixels.len()) {
                let pixel = pixels[pixels.len() - distance];
                remember(&mut cache, pixel);
                pixels.push(pixel);
            }
        } else {
            let pixel = *cache
                .get(symbol as usize - 280)
                .ok_or(malformed("colour cache index"))?;
            pixels.push(pixel);
        }
        if bits.starved() {
            return Err(Error::Truncated {
                format: FileFormat::WebP,
                at: bits.data.len(),
            });
        }
    }
    Ok(pixels)
}

/// A transform as read from the stream, with the image width in force when
/// it was read.
enum Transform {
    Predictor {
        bits: u32,
        data: Vec<u32>,
    },
    Colour {
        bits: u32,
        data: Vec<u32>,
    },
    SubtractGreen,
    Palette {
        colours: Vec<u32>,
        shift: u32,
        width: usize,
    },
}

/// Add two ARGB pixels channel by channel, wrapping.
#[inline]
const fn add(a: u32, b: u32) -> u32 {
    let alpha_green = (a & 0xFF00_FF00).wrapping_add(b & 0xFF00_FF00) & 0xFF00_FF00;
    let red_blue = (a & 0x00FF_00FF).wrapping_add(b & 0x00FF_00FF) & 0x00FF_00FF;
    alpha_green | red_blue
}

/// The per-channel floor average of two pixels.
#[inline]
const fn average(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xFEFE_FEFE) >> 1).wrapping_add(a & b)
}

#[inline]
fn channels(pixel: u32) -> [i32; 4] {
    [
        (pixel >> 24) as i32,
        ((pixel >> 16) & 255) as i32,
        ((pixel >> 8) & 255) as i32,
        (pixel & 255) as i32,
    ]
}

#[inline]
fn pack(channels: [i32; 4]) -> u32 {
    let [a, r, g, b] = channels.map(|value| value.clamp(0, 255) as u32);
    (a << 24) | (r << 16) | (g << 8) | b
}

/// One of the fourteen predictors, from the pixels to the left, above,
/// above-left and above-right.
fn predict(mode: u32, left: u32, top: u32, top_left: u32, top_right: u32) -> u32 {
    match mode {
        1 => left,
        2 => top,
        3 => top_right,
        4 => top_left,
        5 => average(average(left, top_right), top),
        6 => average(left, top_left),
        7 => average(left, top),
        8 => average(top_left, top),
        9 => average(top, top_right),
        10 => average(average(left, top_left), average(top, top_right)),
        11 => {
            // Whichever of left and top is nearer the gradient estimate.
            let (l, t, c) = (channels(left), channels(top), channels(top_left));
            let to_left: i32 = (0..4).map(|i| (t[i] - c[i]).abs()).sum();
            let to_top: i32 = (0..4).map(|i| (l[i] - c[i]).abs()).sum();
            if to_left < to_top { left } else { top }
        }
        12 => {
            let (l, t, c) = (channels(left), channels(top), channels(top_left));
            pack([0, 1, 2, 3].map(|i| l[i] + t[i] - c[i]))
        }
        13 => {
            let (m, c) = (channels(average(left, top)), channels(top_left));
            pack([0, 1, 2, 3].map(|i| m[i] + (m[i] - c[i]) / 2))
        }
        // Mode 0, and the two values the format leaves unassigned.
        _ => 0xFF00_0000,
    }
}

/// The product of two signed bytes, as the colour transform scales it.
#[inline]
const fn delta(multiplier: u32, colour: u32) -> u32 {
    (((multiplier as u8 as i8 as i32) * (colour as u8 as i8 as i32)) >> 5) as u32
}

impl Transform {
    /// Undo this transform over `pixels`, `width` wide; returns the width
    /// of the result (only palettes change it).
    fn undo(&self, pixels: &mut Vec<u32>, width: usize, height: usize) -> usize {
        match self {
            Self::SubtractGreen => {
                for pixel in pixels.iter_mut() {
                    let green = (*pixel >> 8) & 255;
                    let red_blue =
                        (*pixel & 0x00FF_00FF).wrapping_add((green << 16) | green) & 0x00FF_00FF;
                    *pixel = (*pixel & 0xFF00_FF00) | red_blue;
                }
                width
            }
            Self::Colour { bits, data } => {
                let across = width.div_ceil(1 << bits);
                for (index, pixel) in pixels.iter_mut().enumerate() {
                    let (x, y) = (index % width, index / width);
                    let code = data
                        .get((y >> bits) * across + (x >> bits))
                        .copied()
                        .unwrap_or(0);
                    let green = (*pixel >> 8) & 255;
                    let red = ((*pixel >> 16) & 255).wrapping_add(delta(code, green)) & 255;
                    let blue = (*pixel & 255)
                        .wrapping_add(delta(code >> 8, green))
                        .wrapping_add(delta(code >> 16, red))
                        & 255;
                    *pixel = (*pixel & 0xFF00_FF00) | (red << 16) | blue;
                }
                width
            }
            Self::Predictor { bits, data } => {
                let across = width.div_ceil(1 << bits);
                for index in 0..pixels.len() {
                    let (x, y) = (index % width, index / width);
                    let predicted = if y == 0 {
                        if x == 0 {
                            0xFF00_0000
                        } else {
                            pixels[index - 1]
                        }
                    } else if x == 0 {
                        pixels[index - width]
                    } else {
                        let mode = data
                            .get((y >> bits) * across + (x >> bits))
                            .map_or(0, |m| (m >> 8) & 255);
                        // The pixel after the last of the row above is the
                        // first of this row, which is what the format means.
                        predict(
                            mode,
                            pixels[index - 1],
                            pixels[index - width],
                            pixels[index - width - 1],
                            pixels[index - width + 1],
                        )
                    };
                    pixels[index] = add(pixels[index], predicted);
                }
                width
            }
            Self::Palette {
                colours,
                shift,
                width: full,
            } => {
                let per_pixel = 8 >> shift;
                let mask = (1u32 << per_pixel) - 1;
                let mut out = Vec::with_capacity(full * height);
                for y in 0..height {
                    for x in 0..*full {
                        let packed = pixels
                            .get(y * width + (x >> shift))
                            .map_or(0, |p| (p >> 8) & 255);
                        let index =
                            (packed >> ((x & ((1 << shift) - 1)) as u32 * per_pixel)) & mask;
                        out.push(colours.get(index as usize).copied().unwrap_or(0));
                    }
                }
                *pixels = out;
                *full
            }
        }
    }
}

/// Decode an image stream — transforms, then pixels — to `width` ×
/// `height` ARGB.
fn decode_stream(
    bits: &mut Bits<'_>,
    width: usize,
    height: usize,
    budget: usize,
) -> Result<Vec<u32>, Error> {
    let mut transforms: Vec<Transform> = Vec::new();
    let mut seen = [false; 4];
    let mut coded_width = width;
    while bits.bit() {
        let kind = bits.read(2) as usize;
        if std::mem::replace(&mut seen[kind], true) {
            return Err(malformed("a transform used twice"));
        }
        transforms.push(match kind {
            0 | 1 => {
                let block = bits.read(3) + 2;
                let data = decode_pixels(
                    bits,
                    coded_width.div_ceil(1 << block),
                    height.div_ceil(1 << block),
                    false,
                    budget,
                )?;
                if kind == 0 {
                    Transform::Predictor { bits: block, data }
                } else {
                    Transform::Colour { bits: block, data }
                }
            }
            2 => Transform::SubtractGreen,
            _ => {
                let count = bits.read(8) as usize + 1;
                let mut colours = decode_pixels(bits, count, 1, false, budget)?;
                for index in 1..colours.len() {
                    colours[index] = add(colours[index], colours[index - 1]);
                }
                let shift = match count {
                    0..=2 => 3,
                    3..=4 => 2,
                    5..=16 => 1,
                    _ => 0,
                };
                let full = coded_width;
                coded_width = coded_width.div_ceil(1 << shift);
                Transform::Palette {
                    colours,
                    shift,
                    width: full,
                }
            }
        });
    }
    let mut pixels = decode_pixels(bits, coded_width, height, true, budget)?;
    let mut current = coded_width;
    for transform in transforms.iter().rev() {
        current = transform.undo(&mut pixels, current, height);
    }
    Ok(pixels)
}

/// The dimensions a `VP8L` chunk declares.
pub(crate) fn dimensions(chunk: &[u8]) -> Result<(u32, u32), Error> {
    let Some(&[0x2F, a, b, c, d]) = chunk.get(..5) else {
        return Err(malformed("lossless signature"));
    };
    let header = u32::from_le_bytes([a, b, c, d]);
    if header >> 29 != 0 {
        return Err(malformed("lossless version"));
    }
    Ok(((header & 0x3FFF) + 1, ((header >> 14) & 0x3FFF) + 1))
}

/// Decode a `VP8L` chunk to RGBA bytes.
pub(crate) fn decode(chunk: &[u8], limits: &Limits) -> Result<(u32, u32, Vec<u8>), Error> {
    let (width, height) = dimensions(chunk)?;
    limits.check(width, height, PixelFormat::Rgba8)?;
    let mut bits = Bits::new(&chunk[5..]);
    let pixels = decode_stream(&mut bits, width as usize, height as usize, limits.max_bytes)?;
    let mut data = try_capacity(pixels.len() * 4, width, height)?;
    for pixel in pixels {
        data.extend_from_slice(&[
            (pixel >> 16) as u8,
            (pixel >> 8) as u8,
            pixel as u8,
            (pixel >> 24) as u8,
        ]);
    }
    Ok((width, height, data))
}

/// Decode a headerless lossless stream of known size and return its green
/// channel — how a compressed alpha plane is stored.
pub(crate) fn decode_green(
    stream: &[u8],
    width: usize,
    height: usize,
    limits: &Limits,
) -> Result<Vec<u8>, Error> {
    let mut bits = Bits::new(stream);
    let pixels = decode_stream(&mut bits, width, height, limits.max_bytes)?;
    Ok(pixels.iter().map(|pixel| (pixel >> 8) as u8).collect())
}
