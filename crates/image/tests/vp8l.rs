//! WebP lossless: streams written here, with every transform and every
//! kind of prefix-code table the format has, checked against the pixels
//! they were made from.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_lossless,
    clippy::doc_markdown,
    clippy::redundant_guards,
    clippy::float_cmp,
    clippy::unreadable_literal,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::many_single_char_names,
    clippy::unnecessary_cast,
    clippy::items_after_statements,
    clippy::trivially_copy_pass_by_ref,
    clippy::precedence,
    clippy::manual_midpoint,
    clippy::manual_bit_width,
    clippy::assertions_on_constants
)]

use renew_image::{DecodeOptions, Error, Limits, decode, decode_with};

// ---- bit writing ---------------------------------------------------------

#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    acc: u64,
    held: u32,
}

impl Bits {
    /// The low `count` bits of `value`, least significant first.
    fn put(&mut self, value: u32, count: u32) {
        self.acc |= u64::from(value & (u32::MAX >> (32 - count.max(1)))) << self.held;
        if count == 0 {
            return;
        }
        self.held += count;
        while self.held >= 8 {
            self.bytes.push(self.acc as u8);
            self.acc >>= 8;
            self.held -= 8;
        }
    }
    fn flag(&mut self, on: bool) {
        self.put(u32::from(on), 1);
    }
    /// A code, most significant bit first.
    fn code(&mut self, value: u32, length: u32) {
        for step in (0..length).rev() {
            self.put((value >> step) & 1, 1);
        }
    }
    fn finish(mut self) -> Vec<u8> {
        if self.held > 0 {
            self.bytes.push(self.acc as u8);
        }
        self.bytes
    }
}

// ---- prefix codes -------------------------------------------------------

/// Lengths for `n` symbols that fill the code space exactly and differ by
/// at most one.
fn even_lengths(n: usize) -> Vec<u8> {
    if n == 1 {
        return vec![1];
    }
    let top = usize::BITS - (n - 1).leading_zeros();
    let short = (1usize << top) - n;
    (0..n)
        .map(|i| if i < short { top as u8 - 1 } else { top as u8 })
        .collect()
}

/// Lengths 1, 2, 3, ... for `n` symbols: the longest, most skewed code.
fn skewed_lengths(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i + 1).min(n - 1) as u8).collect()
}

/// A canonical code over `alphabet` symbols.
struct Code {
    lengths: Vec<u8>,
    codes: Vec<u32>,
    simple: bool,
}

impl Code {
    /// `used` is the sorted set of symbols; `skew` makes the code lopsided.
    fn new(alphabet: usize, used: &[usize], skew: bool) -> Self {
        let mut lengths = vec![0u8; alphabet];
        let spread = if skew {
            skewed_lengths(used.len())
        } else {
            even_lengths(used.len())
        };
        for (symbol, length) in used.iter().zip(spread) {
            lengths[*symbol] = length;
        }
        let mut codes = vec![0u32; alphabet];
        let mut next = 0u32;
        for length in 1..=15u8 {
            for symbol in 0..alphabet {
                if lengths[symbol] == length {
                    codes[symbol] = next;
                    next += 1;
                }
            }
            next <<= 1;
        }
        let simple = used.len() <= 2 && used.iter().all(|s| *s < 256);
        Self {
            lengths,
            codes,
            simple,
        }
    }

    fn write_table(&self, w: &mut Bits) {
        let used: Vec<usize> = (0..self.lengths.len())
            .filter(|s| self.lengths[*s] != 0)
            .collect();
        if self.simple {
            w.flag(true);
            w.flag(used.len() == 2);
            w.flag(used[0] > 1);
            w.put(used[0] as u32, if used[0] > 1 { 8 } else { 1 });
            if used.len() == 2 {
                w.put(used[1] as u32, 8);
            }
            return;
        }
        w.flag(false);
        // The code that describes the lengths: one symbol per distinct
        // length value 0..=15 that occurs.
        let mut present: Vec<usize> = (0..16)
            .filter(|v| self.lengths.contains(&(*v as u8)))
            .collect();
        present.sort_unstable();
        let meta = Code::new(19, &present, false);
        w.put(15, 4);
        for slot in [
            17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
        ] {
            w.put(u32::from(meta.lengths[slot]), 3);
        }
        w.flag(false);
        if present.len() > 1 {
            for length in &self.lengths {
                let symbol = usize::from(*length);
                w.code(meta.codes[symbol], u32::from(meta.lengths[symbol]));
            }
        }
    }

    fn emit(&self, w: &mut Bits, symbol: usize) {
        let used = self.lengths.iter().filter(|l| **l != 0).count();
        if used > 1 {
            w.code(self.codes[symbol], u32::from(self.lengths[symbol]));
        }
    }
}

// ---- entropy-coded images ---------------------------------------------------

