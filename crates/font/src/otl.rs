//! Pair kerning (`GPOS` lookup type 2, both formats, and the `kern` table)
//! and standard ligatures (`GSUB` lookup type 4).
//!
//! The tables are located once at parse time; the lookups themselves read
//! the file's bytes through bounds-checked reads every time.

use core::ops::Range;

use crate::face::{GlyphId, rd_i16, rd_u16, rd_u32};

/// Most pair-adjustment subtables remembered per face.
const MAX_PAIR_SUBTABLES: usize = 512;
/// Most ligature subtables remembered per face.
const MAX_LIGATURE_SUBTABLES: usize = 64;
/// Most ligatures examined in one ligature set (real sets hold a handful).
const MAX_LIGATURES_PER_SET: usize = 512;
/// Records walked while collecting a feature's lookups. Tables can alias
/// each other, so a tiny file can describe an enormous script list.
const FEATURE_WALK_BUDGET: u32 = 200_000;
/// Most `kern` subtables remembered per face.
const MAX_KERN_SUBTABLES: usize = 32;
/// Work allowed while building the "which glyphs take part" bit sets.
const MARK_BUDGET: u32 = 2_000_000;

const WORDS: usize = 65536 / 64;

/// A set of glyph ids, one bit each.
#[derive(Debug)]
struct GlyphSet(Vec<u64>);

impl GlyphSet {
    fn empty() -> Self {
        Self(vec![0; WORDS])
    }

    #[inline]
    fn has(&self, glyph: u16) -> bool {
        self.0[usize::from(glyph >> 6)] & (1 << (glyph & 63)) != 0
    }

    #[inline]
    fn set(&mut self, glyph: u16) {
        self.0[usize::from(glyph >> 6)] |= 1 << (glyph & 63);
    }

    fn fill(&mut self) {
        self.0.fill(u64::MAX);
    }
}

/// One pair-adjustment subtable and the lookup it belongs to.
#[derive(Clone, Copy, Debug)]
struct PairSubtable {
    offset: usize,
    lookup: u16,
}

/// Where a face's kerning and ligature data lives.
#[derive(Debug)]
pub(crate) struct Layout {
    /// `kern` format 0 subtables: offset of the first pair, pair count.
    kern: Vec<(usize, usize)>,
    pairs: Vec<PairSubtable>,
    ligatures: Vec<usize>,
    kern_left: GlyphSet,
    ligature_first: GlyphSet,
}

impl Layout {
    pub(crate) fn parse(
        d: &[u8],
        kern: Option<Range<usize>>,
        gpos: Option<Range<usize>>,
        gsub: Option<Range<usize>>,
    ) -> Self {
        let mut layout = Self {
            kern: Vec::new(),
            pairs: Vec::new(),
            ligatures: Vec::new(),
            kern_left: GlyphSet::empty(),
            ligature_first: GlyphSet::empty(),
        };
        let mut budget = MARK_BUDGET;
        let mut lookups = Vec::new();
        let mut subtables = Vec::new();

        if let Some(gpos) = gpos {
            feature_lookups(d, &gpos, *b"kern", &mut lookups);
            for &lookup in &lookups {
                subtables.clear();
                lookup_subtables(d, &gpos, lookup, 2, 9, &mut subtables);
                for &offset in &subtables {
                    if layout.pairs.len() < MAX_PAIR_SUBTABLES {
                        layout.pairs.push(PairSubtable { offset, lookup });
                        let coverage = rd_u16(d, offset + 2).map_or(0, usize::from);
                        mark_coverage(d, offset + coverage, &mut layout.kern_left, &mut budget);
                    }
                }
            }
        }
        if layout.pairs.is_empty()
            && let Some(kern) = kern
        {
            parse_kern(d, &kern, &mut layout.kern);
            for &(pairs, count) in &layout.kern {
                for i in 0..count {
                    if budget == 0 {
                        layout.kern_left.fill();
                        break;
                    }
                    budget -= 1;
                    if let Some(left) = rd_u16(d, pairs + i * 6) {
                        layout.kern_left.set(left);
                    }
                }
            }
        }
        if let Some(gsub) = gsub {
            lookups.clear();
            feature_lookups(d, &gsub, *b"liga", &mut lookups);
            for &lookup in &lookups {
                subtables.clear();
                lookup_subtables(d, &gsub, lookup, 4, 7, &mut subtables);
                for &offset in &subtables {
                    if layout.ligatures.len() < MAX_LIGATURE_SUBTABLES {
                        layout.ligatures.push(offset);
                        let coverage = rd_u16(d, offset + 2).map_or(0, usize::from);
                        mark_coverage(
                            d,
                            offset + coverage,
                            &mut layout.ligature_first,
                            &mut budget,
                        );
                    }
                }
            }
        }
        layout
    }

