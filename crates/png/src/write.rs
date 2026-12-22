//! The general writer: any [`Layout`], adaptive row filters and a real
//! compressor.
//!
//! [`crate::encode`] writes one shape of file — 8-bit RGBA, unfiltered,
//! fixed Huffman codes — which is exactly right for flat-shaded renders
//! and wrong for a photograph, which it makes *larger*. This module is the
//! writer for everything else:
//!
//! - greyscale, grey + alpha, RGB and RGBA at 8 or 16 bits;
//! - a row filter chosen per row by the smallest sum of absolute residuals;
//! - LZ77 over a 32 KiB window with hash chains;
//! - dynamic Huffman codes, rebuilt for every block.
//!
//! `gAMA` and `sRGB` chunks are written when asked for. Output is a pure
//! function of the input, like the narrow encoder's.

// Sample arithmetic narrows on purpose, after masking or clamping; and a
// row of samples reads more clearly as `chunks_exact(n)` than as arrays.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::chunks_exact_to_as_chunks
)]

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::read::Layout;
use crate::{BitWriter, EncodeError, adler32, chunk, distance_symbol, length_symbol};

/// What to write beside the pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteOptions {
    /// A `gAMA` chunk: gamma times 100 000 (100 000 marks linear samples).
    pub gamma: Option<u32>,
    /// An `sRGB` chunk with this rendering intent (0 to 3).
    pub srgb_intent: Option<u8>,
    /// Choose a filter per row. Off writes filter 0 everywhere, which is
    /// better only for images with very few distinct colours.
    pub filter: bool,
}

impl Default for WriteOptions {
    /// No colour chunks, adaptive filtering.
    fn default() -> Self {
        Self {
            gamma: None,
            srgb_intent: None,
            filter: true,
        }
    }
}

/// Encode pixels in `layout` as a PNG.
///
/// `data` is `width * height * layout.bytes_per_pixel()` bytes, top row
/// first, 16-bit samples little-endian.
///
/// # Errors
///
/// [`EncodeError`]: an empty shape, a buffer of the wrong length, or an
/// image past what the format's lengths can name.
pub fn write(
    width: u32,
    height: u32,
    layout: Layout,
    data: &[u8],
    options: &WriteOptions,
) -> Result<Vec<u8>, EncodeError> {
    let too_large = || EncodeError::TooLarge { width, height };
    if width == 0 || height == 0 {
        return Err(EncodeError::ZeroExtent { width, height });
    }
    let pixel = layout.bytes_per_pixel();
    let row = usize::try_from(width)
        .ok()
        .and_then(|width| width.checked_mul(pixel))
        .ok_or_else(too_large)?;
    let rows = usize::try_from(height).map_err(|_| too_large())?;
    let expected = row.checked_mul(rows).ok_or_else(too_large)?;
    if data.len() != expected {
        return Err(EncodeError::PixelCount {
            expected,
            found: data.len(),
        });
    }
    let raw_len = row
        .checked_add(1)
        .and_then(|stride| stride.checked_mul(rows))
        .ok_or_else(too_large)?;

    let wide = layout.bytes_per_sample() == 2;
    let mut raw = Vec::with_capacity(raw_len);
    let mut current = vec![0u8; row];
    let mut above = vec![0u8; row];
    let mut candidate = vec![0u8; row];
    let mut best = vec![0u8; row];
    for line in data.chunks_exact(row) {
        current.copy_from_slice(line);
        if wide {
            // The file wants big-endian samples.
            for pair in current.chunks_exact_mut(2) {
                pair.swap(0, 1);
            }
        }
        let mut chosen = 0u8;
        if options.filter {
            let mut least = u64::MAX;
            for filter in 0..5u8 {
                apply_filter(filter, &current, &above, pixel, &mut candidate);
                let cost: u64 = candidate
                    .iter()
                    .map(|value| u64::from((*value as i8).unsigned_abs()))
                    .sum();
                if cost < least {
                    least = cost;
                    chosen = filter;
                    std::mem::swap(&mut best, &mut candidate);
                }
            }
        } else {
            best.copy_from_slice(&current);
        }
        raw.push(chosen);
        raw.extend_from_slice(&best);
        std::mem::swap(&mut above, &mut current);
    }

    let mut out = Vec::from(crate::SIGNATURE);
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    let colour = match layout.channels() {
        1 => 0,
        2 => 4,
        3 => 2,
        _ => 6,
    };
    header.extend_from_slice(&[if wide { 16 } else { 8 }, colour, 0, 0, 0]);
    chunk(&mut out, *b"IHDR", &header, &too_large)?;
    if let Some(intent) = options.srgb_intent {
        chunk(&mut out, *b"sRGB", &[intent.min(3)], &too_large)?;
    }
    if let Some(gamma) = options.gamma {
        chunk(&mut out, *b"gAMA", &gamma.to_be_bytes(), &too_large)?;
    }
    chunk(&mut out, *b"IDAT", &zlib(&raw), &too_large)?;
    chunk(&mut out, *b"IEND", &[], &too_large)?;
    Ok(out)
}

