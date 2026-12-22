//! Layer III granule decoding (ISO/IEC 11172-3 clause 2.4.3.4, with the
//! lower-sampling-frequency changes of ISO/IEC 13818-3): side information,
//! scale factors, Huffman decoding, requantisation, stereo processing,
//! short-block reordering, alias reduction and the hybrid IMDCT.

use core::f64::consts::PI;
use core::ops::Range;

use crate::bits::BitReader;
use crate::header::{FrameHeader, MpegVersion};
use crate::huffman::{self, BigTable};
use crate::tables::{ALIAS_C, NR_OF_SFB, PRETAB, SFB_LONG, SFB_SHORT, SLEN};

/// Largest magnitude a Huffman-coded value can have: 15 plus 13 linbits.
pub(crate) const MAX_VALUE: usize = 15 + (1 << 13) - 1;

/// Side information of one granule of one channel.
// The flags mirror the bitstream's one-bit fields.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct GranuleInfo {
    pub part2_3_length: u16,
    pub big_values: u16,
    pub global_gain: u8,
    pub scalefac_compress: u16,
    pub window_switching: bool,
    pub block_type: u8,
    pub mixed_block: bool,
    pub table_select: [u8; 3],
    pub subblock_gain: [u8; 3],
    pub region0_count: u8,
    pub region1_count: u8,
    pub preflag: bool,
    pub scalefac_scale: bool,
    pub count1_table_b: bool,
}

impl GranuleInfo {
    /// Whether the granule is coded as three short blocks (possibly mixed).
    pub(crate) fn is_short(&self) -> bool {
        self.window_switching && self.block_type == 2
    }
}

/// Side information of one frame.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct SideInfo {
    pub main_data_begin: u16,
    pub scfsi: [[bool; 4]; 2],
    pub granules: [[GranuleInfo; 2]; 2],
}

/// Parses the side information that follows the header (and CRC).
pub(crate) fn read_side_info(header: &FrameHeader, data: &[u8]) -> SideInfo {
    let mut r = BitReader::new(data);
    let mpeg1 = header.version == MpegVersion::Mpeg1;
    let channels = usize::from(header.channels());
    let mut side = SideInfo::default();
    if mpeg1 {
        side.main_data_begin = r.read(9) as u16;
        r.skip(if channels == 1 { 5 } else { 3 });
        for scfsi in side.scfsi.iter_mut().take(channels) {
            for band in scfsi.iter_mut() {
                *band = r.read_bool();
            }
        }
    } else {
        side.main_data_begin = r.read(8) as u16;
        r.skip(if channels == 1 { 1 } else { 2 });
    }
    for granule in side.granules.iter_mut().take(header.granules()) {
        for g in granule.iter_mut().take(channels) {
            g.part2_3_length = r.read(12) as u16;
            g.big_values = r.read(9) as u16;
            g.global_gain = r.read(8) as u8;
            g.scalefac_compress = r.read(if mpeg1 { 4 } else { 9 }) as u16;
            g.window_switching = r.read_bool();
            if g.window_switching {
                g.block_type = r.read(2) as u8;
                g.mixed_block = r.read_bool();
                g.table_select = [r.read(5) as u8, r.read(5) as u8, 0];
                g.subblock_gain = [r.read(3) as u8, r.read(3) as u8, r.read(3) as u8];
            } else {
                g.table_select = [r.read(5) as u8, r.read(5) as u8, r.read(5) as u8];
                g.region0_count = r.read(4) as u8;
                g.region1_count = r.read(3) as u8;
            }
            if mpeg1 {
                g.preflag = r.read_bool();
            }
            g.scalefac_scale = r.read_bool();
            g.count1_table_b = r.read_bool();
        }
    }
    side
}

/// Scale factors of one granule of one channel. For the right channel of
/// an intensity-stereo frame they double as intensity positions.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ScaleFactors {
    pub long: [u8; 22],
    pub short: [[u8; 3]; 13],
    /// The intensity position that is illegal in each long band (255: none).
    pub illegal_long: [u8; 22],
    /// The intensity position that is illegal in each short band (255: none).
    pub illegal_short: [u8; 13],
    /// Preemphasis flag derived from `scalefac_compress` (MPEG-2 and 2.5).
    pub preflag: bool,
    /// `intensity_scale` of the MPEG-2 intensity-stereo right channel.
    pub intensity_scale: bool,
}

