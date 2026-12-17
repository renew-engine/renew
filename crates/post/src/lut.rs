//! Three-dimensional colour lookup tables and the `.cube` text format.
//!
//! A LUT maps an input colour to an output colour through a lattice of
//! `size^3` entries, blended between. Grading tools export them as
//! `.cube` text; the stack uploads one as a strip of slices and samples it
//! after (or instead of) tone mapping.

use std::fmt;

/// The smallest lattice a LUT may have.
pub const MIN_LUT_SIZE: u32 = 2;
/// The largest lattice a LUT may have.
pub const MAX_LUT_SIZE: u32 = 65;

/// Why `.cube` text was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CubeError {
    /// No `LUT_3D_SIZE` line came before the data.
    MissingSize,
    /// The file is a one-dimensional LUT, which is not a colour cube.
    OneDimensional,
    /// The size is outside [`MIN_LUT_SIZE`]`..=`[`MAX_LUT_SIZE`].
    BadSize(u32),
    /// A line is neither a known keyword nor three numbers.
    BadLine(usize),
    /// A number is missing, malformed or not finite.
    BadNumber(usize),
    /// The domain is empty or inverted on some channel.
    BadDomain,
    /// A `LUT_3D_SIZE` line (at this line number) after the size was
    /// already declared or after the first entry.
    RepeatedSize(usize),
    /// The number of entries does not equal `size^3`.
    EntryCount {
        /// Entries a cube of the declared size holds.
        expected: usize,
        /// Entries the text holds.
        found: usize,
    },
}

impl fmt::Display for CubeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSize => f.write_str("no LUT_3D_SIZE before the first entry"),
            Self::OneDimensional => f.write_str("one-dimensional LUTs are not supported"),
            Self::BadSize(size) => write!(
                f,
                "LUT size {size} is outside {MIN_LUT_SIZE}..={MAX_LUT_SIZE}"
            ),
            Self::BadLine(line) => write!(f, "line {line} is not a keyword or an entry"),
            Self::BadNumber(line) => write!(f, "line {line} holds a missing or invalid number"),
            Self::BadDomain => f.write_str("the domain is empty or inverted"),
            Self::RepeatedSize(line) => write!(
                f,
                "line {line} declares the size again, after a size or an entry"
            ),
            Self::EntryCount { expected, found } => {
                write!(f, "expected {expected} entries, found {found}")
            }
        }
    }
}

impl std::error::Error for CubeError {}

/// A colour lookup table: `size^3` RGB entries over an input domain.
///
/// Entries are stored red-fastest (red varies first, then green, then
/// blue), the order `.cube` text lists them in.
#[derive(Debug, Clone, PartialEq)]
pub struct Lut3d {
    size: u32,
    entries: Vec<[f32; 3]>,
    domain_min: [f32; 3],
    domain_max: [f32; 3],
}

impl Lut3d {
    /// A LUT of `size` that returns its input unchanged. `size` is
    /// clamped to the supported range.
    #[must_use]
    pub fn identity(size: u32) -> Self {
        Self::from_fn(size, |rgb| rgb)
    }