/// One row through one of the five filters. `step` is bytes per pixel.
fn apply_filter(filter: u8, row: &[u8], above: &[u8], step: usize, out: &mut [u8]) {
    for (at, target) in out.iter_mut().enumerate() {
        let left = if at >= step { row[at - step] } else { 0 };
        let up = above[at];
        let corner = if at >= step { above[at - step] } else { 0 };
        let predicted = match filter {
            0 => 0,
            1 => left,
            2 => up,
            3 => left.midpoint(up),
            _ => {
                let estimate = i16::from(left) + i16::from(up) - i16::from(corner);
                let to_left = (estimate - i16::from(left)).abs();
                let to_up = (estimate - i16::from(up)).abs();
                let to_corner = (estimate - i16::from(corner)).abs();
                if to_left <= to_up && to_left <= to_corner {
                    left
                } else if to_up <= to_corner {
                    up
                } else {
                    corner
                }
            }
        };
        *target = row[at].wrapping_sub(predicted);
    }
}

/// The furthest back a match may reach.
const WINDOW: usize = 32768;
/// Bits of the three-byte hash.
const HASH_BITS: u32 = 15;
/// How many earlier positions a search visits.
const MAX_CHAIN: usize = 48;
/// Tokens per block; each block gets Huffman codes of its own.
const BLOCK: usize = 1 << 16;
/// Marks a token as a match: `MATCH | length << 16 | distance`.
const MATCH: u32 = 1 << 31;
/// No position.
const NONE: u32 = u32::MAX;

