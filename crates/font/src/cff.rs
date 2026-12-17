//! PostScript outlines: the `CFF ` table and its Type 2 charstrings.
//!
//! A CFF table is a small file system of its own (indexes of byte strings,
//! dictionaries of numbers) and each glyph is a program for a stack machine.
//! Everything here works on the table's own slice, so no offset can reach
//! outside it, and the interpreter runs on a fixed stack with a step budget.

use core::ops::Range;

use crate::error::FontError;
use crate::face::{rd_u8, rd_u16};
use crate::outline::{Outline, Point};

/// Deepest subroutine nesting the charstring format allows.
const MAX_CALL_DEPTH: u32 = 10;
/// Most operators one glyph may execute.
const MAX_STEPS: u32 = 400_000;
/// Most segments one glyph may produce.
const MAX_SEGMENTS: usize = 50_000;
/// Most font dictionaries read from a CID-keyed font.
const MAX_FONT_DICTS: u32 = 256;
/// Operand stack depth of a Type 2 charstring.
const STACK: usize = 48;

/// An INDEX: `count` byte strings addressed through an offset array.
#[derive(Clone, Copy, Debug, Default)]
struct Index {
    count: u32,
    off_size: usize,
    /// Position of the offset array.
    offsets: usize,
    /// Position that offsets are relative to (offsets start at 1).
    base: usize,
    /// Position just past the INDEX.
    end: usize,
}

fn read_offset(t: &[u8], at: usize, size: usize) -> Option<usize> {
    let bytes = t.get(at..at.checked_add(size)?)?;
    Some(bytes.iter().fold(0usize, |v, &b| (v << 8) | usize::from(b)))
}

fn parse_index(t: &[u8], at: usize) -> Option<Index> {
    let count = u32::from(rd_u16(t, at)?);
    if count == 0 {
        return Some(Index {
            count: 0,
            off_size: 1,
            offsets: at + 2,
            base: at + 2,
            end: at + 2,
        });
    }
    let off_size = usize::from(rd_u8(t, at + 2)?);
    if !(1..=4).contains(&off_size) {
        return None;
    }
    let offsets = at + 3;
    let base = offsets + (count as usize + 1) * off_size - 1;
    let last = read_offset(t, offsets + count as usize * off_size, off_size)?;
    let end = base.checked_add(last)?;
    (last >= 1 && end <= t.len()).then_some(Index {
        count,
        off_size,
        offsets,
        base,
        end,
    })
}

fn index_get<'a>(t: &'a [u8], index: &Index, i: u32) -> Option<&'a [u8]> {
    if i >= index.count {
        return None;
    }
    let at = index.offsets + i as usize * index.off_size;
    let from = read_offset(t, at, index.off_size)?;
    let to = read_offset(t, at + index.off_size, index.off_size)?;
    if from < 1 || to < from {
        return None;
    }
    t.get(index.base.checked_add(from)?..index.base.checked_add(to)?)
}

/// Walks a DICT, calling `visit(operator, operands)` for each entry.
/// Two-byte operators are reported as `0x0C00 | second byte`.
fn parse_dict(data: &[u8], mut visit: impl FnMut(u16, &[f64])) {
    let mut stack = [0f64; STACK];
    let mut n = 0usize;
    let mut i = 0usize;
    while let Some(&b0) = data.get(i) {
        i += 1;
        let value = match b0 {
            0..=21 => {
                let op = if b0 == 12 {
                    let Some(&b1) = data.get(i) else { return };
                    i += 1;
                    0x0C00 | u16::from(b1)
                } else {
                    u16::from(b0)
                };
                visit(op, &stack[..n]);
                n = 0;
                continue;
            }
            28 => {
                let Some(v) = rd_u16(data, i) else { return };
                i += 2;
                f64::from(v as i16)
            }
            29 => {
                let Some(b) = data.get(i..i + 4) else { return };
                i += 4;
                f64::from(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
            }
            30 => {
                // A real number in packed decimal: one character per nibble.
                let mut text = [0u8; 48];
                let mut len = 0usize;
                'real: loop {
                    let Some(&byte) = data.get(i) else { return };
                    i += 1;
                    for nibble in [byte >> 4, byte & 0xF] {
                        let chars: &[u8] = match nibble {
                            0..=9 => &[b'0' + nibble],
                            0xA => b".",
                            0xB => b"e",
                            0xC => b"e-",
                            0xE => b"-",
                            0xF => break 'real,
                            _ => b"",
                        };
                        for &c in chars {
                            if len < text.len() {
                                text[len] = c;
                                len += 1;
                            }
                        }
                    }
                }
                core::str::from_utf8(&text[..len])
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0.0)
            }
            32..=246 => f64::from(b0) - 139.0,
            247..=254 => {
                let Some(&b1) = data.get(i) else { return };
                i += 1;
                if b0 <= 250 {
                    f64::from((i32::from(b0) - 247) * 256 + i32::from(b1) + 108)
                } else {
                    f64::from(-(i32::from(b0) - 251) * 256 - i32::from(b1) - 108)
                }
            }
            _ => return,
        };
        if n < STACK {
            stack[n] = value;
            n += 1;
        }
    }
}