    /// True when `left` can be the left glyph of any kerning pair.
    #[inline]
    pub(crate) fn kerns(&self, left: u16) -> bool {
        self.kern_left.has(left)
    }

    /// True when `glyph` can be the first glyph of a ligature.
    #[inline]
    pub(crate) fn starts_ligature(&self, glyph: u16) -> bool {
        self.ligature_first.has(glyph)
    }

    /// Kerning for a pair in font units, clamped to `i16`.
    pub(crate) fn kerning(&self, d: &[u8], left: u16, right: u16) -> i16 {
        let mut total = 0i32;
        if self.pairs.is_empty() {
            let key = (u32::from(left) << 16) | u32::from(right);
            for &(pairs, count) in &self.kern {
                total += kern_pair(d, pairs, count, key).unwrap_or(0);
            }
        } else {
            // Within one lookup the first subtable that applies wins;
            // separate lookups add up.
            let mut lookup = None;
            let mut applied = false;
            for sub in &self.pairs {
                if lookup != Some(sub.lookup) {
                    lookup = Some(sub.lookup);
                    applied = false;
                }
                if applied {
                    continue;
                }
                if let Some(v) = pair_value(d, sub.offset, left, right) {
                    total += v;
                    applied = true;
                }
            }
        }
        total.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
    }

    /// The first ligature matching the start of `glyphs`.
    pub(crate) fn ligature(&self, d: &[u8], glyphs: &[GlyphId]) -> Option<(GlyphId, usize)> {
        self.ligatures
            .iter()
            .find_map(|&sub| ligature_in(d, sub, glyphs))
    }
}

/// Collects the lookup indices of feature `feature` for the default language
/// of the default, Latin, Cyrillic and Greek scripts, in lookup order.
fn feature_lookups(d: &[u8], table: &Range<usize>, feature: [u8; 4], out: &mut Vec<u16>) {
    const SCRIPTS: [[u8; 4]; 4] = [*b"DFLT", *b"latn", *b"cyrl", *b"grek"];
    let _ = (|| -> Option<()> {
        let base = table.start;
        let script_list = base + usize::from(rd_u16(d, base + 4)?);
        let feature_list = base + usize::from(rd_u16(d, base + 6)?);
        let feature_count = usize::from(rd_u16(d, feature_list)?);
        let script_count = usize::from(rd_u16(d, script_list)?);
        let wanted = u32::from_be_bytes(feature);
        let mut budget = FEATURE_WALK_BUDGET;
        let mut spend = |n: usize| {
            budget = budget.saturating_sub(n.max(1) as u32);
            (budget > 0).then_some(())
        };
        let known = (0..script_count).any(|i| {
            rd_u32(d, script_list + 2 + i * 6).is_some_and(|t| SCRIPTS.contains(&t.to_be_bytes()))
        });
        for i in 0..script_count {
            let rec = script_list + 2 + i * 6;
            let tag = rd_u32(d, rec)?.to_be_bytes();
            if (known && !SCRIPTS.contains(&tag)) || (!known && i != 0) {
                continue;
            }
            spend(1)?;
            let script = script_list + usize::from(rd_u16(d, rec + 4)?);
            let mut lang = usize::from(rd_u16(d, script)?);
            if lang == 0 {
                if rd_u16(d, script + 2)? == 0 {
                    continue;
                }
                lang = usize::from(rd_u16(d, script + 8)?);
            }
            let lang = script + lang;
            let required = rd_u16(d, lang + 2)?;
            let count = usize::from(rd_u16(d, lang + 4)?);
            let indices = (0..count).filter_map(|k| rd_u16(d, lang + 6 + k * 2));
            for index in indices.chain((required != 0xFFFF).then_some(required)) {
                spend(1)?;
                let index = usize::from(index);
                if index >= feature_count {
                    continue;
                }
                let rec = feature_list + 2 + index * 6;
                if rd_u32(d, rec)? != wanted {
                    continue;
                }
                let feat = feature_list + usize::from(rd_u16(d, rec + 4)?);
                let lookups = usize::from(rd_u16(d, feat + 2)?);
                spend(lookups)?;
                for k in 0..lookups {
                    let lookup = rd_u16(d, feat + 4 + k * 2)?;
                    if out.len() < 256 && !out.contains(&lookup) {
                        out.push(lookup);
                    }
                }
            }
        }
        Some(())
    })();
    out.sort_unstable();
}

