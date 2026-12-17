//! A small TrueType font assembled in memory, so that text is tested on
//! every machine, with or without fonts installed.
//!
//! Glyphs: 0 the missing-glyph box, 1 the space, 2 a box, 3 a rounded
//! blob drawn with quadratic curves. The space maps to glyph 1; every
//! other printable ASCII character maps to the box or the blob, in turn,
//! and U+E000 (private use) maps to the outline-free glyph 1 as well: a
//! character that is not a space yet leaves no mark.
//! 1000 units per em, ascent 800, descent 200; every advance is 600
//! units except the space's 300.

#![allow(dead_code, reason = "each test file uses its own part of the support")]
#![allow(
    clippy::cast_possible_truncation,
    clippy::too_many_lines,
    reason = "a fixed, small font: every count and offset fits its field"
)]

fn be16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn bei16(out: &mut Vec<u8>, v: i16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn be32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

/// A simple glyph from one contour of (x, y, on-curve) points.
fn simple_glyph(points: &[(i16, i16, bool)]) -> Vec<u8> {
    let mut g = Vec::new();
    bei16(&mut g, 1);
    let xs = points.iter().map(|p| p.0);
    let ys = points.iter().map(|p| p.1);
    bei16(&mut g, xs.clone().min().unwrap_or(0));
    bei16(&mut g, ys.clone().min().unwrap_or(0));
    bei16(&mut g, xs.max().unwrap_or(0));
    bei16(&mut g, ys.max().unwrap_or(0));
    be16(&mut g, points.len() as u16 - 1);
    be16(&mut g, 0);
    g.extend(points.iter().map(|p| u8::from(p.2)));
    let mut prev = 0;
    for p in points {
        bei16(&mut g, p.0 - prev);
        prev = p.0;
    }
    prev = 0;
    for p in points {
        bei16(&mut g, p.1 - prev);
        prev = p.1;
    }
    if g.len() % 2 == 1 {
        g.push(0);
    }
    g
}

/// The font file's bytes.
#[must_use]
pub fn bytes() -> Vec<u8> {
    let square = simple_glyph(&[
        (50, 0, true),
        (50, 700, true),
        (550, 700, true),
        (550, 0, true),
    ]);
    let blob = simple_glyph(&[
        (50, 0, true),
        (50, 500, true),
        (300, 750, false),
        (550, 500, true),
        (550, 0, true),
    ]);
    let glyphs: [Vec<u8>; 4] = [square.clone(), Vec::new(), square, blob];
    let count = glyphs.len() as u16;

    let mut head = vec![0u8; 54];
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    let mut hhea = vec![0u8; 36];
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&count.to_be_bytes());
    let mut maxp = vec![0u8; 32];
    maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    maxp[4..6].copy_from_slice(&count.to_be_bytes());
    let mut hmtx = Vec::new();
    for g in 0..count {
        be16(&mut hmtx, if g == 1 { 300 } else { 600 });
        be16(&mut hmtx, 50);
    }
    let (mut loca, mut glyf) = (Vec::new(), Vec::new());
    for g in &glyphs {
        be16(&mut loca, (glyf.len() / 2) as u16);
        glyf.extend_from_slice(g);
    }
    be16(&mut loca, (glyf.len() / 2) as u16);

    // cmap format 4: the space by delta, '!'..'~' through the glyph id
    // array, U+E000 by delta, and the mandatory end segment.
    let (first, last) = (0x21u16, 0x7Eu16);
    let segments: [(u16, u16, u16, bool); 4] = [
        (0x20, 0x20, 1u16.wrapping_sub(0x20), false),
        (first, last, 0, true),
        (0xE000, 0xE000, 1u16.wrapping_sub(0xE000), false),
        (0xFFFF, 0xFFFF, 1, false),
    ];
    let mut sub = Vec::new();
    be16(&mut sub, 4);
    be16(&mut sub, 0);
    be16(&mut sub, 0);
    be16(&mut sub, segments.len() as u16 * 2);
    for _ in 0..3 {
        be16(&mut sub, 0);
    }
    for s in &segments {
        be16(&mut sub, s.1);
    }
    be16(&mut sub, 0);
    for s in &segments {
        be16(&mut sub, s.0);
    }
    for s in &segments {
        be16(&mut sub, s.2);
    }
    for (i, s) in segments.iter().enumerate() {
        // The array follows the offsets directly.
        be16(
            &mut sub,
            if s.3 {
                ((segments.len() - i) * 2) as u16
            } else {
                0
            },
        );
    }
    for c in first..=last {
        be16(&mut sub, 2 + (c % 2));
    }
    let length = sub.len() as u16;
    sub[2..4].copy_from_slice(&length.to_be_bytes());
    let mut cmap = Vec::new();
    be16(&mut cmap, 0);
    be16(&mut cmap, 1);
    be16(&mut cmap, 3);
    be16(&mut cmap, 1);
    be32(&mut cmap, 12);
    cmap.extend_from_slice(&sub);

    let tables: [(&[u8; 4], Vec<u8>); 7] = [
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"loca", loca),
        (b"maxp", maxp),
    ];
    let mut file = Vec::new();
    be32(&mut file, 0x0001_0000);
    be16(&mut file, tables.len() as u16);
    for _ in 0..3 {
        be16(&mut file, 0);
    }
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        file.extend_from_slice(*tag);
        be32(&mut file, 0);
        be32(&mut file, offset as u32);
        be32(&mut file, data.len() as u32);
        offset += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        file.extend_from_slice(data);
        file.resize(file.len().next_multiple_of(4), 0);
    }
    file
}