/// The local subroutines a Private DICT at `offset..offset + size` points to.
fn private_subrs(t: &[u8], size: f64, offset: f64) -> Option<Index> {
    if !(size >= 0.0 && offset >= 0.0 && size < 1.0e9 && offset < 1.0e9) {
        return None;
    }
    let (size, offset) = (size as usize, offset as usize);
    let dict = t.get(offset..offset.checked_add(size)?)?;
    let mut subrs = None;
    parse_dict(dict, |op, args| {
        if op == 19
            && let Some(&v) = args.first()
        {
            subrs = Some(v);
        }
    });
    let subrs = subrs.filter(|v| (0.0..1.0e9).contains(v))?;
    parse_index(t, offset.checked_add(subrs as usize)?)
}

/// Where a face's PostScript outlines live.
#[derive(Debug)]
pub(crate) struct Cff {
    table: Range<usize>,
    char_strings: Index,
    global: Index,
    /// Local subroutines per font dictionary (one entry unless CID-keyed).
    locals: Vec<Option<Index>>,
    /// CID-keyed fonts: position of the glyph-to-dictionary map.
    fd_select: Option<usize>,
}

impl Cff {
    /// Reads the table's structure. `data[table]` is the `CFF ` table.
    pub(crate) fn parse(data: &[u8], table: Range<usize>) -> Result<Self, FontError> {
        let bad = FontError::BadTable { table: *b"CFF " };
        let t = data.get(table.clone()).ok_or(bad)?;
        if rd_u8(t, 0).ok_or(bad)? != 1 {
            return Err(FontError::Unsupported {
                what: "CFF table version other than 1",
            });
        }
        let header = usize::from(rd_u8(t, 2).ok_or(bad)?);
        let names = parse_index(t, header).ok_or(bad)?;
        let top = parse_index(t, names.end).ok_or(bad)?;
        let strings = parse_index(t, top.end).ok_or(bad)?;
        let global = parse_index(t, strings.end).ok_or(bad)?;
        let top_dict = index_get(t, &top, 0).ok_or(bad)?;

        let (mut char_strings, mut private, mut fd_array, mut fd_select) = (None, None, None, None);
        let mut kind = 2.0;
        parse_dict(top_dict, |op, args| match (op, args) {
            (17, [v, ..]) => char_strings = Some(*v),
            (18, [size, offset, ..]) => private = Some((*size, *offset)),
            (0x0C06, [v, ..]) => kind = *v,
            (0x0C24, [v, ..]) => fd_array = Some(*v),
            (0x0C25, [v, ..]) => fd_select = Some(*v),
            _ => {}
        });
        if kind != 2.0 {
            return Err(FontError::Unsupported {
                what: "Type 1 charstrings inside CFF",
            });
        }
        let position = |v: Option<f64>| v.filter(|v| (0.0..1.0e9).contains(v)).map(|v| v as usize);
        let char_strings = parse_index(t, position(char_strings).ok_or(bad)?).ok_or(bad)?;
        if char_strings.count == 0 {
            return Err(bad);
        }
        let mut locals = Vec::new();
        let mut select = None;
        if let Some(fd_array) = position(fd_array) {
            let dicts = parse_index(t, fd_array).ok_or(bad)?;
            for i in 0..dicts.count.min(MAX_FONT_DICTS) {
                let mut private = None;
                parse_dict(index_get(t, &dicts, i).ok_or(bad)?, |op, args| {
                    if let (18, [size, offset, ..]) = (op, args) {
                        private = Some((*size, *offset));
                    }
                });
                locals.push(private.and_then(|(size, offset)| private_subrs(t, size, offset)));
            }
            select = position(fd_select);
        } else {
            locals.push(private.and_then(|(size, offset)| private_subrs(t, size, offset)));
        }
        Ok(Self {
            table,
            char_strings,
            global,
            locals,
            fd_select: select,
        })
    }

