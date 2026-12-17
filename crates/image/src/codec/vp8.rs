//! WebP lossy (a VP8 key frame, RFC 6386): boolean-coded modes and
//! coefficients, intra prediction, the 4×4 transforms and the loop filter.

use super::vp8_tables::{AC_STEP, BMODE, COEFF_DEFAULT, COEFF_UPDATE, DC_STEP};
use super::{FileFormat, Limits};
use crate::image::{try_capacity, try_filled};
use crate::{Error, PixelFormat};

const fn malformed(what: &'static str) -> Error {
    Error::Malformed {
        format: FileFormat::WebP,
        what,
    }
}

/// The boolean entropy decoder: each bit is read against the probability
/// (out of 256) that it is zero. Past the end of the data it reads zeros.
struct Bools<'a> {
    data: &'a [u8],
    pos: usize,
    value: u32,
    range: u32,
    shifted: u32,
}

impl<'a> Bools<'a> {
    fn new(data: &'a [u8]) -> Self {
        let byte = |at: usize| u32::from(data.get(at).copied().unwrap_or(0));
        Self {
            data,
            pos: 2,
            value: (byte(0) << 8) | byte(1),
            range: 255,
            shifted: 0,
        }
    }

    #[inline]
    fn bit(&mut self, probability: u8) -> bool {
        let split = 1 + (((self.range - 1) * u32::from(probability)) >> 8);
        let wide = split << 8;
        let set = self.value >= wide;
        if set {
            self.range -= split;
            self.value -= wide;
        } else {
            self.range = split;
        }
        while self.range < 128 {
            self.value <<= 1;
            self.range <<= 1;
            self.shifted += 1;
            if self.shifted == 8 {
                self.shifted = 0;
                self.value |= u32::from(self.data.get(self.pos).copied().unwrap_or(0));
                self.pos += 1;
            }
        }
        set
    }

    #[inline]
    fn flag(&mut self) -> bool {
        self.bit(128)
    }

    /// An unsigned number of `count` bits, most significant first.
    fn literal(&mut self, count: u32) -> u32 {
        (0..count).fold(0, |value, _| (value << 1) | u32::from(self.flag()))
    }

    /// A magnitude of `count` bits followed by a sign.
    fn signed(&mut self, count: u32) -> i32 {
        let magnitude = self.literal(count) as i32;
        if self.flag() { -magnitude } else { magnitude }
    }

    /// A flag, then a signed number if it was set, else zero.
    fn optional_signed(&mut self, count: u32) -> i32 {
        if self.flag() { self.signed(count) } else { 0 }
    }
}

/// Where each zig-zag position lies in a 4×4 block.
const ZIGZAG: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
/// The probability band of each coefficient position.
const BAND: [usize; 17] = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7, 0];

// Whole-macroblock prediction modes.
const DC_PRED: u8 = 0;
const V_PRED: u8 = 1;
const H_PRED: u8 = 2;
const TM_PRED: u8 = 3;
const B_PRED: u8 = 4;

// Sub-block prediction modes, in the order the probability table uses.
const B_DC: u8 = 0;
const B_TM: u8 = 1;
const B_VE: u8 = 2;
const B_HE: u8 = 3;
const B_LD: u8 = 4;
const B_RD: u8 = 5;
const B_VR: u8 = 6;
const B_VL: u8 = 7;
const B_HD: u8 = 8;
const B_HU: u8 = 9;

/// The six dequantisation steps of a segment.
#[derive(Clone, Copy, Default)]
struct Steps {
    y_dc: i32,
    y_ac: i32,
    y2_dc: i32,
    y2_ac: i32,
    uv_dc: i32,
    uv_ac: i32,
}

/// What the loop filter needs to know about a macroblock.
#[derive(Clone, Copy, Default)]
struct FilterInfo {
    level: u8,
    inner: bool,
}

/// A decoded frame as three planes, padded to whole macroblocks.
pub(crate) struct Frame {
    pub(crate) width: usize,
    pub(crate) height: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    y_stride: usize,
    uv_stride: usize,
}

/// One plane with the out-of-frame values intra prediction reads: 127
/// above the frame, 129 to its left.
struct Plane<'a> {
    data: &'a mut [u8],
    stride: usize,
}

