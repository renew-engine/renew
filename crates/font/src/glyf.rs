//! TrueType glyph outlines: the `loca` index and `glyf` records, simple and
//! composite.

use core::ops::Range;

use crate::error::FontError;
use crate::face::{Face, rd_i16, rd_u8, rd_u16, rd_u32};
use crate::outline::{Outline, Point};

/// Deepest nesting of composite glyphs that is followed.
const MAX_DEPTH: u32 = 8;
/// Most components one top-level glyph may expand to in total.
const MAX_COMPONENTS: u32 = 512;
/// Most raw points one top-level glyph may decode (components included).
const MAX_POINTS: usize = 100_000;
/// Most segments one glyph may produce.
const MAX_SEGMENTS: usize = 50_000;

/// A 2x2 matrix plus translation: `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
#[derive(Clone, Copy)]
struct Affine {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
}

impl Affine {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    #[inline]
    fn apply(&self, x: f32, y: f32) -> Point {
        Point::new(
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    /// `self` applied after `inner`.
    fn then(&self, inner: &Self) -> Self {
        Self {
            a: self.a * inner.a + self.c * inner.b,
            b: self.b * inner.a + self.d * inner.b,
            c: self.a * inner.c + self.c * inner.d,
            d: self.b * inner.c + self.d * inner.d,
            e: self.a * inner.e + self.c * inner.f + self.e,
            f: self.b * inner.e + self.d * inner.f + self.f,
        }
    }
}

/// The byte range of a glyph's record inside the file, `None` when it is empty.
pub(crate) fn glyph_range(face: &Face, glyph: u16) -> Result<Option<Range<usize>>, FontError> {
    if glyph >= face.glyph_count {
        return Err(FontError::GlyphOutOfRange);
    }
    let d = &face.data;
    let g = usize::from(glyph);
    let (start, end) = if face.long_loca {
        let o = face.loca.start + g * 4;
        (
            rd_u32(d, o).map(|v| v as usize),
            rd_u32(d, o + 4).map(|v| v as usize),
        )
    } else {
        let o = face.loca.start + g * 2;
        (
            rd_u16(d, o).map(|v| usize::from(v) * 2),
            rd_u16(d, o + 2).map(|v| usize::from(v) * 2),
        )
    };
    let (Some(start), Some(end)) = (start, end) else {
        return Err(FontError::BadGlyph);
    };
    if end <= start {
        return Ok(None);
    }
    if end > face.glyf.len() || end - start < 10 {
        return Err(FontError::BadGlyph);
    }
    Ok(Some(face.glyf.start + start..face.glyf.start + end))
}

/// Decodes glyph `glyph` into `out`, appending.
pub(crate) fn outline(face: &Face, glyph: u16, out: &mut Outline) -> Result<(), FontError> {
    if let Some(cff) = &face.cff {
        if glyph >= face.glyph_count {
            return Err(FontError::GlyphOutOfRange);
        }
        return cff.outline(&face.data, glyph, out);
    }
    let mut budget = MAX_COMPONENTS;
    decode(face, glyph, &Affine::IDENTITY, 0, &mut budget, out)?;
    out.close();
    Ok(())
}

fn decode(
    face: &Face,
    glyph: u16,
    transform: &Affine,
    depth: u32,
    budget: &mut u32,
    out: &mut Outline,
) -> Result<(), FontError> {
    let Some(range) = glyph_range(face, glyph)? else {
        return Ok(());
    };
    let d = face.data.get(range).ok_or(FontError::BadGlyph)?;
    let contours = rd_i16(d, 0).ok_or(FontError::BadGlyph)?;
    if contours >= 0 {
        simple(d, contours as usize, transform, out)
    } else {
        composite(face, d, transform, depth, budget, out)
    }
}

/// Decodes a simple glyph record `d` (header included).
fn simple(
    d: &[u8],
    contours: usize,
    transform: &Affine,
    out: &mut Outline,
) -> Result<(), FontError> {
    const ON_CURVE: u8 = 0x01;
    const X_SHORT: u8 = 0x02;
    const Y_SHORT: u8 = 0x04;
    const REPEAT: u8 = 0x08;
    const X_SAME: u8 = 0x10;
    const Y_SAME: u8 = 0x20;

    if contours == 0 {
        return Ok(());
    }
    let bad = FontError::BadGlyph;
    let ends = 10usize;
    let point_count = usize::from(rd_u16(d, ends + (contours - 1) * 2).ok_or(bad)?) + 1;
    if out.points.len() + point_count > MAX_POINTS {
        return Err(FontError::TooComplex);
    }
    let instructions = usize::from(rd_u16(d, ends + contours * 2).ok_or(bad)?);
    let flags_start = ends + contours * 2 + 2 + instructions;

    // Pass 1: walk the run-length coded flags to find where the coordinate
    // arrays start.
    let mut pos = flags_start;
    let mut seen = 0usize;
    let mut x_bytes = 0usize;
    while seen < point_count {
        let flag = rd_u8(d, pos).ok_or(bad)?;
        pos += 1;
        let mut run = 1usize;
        if flag & REPEAT != 0 {
            run += usize::from(rd_u8(d, pos).ok_or(bad)?);
            pos += 1;
        }
        let run = run.min(point_count - seen);
        let each = if flag & X_SHORT != 0 {
            1
        } else if flag & X_SAME != 0 {
            0
        } else {
            2
        };
        x_bytes += each * run;
        seen += run;
    }
    let mut xp = pos;
    let mut yp = pos + x_bytes;

    // Pass 2: decode the points.
    let base = out.points.len();
    let mut fp = flags_start;
    let (mut x, mut y) = (0i32, 0i32);
    let mut produced = 0usize;
    while produced < point_count {
        let flag = rd_u8(d, fp).ok_or(bad)?;
        fp += 1;
        let mut run = 1usize;
        if flag & REPEAT != 0 {
            run += usize::from(rd_u8(d, fp).ok_or(bad)?);
            fp += 1;
        }
        let run = run.min(point_count - produced);
        for _ in 0..run {
            if flag & X_SHORT != 0 {
                let v = i32::from(rd_u8(d, xp).ok_or(bad)?);
                xp += 1;
                x = x.saturating_add(if flag & X_SAME != 0 { v } else { -v });
            } else if flag & X_SAME == 0 {
                x = x.saturating_add(i32::from(rd_i16(d, xp).ok_or(bad)?));
                xp += 2;
            }
            if flag & Y_SHORT != 0 {
                let v = i32::from(rd_u8(d, yp).ok_or(bad)?);
                yp += 1;
                y = y.saturating_add(if flag & Y_SAME != 0 { v } else { -v });
            } else if flag & Y_SAME == 0 {
                y = y.saturating_add(i32::from(rd_i16(d, yp).ok_or(bad)?));
                yp += 2;
            }
            out.points
                .push((transform.apply(x as f32, y as f32), flag & ON_CURVE != 0));
        }
        produced += run;
    }

    // Emit each contour, inserting the implied on-curve midpoints.
    let mut first = 0usize;
    for c in 0..contours {
        let last = usize::from(rd_u16(d, ends + c * 2).ok_or(bad)?);
        if last < first || last >= point_count {
            return Err(bad);
        }
        emit_contour(out, base + first, base + last + 1);
        first = last + 1;
        if out.segments.len() > MAX_SEGMENTS {
            return Err(FontError::TooComplex);
        }
    }
    Ok(())
}

/// Turns the raw points `from..to` of `out.points` into one closed contour.
fn emit_contour(out: &mut Outline, from: usize, to: usize) {
    let n = to - from;
    if n < 2 {
        return;
    }
    let (first, first_on) = out.points[from];
    let (last, last_on) = out.points[to - 1];
    let (start, begin, count) = if first_on {
        (first, from + 1, n - 1)
    } else if last_on {
        (last, from, n - 1)
    } else {
        (first.mid(last), from, n)
    };
    out.move_to(start);
    let mut pending: Option<Point> = None;
    for i in begin..begin + count {
        let (p, on) = out.points[i];
        if on {
            match pending.take() {
                Some(c) => out.quad_to(c, p),
                None => out.line_to(p),
            }
        } else {
            if let Some(c) = pending {
                out.quad_to(c, c.mid(p));
            }
            pending = Some(p);
        }
    }
    if let Some(c) = pending {
        out.quad_to(c, start);
    }
    out.close();
}

/// Decodes a composite glyph record `d` (header included).
fn composite(
    face: &Face,
    d: &[u8],
    transform: &Affine,
    depth: u32,
    budget: &mut u32,
    out: &mut Outline,
) -> Result<(), FontError> {
    const WORDS: u16 = 0x0001;
    const XY_VALUES: u16 = 0x0002;
    const SCALE: u16 = 0x0008;
    const MORE: u16 = 0x0020;
    const XY_SCALE: u16 = 0x0040;
    const TWO_BY_TWO: u16 = 0x0080;
    const SCALED_OFFSET: u16 = 0x0800;
    const UNSCALED_OFFSET: u16 = 0x1000;

    if depth >= MAX_DEPTH {
        return Err(FontError::TooComplex);
    }
    let bad = FontError::BadGlyph;
    let f2dot14 = |o: usize| rd_i16(d, o).map(|v| f32::from(v) / 16384.0).ok_or(bad);
    let parent_points = out.points.len();
    let mut pos = 10usize;
    loop {
        if *budget == 0 {
            return Err(FontError::TooComplex);
        }
        *budget -= 1;
        let flags = rd_u16(d, pos).ok_or(bad)?;
        let child = rd_u16(d, pos + 2).ok_or(bad)?;
        pos += 4;
        let (arg1, arg2) = if flags & WORDS != 0 {
            let a = (rd_i16(d, pos).ok_or(bad)?, rd_i16(d, pos + 2).ok_or(bad)?);
            pos += 4;
            a
        } else {
            let a = (rd_u8(d, pos).ok_or(bad)?, rd_u8(d, pos + 1).ok_or(bad)?);
            pos += 2;
            if flags & XY_VALUES != 0 {
                (i16::from(a.0 as i8), i16::from(a.1 as i8))
            } else {
                (i16::from(a.0), i16::from(a.1))
            }
        };
        let mut m = Affine::IDENTITY;
        if flags & SCALE != 0 {
            m.a = f2dot14(pos)?;
            m.d = m.a;
            pos += 2;
        } else if flags & XY_SCALE != 0 {
            m.a = f2dot14(pos)?;
            m.d = f2dot14(pos + 2)?;
            pos += 4;
        } else if flags & TWO_BY_TWO != 0 {
            m.a = f2dot14(pos)?;
            m.b = f2dot14(pos + 2)?;
            m.c = f2dot14(pos + 4)?;
            m.d = f2dot14(pos + 6)?;
            pos += 8;
        }

        let child_points = out.points.len();
        let child_segments = out.segments.len();
        if flags & XY_VALUES != 0 {
            let (dx, dy) = (f32::from(arg1), f32::from(arg2));
            // OpenType 'glyf': with SCALED_COMPONENT_OFFSET alone the offset
            // is in the component's own coordinate system and its transform
            // applies to the offset as to every point. Otherwise (the
            // unscaled flag, neither flag, or both, which is invalid) the
            // offset is in the composite's system and is added as it is:
            // the default the specification recommends.
            (m.e, m.f) = if flags & SCALED_OFFSET != 0 && flags & UNSCALED_OFFSET == 0 {
                (m.a * dx + m.c * dy, m.b * dx + m.d * dy)
            } else {
                (dx, dy)
            };
            decode(face, child, &transform.then(&m), depth + 1, budget, out)?;
        } else {
            // Point matching: place the child so that its point `arg2`
            // lands on point `arg1` of what this glyph has drawn so far.
            decode(face, child, &transform.then(&m), depth + 1, budget, out)?;
            let anchor = out
                .points
                .get(parent_points + arg1 as u16 as usize)
                .filter(|_| parent_points + (arg1 as u16 as usize) < child_points);
            let mark = out.points.get(child_points + arg2 as u16 as usize);
            let (Some(&(anchor, _)), Some(&(mark, _))) = (anchor, mark) else {
                return Err(bad);
            };
            let (dx, dy) = (anchor.x - mark.x, anchor.y - mark.y);
            out.close();
            out.translate_from(child_segments, dx, dy);
            for p in out.points.iter_mut().skip(child_points) {
                p.0.x += dx;
                p.0.y += dy;
            }
        }
        if out.segments.len() > MAX_SEGMENTS {
            return Err(FontError::TooComplex);
        }
        if flags & MORE == 0 {
            return Ok(());
        }
    }
}