impl ScaleFactors {
    /// All-zero scale factors; MPEG-1 marks position 7 illegal everywhere.
    pub(crate) fn cleared(mpeg1: bool) -> Self {
        let illegal = if mpeg1 { 7 } else { 255 };
        Self {
            long: [0; 22],
            short: [[0; 3]; 13],
            illegal_long: [illegal; 22],
            illegal_short: [illegal; 13],
            preflag: false,
            intensity_scale: false,
        }
    }
}

/// Reads MPEG-1 scale factors. `scfsi` and `granule` select which band
/// groups of granule 1 reuse the values granule 0 left in `sf`.
pub(crate) fn read_scalefactors_mpeg1(
    r: &mut BitReader<'_>,
    g: &GranuleInfo,
    scfsi: [bool; 4],
    granule: usize,
    sf: &mut ScaleFactors,
) {
    let (slen1, slen2) = SLEN[usize::from(g.scalefac_compress & 15)];
    let (slen1, slen2) = (u32::from(slen1), u32::from(slen2));
    if g.is_short() {
        let first_short = if g.mixed_block {
            for value in &mut sf.long[..8] {
                *value = r.read(slen1) as u8;
            }
            3
        } else {
            0
        };
        for (sfb, windows) in sf.short.iter_mut().enumerate().take(12).skip(first_short) {
            let slen = if sfb < 6 { slen1 } else { slen2 };
            for value in windows.iter_mut() {
                *value = r.read(slen) as u8;
            }
        }
    } else {
        const GROUPS: [Range<usize>; 4] = [0..6, 6..11, 11..16, 16..21];
        for (group, range) in GROUPS.into_iter().enumerate() {
            if granule == 1 && scfsi[group] {
                continue;
            }
            let slen = if group < 2 { slen1 } else { slen2 };
            for value in &mut sf.long[range] {
                *value = r.read(slen) as u8;
            }
        }
    }
}

/// Reads MPEG-2 / MPEG-2.5 scale factors (ISO/IEC 13818-3 clause 2.4.3.2).
/// `intensity_right` selects the table variant for the right channel of an
/// intensity-stereo frame.
pub(crate) fn read_scalefactors_lsf(
    r: &mut BitReader<'_>,
    g: &GranuleInfo,
    intensity_right: bool,
    sf: &mut ScaleFactors,
) {
    let sc = u32::from(g.scalefac_compress);
    let (table, slen, preflag) = if intensity_right {
        sf.intensity_scale = sc & 1 != 0;
        let isc = sc >> 1;
        if isc < 180 {
            (3, [isc / 36, (isc % 36) / 6, (isc % 36) % 6, 0], false)
        } else if isc < 244 {
            let s = isc - 180;
            (4, [(s % 64) >> 4, (s % 16) >> 2, s % 4, 0], false)
        } else {
            let s = isc - 244;
            (5, [s / 3, s % 3, 0, 0], false)
        }
    } else if sc < 400 {
        (
            0,
            [(sc >> 4) / 5, (sc >> 4) % 5, (sc % 16) >> 2, sc % 4],
            false,
        )
    } else if sc < 500 {
        let s = sc - 400;
        (1, [(s >> 2) / 5, (s >> 2) % 5, s % 4, 0], false)
    } else {
        let s = sc - 500;
        (2, [s / 3, s % 3, 0, 0], true)
    };
    sf.preflag = preflag;
    let kind = match (g.is_short(), g.mixed_block) {
        (false, _) => 0,
        (true, false) => 1,
        (true, true) => 2,
    };
    let mut slot = 0usize;
    for (&count, &len) in NR_OF_SFB[table][kind].iter().zip(slen.iter()) {
        let illegal = if len == 0 {
            255
        } else {
            ((1u32 << len) - 1) as u8
        };
        for _ in 0..count {
            let value = r.read(len) as u8;
            // The partition counts sum to 21, 36 or 33 slots (checked by the
            // table tests), so every slot names a band below 21 or 12.
            match kind {
                0 => {
                    sf.long[slot] = value;
                    sf.illegal_long[slot] = illegal;
                }
                1 => {
                    sf.short[slot / 3][slot % 3] = value;
                    sf.illegal_short[slot / 3] = illegal;
                }
                _ if slot < 6 => {
                    sf.long[slot] = value;
                    sf.illegal_long[slot] = illegal;
                }
                _ => {
                    let j = slot - 6;
                    sf.short[3 + j / 3][j % 3] = value;
                    sf.illegal_short[3 + j / 3] = illegal;
                }
            }
            slot += 1;
        }
    }
}