    /// A LUT of `size` whose entries are `f` evaluated at each lattice
    /// point of the unit cube. `size` is clamped to the supported range.
    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "lattice indices are at most 64")]
    pub fn from_fn(size: u32, mut f: impl FnMut([f32; 3]) -> [f32; 3]) -> Self {
        let size = size.clamp(MIN_LUT_SIZE, MAX_LUT_SIZE);
        let last = (size - 1) as f32;
        let mut entries = Vec::with_capacity((size * size * size) as usize);
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    entries.push(f([r as f32 / last, g as f32 / last, b as f32 / last]));
                }
            }
        }
        Self {
            size,
            entries,
            domain_min: [0.0; 3],
            domain_max: [1.0; 3],
        }
    }

    /// Read `.cube` text.
    ///
    /// Understands `TITLE`, `LUT_3D_SIZE`, `DOMAIN_MIN`, `DOMAIN_MAX`,
    /// `LUT_3D_INPUT_RANGE`, and `LUT_IN_VIDEO_RANGE` /
    /// `LUT_OUT_VIDEO_RANGE` (the table is indexed by, or returns, video
    /// levels 16..=235 of 255; both are converted to full range); `#`
    /// starts a comment and a leading byte-order mark is skipped. The size
    /// is declared once, before the first entry. Every entry must be three
    /// finite numbers and there must be exactly `size^3` of them; reading
    /// stops at the first one too many.
    ///
    /// # Errors
    ///
    /// [`CubeError`] naming the first thing wrong with the text.
    pub fn parse_cube(text: &str) -> Result<Self, CubeError> {
        let mut size: Option<u32> = None;
        let mut domain_min = [0.0_f32; 3];
        let mut domain_max = [1.0_f32; 3];
        let mut entries: Vec<[f32; 3]> = Vec::new();
        let mut expected = 0_usize;
        let mut found = 0_usize;
        let mut video_in = false;
        let mut video_out = false;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);

        for (index, raw) in text.lines().enumerate() {
            let number = index + 1;
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let mut words = line.split_whitespace();
            let Some(first) = words.next() else { continue };
            match first {
                "TITLE" => {}
                "LUT_1D_SIZE" | "LUT_1D_INPUT_RANGE" => return Err(CubeError::OneDimensional),
                "LUT_IN_VIDEO_RANGE" => video_in = true,
                "LUT_OUT_VIDEO_RANGE" => video_out = true,
                "LUT_3D_SIZE" => {
                    if size.is_some() || found > 0 {
                        return Err(CubeError::RepeatedSize(number));
                    }
                    let value: u32 = words
                        .next()
                        .and_then(|word| word.parse().ok())
                        .ok_or(CubeError::BadNumber(number))?;
                    if !(MIN_LUT_SIZE..=MAX_LUT_SIZE).contains(&value) {
                        return Err(CubeError::BadSize(value));
                    }
                    size = Some(value);
                    expected = (value as usize).pow(3);
                    entries.reserve_exact(expected);
                }
                "DOMAIN_MIN" => domain_min = triple(&mut words, number)?,
                "DOMAIN_MAX" => domain_max = triple(&mut words, number)?,
                "LUT_3D_INPUT_RANGE" => {
                    let low = scalar(words.next(), number)?;
                    let high = scalar(words.next(), number)?;
                    domain_min = [low; 3];
                    domain_max = [high; 3];
                }
                _ => {
                    let starts_numeric = first
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.'));
                    if !starts_numeric {
                        return Err(CubeError::BadLine(number));
                    }
                    if size.is_none() {
                        return Err(CubeError::MissingSize);
                    }
                    let r = scalar(Some(first), number)?;
                    let g = scalar(words.next(), number)?;
                    let b = scalar(words.next(), number)?;
                    // The first row too many ends the reading: a file with
                    // far too many rows costs no more than a correct one.
                    found += 1;
                    if found > expected {
                        return Err(CubeError::EntryCount { expected, found });
                    }
                    entries.push([r, g, b]);
                }
            }
        }

        let size = size.ok_or(CubeError::MissingSize)?;
        if found != expected {
            return Err(CubeError::EntryCount { expected, found });
        }
        if (0..3).any(|c| domain_max[c] <= domain_min[c]) {
            return Err(CubeError::BadDomain);
        }
        // Video levels put black at 16 and white at 235 of 255.
        let to_full = |video: f32| (video * 255.0 - 16.0) / 219.0;
        if video_in {
            // The lattice spans video input 0..=1; a full-range value x
            // reads it at (16 + 219 x) / 255, so the ends of the lattice
            // stand for these full-range inputs.
            domain_min = domain_min.map(to_full);
            domain_max = domain_max.map(to_full);
        }
        if video_out {
            for entry in &mut entries {
                *entry = entry.map(to_full);
            }
        }
        Ok(Self {
            size,
            entries,
            domain_min,
            domain_max,
        })
    }

    /// Lattice points per axis.
    #[must_use]
    pub fn size(&self) -> u32 {
        self.size
    }

    /// The input colour mapped to the first lattice point.
    #[must_use]
    pub fn domain_min(&self) -> [f32; 3] {
        self.domain_min
    }

    /// The input colour mapped to the last lattice point.
    #[must_use]
    pub fn domain_max(&self) -> [f32; 3] {
        self.domain_max
    }

    /// The entries, red-fastest.
    #[must_use]
    pub fn entries(&self) -> &[[f32; 3]] {
        &self.entries
    }

    fn entry(&self, r: u32, g: u32, b: u32) -> [f32; 3] {
        let index = (r + self.size * (g + self.size * b)) as usize;
        self.entries.get(index).copied().unwrap_or([0.0; 3])
    }

    /// The LUT's output for `rgb`, blended between the eight surrounding
    /// lattice points. Inputs outside the domain clamp to its faces.
    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "lattice indices are at most 64")]
    pub fn sample(&self, rgb: [f32; 3]) -> [f32; 3] {
        let last = (self.size - 1) as f32;
        let mut low = [0_u32; 3];
        let mut high = [0_u32; 3];
        let mut blend = [0.0_f32; 3];
        for c in 0..3 {
            let span = self.domain_max[c] - self.domain_min[c];
            let unit = ((rgb[c] - self.domain_min[c]) / span).clamp(0.0, 1.0);
            let position = if unit.is_nan() { 0.0 } else { unit * last };
            let floor = position.floor();
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "clamped to 0..=size-1 above"
            )]
            {
                low[c] = floor as u32;
            }
            high[c] = (low[c] + 1).min(self.size - 1);
            blend[c] = position - floor;
        }
        let mut out = [0.0_f32; 3];
        for corner in 0..8_u32 {
            let pick = |axis: usize| {
                if corner >> axis & 1 == 1 {
                    (high[axis], blend[axis])
                } else {
                    (low[axis], 1.0 - blend[axis])
                }
            };
            let (r, wr) = pick(0);
            let (g, wg) = pick(1);
            let (b, wb) = pick(2);
            let weight = wr * wg * wb;
            let entry = self.entry(r, g, b);
            for c in 0..3 {
                out[c] += entry[c] * weight;
            }
        }
        out
    }

    /// The LUT laid out as `size`-square slices, one per blue step, red
    /// along each slice and green down it; `per_row` slices side by side
    /// to a row of slices (see [`slice_layout`]), texel row by texel row.
    /// Cells past the last slice are black. The layout always spans the
    /// unit cube, so a LUT with another domain is resampled into it.
    #[expect(
        clippy::cast_precision_loss,
        clippy::float_cmp,
        reason = "lattice indices are at most 64; the unit domain is compared exactly on purpose, \
                  as any other domain takes the resampling path"
    )]
    fn strip(&self, per_row: u32) -> impl Iterator<Item = [f32; 3]> + '_ {
        let size = self.size;
        let per_row = per_row.clamp(1, size);
        let rows = size.div_ceil(per_row);
        let last = (size - 1) as f32;
        let unit_domain = self.domain_min == [0.0; 3] && self.domain_max == [1.0; 3];
        (0..rows).flat_map(move |row| {
            (0..size).flat_map(move |g| {
                (0..per_row).flat_map(move |column| {
                    let b = row * per_row + column;
                    (0..size).map(move |r| {
                        if b >= size {
                            [0.0; 3]
                        } else if unit_domain {
                            self.entry(r, g, b)
                        } else {
                            self.sample([r as f32 / last, g as f32 / last, b as f32 / last])
                        }
                    })
                })
            })
        })
    }

    /// The layout as half-float RGBA texels, little-endian: full
    /// precision, and room for outputs outside `0..=1`.
    pub(crate) fn strip_rgba16f(&self, per_row: u32) -> Vec<u8> {
        let mut bytes = Vec::with_capacity((self.size * self.size * self.size * 8) as usize);
        for value in self.strip(per_row) {
            for channel in value {
                bytes.extend_from_slice(&half_bits(channel).to_le_bytes());
            }
            bytes.extend_from_slice(&half_bits(1.0).to_le_bytes());
        }
        bytes
    }

    /// The strip as 8-bit RGBA texels, for an adapter without half-float
    /// textures. Outputs are clamped to `0..=1`.
    pub(crate) fn strip_rgba8(&self, per_row: u32) -> Vec<u8> {
        let mut bytes = Vec::with_capacity((self.size * self.size * self.size * 4) as usize);
        for value in self.strip(per_row) {
            for channel in value {
                let scaled = if channel.is_nan() { 0.0 } else { channel };
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "clamped to 0..=255 and rounded"
                )]
                bytes.push((scaled.clamp(0.0, 1.0) * 255.0).round() as u8);
            }
            bytes.push(255);
        }
        bytes
    }
}