/// Collects the subtables of type `wanted` of one lookup, following
/// extension subtables of type `extension`.
fn lookup_subtables(
    d: &[u8],
    table: &Range<usize>,
    lookup: u16,
    wanted: u16,
    extension: u16,
    out: &mut Vec<usize>,
) {
    let _ = (|| -> Option<()> {
        let list = table.start + usize::from(rd_u16(d, table.start + 8)?);
        if lookup >= rd_u16(d, list)? {
            return None;
        }
        let lookup = list + usize::from(rd_u16(d, list + 2 + usize::from(lookup) * 2)?);
        let kind = rd_u16(d, lookup)?;
        if kind != wanted && kind != extension {
            return None;
        }
        let count = usize::from(rd_u16(d, lookup + 4)?);
        for i in 0..count {
            let sub = lookup + usize::from(rd_u16(d, lookup + 6 + i * 2)?);
            if kind == wanted {
                out.push(sub);
            } else if kind == extension && rd_u16(d, sub)? == 1 && rd_u16(d, sub + 2)? == wanted {
                // Kept only when it lands inside the file, so that every
                // later offset from it is a small sum.
                let target = sub.checked_add(rd_u32(d, sub + 4)? as usize)?;
                if target < d.len() {
                    out.push(target);
                }
            }
            if out.len() >= 1024 {
                break;
            }
        }
        Some(())
    })();
}

/// Position of `glyph` in a coverage table.
fn coverage_index(d: &[u8], coverage: usize, glyph: u16) -> Option<usize> {
    let count = usize::from(rd_u16(d, coverage + 2)?);
    let (mut lo, mut hi) = (0usize, count);
    match rd_u16(d, coverage)? {
        1 => {
            while lo < hi {
                let mid = usize::midpoint(lo, hi);
                let g = rd_u16(d, coverage + 4 + mid * 2)?;
                match g.cmp(&glyph) {
                    core::cmp::Ordering::Less => lo = mid + 1,
                    core::cmp::Ordering::Greater => hi = mid,
                    core::cmp::Ordering::Equal => return Some(mid),
                }
            }
            None
        }
        2 => {
            while lo < hi {
                let mid = usize::midpoint(lo, hi);
                let rec = coverage + 4 + mid * 6;
                let start = rd_u16(d, rec)?;
                let end = rd_u16(d, rec + 2)?;
                if glyph < start {
                    hi = mid;
                } else if glyph > end {
                    lo = mid + 1;
                } else {
                    return Some(usize::from(rd_u16(d, rec + 4)?) + usize::from(glyph - start));
                }
            }
            None
        }
        _ => None,
    }
}