/// Why a granule's spectrum could not be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpectrumError {
    ForbiddenTable(u8),
    Overrun,
}

/// Huffman-decodes the quantised spectrum of one granule into `out`, reading
/// until bit `end_bit`. Returns the number of lines decoded; the rest of
/// `out` is zero.
pub(crate) fn read_spectrum(
    r: &mut BitReader<'_>,
    g: &GranuleInfo,
    rate: usize,
    end_bit: usize,
    out: &mut [i32; 576],
) -> Result<usize, SpectrumError> {
    let long = &SFB_LONG[rate];
    let short = &SFB_SHORT[rate];
    let big_end = usize::from(g.big_values).min(288) * 2;
    let (region1, region2) = if g.window_switching {
        let r1 = if g.block_type == 2 && !g.mixed_block {
            usize::from(short[3]) * 3
        } else {
            usize::from(long[8])
        };
        (r1, 576)
    } else {
        let a = (usize::from(g.region0_count) + 1).min(22);
        let b = (usize::from(g.region0_count) + usize::from(g.region1_count) + 2).min(22);
        (usize::from(long[a]), usize::from(long[b]))
    };
    let region1 = region1.min(big_end);
    let region2 = region2.clamp(region1, big_end);
    let regions = [(0, region1), (region1, region2), (region2, big_end)];
    for ((start, end), select) in regions.into_iter().zip(g.table_select) {
        if start >= end {
            continue;
        }
        match huffman::big_table(select) {
            BigTable::Zero => out[start..end].fill(0),
            BigTable::Forbidden => return Err(SpectrumError::ForbiddenTable(select)),
            BigTable::Codes(tree, linbits) => {
                // Region bounds are even, so pairs never straddle them.
                for pair in out[start..end].as_chunks_mut::<2>().0 {
                    let v = huffman::decode(r, tree);
                    let mut x = i32::from(v >> 4);
                    let mut y = i32::from(v & 15);
                    if linbits > 0 && x == 15 {
                        x += r.read(linbits) as i32;
                    }
                    if x != 0 && r.read_bool() {
                        x = -x;
                    }
                    if linbits > 0 && y == 15 {
                        y += r.read(linbits) as i32;
                    }
                    if y != 0 && r.read_bool() {
                        y = -y;
                    }
                    pair[0] = x;
                    pair[1] = y;
                }
            }
        }
    }
    if r.position() > end_bit {
        return Err(SpectrumError::Overrun);
    }
    let tree = huffman::count1_tree(g.count1_table_b);
    let mut k = big_end;
    while k + 4 <= 576 && r.position() < end_bit {
        let v = huffman::decode(r, tree);
        let mut quad = [
            i32::from((v >> 3) & 1),
            i32::from((v >> 2) & 1),
            i32::from((v >> 1) & 1),
            i32::from(v & 1),
        ];
        for q in &mut quad {
            if *q != 0 && r.read_bool() {
                *q = -*q;
            }
        }
        if r.position() > end_bit {
            // The quadruple that crosses the end belongs to stuffing.
            break;
        }
        out[k..k + 4].copy_from_slice(&quad);
        k += 4;
    }
    out[k..].fill(0);
    Ok(k)
}

/// 2^(quarter / 4).
fn pow2_quarter(quarter: i32) -> f32 {
    // 2^0, 2^0.25, 2^0.5, 2^0.75.
    const FRACTION: [f32; 4] = [1.0, 1.189_207_1, core::f32::consts::SQRT_2, 1.681_792_8];
    FRACTION[quarter.rem_euclid(4) as usize] * 2f32.powi(quarter.div_euclid(4))
}