    /// Number of charstrings (glyphs) in the table.
    pub(crate) fn glyph_count(&self) -> u32 {
        self.char_strings.count
    }

    /// Which font dictionary a glyph uses.
    fn font_dict(&self, t: &[u8], glyph: u16) -> usize {
        let Some(at) = self.fd_select else { return 0 };
        (|| -> Option<usize> {
            match rd_u8(t, at)? {
                0 => rd_u8(t, at + 1 + usize::from(glyph)).map(usize::from),
                3 => {
                    // Ranges of (first glyph, dictionary), closed by a sentinel.
                    let ranges = usize::from(rd_u16(t, at + 1)?);
                    let (mut lo, mut hi) = (0usize, ranges);
                    while lo < hi {
                        let mid = usize::midpoint(lo, hi);
                        let first = rd_u16(t, at + 3 + mid * 3)?;
                        let next = rd_u16(t, at + 6 + mid * 3)?;
                        if glyph < first {
                            hi = mid;
                        } else if glyph >= next {
                            lo = mid + 1;
                        } else {
                            return rd_u8(t, at + 5 + mid * 3).map(usize::from);
                        }
                    }
                    None
                }
                _ => None,
            }
        })()
        .unwrap_or(0)
    }

    /// Runs glyph `glyph`'s charstring, appending its contours to `out`.
    pub(crate) fn outline(
        &self,
        data: &[u8],
        glyph: u16,
        out: &mut Outline,
    ) -> Result<(), FontError> {
        let t = data.get(self.table.clone()).ok_or(FontError::BadGlyph)?;
        let code =
            index_get(t, &self.char_strings, u32::from(glyph)).ok_or(FontError::GlyphOutOfRange)?;
        let local = self.locals.get(self.font_dict(t, glyph)).copied().flatten();
        let mut machine = Machine {
            t,
            global: self.global,
            local,
            stack: [0.0; STACK],
            n: 0,
            x: 0.0,
            y: 0.0,
            stems: 0,
            width_seen: false,
            started: false,
            steps: 0,
            transient: [0.0; 32],
            out,
        };
        machine.run(code, 0)?;
        machine.out.close();
        Ok(())
    }
}

/// Bias added to a subroutine number, by the size of its INDEX.
fn subr_bias(count: u32) -> i32 {
    match count {
        0..=1239 => 107,
        1240..=33899 => 1131,
        _ => 32768,
    }
}

/// The Type 2 charstring interpreter.
struct Machine<'a> {
    t: &'a [u8],
    global: Index,
    local: Option<Index>,
    stack: [f32; STACK],
    n: usize,
    x: f32,
    y: f32,
    stems: u32,
    width_seen: bool,
    started: bool,
    steps: u32,
    transient: [f32; 32],
    out: &'a mut Outline,
}