impl Plane<'_> {
    #[inline]
    fn get(&self, x: isize, y: isize) -> i32 {
        if y < 0 {
            127
        } else if x < 0 {
            129
        } else {
            i32::from(self.data[y as usize * self.stride + x as usize])
        }
    }

    #[inline]
    fn set(&mut self, x: usize, y: usize, value: i32) {
        self.data[y * self.stride + x] = value.clamp(0, 255) as u8;
    }

    /// Predict a square block of `size` at `(x0, y0)` with a
    /// whole-macroblock mode.
    fn predict(&mut self, x0: usize, y0: usize, size: usize, mode: u8) {
        let (left_edge, top_edge) = (x0 == 0, y0 == 0);
        let (sx, sy) = (x0 as isize, y0 as isize);
        let above: Vec<i32> = (0..size)
            .map(|i| self.get(sx + i as isize, sy - 1))
            .collect();
        let left: Vec<i32> = (0..size)
            .map(|i| self.get(sx - 1, sy + i as isize))
            .collect();
        let corner = self.get(sx - 1, sy - 1);
        let shift = size.trailing_zeros();
        let dc = match (top_edge, left_edge) {
            (true, true) => 128,
            (true, false) => (left.iter().sum::<i32>() + (1 << (shift - 1))) >> shift,
            (false, true) => (above.iter().sum::<i32>() + (1 << (shift - 1))) >> shift,
            (false, false) => {
                (above.iter().sum::<i32>() + left.iter().sum::<i32>() + (1 << shift)) >> (shift + 1)
            }
        };
        for (row, beside) in left.iter().enumerate() {
            for (column, over) in above.iter().enumerate() {
                let value = match mode {
                    DC_PRED => dc,
                    V_PRED => *over,
                    H_PRED => *beside,
                    _ => beside + over - corner,
                };
                self.set(x0 + column, y0 + row, value);
            }
        }
    }

    /// Add a 4×4 residue to the pixels at `(x0, y0)`.
    fn add(&mut self, x0: usize, y0: usize, residue: &[i32; 16]) {
        for (index, value) in residue.iter().enumerate() {
            let (x, y) = (x0 + index % 4, y0 + index / 4);
            let pixel = i32::from(self.data[y * self.stride + x]);
            self.set(x, y, pixel + value);
        }
    }
}

/// The 4×4 inverse DCT: dequantised coefficients in, residue out.
fn inverse_dct(input: &[i32; 16]) -> [i32; 16] {
    const ROTATE_MINUS_ONE: i64 = 20091;
    const ROTATE: i64 = 35468;
    let one = |a: i64, b: i64, c: i64, d: i64| -> [i64; 4] {
        let sum = a + c;
        let difference = a - c;
        let odd_low = ((b * ROTATE) >> 16) - (d + ((d * ROTATE_MINUS_ONE) >> 16));
        let odd_high = (b + ((b * ROTATE_MINUS_ONE) >> 16)) + ((d * ROTATE) >> 16);
        [
            sum + odd_high,
            difference + odd_low,
            difference - odd_low,
            sum - odd_high,
        ]
    };
    let mut middle = [0i64; 16];
    for column in 0..4 {
        let out = one(
            i64::from(input[column]),
            i64::from(input[4 + column]),
            i64::from(input[8 + column]),
            i64::from(input[12 + column]),
        );
        for (row, value) in out.iter().enumerate() {
            middle[row * 4 + column] = *value;
        }
    }
    let mut output = [0i32; 16];
    for row in 0..4 {
        let out = one(
            middle[row * 4],
            middle[row * 4 + 1],
            middle[row * 4 + 2],
            middle[row * 4 + 3],
        );
        for (column, value) in out.iter().enumerate() {
            output[row * 4 + column] = ((value + 4) >> 3).clamp(-65536, 65536) as i32;
        }
    }
    output
}

/// The inverse Walsh–Hadamard transform of the second-order luma block.
fn inverse_wht(input: &[i32; 16]) -> [i32; 16] {
    let mut middle = [0i32; 16];
    for column in 0..4 {
        let a = input[column] + input[12 + column];
        let b = input[4 + column] + input[8 + column];
        let c = input[4 + column] - input[8 + column];
        let d = input[column] - input[12 + column];
        middle[column] = a + b;
        middle[4 + column] = c + d;
        middle[8 + column] = a - b;
        middle[12 + column] = d - c;
    }
    let mut output = [0i32; 16];
    for row in 0..4 {
        let line = &middle[row * 4..row * 4 + 4];
        let a = line[0] + line[3];
        let b = line[1] + line[2];
        let c = line[1] - line[2];
        let d = line[0] - line[3];
        output[row * 4] = (a + b + 3) >> 3;
        output[row * 4 + 1] = (c + d + 3) >> 3;
        output[row * 4 + 2] = (a - b + 3) >> 3;
        output[row * 4 + 3] = (d - c + 3) >> 3;
    }
    output
}