/// Requantises the decoded values: sign(v) * |v|^(4/3) * 2^(gain / 4).
pub(crate) fn requantize(
    g: &GranuleInfo,
    sf: &ScaleFactors,
    rate: usize,
    values: &[i32; 576],
    decoded: usize,
    pow43: &[f32],
    xr: &mut [f32; 576],
) {
    let long = &SFB_LONG[rate];
    let short = &SFB_SHORT[rate];
    let shift = if g.scalefac_scale { 2 } else { 1 };
    let global = i32::from(g.global_gain) - 210;
    let preflag = g.preflag || sf.preflag;
    let decoded = decoded.min(576);
    let dequantize = |v: i32| -> f32 {
        let magnitude = pow43.get(v.unsigned_abs() as usize).copied().unwrap_or(0.0);
        if v < 0 { -magnitude } else { magnitude }
    };
    let long_band = |sfb: usize, end: usize, xr: &mut [f32; 576]| {
        let start = usize::from(long[sfb]);
        let mut s = i32::from(sf.long[sfb]);
        if preflag {
            s += i32::from(PRETAB[sfb]);
        }
        let gain = pow2_quarter(global - (s << shift));
        for i in start..end.min(decoded) {
            xr[i] = dequantize(values[i]) * gain;
        }
    };
    if g.is_short() {
        let long_end = if g.mixed_block {
            3 * usize::from(short[3])
        } else {
            0
        };
        for sfb in 0..22 {
            if usize::from(long[sfb]) >= long_end {
                break;
            }
            long_band(sfb, usize::from(long[sfb + 1]).min(long_end), xr);
        }
        let first = if g.mixed_block { 3 } else { 0 };
        for sfb in first..13 {
            let width = usize::from(short[sfb + 1] - short[sfb]);
            for w in 0..3 {
                let start = 3 * usize::from(short[sfb]) + w * width;
                let s = i32::from(sf.short[sfb][w]);
                let gain = pow2_quarter(global - 8 * i32::from(g.subblock_gain[w]) - (s << shift));
                for i in start..(start + width).min(decoded) {
                    xr[i] = dequantize(values[i]) * gain;
                }
            }
        }
    } else {
        for sfb in 0..22 {
            long_band(sfb, usize::from(long[sfb + 1]), xr);
        }
    }
    xr[decoded..].fill(0.0);
}

/// Intensity-stereo gains `(left, right)` for an intensity position, or
/// `None` when the position is illegal and the band is coded as mid-side
/// or plain stereo.
fn intensity_gains(
    header: &FrameHeader,
    sf: &ScaleFactors,
    position: u8,
    illegal: u8,
) -> Option<(f32, f32)> {
    if header.version == MpegVersion::Mpeg1 {
        if position >= 7 {
            return None;
        }
        let angle = f64::from(position) * PI / 12.0;
        let (s, c) = angle.sin_cos();
        Some(((s / (s + c)) as f32, (c / (s + c)) as f32))
    } else {
        if position == illegal {
            return None;
        }
        // io = 2^(-1/4) or, with intensity_scale, 2^(-1/2).
        let step = if sf.intensity_scale { 0.5 } else { 0.25 };
        if position == 0 {
            Some((1.0, 1.0))
        } else if position % 2 == 1 {
            Some((
                2f64.powf(-step * f64::from(position.div_ceil(2))) as f32,
                1.0,
            ))
        } else {
            Some((1.0, 2f64.powf(-step * f64::from(position / 2)) as f32))
        }
    }
}

fn stereo_band(
    xr: &mut [[f32; 576]; 2],
    range: Range<usize>,
    intensity: Option<(f32, f32)>,
    mid_side: bool,
) {
    let [left, right] = xr;
    let (Some(left), Some(right)) = (left.get_mut(range.clone()), right.get_mut(range)) else {
        return;
    };
    match intensity {
        Some((kl, kr)) => {
            for (l, r) in left.iter_mut().zip(right.iter_mut()) {
                let v = *l;
                *l = v * kl;
                *r = v * kr;
            }
        }
        None if mid_side => {
            for (l, r) in left.iter_mut().zip(right.iter_mut()) {
                let (m, s) = (*l, *r);
                *l = (m + s) * core::f32::consts::FRAC_1_SQRT_2;
                *r = (m - s) * core::f32::consts::FRAC_1_SQRT_2;
            }
        }
        None => {}
    }
}

