//! One parsed font face: table directory, metrics, character map, names.
//!
//! A [`Face`] owns the file's bytes and remembers where the tables are.
//! Nothing is trusted: every read goes through the bounds-checked helpers
//! in this module and a read past the end is "no such glyph" or a named
//! error, never a panic.

use core::ops::Range;
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::cff::Cff;
use crate::error::FontError;
use crate::otl::Layout;
use crate::outline::{Bounds, Outline};

/// Index of a glyph inside one face. Glyph 0 is the face's "missing glyph".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GlyphId(pub u16);

/// Design metrics of a face, in font units (y up).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FaceMetrics {
    /// Font units per em square.
    pub units_per_em: f32,
    /// Distance from the baseline to the top of the line.
    pub ascent: f32,
    /// Distance from the baseline to the bottom of the line; negative.
    pub descent: f32,
    /// Extra distance between the bottom of one line and the top of the next.
    pub line_gap: f32,
    /// Height of flat capital letters; estimated when the face does not say.
    pub cap_height: f32,
    /// Height of flat lowercase letters; estimated when the face does not say.
    pub x_height: f32,
    /// Centre of the underline relative to the baseline; negative is below.
    pub underline_position: f32,
    /// Thickness of the underline.
    pub underline_thickness: f32,
    /// Centre of the strikeout bar above the baseline.
    pub strikeout_position: f32,
    /// Thickness of the strikeout bar.
    pub strikeout_thickness: f32,
    /// Slant in degrees, counter-clockwise from vertical (negative leans right).
    pub italic_angle: f32,
}

/// Line metrics of a face scaled to a pixel size (y down, all lengths positive).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineMetrics {
    /// Pixels from the baseline up to the top of the line.
    pub ascent: f32,
    /// Pixels from the baseline down to the bottom of the line.
    pub descent: f32,
    /// Extra pixels between lines.
    pub line_gap: f32,
    /// `ascent + descent + line_gap`: the natural baseline-to-baseline distance.
    pub line_height: f32,
    /// Pixels from the baseline down to the centre of the underline.
    pub underline_offset: f32,
    /// Underline thickness in pixels.
    pub underline_thickness: f32,
    /// Pixels from the baseline up to the centre of the strikeout bar.
    pub strikeout_offset: f32,
    /// Strikeout thickness in pixels.
    pub strikeout_thickness: f32,
}

#[inline]
pub(crate) fn rd_u8(d: &[u8], o: usize) -> Option<u8> {
    d.get(o).copied()
}