fn hash(a: u8, b: u8, c: u8) -> usize {
    let key = (u32::from(a) << 16) | (u32::from(b) << 8) | u32::from(c);
    (key.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
}

/// Compress `raw` into a zlib stream with the same compressor as [`write()`].
/// To read the raw deflate payload with [`crate::inflate::inflate`],
/// skip the two-byte zlib header and exclude the four-byte checksum.
#[must_use]
pub fn zlib_compress(raw: &[u8]) -> Vec<u8> {
    zlib(raw)
}

/// `raw` as a zlib stream.
pub(crate) fn zlib(raw: &[u8]) -> Vec<u8> {
    // 0x789C: deflate, 32 KiB window, default level, a multiple of 31.
    let mut bits = BitWriter::new(vec![0x78, 0x9C]);
    let mut head = vec![NONE; 1 << HASH_BITS];
    let mut previous = vec![NONE; WINDOW];
    let mut tokens: Vec<u32> = Vec::with_capacity(BLOCK.min(raw.len() + 1));

    let mut at = 0usize;
    while at < raw.len() {
        let limit = (raw.len() - at).min(258);
        let (mut length, mut distance) = (0usize, 0usize);
        if limit >= 3 {
            let mut candidate = head[hash(raw[at], raw[at + 1], raw[at + 2])];
            let mut chain = MAX_CHAIN;
            while candidate != NONE && chain > 0 {
                let from = candidate as usize;
                if from >= at || at - from > WINDOW {
                    break;
                }
                // A candidate that cannot beat the best fails on one byte.
                let probe = length.min(limit - 1);
                if raw[from + probe] == raw[at + probe] {
                    let mut run = 0;
                    while run < limit && raw[from + run] == raw[at + run] {
                        run += 1;
                    }
                    if run > length {
                        length = run;
                        distance = at - from;
                        if run == limit {
                            break;
                        }
                    }
                }
                let next = previous[from % WINDOW];
                // Chains only run backwards; anything else is a slot the
                // window has since reused.
                if next != NONE && next as usize >= from {
                    break;
                }
                candidate = next;
                chain -= 1;
            }
        }
        let advance = if length >= 3 {
            tokens.push(MATCH | ((length as u32) << 16) | distance as u32);
            length
        } else {
            tokens.push(u32::from(raw[at]));
            1
        };
        for position in at..at + advance {
            if position + 2 < raw.len() {
                let slot = hash(raw[position], raw[position + 1], raw[position + 2]);
                previous[position % WINDOW] = head[slot];
                head[slot] = position as u32;
            }
        }
        at += advance;
        if tokens.len() >= BLOCK {
            block(&mut bits, &tokens, at == raw.len());
            tokens.clear();
        }
    }
    if !tokens.is_empty() || raw.is_empty() {
        block(&mut bits, &tokens, true);
    }
    let mut out = bits.finish();
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

/// The order code-length code lengths are written in.
const ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// One dynamic-Huffman block holding `tokens`.
fn block(bits: &mut BitWriter, tokens: &[u32], last: bool) {
    let mut literal_use = [0u32; 286];
    let mut distance_use = [0u32; 30];
    for token in tokens {
        if token & MATCH == 0 {
            literal_use[*token as usize] += 1;
        } else {
            let (length, distance) = unpack(*token);
            literal_use[usize::from(length_symbol(length).0)] += 1;
            distance_use[usize::from(distance_symbol(distance).0)] += 1;
        }
    }
    literal_use[256] += 1;
    let literal_lengths = code_lengths(&literal_use, 15);
    let distance_lengths = code_lengths(&distance_use, 15);
    let literal_codes = codes(&literal_lengths);
    let distance_codes = codes(&distance_lengths);

    let used = |lengths: &[u8], least: usize| {
        lengths
            .iter()
            .rposition(|length| *length != 0)
            .map_or(least, |last| (last + 1).max(least))
    };
    let literal_count = used(&literal_lengths, 257);
    let distance_count = used(&distance_lengths, 1);
    let mut lengths = literal_lengths[..literal_count].to_vec();
    lengths.extend_from_slice(&distance_lengths[..distance_count]);
    let runs = run_lengths(&lengths);
    let mut meta_use = [0u32; 19];
    for run in &runs {
        meta_use[usize::from(run.0)] += 1;
    }
    let meta_lengths = code_lengths(&meta_use, 7);
    let meta_codes = codes(&meta_lengths);

    bits.raw(u32::from(last), 1);
    bits.raw(2, 2);
    bits.raw((literal_count - 257) as u32, 5);
    bits.raw((distance_count - 1) as u32, 5);
    bits.raw(19 - 4, 4);
    for symbol in ORDER {
        bits.raw(u32::from(meta_lengths[symbol]), 3);
    }
    for &(symbol, extra_bits, extra) in &runs {
        let symbol = usize::from(symbol);
        bits.raw(
            u32::from(meta_codes[symbol]),
            u32::from(meta_lengths[symbol]),
        );
        if extra_bits > 0 {
            bits.raw(u32::from(extra), u32::from(extra_bits));
        }
    }

    let put = |bits: &mut BitWriter, codes: &[u16], lengths: &[u8], symbol: usize| {
        bits.raw(u32::from(codes[symbol]), u32::from(lengths[symbol]));
    };
    for token in tokens {
        if token & MATCH == 0 {
            put(bits, &literal_codes, &literal_lengths, *token as usize);
            continue;
        }
        let (length, distance) = unpack(*token);
        let (symbol, extra) = length_symbol(length);
        put(bits, &literal_codes, &literal_lengths, usize::from(symbol));
        if extra > 0 {
            bits.raw(((length - 3) as u32) & ((1 << extra) - 1), extra);
        }
        let (symbol, extra) = distance_symbol(distance);
        put(
            bits,
            &distance_codes,
            &distance_lengths,
            usize::from(symbol),
        );
        if extra > 0 {
            bits.raw(((distance - 1) as u32) & ((1 << extra) - 1), extra);
        }
    }
    put(bits, &literal_codes, &literal_lengths, 256);
}

/// A match token's length and distance.
const fn unpack(token: u32) -> (usize, usize) {
    (((token >> 16) & 0x1FF) as usize, (token & 0xFFFF) as usize)
}

/// Huffman code lengths for `uses`, none longer than `longest` bits, and
/// always describing a complete prefix code.
fn code_lengths(uses: &[u32], longest: usize) -> Vec<u8> {
    let mut symbols: Vec<usize> = (0..uses.len()).filter(|at| uses[*at] > 0).collect();
    // A complete code needs two symbols; unused ones stand in.
    let mut filler = 0;
    while symbols.len() < 2 && filler < uses.len() {
        if !symbols.contains(&filler) {
            symbols.push(filler);
        }
        filler += 1;
    }
    let count = symbols.len();
    let mut weight: Vec<u64> = symbols
        .iter()
        .map(|at| u64::from(uses[*at].max(1)))
        .collect();
    let mut parent = vec![usize::MAX; count * 2];
    let mut heap: BinaryHeap<Reverse<(u64, usize)>> = weight
        .iter()
        .enumerate()
        .map(|(node, weight)| Reverse((*weight, node)))
        .collect();
    while heap.len() > 1 {
        let (Some(Reverse((a_weight, a))), Some(Reverse((b_weight, b)))) = (heap.pop(), heap.pop())
        else {
            break;
        };
        let node = weight.len();
        weight.push(a_weight + b_weight);
        parent[a] = node;
        parent[b] = node;
        heap.push(Reverse((a_weight + b_weight, node)));
    }

    // How many codes there are of each length, with over-long ones pulled
    // in to the limit.
    let mut per_length = vec![0u32; longest + 1];
    for leaf in 0..count {
        let mut depth = 0usize;
        let mut node = leaf;
        while parent[node] != usize::MAX {
            node = parent[node];
            depth += 1;
        }
        per_length[depth.clamp(1, longest)] += 1;
    }
    // Pulling codes in over-fills the code space; give it back one unit at
    // a time by pairing the surplus code with a shorter one pushed down.
    let space = 1u64 << longest;
    let mut occupied: u64 = (1..=longest)
        .map(|length| u64::from(per_length[length]) << (longest - length))
        .sum();
    while occupied > space && per_length[longest] > 0 {
        per_length[longest] -= 1;
        for length in (1..longest).rev() {
            if per_length[length] > 0 {
                per_length[length] -= 1;
                per_length[length + 1] += 2;
                break;
            }
        }
        occupied -= 1;
    }

    // Shortest codes to the most used symbols.
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by_key(|leaf| (Reverse(weight[*leaf]), symbols[*leaf]));
    let mut lengths = vec![0u8; uses.len()];
    let mut length = 1usize;
    for leaf in order {
        while length < longest && per_length[length] == 0 {
            length += 1;
        }
        lengths[symbols[leaf]] = length as u8;
        per_length[length] = per_length[length].saturating_sub(1);
    }
    lengths
}

/// Canonical codes for `lengths`, bit-reversed so they can be written low
/// bit first like everything else in the stream.
fn codes(lengths: &[u8]) -> Vec<u16> {
    let mut per_length = [0u16; 17];
    for length in lengths {
        per_length[usize::from(*length)] += 1;
    }
    per_length[0] = 0;
    let mut next = [0u16; 17];
    let mut code = 0u16;
    for length in 1..17 {
        code = (code + per_length[length - 1]) << 1;
        next[length] = code;
    }
    lengths
        .iter()
        .map(|length| {
            let length = usize::from(*length);
            if length == 0 {
                return 0;
            }
            let code = next[length];
            next[length] += 1;
            code.reverse_bits() >> (16 - length)
        })
        .collect()
}

/// Code lengths as the code-length alphabet: `(symbol, extra bits, extra
/// value)`, with runs folded into symbols 16, 17 and 18.
fn run_lengths(lengths: &[u8]) -> Vec<(u8, u8, u8)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < lengths.len() {
        let value = lengths[at];
        let mut run = 1;
        while at + run < lengths.len() && lengths[at + run] == value {
            run += 1;
        }
        at += run;
        if value == 0 {
            while run >= 11 {
                let take = run.min(138);
                out.push((18, 7, (take - 11) as u8));
                run -= take;
            }
            if run >= 3 {
                out.push((17, 3, (run - 3) as u8));
                run = 0;
            }
        } else {
            out.push((value, 0, 0));
            run -= 1;
            while run >= 3 {
                let take = run.min(6);
                out.push((16, 2, (take - 3) as u8));
                run -= take;
            }
        }
        for _ in 0..run {
            out.push((value, 0, 0));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read::read;

    /// A picture with gradients, noise and flat runs.
    fn samples(count: usize) -> Vec<u8> {
        let mut seed = 0x1234_5678u32;
        (0..count)
            .map(|at| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                match (at / 97) % 3 {
                    0 => (at / 5) as u8,
                    1 => (seed >> 24) as u8,
                    _ => 200,
                }
            })
            .collect()
    }

    #[test]
    fn every_layout_round_trips_with_and_without_filtering() {
        for layout in [
            Layout::Grey8,
            Layout::GreyAlpha8,
            Layout::Rgb8,
            Layout::Rgba8,
            Layout::Grey16,
            Layout::GreyAlpha16,
            Layout::Rgb16,
            Layout::Rgba16,
        ] {
            for (width, height) in [(1u32, 1u32), (7, 3), (64, 37)] {
                let data = samples(width as usize * height as usize * layout.bytes_per_pixel());
                for filter in [true, false] {
                    let options = WriteOptions {
                        gamma: Some(45455),
                        srgb_intent: Some(0),
                        filter,
                    };
                    let file = write(width, height, layout, &data, &options).expect("encodes");
                    let picture = read(&file).expect("decodes");
                    assert_eq!(picture.layout, layout);
                    assert_eq!((picture.width, picture.height), (width, height));
                    assert_eq!(picture.data, data, "{layout:?} {width}x{height}");
                    assert_eq!(picture.gamma, Some(45455));
                    assert_eq!(picture.srgb_intent, Some(0));
                }
            }
        }
    }

    #[test]
    fn a_smooth_picture_compresses_well_below_raw() {
        let (width, height) = (256usize, 256usize);
        let mut data = Vec::with_capacity(width * height * 3);
        for y in 0..height {
            for x in 0..width {
                data.extend_from_slice(&[x as u8, y as u8, x.midpoint(y) as u8]);
            }
        }
        let file = write(256, 256, Layout::Rgb8, &data, &WriteOptions::default()).expect("encodes");
        assert!(file.len() * 20 < data.len(), "{} bytes", file.len());
        assert_eq!(read(&file).expect("decodes").data, data);
    }

    #[test]
    fn long_inputs_span_blocks_and_distant_matches() {
        // Past one block of tokens, with repeats at every distance.
        let data = samples(300_000);
        let packed = zlib(&data);
        let unpacked = crate::inflate::inflate(&packed[2..], data.len()).expect("inflates");
        assert_eq!(unpacked, data);
        let empty = zlib(&[]);
        assert_eq!(
            crate::inflate::inflate(&empty[2..], 0).expect("inflates"),
            b""
        );
    }

    #[test]
    fn code_lengths_respect_the_limit_and_fill_the_code_space() {
        // Fibonacci weights make the deepest possible tree.
        let mut uses = vec![1u32, 1];
        for at in 2..30 {
            uses.push(uses[at - 1] + uses[at - 2]);
        }
        for longest in [7usize, 15] {
            let lengths = code_lengths(&uses[..if longest == 7 { 19 } else { 30 }], longest);
            assert!(
                lengths
                    .iter()
                    .all(|l| (1..=longest).contains(&usize::from(*l)))
            );
            let filled: u64 = lengths
                .iter()
                .map(|l| 1u64 << (longest - usize::from(*l)))
                .sum();
            assert_eq!(filled, 1 << longest);
        }
        let single = code_lengths(&[0, 0, 5, 0], 15);
        assert_eq!(
            single,
            [1, 0, 1, 0],
            "an unused symbol stands in as the second code"
        );
    }

    #[test]
    fn bad_shapes_are_refused_by_name() {
        let options = WriteOptions::default();
        assert_eq!(
            write(0, 3, Layout::Rgb8, &[], &options),
            Err(EncodeError::ZeroExtent {
                width: 0,
                height: 3
            })
        );
        assert_eq!(
            write(2, 2, Layout::Rgb8, &[0; 11], &options),
            Err(EncodeError::PixelCount {
                expected: 12,
                found: 11
            })
        );
        assert_eq!(
            write(u32::MAX, u32::MAX, Layout::Rgba16, &[], &options),
            Err(EncodeError::TooLarge {
                width: u32::MAX,
                height: u32::MAX
            })
        );
    }

    #[test]
    fn the_public_compressor_writes_a_stream_the_inflater_reads() {
        let data = samples(5000);
        let packed = zlib_compress(&data);
        assert_eq!(&packed[..2], &[0x78, 0x9C]);
        let unpacked = crate::inflate::inflate(&packed[2..], data.len()).expect("inflates");
        assert_eq!(unpacked, data);
    }

    /// Input whose last token completes a block leaves nothing for a
    /// trailing block: that full block must be the final one.
    #[test]
    fn input_filling_a_block_exactly_round_trips() {
        // The first bytes of a de Bruijn sequence over 256 symbols with
        // windows of three: no three-byte window repeats, so every byte is
        // its own literal token and the token count equals the length.
        fn walk(t: usize, p: usize, a: &mut [usize; 4], out: &mut Vec<u8>, want: usize) {
            if out.len() >= want {
                return;
            }
            if t > 3 {
                if 3 % p == 0 {
                    out.extend(a[1..=p].iter().map(|&v| v as u8));
                }
                return;
            }
            a[t] = a[t - p];
            walk(t + 1, p, a, out, want);
            for symbol in a[t - p] + 1..256 {
                a[t] = symbol;
                walk(t + 1, t, a, out, want);
                if out.len() >= want {
                    return;
                }
            }
        }
        let mut data = Vec::new();
        walk(1, 1, &mut [0; 4], &mut data, BLOCK);
        data.truncate(BLOCK);
        assert_eq!(data.len(), BLOCK);
        let packed = zlib(&data);
        let unpacked = crate::inflate::inflate(&packed[2..], data.len()).expect("inflates");
        assert_eq!(unpacked, data);
    }
}