struct Meta {
    bits: u32,
    /// One group index per block, in a sub-image of its own.
    groups: Vec<u32>,
    width: usize,
}

struct Style {
    cache_bits: u32,
    skew_green: bool,
}

const PLAIN: Style = Style {
    cache_bits: 0,
    skew_green: false,
};

fn cache_slot(pixel: u32, bits: u32) -> usize {
    (pixel.wrapping_mul(0x1E35_A7BD) >> (32 - bits)) as usize
}

/// One entropy-coded image of literals and colour-cache hits.
fn write_pixels(
    w: &mut Bits,
    width: usize,
    pixels: &[u32],
    style: &Style,
    meta: Option<&Meta>,
    top: bool,
) {
    w.flag(style.cache_bits > 0);
    if style.cache_bits > 0 {
        w.put(style.cache_bits, 4);
    }
    let cache_size = if style.cache_bits > 0 {
        1 << style.cache_bits
    } else {
        0
    };
    if let Some(meta) = meta {
        w.flag(true);
        w.put(meta.bits - 2, 3);
        let image: Vec<u32> = meta.groups.iter().map(|g| g << 8).collect();
        write_pixels(w, meta.width, &image, &PLAIN, None, false);
    } else if top {
        w.flag(false);
    }
    // Symbols per pixel, with the cache simulated as the decoder does.
    let mut cache = vec![0u32; cache_size];
    let mut symbols: Vec<(usize, [usize; 3], bool)> = Vec::new(); // (green|cache, r b a, is_cache)
    for pixel in pixels {
        let (a, r, g, b) = (
            pixel >> 24,
            (pixel >> 16) & 255,
            (pixel >> 8) & 255,
            pixel & 255,
        );
        if style.cache_bits > 0 && cache[cache_slot(*pixel, style.cache_bits)] == *pixel {
            symbols.push((280 + cache_slot(*pixel, style.cache_bits), [0; 3], true));
        } else {
            symbols.push((g as usize, [r as usize, b as usize, a as usize], false));
            if style.cache_bits > 0 {
                cache[cache_slot(*pixel, style.cache_bits)] = *pixel;
            }
        }
    }
    let group_of = |index: usize| -> usize {
        meta.map_or(0, |m| {
            let (x, y) = (index % width, index / width);
            m.groups[(y >> m.bits) * m.width + (x >> m.bits)] as usize
        })
    };
    let group_count = meta.map_or(1, |m| m.groups.iter().max().map_or(0, |g| *g as usize + 1));
    let mut codes = Vec::new();
    for group in 0..group_count {
        let mut sets: [Vec<usize>; 4] = Default::default();
        for (index, (green, rba, is_cache)) in symbols.iter().enumerate() {
            if group_of(index) != group {
                continue;
            }
            sets[0].push(*green);
            if !*is_cache {
                sets[1].push(rba[0]);
                sets[2].push(rba[1]);
                sets[3].push(rba[2]);
            }
        }
        let mut made = Vec::new();
        for (slot, set) in sets.iter_mut().enumerate() {
            set.sort_unstable();
            set.dedup();
            if set.is_empty() {
                set.push(0);
            }
            let alphabet = if slot == 0 { 280 + cache_size } else { 256 };
            made.push(Code::new(
                alphabet,
                set,
                slot == 0 && style.skew_green && (3..=15).contains(&set.len()),
            ));
        }
        made.push(Code::new(40, &[0], false));
        for code in &made {
            code.write_table(w);
        }
        codes.push(made);
    }
    for (index, (green, rba, is_cache)) in symbols.iter().enumerate() {
        let group = &codes[group_of(index)];
        group[0].emit(w, *green);
        if !*is_cache {
            group[1].emit(w, rba[0]);
            group[2].emit(w, rba[1]);
            group[3].emit(w, rba[2]);
        }
    }
}

/// A lossless chunk wrapped as a whole file.
fn file(width: u32, height: u32, stream: Vec<u8>) -> Vec<u8> {
    let mut chunk = vec![0x2F];
    chunk.extend_from_slice(&((width - 1) | ((height - 1) << 14) | (1 << 28)).to_le_bytes());
    chunk.extend(stream);
    if chunk.len() % 2 == 1 {
        chunk.push(0);
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(12 + chunk.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WEBPVP8L");
    out.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
    out.extend(chunk);
    out
}

fn to_rgba(pixels: &[u32]) -> Vec<u8> {
    pixels
        .iter()
        .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, (p >> 24) as u8])
        .collect()
}

fn noise(count: usize, seed: u32) -> Vec<u32> {
    let mut state = seed;
    (0..count)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            // Few distinct colours so tables stay small.
            let v = state >> 24;
            0xFF00_0000 | ((v % 5) * 50) << 16 | ((v % 7) * 30) << 8 | (v % 3) * 100
        })
        .collect()
}