impl Machine<'_> {
    /// Pushes an operand. A value that is not finite (the arithmetic
    /// operators can produce infinity and not-a-number) ends the glyph.
    fn push(&mut self, v: f32) -> Result<(), FontError> {
        if self.n >= STACK || !v.is_finite() {
            return Err(FontError::BadGlyph);
        }
        self.stack[self.n] = v;
        self.n += 1;
        Ok(())
    }

    fn pop(&mut self) -> Result<f32, FontError> {
        if self.n == 0 {
            return Err(FontError::BadGlyph);
        }
        self.n -= 1;
        Ok(self.stack[self.n])
    }

    /// The first stack-clearing operator may carry the glyph's width in
    /// front of its own operands; `extra` says whether it is there.
    fn drop_width(&mut self, extra: bool) {
        if !self.width_seen {
            self.width_seen = true;
            if extra && self.n > 0 {
                self.stack.copy_within(1..self.n, 0);
                self.n -= 1;
            }
        }
    }

    fn move_by(&mut self, dx: f32, dy: f32) {
        self.x += dx;
        self.y += dy;
        self.out.move_to(Point::new(self.x, self.y));
        self.started = true;
    }

    fn begin(&mut self) {
        if !self.started {
            self.out.move_to(Point::new(self.x, self.y));
            self.started = true;
        }
    }

    fn line_by(&mut self, dx: f32, dy: f32) {
        self.begin();
        self.x += dx;
        self.y += dy;
        self.out.line_to(Point::new(self.x, self.y));
    }

    fn curve_by(&mut self, d: [f32; 6]) {
        self.begin();
        let c1 = Point::new(self.x + d[0], self.y + d[1]);
        let c2 = Point::new(c1.x + d[2], c1.y + d[3]);
        self.x = c2.x + d[4];
        self.y = c2.y + d[5];
        self.out.cubic_to(c1, c2, Point::new(self.x, self.y));
    }

    /// Runs one charstring; `Ok(true)` when the glyph ended.
    fn run(&mut self, code: &[u8], depth: u32) -> Result<bool, FontError> {
        let bad = FontError::BadGlyph;
        let mut i = 0usize;
        while let Some(&b0) = code.get(i) {
            i += 1;
            self.steps += 1;
            if self.steps > MAX_STEPS || self.out.segments.len() > MAX_SEGMENTS {
                return Err(FontError::TooComplex);
            }
            let s = self.stack;
            let n = self.n;
            match b0 {
                // hstem, vstem, hstemhm, vstemhm: hints are counted, not used.
                1 | 3 | 18 | 23 => {
                    self.drop_width(n % 2 == 1);
                    self.stems += (self.n / 2) as u32;
                    self.n = 0;
                }
                // hintmask, cntrmask: one bit per stem follows.
                19 | 20 => {
                    self.drop_width(n % 2 == 1);
                    self.stems += (self.n / 2) as u32;
                    self.n = 0;
                    i += (self.stems as usize).div_ceil(8);
                }
                21 => {
                    self.drop_width(n > 2);
                    if self.n < 2 {
                        return Err(bad);
                    }
                    self.move_by(self.stack[0], self.stack[1]);
                    self.n = 0;
                }
                22 | 4 => {
                    self.drop_width(n > 1);
                    if self.n < 1 {
                        return Err(bad);
                    }
                    let d = self.stack[0];
                    if b0 == 22 {
                        self.move_by(d, 0.0);
                    } else {
                        self.move_by(0.0, d);
                    }
                    self.n = 0;
                }
                5 => {
                    for pair in s[..n].as_chunks::<2>().0 {
                        self.line_by(pair[0], pair[1]);
                    }
                    self.n = 0;
                }
                6 | 7 => {
                    let mut horizontal = b0 == 6;
                    for &d in &s[..n] {
                        if horizontal {
                            self.line_by(d, 0.0);
                        } else {
                            self.line_by(0.0, d);
                        }
                        horizontal = !horizontal;
                    }
                    self.n = 0;
                }
                8 => {
                    for c in s[..n].as_chunks::<6>().0 {
                        self.curve_by([c[0], c[1], c[2], c[3], c[4], c[5]]);
                    }
                    self.n = 0;
                }
                // rcurveline: curves, then one line.
                24 => {
                    let curves = n.saturating_sub(2) / 6;
                    for c in s[..curves * 6].as_chunks::<6>().0 {
                        self.curve_by([c[0], c[1], c[2], c[3], c[4], c[5]]);
                    }
                    if curves * 6 + 2 <= n {
                        self.line_by(s[curves * 6], s[curves * 6 + 1]);
                    }
                    self.n = 0;
                }
                // rlinecurve: lines, then one curve.
                25 => {
                    let lines = n.saturating_sub(6) / 2;
                    for pair in s[..lines * 2].as_chunks::<2>().0 {
                        self.line_by(pair[0], pair[1]);
                    }
                    if let Some(c) = s[lines * 2..n].first_chunk::<6>() {
                        self.curve_by(*c);
                    }
                    self.n = 0;
                }
                // vvcurveto / hhcurveto: curves that start and end along one axis.
                26 | 27 => {
                    let mut k = 0;
                    let mut lead = 0.0;
                    if n % 4 == 1 {
                        lead = s[0];
                        k = 1;
                    }
                    while k + 4 <= n {
                        if b0 == 26 {
                            self.curve_by([lead, s[k], s[k + 1], s[k + 2], 0.0, s[k + 3]]);
                        } else {
                            self.curve_by([s[k], lead, s[k + 1], s[k + 2], s[k + 3], 0.0]);
                        }
                        lead = 0.0;
                        k += 4;
                    }
                    self.n = 0;
                }
                // vhcurveto / hvcurveto: curves alternating between the axes.
                30 | 31 => {
                    let mut horizontal = b0 == 31;
                    let mut k = 0;
                    while k + 4 <= n {
                        let tail = if n - k == 5 { s[k + 4] } else { 0.0 };
                        if horizontal {
                            self.curve_by([s[k], 0.0, s[k + 1], s[k + 2], tail, s[k + 3]]);
                        } else {
                            self.curve_by([0.0, s[k], s[k + 1], s[k + 2], s[k + 3], tail]);
                        }
                        horizontal = !horizontal;
                        k += 4;
                    }
                    self.n = 0;
                }
                // callsubr / callgsubr
                10 | 29 => {
                    if depth >= MAX_CALL_DEPTH {
                        return Err(FontError::TooComplex);
                    }
                    let index = if b0 == 10 {
                        self.local.ok_or(bad)?
                    } else {
                        self.global
                    };
                    // The operand is whatever the charstring computed; the
                    // sum is formed wide enough that it cannot overflow.
                    let number = i64::from(self.pop()? as i32) + i64::from(subr_bias(index.count));
                    let number = u32::try_from(number).map_err(|_| bad)?;
                    let code = index_get(self.t, &index, number).ok_or(bad)?;
                    if self.run(code, depth + 1)? {
                        return Ok(true);
                    }
                }
                11 => return Ok(false),
                14 => {
                    self.drop_width(n == 1 || n == 5);
                    self.n = 0;
                    return Ok(true);
                }
                12 => {
                    let b1 = *code.get(i).ok_or(bad)?;
                    i += 1;
                    self.escape(b1)?;
                }
                28 => {
                    let v = rd_u16(code, i).ok_or(bad)? as i16;
                    i += 2;
                    self.push(f32::from(v))?;
                }
                32..=246 => self.push(f32::from(b0) - 139.0)?,
                247..=254 => {
                    let b1 = i32::from(*code.get(i).ok_or(bad)?);
                    i += 1;
                    let v = if b0 <= 250 {
                        (i32::from(b0) - 247) * 256 + b1 + 108
                    } else {
                        -(i32::from(b0) - 251) * 256 - b1 - 108
                    };
                    self.push(v as f32)?;
                }
                255 => {
                    let b = code.get(i..i + 4).ok_or(bad)?;
                    i += 4;
                    self.push(i32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f32 / 65536.0)?;
                }
                _ => return Err(bad),
            }
        }
        Ok(false)
    }

    /// Two-byte operators: flex curves and stack arithmetic.
    fn escape(&mut self, op: u8) -> Result<(), FontError> {
        let bad = FontError::BadGlyph;
        let s = self.stack;
        let n = self.n;
        match op {
            // hflex
            34 if n >= 7 => {
                self.curve_by([s[0], 0.0, s[1], s[2], s[3], 0.0]);
                self.curve_by([s[4], 0.0, s[5], -s[2], s[6], 0.0]);
                self.n = 0;
            }
            // flex
            35 if n >= 12 => {
                self.curve_by([s[0], s[1], s[2], s[3], s[4], s[5]]);
                self.curve_by([s[6], s[7], s[8], s[9], s[10], s[11]]);
                self.n = 0;
            }
            // hflex1
            36 if n >= 9 => {
                self.curve_by([s[0], s[1], s[2], s[3], s[4], 0.0]);
                self.curve_by([s[5], 0.0, s[6], s[7], s[8], -(s[1] + s[3] + s[7])]);
                self.n = 0;
            }
            // flex1: the last operand runs along whichever axis moved more.
            37 if n >= 11 => {
                let dx = s[0] + s[2] + s[4] + s[6] + s[8];
                let dy = s[1] + s[3] + s[5] + s[7] + s[9];
                self.curve_by([s[0], s[1], s[2], s[3], s[4], s[5]]);
                let (ex, ey) = if dx.abs() > dy.abs() {
                    (s[10], -dy)
                } else {
                    (-dx, s[10])
                };
                self.curve_by([s[6], s[7], s[8], s[9], ex, ey]);
                self.n = 0;
            }
            9 => {
                let a = self.pop()?;
                self.push(a.abs())?;
            }
            14 => {
                let a = self.pop()?;
                self.push(-a)?;
            }
            26 => {
                let a = self.pop()?;
                self.push(a.max(0.0).sqrt())?;
            }
            5 => {
                let a = self.pop()?;
                self.push(f32::from(u8::from(a == 0.0)))?;
            }
            18 => {
                self.pop()?;
            }
            27 => {
                let a = self.pop()?;
                self.push(a)?;
                self.push(a)?;
            }
            3 | 4 | 10 | 11 | 12 | 15 | 24 => {
                let b = self.pop()?;
                let a = self.pop()?;
                self.push(match op {
                    3 => f32::from(u8::from(a != 0.0 && b != 0.0)),
                    4 => f32::from(u8::from(a != 0.0 || b != 0.0)),
                    10 => a + b,
                    11 => a - b,
                    12 => {
                        if b == 0.0 {
                            0.0
                        } else {
                            a / b
                        }
                    }
                    15 => f32::from(u8::from(a == b)),
                    _ => a * b,
                })?;
            }
            28 => {
                let b = self.pop()?;
                let a = self.pop()?;
                self.push(b)?;
                self.push(a)?;
            }
            // put / get: a small scratch array
            20 => {
                let slot = self.pop()?;
                let value = self.pop()?;
                *self.transient.get_mut(slot as usize).ok_or(bad)? = value;
            }
            21 => {
                let slot = self.pop()?;
                self.push(*self.transient.get(slot as usize).ok_or(bad)?)?;
            }
            // ifelse: s1 s2 v1 v2 -> s1 when v1 <= v2, else s2
            22 => {
                let v2 = self.pop()?;
                let v1 = self.pop()?;
                let s2 = self.pop()?;
                let s1 = self.pop()?;
                self.push(if v1 <= v2 { s1 } else { s2 })?;
            }
            // random: any value in (0, 1]; a constant keeps outlines repeatable
            23 => self.push(0.5)?,
            // index: copy the i-th element from the top
            29 => {
                let i = self.pop()?.max(0.0) as usize;
                let v = *self.stack[..self.n].iter().rev().nth(i).ok_or(bad)?;
                self.push(v)?;
            }
            // roll: rotate the top `count` elements by `shift`
            30 => {
                let shift = self.pop()? as i32;
                let count = self.pop()?.max(0.0) as usize;
                if count > self.n {
                    return Err(bad);
                }
                if count > 0 {
                    let top = &mut self.stack[self.n - count..self.n];
                    top.rotate_right(shift.rem_euclid(count as i32) as usize);
                }
            }
            _ => return Err(bad),
        }
        Ok(())
    }
}