/// How a LUT of `size` is laid out in a 2D image no wider than
/// `max_dimension`: slices per row of slices, and rows of slices. A
/// 64-point LUT fits one row of 4096 texels; a 65-point one (the common
/// export size) takes two rows, where a single strip would need 4225.
pub(crate) fn slice_layout(size: u32, max_dimension: u32) -> (u32, u32) {
    let size = size.max(1);
    let per_row = (max_dimension / size).clamp(1, size);
    (per_row, size.div_ceil(per_row))
}

/// The 16-bit float nearest to `value`: round to nearest, ties to even;
/// magnitudes past the largest half saturate to it, and NaN becomes zero.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "every cast is of a value already masked or bounded to its target's range"
)]
pub(crate) fn half_bits(value: f32) -> u16 {
    const LARGEST: u16 = 0x7bff;
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exponent = ((bits >> 23) & 0xff) as i32;
    let mantissa = bits & 0x007f_ffff;
    if exponent == 0xff {
        return if mantissa == 0 { sign | LARGEST } else { 0 };
    }
    // The half's biased exponent.
    let biased = exponent - 127 + 15;
    if biased >= 31 {
        return sign | LARGEST;
    }
    if biased <= 0 {
        // Too small for a normal half: a subnormal, or zero.
        if biased < -10 {
            return sign;
        }
        let whole = mantissa | 0x0080_0000;
        let shift = (14 - biased) as u32;
        let kept = whole >> shift;
        let dropped = whole & ((1 << shift) - 1);
        let tie = 1 << (shift - 1);
        let up = dropped > tie || (dropped == tie && kept & 1 == 1);
        return sign | (kept + u32::from(up)) as u16;
    }
    let kept = ((biased as u32) << 10) | (mantissa >> 13);
    let dropped = mantissa & 0x1fff;
    let up = dropped > 0x1000 || (dropped == 0x1000 && kept & 1 == 1);
    let rounded = kept + u32::from(up);
    if rounded >= 0x7c00 {
        sign | LARGEST
    } else {
        sign | rounded as u16
    }
}