/// Mid-side and intensity stereo processing of one granule (clause
/// 2.4.3.4.9). `g` and `sf` describe the right channel, whose scale
/// factors carry the intensity positions.
pub(crate) fn stereo(
    header: &FrameHeader,
    g: &GranuleInfo,
    sf: &ScaleFactors,
    rate: usize,
    xr: &mut [[f32; 576]; 2],
) {
    let mid_side = header.mid_side_stereo();
    if !header.intensity_stereo() {
        if mid_side {
            stereo_band(xr, 0..576, None, true);
        }
        return;
    }
    let long = &SFB_LONG[rate];
    let short = &SFB_SHORT[rate];
    let long_range = |sfb: usize| usize::from(long[sfb])..usize::from(long[sfb + 1]);
    let short_range = |sfb: usize, w: usize| {
        let width = usize::from(short[sfb + 1] - short[sfb]);
        let start = 3 * usize::from(short[sfb]) + w * width;
        start..start + width
    };
    let nonzero =
        |xr: &[[f32; 576]; 2], range: Range<usize>| xr[1][range].iter().any(|&v| v != 0.0);
    let long_band = |xr: &mut [[f32; 576]; 2], sfb: usize, end: usize, coded: bool| {
        let range = long_range(sfb);
        let range = range.start..range.end.min(end);
        let gains = if coded {
            let band = sfb.min(20);
            intensity_gains(header, sf, sf.long[band], sf.illegal_long[band])
        } else {
            None
        };
        stereo_band(xr, range, gains, mid_side);
    };

    if !g.is_short() {
        let last = (0..22).rev().find(|&sfb| nonzero(xr, long_range(sfb)));
        let first_intensity = last.map_or(0, |sfb| sfb + 1);
        for sfb in 0..22 {
            long_band(xr, sfb, 576, sfb >= first_intensity);
        }
        return;
    }

    let first_short = if g.mixed_block { 3 } else { 0 };
    let long_end = if g.mixed_block {
        3 * usize::from(short[3])
    } else {
        0
    };
    let mut first_intensity = [first_short; 3];
    let mut short_part_nonzero = false;
    for (w, first) in first_intensity.iter_mut().enumerate() {
        if let Some(sfb) = (first_short..13)
            .rev()
            .find(|&sfb| nonzero(xr, short_range(sfb, w)))
        {
            *first = sfb + 1;
            short_part_nonzero = true;
        }
    }
    if g.mixed_block {
        let long_bands = (0..22).take_while(|&sfb| usize::from(long[sfb]) < long_end);
        let first_long = if short_part_nonzero {
            22
        } else {
            long_bands
                .clone()
                .filter(|&sfb| {
                    nonzero(
                        xr,
                        usize::from(long[sfb])..usize::from(long[sfb + 1]).min(long_end),
                    )
                })
                .last()
                .map_or(0, |sfb| sfb + 1)
        };
        for sfb in long_bands {
            long_band(xr, sfb, long_end, sfb >= first_long);
        }
    }
    for sfb in first_short..13 {
        for (w, &first) in first_intensity.iter().enumerate() {
            let gains = if sfb >= first {
                let band = sfb.min(11);
                intensity_gains(header, sf, sf.short[band][w], sf.illegal_short[band])
            } else {
                None
            };
            stereo_band(xr, short_range(sfb, w), gains, mid_side);
        }
    }
}