/// Read the coefficients of one block from position `first`, dequantising
/// as they arrive. Returns the position after the last token, which is
/// what the neighbouring blocks' contexts are built from.
// The arguments are the block's whole coding context; bundling them would
// only rename them.
#[allow(clippy::too_many_arguments)]
fn read_block(
    tokens: &mut Bools<'_>,
    probabilities: &[u8],
    kind: usize,
    mut context: usize,
    first: usize,
    dc_step: i32,
    ac_step: i32,
    out: &mut [i32; 16],
) -> usize {
    const CATEGORY: [&[u8]; 6] = [
        &[159],
        &[165, 145],
        &[173, 148, 140],
        &[176, 155, 140, 135],
        &[180, 157, 141, 134, 130],
        &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129],
    ];
    const BASE: [i32; 6] = [5, 7, 11, 19, 35, 67];
    let node = |position: usize, context: usize| -> &[u8] {
        let at = ((kind * 8 + BAND[position]) * 3 + context) * 11;
        &probabilities[at..at + 11]
    };
    let mut position = first;
    let mut p = node(position, context);
    while position < 16 {
        if !tokens.bit(p[0]) {
            // End of block.
            return position;
        }
        while !tokens.bit(p[1]) {
            // A zero; the token after a zero is never end-of-block.
            position += 1;
            if position == 16 {
                return 16;
            }
            p = node(position, 0);
        }
        let magnitude = if tokens.bit(p[2]) {
            context = 2;
            if tokens.bit(p[3]) {
                let category = if tokens.bit(p[6]) {
                    let high = usize::from(tokens.bit(p[8]));
                    2 + high * 2 + usize::from(tokens.bit(p[9 + high]))
                } else {
                    usize::from(tokens.bit(p[7]))
                };
                let extra = CATEGORY[category].iter().fold(0i32, |value, probability| {
                    (value << 1) | i32::from(tokens.bit(*probability))
                });
                BASE[category] + extra
            } else if tokens.bit(p[4]) {
                3 + i32::from(tokens.bit(p[5]))
            } else {
                2
            }
        } else {
            context = 1;
            1
        };
        let value = if tokens.flag() { -magnitude } else { magnitude };
        out[ZIGZAG[position]] = value * if position == 0 { dc_step } else { ac_step };
        position += 1;
        p = node(position.min(16), context);
    }
    16
}

/// The 4×4 prediction of a sub-block from its edge pixels: `above` holds
/// the eight pixels above and above-right, `left` the four to the left,
/// `corner` the one above-left.
// Ten modes, each a table of which edge average lands on which pixel.
#[allow(clippy::too_many_lines)]
fn predict_sub_block(mode: u8, above: [i32; 8], left: [i32; 4], corner: i32) -> [i32; 16] {
    let avg2 = |a: i32, b: i32| (a + b + 1) >> 1;
    let avg3 = |a: i32, b: i32, c: i32| (a + 2 * b + c + 2) >> 2;
    // The nine edge pixels from bottom-left, round the corner, to above.
    let e = [
        left[3], left[2], left[1], left[0], corner, above[0], above[1], above[2], above[3],
    ];
    let e3 = |i: usize| avg3(e[i - 1], e[i], e[i + 1]);
    let e2 = |i: usize| avg2(e[i], e[i + 1]);
    let a3 = |i: usize| avg3(above[i - 1], above[i], above[i + 1]);
    let a2 = |i: usize| avg2(above[i], above[i + 1]);
    let mut b = [[0i32; 4]; 4];
    match mode {
        B_DC => {
            let dc = (above[..4].iter().sum::<i32>() + left.iter().sum::<i32>() + 4) >> 3;
            b = [[dc; 4]; 4];
        }
        B_TM => {
            for (row, line) in b.iter_mut().enumerate() {
                for (column, value) in line.iter_mut().enumerate() {
                    *value = (left[row] + above[column] - corner).clamp(0, 255);
                }
            }
        }
        B_VE => {
            let top = [avg3(corner, above[0], above[1]), a3(1), a3(2), a3(3)];
            b = [top; 4];
        }
        B_HE => {
            b[0] = [avg3(corner, left[0], left[1]); 4];
            b[1] = [avg3(left[0], left[1], left[2]); 4];
            b[2] = [avg3(left[1], left[2], left[3]); 4];
            b[3] = [avg3(left[2], left[3], left[3]); 4];
        }
        B_LD => {
            for (row, line) in b.iter_mut().enumerate() {
                for (column, value) in line.iter_mut().enumerate() {
                    let step = row + column;
                    *value = if step == 6 {
                        avg3(above[6], above[7], above[7])
                    } else {
                        a3(step + 1)
                    };
                }
            }
        }
        B_RD => {
            for (row, line) in b.iter_mut().enumerate() {
                for (column, value) in line.iter_mut().enumerate() {
                    *value = e3(4 + column - row);
                }
            }
        }
        B_VR => {
            b[3][0] = e3(2);
            b[2][0] = e3(3);
            (b[3][1], b[1][0]) = (e3(4), e3(4));
            (b[2][1], b[0][0]) = (e2(4), e2(4));
            (b[3][2], b[1][1]) = (e3(5), e3(5));
            (b[2][2], b[0][1]) = (e2(5), e2(5));
            (b[3][3], b[1][2]) = (e3(6), e3(6));
            (b[2][3], b[0][2]) = (e2(6), e2(6));
            b[1][3] = e3(7);
            b[0][3] = e2(7);
        }
        B_VL => {
            b[0][0] = a2(0);
            b[1][0] = a3(1);
            (b[2][0], b[0][1]) = (a2(1), a2(1));
            (b[1][1], b[3][0]) = (a3(2), a3(2));
            (b[2][1], b[0][2]) = (a2(2), a2(2));
            (b[3][1], b[1][2]) = (a3(3), a3(3));
            (b[2][2], b[0][3]) = (a2(3), a2(3));
            (b[3][2], b[1][3]) = (a3(4), a3(4));
            b[2][3] = a3(5);
            b[3][3] = a3(6);
        }
        B_HD => {
            b[3][0] = e2(0);
            b[3][1] = e3(1);
            (b[2][0], b[3][2]) = (e2(1), e2(1));
            (b[2][1], b[3][3]) = (e3(2), e3(2));
            (b[2][2], b[1][0]) = (e2(2), e2(2));
            (b[2][3], b[1][1]) = (e3(3), e3(3));
            (b[1][2], b[0][0]) = (e2(3), e2(3));
            (b[1][3], b[0][1]) = (e3(4), e3(4));
            b[0][2] = e3(5);
            b[0][3] = e3(6);
        }
        _ => {
            b[0][0] = avg2(left[0], left[1]);
            b[0][1] = avg3(left[0], left[1], left[2]);
            (b[0][2], b[1][0]) = (avg2(left[1], left[2]), avg2(left[1], left[2]));
            (b[0][3], b[1][1]) = (
                avg3(left[1], left[2], left[3]),
                avg3(left[1], left[2], left[3]),
            );
            (b[1][2], b[2][0]) = (avg2(left[2], left[3]), avg2(left[2], left[3]));
            (b[1][3], b[2][1]) = (
                avg3(left[2], left[3], left[3]),
                avg3(left[2], left[3], left[3]),
            );
            (b[2][2], b[2][3]) = (left[3], left[3]);
            b[3] = [left[3]; 4];
        }
    }
    let mut out = [0i32; 16];
    for (row, line) in b.iter().enumerate() {
        out[row * 4..row * 4 + 4].copy_from_slice(line);
    }
    out
}