fn check(width: u32, height: u32, original: &[u32], stream: Vec<u8>) {
    let image = decode(&file(width, height, stream)).unwrap();
    assert_eq!((image.width(), image.height()), (width, height));
    assert_eq!(image.data(), &to_rgba(original)[..]);
}

fn channels(p: u32) -> [i32; 4] {
    [
        (p >> 24) as i32,
        ((p >> 16) & 255) as i32,
        ((p >> 8) & 255) as i32,
        (p & 255) as i32,
    ]
}

fn pack(c: [i32; 4]) -> u32 {
    c.iter().fold(0, |acc, v| (acc << 8) | (*v as u32 & 255))
}

fn sub(a: u32, b: u32) -> u32 {
    let (a, b) = (channels(a), channels(b));
    pack([0, 1, 2, 3].map(|i| (a[i] - b[i]) & 255))
}

// ---- tests ------------------------------------------------------------------

#[test]
fn subtract_green_is_undone() {
    let original = noise(8 * 8, 3);
    let coded: Vec<u32> = original
        .iter()
        .map(|p| {
            let c = channels(*p);
            pack([c[0], (c[1] - c[2]) & 255, c[2], (c[3] - c[2]) & 255])
        })
        .collect();
    let mut w = Bits::default();
    w.flag(true);
    w.put(2, 2);
    w.flag(false);
    write_pixels(&mut w, 8, &coded, &PLAIN, None, true);
    check(8, 8, &original, w.finish());
}

/// Every predictor of the format, by its definition.
fn predictor(mode: u32, l: u32, t: u32, tl: u32, tr: u32) -> u32 {
    let avg = |a: u32, b: u32| {
        let (a, b) = (channels(a), channels(b));
        pack([0, 1, 2, 3].map(|i| (a[i] + b[i]) / 2))
    };
    match mode {
        1 => l,
        2 => t,
        3 => tr,
        4 => tl,
        5 => avg(avg(l, tr), t),
        6 => avg(l, tl),
        7 => avg(l, t),
        8 => avg(tl, t),
        9 => avg(t, tr),
        10 => avg(avg(l, tl), avg(t, tr)),
        11 => {
            let (cl, ct, ctl) = (channels(l), channels(t), channels(tl));
            let from_left: i32 = (0..4).map(|i| (ct[i] - ctl[i]).abs()).sum();
            let from_top: i32 = (0..4).map(|i| (cl[i] - ctl[i]).abs()).sum();
            if from_left < from_top { l } else { t }
        }
        12 => {
            let (cl, ct, ctl) = (channels(l), channels(t), channels(tl));
            pack([0, 1, 2, 3].map(|i| (cl[i] + ct[i] - ctl[i]).clamp(0, 255)))
        }
        13 => {
            let (m, ctl) = (channels(avg(l, t)), channels(tl));
            pack([0, 1, 2, 3].map(|i| (m[i] + (m[i] - ctl[i]) / 2).clamp(0, 255)))
        }
        _ => 0xFF00_0000,
    }
}

#[test]
fn every_predictor_mode_is_undone() {
    // 16 blocks of four pixels across (modes 0..=15), two block rows.
    let (width, height) = (64usize, 6usize);
    let original = noise(width * height, 11);
    let mode_at = |x: usize| (x / 4) as u32;
    let mut coded = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let at = y * width + x;
            let predicted = if y == 0 {
                if x == 0 {
                    0xFF00_0000
                } else {
                    original[at - 1]
                }
            } else if x == 0 {
                original[at - width]
            } else {
                predictor(
                    mode_at(x),
                    original[at - 1],
                    original[at - width],
                    original[at - width - 1],
                    original[at - width + 1],
                )
            };
            coded.push(sub(original[at], predicted));
        }
    }
    let blocks: Vec<u32> = (0..32).map(|i| (i % 16) << 8 | 0xFF00_0000).collect();
    let mut w = Bits::default();
    w.flag(true);
    w.put(0, 2);
    w.put(0, 3); // blocks of 4
    write_pixels(&mut w, 16, &blocks, &PLAIN, None, false);
    w.flag(false);
    write_pixels(&mut w, width, &coded, &PLAIN, None, true);
    check(width as u32, height as u32, &original, w.finish());
}

fn delta(multiplier: i32, colour: i32) -> i32 {
    (i32::from(multiplier as i8) * i32::from(colour as i8)) >> 5
}