/// Adds every glyph of a coverage table to `set`; fills the set when the
/// table is too large to walk within `budget`.
fn mark_coverage(d: &[u8], coverage: usize, set: &mut GlyphSet, budget: &mut u32) {
    let (Some(format), Some(count)) = (rd_u16(d, coverage), rd_u16(d, coverage + 2)) else {
        return;
    };
    for i in 0..usize::from(count) {
        let (start, end) = match format {
            1 => match rd_u16(d, coverage + 4 + i * 2) {
                Some(g) => (g, g),
                None => return,
            },
            2 => match (
                rd_u16(d, coverage + 4 + i * 6),
                rd_u16(d, coverage + 6 + i * 6),
            ) {
                (Some(s), Some(e)) if s <= e => (s, e),
                (Some(_), Some(_)) => continue,
                _ => return,
            },
            _ => return,
        };
        let span = u32::from(end - start) + 1;
        if *budget < span {
            *budget = 0;
            set.fill();
            return;
        }
        *budget -= span;
        for g in start..=end {
            set.set(g);
        }
    }
}

/// Class of `glyph` in a class definition table; 0 when unlisted.
fn class_of(d: &[u8], class_def: usize, glyph: u16) -> u16 {
    (|| -> Option<u16> {
        match rd_u16(d, class_def)? {
            1 => {
                let start = rd_u16(d, class_def + 2)?;
                let count = rd_u16(d, class_def + 4)?;
                if glyph < start || glyph - start >= count {
                    return None;
                }
                rd_u16(d, class_def + 6 + usize::from(glyph - start) * 2)
            }
            2 => {
                let (mut lo, mut hi) = (0usize, usize::from(rd_u16(d, class_def + 2)?));
                while lo < hi {
                    let mid = usize::midpoint(lo, hi);
                    let rec = class_def + 4 + mid * 6;
                    if glyph < rd_u16(d, rec)? {
                        hi = mid;
                    } else if glyph > rd_u16(d, rec + 2)? {
                        lo = mid + 1;
                    } else {
                        return rd_u16(d, rec + 4);
                    }
                }
                None
            }
            _ => None,
        }
    })()
    .unwrap_or(0)
}

/// The horizontal advance adjustment one pair subtable gives a pair, or
/// `None` when the subtable does not apply to it.
fn pair_value(d: &[u8], sub: usize, left: u16, right: u16) -> Option<i32> {
    let format = rd_u16(d, sub)?;
    let coverage = sub + usize::from(rd_u16(d, sub + 2)?);
    let format1 = rd_u16(d, sub + 4)?;
    let format2 = rd_u16(d, sub + 6)?;
    let size1 = format1.count_ones() as usize * 2;
    let size2 = format2.count_ones() as usize * 2;
    // The x-advance field sits after the x- and y-placement fields.
    let advance = (format1 & 0x4 != 0).then(|| (format1 & 0x3).count_ones() as usize * 2);
    let read = |record: usize| match advance {
        Some(o) => rd_i16(d, record.saturating_add(o)).map(i32::from),
        None => Some(0),
    };
    let index = coverage_index(d, coverage, left)?;
    match format {
        1 => {
            if index >= usize::from(rd_u16(d, sub + 8)?) {
                return None;
            }
            let set = sub + usize::from(rd_u16(d, sub + 10 + index * 2)?);
            let step = 2 + size1 + size2;
            let (mut lo, mut hi) = (0usize, usize::from(rd_u16(d, set)?));
            while lo < hi {
                let mid = usize::midpoint(lo, hi);
                let rec = set + 2 + mid * step;
                let second = rd_u16(d, rec)?;
                match second.cmp(&right) {
                    core::cmp::Ordering::Less => lo = mid + 1,
                    core::cmp::Ordering::Greater => hi = mid,
                    core::cmp::Ordering::Equal => return read(rec + 2),
                }
            }
            None
        }
        2 => {
            let class1 = usize::from(class_of(d, sub + usize::from(rd_u16(d, sub + 8)?), left));
            let class2 = usize::from(class_of(d, sub + usize::from(rd_u16(d, sub + 10)?), right));
            let count1 = usize::from(rd_u16(d, sub + 12)?);
            let count2 = usize::from(rd_u16(d, sub + 14)?);
            if class1 >= count1 || class2 >= count2 {
                return None;
            }
            // Up to 65535 x 65535 records of up to 32 bytes: formed with
            // saturation so that the product cannot wrap on any target; a
            // saturated offset is past the end of any file and reads as
            // "does not apply".
            let record = class1
                .saturating_mul(count2)
                .saturating_add(class2)
                .saturating_mul(size1 + size2);
            read(sub.saturating_add(16).saturating_add(record))
        }
        _ => None,
    }
}