/// The dimensions a `VP8 ` chunk declares.
pub(crate) fn dimensions(chunk: &[u8]) -> Result<(u32, u32), Error> {
    let Some(&[tag, _, _, 0x9D, 0x01, 0x2A, w0, w1, h0, h1]) = chunk.get(..10) else {
        return Err(malformed("lossy frame header"));
    };
    if tag & 1 != 0 {
        return Err(malformed("a lossy frame that is not a key frame"));
    }
    let width = u32::from(u16::from_le_bytes([w0, w1]) & 0x3FFF);
    let height = u32::from(u16::from_le_bytes([h0, h1]) & 0x3FFF);
    if width == 0 || height == 0 {
        return Err(Error::ZeroExtent { width, height });
    }
    Ok((width, height))
}

/// Decode a `VP8 ` chunk to its three planes.
#[allow(clippy::too_many_lines)]
pub(crate) fn decode(chunk: &[u8], limits: &Limits) -> Result<Frame, Error> {
    let (width, height) = dimensions(chunk)?;
    limits.check(width, height, PixelFormat::Rgba8)?;
    let (width, height) = (width as usize, height as usize);
    let (mbs_x, mbs_y) = (width.div_ceil(16), height.div_ceil(16));
    let truncated = Error::Truncated {
        format: FileFormat::WebP,
        at: chunk.len(),
    };
    let tag = u32::from(chunk[0]) | (u32::from(chunk[1]) << 8) | (u32::from(chunk[2]) << 16);
    let first_size = (tag >> 5) as usize;
    let first = chunk.get(10..10 + first_size).ok_or(truncated)?;
    // Every macroblock costs the first partition more than a bit, so a
    // header that promises more than its data can describe is refused
    // before the planes are allocated.
    if first_size < mbs_x * mbs_y / 8 {
        return Err(truncated);
    }
    let mut header = Bools::new(first);

    // Colour space and clamping: one colour space is defined, and results
    // are clamped here regardless.
    header.literal(2);
    let segmented = header.flag();
    let mut update_map = false;
    let mut absolute = false;
    let mut segment_quant = [0i32; 4];
    let mut segment_filter = [0i32; 4];
    let mut segment_probability = [255u8; 3];
    if segmented {
        update_map = header.flag();
        if header.flag() {
            absolute = header.flag();
            for value in &mut segment_quant {
                *value = header.optional_signed(7);
            }
            for value in &mut segment_filter {
                *value = header.optional_signed(6);
            }
        }
        if update_map {
            for probability in &mut segment_probability {
                if header.flag() {
                    *probability = header.literal(8) as u8;
                }
            }
        }
    }
    let simple_filter = header.flag();
    let filter_level = header.literal(6) as i32;
    let sharpness = header.literal(3) as i32;
    let mut reference_delta = [0i32; 4];
    let mut mode_delta = [0i32; 4];
    let adjust = header.flag();
    if adjust && header.flag() {
        for value in reference_delta.iter_mut().chain(&mut mode_delta) {
            if header.flag() {
                *value = header.signed(6);
            }
        }
    }
    let partition_count = 1usize << header.literal(2);
    let base_quant = header.literal(7) as i32;
    let deltas: [i32; 5] = std::array::from_fn(|_| header.optional_signed(4));
    // Whether the probabilities persist to the next frame: there is none.
    header.flag();
    let mut probabilities = COEFF_DEFAULT;
    for (probability, update) in probabilities.iter_mut().zip(COEFF_UPDATE) {
        if header.bit(update) {
            *probability = header.literal(8) as u8;
        }
    }
    let skip_probability = if header.flag() {
        Some(header.literal(8) as u8)
    } else {
        None
    };

    // Token partitions follow the first partition and their size table.
    let sizes_at = 10 + first_size;
    let mut partitions: Vec<Bools<'_>> = Vec::with_capacity(partition_count);
    let mut at = sizes_at + 3 * (partition_count - 1);
    for index in 0..partition_count {
        let size = if index + 1 < partition_count {
            let bytes = chunk
                .get(sizes_at + index * 3..sizes_at + index * 3 + 3)
                .ok_or(truncated)?;
            usize::from(bytes[0]) | (usize::from(bytes[1]) << 8) | (usize::from(bytes[2]) << 16)
        } else {
            chunk.len().saturating_sub(at)
        };
        partitions.push(Bools::new(chunk.get(at..at + size).ok_or(truncated)?));
        at += size;
    }

    let step = |table: &[u16; 128], index: i32| i32::from(table[index.clamp(0, 127) as usize]);
    let steps: [Steps; 4] = std::array::from_fn(|segment| {
        let quant = if !segmented {
            base_quant
        } else if absolute {
            segment_quant[segment]
        } else {
            base_quant + segment_quant[segment]
        };
        Steps {
            y_dc: step(&DC_STEP, quant + deltas[0]),
            y_ac: step(&AC_STEP, quant),
            y2_dc: step(&DC_STEP, quant + deltas[1]) * 2,
            y2_ac: (step(&AC_STEP, quant + deltas[2]) * 155 / 100).max(8),
            uv_dc: step(&DC_STEP, quant + deltas[3]).min(132),
            uv_ac: step(&AC_STEP, quant + deltas[4]),
        }
    });

    let (y_stride, uv_stride) = (mbs_x * 16, mbs_x * 8);
    let (wide, tall) = (width as u32, height as u32);
    let mut frame = Frame {
        width,
        height,
        y: try_filled(y_stride * mbs_y * 16, 0, wide, tall)?,
        u: try_filled(uv_stride * mbs_y * 8, 0, wide, tall)?,
        v: try_filled(uv_stride * mbs_y * 8, 0, wide, tall)?,
        y_stride,
        uv_stride,
    };
    let mut filters = vec![FilterInfo::default(); mbs_x * mbs_y];

    // Contexts carried along a row and down the columns.
    let mut above_modes = vec![B_DC; mbs_x * 4];
    let mut above_y = vec![false; mbs_x * 4];
    let mut above_u = vec![false; mbs_x * 2];
    let mut above_v = vec![false; mbs_x * 2];
    let mut above_y2 = vec![false; mbs_x];
    for mb_y in 0..mbs_y {
        let tokens = &mut partitions[mb_y % partition_count];
        let mut left_modes = [B_DC; 4];
        let (mut left_y, mut left_u, mut left_v, mut left_y2) =
            ([false; 4], [false; 2], [false; 2], false);
        for mb_x in 0..mbs_x {
            // The macroblock header, from the first partition.
            let segment = if update_map {
                if header.bit(segment_probability[0]) {
                    2 + usize::from(header.bit(segment_probability[2]))
                } else {
                    usize::from(header.bit(segment_probability[1]))
                }
            } else {
                0
            };
            let skip = skip_probability.is_some_and(|probability| header.bit(probability));
            let y_mode = if !header.bit(145) {
                B_PRED
            } else if header.bit(156) {
                if header.bit(128) { TM_PRED } else { H_PRED }
            } else if header.bit(163) {
                V_PRED
            } else {
                DC_PRED
            };
            let mut sub_modes = [B_DC; 16];
            if y_mode == B_PRED {
                for index in 0..16 {
                    let (row, column) = (index / 4, index % 4);
                    let above = if row == 0 {
                        above_modes[mb_x * 4 + column]
                    } else {
                        sub_modes[index - 4]
                    };
                    let left = if column == 0 {
                        left_modes[row]
                    } else {
                        sub_modes[index - 1]
                    };
                    let p = &BMODE[(usize::from(above) * 10 + usize::from(left)) * 9..][..9];
                    sub_modes[index] = if !header.bit(p[0]) {
                        B_DC
                    } else if !header.bit(p[1]) {
                        B_TM
                    } else if !header.bit(p[2]) {
                        B_VE
                    } else if !header.bit(p[3]) {
                        if !header.bit(p[4]) {
                            B_HE
                        } else if !header.bit(p[5]) {
                            B_RD
                        } else {
                            B_VR
                        }
                    } else if !header.bit(p[6]) {
                        B_LD
                    } else if !header.bit(p[7]) {
                        B_VL
                    } else if !header.bit(p[8]) {
                        B_HD
                    } else {
                        B_HU
                    };
                }
            } else {
                // A whole-block mode stands for its sub-block namesake in
                // the neighbours' contexts.
                sub_modes = [match y_mode {
                    V_PRED => B_VE,
                    H_PRED => B_HE,
                    TM_PRED => B_TM,
                    _ => B_DC,
                }; 16];
            }
            above_modes[mb_x * 4..mb_x * 4 + 4].copy_from_slice(&sub_modes[12..]);
            left_modes = [sub_modes[3], sub_modes[7], sub_modes[11], sub_modes[15]];
            let uv_mode = if !header.bit(142) {
                DC_PRED
            } else if !header.bit(114) {
                V_PRED
            } else if header.bit(183) {
                TM_PRED
            } else {
                H_PRED
            };

            // Coefficients, from this row's token partition.
            let steps = steps[segment];
            let mut luma = [[0i32; 16]; 16];
            let mut chroma = [[[0i32; 16]; 4]; 2];
            let mut coded = false;
            let has_y2 = y_mode != B_PRED;
            if skip {
                left_y = [false; 4];
                left_u = [false; 2];
                left_v = [false; 2];
                above_y[mb_x * 4..mb_x * 4 + 4].fill(false);
                above_u[mb_x * 2..mb_x * 2 + 2].fill(false);
                above_v[mb_x * 2..mb_x * 2 + 2].fill(false);
                if has_y2 {
                    left_y2 = false;
                    above_y2[mb_x] = false;
                }
            } else {
                let mut first = 0;
                if has_y2 {
                    let mut block = [0i32; 16];
                    let context = usize::from(left_y2) + usize::from(above_y2[mb_x]);
                    let end = read_block(
                        tokens,
                        &probabilities,
                        1,
                        context,
                        0,
                        steps.y2_dc,
                        steps.y2_ac,
                        &mut block,
                    );
                    left_y2 = end > 0;
                    above_y2[mb_x] = end > 0;
                    coded |= end > 0;
                    for (target, dc) in luma.iter_mut().zip(inverse_wht(&block)) {
                        target[0] = dc;
                    }
                    first = 1;
                }
                let kind = if has_y2 { 0 } else { 3 };
                for (index, block) in luma.iter_mut().enumerate() {
                    let (row, column) = (index / 4, index % 4);
                    let context =
                        usize::from(left_y[row]) + usize::from(above_y[mb_x * 4 + column]);
                    let end = read_block(
                        tokens,
                        &probabilities,
                        kind,
                        context,
                        first,
                        steps.y_dc,
                        steps.y_ac,
                        block,
                    );
                    left_y[row] = end > first;
                    above_y[mb_x * 4 + column] = end > first;
                    coded |= end > first;
                }
                for (plane, (left, above)) in
                    [(&mut left_u, &mut above_u), (&mut left_v, &mut above_v)]
                        .into_iter()
                        .enumerate()
                {
                    for (index, block) in chroma[plane].iter_mut().enumerate() {
                        let (row, column) = (index / 2, index % 2);
                        let context =
                            usize::from(left[row]) + usize::from(above[mb_x * 2 + column]);
                        let end = read_block(
                            tokens,
                            &probabilities,
                            2,
                            context,
                            0,
                            steps.uv_dc,
                            steps.uv_ac,
                            block,
                        );
                        left[row] = end > 0;
                        above[mb_x * 2 + column] = end > 0;
                        coded |= end > 0;
                    }
                }
            }

            // Prediction plus residue.
            let (x0, y0) = (mb_x * 16, mb_y * 16);
            let mut plane = Plane {
                data: &mut frame.y,
                stride: y_stride,
            };
            if y_mode == B_PRED {
                for (index, residue) in luma.iter().enumerate() {
                    let (bx, by) = (x0 + index % 4 * 4, y0 + index / 4 * 4);
                    let (sx, sy) = (bx as isize, by as isize);
                    let mut above = [0i32; 8];
                    for (offset, value) in above.iter_mut().enumerate().take(4) {
                        *value = plane.get(sx + offset as isize, sy - 1);
                    }
                    // The four pixels above and to the right: for the
                    // rightmost column they always come from the row above
                    // the macroblock, repeated past the frame's edge.
                    let right_row = if index % 4 == 3 {
                        y0 as isize - 1
                    } else {
                        sy - 1
                    };
                    for (offset, value) in above.iter_mut().enumerate().skip(4) {
                        let x = sx + offset as isize;
                        *value = if index % 4 == 3 && mb_x + 1 == mbs_x && mb_y > 0 {
                            plane.get(x0 as isize + 15, right_row)
                        } else {
                            plane.get(x, right_row)
                        };
                    }
                    let left = [0, 1, 2, 3].map(|offset| plane.get(sx - 1, sy + offset));
                    let predicted =
                        predict_sub_block(sub_modes[index], above, left, plane.get(sx - 1, sy - 1));
                    for (offset, value) in predicted.iter().enumerate() {
                        plane.set(bx + offset % 4, by + offset / 4, *value);
                    }
                    if residue.iter().any(|value| *value != 0) {
                        plane.add(bx, by, &inverse_dct(residue));
                    }
                }
            } else {
                plane.predict(x0, y0, 16, y_mode);
                for (index, residue) in luma.iter().enumerate() {
                    if residue.iter().any(|value| *value != 0) {
                        plane.add(
                            x0 + index % 4 * 4,
                            y0 + index / 4 * 4,
                            &inverse_dct(residue),
                        );
                    }
                }
            }
            for (data, blocks) in [(&mut frame.u, &chroma[0]), (&mut frame.v, &chroma[1])] {
                let mut plane = Plane {
                    data,
                    stride: uv_stride,
                };
                plane.predict(mb_x * 8, mb_y * 8, 8, uv_mode);
                for (index, residue) in blocks.iter().enumerate() {
                    if residue.iter().any(|value| *value != 0) {
                        plane.add(
                            mb_x * 8 + index % 2 * 4,
                            mb_y * 8 + index / 2 * 4,
                            &inverse_dct(residue),
                        );
                    }
                }
            }

            // What the loop filter will need once the frame is whole.
            let mut level = if !segmented {
                filter_level
            } else if absolute {
                segment_filter[segment]
            } else {
                filter_level + segment_filter[segment]
            };
            if adjust {
                level += reference_delta[0];
                if y_mode == B_PRED {
                    level += mode_delta[0];
                }
            }
            filters[mb_y * mbs_x + mb_x] = FilterInfo {
                level: level.clamp(0, 63) as u8,
                inner: coded || y_mode == B_PRED,
            };
        }
    }

    // The loop filter runs over the finished frame: prediction above read
    // unfiltered pixels, as the format requires.
    for mb_y in 0..mbs_y {
        for mb_x in 0..mbs_x {
            let info = filters[mb_y * mbs_x + mb_x];
            if info.level == 0 {
                continue;
            }
            let level = i32::from(info.level);
            let mut interior = level;
            if sharpness > 0 {
                interior >>= if sharpness > 4 { 2 } else { 1 };
                interior = interior.min(9 - sharpness);
            }
            let interior = interior.max(1);
            let limits = Thresholds {
                interior,
                high_variance: if level >= 40 {
                    2
                } else {
                    i32::from(level >= 15)
                },
                macroblock_edge: (level + 2) * 2 + interior,
                inner_edge: level * 2 + interior,
            };
            let luma = (&mut frame.y[..], y_stride, 16usize, mb_x * 16, mb_y * 16);
            let u = (&mut frame.u[..], uv_stride, 8usize, mb_x * 8, mb_y * 8);
            let v = (&mut frame.v[..], uv_stride, 8usize, mb_x * 8, mb_y * 8);
            let planes = if simple_filter {
                vec![luma]
            } else {
                vec![luma, u, v]
            };
            for (data, stride, size, x0, y0) in planes {
                let origin = y0 * stride + x0;
                // Left edge, inner vertical edges, top edge, inner horizontal
                // edges — in that order, because the pixels overlap.
                for (across, along, at_frame_edge) in
                    [(1, stride, mb_x == 0), (stride, 1, mb_y == 0)]
                {
                    if !at_frame_edge {
                        for offset in 0..size {
                            filter_edge(
                                data,
                                origin + offset * along,
                                across,
                                &limits,
                                Edge::Macroblock,
                                simple_filter,
                            );
                        }
                    }
                    if info.inner {
                        for inner in (4..size).step_by(4) {
                            for offset in 0..size {
                                let at = origin + inner * across + offset * along;
                                filter_edge(data, at, across, &limits, Edge::Inner, simple_filter);
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(frame)
}

/// The loop filter's limits for one macroblock.
struct Thresholds {
    interior: i32,
    high_variance: i32,
    macroblock_edge: i32,
    inner_edge: i32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    Macroblock,
    Inner,
}

/// Filter the segment that straddles an edge: `at` is the first pixel
/// after the edge and `step` the distance between pixels across it.
fn filter_edge(
    data: &mut [u8],
    at: usize,
    step: usize,
    limits: &Thresholds,
    edge: Edge,
    simple: bool,
) {
    if at < 4 * step || at + 3 * step >= data.len() {
        return;
    }
    // Signed pixels: p3 p2 p1 p0 | q0 q1 q2 q3.
    let signed = |index: usize| i32::from(data[index]) - 128;
    let [p3, p2, p1, p0] = [4, 3, 2, 1].map(|back| signed(at - back * step));
    let [q0, q1, q2, q3] = [0, 1, 2, 3].map(|ahead| signed(at + ahead * step));
    let clamp = |value: i32| value.clamp(-128, 127);
    let edge_limit = if edge == Edge::Macroblock {
        limits.macroblock_edge
    } else {
        limits.inner_edge
    };
    if (p0 - q0).abs() * 2 + (p1 - q1).abs() / 2 > edge_limit {
        return;
    }
    let mut put = |index: usize, value: i32| data[index] = (clamp(value) + 128) as u8;
    // The adjustment both filters share: move p0 and q0 towards each other.
    let common = |outer: bool, put: &mut dyn FnMut(usize, i32)| -> i32 {
        let a = clamp(if outer { clamp(p1 - q1) } else { 0 } + 3 * (q0 - p0));
        let b = clamp(a + 3) >> 3;
        let a = clamp(a + 4) >> 3;
        put(at, q0 - a);
        put(at - step, p0 + b);
        a
    };
    if simple {
        common(true, &mut put);
        return;
    }
    let interior = limits.interior;
    let smooth = (p3 - p2).abs() <= interior
        && (p2 - p1).abs() <= interior
        && (p1 - p0).abs() <= interior
        && (q3 - q2).abs() <= interior
        && (q2 - q1).abs() <= interior
        && (q1 - q0).abs() <= interior;
    if !smooth {
        return;
    }
    let high_variance =
        (p1 - p0).abs() > limits.high_variance || (q1 - q0).abs() > limits.high_variance;
    match edge {
        Edge::Inner => {
            let a = (common(high_variance, &mut put) + 1) >> 1;
            if !high_variance {
                put(at + step, q1 - a);
                put(at - 2 * step, p1 + a);
            }
        }
        Edge::Macroblock if high_variance => {
            common(true, &mut put);
        }
        Edge::Macroblock => {
            let w = clamp(clamp(p1 - q1) + 3 * (q0 - p0));
            let a = clamp((27 * w + 63) >> 7);
            put(at, q0 - a);
            put(at - step, p0 + a);
            let a = clamp((18 * w + 63) >> 7);
            put(at + step, q1 - a);
            put(at - 2 * step, p1 + a);
            let a = clamp((9 * w + 63) >> 7);
            put(at + 2 * step, q2 - a);
            put(at - 3 * step, p2 + a);
        }
    }
}

impl Frame {
    /// The frame as RGBA bytes: chroma brought to full size by bilinear
    /// interpolation, then BT.601 video-range conversion.
    pub(crate) fn to_rgba(&self) -> Result<Vec<u8>, Error> {
        let (wide, tall) = (self.width, self.height);
        let (chroma_wide, chroma_tall) = (wide.div_ceil(2), tall.div_ceil(2));
        let chroma = |plane: &[u8], x: isize, y: isize| -> i32 {
            let x = x.clamp(0, chroma_wide as isize - 1) as usize;
            let y = y.clamp(0, chroma_tall as isize - 1) as usize;
            i32::from(plane[y * self.uv_stride + x])
        };
        let mut out = try_capacity(wide * tall * 4, wide as u32, tall as u32)?;
        for y in 0..tall {
            // The nearer chroma row, and the one on the other side.
            let near_y = (y / 2) as isize;
            let far_y = if y % 2 == 0 { near_y - 1 } else { near_y + 1 };
            for x in 0..wide {
                let near_x = (x / 2) as isize;
                let far_x = if x % 2 == 0 { near_x - 1 } else { near_x + 1 };
                let mix = |plane: &[u8]| {
                    (9 * chroma(plane, near_x, near_y)
                        + 3 * chroma(plane, far_x, near_y)
                        + 3 * chroma(plane, near_x, far_y)
                        + chroma(plane, far_x, far_y)
                        + 8)
                        >> 4
                };
                let luma = i32::from(self.y[y * self.y_stride + x]);
                let (u, v) = (mix(&self.u), mix(&self.v));
                // 14-bit fixed point, six fraction bits kept until the end.
                let scaled = (luma * 19077) >> 8;
                let red = scaled + ((v * 26149) >> 8) - 14234;
                let green = scaled - ((u * 6419) >> 8) - ((v * 13320) >> 8) + 8708;
                let blue = scaled + ((u * 33050) >> 8) - 17685;
                for channel in [red, green, blue] {
                    out.push((channel >> 6).clamp(0, 255) as u8);
                }
                out.push(255);
            }
        }
        Ok(out)
    }
}