#[inline]
pub(crate) fn rd_u16(d: &[u8], o: usize) -> Option<u16> {
    let b = d.get(o..o.checked_add(2)?)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

#[inline]
pub(crate) fn rd_i16(d: &[u8], o: usize) -> Option<i16> {
    rd_u16(d, o).map(|v| v as i16)
}

#[inline]
pub(crate) fn rd_u32(d: &[u8], o: usize) -> Option<u32> {
    let b = d.get(o..o.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Farthest from the origin, in font units, that an outline coordinate may
/// be. The formats hold 16-bit coordinates; transforms and charstring
/// arithmetic can reach further, and past this nothing is a glyph.
const MAX_COORDINATE: f32 = 1_048_576.0;
/// Largest font file accepted. Keeping files under this makes every offset
/// sum in the parser fit a 32-bit `usize` as well as a 64-bit one.
const MAX_FILE_BYTES: usize = 1 << 30;

/// Number of slots in the kerning pair cache; a power of two.
const KERN_CACHE: usize = 4096;

/// Which character map subtable was chosen.
#[derive(Clone, Copy, Debug)]
struct Cmap {
    /// Absolute offset of the subtable.
    offset: usize,
    /// Its format: 0, 4, 6, 12 or 13.
    format: u16,
    /// True for a Windows symbol encoding (characters live at U+F000).
    symbol: bool,
    /// True for a Macintosh Roman subtable: its codes agree with Unicode
    /// only below 0x80, and only those are looked up in it.
    ascii_only: bool,
}

/// One parsed font face.
///
/// Immutable after parsing and safe to share between threads. Lookups are
/// O(log n) binary searches over the file's own tables; Latin-1 characters
/// and recent kerning pairs are answered from small caches.
#[derive(Debug)]
// The flags are independent facts read from the file, not the states of one machine.
#[allow(clippy::struct_excessive_bools)]
pub struct Face {
    pub(crate) data: Arc<Vec<u8>>,
    pub(crate) glyf: Range<usize>,
    pub(crate) loca: Range<usize>,
    pub(crate) cff: Option<Cff>,
    hmtx: Range<usize>,
    cmap: Option<Cmap>,
    pub(crate) layout: Layout,
    units_per_em: u16,
    pub(crate) long_loca: bool,
    pub(crate) glyph_count: u16,
    h_metrics: u16,
    metrics: FaceMetrics,
    weight: u16,
    bold: bool,
    italic: bool,
    monospace: bool,
    family: String,
    style: String,
    full: String,
    latin1: [u16; 256],
    kern_cache: Vec<AtomicU64>,
}

const fn tag(t: [u8; 4]) -> u32 {
    u32::from_be_bytes(t)
}

/// Finds a table in the directory at `dir`; `Ok(None)` when it is absent.
fn find_table(data: &[u8], dir: usize, name: [u8; 4]) -> Result<Option<Range<usize>>, FontError> {
    let count = usize::from(rd_u16(data, dir + 4).ok_or(FontError::Truncated)?);
    let want = tag(name);
    for i in 0..count {
        let rec = dir + 12 + i * 16;
        let t = rd_u32(data, rec).ok_or(FontError::Truncated)?;
        if t != want {
            continue;
        }
        let offset = rd_u32(data, rec + 8).ok_or(FontError::Truncated)? as usize;
        let length = rd_u32(data, rec + 12).ok_or(FontError::Truncated)? as usize;
        let end = offset
            .checked_add(length)
            .filter(|&e| e <= data.len())
            .ok_or(FontError::BadOffset { table: name })?;
        return Ok(Some(offset..end));
    }
    Ok(None)
}

fn require(
    data: &[u8],
    dir: usize,
    name: [u8; 4],
    min_len: usize,
) -> Result<Range<usize>, FontError> {
    let range = find_table(data, dir, name)?.ok_or(FontError::MissingTable { table: name })?;
    if range.len() < min_len {
        return Err(FontError::BadTable { table: name });
    }
    Ok(range)
}

/// Offset of the table directory for face `index`, and the face count.
fn directory(data: &[u8], index: u32) -> Result<(usize, u32), FontError> {
    let magic = rd_u32(data, 0).ok_or(FontError::Truncated)?;
    match magic {
        // TrueType outlines, Apple's 'true', and OpenType with CFF outlines.
        0x0001_0000 | 0x7472_7565 | 0x4F54_544F => {
            if index != 0 {
                return Err(FontError::FaceIndexOutOfRange);
            }
            Ok((0, 1))
        }
        // 'ttcf': a collection.
        0x7474_6366 => {
            let count = rd_u32(data, 8).ok_or(FontError::Truncated)?;
            if index >= count {
                return Err(FontError::FaceIndexOutOfRange);
            }
            let record = (index as usize)
                .checked_mul(4)
                .and_then(|v| v.checked_add(12))
                .ok_or(FontError::Truncated)?;
            let offset = rd_u32(data, record).ok_or(FontError::Truncated)? as usize;
            let inner = rd_u32(data, offset).ok_or(FontError::Truncated)?;
            if !matches!(inner, 0x0001_0000 | 0x7472_7565 | 0x4F54_544F) {
                return Err(FontError::BadMagic);
            }
            Ok((offset, count))
        }
        _ => Err(FontError::BadMagic),
    }
}

impl Face {
    /// Parses the first (or only) face of a font file.
    ///
    /// # Errors
    ///
    /// A [`FontError`] naming what is wrong with the file.
    pub fn parse(data: Vec<u8>) -> Result<Self, FontError> {
        Self::parse_index(data, 0)
    }

    /// The number of faces in a file: 1 for a plain font, more for a collection.
    ///
    /// # Errors
    ///
    /// [`FontError::BadMagic`] or [`FontError::Truncated`].
    pub fn count_faces(data: &[u8]) -> Result<u32, FontError> {
        directory(data, 0).map(|(_, count)| count)
    }

    /// Parses face `index` of a font file (collections hold several).
    ///
    /// # Errors
    ///
    /// A [`FontError`] naming what is wrong with the file.
    pub fn parse_index(data: Vec<u8>, index: u32) -> Result<Self, FontError> {
        Self::parse_shared(Arc::new(data), index)
    }

    /// Parses face `index` of a font file whose bytes are shared, so that
    /// several faces of one collection keep a single copy of the file.
    ///
    /// # Errors
    ///
    /// A [`FontError`] naming what is wrong with the file.
    pub fn parse_shared(data: Arc<Vec<u8>>, index: u32) -> Result<Self, FontError> {
        if data.len() > MAX_FILE_BYTES {
            return Err(FontError::Unsupported {
                what: "a font file larger than 1 GiB",
            });
        }
        let (dir, _) = directory(&data, index)?;
        let d = data.as_slice();

        let head = require(d, dir, *b"head", 54)?;
        let hhea = require(d, dir, *b"hhea", 36)?;
        let maxp = require(d, dir, *b"maxp", 6)?;
        let hmtx = require(d, dir, *b"hmtx", 4)?;
        let glyf = find_table(d, dir, *b"glyf")?;
        let loca = find_table(d, dir, *b"loca")?;
        // TrueType outlines when the file has them, PostScript outlines otherwise.
        let (glyf, loca, cff) = if let (Some(glyf), Some(loca)) = (glyf, loca) {
            (glyf, loca, None)
        } else if let Some(table) = find_table(d, dir, *b"CFF ")? {
            (0..0, 0..0, Some(Cff::parse(d, table)?))
        } else if find_table(d, dir, *b"CFF2")?.is_some() {
            return Err(FontError::Unsupported {
                what: "variable PostScript (CFF2) outlines",
            });
        } else {
            return Err(FontError::MissingTable { table: *b"glyf" });
        };

        let bad = |t: [u8; 4]| FontError::BadTable { table: t };
        let units_per_em = rd_u16(d, head.start + 18).ok_or(FontError::Truncated)?;
        if !(16..=16384).contains(&units_per_em) {
            return Err(bad(*b"head"));
        }
        let mac_style = rd_u16(d, head.start + 44).ok_or(FontError::Truncated)?;
        let long_loca = match rd_i16(d, head.start + 50).ok_or(FontError::Truncated)? {
            0 => false,
            1 => true,
            _ => return Err(bad(*b"head")),
        };
        let glyph_count = rd_u16(d, maxp.start + 4).ok_or(FontError::Truncated)?;
        if glyph_count == 0 {
            return Err(bad(*b"maxp"));
        }
        let h_metrics = rd_u16(d, hhea.start + 34).ok_or(FontError::Truncated)?;
        if h_metrics == 0 || h_metrics > glyph_count || hmtx.len() < usize::from(h_metrics) * 4 {
            return Err(bad(*b"hmtx"));
        }
        let loca_need = (usize::from(glyph_count) + 1) * if long_loca { 4 } else { 2 };
        if cff.is_none() && loca.len() < loca_need {
            return Err(bad(*b"loca"));
        }
        if let Some(cff) = &cff
            && cff.glyph_count() < u32::from(glyph_count)
        {
            return Err(bad(*b"CFF "));
        }

        let upem = f32::from(units_per_em);
        let mut m = FaceMetrics {
            units_per_em: upem,
            ascent: f32::from(rd_i16(d, hhea.start + 4).unwrap_or(0)),
            descent: f32::from(rd_i16(d, hhea.start + 6).unwrap_or(0)),
            line_gap: f32::from(rd_i16(d, hhea.start + 8).unwrap_or(0)),
            underline_position: -0.1 * upem,
            underline_thickness: 0.05 * upem,
            ..FaceMetrics::default()
        };
        let mut weight = if mac_style & 1 != 0 { 700 } else { 400 };
        let mut bold = mac_style & 1 != 0;
        let mut italic = mac_style & 2 != 0;
        let mut monospace = false;

        if let Some(os2) = find_table(d, dir, *b"OS/2")? {
            let o = os2.start;
            let at = |off: usize| {
                if off + 2 <= os2.len() {
                    rd_i16(d, o + off)
                } else {
                    None
                }
            };
            if let Some(w) = at(4) {
                weight = (w as u16).clamp(1, 1000);
            }
            if let (Some(size), Some(pos)) = (at(26), at(28)) {
                m.strikeout_thickness = f32::from(size);
                m.strikeout_position = f32::from(pos);
            }
            if let Some(sel) = at(62) {
                let sel = sel as u16;
                italic = sel & 0x01 != 0 || italic;
                bold = sel & 0x20 != 0 || bold;
                let typo = (at(68), at(70), at(72));
                let empty = m.ascent == 0.0 && m.descent == 0.0;
                if let (Some(a), Some(de), Some(g)) = typo
                    && (sel & 0x80 != 0 || empty)
                    && (a != 0 || de != 0)
                {
                    m.ascent = f32::from(a);
                    m.descent = f32::from(de);
                    m.line_gap = f32::from(g);
                } else if empty && let (Some(a), Some(de)) = (at(74), at(76)) {
                    // usWinAscent / usWinDescent are unsigned, descent positive-down.
                    m.ascent = f32::from(a as u16);
                    m.descent = -f32::from(de as u16);
                }
            }
            let version = rd_u16(d, o).unwrap_or(0);
            if version >= 2 {
                m.x_height = at(86).map_or(0.0, f32::from);
                m.cap_height = at(88).map_or(0.0, f32::from);
            }
        }
        if m.descent > 0.0 {
            m.descent = -m.descent;
        }
        if m.ascent <= 0.0 && m.descent >= 0.0 {
            m.ascent = 0.8 * upem;
            m.descent = -0.2 * upem;
        }
        if m.cap_height <= 0.0 {
            m.cap_height = 0.7 * upem;
        }
        if m.x_height <= 0.0 {
            m.x_height = 0.5 * upem;
        }
        if m.strikeout_thickness <= 0.0 {
            m.strikeout_thickness = 0.05 * upem;
            m.strikeout_position = 0.5 * m.x_height + 0.5 * m.strikeout_thickness;
        }
        if let Some(post) = find_table(d, dir, *b"post")?.filter(|p| p.len() >= 16) {
            let o = post.start;
            let angle = rd_u32(d, o + 4).unwrap_or(0) as i32;
            m.italic_angle = angle as f32 / 65536.0;
            let thickness = f32::from(rd_i16(d, o + 10).unwrap_or(0));
            if thickness > 0.0 {
                m.underline_thickness = thickness;
                // The table stores the top of the bar; the metric is its centre.
                m.underline_position = f32::from(rd_i16(d, o + 8).unwrap_or(0)) - thickness * 0.5;
            }
            monospace = rd_u32(d, o + 12).unwrap_or(0) != 0;
        }

        let cmap = match find_table(d, dir, *b"cmap")? {
            Some(range) => pick_cmap(d, &range),
            None => None,
        };
        let (family, style, full) = match find_table(d, dir, *b"name")? {
            Some(range) => read_names(d, &range),
            None => (String::new(), String::new(), String::new()),
        };
        let layout = Layout::parse(
            d,
            find_table(d, dir, *b"kern")?,
            find_table(d, dir, *b"GPOS")?,
            find_table(d, dir, *b"GSUB")?,
        );

        let mut face = Self {
            glyf,
            loca,
            cff,
            hmtx,
            cmap,
            layout,
            units_per_em,
            long_loca,
            glyph_count,
            h_metrics,
            metrics: m,
            weight,
            bold,
            italic,
            monospace,
            family,
            style,
            full,
            latin1: [0; 256],
            kern_cache: (0..KERN_CACHE).map(|_| AtomicU64::new(0)).collect(),
            data,
        };
        for c in 0..256u32 {
            face.latin1[c as usize] = face.lookup(c);
        }
        Ok(face)
    }

    /// Font units per em square.
    #[inline]
    #[must_use]
    pub fn units_per_em(&self) -> u16 {
        self.units_per_em
    }

    /// Number of glyphs in the face.
    #[inline]
    #[must_use]
    pub fn glyph_count(&self) -> u16 {
        self.glyph_count
    }

    /// Design metrics in font units.
    #[inline]
    #[must_use]
    pub fn metrics(&self) -> FaceMetrics {
        self.metrics
    }

    /// Pixels per font unit at `size` pixels per em; 0 when `size` is not
    /// a finite number.
    #[inline]
    #[must_use]
    pub fn scale(&self, size: f32) -> f32 {
        if size.is_finite() {
            size / f32::from(self.units_per_em)
        } else {
            0.0
        }
    }

    /// Line metrics in pixels at `size` pixels per em.
    #[must_use]
    pub fn line_metrics(&self, size: f32) -> LineMetrics {
        let s = self.scale(size);
        let m = &self.metrics;
        LineMetrics {
            ascent: m.ascent * s,
            descent: -m.descent * s,
            line_gap: m.line_gap * s,
            line_height: (m.ascent - m.descent + m.line_gap) * s,
            underline_offset: -m.underline_position * s,
            underline_thickness: m.underline_thickness * s,
            strikeout_offset: m.strikeout_position * s,
            strikeout_thickness: m.strikeout_thickness * s,
        }
    }

    /// The glyph for a character, or `None` when the face has none.
    #[inline]
    #[must_use]
    pub fn glyph(&self, ch: char) -> Option<GlyphId> {
        let c = ch as u32;
        let g = if c < 256 {
            self.latin1[c as usize]
        } else {
            self.lookup(c)
        };
        (g != 0).then_some(GlyphId(g))
    }

    /// True when the face has a glyph for the character.
    #[inline]
    #[must_use]
    pub fn has_glyph(&self, ch: char) -> bool {
        self.glyph(ch).is_some()
    }

    /// Character-map lookup; 0 when unmapped or out of range.
    fn lookup(&self, c: u32) -> u16 {
        let Some(cmap) = self.cmap else { return 0 };
        if cmap.ascii_only && c >= 0x80 {
            return 0;
        }
        let mut g = cmap_lookup(&self.data, cmap, c).unwrap_or(0);
        if g == 0 && cmap.symbol && c < 0x100 {
            g = cmap_lookup(&self.data, cmap, c + 0xF000).unwrap_or(0);
        }
        if g < self.glyph_count { g } else { 0 }
    }

    /// Horizontal advance of a glyph in font units; 0 for an out-of-range glyph.
    #[inline]
    #[must_use]
    pub fn advance(&self, glyph: GlyphId) -> f32 {
        if glyph.0 >= self.glyph_count {
            return 0.0;
        }
        let i = usize::from(glyph.0.min(self.h_metrics - 1));
        f32::from(rd_u16(&self.data, self.hmtx.start + i * 4).unwrap_or(0))
    }

    /// Left side bearing of a glyph in font units.
    #[must_use]
    pub fn left_bearing(&self, glyph: GlyphId) -> f32 {
        if glyph.0 >= self.glyph_count {
            return 0.0;
        }
        let n = usize::from(self.h_metrics);
        let g = usize::from(glyph.0);
        let offset = if g < n {
            g * 4 + 2
        } else {
            n * 4 + (g - n) * 2
        };
        if offset + 2 > self.hmtx.len() {
            return 0.0;
        }
        f32::from(rd_i16(&self.data, self.hmtx.start + offset).unwrap_or(0))
    }

    /// Kerning between two adjacent glyphs in font units (negative pulls them
    /// together). Reads `GPOS` pair adjustments when the face has them,
    /// otherwise the `kern` table.
    #[inline]
    #[must_use]
    pub fn kerning(&self, left: GlyphId, right: GlyphId) -> f32 {
        if !self.layout.kerns(left.0) {
            return 0.0;
        }
        let key = (u32::from(left.0) << 16) | u32::from(right.0);
        let slot = (key.wrapping_mul(0x9E37_79B1) >> 20) as usize & (KERN_CACHE - 1);
        let cell = &self.kern_cache[slot];
        let cached = cell.load(Ordering::Relaxed);
        if cached >> 32 == u64::from(key) && cached & 0x1_0000 != 0 {
            return f32::from(cached as u16 as i16);
        }
        let value = self.layout.kerning(&self.data, left.0, right.0);
        let packed = (u64::from(key) << 32) | 0x1_0000 | u64::from(value as u16);
        cell.store(packed, Ordering::Relaxed);
        f32::from(value)
    }

    /// The ligature that replaces the start of `glyphs`, if the face defines
    /// one: the ligature glyph and how many glyphs (two or more) it consumes.
    #[inline]
    #[must_use]
    pub fn ligature(&self, glyphs: &[GlyphId]) -> Option<(GlyphId, usize)> {
        let first = glyphs.first()?;
        if !self.layout.starts_ligature(first.0) {
            return None;
        }
        self.layout
            .ligature(&self.data, glyphs)
            .filter(|(g, _)| g.0 < self.glyph_count)
    }

    /// True when `glyph` can begin a ligature (a cheap pre-check).
    #[inline]
    #[must_use]
    pub fn starts_ligature(&self, glyph: GlyphId) -> bool {
        self.layout.starts_ligature(glyph.0)
    }

    /// The glyph's bounding box in font units, or `None` for a glyph without
    /// an outline (a space) or an invalid index.
    #[must_use]
    pub fn glyph_bounds(&self, glyph: GlyphId) -> Option<Bounds> {
        if self.cff.is_some() {
            // PostScript glyphs carry no stored box: measure the outline.
            let mut outline = Outline::new();
            self.outline(glyph, &mut outline).ok()?;
            return outline.bounds();
        }
        let range = crate::glyf::glyph_range(self, glyph.0).ok()??;
        let d = &self.data;
        let b = Bounds {
            x_min: f32::from(rd_i16(d, range.start + 2)?),
            y_min: f32::from(rd_i16(d, range.start + 4)?),
            x_max: f32::from(rd_i16(d, range.start + 6)?),
            y_max: f32::from(rd_i16(d, range.start + 8)?),
        };
        (b.x_max >= b.x_min && b.y_max >= b.y_min).then_some(b)
    }

    /// Decodes a glyph's outline into `out` (cleared first), in font units.
    ///
    /// A glyph without an outline leaves `out` empty and is not an error.
    ///
    /// # Errors
    ///
    /// [`FontError::GlyphOutOfRange`]; [`FontError::BadGlyph`] for outline
    /// data that contradicts the format or that produces a coordinate which
    /// is not finite or lies more than 2^20 font units from the origin;
    /// [`FontError::TooComplex`] for a glyph past the nesting, component,
    /// point, segment or operator budget.
    pub fn outline(&self, glyph: GlyphId, out: &mut Outline) -> Result<(), FontError> {
        out.clear();
        let mut result = crate::glyf::outline(self, glyph.0, out);
        // Whatever the file computed its way to, an outline leaves here with
        // finite coordinates of a sane size or not at all.
        if result.is_ok() && !out.fits_within(MAX_COORDINATE) {
            result = Err(FontError::BadGlyph);
        }
        if result.is_err() {
            out.clear();
        }
        result
    }

    /// The family name ("Arial"); empty when the face does not carry one.
    #[must_use]
    pub fn family_name(&self) -> &str {
        &self.family
    }

    /// The style name ("Bold Italic"); empty when absent.
    #[must_use]
    pub fn style_name(&self) -> &str {
        &self.style
    }

    /// The full name ("Arial Bold Italic"); empty when absent.
    #[must_use]
    pub fn full_name(&self) -> &str {
        &self.full
    }

    /// Weight class: 400 is regular, 700 bold.
    #[must_use]
    pub fn weight(&self) -> u16 {
        self.weight
    }

    /// True when the face declares itself bold.
    #[must_use]
    pub fn is_bold(&self) -> bool {
        self.bold
    }

    /// True when the face declares itself italic or oblique.
    #[must_use]
    pub fn is_italic(&self) -> bool {
        self.italic
    }

    /// True when the face declares every glyph the same width.
    #[must_use]
    pub fn is_monospace(&self) -> bool {
        self.monospace
    }
}

/// Chooses the best supported Unicode subtable of a `cmap` table.
fn pick_cmap(d: &[u8], table: &Range<usize>) -> Option<Cmap> {
    let count = usize::from(rd_u16(d, table.start + 2)?);
    let mut best: Option<(u32, Cmap)> = None;
    for i in 0..count {
        // A record cut off by the end of the file ends the list; the
        // subtables found before it still count.
        let rec = table.start + 4 + i * 8;
        let (Some(platform), Some(encoding), Some(offset)) =
            (rd_u16(d, rec), rd_u16(d, rec + 2), rd_u32(d, rec + 4))
        else {
            break;
        };
        let Some(offset) = table.start.checked_add(offset as usize) else {
            continue;
        };
        if offset >= table.end {
            continue;
        }
        let Some(format) = rd_u16(d, offset) else {
            continue;
        };
        if !matches!(format, 0 | 4 | 6 | 12 | 13) {
            continue;
        }
        let score = match (platform, encoding) {
            (3, 10) => 6,
            (0, 4 | 6) => 5,
            (3, 1) => 4,
            (0, _) => 3,
            (3, 0) => 2,
            (1, 0) => 1,
            _ => continue,
        };
        // Among equals a 32-bit format covers more than a 16-bit one.
        let score = score * 2 + u32::from(format >= 12);
        if best.is_none_or(|(s, _)| score > s) {
            let symbol = platform == 3 && encoding == 0;
            best = Some((
                score,
                Cmap {
                    offset,
                    format,
                    symbol,
                    ascii_only: platform == 1,
                },
            ));
        }
    }
    best.map(|(_, c)| c)
}

/// Looks a code point up in one character-map subtable.
fn cmap_lookup(d: &[u8], cmap: Cmap, c: u32) -> Option<u16> {
    let o = cmap.offset;
    match cmap.format {
        0 => {
            if c < 256 {
                rd_u8(d, o + 6 + c as usize).map(u16::from)
            } else {
                None
            }
        }
        4 => {
            if c > 0xFFFF {
                return None;
            }
            let c = c as u16;
            let seg_x2 = usize::from(rd_u16(d, o + 6)?) & !1;
            let segs = seg_x2 / 2;
            let ends = o + 14;
            let starts = ends + seg_x2 + 2;
            let deltas = starts + seg_x2;
            let offsets = deltas + seg_x2;
            // First segment whose end code is >= c.
            let (mut lo, mut hi) = (0usize, segs);
            while lo < hi {
                let mid = usize::midpoint(lo, hi);
                if rd_u16(d, ends + mid * 2)? < c {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo >= segs {
                return None;
            }
            let start = rd_u16(d, starts + lo * 2)?;
            if start > c {
                return None;
            }
            let delta = rd_u16(d, deltas + lo * 2)?;
            let range_pos = offsets + lo * 2;
            let range = usize::from(rd_u16(d, range_pos)?);
            if range == 0 {
                return Some(c.wrapping_add(delta));
            }
            let g = rd_u16(d, range_pos + range + usize::from(c - start) * 2)?;
            Some(if g == 0 { 0 } else { g.wrapping_add(delta) })
        }
        6 => {
            let first = u32::from(rd_u16(d, o + 6)?);
            let count = u32::from(rd_u16(d, o + 8)?);
            if c < first || c - first >= count {
                return None;
            }
            rd_u16(d, o + 10 + (c - first) as usize * 2)
        }
        12 | 13 => {
            let groups = rd_u32(d, o + 12)? as usize;
            let base = o + 16;
            let (mut lo, mut hi) = (0usize, groups);
            while lo < hi {
                let mid = usize::midpoint(lo, hi);
                let rec = base.checked_add(mid.checked_mul(12)?)?;
                let start = rd_u32(d, rec)?;
                let end = rd_u32(d, rec + 4)?;
                if c < start {
                    hi = mid;
                } else if c > end {
                    lo = mid + 1;
                } else {
                    let glyph = rd_u32(d, rec + 8)?;
                    let g = if cmap.format == 12 {
                        glyph.checked_add(c - start)?
                    } else {
                        glyph
                    };
                    return u16::try_from(g).ok();
                }
            }
            None
        }
        _ => None,
    }
}

/// Longest name this crate keeps, in UTF-16 units.
const NAME_LIMIT: usize = 256;

/// Reads the family, style and full names, preferring Windows English.
fn read_names(d: &[u8], table: &Range<usize>) -> (String, String, String) {
    let mut out = [
        (0u32, String::new()),
        (0, String::new()),
        (0, String::new()),
    ];
    let count = usize::from(rd_u16(d, table.start + 2).unwrap_or(0));
    let strings = table.start + usize::from(rd_u16(d, table.start + 4).unwrap_or(0));
    for i in 0..count {
        let rec = table.start + 6 + i * 12;
        let (
            Some(platform),
            Some(encoding),
            Some(language),
            Some(name),
            Some(length),
            Some(offset),
        ) = (
            rd_u16(d, rec),
            rd_u16(d, rec + 2),
            rd_u16(d, rec + 4),
            rd_u16(d, rec + 6),
            rd_u16(d, rec + 8),
            rd_u16(d, rec + 10),
        )
        else {
            break;
        };
        let slot = match name {
            1 => 0,
            2 => 1,
            4 => 2,
            _ => continue,
        };
        let score = match (platform, encoding, language) {
            (3, 1 | 10, 0x0409) => 5,
            (3, 1 | 10, _) => 3,
            (0, _, _) => 4,
            (1, 0, 0) => 2,
            _ => continue,
        };
        if score <= out[slot].0 {
            continue;
        }
        let start = strings + usize::from(offset);
        let Some(bytes) = d
            .get(start..start + usize::from(length))
            .filter(|_| start + usize::from(length) <= table.end)
        else {
            continue;
        };
        let text: String = if platform == 1 {
            bytes
                .iter()
                .take(NAME_LIMIT)
                .map(|&b| if b.is_ascii() { b as char } else { '?' })
                .collect()
        } else {
            let units = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .take(NAME_LIMIT)
                .map(|p| u16::from_be_bytes(*p));
            char::decode_utf16(units)
                .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect()
        };
        out[slot] = (score, text);
    }
    let [a, b, c] = out;
    (a.1, b.1, c.1)
}