fn scalar(word: Option<&str>, line: usize) -> Result<f32, CubeError> {
    let value: f32 = word
        .and_then(|word| word.parse().ok())
        .ok_or(CubeError::BadNumber(line))?;
    if value.is_finite() {
        Ok(value)
    } else {
        Err(CubeError::BadNumber(line))
    }
}

fn triple<'a>(
    words: &mut impl Iterator<Item = &'a str>,
    line: usize,
) -> Result<[f32; 3], CubeError> {
    Ok([
        scalar(words.next(), line)?,
        scalar(words.next(), line)?,
        scalar(words.next(), line)?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY: &str = "# a comment\nTITLE \"tiny\"\nLUT_3D_SIZE 2\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n\
        0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";

    #[test]
    fn parses_a_cube_and_samples_it_as_identity() {
        let lut = Lut3d::parse_cube(TINY).unwrap();
        assert_eq!(lut.size(), 2);
        let out = lut.sample([0.25, 0.5, 0.75]);
        for (found, expected) in out.iter().zip([0.25, 0.5, 0.75]) {
            assert!((found - expected).abs() < 1e-6, "{out:?}");
        }
    }

    #[test]
    fn refuses_malformed_text() {
        assert_eq!(Lut3d::parse_cube("0 0 0\n"), Err(CubeError::MissingSize));
        assert_eq!(
            Lut3d::parse_cube("LUT_1D_SIZE 4\n"),
            Err(CubeError::OneDimensional)
        );
        assert_eq!(
            Lut3d::parse_cube("LUT_3D_SIZE 900\n"),
            Err(CubeError::BadSize(900))
        );
        assert_eq!(
            Lut3d::parse_cube("LUT_3D_SIZE 2\n0 0 0\n"),
            Err(CubeError::EntryCount {
                expected: 8,
                found: 1
            })
        );
        assert_eq!(
            Lut3d::parse_cube("LUT_3D_SIZE 2\n0 nan 0\n"),
            Err(CubeError::BadNumber(2))
        );
        assert_eq!(
            Lut3d::parse_cube("LUT_3D_SIZE 2\nBOGUS 1\n"),
            Err(CubeError::BadLine(2))
        );
        let too_many = format!("{TINY}0.5 0.5 0.5\n");
        assert_eq!(
            Lut3d::parse_cube(&too_many),
            Err(CubeError::EntryCount {
                expected: 8,
                found: 9
            })
        );
        let inverted = TINY.replace("DOMAIN_MAX 1 1 1", "DOMAIN_MAX 1 0 1");
        assert_eq!(Lut3d::parse_cube(&inverted), Err(CubeError::BadDomain));
    }

    #[test]
    fn strip_orders_slices_by_blue_and_rows_by_green() {
        let lut = Lut3d::identity(3);
        let strip = lut.strip_rgba8(3);
        assert_eq!(strip.len(), 3 * 3 * 3 * 4);
        // Row 1 (green = 0.5), slice 2 (blue = 1), column 1 (red = 0.5).
        let texel = ((3 * 3) + (2 * 3 + 1)) * 4;
        assert_eq!(&strip[texel..texel + 4], &[128, 128, 255, 255]);
    }

    #[test]
    fn halves_round_to_nearest_and_saturate() {
        assert_eq!(half_bits(0.0), 0x0000);
        assert_eq!(half_bits(1.0), 0x3c00);
        assert_eq!(half_bits(0.5), 0x3800);
        assert_eq!(half_bits(-2.0), 0xc000);
        assert_eq!(half_bits(65504.0), 0x7bff);
        assert_eq!(half_bits(1.0e9), 0x7bff);
        assert_eq!(half_bits(f32::NEG_INFINITY), 0xfbff);
        assert_eq!(half_bits(f32::NAN), 0);
        // The smallest subnormal half, and half of it (a tie, to even: zero).
        assert_eq!(half_bits(2.0_f32.powi(-24)), 0x0001);
        assert_eq!(half_bits(2.0_f32.powi(-25)), 0x0000);
        // One third: 0x3555 is the nearest half.
        assert_eq!(half_bits(1.0 / 3.0), 0x3555);
        // Just under two rounds up into the next exponent.
        assert_eq!(half_bits(1.999_999), 0x4000);
        let lut = Lut3d::identity(2);
        let strip = lut.strip_rgba16f(2);
        assert_eq!(strip.len(), 8 * 8);
        // The last texel is white: four halves of one.
        assert_eq!(
            &strip[56..64],
            &[0x00, 0x3c, 0x00, 0x3c, 0x00, 0x3c, 0x00, 0x3c]
        );
    }

    #[test]
    fn an_inconsistent_cube_is_refused_and_surplus_rows_stop_the_reading() {
        // A second size after nine rows of a size-2 table: refused at the
        // ninth row, before the second size is ever read.
        let mut text = String::from("LUT_3D_SIZE 2\n");
        text.push_str(&"0.5 0.5 0.5\n".repeat(9));
        text.push_str("LUT_3D_SIZE 3\n");
        text.push_str(&"0.5 0.5 0.5\n".repeat(18));
        assert_eq!(
            Lut3d::parse_cube(&text),
            Err(CubeError::EntryCount {
                expected: 8,
                found: 9
            })
        );
        assert_eq!(
            Lut3d::parse_cube("LUT_3D_SIZE 2\nLUT_3D_SIZE 3\n"),
            Err(CubeError::RepeatedSize(2))
        );
        // Two million surplus rows cost one row: the error names the first.
        let mut flood = String::from(TINY);
        flood.push_str(&"0 0 0\n".repeat(2_000_000));
        assert_eq!(
            Lut3d::parse_cube(&flood),
            Err(CubeError::EntryCount {
                expected: 8,
                found: 9
            })
        );
    }

    #[test]
    fn real_world_cube_headers_are_read() {
        // A byte-order mark, and a table in video levels both ways.
        let bom = format!("\u{feff}{TINY}");
        assert_eq!(Lut3d::parse_cube(&bom).unwrap().size(), 2);
        // The identity in video levels: each lattice point returns its own
        // (video) coordinate.
        let mut text = String::from("LUT_IN_VIDEO_RANGE\nLUT_OUT_VIDEO_RANGE\nLUT_3D_SIZE 2\n");
        for b in ["0", "1"] {
            for g in ["0", "1"] {
                for r in ["0", "1"] {
                    text.push_str(&[r, g, b, "\n"].join(" "));
                }
            }
        }
        let lut = Lut3d::parse_cube(&text).unwrap();
        // Video in, video out: the identity on full range too.
        for value in [0.0, 0.25, 1.0] {
            let out = lut.sample([value; 3]);
            assert!((out[0] - value).abs() < 1e-5, "{value}: {out:?}");
        }
    }

    #[test]
    fn a_65_point_lut_fits_the_guaranteed_image_width() {
        let (per_row, rows) = slice_layout(65, 4096);
        assert!(per_row * 65 <= 4096 && rows * 65 <= 4096);
        assert!(per_row * rows >= 65);
        assert_eq!(slice_layout(64, 4096), (64, 1));
        let lut = Lut3d::identity(65);
        let bytes = lut.strip_rgba8(per_row);
        assert_eq!(bytes.len(), (per_row * 65 * rows * 65 * 4) as usize);
        // Slice 63 (blue 63/64) starts the second row of slices.
        let row_bytes = (per_row * 65 * 4) as usize;
        let texel = 65 * row_bytes; // second row of slices, green 0, red 0
        // round(63 / 64 * 255) = 251.
        assert_eq!(bytes[texel + 2], 251);
    }

    #[test]
    fn a_domain_is_honoured_when_sampling() {
        let scaled = TINY.replace("DOMAIN_MAX 1 1 1", "DOMAIN_MAX 2 2 2");
        let lut = Lut3d::parse_cube(&scaled).unwrap();
        let out = lut.sample([1.0, 2.0, 0.0]);
        assert!((out[0] - 0.5).abs() < 1e-6 && (out[1] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn an_input_range_sets_one_domain_for_all_three_channels() {
        let text = TINY
            .replace("DOMAIN_MIN 0 0 0\n", "")
            .replace("DOMAIN_MAX 1 1 1", "LUT_3D_INPUT_RANGE -1 3");
        let lut = Lut3d::parse_cube(&text).unwrap();
        assert_eq!(lut.domain_min(), [-1.0; 3]);
        assert_eq!(lut.domain_max(), [3.0; 3]);
        assert_eq!(lut.entries().len(), 8);
        assert_eq!(lut.entries()[1], [1.0, 0.0, 0.0]);
        // The middle of the range reads the middle of the lattice.
        let out = lut.sample([1.0; 3]);
        assert!(out.iter().all(|c| (c - 0.5).abs() < 1e-6), "{out:?}");
        // A range missing its upper end is refused on its own line.
        let short = TINY.replace("DOMAIN_MAX 1 1 1", "LUT_3D_INPUT_RANGE 0");
        assert_eq!(Lut3d::parse_cube(&short), Err(CubeError::BadNumber(5)));
    }

    #[test]
    fn a_lut_over_another_domain_is_resampled_into_the_unit_strip() {
        // The lattice's identity spread over 0..=2 halves its input. The
        // strip always spans the unit cube, so its lattice points are
        // inputs 0 and 1, which read 0 and 0.5.
        let text = TINY.replace("DOMAIN_MAX 1 1 1", "DOMAIN_MAX 2 2 2");
        let lut = Lut3d::parse_cube(&text).unwrap();
        let strip = lut.strip_rgba8(1);
        assert_eq!(strip.len(), 2 * 2 * 2 * 4);
        assert_eq!(&strip[0..4], &[0, 0, 0, 255]);
        // Red 1 of slice 0, green 0: input (1, 0, 0).
        assert_eq!(&strip[4..8], &[128, 0, 0, 255]);
        // The last texel, input (1, 1, 1).
        assert_eq!(&strip[28..32], &[128, 128, 128, 255]);
    }

    #[test]
    fn a_value_that_rounds_past_the_largest_half_saturates() {
        // From 65520 (halfway past the largest half) to just under 65536,
        // round-to-nearest would carry into the infinity's exponent; the
        // value saturates instead.
        assert_eq!(half_bits(65519.0), 0x7bff);
        assert_eq!(half_bits(65520.0), 0x7bff);
        assert_eq!(half_bits(65535.0), 0x7bff);
        assert_eq!(half_bits(-65530.0), 0xfbff);
    }

    #[test]
    fn every_cube_error_says_what_was_wrong_and_where() {
        let cases = [
            (
                CubeError::MissingSize,
                "no LUT_3D_SIZE before the first entry",
            ),
            (
                CubeError::OneDimensional,
                "one-dimensional LUTs are not supported",
            ),
            (CubeError::BadSize(900), "LUT size 900 is outside 2..=65"),
            (CubeError::BadLine(7), "line 7 is not a keyword or an entry"),
            (
                CubeError::BadNumber(4),
                "line 4 holds a missing or invalid number",
            ),
            (CubeError::BadDomain, "the domain is empty or inverted"),
            (
                CubeError::RepeatedSize(3),
                "line 3 declares the size again, after a size or an entry",
            ),
            (
                CubeError::EntryCount {
                    expected: 8,
                    found: 9,
                },
                "expected 8 entries, found 9",
            ),
        ];
        for (error, text) in cases {
            assert_eq!(error.to_string(), text);
        }
    }
}