/// Precomputed transforms of the hybrid filter bank.
pub(crate) struct Hybrid {
    /// cos(pi / 72 * (2i + 1 + 18) * (2k + 1)), i < 36, k < 18.
    cos_long: [[f32; 18]; 36],
    /// cos(pi / 24 * (2i + 1 + 6) * (2k + 1)), i < 12, k < 6.
    cos_short: [[f32; 6]; 12],
    /// Windows for block types 0 (normal), 1 (start) and 3 (stop); index 2 unused.
    window_long: [[f32; 36]; 4],
    window_short: [f32; 12],
    alias_cs: [f32; 8],
    alias_ca: [f32; 8],
}

impl Hybrid {
    pub(crate) fn new() -> Self {
        let mut cos_long = [[0.0; 18]; 36];
        for (i, row) in cos_long.iter_mut().enumerate() {
            for (k, c) in row.iter_mut().enumerate() {
                *c = (PI / 72.0 * (2 * i + 1 + 18) as f64 * (2 * k + 1) as f64).cos() as f32;
            }
        }
        let mut cos_short = [[0.0; 6]; 12];
        for (i, row) in cos_short.iter_mut().enumerate() {
            for (k, c) in row.iter_mut().enumerate() {
                *c = (PI / 24.0 * (2 * i + 1 + 6) as f64 * (2 * k + 1) as f64).cos() as f32;
            }
        }
        let sin36 = |i: usize| (PI / 36.0 * (i as f64 + 0.5)).sin() as f32;
        let sin12 = |i: usize| (PI / 12.0 * (i as f64 + 0.5)).sin() as f32;
        let mut window_long = [[0.0; 36]; 4];
        for i in 0..36 {
            window_long[0][i] = sin36(i);
            window_long[1][i] = match i {
                0..18 => sin36(i),
                18..24 => 1.0,
                24..30 => sin12(i - 18),
                _ => 0.0,
            };
            window_long[3][i] = match i {
                0..6 => 0.0,
                6..12 => sin12(i - 6),
                12..18 => 1.0,
                _ => sin36(i),
            };
        }
        let mut window_short = [0.0; 12];
        for (i, w) in window_short.iter_mut().enumerate() {
            *w = sin12(i);
        }
        let mut alias_cs = [0.0; 8];
        let mut alias_ca = [0.0; 8];
        for (i, &c) in ALIAS_C.iter().enumerate() {
            let norm = (1.0 + c * c).sqrt();
            alias_cs[i] = (1.0 / norm) as f32;
            alias_ca[i] = (c / norm) as f32;
        }
        Self {
            cos_long,
            cos_short,
            window_long,
            window_short,
            alias_cs,
            alias_ca,
        }
    }

    /// Number of subbands a mixed block codes as long blocks: the lines
    /// below the third short band (two subbands, four at 8 kHz).
    fn mixed_long_subbands(rate: usize) -> usize {
        3 * usize::from(SFB_SHORT[rate][3]) / 18
    }

    /// Reorders short-block lines from band-window order into the
    /// subband-window order the short IMDCT reads: subband `sb`, window
    /// `w`, line `k` lands at `sb * 18 + w * 6 + k`.
    pub(crate) fn reorder(
        g: &GranuleInfo,
        rate: usize,
        xr: &mut [f32; 576],
        scratch: &mut [f32; 576],
    ) {
        if !g.is_short() {
            return;
        }
        let short = &SFB_SHORT[rate];
        let first = if g.mixed_block { 3 } else { 0 };
        let start = 3 * usize::from(short[first]);
        for sfb in first..13 {
            let base = usize::from(short[sfb]);
            let width = usize::from(short[sfb + 1]) - base;
            for w in 0..3 {
                let src = 3 * base + w * width;
                for k in 0..width {
                    let f = base + k;
                    scratch[(f / 6) * 18 + w * 6 + f % 6] = xr[src + k];
                }
            }
        }
        xr[start..].copy_from_slice(&scratch[start..]);
    }

    /// Alias-reduction butterflies between adjacent long-block subbands.
    pub(crate) fn alias_reduce(&self, g: &GranuleInfo, rate: usize, xr: &mut [f32; 576]) {
        let subbands = if !g.is_short() {
            32
        } else if g.mixed_block {
            Self::mixed_long_subbands(rate)
        } else {
            return;
        };
        for sb in 1..subbands.min(32) {
            let edge = sb * 18;
            for i in 0..8 {
                let upper = xr[edge - 1 - i];
                let lower = xr[edge + i];
                xr[edge - 1 - i] = upper * self.alias_cs[i] - lower * self.alias_ca[i];
                xr[edge + i] = lower * self.alias_cs[i] + upper * self.alias_ca[i];
            }
        }
    }