#[test]
fn the_colour_transform_is_undone() {
    let (width, height) = (8usize, 4usize);
    let original = noise(width * height, 5);
    // One transform element per 4x4 block: green-to-red, green-to-blue and
    // red-to-blue multipliers.
    let elements = [0xFF_30_E0_10u32, 0xFF_F0_20_90];
    let mut coded = Vec::new();
    for (index, pixel) in original.iter().enumerate() {
        let (x, y) = (index % width, index / width);
        let element = elements[(x / 4) + (y / 4)];
        let (g2r, g2b, r2b) = (
            (element & 255) as i32,
            ((element >> 8) & 255) as i32,
            ((element >> 16) & 255) as i32,
        );
        let c = channels(*pixel);
        let red = (c[1] - delta(g2r, c[2])) & 255;
        let blue = (c[3] - delta(g2b, c[2]) - delta(r2b, c[1])) & 255;
        coded.push(pack([c[0], red, c[2], blue]));
    }
    let mut w = Bits::default();
    w.flag(true);
    w.put(1, 2);
    w.put(0, 3);
    write_pixels(&mut w, 2, &elements, &PLAIN, None, false);
    w.flag(false);
    write_pixels(&mut w, width, &coded, &PLAIN, None, true);
    check(width as u32, height as u32, &original, w.finish());
}

#[test]
fn palettes_pack_pixels_by_how_many_colours_there_are() {
    for count in [2usize, 3, 4, 7, 16, 40] {
        let colours: Vec<u32> = (0..count as u32)
            .map(|i| 0xFF00_0000 | (i * 37 % 256) << 16 | (i * 91 % 256) << 8 | (i * 13 % 256))
            .collect();
        let (width, height) = (13usize, 3usize);
        let indices: Vec<usize> = (0..width * height)
            .map(|i| (i * 5 + i / 7) % count)
            .collect();
        let original: Vec<u32> = indices.iter().map(|i| colours[*i]).collect();
        let shift = match count {
            0..=2 => 3,
            3..=4 => 2,
            5..=16 => 1,
            _ => 0,
        };
        let per_pixel = 8 >> shift;
        let packed_width = width.div_ceil(1 << shift);
        let mut packed = vec![0u32; packed_width * height];
        for y in 0..height {
            for x in 0..width {
                let slot = y * packed_width + (x >> shift);
                let value = indices[y * width + x] as u32;
                packed[slot] |= value << ((x & ((1 << shift) - 1)) as u32 * per_pixel);
            }
        }
        let packed: Vec<u32> = packed.iter().map(|v| 0xFF00_0000 | v << 8).collect();
        // The palette is stored as differences.
        let mut deltas = colours.clone();
        for i in (1..count).rev() {
            deltas[i] = sub(colours[i], colours[i - 1]);
        }
        let mut w = Bits::default();
        w.flag(true);
        w.put(3, 2);
        w.put(count as u32 - 1, 8);
        write_pixels(&mut w, count, &deltas, &PLAIN, None, false);
        w.flag(false);
        write_pixels(&mut w, packed_width, &packed, &PLAIN, None, true);
        check(width as u32, height as u32, &original, w.finish());
    }
}

#[test]
fn colour_caches_prefix_groups_and_long_codes() {
    // A cache hit stands for a pixel seen recently; four groups of codes
    // are chosen per 4x4 block; the green code is as lopsided as allowed.
    let (width, height) = (16usize, 8usize);
    let original = noise(width * height, 17);
    let groups: Vec<u32> = (0..8).map(|i| i % 3).collect();
    let meta = Meta {
        bits: 2,
        groups,
        width: 4,
    };
    for (cache_bits, skew) in [(0, false), (4, false), (6, true), (11, true)] {
        let mut w = Bits::default();
        w.flag(false);
        write_pixels(
            &mut w,
            width,
            &original,
            &Style {
                cache_bits,
                skew_green: skew,
            },
            Some(&meta),
            true,
        );
        check(width as u32, height as u32, &original, w.finish());
    }
    // One group, long codes, no cache.
    let mut w = Bits::default();
    w.flag(false);
    let wide: Vec<u32> = (0..width * height)
        .map(|i| 0xFF00_0000 | ((i % 14) as u32 * 17) << 8)
        .collect();
    write_pixels(
        &mut w,
        width,
        &wide,
        &Style {
            cache_bits: 0,
            skew_green: true,
        },
        None,
        true,
    );
    check(width as u32, height as u32, &wide, w.finish());
}

#[test]
fn groups_count_against_the_memory_limit() {
    let (width, height) = (8usize, 8usize);
    let original = noise(width * height, 23);
    let meta = Meta {
        bits: 2,
        groups: (0..4).collect(),
        width: 2,
    };
    let mut w = Bits::default();
    w.flag(false);
    write_pixels(&mut w, width, &original, &PLAIN, Some(&meta), true);
    let bytes = file(width as u32, height as u32, w.finish());
    assert!(decode(&bytes).is_ok());
    let tight = DecodeOptions {
        limits: Limits {
            max_bytes: 4000,
            ..Limits::default()
        },
        ..DecodeOptions::default()
    };
    assert!(matches!(
        decode_with(&bytes, &tight),
        Err(Error::TooLarge { .. })
    ));
}