/// Finds the horizontal format-0 subtables of a `kern` table.
fn parse_kern(d: &[u8], table: &Range<usize>, out: &mut Vec<(usize, usize)>) {
    let _ = (|| -> Option<()> {
        let start = table.start;
        let clamp =
            |first: usize, count: usize| (first, count.min(table.end.saturating_sub(first) / 6));
        if rd_u16(d, start)? == 0 {
            // The Windows layout: 16-bit counts and lengths.
            let tables = usize::from(rd_u16(d, start + 2)?).min(MAX_KERN_SUBTABLES);
            let mut pos = start + 4;
            for _ in 0..tables {
                let length = usize::from(rd_u16(d, pos + 2)?);
                let coverage = rd_u16(d, pos + 4)?;
                if coverage >> 8 == 0 && coverage & 0x7 == 0x1 {
                    out.push(clamp(pos + 14, usize::from(rd_u16(d, pos + 6)?)));
                }
                if length < 14 {
                    break;
                }
                pos += length;
            }
        } else if rd_u32(d, start)? == 0x0001_0000 {
            // The Apple layout: 32-bit counts and lengths.
            let tables = (rd_u32(d, start + 4)? as usize).min(MAX_KERN_SUBTABLES);
            let mut pos = start + 8;
            for _ in 0..tables {
                let length = rd_u32(d, pos)? as usize;
                let [flags, format] = rd_u16(d, pos + 4)?.to_be_bytes();
                if format == 0 && flags & 0xE0 == 0 {
                    out.push(clamp(pos + 16, usize::from(rd_u16(d, pos + 8)?)));
                }
                if length < 16 {
                    break;
                }
                pos = pos.checked_add(length).filter(|&p| p < table.end)?;
            }
        }
        Some(())
    })();
}

/// Binary search of one sorted `kern` pair list.
fn kern_pair(d: &[u8], pairs: usize, count: usize, key: u32) -> Option<i32> {
    let (mut lo, mut hi) = (0usize, count);
    while lo < hi {
        let mid = usize::midpoint(lo, hi);
        let rec = pairs + mid * 6;
        match rd_u32(d, rec)?.cmp(&key) {
            core::cmp::Ordering::Less => lo = mid + 1,
            core::cmp::Ordering::Greater => hi = mid,
            core::cmp::Ordering::Equal => return rd_i16(d, rec + 4).map(i32::from),
        }
    }
    None
}

/// The first ligature of one ligature subtable that matches the start of `glyphs`.
fn ligature_in(d: &[u8], sub: usize, glyphs: &[GlyphId]) -> Option<(GlyphId, usize)> {
    if rd_u16(d, sub)? != 1 {
        return None;
    }
    let first = glyphs.first()?;
    let index = coverage_index(d, sub + usize::from(rd_u16(d, sub + 2)?), first.0)?;
    if index >= usize::from(rd_u16(d, sub + 4)?) {
        return None;
    }
    let set = sub + usize::from(rd_u16(d, sub + 6 + index * 2)?);
    let count = usize::from(rd_u16(d, set)?).min(MAX_LIGATURES_PER_SET);
    'ligature: for i in 0..count {
        let lig = set + usize::from(rd_u16(d, set + 2 + i * 2)?);
        let components = usize::from(rd_u16(d, lig + 2)?);
        if components < 2 || components > glyphs.len() {
            continue;
        }
        for (k, g) in glyphs.iter().enumerate().take(components).skip(1) {
            if rd_u16(d, lig + 2 + k * 2)? != g.0 {
                continue 'ligature;
            }
        }
        return Some((GlyphId(rd_u16(d, lig)?), components));
    }
    None
}