    /// IMDCT, windowing, overlap-add and frequency inversion for all 32
    /// subbands. `out[t][sb]` receives the subband samples for synthesis.
    pub(crate) fn transform(
        &self,
        g: &GranuleInfo,
        rate: usize,
        xr: &[f32; 576],
        overlap: &mut [f32; 576],
        out: &mut [[f32; 32]; 18],
    ) {
        let long_subbands = if !g.is_short() {
            32
        } else if g.mixed_block {
            Self::mixed_long_subbands(rate)
        } else {
            0
        };
        let long_type = if g.window_switching && g.block_type != 2 {
            usize::from(g.block_type)
        } else {
            0
        };
        // With the mixed flag set, the lowest subbands use the normal window
        // whatever the block type (start and stop blocks included).
        let normal_below = if g.window_switching && g.mixed_block {
            Self::mixed_long_subbands(rate)
        } else {
            0
        };
        for sb in 0..32 {
            let input = &xr[sb * 18..sb * 18 + 18];
            let prev = &mut overlap[sb * 18..sb * 18 + 18];
            let mut z = [0.0f32; 36];
            if input.iter().any(|&v| v != 0.0) {
                if sb < long_subbands {
                    let window = &self.window_long[if sb < normal_below { 0 } else { long_type }];
                    for (i, zi) in z.iter_mut().enumerate() {
                        let row = &self.cos_long[i];
                        let mut sum = 0.0f32;
                        for k in 0..18 {
                            sum += input[k] * row[k];
                        }
                        *zi = sum * window[i];
                    }
                } else {
                    for w in 0..3 {
                        let x = &input[w * 6..w * 6 + 6];
                        for i in 0..12 {
                            let row = &self.cos_short[i];
                            let mut sum = 0.0f32;
                            for k in 0..6 {
                                sum += x[k] * row[k];
                            }
                            z[6 + 6 * w + i] += sum * self.window_short[i];
                        }
                    }
                }
            }
            for i in 0..18 {
                let mut sample = z[i] + prev[i];
                prev[i] = z[i + 18];
                if sb & 1 == 1 && i & 1 == 1 {
                    sample = -sample;
                }
                out[i][sb] = sample;
            }
        }
    }
}

#[test]
fn intensity_positions_use_the_right_channel_table_and_alternate_sides() {
    let header = FrameHeader::parse([0xff, 0xf3, 0x80, 0x50]).expect("MPEG-2 joint stereo");
    // All three long-block tables with one bit per first-group value and
    // zero bits in the other groups, alternating the intensity scale.
    for (scalefac_compress, count, scale) in [(72, 7, false), (393, 6, true), (494, 8, false)] {
        let mut r = BitReader::new(&[0xFF; 8]);
        let mut sf = ScaleFactors::cleared(false);
        let info = GranuleInfo {
            scalefac_compress,
            ..GranuleInfo::default()
        };
        read_scalefactors_lsf(&mut r, &info, true, &mut sf);
        assert_eq!(r.position(), count);
        assert_eq!(sf.intensity_scale, scale);
        assert_eq!(&sf.long[..count], &vec![1; count]);
        assert_eq!(sf.long[count], 0);
        assert_eq!(intensity_gains(&header, &sf, 1, sf.illegal_long[0]), None);
        let half = if scale { 2 } else { 4 };
        assert_eq!(
            intensity_gains(&header, &sf, 2 * half - 1, 15),
            Some((0.5, 1.0))
        );
        assert_eq!(
            intensity_gains(&header, &sf, 2 * half, 15),
            Some((1.0, 0.5))
        );
    }
}

#[test]
fn an_out_of_range_stereo_band_leaves_both_channels_untouched() {
    let mut data = [[1.0; 576], [2.0; 576]];
    let before = data;
    stereo_band(&mut data, 570..577, None, true);
    assert_eq!(data, before);
}
